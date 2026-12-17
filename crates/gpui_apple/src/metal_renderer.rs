#[cfg(target_os = "macos")]
use crate::external_compositor::{ExternalComposition, MacComposeOutcome};
#[cfg(target_os = "macos")]
use gpui::{ExternalCompositorPrimitive, ExternalCompositorRegistry, ExternalSlotHandle};
#[cfg(target_os = "macos")]
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use crate::metal_atlas::MetalAtlas;
use anyhow::{Context as _, Result};
use block2::RcBlock;
use gpui::{
    AtlasTextureId, BackdropBlur, Bounds, ContentMask, Corners, DevicePixels, PaintSurface,
    PaintedPath, PrimitiveBatch, ScaledPixels, Scene, Size, quad_depth, quad_depth_scale, size,
};
#[cfg(target_os = "macos")]
use gpui_wgpu::{ExternalFrameFeedback, wgpu};
#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
use image::RgbaImage;
use objc2::{Message, rc::Retained, runtime::ProtocolObject};
use objc2_core_foundation::{CFRetained, CGSize};
use objc2_core_graphics::{CGColorSpace, kCGColorSpaceDisplayP3};
use objc2_core_video::{
    CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture, CVPixelBufferGetHeight,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferGetWidthOfPlane, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, kCVReturnSuccess,
};
use objc2_foundation::{NSRange, NSString};
#[cfg(any(test, feature = "bench-support"))]
use objc2_metal::MTLCommandBufferStatus;
#[cfg(target_os = "macos")]
use objc2_metal::MTLCopyAllDevices;
#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
use objc2_metal::MTLRegion;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBlitCommandEncoder, MTLBuffer, MTLClearColor,
    MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLCompareFunction,
    MTLCreateSystemDefaultDevice, MTLDepthStencilDescriptor, MTLDepthStencilState, MTLDevice,
    MTLDrawable, MTLGPUFamily, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat,
    MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLResourceOptions, MTLSize,
    MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
use parking_lot::Mutex;

#[cfg(feature = "bench-support")]
use std::collections::VecDeque;
use std::{cell::Cell, mem, mem::MaybeUninit, ops::Range, ptr, slice, sync::Arc};

#[cfg(not(feature = "runtime_shaders"))]
const SHADERS_METALLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/shaders.metallib"));
#[cfg(feature = "runtime_shaders")]
const SHADERS_SOURCE_FILE: &str = include_str!(concat!(env!("OUT_DIR"), "/stitched_shaders.metal"));
/// Metal requires the offset a buffer is bound at to be 256-byte aligned.
const INSTANCE_BUFFER_ALIGNMENT: usize = 256;
const MAX_INSTANCE_BUFFER_SIZE: usize = 256 * 1024 * 1024;

pub type Context = Arc<Mutex<InstanceBufferPool>>;
pub type Renderer = MetalRenderer;

pub fn new_renderer(
    context: self::Context,
    transparent: bool,
    use_display_p3: bool,
) -> Result<Renderer> {
    MetalRenderer::new(context, transparent, use_display_p3)
}

pub struct InstanceBufferPool {
    buffer_size: usize,
    buffers: Vec<InstanceBuffer>,
}

impl Default for InstanceBufferPool {
    fn default() -> Self {
        Self {
            buffer_size: 2 * 1024 * 1024,
            buffers: Vec::new(),
        }
    }
}

struct InstanceBuffer {
    metal_buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    size: usize,
}

// SAFETY: Each buffer has one CPU writer and returns to the mutex-protected pool only after GPU completion.
unsafe impl Send for InstanceBuffer {}

impl InstanceBufferPool {
    pub(crate) fn reset(&mut self, buffer_size: usize) {
        self.buffer_size = buffer_size;
        self.buffers.clear();
    }

    fn acquire(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        unified_memory: bool,
    ) -> Result<InstanceBuffer> {
        if let Some(buffer) = self.buffers.pop() {
            return Ok(buffer);
        }
        let options = if unified_memory {
            MTLResourceOptions::StorageModeShared
                // Buffers are write only which can benefit from the combined cache
                // https://developer.apple.com/documentation/metal/mtlresourceoptions/cpucachemodewritecombined
                | MTLResourceOptions::CPUCacheModeWriteCombined
        } else {
            MTLResourceOptions::StorageModeManaged
        };
        let buffer = device
            .newBufferWithLength_options(self.buffer_size, options)
            .with_context(|| format!("allocating {}-byte instance buffer", self.buffer_size))?;
        Ok(InstanceBuffer {
            metal_buffer: buffer,
            size: self.buffer_size,
        })
    }

    fn release(&mut self, buffer: InstanceBuffer) {
        if buffer.size == self.buffer_size {
            self.buffers.push(buffer)
        }
    }
}

pub struct MetalRenderer {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    layer: Option<Retained<CAMetalLayer>>,
    is_apple_gpu: bool,
    is_unified_memory: bool,
    presents_with_transaction: bool,
    /// For headless rendering, tracks whether output should be opaque
    opaque: bool,
    /// Whether the last scene drawn to the layer let native views show through it.
    shows_native_views: bool,
    command_queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    path_tiles_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    shadows_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    quads_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    opaque_quads_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    underlines_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    monochrome_sprites_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    polychrome_sprites_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    surfaces_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    native_views_pipeline_state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    #[cfg(target_os = "macos")]
    external_compositor_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    #[cfg(target_os = "macos")]
    external_composition: ExternalComposition,
    depth_write_state: Retained<ProtocolObject<dyn MTLDepthStencilState>>,
    depth_test_state: Retained<ProtocolObject<dyn MTLDepthStencilState>>,
    depth_texture: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
    backdrop: MetalBackdrop,
    instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>,
    sprite_atlas: Arc<MetalAtlas>,
    core_video_texture_cache: CFRetained<CVMetalTextureCache>,
    /// Offscreen render target reused across `render_scene` calls when
    /// rendering headlessly without reading pixels back.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    headless_render_target: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
}

impl MetalRenderer {
    /// Creates a new MetalRenderer with a CAMetalLayer for window-based rendering.
    pub fn new(
        instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>,
        transparent: bool,
        use_display_p3: bool,
    ) -> Result<Self> {
        let device = Self::create_device()?;
        let layer = CAMetalLayer::new();
        Self::configure_layer(&layer, &device, transparent, use_display_p3);
        Self::new_internal(device, Some(layer), !transparent, instance_buffer_pool)
    }

    /// Creates a renderer for a CAMetalLayer owned by a platform view, such as
    /// the backing layer UIKit creates for a view whose `layerClass` is
    /// `CAMetalLayer`. The renderer retains the layer.
    pub fn from_layer(
        instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>,
        layer: &CAMetalLayer,
        transparent: bool,
    ) -> Result<Self> {
        let device = Self::create_device()?;
        let layer = layer.retain();
        Self::configure_layer(&layer, &device, transparent, false);
        Self::new_internal(device, Some(layer), !transparent, instance_buffer_pool)
    }

    fn configure_layer(
        layer: &CAMetalLayer,
        device: &ProtocolObject<dyn MTLDevice>,
        transparent: bool,
        use_display_p3: bool,
    ) {
        layer.setDevice(Some(device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        if use_display_p3 {
            // SAFETY: The constant is extern, from Core Graphics
            let display_p3_name = unsafe { kCGColorSpaceDisplayP3 };
            if let Some(display_p3_color_space) = CGColorSpace::with_name(Some(display_p3_name)) {
                layer.setColorspace(Some(&display_p3_color_space));
            } else {
                log::error!("unable to create the Display P3 color space");
            }
        }
        // Support direct-to-display rendering if the window is not transparent
        // https://developer.apple.com/documentation/metal/managing-your-game-window-for-metal-in-macos
        layer.setOpaque(!transparent);
        layer.setMaximumDrawableCount(3);
        // Allow texture reading for visual tests and UI automation screenshots
        // (captures without ScreenCaptureKit). Only debug builds pay the
        // presentation cost, even when `test-support` is compiled in.
        #[cfg(all(feature = "test-support", debug_assertions))]
        layer.setFramebufferOnly(false);
        layer.setNeedsDisplayOnBoundsChange(true);
        // UIKit sizes a view's backing layer itself; only AppKit-hosted
        // layers need to track their superlayer's bounds.
        #[cfg(target_os = "macos")]
        layer.setAutoresizingMask(
            objc2_quartz_core::CAAutoresizingMask::LayerWidthSizable
                | objc2_quartz_core::CAAutoresizingMask::LayerHeightSizable,
        );
    }

    /// Creates a new headless MetalRenderer for offscreen rendering without a window.
    ///
    /// This renderer can render scenes to images without requiring a CAMetalLayer,
    /// window, or AppKit. Use `render_scene_to_image()` to render scenes.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    pub fn new_headless(instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>) -> Result<Self> {
        let device = Self::create_device()?;
        Self::new_internal(device, None, true, instance_buffer_pool)
    }

    #[cfg(target_os = "macos")]
    fn create_device() -> Result<Retained<ProtocolObject<dyn MTLDevice>>> {
        // Prefer low‐power integrated GPUs on Intel Mac. On Apple
        // Silicon, there is only ever one GPU, so this is equivalent to
        // `metal::Device::system_default()`.
        if let Some(device) = MTLCopyAllDevices()
            .iter()
            .min_by_key(|device| (device.isRemovable(), !device.isLowPower()))
        {
            Ok(device)
        } else {
            // For some reason `all()` can return an empty list, see https://github.com/zed-industries/zed/issues/37689
            // In that case, we fall back to the system default device.
            log::error!(
                "Unable to enumerate Metal devices; attempting to use system default device"
            );
            Self::system_default_device()
        }
    }

    #[cfg(target_os = "ios")]
    fn create_device() -> Result<Retained<ProtocolObject<dyn MTLDevice>>> {
        Self::system_default_device()
    }

    fn system_default_device() -> Result<Retained<ProtocolObject<dyn MTLDevice>>> {
        MTLCreateSystemDefaultDevice().context("accessing a compatible Metal device")
    }

    fn new_internal(
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        layer: Option<Retained<CAMetalLayer>>,
        opaque: bool,
        instance_buffer_pool: Arc<Mutex<InstanceBufferPool>>,
    ) -> Result<Self> {
        #[cfg(feature = "runtime_shaders")]
        let library = device
            .newLibraryWithSource_options_error(
                &NSString::from_str(SHADERS_SOURCE_FILE),
                Some(&objc2_metal::MTLCompileOptions::new()),
            )
            .context("building Metal library")?;
        #[cfg(not(feature = "runtime_shaders"))]
        let library = device
            .newLibraryWithData_error(&dispatch2::DispatchData::from_static_bytes(
                SHADERS_METALLIB,
            ))
            .context("loading Metal library")?;

        // Shared memory can be used only if CPU and GPU share the same memory space.
        // https://developer.apple.com/documentation/metal/setting-resource-storage-modes
        // iOS does not support managed resources. Its simulator may report a
        // non-unified host GPU even though resources must still use shared storage.
        let is_unified_memory = cfg!(target_os = "ios") || device.hasUnifiedMemory();
        // Only Apple GPUs can create shared-storage textures on macOS.
        // https://developer.apple.com/documentation/metal/mtlgpufamily
        let is_apple_gpu = device.supportsFamily(MTLGPUFamily::Apple1);

        let path_tiles_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "path_tiles",
            "path_tile_vertex",
            "path_tile_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let shadows_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "shadows",
            "shadow_vertex",
            "shadow_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let quads_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "quads",
            "quad_vertex",
            "quad_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let opaque_quads_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "opaque_quads",
            "opaque_quad_vertex",
            "opaque_quad_fragment",
            MTLPixelFormat::BGRA8Unorm,
            false,
        )?;
        let underlines_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "underlines",
            "underline_vertex",
            "underline_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let monochrome_sprites_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "monochrome_sprites",
            "monochrome_sprite_vertex",
            "monochrome_sprite_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let polychrome_sprites_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "polychrome_sprites",
            "polychrome_sprite_vertex",
            "polychrome_sprite_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        let surfaces_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "surfaces",
            "surface_vertex",
            "surface_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
        )?;
        // Blending is off so that the transparent output replaces what was drawn beneath it.
        let native_views_pipeline_state = build_pipeline_state(
            &device,
            &library,
            "native_views",
            "native_view_vertex",
            "native_view_fragment",
            MTLPixelFormat::BGRA8Unorm,
            false,
        )?;

