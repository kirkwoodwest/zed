use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
};

use gpui::{
    AlphaMode, Bounds, ContentMask, ExternalCompositorPrimitive, ExternalCompositorRegistry,
    ExternalSlotFormat, ExternalSlotHandle, ScaledPixels,
};
use gpui_wgpu::{
    ExternalComposeOutput, ExternalFrameFeedback, WgpuCompositorBackendCtx, WgpuExternalCompositor,
    wgpu,
};
use windows::Win32::{
    Foundation::HANDLE,
    Graphics::{
        Direct3D11::ID3D11Resource,
        Direct3D11on12::D3D11_RESOURCE_FLAGS,
        Direct3D12::{
            D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATES, ID3D12CommandQueue,
            ID3D12Device, ID3D12Fence,
        },
    },
};

use super::{
    Context, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_ONE, D3D11Renderer, DirectXGlobalElements,
    DirectXRendererDevices, ID3D11ShaderResourceView, Ordering, PipelineState, Result, Scene,
    ShaderModule, create_alpha_blend_state, slice,
};

// Matches wgpu's DX12 mapping of TextureUses::RESOURCE. Leave the resource in
// that state after sampling so subsequent wgpu submissions can transition it.
const SHADER_RESOURCE_STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
);

pub(super) type Outputs = HashMap<ExternalSlotHandle, Option<WrappedOutput>>;

pub(super) struct WrappedOutput {
    source: std::sync::Arc<wgpu::TextureView>,
    feedback: Option<ExternalFrameFeedback>,
    resource: [Option<ID3D11Resource>; 1],
    view: Option<ID3D11ShaderResourceView>,
    premultiplied: bool,
}

#[repr(C)]
struct Sprite {
    bounds: Bounds<ScaledPixels>,
    content_mask: ContentMask<ScaledPixels>,
    alpha_premultiplied: u32,
    padding: [u32; 3],
}

pub(super) struct ExternalCompositor {
    registry: Rc<RefCell<ExternalCompositorRegistry>>,
    pipeline: PipelineState<Sprite>,
    frame_index: u64,
    fence: ID3D12Fence,
    queue: ID3D12CommandQueue,
    last_signaled_fence: u64,
    fence_value: u64,
    pending_frames: VecDeque<(u64, Outputs)>,
}

impl D3D11Renderer {
    /// Returns the per-window producer registry when external composition is enabled.
    pub fn external_compositor_registry(&self) -> Option<Rc<RefCell<ExternalCompositorRegistry>>> {
        Some(self.external.registry.clone())
    }
}

impl ExternalCompositor {
    pub(super) fn new(devices: &DirectXRendererDevices) -> Result<Self> {
        let pipeline = PipelineState::new(
            &devices.device,
            "external compositor",
            ShaderModule::ExternalCompositor,
            1,
            create_alpha_blend_state(&devices.device, D3D11_BLEND_ONE)?,
        )?;
        let fence = unsafe {
            devices
                .external
                .device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
        }
        .context("Creating the external compositor fence")?;
        Ok(Self {
            registry: Rc::new(RefCell::new(ExternalCompositorRegistry::new())),
            pipeline,
            frame_index: 0,
            fence,
            queue: devices.external.queue.clone(),
            last_signaled_fence: 0,
            fence_value: 0,
            pending_frames: VecDeque::new(),
        })
    }

    pub(super) fn recreate(&mut self, devices: &DirectXRendererDevices) -> Result<()> {
        self.wait_until_idle()?;
        let mut replacement = Self::new(devices)?;
        replacement.registry = self.registry.clone();
        let mut registry = replacement.registry.borrow_mut();
        let generation = registry.current_context_generation() + 1;
        registry.on_context_recreated(generation);
        let handles: Vec<_> = registry.occupied_handles().collect();
        drop(registry);
        for handle in handles {
            let compositor = replacement.registry.borrow_mut().take_compositor(handle);
            if let Some(mut compositor) = compositor {
                if let Some(producer) = compositor.downcast_mut::<Box<dyn WgpuExternalCompositor>>()
                {
                    producer.on_context_recreated(generation);
                }
                replacement
                    .registry
                    .borrow_mut()
                    .put_back_compositor(handle, compositor);
            }
        }
        *self = replacement;
        Ok(())
    }

