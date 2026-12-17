use gpui::{AlphaMode, ExternalCompositorRegistry, ExternalSlotHandle, Scene};
use gpui_wgpu::{
    ExternalComposeOutput, ExternalFrameFeedback, ExternalWgpuContext, WgpuCompositorBackendCtx,
    WgpuExternalCompositor, wgpu,
};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_metal::MTLDevice;
use std::{
    cell::RefCell, collections::HashMap, rc::Rc, sync::Arc,
    sync::atomic::Ordering, time::Duration,
};

pub(super) struct ExternalComposition {
    pub(super) registry: Rc<RefCell<ExternalCompositorRegistry>>,
    wgpu_external_context: Option<ExternalWgpuContext>,
    wgpu_external_context_generation: u64,
    frame_index: u64,
}

impl Default for ExternalComposition {
    fn default() -> Self {
        Self {
            registry: Default::default(),
            wgpu_external_context: None,
            wgpu_external_context_generation: 1,
            frame_index: 0,
        }
    }
}

pub(super) enum MacComposeOutcome {
    Ready {
        view: Arc<wgpu::TextureView>,
        feedback: Option<ExternalFrameFeedback>,
        alpha_premultiplied: bool,
    },
    Skipped,
}

impl ExternalComposition {
    pub(super) fn compose(
        &mut self,
        scene: &Scene,
        metal_device: &Retained<ProtocolObject<dyn MTLDevice>>,
    ) -> HashMap<ExternalSlotHandle, MacComposeOutcome> {
        let registry = self.registry.clone();
        self.frame_index = self.frame_index.wrapping_add(1);
        if scene.external_compositors.is_empty() {
            return HashMap::default();
        }

        if self
            .wgpu_external_context
            .as_ref()
            .is_some_and(|context| context.device_lost.load(Ordering::Relaxed))
        {
            log::warn!("macOS external wgpu device was lost; invalidating external compositors");
            self.invalidate_external_wgpu_context(&registry);
            return HashMap::default();
        }

        if self.wgpu_external_context.is_none() {
            match unsafe {
                // The renderer retains this Metal device for the entire lookup.
                ExternalWgpuContext::from_metal_device(Retained::as_ptr(metal_device).cast_mut().cast())
            } {
                Ok(context) => {
                    self.wgpu_external_context = Some(context);
                }
                Err(error) => {
                    log::error!("failed to initialize macOS external wgpu context: {error}");
                    return HashMap::default();
                }
            }
        }
        let Some(context) = self.wgpu_external_context.as_ref() else {
            return HashMap::default();
        };
        let device = Arc::clone(&context.device);
        let queue = Arc::clone(&context.queue);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("macos_external_compositor_encoder"),
        });

        let mut outcomes = HashMap::with_capacity(scene.external_compositors.len());
        let mut composed_any = false;
        for primitive in &scene.external_compositors {
            let handle = primitive.handle;
            if outcomes.contains_key(&handle) {
                continue;
            }
            let (outcome, did_compose) = self.compose_one_external_compositor(
                handle,
                &registry,
                &device,
                &queue,
                &mut encoder,
            );
            composed_any |= did_compose;
            outcomes.insert(handle, outcome);
        }
        if composed_any {
            let submission_index = queue.submit(std::iter::once(encoder.finish()));
            if let Err(error) = device.poll(wgpu::PollType::Wait {
                submission_index: Some(submission_index),
                timeout: Some(Duration::from_secs(1)),
            }) {
                log::warn!("waiting for macOS external wgpu composition failed: {error}");
                // The native Metal queue cannot sample from an unfinished wgpu submission.
                for outcome in outcomes.values_mut() {
                    *outcome = MacComposeOutcome::Skipped;
                }
            }
        }
        outcomes
    }

    fn compose_one_external_compositor(
        &mut self,
        handle: ExternalSlotHandle,
        registry: &Rc<RefCell<ExternalCompositorRegistry>>,
        device: &Arc<wgpu::Device>,
        queue: &Arc<wgpu::Queue>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> (MacComposeOutcome, bool) {
        let context_generation = self.wgpu_external_context_generation;
        let Some(slot_descriptor) = registry.borrow().descriptor(handle).cloned() else {
            return (MacComposeOutcome::Skipped, false);
        };
        if slot_descriptor.context_generation != context_generation {
            return (MacComposeOutcome::Skipped, false);
        };

        let Some(mut boxed) = registry.borrow_mut().take_compositor(handle) else {
            return (MacComposeOutcome::Skipped, false);
        };
        let Some(compositor) = boxed.downcast_mut::<Box<dyn WgpuExternalCompositor>>() else {
            log::warn!(
                "external compositor slot {handle:?} holds a compositor that is not a \
                 `Box<dyn WgpuExternalCompositor>`"
            );
            registry.borrow_mut().put_back_compositor(handle, boxed);
            return (MacComposeOutcome::Skipped, false);
        };

        let mut ctx = WgpuCompositorBackendCtx {
            device: Arc::clone(device),
            queue: Arc::clone(queue),
            encoder,
            slot_descriptor: slot_descriptor.clone(),
            context_generation,
            frame_index: self.frame_index,
            target_format: wgpu::TextureFormat::Bgra8Unorm,
        };
        let result = compositor.compose(handle, &mut ctx);
        registry.borrow_mut().put_back_compositor(handle, boxed);

        let (view, feedback) = match result {
            ExternalComposeOutput::Ready { view } => (view, None),
            ExternalComposeOutput::ReadyWithFeedback { view, feedback } => (view, Some(feedback)),
            ExternalComposeOutput::NotReady => return (MacComposeOutcome::Skipped, true),
            ExternalComposeOutput::ContextLost => {
                self.invalidate_external_wgpu_context(registry);
                return (MacComposeOutcome::Skipped, true);
            }
        };
        (
            MacComposeOutcome::Ready {
                view,
                feedback,
                alpha_premultiplied: slot_descriptor.alpha_mode == AlphaMode::PreMultiplied,
            },
            true,
        )
    }

    fn invalidate_external_wgpu_context(
        &mut self,
        registry: &Rc<RefCell<ExternalCompositorRegistry>>,
    ) {
        self.wgpu_external_context = None;
        self.wgpu_external_context_generation =
            self.wgpu_external_context_generation.saturating_add(1);
        let new_generation = self.wgpu_external_context_generation;
        let handles = {
            let mut registry = registry.borrow_mut();
            registry.on_context_recreated(new_generation);
            registry.occupied_handles().collect::<Vec<_>>()
        };
        for handle in handles {
            let Some(mut boxed) = registry.borrow_mut().take_compositor(handle) else {
                continue;
            };
            if let Some(compositor) = boxed.downcast_mut::<Box<dyn WgpuExternalCompositor>>() {
                compositor.on_context_recreated(new_generation);
            }
            registry.borrow_mut().put_back_compositor(handle, boxed);
        }
    }
}