        #[cfg(target_os = "macos")]
        let external_compositor_pipeline = build_pipeline_state_with_source_blend(
            &device,
            &library,
            "external_compositor",
            "external_compositor_vertex",
            "external_compositor_fragment",
            MTLPixelFormat::BGRA8Unorm,
            true,
            MTLBlendFactor::One,
        )?;
        let depth_write_state = build_depth_stencil_state(&device, true)?;
        let depth_test_state = build_depth_stencil_state(&device, false)?;

        let command_queue = device.newCommandQueue().context("creating command queue")?;
        let supports_shared_storage = cfg!(target_os = "ios") || is_apple_gpu;
        #[expect(
            clippy::arc_with_non_send_sync,
            reason = "PlatformWindow::sprite_atlas requires Arc, not Send or Sync"
        )]
        let sprite_atlas = Arc::new(MetalAtlas::new(device.clone(), supports_shared_storage));
        let mut cache = ptr::null_mut();
        // SAFETY: The output pointer is writable and both optional attribute dictionaries are absent.
        let status = unsafe {
            CVMetalTextureCache::create(None, None, &device, None, ptr::NonNull::from(&mut cache))
        };
        anyhow::ensure!(
            status == kCVReturnSuccess,
            "creating CoreVideo Metal texture cache: status {status}"
        );
        let cache = ptr::NonNull::new(cache).context("retrieving CoreVideo Metal texture cache")?;
        // SAFETY: The successful create call transfers ownership of this non-null cache.
        let core_video_texture_cache = unsafe { CFRetained::from_raw(cache) };

        Ok(Self {
            device,
            layer,
            presents_with_transaction: false,
            is_apple_gpu,
            is_unified_memory,
            opaque,
            shows_native_views: false,
            command_queue,
            path_tiles_pipeline_state,
            shadows_pipeline_state,
            quads_pipeline_state,
            opaque_quads_pipeline_state,
            underlines_pipeline_state,
            monochrome_sprites_pipeline_state,
            polychrome_sprites_pipeline_state,
            surfaces_pipeline_state,
            native_views_pipeline_state,
            #[cfg(target_os = "macos")]
            external_compositor_pipeline,
            #[cfg(target_os = "macos")]
            external_composition: ExternalComposition::default(),
            depth_write_state,
            depth_test_state,
            depth_texture: None,
            backdrop: MetalBackdrop {
                library,
                pipelines: None,
                scratch: None,
                scene_target: None,
                #[cfg(test)]
                fail_scratch_allocation: false,
                #[cfg(test)]
                fail_filter_encoder: false,
            },
            instance_buffer_pool,
            sprite_atlas,
            core_video_texture_cache,
            #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
            headless_render_target: None,
        })
    }

    pub fn layer(&self) -> Option<&CAMetalLayer> {
        self.layer.as_deref()
    }

    pub fn layer_ptr(&self) -> *mut CAMetalLayer {
        self.layer
            .as_ref()
            .map(|layer| Retained::as_ptr(layer).cast_mut())
            .unwrap_or(ptr::null_mut())
    }

    pub fn sprite_atlas(&self) -> &Arc<MetalAtlas> {
        &self.sprite_atlas
    }

    pub fn presents_with_transaction(&self) -> bool {
        self.presents_with_transaction
    }

    pub fn set_presents_with_transaction(&mut self, presents_with_transaction: bool) {
        self.presents_with_transaction = presents_with_transaction;
        if let Some(layer) = &self.layer {
            layer.setPresentsWithTransaction(presents_with_transaction);
        }
    }

    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        if let Some(layer) = &self.layer {
            layer.setDrawableSize(CGSize::new(size.width.0 as f64, size.height.0 as f64));
        }
    }

    pub fn update_transparency(&mut self, transparent: bool) {
        self.opaque = !transparent;
        if let Some(layer) = &self.layer {
            layer.setOpaque(self.opaque && !self.shows_native_views);
        }
    }

    pub fn destroy(&self) {
        // nothing to do
    }

    pub fn draw(&mut self, scene: &Scene) {
        let layer = match &self.layer {
            Some(l) => l.clone(),
            None => {
                log::error!(
                    "draw() called on headless renderer - use render_scene_to_image() instead"
                );
                return;
            }
        };
        // Native views sit beneath the layer, so it can only be opaque, and
        // eligible for direct-to-display presentation, while none are showing.
        let shows_native_views = !scene.native_views.is_empty();
        if shows_native_views != self.shows_native_views {
            self.shows_native_views = shows_native_views;
            layer.setOpaque(self.opaque && !shows_native_views);
        }
        let Some(drawable) = layer.nextDrawable() else {
            log::error!(
                "failed to retrieve next drawable, drawable size: {:?}",
                layer.drawableSize()
            );
            return;
        };
        // The drawable was sized when the layer handed it out, which can be
        // before a resize the layer has since taken.
        let texture = drawable.texture();
        let viewport_size: Size<DevicePixels> = size(
            (texture.width() as i32).into(),
            (texture.height() as i32).into(),
        );

        let command_buffer = match self.render_frame(scene, &drawable.texture(), viewport_size) {
            Ok(command_buffer) => command_buffer,
            Err(error) => {
                log::error!("failed to render: {error:#}");
                #[cfg(target_os = "macos")]
                self.mark_external_scene_processed(scene);
                return;
            }
        };

        if self.presents_with_transaction {
            command_buffer.commit();
            command_buffer.waitUntilScheduled();
            drawable.present();
        } else {
            command_buffer.presentDrawable(ProtocolObject::from_ref(&*drawable));
            command_buffer.commit();
        }
        #[cfg(target_os = "macos")]
        self.mark_external_scene_processed(scene);
    }

    #[cfg(target_os = "macos")]
    fn mark_external_scene_processed(&self, scene: &Scene) {
        let mut registry = self.external_composition.registry.borrow_mut();
        for primitive in &scene.external_compositors {
            registry.mark_processed(primitive.handle);
        }
        registry.drain_pending_removals();
    }

    #[cfg(target_os = "macos")]
    pub fn external_compositor_registry(&self) -> Rc<RefCell<ExternalCompositorRegistry>> {
        self.external_composition.registry.clone()
    }

    fn render_frame(
        &mut self,
        scene: &Scene,
        texture: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
    ) -> Result<Retained<ProtocolObject<dyn MTLCommandBuffer>>> {
        let mut backdrop = if cfg!(target_os = "macos") && scene.has_backdrop_blur() {
            match self.backdrop.prepare(&self.device, scene, texture) {
                Ok(backdrop) => backdrop,
                Err(error) => {
                    log::warn!("skipping Metal backdrop blur: {error:#}");
                    None
                }
            }
        } else {
            None
        };
        #[cfg(target_os = "macos")]
        let mut external_outcomes = None;
        let (command_buffer, writer, surface_textures) = loop {
            let fallback = if backdrop.is_none() {
                scene.rebuild_without_backdrop_blur()
            } else {
                None
            };
            let scene = fallback.as_ref().unwrap_or(scene);
            let mut writer = InstanceBufferWriter::new(
                &self.device,
                &self.instance_buffer_pool,
                self.is_unified_memory,
            )?;
            let instance_bindings = write_instances(scene, &mut writer).with_context(|| {
                format!(
                    "writing instance data: {} paths, {} shadows, {} quads, {} underlines, {} mono, {} poly, {} surfaces",
                    scene.paths.len(),
                    scene.shadows.len(),
                    scene.quads.len(),
                    scene.underlines.len(),
                    scene.monochrome_sprites.len(),
                    scene.polychrome_sprites.len(),
                    scene.surfaces.len(),
                )
            })?;
            #[cfg(target_os = "macos")]
            let outcomes = external_outcomes
                .get_or_insert_with(|| self.external_composition.compose(scene, &self.device));
            let mut surface_textures = Vec::new();
            match self.draw_primitives_to_texture(
                scene,
                backdrop.as_ref(),
                &instance_bindings,
                texture,
                viewport_size,
                &mut surface_textures,
                #[cfg(target_os = "macos")]
                outcomes,
            ) {
                Ok(command_buffer) => break (command_buffer, writer, surface_textures),
                Err(SceneEncodingError::Backdrop(error)) if backdrop.is_some() => {
                    log::warn!("skipping Metal backdrop blur: {error:#}");
                    // The failed buffer was never submitted. Rebuild the ordinary
                    // order before uploading again and reuse the producer outcomes.
                    drop(instance_bindings);
                    writer.discard();
                    backdrop = None;
                }
                Err(error) => return Err(error.into()),
            }
        };

        let instance_buffer_pool = self.instance_buffer_pool.clone();
        let atlas_frame = self.sprite_atlas.begin_frame();
        // The native command buffer can outlive both the window and its slot registry.
        #[cfg(target_os = "macos")]
        let external_views: Vec<_> = external_outcomes
            .into_iter()
            .flat_map(HashMap::into_values)
            .filter_map(|outcome| match outcome {
                MacComposeOutcome::Ready { view, .. } => Some(view),
                MacComposeOutcome::Skipped => None,
            })
            .collect();
        #[cfg(not(target_os = "macos"))]
        let external_views = ();
        let frame_resources = Cell::new(Some((
            writer.finish(),
            surface_textures,
            atlas_frame,
            external_views,
        )));
        let block = RcBlock::new(
            move |_: ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                if let Some((
                    instance_buffer,
                    _surface_textures,
                    atlas_frame,
                    _external_views,
                )) =
                    frame_resources.take()
                {
                    drop(atlas_frame);
                    instance_buffer_pool.lock().release(instance_buffer);
                }
            },
        );
        // SAFETY: Metal copies the live block and invokes it once after this frame completes.
        // Its captures own the frame resources and use the pool mutex when returning the buffer.
        unsafe {
            command_buffer.addCompletedHandler(RcBlock::as_ptr(&block));
        }

        Ok(command_buffer)
    }

    /// Renders the scene to a texture and returns the pixel data as an RGBA image.
    /// This does not present the frame to screen - useful for visual testing
    /// where we want to capture what would be rendered without displaying it.
    ///
    /// Note: This requires a layer-backed renderer. For headless rendering,
    /// use `render_scene_to_image()` instead.
    #[cfg(any(test, feature = "test-support"))]
    pub fn render_to_image(&mut self, scene: &Scene) -> Result<RgbaImage> {
        let layer = self
            .layer
            .clone()
            .ok_or_else(|| anyhow::anyhow!("render_to_image requires a layer-backed renderer"))?;
        let viewport_size = layer.drawableSize();
        let viewport_size: Size<DevicePixels> = size(
            (viewport_size.width.ceil() as i32).into(),
            (viewport_size.height.ceil() as i32).into(),
        );
        // Taking a drawable would cost the window one of its few drawables,
        // so render into a texture we own.
        self.render_offscreen(scene, viewport_size)
    }

    /// Renders a scene to an image without requiring a window or CAMetalLayer.
    ///
    /// This is the primary method for headless rendering. It creates an offscreen
    /// texture, renders the scene to it, and returns the pixel data as an RGBA image.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    pub fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<RgbaImage> {
        if size.width.0 <= 0 || size.height.0 <= 0 {
            anyhow::bail!("Invalid size for render_scene_to_image: {:?}", size);
        }

        // Headless callers do not have a Cocoa event-loop pool to release
        // autoreleased command buffers and render-pass descriptors.
        objc2::rc::autoreleasepool(|_| self.render_offscreen(scene, size))
    }

    /// Renders a scene into a new offscreen texture of `size` and reads it
    /// back, without presenting anything.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    fn render_offscreen(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<RgbaImage> {
        if size.width.0 <= 0 || size.height.0 <= 0 {
            anyhow::bail!("Invalid size for render_offscreen: {:?}", size);
        }

        let texture_descriptor = MTLTextureDescriptor::new();
        // SAFETY: The dimensions are positive and this descriptor creates a 2D texture.
        unsafe {
            texture_descriptor.setWidth(size.width.0 as usize);
            texture_descriptor.setHeight(size.height.0 as usize);
        }
        texture_descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        texture_descriptor.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
        // Like the atlas, only Apple GPUs can create shared textures on macOS;
        // Intel Macs cannot, even with unified memory. iOS has no managed storage.
        let uses_shared_storage = cfg!(target_os = "ios") || self.is_apple_gpu;
        texture_descriptor.setStorageMode(if uses_shared_storage {
            MTLStorageMode::Shared
        } else {
            MTLStorageMode::Managed
        });
        let target_texture = self
            .device
            .newTextureWithDescriptor(&texture_descriptor)
            .context("allocating offscreen render target")?;

        let command_buffer = self.render_frame(scene, &target_texture, size)?;

        // Managed textures require an explicit blit synchronize before the CPU
        // can read back the rendered data. Without this, get_bytes returns
        // stale zeros.
        if !uses_shared_storage {
            let blit = command_buffer
                .blitCommandEncoder()
                .context("creating blit command encoder")?;
            blit.synchronizeResource(ProtocolObject::from_ref(&*target_texture));
            blit.endEncoding();
        }

        command_buffer.commit();
        command_buffer.waitUntilCompleted();

        read_texture_to_image(&target_texture)
    }

    /// Renders a scene to a reused offscreen texture without reading pixels
    /// back or blocking on GPU completion.
    ///
    /// This mirrors the CPU cost of presenting a frame to a window (scene
    /// encoding, instance buffer writes, command submission) and is used by
    /// headless benchmark rendering, where the produced pixels are never
    /// inspected.
    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    pub fn render_scene(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<Retained<ProtocolObject<dyn MTLCommandBuffer>>> {
        if size.width.0 <= 0 || size.height.0 <= 0 {
            anyhow::bail!("Invalid size for render_scene: {:?}", size);
        }

        objc2::rc::autoreleasepool(|_| {
            let needs_new_target = self.headless_render_target.as_ref().is_none_or(|texture| {
                texture.width() != size.width.0 as usize
                    || texture.height() != size.height.0 as usize
            });
            if needs_new_target {
                let texture_descriptor = MTLTextureDescriptor::new();
                unsafe {
                    texture_descriptor.setWidth(size.width.0 as usize);
                    texture_descriptor.setHeight(size.height.0 as usize);
                }
                texture_descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                texture_descriptor
                    .setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
                texture_descriptor.setStorageMode(MTLStorageMode::Private);
                self.headless_render_target = Some(
                    self.device
                        .newTextureWithDescriptor(&texture_descriptor)
                        .context("allocating headless render target")?,
                );
            }
            let target_texture = self
                .headless_render_target
                .clone()
                .context("retrieving headless render target")?;

            let command_buffer = self.render_frame(scene, &target_texture, size)?;

            // Commit without waiting, mirroring presentation to a real window where
            // the CPU doesn't block on the GPU.
            command_buffer.commit();
            Ok(command_buffer)
        })
    }

    fn draw_primitives_to_texture(
        &mut self,
        scene: &Scene,
        backdrop: Option<&BackdropFrame>,
        instance_bindings: &InstanceBindings,
        texture: &ProtocolObject<dyn MTLTexture>,
        viewport_size: Size<DevicePixels>,
        surface_textures: &mut Vec<CFRetained<CVMetalTexture>>,
        #[cfg(target_os = "macos")]
        external_outcomes: &HashMap<ExternalSlotHandle, MacComposeOutcome>,
    ) -> Result<Retained<ProtocolObject<dyn MTLCommandBuffer>>, SceneEncodingError> {
        let command_queue = self.command_queue.clone();
        let command_buffer = command_queue
            .commandBuffer()
            .context("creating command buffer")?;
        let depth_texture = self.depth_texture_matching(texture)?;
        let scene_texture = backdrop
            .and_then(|frame| frame.scene_target.as_deref())
            .unwrap_or(texture);
        let alpha = if self.opaque { 1. } else { 0. };
        let depth_scale = quad_depth_scale(scene.quads.len());
        let mut command_encoder = new_scene_encoder(
            &command_buffer,
            scene_texture,
            &depth_texture,
            viewport_size,
            depth_scale,
            Some(MTLClearColor {
                red: 0.,
                green: 0.,
                blue: 0.,
                alpha,
            }),
            backdrop.is_none(),
        )
        .map_err(|error| match backdrop {
            Some(_) => SceneEncodingError::Backdrop(error),
            None => SceneEncodingError::Ordinary(error),
        })?;

        if backdrop.is_none() {
            self.draw_opaque_quads(scene.quads.len(), instance_bindings, &command_encoder);
            command_encoder.setDepthStencilState(Some(&self.depth_test_state));
        }

        let mut backdrop_regions = backdrop.iter().flat_map(|frame| &frame.regions);
        let mut quad_cursor: u32 = 0;
        let mut path_tile_cursor = 0;
        for batch in scene.batches() {
            if let PrimitiveBatch::BackdropBlur(blur) = batch {
                if let Some(frame) = backdrop
                    && let Some(Some(region)) = backdrop_regions.next()
                {
                    command_encoder.endEncoding();
                    frame
                        .encode_filter(&command_buffer, scene_texture, region)
                        .map_err(SceneEncodingError::Backdrop)?;
                    command_encoder = new_scene_encoder(
                        &command_buffer,
                        scene_texture,
                        &depth_texture,
                        viewport_size,
                        depth_scale,
                        None,
                        false,
                    )
                    .map_err(SceneEncodingError::Backdrop)?;
                    frame.composite(&command_encoder, blur, region);
                }
                continue;
            }

            if backdrop.is_none() {
                // Only quads assign their own depth. Other draws use the quad cursor.
                let (znear, zfar) = if matches!(&batch, PrimitiveBatch::Quads(_)) {
                    (0.0, 1.0)
                } else {
                    let depth = quad_depth(quad_cursor, depth_scale) as f64;
                    (depth, depth)
                };
                command_encoder.setViewport(MTLViewport {
                    originX: 0.0,
                    originY: 0.0,
                    width: i32::from(viewport_size.width) as f64,
                    height: i32::from(viewport_size.height) as f64,
                    znear,
                    zfar,
                });
            }

            match batch {
                PrimitiveBatch::BackdropBlur(_) => unreachable!(),
                PrimitiveBatch::Shadows(range) => {
                    self.draw_shadows(range, instance_bindings, &command_encoder)
                }
                PrimitiveBatch::Quads(range) => {
                    quad_cursor += range.len() as u32;
                    let pipeline = backdrop
                        .as_ref()
                        .map_or(&self.quads_pipeline_state, |frame| &frame.pipelines.quads);
                    self.draw_quads(range, instance_bindings, &command_encoder, pipeline)
                }
                PrimitiveBatch::Paths(range) => {
                    let tiles_start = path_tile_cursor;
                    path_tile_cursor += scene.paths[range]
                        .iter()
                        .map(PaintedPath::tile_count)
                        .sum::<usize>();
                    self.draw_path_tiles(
                        tiles_start..path_tile_cursor,
                        instance_bindings,
                        &command_encoder,
                    )
                }
                PrimitiveBatch::Underlines(range) => {
                    self.draw_underlines(range, instance_bindings, &command_encoder)
                }
                PrimitiveBatch::MonochromeSprites { texture_id, range } => self
                    .draw_monochrome_sprites(
                        texture_id,
                        range,
                        instance_bindings,
                        &command_encoder,
                    ),
                PrimitiveBatch::PolychromeSprites { texture_id, range } => self
                    .draw_polychrome_sprites(
                        texture_id,
                        range,
                        instance_bindings,
                        &command_encoder,
                    ),
                PrimitiveBatch::Surfaces(range) => {
                    if let Err(error) = self.draw_surfaces(
                        &scene.surfaces[range.clone()],
                        range.start,
                        instance_bindings,
                        &command_encoder,
                        surface_textures,
                    ) {
                        command_encoder.endEncoding();
                        return Err(error.into());
                    }
                }
                #[cfg(target_os = "macos")]
                PrimitiveBatch::ExternalCompositors(range) => {
                    for primitive in &scene.external_compositors[range] {
                        if let Some(MacComposeOutcome::Ready {
                            view,
                            feedback,
                            alpha_premultiplied,
                        }) = external_outcomes.get(&primitive.handle)
                        {
                            self.draw_external_compositor(
                                primitive,
                                view,
                                *alpha_premultiplied,
                                feedback.as_ref(),
                                &command_encoder,
                            );
                        }
                    }
                }
                PrimitiveBatch::NativeViews(range) => {
                    self.draw_native_views(range, instance_bindings, &command_encoder)
                }
                PrimitiveBatch::SubpixelSprites { .. } => unreachable!(),
            }
        }

        command_encoder.endEncoding();
        if let Some(frame) = backdrop
            && frame.scene_target.is_some()
        {
            let encoder = new_color_encoder(&command_buffer, texture)
                .map_err(SceneEncodingError::Backdrop)?;
            draw_backdrop_pass(&encoder, &frame.pipelines.present, scene_texture);
            encoder.endEncoding();
        }

        Ok(command_buffer)
    }

    fn depth_texture_matching(
        &mut self,
        target: &ProtocolObject<dyn MTLTexture>,
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        if let Some(depth_texture) = &self.depth_texture
            && depth_texture.width() == target.width()
            && depth_texture.height() == target.height()
        {
            return Ok(depth_texture.clone());
        }
        let descriptor = MTLTextureDescriptor::new();
        // SAFETY: The size is the size of an existing render target, which the device supports.
        unsafe {
            descriptor.setWidth(target.width());
            descriptor.setHeight(target.height());
        }
        descriptor.setPixelFormat(MTLPixelFormat::Depth32Float);
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        // The depth buffer never leaves its render pass, so Apple GPUs can keep
        // it in tile memory without allocating any backing store.
        descriptor.setStorageMode(if self.is_apple_gpu {
            MTLStorageMode::Memoryless
        } else {
            MTLStorageMode::Private
        });
        let depth_texture = self
            .device
            .newTextureWithDescriptor(&descriptor)
            .context("allocating depth texture")?;
        self.depth_texture = Some(depth_texture.clone());
        Ok(depth_texture)
    }

    fn draw_opaque_quads(
        &self,
        quad_count: usize,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if quad_count == 0 {
            return;
        }
        let quad_count_value = quad_count as u32;

        command_encoder.setRenderPipelineState(&self.opaque_quads_pipeline_state);
        command_encoder.setDepthStencilState(Some(&self.depth_write_state));
        // SAFETY: The scene's quads and the copied count match the shader layouts and slots.
        // Metal retains the buffer, and writer.finish publishes its writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.quads.buffer),
                instance_bindings.quads.offset,
                QuadInputIndex::Quads as usize,
            );
            command_encoder.setVertexBytes_length_atIndex(
                ptr::NonNull::from(&quad_count_value).cast(),
                mem::size_of_val(&quad_count_value),
                QuadInputIndex::QuadCount as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                quad_count,
                0,
            );
        }
    }

    #[cfg(target_os = "macos")]
    fn draw_external_compositor(
        &self,
        primitive: &ExternalCompositorPrimitive,
        view: &wgpu::TextureView,
        alpha_premultiplied: bool,
        feedback: Option<&ExternalFrameFeedback>,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        // The producer submission is complete. Borrow the original Metal texture
        // from its wgpu allocation and retain the view until Metal completes.
        let Some(texture) = (unsafe { view.texture().as_hal::<wgpu::hal::api::Metal>() }) else {
            log::warn!("external compositor returned a non-Metal wgpu texture on macOS");
            return;
        };
        let instance = ExternalCompositorBounds {
            bounds: primitive.bounds,
            content_mask: primitive.content_mask,
            alpha_premultiplied: u32::from(alpha_premultiplied),
        };
        encoder.setRenderPipelineState(&self.external_compositor_pipeline);
        // SAFETY: Metal copies the live instance matching the shader ABI. The
        // HAL guard keeps the texture alive through binding.
        unsafe {
            encoder.setVertexBytes_length_atIndex(
                ptr::NonNull::from(&instance).cast(),
                mem::size_of_val(&instance),
                ExternalCompositorInputIndex::Instance as usize,
            );
            encoder.setFragmentTexture_atIndex(
                Some(texture.raw_handle()),
                ExternalCompositorInputIndex::Texture as usize,
            );
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, 4);
        }
        // Feedback can destroy wgpu resources and needs the HAL guard released.
        drop(texture);
        if let Some(feedback) = feedback {
            feedback.accept();
        }
    }

    fn draw_native_views(
        &self,
        native_views: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if native_views.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.native_views_pipeline_state);
        // SAFETY: The SurfaceBounds instances match the shader layout and slot.
        // Metal retains the buffer, and writer.finish publishes its writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.native_views.buffer),
                instance_bindings.native_views.offset,
                SurfaceInputIndex::Surfaces as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                native_views.len(),
                native_views.start,
            );
        }
    }

    fn draw_path_tiles(
        &self,
        tiles: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if tiles.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.path_tiles_pipeline_state);
        // SAFETY: The scene's tile range and its curves and paints match the uploaded shader layouts and slots.
        // Metal retains the buffers, and writer.finish publishes their writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.path_tiles.buffer),
                instance_bindings.path_tiles.offset,
                PathTileInputIndex::Tiles as usize,
            );
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.path_paints.buffer),
                instance_bindings.path_paints.offset,
                PathTileInputIndex::Paints as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.path_tiles.buffer),
                instance_bindings.path_tiles.offset,
                PathTileInputIndex::Tiles as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.path_curves.buffer),
                instance_bindings.path_curves.offset,
                PathTileInputIndex::Curves as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.path_paints.buffer),
                instance_bindings.path_paints.offset,
                PathTileInputIndex::Paints as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                tiles.len(),
                tiles.start,
            );
        }
    }

    fn draw_shadows(
        &self,
        shadows: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if shadows.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.shadows_pipeline_state);
        // SAFETY: The scene's shadow range matches the uploaded shader layouts and slots.
        // Metal retains the buffers, and writer.finish publishes their writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.shadows.buffer),
                instance_bindings.shadows.offset,
                ShadowInputIndex::Shadows as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.shadows.buffer),
                instance_bindings.shadows.offset,
                ShadowInputIndex::Shadows as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                shadows.len(),
                shadows.start,
            );
        }
    }

    fn draw_quads(
        &self,
        quads: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
    ) {
        if quads.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(pipeline);
        // SAFETY: The scene's quad range matches the uploaded shader layouts and slots.
        // Metal retains the buffers, and writer.finish publishes their writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.quads.buffer),
                instance_bindings.quads.offset,
                QuadInputIndex::Quads as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.quads.buffer),
                instance_bindings.quads.offset,
                QuadInputIndex::Quads as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                quads.len(),
                quads.start,
            );
        }
    }

    fn draw_underlines(
        &self,
        underlines: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if underlines.is_empty() {
            return;
        }

        command_encoder.setRenderPipelineState(&self.underlines_pipeline_state);
        // SAFETY: The scene's underline range matches the uploaded shader layouts and slots.
        // Metal retains the buffers, and writer.finish publishes their writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.underlines.buffer),
                instance_bindings.underlines.offset,
                UnderlineInputIndex::Underlines as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.underlines.buffer),
                instance_bindings.underlines.offset,
                UnderlineInputIndex::Underlines as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                underlines.len(),
                underlines.start,
            );
        }
    }

    fn draw_monochrome_sprites(
        &self,
        texture_id: AtlasTextureId,
        sprites: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if sprites.is_empty() {
            return;
        }

        let Some(texture) = self.sprite_atlas.metal_texture(texture_id) else {
            return;
        };
        let texture_size = size(
            DevicePixels(texture.width() as i32),
            DevicePixels(texture.height() as i32),
        );
        command_encoder.setRenderPipelineState(&self.monochrome_sprites_pipeline_state);
        // SAFETY: The scene's sprite range and copied sizes match the shader layouts and slots.
        // Metal retains the buffers and texture, and writer.finish publishes the instance writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.monochrome_sprites.buffer),
                instance_bindings.monochrome_sprites.offset,
                SpriteInputIndex::Sprites as usize,
            );
            command_encoder.setVertexBytes_length_atIndex(
                ptr::NonNull::from(&texture_size).cast(),
                mem::size_of_val(&texture_size),
                SpriteInputIndex::AtlasTextureSize as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.monochrome_sprites.buffer),
                instance_bindings.monochrome_sprites.offset,
                SpriteInputIndex::Sprites as usize,
            );
            command_encoder.setFragmentTexture_atIndex(
                Some(&texture),
                SpriteInputIndex::AtlasTexture as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                sprites.len(),
                sprites.start,
            );
        }
    }

    fn draw_polychrome_sprites(
        &self,
        texture_id: AtlasTextureId,
        sprites: Range<usize>,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    ) {
        if sprites.is_empty() {
            return;
        }

        let Some(texture) = self.sprite_atlas.metal_texture(texture_id) else {
            return;
        };
        let texture_size = size(
            DevicePixels(texture.width() as i32),
            DevicePixels(texture.height() as i32),
        );
        command_encoder.setRenderPipelineState(&self.polychrome_sprites_pipeline_state);
        // SAFETY: The scene's sprite range and copied sizes match the shader layouts and slots.
        // Metal retains the buffers and texture, and writer.finish publishes the instance writes.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.polychrome_sprites.buffer),
                instance_bindings.polychrome_sprites.offset,
                SpriteInputIndex::Sprites as usize,
            );
            command_encoder.setVertexBytes_length_atIndex(
                ptr::NonNull::from(&texture_size).cast(),
                mem::size_of_val(&texture_size),
                SpriteInputIndex::AtlasTextureSize as usize,
            );
            command_encoder.setFragmentBuffer_offset_atIndex(
                Some(&instance_bindings.polychrome_sprites.buffer),
                instance_bindings.polychrome_sprites.offset,
                SpriteInputIndex::Sprites as usize,
            );
            command_encoder.setFragmentTexture_atIndex(
                Some(&texture),
                SpriteInputIndex::AtlasTexture as usize,
            );
            command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                MTLPrimitiveType::TriangleStrip,
                0,
                4,
                sprites.len(),
                sprites.start,
            );
        }
    }

    fn draw_surfaces(
        &mut self,
        surfaces: &[PaintSurface],
        first_surface: usize,
        instance_bindings: &InstanceBindings,
        command_encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        surface_textures: &mut Vec<CFRetained<CVMetalTexture>>,
    ) -> Result<()> {
        if surfaces.is_empty() {
            return Ok(());
        }

        command_encoder.setRenderPipelineState(&self.surfaces_pipeline_state);
        // SAFETY: The SurfaceBounds instances match the shader layout and slot.
        // Metal retains the buffers, and writer.finish publishes CPU writes before submission.
        unsafe {
            command_encoder.setVertexBuffer_offset_atIndex(
                Some(&instance_bindings.surfaces.buffer),
                instance_bindings.surfaces.offset,
                SurfaceInputIndex::Surfaces as usize,
            );
        }

        for (index, surface) in surfaces.iter().enumerate() {
            let image_buffer = &surface.image_buffer;
            let texture_size = size(
                DevicePixels::from(CVPixelBufferGetWidth(image_buffer) as i32),
                DevicePixels::from(CVPixelBufferGetHeight(image_buffer) as i32),
            );

            let pixel_format = CVPixelBufferGetPixelFormatType(image_buffer);
            anyhow::ensure!(
                pixel_format == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                "unsupported surface pixel format: {pixel_format:#x}"
            );

            let plane_texture = |plane, format| -> Result<CFRetained<CVMetalTexture>> {
                let width = CVPixelBufferGetWidthOfPlane(image_buffer, plane);
                let height = CVPixelBufferGetHeightOfPlane(image_buffer, plane);
                let mut texture = ptr::null_mut();
                // SAFETY: The buffer has two planes matching these formats and dimensions, and the output pointer is writable.
                let status = unsafe {
                    CVMetalTextureCache::create_texture_from_image(
                        None,
                        &self.core_video_texture_cache,
                        image_buffer,
                        None,
                        format,
                        width,
                        height,
                        plane,
                        ptr::NonNull::from(&mut texture),
                    )
                };
                anyhow::ensure!(
                    status == kCVReturnSuccess,
                    "creating CoreVideo Metal texture for plane {plane}: status {status}"
                );
                let texture =
                    ptr::NonNull::new(texture).context("retrieving CoreVideo Metal texture")?;
                // SAFETY: The successful create call transfers ownership of this non-null texture.
                Ok(unsafe { CFRetained::from_raw(texture) })
            };
            let y_texture = plane_texture(0, MTLPixelFormat::R8Unorm)?;
            let cb_cr_texture = plane_texture(1, MTLPixelFormat::RG8Unorm)?;
            let y_metal_texture =
                CVMetalTextureGetTexture(&y_texture).context("retrieving luma Metal texture")?;
            let cb_cr_metal_texture = CVMetalTextureGetTexture(&cb_cr_texture)
                .context("retrieving chroma Metal texture")?;

            // SAFETY: The size is copied from a live value, and both planes match their shader texture slots.
            // The frame completion handler retains the CoreVideo wrappers until GPU reads finish.
            unsafe {
                command_encoder.setVertexBytes_length_atIndex(
                    ptr::NonNull::from(&texture_size).cast(),
                    mem::size_of_val(&texture_size),
                    SurfaceInputIndex::TextureSize as usize,
                );
                command_encoder.setFragmentTexture_atIndex(
                    Some(&y_metal_texture),
                    SurfaceInputIndex::YTexture as usize,
                );
                command_encoder.setFragmentTexture_atIndex(
                    Some(&cb_cr_metal_texture),
                    SurfaceInputIndex::CbCrTexture as usize,
                );
            }
            surface_textures.extend([y_texture, cb_cr_texture]);

            // SAFETY: This draws one instance within the uploaded scene's surface range.
            unsafe {
                command_encoder.drawPrimitives_vertexStart_vertexCount_instanceCount_baseInstance(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                    1,
                    first_surface + index,
                );
            }
        }
        Ok(())
    }
}

