# GPUI backdrop blur
> Date: 2026-12-14 | Status: Architecture approved, integration revised

## Overview

Let an overlay soften previously painted content in the same window while keeping
its own controls crisp. The first consumer is the CTRL Editor dashboard. Deliver
the effect on native macOS Metal and preserve ordinary painting on unsupported
renderers. Other backend implementations, changes to window transparency and
adoption by other dialogs are outside this scope.

## Invariants

- **ALWAYS** sample the current frame at the effect's paint position, including
  earlier external compositor content. Preserve the order of subsequent draws.
- **NEVER** sample the overlay itself, a previous presentation or the desktop.
- **NEVER** read pixels back to the CPU, block for a screenshot or schedule
  animation frames just to maintain a stationary blur.
- **ALWAYS** leave layout, hit testing, accessibility, focus and event routing
  unchanged. The caller owns visibility, transitions and dismissal.

## Requirements

- [ ] Expose an optional logical-pixel radius on styled elements. Unset, zero,
  negative and non-finite radii produce ordinary painting without blur work.
- [ ] Honor effective opacity, element bounds, rounded corners and ancestor clips.
  At zero opacity leave the backdrop untouched. At full opacity show the filtered
  image under the element's normal background. Interpolate between these states.
- [ ] Keep the filter GPU-resident. On unavailable support or recoverable resource
  failure skip only the filter and preserve all other drawing, including dimming.
- [ ] Support the dashboard at 4 logical pixels with its existing 80% black tint,
  opening and closing animation, panel geometry and title-bar paint boundary.

## Proposed Design

The [external compositor](../src/external_compositor.rs) provides a
precedent for ordered GPU content. A producer slot supplies one texture and
cannot see the surrounding text, controls and other slots. The renderer owns
the combined image. Extend its scene ordering and resource lifecycle there.
Window background blur and shadow softness operate on different inputs.

Proposed locations on the target fork branch, relative to repository root:

```text
crates/
  gpui/src/
    styled.rs                 Element styling entry point
    style.rs                  Optional radius and paint placement
    window.rs                 Effective opacity, mask and device scale
    scene.rs                  Ordered backdrop operation and batch boundary
  gpui_apple/src/
    metal_renderer.rs         Pass boundaries and intermediate texture lifetime
    shaders.metal             Filtering and clipped composition
  gpui_wgpu/src/wgpu_renderer.rs       Unsupported effect handling
  gpui_d3d11/src/directx_renderer.rs Unsupported effect handling
```

### Rendering contract

**Rendering barrier.** Split the paint stream into ordered segments at every
backdrop read. No sorting, batching, opaque prepass or replay may move a draw
across that boundary, including within a layer or across the filter halo.

A proposed call is `.backdrop_blur(px(4.0))`. Keep the radius independent of
tint. Record the effect before the element's background and foreground. Ensure
[scene batching](../src/scene.rs) and replay respect this read of prior draws.
A later overlapping effect sees earlier completed composition in paint order.

In the [Metal renderer](../../gpui_apple/src/metal_renderer.rs), make the
completed color content sampleable before filtering. Use an intermediate target
where drawable sampling is unavailable. Downsample, apply a light separable
Gaussian blur and composite back before resuming normal draws. Keep read and
write targets separate. Preserve premultiplied alpha and apply effective opacity
once to the mix between original and filtered pixels.

Convert logical radius to device space once, accounting for the downsample
factor. Include the filter footprint around the output region, clamp sampling at
window edges and mask writes to the visible shape. Skip empty regions. Reuse
compatible scratch textures safely across GPU submissions. Revalidate extents
and scale on resize or display changes. Retire replaced resources after in-flight
use and release them on renderer teardown. Keep the ordinary path for scenes
without an active effect.

### Editor integration

The canonical implementation lives in Git commits in kirkwoodwest/zed. Start
a fresh fork branch at the complete zed-industries/zed history ending at
`344bcda06a42124147911e689684d48a8853ef6b`, the Editor's current base.
Import the existing CTRL compositor and resize changes there first. The older
compatibility branch holds planning history only for this work. Never merge its
divergent renderer or maintain a second blur implementation.

CTRL paths below are relative to the Vesper checkout. The preparer at
`apps/editor-gpui/patches/prepare-macro-editor.sh` must ultimately resolve
the entire Zed workspace from one immutable full fork commit and verify its
identity even on cache hits. Generate any transitional
`apps/editor-gpui/patches/macro-editor-zed.patch` exclusively from the fork
diff against the base. Verify parity, then remove it and its application logic
when the clean fork build passes. Retain unrelated patches. Future upstream
updates merge into the fork and consumers advance their pins independently.
Tunnel needs no CTRL files or coordinated release. Changing Tunnel is outside scope.

Apply the effect to the dashboard backdrop in
`apps/editor-gpui/src/dashboard/mod.rs`
only. Drive its effective opacity with the existing transition progress and use
a constant 80% black background so the tint fades once. Keep the panel and About
logo outside that opacity scope. Preserve the inactive closing layer's input
behavior and discard stale transition completions on reopen. No new preference.

## Verification / Definition of Done

- [ ] Render a high-contrast pattern with text and an external texture behind a
  translucent overlay. Both soften inside it. Foreground text stays sharp.
  Move the pattern and overlap two effects to verify current-frame paint order.
- [ ] Compare zero, partial and full opacity against an unfiltered reference.
  Check rounded and ancestor-clipped edges, window corners and empty bounds.
  Outside pixels stay unchanged and no dark fringe or tint doubling appears.
- [ ] Exercise disabled and invalid radii, unsupported rendering and simulated
  scratch allocation failure. Normal content and tint survive. A subsequent
  supported frame recovers without stale pixels.
- [ ] Inspect a Metal frame capture for GPU-only passes and the no-effect path.
  Resize repeatedly, change backing scale and close the window. Check consistent
  apparent softness, bounded memory, resource retirement and no idle frame loop.
- [ ] Verify upstream ancestry and parity with the previously patched source before
  adding blur. Prepare the editor from the exact fork SHA without a Zed patch in a clean
  staging directory. Build and run the signed macOS editor with that dependency.
  Confirm blur on native controls and the viewport together. A dim-only result
  on supported Metal fails acceptance.
- [ ] Open from the title bar and palette. Check Settings and About, rapid
  close/reopen, resize, scrolling, logo drag, Escape, outside click and focus
  restoration. Verify a smooth fade in both directions, sharp panel and title
  bar, and a fully restored workspace after dismissal.

- [ ] Confirm a stale prepared tree cannot pass as the selected fork revision.
  Verify all GPUI packages resolve together and a fresh consumer can obtain
  that commit directly from the fork.
- [ ] Before acceptance report p95 CPU and GPU frame time in milliseconds for
  the original dim-only editor, the new build with blur disabled and the new
  build with 4px blur. Match hardware, workload, resolution, scale, build and
  sampling conditions. Report sample counts, variability and deltas. Separate
  renderer overhead from filter cost. Missing GPU evidence blocks acceptance.