    pub(super) fn compose(
        &mut self,
        scene: &Scene,
        devices: &DirectXRendererDevices,
    ) -> Result<Outputs> {
        self.release_completed_frames();
        if scene.external_compositors.is_empty() {
            return Ok(HashMap::new());
        }

        let context = &devices.external.wgpu;
        anyhow::ensure!(
            !context.device_lost.load(Ordering::Relaxed),
            "External wgpu device lost"
        );
        self.frame_index = self.frame_index.wrapping_add(1);
        let generation = self.registry.borrow().current_context_generation();
        // Feedback can destroy a producer's target. On early return, drop the
        // encoder before rejecting either wrapped or unwrapped frames.
        let mut rejected_feedback = Vec::new();
        let mut outputs = HashMap::new();
        let mut encoder = context
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("GPUI Windows external compositor"),
            });
        for primitive in &scene.external_compositors {
            let handle = primitive.handle;
            let std::collections::hash_map::Entry::Vacant(entry) = outputs.entry(handle) else {
                continue;
            };
            let descriptor = self.registry.borrow().descriptor(handle).cloned();
            let mut ready = None;
            if let Some(descriptor) =
                descriptor.filter(|slot| slot.context_generation == generation)
            {
                let compositor = self.registry.borrow_mut().take_compositor(handle);
                if let Some(mut compositor) = compositor {
                    let output = compositor
                        .downcast_mut::<Box<dyn WgpuExternalCompositor>>()
                        .map(|producer| {
                            producer.compose(
                                handle,
                                &mut WgpuCompositorBackendCtx {
                                    device: context.device.clone(),
                                    queue: context.queue.clone(),
                                    encoder: &mut encoder,
                                    slot_descriptor: descriptor.clone(),
                                    context_generation: generation,
                                    frame_index: self.frame_index,
                                    target_format: wgpu::TextureFormat::Bgra8Unorm,
                                },
                            )
                        });
                    self.registry
                        .borrow_mut()
                        .put_back_compositor(handle, compositor);
                    let frame = match output {
                        Some(ExternalComposeOutput::Ready { view }) => Some((view, None)),
                        Some(ExternalComposeOutput::ReadyWithFeedback { view, feedback }) => {
                            Some((view, Some(feedback)))
                        }
                        Some(ExternalComposeOutput::ContextLost) => {
                            context.device_lost.store(true, Ordering::Relaxed);
                            anyhow::bail!("External compositor reported device loss");
                        }
                        Some(ExternalComposeOutput::NotReady) | None => None,
                    };
                    if let Some((view, feedback)) = frame {
                        match WrappedOutput::new(devices, view, &descriptor) {
                            Ok(mut texture) => {
                                texture.feedback = feedback;
                                ready = Some(texture);
                            }
                            Err(error) => {
                                rejected_feedback.extend(feedback);
                                log::warn!("Cannot wrap compositor slot {handle:?}: {error:#}")
                            }
                        }
                    }
                }
            }
            entry.insert(ready);
        }
        // The producer can submit to the same queue directly or use this encoder.
        // Submit its recorded work and the transition before GPUI samples.
        encoder.transition_resources(
            std::iter::empty(),
            outputs
                .values()
                .flatten()
                .map(|output| wgpu::TextureTransition {
                    texture: output.source.texture(),
                    selector: None,
                    state: wgpu::TextureUses::RESOURCE,
                }),
        );
        context.queue.submit([encoder.finish()]);
        drop(rejected_feedback);
        Ok(outputs)
    }

    pub(super) fn draw(
        &mut self,
        primitives: &[ExternalCompositorPrimitive],
        outputs: &Outputs,
        devices: &DirectXRendererDevices,
        globals: &DirectXGlobalElements,
    ) -> Result<()> {
        let batch = globals
            .batch_params_buffer
            .as_ref()
            .context("Missing batch params buffer")?;
        for primitive in primitives {
            let Some(Some(output)) = outputs.get(&primitive.handle) else {
                continue;
            };
            let sprite = Sprite {
                bounds: primitive.bounds,
                content_mask: primitive.content_mask,
                alpha_premultiplied: u32::from(output.premultiplied),
                padding: [0; 3],
            };
            let context = &devices.device_context;
            self.pipeline
                .update_buffer(&devices.device, context, &[sprite])?;
            unsafe {
                devices
                    .external
                    .on12
                    .AcquireWrappedResources(&output.resource)
            };
            let draw = self.pipeline.draw_range_with_texture(
                context,
                slice::from_ref(&output.view),
                batch,
                slice::from_ref(&globals.sampler),
                0,
                1,
            );
            unsafe {
                devices
                    .external
                    .on12
                    .ReleaseWrappedResources(&output.resource)
            };
            draw?;
            if let Some(feedback) = &output.feedback {
                feedback.accept();
            }
        }
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        devices: &DirectXRendererDevices,
        mut outputs: Outputs,
    ) -> Result<()> {
        // A failed draw may leave callbacks pending. Resolve them while this
        // frame is on the renderer thread, before queuing its texture resources.
        for output in outputs.values_mut().flatten() {
            drop(output.feedback.take());
        }
        if outputs.values().any(Option::is_some) {
            // Flush the 11On12 releases onto the shared queue before signaling.
            // Keep both the wgpu allocation and D3D11 wrapper until sampling ends.
            self.fence_value += 1;
            self.pending_frames.push_back((self.fence_value, outputs));
            unsafe {
                devices.device_context.Flush();
                if let Err(error) = self.queue.Signal(&self.fence, self.fence_value) {
                    devices
                        .external
                        .wgpu
                        .device_lost
                        .store(true, Ordering::Relaxed);
                    return Err(error).context("Signaling the external compositor fence");
                }
            }
            self.last_signaled_fence = self.fence_value;
        }
        Ok(())
    }

    pub(super) fn mark_scene_processed(&mut self, scene: &Scene) {
        let mut registry = self.registry.borrow_mut();
        for primitive in &scene.external_compositors {
            registry.mark_processed(primitive.handle);
        }
        registry.drain_pending_removals();
    }

    fn release_completed_frames(&mut self) {
        let completed = unsafe { self.fence.GetCompletedValue() };
        while self
            .pending_frames
            .front()
            .is_some_and(|(value, _)| *value <= completed)
        {
            self.pending_frames.pop_front();
        }
    }

    pub(super) fn wait_until_idle(&mut self) -> Result<()> {
        self.release_completed_frames();
        if let Some((value, _)) = self.pending_frames.back() {
            if *value > self.last_signaled_fence {
                // A signal can fail as a device goes away. Retry before waiting
                // so teardown never waits for a value that was not scheduled.
                unsafe { self.queue.Signal(&self.fence, *value) }
                    .context("Signaling the final Windows compositor fence")?;
            }
            unsafe { self.fence.SetEventOnCompletion(*value, HANDLE::default()) }
                .context("Waiting for Windows compositor sampling to finish")?;
            self.pending_frames.clear();
        }
        Ok(())
    }
}