type MetalTexture = Retained<ProtocolObject<dyn MTLTexture>>;
type MetalPipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;

#[derive(Debug, thiserror::Error)]
enum SceneEncodingError {
    #[error(transparent)]
    Ordinary(#[from] anyhow::Error),
    #[error(transparent)]
    Backdrop(anyhow::Error),
}

struct MetalBackdrop {
    library: Retained<ProtocolObject<dyn MTLLibrary>>,
    pipelines: Option<BackdropPipelines>,
    scratch: Option<BackdropScratch>,
    scene_target: Option<MetalTexture>,
    #[cfg(test)]
    fail_scratch_allocation: bool,
    #[cfg(test)]
    fail_filter_encoder: bool,
}

#[derive(Clone)]
struct BackdropPipelines {
    quads: MetalPipeline,
    downsample: MetalPipeline,
    filter: MetalPipeline,
    composite: MetalPipeline,
    present: MetalPipeline,
}

#[derive(Clone)]
struct BackdropScratch {
    snapshot: MetalTexture,
    first: MetalTexture,
    second: MetalTexture,
}

struct BackdropFrame {
    pipelines: BackdropPipelines,
    scratch: BackdropScratch,
    scene_target: Option<MetalTexture>,
    regions: Vec<Option<BackdropRegion>>,
    #[cfg(test)]
    fail_filter_encoder: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BackdropRegion {
    origin: [u32; 2],
    source_extent: [u32; 2],
    filter_extent: [u32; 2],
    downsample_factor: f32,
    tap_stride: f32,
}

#[repr(C)]
struct BackdropComposite {
    region: BackdropRegion,
    bounds: Bounds<ScaledPixels>,
    content_mask: ContentMask<ScaledPixels>,
    corner_radii: Corners<ScaledPixels>,
    opacity: f32,
}

#[repr(C)]
enum BackdropInputIndex {
    Region = 0,
    Axis = 1,
    Composite = 2,
    Source = 3,
    Filtered = 4,
}

impl BackdropRegion {
    fn new(blur: BackdropBlur, width: u32, height: u32) -> Option<Self> {
        let visible = blur.bounds.intersect(&blur.content_mask.bounds);
        let axis = |start: f32, end: f32, extent: u32| {
            (
                start.max(0.0).min(extent as f32),
                end.max(0.0).min(extent as f32),
            )
        };
        let (left, right) = axis(visible.origin.x.0, visible.right().0, width);
        let (top, bottom) = axis(visible.origin.y.0, visible.bottom().0, height);
        if right <= left || bottom <= top {
            return None;
        }

        // Use exact-resolution filtering below two pixels so tiny radii can
        // approach the unfiltered image continuously.
        let scale = if blur.radius.0 < 2.0 { 1 } else { 2 };
        let radius = blur.radius.0.min(width.max(height) as f32);
        let tap_stride = radius / (4.0 * scale as f32);
        // Include the outermost Gaussian tap, plus interpolation in the
        // half-resolution passes and during reconstruction. Align the source
        // to the window's sampling grid so moving the clip does not shift it.
        let halo = radius.ceil() as u32 + 2 * scale;
        let start = |value: f32| (value.floor() as u32).saturating_sub(halo) / scale * scale;
        let end = |value: f32, limit: u32| {
            ((value.ceil() as u32 + halo).div_ceil(scale) * scale).min(limit)
        };
        let origin = [start(left), start(top)];
        let source_extent = [
            end(right, width) - origin[0],
            end(bottom, height) - origin[1],
        ];
        let filter_extent = source_extent.map(|extent| extent.div_ceil(scale));
        Some(Self {
            origin,
            source_extent,
            filter_extent,
            downsample_factor: scale as f32,
            tap_stride,
        })
    }
}

impl MetalBackdrop {
    fn prepare(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        scene: &Scene,
        target: &ProtocolObject<dyn MTLTexture>,
    ) -> Result<Option<BackdropFrame>> {
        let width = target.width();
        let height = target.height();
        let format = target.pixelFormat();
        let regions: Vec<_> = scene
            .batches()
            .filter_map(|batch| match batch {
                PrimitiveBatch::BackdropBlur(blur) => {
                    Some(BackdropRegion::new(blur, width as u32, height as u32))
                }
                _ => None,
            })
            .collect();

        let mut source = [0, 0];
        let mut filter = [0, 0];
        for region in regions.iter().flatten() {
            for axis in 0..2 {
                source[axis] = source[axis].max(region.source_extent[axis] as usize);
                filter[axis] = filter[axis].max(region.filter_extent[axis] as usize);
            }
        }
        if source[0] == 0 {
            return Ok(None);
        }

        let matches = |texture: &ProtocolObject<dyn MTLTexture>, extent: [usize; 2]| {
            texture.pixelFormat() == format
                && texture.width() == extent[0]
                && texture.height() == extent[1]
        };
        if self.scratch.as_ref().is_none_or(|scratch| {
            !matches(&scratch.snapshot, source) || !matches(&scratch.first, filter)
        }) {
            #[cfg(test)]
            anyhow::ensure!(
                !self.fail_scratch_allocation,
                "injected backdrop allocation failure"
            );

            self.scratch = Some(BackdropScratch {
                snapshot: backdrop_texture(device, source, format, MTLTextureUsage::ShaderRead)?,
                first: backdrop_texture(
                    device,
                    filter,
                    format,
                    MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget,
                )?,
                second: backdrop_texture(
                    device,
                    filter,
                    format,
                    MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget,
                )?,
            });
        }

        // A CAMetalLayer can hand out a framebuffer-only drawable. Never
        // change that setting: ordinary frames can still go direct to display.
        let scene_target = if target.isFramebufferOnly()
            || !target.usage().contains(MTLTextureUsage::ShaderRead)
        {
            let extent = [width, height];
            if self
                .scene_target
                .as_deref()
                .is_none_or(|texture| !matches(texture, extent))
            {
                self.scene_target = Some(backdrop_texture(
                    device,
                    extent,
                    format,
                    MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget,
                )?);
            }
            self.scene_target.clone()
        } else {
            None
        };

        // Retained command buffers on the renderer's single queue own every
        // texture they use. Replacements retire with those buffers, and reuse
        // of compatible textures follows the queue's tracked write/read order.
        let pipelines = match &self.pipelines {
            Some(pipelines) => pipelines.clone(),
            None => {
                let pipelines = BackdropPipelines::new(device, &self.library, format)?;
                self.pipelines = Some(pipelines.clone());
                pipelines
            }
        };
        let scratch = self
            .scratch
            .clone()
            .context("missing backdrop scratch textures")?;
        Ok(Some(BackdropFrame {
            pipelines,
            scratch,
            scene_target,
            regions,
            #[cfg(test)]
            fail_filter_encoder: self.fail_filter_encoder,
        }))
    }
}

fn backdrop_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    extent: [usize; 2],
    format: MTLPixelFormat,
    usage: MTLTextureUsage,
) -> Result<MetalTexture> {
    let descriptor = MTLTextureDescriptor::new();
    // SAFETY: The extent is positive and bounded by an existing 2D render target.
    unsafe {
        descriptor.setWidth(extent[0]);
        descriptor.setHeight(extent[1]);
    }
    descriptor.setPixelFormat(format);
    descriptor.setUsage(usage);
    descriptor.setStorageMode(MTLStorageMode::Private);
    device
        .newTextureWithDescriptor(&descriptor)
        .context("allocating backdrop texture")
}

impl BackdropPipelines {
    fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
        format: MTLPixelFormat,
    ) -> Result<Self> {
        let create = |label, vertex, fragment, depth| {
            let descriptor = pipeline_descriptor(library, label, vertex, fragment, format)?;
            if depth {
                descriptor.setDepthAttachmentPixelFormat(MTLPixelFormat::Depth32Float);
            }
            device
                .newRenderPipelineStateWithDescriptor_error(&descriptor)
                .with_context(|| format!("creating {label} render pipeline"))
        };
        Ok(Self {
            quads: build_pipeline_state(
                device,
                library,
                "ordered_quads",
                "ordered_quad_vertex",
                "quad_fragment",
                format,
                true,
            )?,
            downsample: create(
                "backdrop_downsample",
                "backdrop_pass_vertex",
                "backdrop_downsample",
                false,
            )?,
            filter: create(
                "backdrop_gaussian",
                "backdrop_pass_vertex",
                "backdrop_gaussian",
                false,
            )?,
            composite: create(
                "backdrop_mix",
                "backdrop_composite_vertex",
                "backdrop_composite_fragment",
                true,
            )?,
            present: create(
                "backdrop_present",
                "backdrop_pass_vertex",
                "backdrop_present",
                false,
            )?,
        })
    }
}

