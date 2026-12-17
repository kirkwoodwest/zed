use gpui::{
    ExternalCompositorError, ExternalCompositorRegistry, ExternalSlotDescriptor, ExternalSlotHandle,
};
use parking_lot::Mutex;
use std::{cell::RefCell, fmt, rc::Rc, sync::Arc};

/// Outcome of a single [`WgpuExternalCompositor::compose`] call.
#[derive(Debug)]
pub enum ExternalComposeOutput {
    /// A frame is ready this call and should be drawn into the slot's bounds.
    Ready {
        /// The view containing this frame's composited content.
        view: Arc<wgpu::TextureView>,
    },
    /// A frame with a callback for the backend's sampling decision.
    ReadyWithFeedback {
        /// The view containing this frame's composited content.
        view: Arc<wgpu::TextureView>,
        /// The callback for this produced frame.
        feedback: ExternalFrameFeedback,
    },
    /// No frame is ready yet; the backend draws the slot's fallback color (if any)
    /// instead.
    NotReady,
    /// The graphics context was lost. The caller should invalidate the slot and
    /// schedule device recovery.
    ContextLost,
}

impl ExternalComposeOutput {
    /// Returns a frame and registers a one-shot callback for its sampling outcome.
    ///
    /// The backend invokes the callback on the renderer thread. Signal a waiting
    /// task from the callback to schedule application updates.
    pub fn ready_with_feedback(
        view: Arc<wgpu::TextureView>,
        callback: impl FnOnce(ExternalFrameOutcome) + Send + 'static,
    ) -> Self {
        Self::ReadyWithFeedback {
            view,
            feedback: ExternalFrameFeedback::new(callback),
        }
    }
}

/// The backend's decision about a single produced frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalFrameOutcome {
    /// The backend acquired and encoded the texture for sampling. Submission,
    /// GPU completion and presentation may follow separately.
    Accepted,
    /// The backend did not encode the texture for sampling.
    Rejected,
}

/// A one-shot sampling callback owned by a single compose output.
/// Dropping it before acceptance reports rejection.
pub struct ExternalFrameFeedback(Mutex<Option<OutcomeCallback>>);

type OutcomeCallback = Box<dyn FnOnce(ExternalFrameOutcome) + Send>;

impl ExternalFrameFeedback {
    fn new(callback: impl FnOnce(ExternalFrameOutcome) + Send + 'static) -> Self {
        Self(Mutex::new(Some(Box::new(callback))))
    }

    /// Completes this frame's feedback after encoding its native draw.
    pub fn accept(&self) {
        let callback = self.0.lock().take();
        if let Some(callback) = callback {
            callback(ExternalFrameOutcome::Accepted);
        }
    }
}

impl fmt::Debug for ExternalFrameFeedback {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExternalFrameFeedback")
            .finish_non_exhaustive()
    }
}

impl Drop for ExternalFrameFeedback {
    fn drop(&mut self) {
        if let Some(callback) = self.0.get_mut().take() {
            callback(ExternalFrameOutcome::Rejected);
        }
    }
}

/// Implemented by an external, backend-specific renderer (e.g. a wgpu-based 3D
/// renderer) that composites into a slot registered with a
/// [`ExternalCompositorRegistry`] via [`register_external_compositor`].
///
/// This trait has no `Send` bound: implementors live on the window's event loop
/// thread, alongside the [`ExternalCompositorRegistry`], which is shared as
/// `Rc<RefCell<_>>`.
///
/// Unlike the backend-neutral `gpui` core (which stores a slot's compositor as an
/// opaque `Box<dyn Any>`), this trait's `compose` method takes a concretely-typed,
/// genuinely lifetime-scoped `&mut WgpuCompositorBackendCtx<'_>` — no `unsafe`
/// lifetime erasure is involved anywhere in this path.
pub trait WgpuExternalCompositor: 'static {
    /// Called by the backend at a controlled point in the frame (with a live GPU
    /// command encoder in hand, before the frame is submitted).
    fn compose(
        &mut self,
        slot: ExternalSlotHandle,
        ctx: &mut WgpuCompositorBackendCtx<'_>,
    ) -> ExternalComposeOutput;

    /// Called after the graphics context has been recreated (e.g. device-lost
    /// recovery), once per real device recreation, for every slot that was occupied
    /// at the time (see `WgpuRenderer::recover`). The handle this compositor was
    /// registered under is now stale (see
    /// [`ExternalCompositorRegistry::is_valid`]); the implementor should drop GPU
    /// resources tied to the old context. The default implementation does nothing.
    fn on_context_recreated(&mut self, _new_generation: u64) {}
}

