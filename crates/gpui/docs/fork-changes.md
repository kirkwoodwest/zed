# GPUI fork changes

The compatibility import starts at Zed upstream commit
`344bcda06a42124147911e689684d48a8853ef6b`. It carries the former Editor Zed
patch with SHA-256 `c8a00f7ac585c5b44275038f030b59673c34dbdf2f468cdf2e3ff620e78367cb`.

## Compatibility changes

- GPUI adds a per-window [external compositor registry](../src/external_compositor.rs)
  and a [styled element](../src/elements/external_compositor.rs) that records an
  external slot in the scene. The registry owns handle generations, deferred
  removal, and context invalidation. Backends resolve slots at their paint
  position. The element can paint a background while a frame is unavailable.
- The Apple renderer composites external textures using Metal. The Windows
  D3D11 renderer can enable `external-compositor` to share the producer's DX12
  resources through D3D11On12. The generic WGPU renderer skips the slot batch and
  continues ordinary drawing. The [producer API](../../gpui_wgpu/src/external_compositor.rs)
  lives in `gpui_wgpu` and is shared by the native integrations.
- On macOS, the backing layer anchors the previous frame at the top left during
  live resize. AppKit's transaction frame requires presentation during live
  resize, including when a display-link tick already consumed the invalidation.
- The import switches workspace `wgpu` from upstream's Git revision `40f4aac8`
  to crates.io `=30.0.1`. It adds `gpui_wgpu` to `gpui_apple` on macOS, optional
  `gpui_wgpu` and `pollster` to `gpui_d3d11` on Windows, and `objc2` to
  `gpui_wgpu` on macOS. The separately reconciled workspace lockfile records
  those edges and resolves the WGPU runtime to crates.io `wgpu` 30.0.1 with
  compatible 30.0.2 components. The `gpui_wgpu` shader-validation dev-dependency
  still resolves `naga` from `40f4aac8`. The WGPU runtime uses crates.io `naga`
  30.0.2.

## Backdrop blur

- `Styled::backdrop_blur` captures previously painted window content, including
  earlier external textures. The scene splits its sort and replay order at
  each blur operation, so later content stays crisp.
- On macOS, Metal draws active blur frames in painter order. At each barrier it
  snapshots the clipped region and filter halo on the GPU, filters premultiplied
  color in separate textures, then resumes the scene pass. It mixes the result
  with the snapshot using the rounded clip and effective opacity. Framebuffer-only
  drawables receive the composed scene from a sampleable intermediate.
- Ordinary frames retain the opaque depth prepass and render straight to their
  target. If blur is unavailable, the renderer restores ordinary nested layer
  order before uploading instances, including the current pose of animated sprites.

## Upstream upgrades

1. Merge the intended revision from `zed-industries/zed` into the fork. Review
   changes to the scene, frame callbacks, renderer passes and shader bindings
   against the compatibility changes above.
2. Review WGPU changes together with the producers. Verify that they resolve one
   compatible WGPU source, that the Metal device matching and DX12 resource
   wrapping still work, and that surface transparency and resize behavior have
   the intended upstream fixes. Check the workspace lockfile after changing a
   source or dependency edge and review the resulting dependency delta.
3. Run the GPUI external compositor lifecycle tests and compile each affected
   renderer for its supported target. In a signed macOS Editor build, verify a
   populated viewport and About logo, native live resize and ordinary dimming.
   On Windows, test the feature-enabled D3D11 compositor and live resize. Check
   that unsupported renderers still draw ordinary scene content and the slot's
   fallback background.
4. Confirm a clean checkout can fetch the reviewed full fork commit. Update each
   downstream pin independently and verify the consumer's resolved GPUI package
   paths and locked build.