impl BackdropFrame {
    fn encode_filter(
        &self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        scene_color: &ProtocolObject<dyn MTLTexture>,
        region: &BackdropRegion,
    ) -> Result<()> {
        let blit = command_buffer
            .blitCommandEncoder()
            .context("creating backdrop snapshot encoder")?;
        // SAFETY: Both textures are retained by the command buffer. The region
        // fits the scene target and the scratch allocation covers the copy.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                scene_color,
                0,
                0,
                MTLOrigin { x: region.origin[0] as usize, y: region.origin[1] as usize, z: 0 },
                MTLSize { width: region.source_extent[0] as usize, height: region.source_extent[1] as usize, depth: 1 },
                &self.scratch.snapshot,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        blit.endEncoding();

        for (source, destination, pipeline, axis) in [
            (
                &self.scratch.snapshot,
                &self.scratch.first,
                &self.pipelines.downsample,
                0u32,
            ),
            (
                &self.scratch.first,
                &self.scratch.second,
                &self.pipelines.filter,
                0,
            ),
            (
                &self.scratch.second,
                &self.scratch.first,
                &self.pipelines.filter,
                1,
            ),
        ] {
            #[cfg(test)]
            anyhow::ensure!(
                axis != 1 || !self.fail_filter_encoder,
                "injected backdrop vertical encoder failure"
            );
            let encoder = new_color_encoder(command_buffer, destination)?;
            set_viewport(
                &encoder,
                region.filter_extent[0] as usize,
                region.filter_extent[1] as usize,
            );
            // SAFETY: Metal copies both values and their layouts match the shader slots.
            unsafe {
                encoder.setFragmentBytes_length_atIndex(
                    ptr::NonNull::from(region).cast(),
                    mem::size_of::<BackdropRegion>(),
                    BackdropInputIndex::Region as usize,
                );
                encoder.setFragmentBytes_length_atIndex(
                    ptr::NonNull::from(&axis).cast(),
                    mem::size_of_val(&axis),
                    BackdropInputIndex::Axis as usize,
                );
            }
            draw_backdrop_pass(&encoder, pipeline, source);
            encoder.endEncoding();
        }
        Ok(())
    }