impl WrappedOutput {
    fn new(
        devices: &DirectXRendererDevices,
        source: std::sync::Arc<wgpu::TextureView>,
        descriptor: &gpui::ExternalSlotDescriptor,
    ) -> Result<Self> {
        let texture = source.texture();
        anyhow::ensure!(
            descriptor.format == ExternalSlotFormat::Rgba8Unorm
                && descriptor.sample_count == 1
                && texture.format() == wgpu::TextureFormat::Rgba8Unorm
                && texture.sample_count() == 1
                && texture.width() == descriptor.width
                && texture.height() == descriptor.height
                && texture.depth_or_array_layers() == 1
                && texture.mip_level_count() == 1
                && texture
                    .usage()
                    .contains(wgpu::TextureUsages::TEXTURE_BINDING),
            "Expected a single-sample RGBA8 slot texture with matching dimensions"
        );
        let hal = unsafe { texture.as_hal::<wgpu::hal::api::Dx12>() }
            .context("External texture is not backed by DX12")?;
        let raw = unsafe { hal.raw_resource() };
        let mut owner: Option<ID3D12Device> = None;
        unsafe { raw.GetDevice(&mut owner) }.context("Querying the DX12 texture's device")?;
        anyhow::ensure!(
            owner.as_ref() == Some(&devices.external.device),
            "External texture belongs to a different DX12 device"
        );
        let flags = D3D11_RESOURCE_FLAGS {
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let mut resource = None;
        unsafe {
            devices.external.on12.CreateWrappedResource(
                raw,
                &flags,
                SHADER_RESOURCE_STATE,
                SHADER_RESOURCE_STATE,
                &mut resource,
            )?;
        }
        let resource: ID3D11Resource = resource.context("Missing wrapped D3D11 resource")?;
        let mut view = None;
        unsafe {
            devices
                .device
                .CreateShaderResourceView(&resource, None, Some(&mut view))?
        };
        anyhow::ensure!(view.is_some(), "Missing wrapped D3D11 shader resource view");
        drop(hal);
        Ok(Self {
            source,
            feedback: None,
            resource: [Some(resource)],
            view,
            premultiplied: descriptor.alpha_mode == AlphaMode::PreMultiplied,
        })
    }
}