/// Registers `compositor` with `registry`, double-boxing it into the
/// `Box<dyn Any>` the backend-neutral [`ExternalCompositorRegistry`] stores slot
/// compositors as: `Box::new(Box::new(compositor) as Box<dyn WgpuExternalCompositor>)
/// as Box<dyn Any>`. A single `downcast_mut::<Box<dyn WgpuExternalCompositor>>()`
/// (see `WgpuRenderer::compose_external_compositors`) then recovers a concrete trait
/// object, without ever needing to erase the non-`'static` lifetimes
/// [`WgpuCompositorBackendCtx`] carries (e.g. its frame-scoped `encoder`) through
/// `Any`.
pub fn register_external_compositor(
    registry: &Rc<RefCell<ExternalCompositorRegistry>>,
    descriptor: ExternalSlotDescriptor,
    compositor: impl WgpuExternalCompositor,
) -> Result<ExternalSlotHandle, ExternalCompositorError> {
    let boxed: Box<dyn WgpuExternalCompositor> = Box::new(compositor);
    registry.borrow_mut().register(descriptor, Box::new(boxed))
}

/// Backend-specific context handed to [`WgpuExternalCompositor::compose`] by this
/// wgpu render backend. Every field here is either an owned `Arc` clone or a
/// genuine, non-`'static` borrow scoped to the `compose` call it was created for:
/// there is no `dyn Any` involved on this path (that erasure only happens once,
/// around the *outer* `Box<dyn WgpuExternalCompositor>` stored in the registry —
/// see [`register_external_compositor`]), so `'a` is a real lifetime the compiler
/// enforces, not merely a documented contract.
pub struct WgpuCompositorBackendCtx<'a> {
    /// The shared wgpu device. Compositors may use this to create textures, buffers,
    /// or pipelines tied to the same device as the rest of the frame. An `Arc` clone
    /// (not a borrow) so that holding onto it beyond `compose` is safe, even though
    /// doing so is not the intended usage.
    pub device: Arc<wgpu::Device>,
    /// The shared wgpu queue, e.g. for uploads outside of `encoder`. An `Arc` clone,
    /// for the same reason as `device`.
    pub queue: Arc<wgpu::Queue>,
    /// The command encoder for the frame currently being drawn. Compositors that
    /// need to record GPU work ahead of composition (e.g. rendering into their own
    /// offscreen texture) can do so here, so that work lands in the same submission
    /// as the rest of the frame. Unlike `device`/`queue`, this is a genuine
    /// frame-scoped borrow: do not retain it past `compose`.
    pub encoder: &'a mut wgpu::CommandEncoder,
    /// The slot descriptor currently registered for this handle. Compositors should
    /// treat `width`/`height` as the authoritative device-texel size for
    /// size-dependent render targets and recreate those resources when it changes.
    pub slot_descriptor: ExternalSlotDescriptor,
    /// The renderer's current graphics context generation (see
    /// [`ExternalCompositorRegistry::current_context_generation`] and
    /// [`GpuContext`]/`SharedGpuContext`, which is this value's single source of
    /// truth across every window sharing the same device). Compositors compare this
    /// against the generation they last registered under to detect that they must
    /// re-register (see [`WgpuExternalCompositor::on_context_recreated`]).
    pub context_generation: u64,
    /// A backend-local, monotonically increasing frame index, incremented once per
    /// `WgpuRenderer::draw` call. This is *not* the same counter as
    /// [`gpui::Window::frame_counter`]; it exists purely for the compositor's own
    /// bookkeeping (e.g. resource aging, throttling). The registry's frame-in-flight
    /// tracking does not depend on it (see [`ExternalCompositorRegistry::mark_processed`]).
    pub frame_index: u64,
    /// The pixel format of the window's swapchain surface. Informational only:
    /// composited views are sampled (not rendered into) by this backend, so they
    /// need not match this format.
    pub target_format: wgpu::TextureFormat,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampled_frame_reports_acceptance_once() {
        let outcome = Arc::new(Mutex::new(None));
        let feedback = ExternalFrameFeedback::new({
            let outcome = Arc::clone(&outcome);
            move |value| assert_eq!(outcome.lock().replace(value), None)
        });
        feedback.accept();
        feedback.accept();
        drop(feedback);
        assert_eq!(*outcome.lock(), Some(ExternalFrameOutcome::Accepted));
    }

    #[test]
    fn discarded_frame_reports_rejection() {
        let outcome = Arc::new(Mutex::new(None));
        let feedback = ExternalFrameFeedback::new({
            let outcome = Arc::clone(&outcome);
            move |value| assert_eq!(outcome.lock().replace(value), None)
        });
        assert_eq!(*outcome.lock(), None);
        drop(feedback);
        assert_eq!(*outcome.lock(), Some(ExternalFrameOutcome::Rejected));
    }
}