    fn composite(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        blur: BackdropBlur,
        region: &BackdropRegion,
    ) {
        let composite = BackdropComposite {
            region: *region,
            bounds: blur.bounds,
            content_mask: blur.content_mask,
            corner_radii: blur.corner_radii,
            opacity: blur.opacity,
        };
        // SAFETY: Both shaders use the same layout, and the bound texture is
        // retained by the command buffer and separate from the scene target.
        unsafe {
            encoder.setVertexBytes_length_atIndex(
                ptr::NonNull::from(&composite).cast(),
                mem::size_of_val(&composite),
                BackdropInputIndex::Composite as usize,
            );
            encoder.setFragmentBytes_length_atIndex(
                ptr::NonNull::from(&composite).cast(),
                mem::size_of_val(&composite),
                BackdropInputIndex::Composite as usize,
            );
            encoder.setFragmentTexture_atIndex(
                Some(&self.scratch.first),
                BackdropInputIndex::Filtered as usize,
            );
        }
        draw_backdrop_pass(encoder, &self.pipelines.composite, &self.scratch.snapshot);
    }
}

fn draw_backdrop_pass(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
    source: &ProtocolObject<dyn MTLTexture>,
) {
    encoder.setRenderPipelineState(pipeline);
    // SAFETY: All backdrop pipelines draw a four-vertex strip and sample a
    // texture retained by the command buffer.
    unsafe {
        encoder.setFragmentTexture_atIndex(Some(source), BackdropInputIndex::Source as usize);
        encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, 4);
    }
}

fn color_pass(
    texture: &ProtocolObject<dyn MTLTexture>,
    load: MTLLoadAction,
) -> Retained<MTLRenderPassDescriptor> {
    let pass = MTLRenderPassDescriptor::new();
    // SAFETY: Index zero is within the render pass's color attachment array.
    let color = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
    color.setTexture(Some(texture));
    color.setStoreAction(MTLStoreAction::Store);
    color.setLoadAction(load);
    pass
}

fn new_color_encoder(
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    texture: &ProtocolObject<dyn MTLTexture>,
) -> Result<Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>> {
    command_buffer
        .renderCommandEncoderWithDescriptor(&color_pass(texture, MTLLoadAction::DontCare))
        .context("creating backdrop color encoder")
}

fn new_scene_encoder(
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    texture: &ProtocolObject<dyn MTLTexture>,
    depth_texture: &ProtocolObject<dyn MTLTexture>,
    viewport_size: Size<DevicePixels>,
    depth_scale: f32,
    clear_color: Option<MTLClearColor>,
    depth_test: bool,
) -> Result<Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>> {
    let pass = color_pass(
        texture,
        if clear_color.is_some() {
            MTLLoadAction::Clear
        } else {
            MTLLoadAction::Load
        },
    );
    if let Some(clear_color) = clear_color {
        // SAFETY: Index zero is within the render pass's color attachment array.
        unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) }.setClearColor(clear_color);
    }

    let depth = pass.depthAttachment();
    depth.setTexture(Some(depth_texture));
    depth.setLoadAction(if depth_test {
        MTLLoadAction::Clear
    } else {
        MTLLoadAction::DontCare
    });
    depth.setClearDepth(0.0);
    depth.setStoreAction(MTLStoreAction::DontCare);

    let encoder = command_buffer
        .renderCommandEncoderWithDescriptor(&pass)
        .context("creating scene render encoder")?;
    set_viewport(&encoder, texture.width(), texture.height());
    // SAFETY: Metal copies the values into the slots shared by the scene vertex shaders.
    unsafe {
        encoder.setVertexBytes_length_atIndex(
            ptr::NonNull::from(&viewport_size).cast(),
            mem::size_of_val(&viewport_size),
            GlobalInputIndex::ViewportSize as usize,
        );
        encoder.setVertexBytes_length_atIndex(
            ptr::NonNull::from(&depth_scale).cast(),
            mem::size_of_val(&depth_scale),
            GlobalInputIndex::DepthScale as usize,
        );
    }
    Ok(encoder)
}

fn set_viewport(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    width: usize,
    height: usize,
) {
    encoder.setViewport(MTLViewport {
        originX: 0.0,
        originY: 0.0,
        width: width as f64,
        height: height as f64,
        znear: 0.0,
        zfar: 1.0,
    });
}

#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
fn read_texture_to_image(texture: &ProtocolObject<dyn MTLTexture>) -> Result<RgbaImage> {
    let width = texture.width() as u32;
    let height = texture.height() as u32;
    let bytes_per_row = width as usize * 4;
    let mut pixels = vec![0u8; height as usize * bytes_per_row];

    let region = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width: width as usize,
            height: height as usize,
            depth: 1,
        },
    };
    unsafe {
        texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            ptr::NonNull::from(pixels.as_mut_slice()).cast(),
            bytes_per_row,
            region,
            0,
        );
    }

    // Convert BGRA to RGBA (swap B and R channels)
    for chunk in pixels.chunks_exact_mut(4) {
        chunk.swap(0, 2);
    }

    RgbaImage::from_raw(width, height, pixels).context("creating RGBA image from pixel data")
}

fn build_pipeline_state(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    label: &str,
    vertex_fn_name: &str,
    fragment_fn_name: &str,
    pixel_format: MTLPixelFormat,
    blending: bool,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    build_pipeline_state_with_source_blend(
        device, library, label, vertex_fn_name, fragment_fn_name, pixel_format, blending,
        MTLBlendFactor::SourceAlpha,
    )
}

fn build_pipeline_state_with_source_blend(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    label: &str,
    vertex_fn_name: &str,
    fragment_fn_name: &str,
    pixel_format: MTLPixelFormat,
    blending: bool,
    source_rgb_blend_factor: MTLBlendFactor,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let descriptor = pipeline_descriptor(
        library,
        label,
        vertex_fn_name,
        fragment_fn_name,
        pixel_format,
    )?;
    // SAFETY: Index zero is within the pipeline's color attachment array.
    let color_attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    color_attachment.setBlendingEnabled(blending);
    color_attachment.setRgbBlendOperation(MTLBlendOperation::Add);
    color_attachment.setAlphaBlendOperation(MTLBlendOperation::Add);
    color_attachment.setSourceRGBBlendFactor(source_rgb_blend_factor);
    color_attachment.setSourceAlphaBlendFactor(MTLBlendFactor::One);
    color_attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    color_attachment.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    descriptor.setDepthAttachmentPixelFormat(MTLPixelFormat::Depth32Float);

    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .with_context(|| format!("creating {label} render pipeline"))
}

fn pipeline_descriptor(
    library: &ProtocolObject<dyn MTLLibrary>,
    label: &str,
    vertex_fn_name: &str,
    fragment_fn_name: &str,
    pixel_format: MTLPixelFormat,
) -> Result<Retained<MTLRenderPipelineDescriptor>> {
    let vertex_fn = library
        .newFunctionWithName(&NSString::from_str(vertex_fn_name))
        .with_context(|| format!("locating vertex function {vertex_fn_name}"))?;
    let fragment_fn = library
        .newFunctionWithName(&NSString::from_str(fragment_fn_name))
        .with_context(|| format!("locating fragment function {fragment_fn_name}"))?;
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setLabel(Some(&NSString::from_str(label)));
    descriptor.setVertexFunction(Some(&vertex_fn));
    descriptor.setFragmentFunction(Some(&fragment_fn));
    // SAFETY: Index zero is within the pipeline's color attachment array.
    unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) }
        .setPixelFormat(pixel_format);
    Ok(descriptor)
}

fn build_depth_stencil_state(
    device: &ProtocolObject<dyn MTLDevice>,
    write_depth: bool,
) -> Result<Retained<ProtocolObject<dyn MTLDepthStencilState>>> {
    let descriptor = MTLDepthStencilDescriptor::new();
    descriptor.setDepthCompareFunction(MTLCompareFunction::Greater);
    descriptor.setDepthWriteEnabled(write_depth);
    device
        .newDepthStencilStateWithDescriptor(&descriptor)
        .context("creating depth stencil state")
}

#[derive(Clone)]
struct InstanceBinding {
    buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    offset: usize,
}

struct InstanceBindings {
    quads: InstanceBinding,
    path_tiles: InstanceBinding,
    path_curves: InstanceBinding,
    path_paints: InstanceBinding,
    shadows: InstanceBinding,
    underlines: InstanceBinding,
    monochrome_sprites: InstanceBinding,
    polychrome_sprites: InstanceBinding,
    surfaces: InstanceBinding,
    native_views: InstanceBinding,
}

fn write_instances(scene: &Scene, writer: &mut InstanceBufferWriter) -> Result<InstanceBindings> {
    let mut path_paints = Vec::with_capacity(scene.paths.len());
    let mut path_curves = Vec::new();
    let mut path_tiles = Vec::new();
    for path in &scene.paths {
        path.append_to(&mut path_paints, &mut path_curves, &mut path_tiles);
    }
    Ok(InstanceBindings {
        quads: writer.write(&scene.quads)?,
        path_tiles: writer.write(&path_tiles)?,
        path_curves: writer.write(&path_curves)?,
        path_paints: writer.write(&path_paints)?,
        shadows: writer.write(&scene.shadows)?,
        underlines: writer.write(&scene.underlines)?,
        monochrome_sprites: writer.write(&scene.monochrome_sprites)?,
        polychrome_sprites: writer.write(&scene.polychrome_sprites)?,
        surfaces: writer.write_iter(scene.surfaces.iter().map(|surface| SurfaceBounds {
            bounds: surface.bounds,
            content_mask: surface.content_mask,
        }))?,
        native_views: writer.write_iter(scene.native_views.iter().map(|native_view| {
            SurfaceBounds {
                bounds: native_view.bounds,
                content_mask: native_view.content_mask,
            }
        }))?,
    })
}

struct InstanceBufferWriter {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    pool: Arc<Mutex<InstanceBufferPool>>,
    unified_memory: bool,
    filled: Vec<(InstanceBuffer, usize)>,
    current: InstanceBuffer,
    offset: usize,
}

impl InstanceBufferWriter {
    fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        pool: &Arc<Mutex<InstanceBufferPool>>,
        unified_memory: bool,
    ) -> Result<Self> {
        let current = pool.lock().acquire(device, unified_memory)?;
        Ok(Self {
            device: device.retain(),
            pool: pool.clone(),
            unified_memory,
            filled: Vec::new(),
            current,
            offset: 0,
        })
    }

    fn allocate<T>(&mut self, count: usize) -> Result<(InstanceBinding, &mut [MaybeUninit<T>])> {
        let size = mem::size_of::<T>() * count;
        let mut offset = self.offset.next_multiple_of(INSTANCE_BUFFER_ALIGNMENT);
        if offset + size > self.current.size {
            self.grow(size)?;
            offset = 0;
        }
        self.offset = offset + size;

        let binding = InstanceBinding {
            buffer: self.current.metal_buffer.clone(),
            offset,
        };
        // SAFETY: The aligned reservation lies within this frame's exclusively owned buffer and does not overlap prior writes.
        let values = unsafe {
            let start = self
                .current
                .metal_buffer
                .contents()
                .as_ptr()
                .cast::<u8>()
                .add(offset);
            slice::from_raw_parts_mut(start.cast::<MaybeUninit<T>>(), count)
        };
        Ok((binding, values))
    }

    fn write<T>(&mut self, values: &[T]) -> Result<InstanceBinding> {
        let (binding, destination) = self.allocate::<T>(values.len())?;
        // SAFETY: The disjoint source and destination hold the same number of T values, and the destination stays MaybeUninit.
        unsafe {
            ptr::copy_nonoverlapping(
                values.as_ptr(),
                destination.as_mut_ptr().cast::<T>(),
                values.len(),
            );
        }
        Ok(binding)
    }

    fn write_iter<T>(
        &mut self,
        values: impl ExactSizeIterator<Item = T>,
    ) -> Result<InstanceBinding> {
        let (binding, destination) = self.allocate::<T>(values.len())?;
        for (slot, value) in destination.iter_mut().zip(values) {
            slot.write(value);
        }
        Ok(binding)
    }

    fn grow(&mut self, required: usize) -> Result<()> {
        let mut pool = self.pool.lock();
        let buffer_size = (pool.buffer_size * 2)
            .max(required.next_power_of_two())
            .min(MAX_INSTANCE_BUFFER_SIZE);
        anyhow::ensure!(
            buffer_size >= required,
            "instance buffer needs {required} bytes, above the maximum of {MAX_INSTANCE_BUFFER_SIZE}"
        );
        anyhow::ensure!(
            buffer_size > self.current.size,
            "frame instance data exceeds the {MAX_INSTANCE_BUFFER_SIZE}-byte maximum"
        );
        if buffer_size != pool.buffer_size {
            log::info!("increased instance buffer size to {buffer_size}");
            pool.reset(buffer_size);
        }
        let buffer = pool.acquire(&self.device, self.unified_memory)?;
        drop(pool);

        let filled = mem::replace(&mut self.current, buffer);
        self.filled.push((filled, self.offset));
        self.offset = 0;
        Ok(())
    }

    fn discard(self) {
        self.pool.lock().release(self.current);
    }

    fn finish(self) -> InstanceBuffer {
        let Self {
            unified_memory,
            filled,
            current,
            offset,
            ..
        } = self;

        if !unified_memory {
            for (buffer, written) in &filled {
                if *written == 0 {
                    continue;
                }
                buffer.metal_buffer.didModifyRange(NSRange {
                    location: 0,
                    length: *written,
                });
            }
            if offset > 0 {
                current.metal_buffer.didModifyRange(NSRange {
                    location: 0,
                    length: offset,
                });
            }
        }

        // Metal retains encoded resources until the command buffer completes.
        // Only the final, largest buffer is worth keeping in the pool.
        drop(filled);
        current
    }
}

/// Vertex buffer slots bound once per render pass and shared by every
/// pipeline. Each primitive's own slots start after these.
#[repr(C)]
enum GlobalInputIndex {
    ViewportSize = 0,
    DepthScale = 1,
}

#[repr(C)]
enum ShadowInputIndex {
    Shadows = 2,
}

#[repr(C)]
enum QuadInputIndex {
    Quads = 2,
    QuadCount = 3,
}

#[repr(C)]
enum UnderlineInputIndex {
    Underlines = 2,
}

#[repr(C)]
enum SpriteInputIndex {
    Sprites = 2,
    AtlasTextureSize = 3,
    AtlasTexture = 4,
}

#[repr(C)]
enum SurfaceInputIndex {
    Surfaces = 2,
    TextureSize = 3,
    YTexture = 4,
    CbCrTexture = 5,
}

#[repr(C)]
enum PathTileInputIndex {
    Tiles = 2,
    Curves = 3,
    Paints = 4,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct SurfaceBounds {
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
}

#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
pub struct MetalHeadlessRenderer {
    renderer: MetalRenderer,
    /// Frames submitted by `render_scene` whose GPU time hasn't been read yet,
    /// in submission order.
    #[cfg(feature = "bench-support")]
    pending_frames: VecDeque<Retained<ProtocolObject<dyn MTLCommandBuffer>>>,
    #[cfg(feature = "bench-support")]
    gpu_frame_times: Vec<std::time::Duration>,
}

#[cfg(feature = "bench-support")]
impl MetalHeadlessRenderer {
    /// Reads the GPU time of each pending frame that has finished, so the
    /// pending queue doesn't keep growing across a long measurement.
    fn collect_completed_frames(&mut self) -> Result<()> {
        while let Some(command_buffer) = self.pending_frames.front() {
            match command_buffer.status() {
                MTLCommandBufferStatus::Completed => {
                    let start = command_buffer.GPUStartTime();
                    let end = command_buffer.GPUEndTime();
                    // Metal leaves GPUStartTime at 0.0 when GPU timing data is unavailable.
                    if start > 0.0 && end >= start {
                        self.gpu_frame_times
                            .push(std::time::Duration::from_secs_f64(end - start));
                    }
                }
                MTLCommandBufferStatus::Error => {
                    let error = command_buffer
                        .error()
                        .map(|error| error.to_string())
                        .unwrap_or_default();
                    self.pending_frames.pop_front();
                    anyhow::bail!("Metal command buffer failed: {error}");
                }
                _ => break,
            }
            self.pending_frames.pop_front();
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
impl MetalHeadlessRenderer {
    pub fn new() -> Result<Self> {
        let instance_buffer_pool = Arc::new(Mutex::new(InstanceBufferPool::default()));
        let renderer = MetalRenderer::new_headless(instance_buffer_pool)?;
        Ok(Self {
            renderer,
            #[cfg(feature = "bench-support")]
            pending_frames: VecDeque::new(),
            #[cfg(feature = "bench-support")]
            gpu_frame_times: Vec::new(),
        })
    }
}

#[cfg(any(test, feature = "bench-support", feature = "test-support"))]
impl gpui::PlatformHeadlessRenderer for MetalHeadlessRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> anyhow::Result<image::RgbaImage> {
        self.renderer.render_scene_to_image(scene, size)
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        let command_buffer = self.renderer.render_scene(scene, size)?;
        #[cfg(feature = "bench-support")]
        {
            self.pending_frames.push_back(command_buffer);
            self.collect_completed_frames()?;
        }
        #[cfg(not(feature = "bench-support"))]
        drop(command_buffer);
        Ok(())
    }

    fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
        self.renderer.sprite_atlas().clone()
    }

    #[cfg(feature = "bench-support")]
    fn take_gpu_stats(&mut self) -> Result<gpui::GpuStats> {
        for command_buffer in &self.pending_frames {
            command_buffer.waitUntilCompleted();
        }
        self.collect_completed_frames()?;
        Ok(gpui::GpuStats {
            frame_times: mem::take(&mut self.gpu_frame_times),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Point;
    use objc2_core_foundation::{CFDictionary, CFType};
    use objc2_core_video::{
        CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
        CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    };

    #[cfg(feature = "bench-support")]
    #[test]
    fn headless_renderer_times_each_rendered_frame_on_the_gpu() -> Result<()> {
        use gpui::PlatformHeadlessRenderer as _;

        let bounds = Bounds {
            origin: Point::default(),
            size: size(ScaledPixels(32.0), ScaledPixels(32.0)),
        };
        let mut scene = Scene::default();
        scene.insert_primitive(gpui::Quad {
            bounds,
            content_mask: ContentMask { bounds },
            background: gpui::red().into(),
            ..Default::default()
        });
        scene.finish();

        let mut renderer = MetalHeadlessRenderer::new()?;
        for _ in 0..3 {
            renderer.render_scene(&scene, size(DevicePixels(32), DevicePixels(32)))?;
        }
        renderer.render_scene_to_image(&scene, size(DevicePixels(32), DevicePixels(32)))?;

        assert_eq!(renderer.take_gpu_stats()?.frame_times.len(), 3);
        assert!(renderer.take_gpu_stats()?.frame_times.is_empty());
        Ok(())
    }

    #[test]
    fn render_to_image_rejects_zero_sized_layer() -> Result<()> {
        let mut renderer = MetalRenderer::new(Default::default(), false, false)?;
        for (width, height) in [(0, 0), (0, 64), (64, 0)] {
            renderer.update_drawable_size(size(DevicePixels(width), DevicePixels(height)));
            assert!(renderer.render_to_image(&Scene::default()).is_err());
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn blur_bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            gpui::point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    #[cfg(target_os = "macos")]
    fn blur_quad(scene: &mut Scene, bounds: Bounds<ScaledPixels>, color: gpui::Hsla) {
        scene.insert_primitive(gpui::Quad {
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            ..Default::default()
        });
    }

    #[cfg(target_os = "macos")]
    fn blur_effect(bounds: Bounds<ScaledPixels>, radius: f32, opacity: f32) -> BackdropBlur {
        BackdropBlur {
            bounds,
            content_mask: ContentMask { bounds },
            corner_radii: Corners::default(),
            radius: ScaledPixels(radius),
            opacity,
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn backdrop_blur_mixes_premultiplied_color_inside_the_rounded_ancestor_clip() -> Result<()> {
        let mut renderer = MetalRenderer::new_headless(Default::default())?;
        renderer.update_transparency(true);
        let viewport = size(DevicePixels(33), DevicePixels(25));
        let draw = |renderer: &mut MetalRenderer, radius, opacity| -> Result<RgbaImage> {
            let mut scene = Scene::default();
            blur_quad(
                &mut scene,
                blur_bounds(0.0, 0.0, 16.0, 25.0),
                gpui::rgba(0xff000080).into(),
            );
            let mut effect = blur_effect(blur_bounds(12.0, 2.0, 18.0, 23.0), radius, opacity);
            effect.content_mask.bounds = blur_bounds(13.0, 3.0, 14.0, 20.0);
            effect.corner_radii = Corners::all(ScaledPixels(7.0));
            scene.insert_backdrop_blur(effect);
            scene.finish();
            renderer.render_scene_to_image(&scene, viewport)
        };

        let original = draw(&mut renderer, 0.0, 1.0)?;
        assert_eq!(original, draw(&mut renderer, 8.0, 0.0)?);
        assert_eq!(original, draw(&mut renderer, f32::NAN, 1.0)?);
        assert_eq!(original, draw(&mut renderer, -4.0, 1.0)?);
        assert!(renderer.backdrop.scratch.is_none());
        let half = draw(&mut renderer, 8.0, 0.5)?;
        let full = draw(&mut renderer, 8.0, 1.0)?;

        // Pixels inside the rounded shape are unchanged if clipped by an
        // ancestor. The clipped top-left corner also stays outside the shape.
        for (x, y) in [(13, 3), (12, 12), (27, 12), (17, 2), (17, 23)] {
            assert_eq!(full.get_pixel(x, y), original.get_pixel(x, y), "{x}, {y}");
        }
        assert_eq!(original.get_pixel(16, 12).0, [0, 0, 0, 0]);
        let [red, green, blue, alpha] = full.get_pixel(16, 12).0;
        assert!((16..110).contains(&alpha), "{alpha}");
        assert!(red.abs_diff(alpha) <= 1);
        assert_eq!([green, blue], [0, 0]);
        assert!(half.get_pixel(16, 12).0[3].abs_diff(alpha / 2) <= 1);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn backdrop_blur_preserves_paint_order_across_overlapping_filters() -> Result<()> {
        let mut renderer = MetalRenderer::new_headless(Default::default())?;
        let viewport = size(DevicePixels(64), DevicePixels(32));
        let draw = |renderer: &mut MetalRenderer, edge, effects: usize, foreground| {
            let mut scene = Scene::default();
            blur_quad(&mut scene, blur_bounds(0.0, 0.0, 64.0, 32.0), gpui::black());
            blur_quad(&mut scene, blur_bounds(0.0, 0.0, edge, 32.0), gpui::white());
            if effects >= 1 {
                scene.insert_backdrop_blur(blur_effect(
                    blur_bounds(8.0, 0.0, 44.0, 32.0),
                    8.0,
                    1.0,
                ));
            }
            // This stripe should remain sharp except where the second read sees it.
            blur_quad(&mut scene, blur_bounds(30.0, 0.0, 2.0, 32.0), gpui::red());
            if effects >= 2 {
                scene.insert_backdrop_blur(blur_effect(
                    blur_bounds(12.0, 0.0, 44.0, 32.0),
                    8.0,
                    1.0,
                ));
            }
            blur_quad(&mut scene, blur_bounds(34.0, 0.0, 3.0, 32.0), foreground);
            scene.finish();
            renderer.render_scene_to_image(&scene, viewport)
        };

        let original = draw(&mut renderer, 27.0, 0, gpui::black())?;
        let one = draw(&mut renderer, 27.0, 1, gpui::black())?;
        let two = draw(&mut renderer, 27.0, 2, gpui::black())?;
        assert_eq!(original.get_pixel(27, 16).0, [0, 0, 0, 255]);
        assert!(one.get_pixel(27, 16).0[1] > 20);
        assert_eq!(one.get_pixel(30, 16).0, [255, 0, 0, 255]);
        let [red, green, _, alpha] = two.get_pixel(30, 16).0;
        assert!(red > green + 20 && red < 235);
        assert_eq!(alpha, 255);

        let future_white = draw(&mut renderer, 27.0, 2, gpui::white())?;
        assert_eq!(two.get_pixel(33, 16), future_white.get_pixel(33, 16));
        assert_eq!(future_white.get_pixel(34, 16).0, [255; 4]);
        let shifted = draw(&mut renderer, 37.0, 2, gpui::white())?;
        assert!(shifted.get_pixel(27, 16).0[1] > two.get_pixel(27, 16).0[1] + 30);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn backdrop_blur_softens_atlas_glyphs_behind_it() -> Result<()> {
        use gpui::{AtlasKey, FontId, GlyphId, MonochromeSprite, PlatformAtlas, RenderGlyphParams};

        let mut renderer = MetalRenderer::new_headless(Default::default())?;
        let key = AtlasKey::Glyph(RenderGlyphParams {
            font_id: FontId(0),
            glyph_id: GlyphId(0),
            font_size: gpui::px(7.0),
            subpixel_variant: Point::default(),
            scale_factor: 1.0,
            is_emoji: false,
            subpixel_rendering: false,
            dilation: 0,
        });
        // A capital I, with known edge pixels independent of installed fonts.
        let raster: [u8; 35] = [
            255, 255, 255, 255, 255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 0, 0, 255,
            0, 0, 0, 0, 255, 0, 0, 255, 255, 255, 255, 255,
        ];
        let tile = renderer
            .sprite_atlas()
            .get_or_insert_with(key, &mut || {
                Ok(Some((size(5.into(), 7.into()), raster.as_slice().into())))
            })?
            .context("allocating test glyph")?;
        let mut scene = Scene::default();
        let paint_glyph = |scene: &mut Scene, x| {
            let bounds = blur_bounds(x, 8.0, 5.0, 7.0);
            scene.insert_primitive(MonochromeSprite {
                bounds,
                content_mask: ContentMask { bounds },
                tile,
                color: gpui::white(),
                order: 0,
                animation: Default::default(),
                transformation: Default::default(),
            });
        };
        paint_glyph(&mut scene, 8.0);
        scene.insert_backdrop_blur(blur_effect(blur_bounds(0.0, 0.0, 32.0, 24.0), 5.0, 1.0));
        paint_glyph(&mut scene, 20.0);
        scene.finish();

        let image = renderer.render_scene_to_image(&scene, size(32.into(), 24.into()))?;
        assert!((20..235).contains(&image.get_pixel(10, 11).0[0]));
        assert!(image.get_pixel(9, 11).0[0] > 10);
        assert_eq!(image.get_pixel(22, 11).0, [255; 4]);
        assert_eq!(image.get_pixel(21, 11).0, [0, 0, 0, 255]);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn backdrop_blur_falls_back_on_allocation_and_encoding_failures_and_recovers() -> Result<()> {
        let mut renderer = MetalRenderer::new_headless(Default::default())?;
        // RenderTarget-only exercises the same GPU intermediate route as a
        // framebuffer-only drawable, while allowing readback for assertions.
        let descriptor = MTLTextureDescriptor::new();
        unsafe {
            descriptor.setWidth(33);
            descriptor.setHeight(25);
        }
        descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        descriptor.setStorageMode(if renderer.is_apple_gpu {
            MTLStorageMode::Shared
        } else {
            MTLStorageMode::Managed
        });
        let target = renderer
            .device
            .newTextureWithDescriptor(&descriptor)
            .context("allocating test target")?;
        let draw = |renderer: &mut MetalRenderer, edge, with_blur| -> Result<RgbaImage> {
            let bounds = blur_bounds(0.0, 0.0, 33.0, 25.0);
            let nested_bounds = blur_bounds(27.0, 0.0, 5.0, 5.0);
            let mut scene = Scene::default();
            blur_quad(&mut scene, bounds, gpui::black());
            blur_quad(&mut scene, blur_bounds(0.0, 0.0, edge, 25.0), gpui::white());
            scene.push_layer();
            scene.push_layer();
            blur_quad(&mut scene, nested_bounds, gpui::rgb(0x0000ff).into());
            scene.pop_layer();
            if with_blur {
                scene.insert_backdrop_blur(blur_effect(
                    blur_bounds(0.0, 0.0, 24.0, 25.0),
                    8.0,
                    1.0,
                ));
            }
            blur_quad(&mut scene, nested_bounds, gpui::rgb(0xff0000).into());
            scene.pop_layer();
            blur_quad(&mut scene, bounds, gpui::rgba(0x00000066).into());
            scene.finish();
            objc2::rc::autoreleasepool(|_| {
                let buffer = renderer.render_frame(&scene, &target, size(33.into(), 25.into()))?;
                if !renderer.is_apple_gpu {
                    let blit = buffer
                        .blitCommandEncoder()
                        .context("creating readback encoder")?;
                    blit.synchronizeResource(ProtocolObject::from_ref(&*target));
                    blit.endEncoding();
                }
                buffer.commit();
                buffer.waitUntilCompleted();
                assert_eq!(buffer.status(), MTLCommandBufferStatus::Completed);
                read_texture_to_image(&target)
            })
        };

        let reference = draw(&mut renderer, 12.0, false)?;
        assert_eq!(reference.get_pixel(29, 2).0, [0, 0, 153, 255]);
        renderer.backdrop.fail_scratch_allocation = true;
        let fallback = draw(&mut renderer, 12.0, true)?;
        assert_eq!(reference, fallback);
        assert!(renderer.backdrop.scene_target.is_none());

        renderer.backdrop.fail_scratch_allocation = false;
        let recovered = draw(&mut renderer, 19.0, true)?;
        assert!(renderer.backdrop.scene_target.is_some());
        assert_eq!(recovered.get_pixel(8, 12), reference.get_pixel(8, 12));
        assert!((15..140).contains(&recovered.get_pixel(19, 12).0[0]));

        renderer.backdrop.fail_filter_encoder = true;
        assert_eq!(reference, draw(&mut renderer, 12.0, true)?);
        renderer.backdrop.fail_filter_encoder = false;
        assert_eq!(recovered, draw(&mut renderer, 19.0, true)?);
        assert_eq!(reference, draw(&mut renderer, 12.0, false)?);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn backdrop_blur_clamps_window_edges_across_resizes() -> Result<()> {
        let mut renderer = MetalRenderer::new_headless(Default::default())?;
        let make_scene = |width: i32, height: i32, edge, radius| {
            let bounds = blur_bounds(0.0, 0.0, width as f32, height as f32);
            let mut scene = Scene::default();
            blur_quad(
                &mut scene,
                blur_bounds(0.0, 0.0, edge, height as f32),
                gpui::white(),
            );
            scene.insert_backdrop_blur(blur_effect(bounds, radius, 1.0));
            scene.finish();
            scene
        };

        let first = make_scene(33, 25, 16.0, 4.0);
        let first_size = size(33.into(), 25.into());
        let first_image = renderer.render_scene_to_image(&first, first_size)?;
        let larger = make_scene(67, 51, 32.0, 8.0);
        let larger_size = size(67.into(), 51.into());
        let larger_image = renderer.render_scene_to_image(&larger, larger_size)?;

        assert_eq!(first_image.get_pixel(0, 0).0, [255; 4]);
        assert_eq!(larger_image.get_pixel(66, 50).0, [0, 0, 0, 255]);
        assert_eq!(
            larger_image.get_pixel(32, 0),
            larger_image.get_pixel(32, 50)
        );
        assert!(
            first_image.get_pixel(16, 12).0[0].abs_diff(larger_image.get_pixel(33, 25).0[0]) < 25
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn backdrop_blur_retires_pending_textures_after_resize_and_teardown() -> Result<()> {
        let mut renderer = MetalRenderer::new_headless(Default::default())?;
        let gate = renderer
            .command_queue
            .commandBuffer()
            .context("creating queue gate")?;
        // A buffer enqueued ahead of the test frames holds them in submission
        // order until it commits, even if this GPU could render them immediately.
        gate.enqueue();
        let frames = objc2::rc::autoreleasepool(|_| -> Result<_> {
            let mut submit = |edge: i32| -> Result<_> {
                let extent = size(DevicePixels(edge), DevicePixels(edge));
                let bounds = blur_bounds(0.0, 0.0, edge as f32, edge as f32);
                let mut scene = Scene::default();
                blur_quad(&mut scene, bounds, gpui::white());
                scene.insert_backdrop_blur(blur_effect(bounds, 4.0, 1.0));
                scene.finish();

                let target = backdrop_texture(
                    &renderer.device,
                    [edge as usize; 2],
                    MTLPixelFormat::BGRA8Unorm,
                    MTLTextureUsage::RenderTarget,
                )?;
                let buffer = renderer.render_frame(&scene, &target, extent)?;
                let scratch = renderer.backdrop.scratch.as_ref().context("blur scratch")?;
                let scene_target = renderer
                    .backdrop
                    .scene_target
                    .as_deref()
                    .context("sampleable scene target")?;
                anyhow::ensure!(
                    scratch.snapshot.width() == edge as usize
                        && scene_target.width() == edge as usize,
                    "expected blur textures sized for the current frame"
                );
                let textures = [
                    objc2::rc::Weak::new(&*scratch.snapshot),
                    objc2::rc::Weak::new(&*scratch.first),
                    objc2::rc::Weak::new(&*scratch.second),
                    objc2::rc::Weak::new(scene_target),
                ];
                buffer.commit();
                Ok((buffer, textures))
            };
            let first = submit(33)?;
            let resized = submit(67)?;
            Ok((first, resized))
        });

        drop(renderer);
        let pending = frames.as_ref().is_ok_and(|(first, resized)| {
            [first, resized].iter().all(|(buffer, textures)| {
                buffer.status() == MTLCommandBufferStatus::Committed
                    && textures.iter().all(|texture| texture.load().is_some())
            })
        });
        gate.commit();

        let (first, resized) = frames?;
        assert!(
            pending,
            "both pending buffers should retain their blur textures"
        );
        for (buffer, textures) in [first, resized] {
            buffer.waitUntilCompleted();
            assert_eq!(buffer.status(), MTLCommandBufferStatus::Completed);
            drop(buffer);
            assert!(textures.iter().all(|texture| texture.load().is_none()));
        }
        Ok(())
    }

    #[test]
    fn render_core_video_surface() {
        let surface_properties_key = unsafe { kCVPixelBufferIOSurfacePropertiesKey };
        let attributes = CFDictionary::from_slices(
            &[surface_properties_key],
            &[&*CFDictionary::<CFType, CFType>::empty()],
        );
        let mut image_buffer = ptr::null_mut();
        assert_eq!(
            unsafe {
                CVPixelBufferCreate(
                    None,
                    16,
                    16,
                    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                    Some(attributes.as_opaque()),
                    ptr::NonNull::from(&mut image_buffer),
                )
            },
            kCVReturnSuccess
        );
        let image_buffer = ptr::NonNull::new(image_buffer).unwrap();
        let image_buffer = unsafe { CFRetained::from_raw(image_buffer) };
        unsafe {
            assert_eq!(
                CVPixelBufferLockBaseAddress(&image_buffer, CVPixelBufferLockFlags::empty()),
                kCVReturnSuccess
            );
            for plane in 0..2 {
                let bytes = CVPixelBufferGetBaseAddressOfPlane(&image_buffer, plane).cast::<u8>();
                let length = CVPixelBufferGetBytesPerRowOfPlane(&image_buffer, plane)
                    * CVPixelBufferGetHeightOfPlane(&image_buffer, plane);
                slice::from_raw_parts_mut(bytes, length).fill(128);
            }
            assert_eq!(
                CVPixelBufferUnlockBaseAddress(&image_buffer, CVPixelBufferLockFlags::empty()),
                kCVReturnSuccess
            );
        }

        let bounds = Bounds {
            origin: Point::default(),
            size: size(ScaledPixels(16.0), ScaledPixels(16.0)),
        };
        let mut scene = Scene::default();
        scene.insert_primitive(PaintSurface {
            order: 0,
            bounds,
            content_mask: ContentMask { bounds },
            image_buffer: image_buffer.clone(),
        });
        drop(image_buffer);
        scene.finish();

        let mut renderer =
            MetalRenderer::new_headless(Arc::new(Mutex::new(InstanceBufferPool::default())))
                .unwrap();
        let image = renderer
            .render_scene_to_image(&scene, size(DevicePixels(16), DevicePixels(16)))
            .unwrap();
        for image::Rgba([red, green, blue, alpha]) in image.pixels() {
            assert!(red.abs_diff(128) <= 2);
            assert!(green.abs_diff(128) <= 2);
            assert!(blue.abs_diff(128) <= 2);
            assert_eq!(*alpha, 255);
        }

        let descriptor = MTLTextureDescriptor::new();
        unsafe {
            descriptor.setWidth(16);
            descriptor.setHeight(16);
        }
        descriptor.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        descriptor.setUsage(MTLTextureUsage::RenderTarget);
        let uses_shared_storage = cfg!(target_os = "ios") || renderer.is_apple_gpu;
        descriptor.setStorageMode(if uses_shared_storage {
            MTLStorageMode::Shared
        } else {
            MTLStorageMode::Managed
        });
        let target_texture = renderer
            .device
            .newTextureWithDescriptor(&descriptor)
            .unwrap();
        let command_buffer = renderer
            .render_frame(
                &scene,
                &target_texture,
                size(DevicePixels(16), DevicePixels(16)),
            )
            .unwrap();
        if !uses_shared_storage {
            let blit = command_buffer.blitCommandEncoder().unwrap();
            blit.synchronizeResource(ProtocolObject::from_ref(&*target_texture));
            blit.endEncoding();
        }
        drop(scene);
        drop(renderer);
        command_buffer.commit();
        command_buffer.waitUntilCompleted();
        assert_eq!(command_buffer.status(), MTLCommandBufferStatus::Completed);
        assert_eq!(read_texture_to_image(&target_texture).unwrap(), image);
    }
}

#[cfg(target_os = "macos")]
#[repr(C)]
enum ExternalCompositorInputIndex {
    Instance = 2,
    Texture = 0,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct ExternalCompositorBounds {
    bounds: Bounds<ScaledPixels>,
    content_mask: ContentMask<ScaledPixels>,
    alpha_premultiplied: u32,
}
