# GPUI backdrop blur — Implementation Plan
> **Spec**: [Backdrop blur](./backdrop-blur.spec.md)
> **Status**: Phase 3 blocked on fork publication

## Phase Overview

| Phase | Scope | Approach |
|---|---|---|
| 1 | Establish the canonical fork and verify existing behavior | with-review |
| 2 | Implement the rendering barrier once on that base | with-review |
| 3 | Pin the Editor to the verified fork and retire the Zed patch | with-review |
| 4 | Adopt blur and measure the signed dashboard | with-review |

Model routing: Sol for substantial implementation, integration and independent review. Main session selected externally. Each phase owns integration and needs a fresh worker. No Luna groups. Waves are global and serial.

## Design and reuse

Use **kirkwoodwest/zed** as the only GPUI source maintained by CTRL. The current planning checkout is shallow, lacks the required base and has MSIsunny/zed as upstream. Preserve it. Use a separate full-history checkout with zed-industries/zed as upstream. The target is the Editor's base **344bcda06a42124147911e689684d48a8853ef6b** (B), plus the existing compatibility changes (C), then the rendering change (F). C and F denote actual full Git SHAs recorded at execution. Carry these two planning documents onto the new branch without importing unrelated commits. Preserve history on subsequent upstream merges.

CTRL paths resolve from ctrl-vesper. Local inspection used db4c26dcb2e164f785efc5e989518aa8a80c27a3. No remote CTRL link is required. Read `apps/editor-gpui/Cargo.toml`, `apps/editor-gpui/patches/prepare-macro-editor.sh` and `apps/editor-gpui/src/dashboard/mod.rs` locally. Keep the Cargo path graph and replace the preparation source. Tunnel can pin F separately. No Tunnel or Touch changes. Keep CTRL-specific references out of runtime code and review fork-bound artifacts for private details before publication.

[Div](../src/elements/div.rs) supplies inherited opacity to [Style paint](../src/style.rs). Reuse its clamped radii and the [window](../src/window.rs) mask and scale. The [scene](../src/scene.rs) replays paint operations and groups by bounds, layer order and primitive kind. A filter reads pixels beyond its write bounds. A new kind alone cannot prevent reordering across that read, especially within a shared layer. Segment batching at each effect, preserving replay and range indices. External slots provide only their producer texture. They cannot filter earlier GPUI text and controls.

The target [Metal renderer](../../gpui_apple/src/metal_renderer.rs) uses objc2, depth and an opaque prepass. Its [shader](../../gpui_apple/src/shaders.metal) omits opaque rectangles in the regular pass. Preserve both optimizations when inactive. External compositor slots cannot supply the previously composed scene. Use the existing pass and submission lifecycle. Fork links refer to the target tree after P1.

### Performance protocol (P1 and P4)

Capture A (original patched Editor, tint only), B0 (final fork and dashboard with radius disabled in a disposable build) and B4 (same final sources at 4px). Preserve A's binary and repeat it alongside B0 and B4. No shipped benchmark toggle. Use the same optimized profile, signing, host, power mode, scale, window size, fixture, populated viewport, native text, section and input sequence. Hold tint and transitions fixed. Measure repeated open/close and sustained Settings scrolling separately. Warm caches first, alternate run order over at least three runs per variant and gather at least 300 active frames per workload per variant. Keep idle outside timings and check it separately.

Use Instruments Metal System Trace with matched frame boundaries. CPU frame time runs from app frame work start through submission, excluding display sleep. GPU time spans first related GPU work through final composition for that frame, including producer work without double counting overlap. Correlate submissions across queues. Validate boundaries on A before relying on traces. Headless bench-support command buffer timestamps cover only renderer work. Neither those alone nor FPS substitutes for native measurements. Disable validation and frame capture during timed runs.

Report host, binaries, SHAs, workload, counts, missing samples, per-run range and nearest-rank p95 (sorted sample at ceil(0.95 × N)) in ms for each metric and workload. Give absolute and percentage changes B0−A, B4−B0 and B4−A. Investigate regressions and disclose the cost. No numerical budget was specified. Missing or incomparable traces mean **Verification blocked** until the same workload supplies valid CPU and GPU data. Keep raw evidence outside source control.

## Phase 1: Canonical compatibility baseline
**Status**: [x]

### Execution record

Phase 1 passed. First and final review /root/p1_review PASS_WITH_NOTES, no fixes or recovery. All workers and review requested gpt-6.2-sol medium for integration or independent verification, no fallback. Source import and lock reconciliation are separate commits. Original planning snapshot 6593653 transferred to the new branch with this updated record. No PR.

- /root/import_fork confirmed 41,218 commits, 4,425 files compared, all 32 imported paths identical. Binary replay matched. Evidence /private/tmp/gpui-fork-import. See [fork changes](./fork-changes.md).
- /root/fork_lock ran cargo update --workspace --locked --offline after reconciliation, zero changes. Evidence /private/tmp/gpui-fork-lock.
- /root/baseline preserved A in /private/tmp/gpui-blur-A. Its initial uncorrelated trace is superseded by /root/timings in /private/tmp/gpui-blur-M/README.md. Temporary identical frame markers required for all comparison variants. Three warmed batches, open/close 673 frames at CPU/GPU p95 7.197/3.788 ms, scrolling 330 at 7.599/3.569 ms. Metal System Trace matched 1,881 submissions on two queues, 209 frames, worst span difference 1.896 ms, median near zero. No idle submissions. Review recomputed counts and timings. Repeat A interleaved with final variants in P4.
- /root/integration built the candidate with cargo build --release --locked --offline --features developer --manifest-path apps/editor-gpui/Cargo.toml. All 14 Zed paths point to the fork. 552 resolved nodes matched. Signed macOS APC controller, Settings dimming, About logo and actual edge drag 1560×890 → 1650×890 → 1650×836 passed. See /private/tmp/gpui-blur-C. Use fresh-inode replacement before signing. Foreign platforms unverified.


P1-M follows P1-A HANDOFF. Sol medium owns remaining T1 correlation and timing only in disposable staging. Metal System Trace exposed encoding but no GPUI frame start. Use explicit matched frame instrumentation on temporary benchmark copies when necessary, consistent for A/B0/B4. Do not restage before trace finalization or share the signed app with P1-V.


P1-L (/root/fork_lock) reported locked offline resolution with runtime wgpu 30.0.1. P1-A released Cargo after signing A. P1-V may build now in separate staging from the integrated candidate, deferring signed app use until A releases it.


P1-L follows P1-G1 before P1-V, Sol medium, owning Cargo.lock and corresponding fork-changes.md entry only. Imported wgpu source switch requires resolving the full fork lock separately from source parity. P1-G1 (/root/import_fork) reported 32 paths match B plus patch and disposable replay tree 72af1b3da9fbb8d75bd4a59c195a60997f08c4d6. P1-A (/root/baseline) owns baseline A independently.


CTRL db4c26dcb2e164f785efc5e989518aa8a80c27a3 and planning fork 6593653795a163f9158803f6dee622305ecd9da0 clean at preflight. New implementation root .worktrees/zed-canonical starts at B, verify before editing. Coordinator GPT-6. Supersede the single-worker schedule for P1. Native performance capture and fork import are independent domains. Parallel wave 1 P1-A owns T1 (disposable evidence only), P1-G1 owns T2 and T3 (listed fork paths plus README.md for the upstream AGENTS review marker only, excluded from code parity, and crates/gpui/docs/fork-changes.md documenting additions and upgrade checks). P1-V owns T4 after both, serialized lane target and signed app. No CTRL tracked changes. All Sol medium. Check parity on candidate tree before review and commit. No pushes.

**Goal**: Prove C reproduces the current Editor dependency on upstream history before adding any effects.

### Tasks
- [x] P1-T1: Preserve the existing signed dim-only baseline A, record CTRL revision, patch digest and dependency paths, and capture baseline timings per protocol. Preserve unrelated prepared trees.
- [x] P1-T2: Fetch the official history and confirm the full B commit, non-shallow repository and canonical origin. Branch at B. Transfer only the two reviewed documents. Apply the existing Zed patch with git apply --check then --index in the fork. Commit existing changes separately from new behavior. Verify C descends from B and inspect every changed path and file mode.
- [x] P1-T3: Compare the C source against a clean digest-verified B archive plus the original patch. Generate git diff --binary B C and replay on pristine B. Check identical tracked content excluding planning docs and known archive metadata. Resolve any workspace lock drift from the imported manifest changes in a separately reviewed fork commit if required and document that delta before freezing C.
- [x] P1-T4: Stage C directly in a disposable Editor dependency tree with unchanged Kit and palette. Validate the existing compositor and resize behavior. Preserve this known-good revision for rollback.

### Files
| Operation | File | Change |
|---|---|---|
| [M] | `Cargo.toml` | Import existing compatibility delta |
| [M] | `crates/gpui/Cargo.toml` | Import existing compatibility delta |
| [A] | `crates/gpui/src/elements/external_compositor.rs` | Import existing compatibility delta |
| [M] | `crates/gpui/src/elements/mod.rs` | Import existing compatibility delta |
| [A] | `crates/gpui/src/external_compositor.rs` | Import existing compatibility delta |
| [M] | `crates/gpui/src/gpui.rs` | Import existing compatibility delta |
| [M] | `crates/gpui/src/platform.rs` | Import existing compatibility delta |
| [M] | `crates/gpui/src/scene.rs` | Import existing compatibility delta |
| [M] | `crates/gpui/src/window.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_apple/Cargo.toml` | Import existing compatibility delta |
| [M] | `crates/gpui_apple/build.rs` | Import existing compatibility delta |
| [A] | `crates/gpui_apple/src/external_compositor.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_apple/src/gpui_apple.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_apple/src/metal_renderer.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_apple/src/shaders.metal` | Import existing compatibility delta |
| [M] | `crates/gpui_d3d11/Cargo.toml` | Import existing compatibility delta |
| [M] | `crates/gpui_d3d11/build.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_d3d11/src/directx_devices.rs` | Import existing compatibility delta |
| [A] | `crates/gpui_d3d11/src/directx_devices/on12.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_d3d11/src/directx_renderer.rs` | Import existing compatibility delta |
| [A] | `crates/gpui_d3d11/src/directx_renderer/compositor.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_d3d11/src/gpui_d3d11.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_d3d11/src/shaders.hlsl` | Import existing compatibility delta |
| [M] | `crates/gpui_macos/src/window.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_wgpu/Cargo.toml` | Import existing compatibility delta |
| [A] | `crates/gpui_wgpu/src/external_compositor.rs` | Import existing compatibility delta |
| [A] | `crates/gpui_wgpu/src/external_context.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_wgpu/src/gpui_wgpu.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_wgpu/src/wgpu_atlas.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_wgpu/src/wgpu_context.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_wgpu/src/wgpu_renderer.rs` | Import existing compatibility delta |
| [M] | `crates/gpui_windows/src/window.rs` | Import existing compatibility delta |
| [M] | `Cargo.lock` | Only if imported manifests require lock reconciliation |
| [A] | `crates/gpui/docs/backdrop-blur.spec.md` | Carry reviewed planning record |
| [A] | `crates/gpui/docs/backdrop-blur.plan.md` | Carry reviewed planning record |

### Execution
**Mode**: single-worker

**Reason**: One worker owns the complete fork import and parity comparison. No feature edits during migration.

**Contracts**: Spec Editor integration. Files relative to the new fork branch. Original CTRL patch is read-only.

| Group | Tasks | Wave | Depends on | Owned paths | Local verification | Model hint |
|---|---|---|---|---|---|---|
| P1-G1 | P1-T1, P1-T2, P1-T3, P1-T4 | 1 | none | `Cargo.toml`<br>`crates/gpui/Cargo.toml`<br>`crates/gpui/src/elements/external_compositor.rs`<br>`crates/gpui/src/elements/mod.rs`<br>`crates/gpui/src/external_compositor.rs`<br>`crates/gpui/src/gpui.rs`<br>`crates/gpui/src/platform.rs`<br>`crates/gpui/src/scene.rs`<br>`crates/gpui/src/window.rs`<br>`crates/gpui_apple/Cargo.toml`<br>`crates/gpui_apple/build.rs`<br>`crates/gpui_apple/src/external_compositor.rs`<br>`crates/gpui_apple/src/gpui_apple.rs`<br>`crates/gpui_apple/src/metal_renderer.rs`<br>`crates/gpui_apple/src/shaders.metal`<br>`crates/gpui_d3d11/Cargo.toml`<br>`crates/gpui_d3d11/build.rs`<br>`crates/gpui_d3d11/src/directx_devices.rs`<br>`crates/gpui_d3d11/src/directx_devices/on12.rs`<br>`crates/gpui_d3d11/src/directx_renderer.rs`<br>`crates/gpui_d3d11/src/directx_renderer/compositor.rs`<br>`crates/gpui_d3d11/src/gpui_d3d11.rs`<br>`crates/gpui_d3d11/src/shaders.hlsl`<br>`crates/gpui_macos/src/window.rs`<br>`crates/gpui_wgpu/Cargo.toml`<br>`crates/gpui_wgpu/src/external_compositor.rs`<br>`crates/gpui_wgpu/src/external_context.rs`<br>`crates/gpui_wgpu/src/gpui_wgpu.rs`<br>`crates/gpui_wgpu/src/wgpu_atlas.rs`<br>`crates/gpui_wgpu/src/wgpu_context.rs`<br>`crates/gpui_wgpu/src/wgpu_renderer.rs`<br>`crates/gpui_windows/src/window.rs`<br>`Cargo.lock`<br>`crates/gpui/docs/backdrop-blur.spec.md`<br>`crates/gpui/docs/backdrop-blur.plan.md` | Check git rev-parse --is-shallow-repository, git merge-base --is-ancestor B C and tree comparison. | Sol |

**Integration owner**: P1-G1 after prerequisites land.

**Combined verification**: From CTRL build with cargo build --locked --manifest-path apps/editor-gpui/Cargo.toml. Check resolved paths point at C. Run the signed editor using the lane README and verify a populated viewport, About logo, live resize and ordinary dimming. Record C, A and parity evidence. Preserve A even if timing tools are unavailable.

**Shared resources**: Serialize preparation, lane target directory, Metal tracing and signed app use. Never overwrite the old fork branch.

### Success Criteria
- [x] Upstream ancestry and original behavior verified on C.
- [x] Baseline A remains reproducible for paired timing.

## Phase 2: Rendering barrier in the canonical fork
**Status**: [x]

### Execution record

Final review /root/p2_review2 PASS_WITH_NOTES after two ordinary fix cycles. No recovery. All workers and reviewers requested gpt-6.2-sol medium for implementation, native checks or independent review. No fallback. No CTRL tracked edits.

- P2-S /root/barrier and P2-M /root/metal implemented styled paint, replay, ordered batches, shader and texture lifecycle. Runtime shaders used because the offline Metal compiler is unavailable. P2-V /root/probe observed sharp foreground, softened viewport and native text, six resizes returning to 69 MB graphics and idle cessation. See /private/tmp/gpui-blur-P2V/EVIDENCE.md.
- /root/fallback and /root/paint_checks covered nested order, sprite replay, forced preflight failure, held pending GPU submissions and scale. Seven scene tests and gpui_wgpu check passed. P2-FV /root/probe_fixed linked active seven and inactive one encoder to GPU intervals in Instruments Metal System Trace. No errors. See /private/tmp/gpui-blur-F1 and /private/tmp/gpui-blur-P2FV/EVIDENCE.md.
- /root/canvas and /root/encoding fixed ordinary Canvas paint and late retry without resubmitting producers. cargo +1.100.0 test --locked --offline -p gpui -p gpui_apple --features gpui_apple/runtime_shaders --lib backdrop_blur passed three styled and six Metal tests with validation. See /private/tmp/gpui-blur-E2/backdrop-blur-retry.log. Existing unrelated rustfmt differences excluded.
- /root/final_probe verified the signed developer release with a disposable 4px dashboard, focus restoration, active resize and teardown. Source diff 96fda15251ae9563d7177b3c2d9b4668850dd1ebf80a1e8172cdd9c59a0c7fce, logs /private/tmp/gpui-blur-RV/EVIDENCE.md. Successful encoder sequence unchanged from P2-FV. Live display was 2× only, styled tests cover 1× and 2×. Foreign targets and live display changes unverified. Timing comparison belongs to P4.

Canonical plan owner now .worktrees/zed-canonical, clean C = 1db86678ce5a07b5be8f3abf613f52d5d4725af8 (import 5dacb58966, planning transfer fe0531a). CTRL still clean db4c26d. Phase 2 starts from C. Sequential Sol medium workers split the substantial domains at the ordered batch interface. P2-S owns T1–2 (listed gpui core, wgpu and d3d11 files plus temporary exhaustive Metal arm and scene tests). P2-M owns T3–4 and Metal tests in T5 after P2-S, all listed gpui_apple paths plus fork-changes.md. P2-V owns T5 combined verification and disposable Editor probe after P2-M. Serialize Cargo and app staging. No second implementation.

Cycle 1 /root/p2_review1 Sol medium FAIL after nested fallback, scale and lifetime repairs passed. Repeated fallback contract spans paint, ordering, preflight and encoding. Cycle 2 P2-C (Canvas, Style, Window and tests) preserves ordinary paint opacity on every path, scoping local Canvas opacity to the read. P2-E (Metal renderer and scene if needed) must discard unsubmitted failed encoding, resume from ordinary order without duplicate producer effects and cover late encoder failure. WGPU and D3D already rebuild before upload. Independent writes, serialized Cargo, then P2-RV verifies integrated code. All Sol medium. Recovery unused.


Review /root/p2_review Sol medium FAIL. Ordinary fix cycle 1. P2-F1 owns scene.rs, gpui_apple/src/metal_renderer.rs, gpui_wgpu/src/wgpu_renderer.rs and gpui_d3d11/src/directx_renderer.rs under crates (scene at crates/gpui/src/scene.rs), plus fork-changes.md. Preserve ordinary ordering for nested overlapping layers if effects are unavailable, before instance upload. Verify disabled equality, pending resize replacement and teardown. P2-F2 owns styled paint evidence in crates/gpui/src/window.rs, elements/div.rs and elements/canvas.rs, including logical scale, inherited opacity and empty effects. Parallel edits with shared interface frozen, serialize Cargo. P2-FV integrated native verification follows both. Sol medium. No recovery used.


P2-S also owns crates/gpui/src/elements/canvas.rs. Canvas calls Style::paint without the opacity scope Div supplies. Honor local opacity once for opted-in blur without changing existing no-effect scenes.

P2-S released the frozen batch interface and Metal file to P2-M ahead of Cargo completion. Overlap Metal editing only with core verification. No concurrent writes to shared paths.



**Goal**: Deliver blur once on C and prove ordered native composition.

### Tasks
- [x] P2-T1: Extend Styled and Style with optional backdrop_blur(px(...)). In Style paint use clamped radii and window opacity, mask and scale once before own shadows, fill or children. Skip missing, nonpositive, nonfinite, invisible and empty effects. Bound device math.
- [x] P2-T2: Split the scene at every backdrop read. Sort and batch only within segments. Preserve layer nesting, range indices, cache replay and clear. Test two barriers in one layer, a neighboring draw in the kernel halo and replay. Unsupported backends consume the boundary without dropping ordinary draws.
- [x] P2-T3: Use painter order for active Metal frames. Bypass both global opaque prepass and ordinary shader exclusion for these frames. Preserve instance offsets, path tiles, depth, external outcomes and native views. Store, end encoding, snapshot prior color, filter and resume with Load and restored state. Probe actual texture usage on drawable and offscreen targets, using sampleable intermediates as needed.
- [x] P2-T4: Downsample and filter in separate horizontal and vertical GPU targets. Include halo, clamp at window edges and mix premultiplied color once under the rounded clip. Acquire fallible scratch resources before disrupting ordinary drawing. Reuse by extent and format, retire after in-flight use and release on teardown. Inject a failure and verify fallback and retry without an idle loop.
- [x] P2-T5: Extend existing scene and Metal tests with patterned content, text, overlapping effects and later opaque rectangles. Verify external texture integration in the staged Editor using the P4 backdrop styling as a disposable probe. Record F and GPU capture. Keep consumer edits out of this commit.

### Files
| Operation | File | Change |
|---|---|---|
| [M] | `crates/gpui/src/styled.rs` | Builder |
| [M] | `crates/gpui/src/style.rs` | Defaults and placement |
| [M] | `crates/gpui/src/window.rs` | Effective inputs |
| [M] | `crates/gpui/src/scene.rs` | Barrier, replay and checks |
| [M] | `crates/gpui_apple/build.rs` | Shader bindings |
| [M] | `crates/gpui_apple/src/metal_renderer.rs` | Passes, resources and checks |
| [M] | `crates/gpui_apple/src/shaders.metal` | Ordered opaque path and filter |
| [M] | `crates/gpui_d3d11/src/directx_renderer.rs` | Fallback |
| [M] | `crates/gpui_wgpu/src/wgpu_renderer.rs` | Fallback |

### Execution
**Mode**: single-worker

**Reason**: Barrier sequencing, depth behavior and shaders share pixel-level acceptance. Start from integrated C only.

**Contracts**: Spec Rendering contract and P1-G1. Paths are fork-relative.

| Group | Tasks | Wave | Depends on | Owned paths | Local verification | Model hint |
|---|---|---|---|---|---|---|
| P2-G1 | P2-T1, P2-T2, P2-T3, P2-T4, P2-T5 | 2 | P1-G1 | `crates/gpui/src/styled.rs`<br>`crates/gpui/src/style.rs`<br>`crates/gpui/src/window.rs`<br>`crates/gpui/src/scene.rs`<br>`crates/gpui_apple/build.rs`<br>`crates/gpui_apple/src/metal_renderer.rs`<br>`crates/gpui_apple/src/shaders.metal`<br>`crates/gpui_d3d11/src/directx_renderer.rs`<br>`crates/gpui_wgpu/src/wgpu_renderer.rs` | Run cargo test --locked -p gpui --lib scene:: and focused gpui_apple backdrop tests with runtime_shaders and test-support as needed. Check gpui_wgpu. | Sol |

**Integration owner**: P2-G1 after prerequisites land.

**Combined verification**: Compare disabled, invalid, zero, half, full and inherited opacity. Check transparent edges, corner masks, adjacent halo, two effects and motion. Changing only future opaque color must never change filtered pixels. Earlier opaque geometry, text and external viewport soften, foreground remains sharp. Verify forced fallback and next-frame recovery. Capture active and inactive frames separately from timing. Confirm GPU-only passes, no inactive extras, scale consistency, bounded memory through resize and teardown, and no idle loop. Review target-gated arms without claiming foreign host execution.

**Shared resources**: Serialize shader builds, native probes and GPU captures. Use the integrated fork output directly for probes.

### Success Criteria
- [x] F descends from C with correct current-frame barriers and failure handling.
- [x] No second renderer port or hand-authored CTRL patch.

## Phase 3: Replace patch delivery with an immutable fork pin
**Status**: [/]

### Execution record

P3-G1 /root/pin, requested gpt-6.2-sol medium for dependency migration, HANDOFF. No independent review or fix cycles until the remote prerequisite is met. F = a7f6158a4f969248693dabf9042561c13f383039 on feat/ctrl-gpui-canonical. CTRL db4c26dcb2e164f785efc5e989518aa8a80c27a3 and fork clean. Publication prohibited by mk-phase. Check availability then prepare migration in a disposable CTRL checkout only if publication is pending, keeping tracked CTRL fully operational. Generate checkpoint patch solely from B..F implementation paths. Exercise exact commit via local Git transport in staging, clearly separate from remote reachability. No remote cutover before fresh GitHub fetch succeeds.

**Implementation blocked.** A fresh GitHub fetch after escalation returned `fatal: remote error: upload-pack: not our ref a7f6158a4f969248693dabf9042561c13f383039`. No push, PR, CTRL edits or migration commits. Resume when the exact F commit is reachable from kirkwoodwest/zed. Publishing the branch requires explicit authorization outside mk-phase.

P3-G1 verified B..F checkpoint parity and both migration diff replay paths. Disposable local Git transport for Zed and kw-rs, original Kit digest, clean and warm preparation, rejected legacy, wrong pin, corrupted objects/index, modified and ignored sources. Locked release build resolved all 14 Zed packages in 552 nodes. Signed macOS viewport, dimming, About and live width resize passed. These results do not establish remote availability. Main also checked git apply --check of the consolidated patch against untouched CTRL.

See /private/tmp/gpui-blur-P3/EVIDENCE.md. Durable replay diffs and measurement scripts copied to CTRL .worktrees/gpui-blur-migration-a7f6158a4f/. Revalidate CTRL HEAD. Use checkpoint.ctrl.diff then cutover-after-checkpoint.ctrl.diff in sequence or cutover-from-base.ctrl.diff alone for a disposable check. Repeat cold direct preparation without URL overrides and verify before retiring the tracked patch. Review the actual CTRL diff and commit only after all gates pass. Phase 4 remains pending including final A/B0/B4 comparison.

**Goal**: Build CTRL from a clean fetch of F and retire the migration artifact.

### Tasks
- [ ] P3-T1: Verify F is available by full SHA from kirkwoodwest/zed in a fresh checkout independent of CTRL. If publication needs authorization, continue local staging and hold final cutover until the reviewed commit is reachable. Never pin a branch name or a local-only SHA.
- [ ] P3-T2: Generate the transitional tracked macro-editor-zed.patch only from git diff --binary B F with planning documents excluded. In isolated staging replay against pristine B and compare to F. Preserve this as an intermediate local migration commit for traceability. Never maintain or ship a separate patch implementation.
- [ ] P3-T3: Change prepare-macro-editor.sh to fetch the exact fork commit and verify its resolved identity before atomic staging. Keep path dependencies, current Kit and kw-rs checks, digest verification for retained archives and ThreeRS preparation. Reject legacy, wrong-SHA, corrupt or locally modified GPUI trees on reuse. Preserve the existing directory on failure and explain how to move it aside. Remove Zed from patch application and reverse checks.
- [ ] P3-T4: With the patch unavailable in clean staging, verify F through Cargo metadata, locked build and signed smoke. Only after success delete the tracked Zed patch and update preparation, Windows references and future upstream merge and pin instructions. Confirm no live links or automation require the retired file. Roll back as a unit if cutover fails.

### Files
| Operation | File | Change |
|---|---|---|
| [M] | `apps/editor-gpui/patches/macro-editor-zed.patch` | Generated migration checkpoint only |
| [M] | `apps/editor-gpui/patches/prepare-macro-editor.sh` | Exact fork pin and cache validation |
| [D] | `apps/editor-gpui/patches/macro-editor-zed.patch` | Remove after successful direct verification |
| [M] | `apps/editor-gpui/README.md` | Preparation and upstream maintenance |
| [M] | `docs/editor-gpui/build.md` | Dependency workflow |
| [M] | `docs/editor-gpui/build/windows.md` | Direct pinned renderer references |

### Execution
**Mode**: single-worker

**Reason**: The transitional patch, source identity and cache behavior must change serially. The same worker owns both checkpoint and removal.

**Contracts**: P2-G1 immutable F and P1-G1 baseline. All paths relative to CTRL. Read fork commits without further edits.

| Group | Tasks | Wave | Depends on | Owned paths | Local verification | Model hint |
|---|---|---|---|---|---|---|
| P3-G1 | P3-T1, P3-T2, P3-T3, P3-T4 | 3 | P2-G1 | `apps/editor-gpui/patches/macro-editor-zed.patch`<br>`apps/editor-gpui/patches/prepare-macro-editor.sh`<br>`apps/editor-gpui/patches/macro-editor-zed.patch`<br>`apps/editor-gpui/README.md`<br>`docs/editor-gpui/build.md`<br>`docs/editor-gpui/build/windows.md` | Run sh -n on the preparer. Run it twice in clean staging, then against wrong-pin, tampered, legacy and interrupted fixtures. Verify safe failures. | Sol |

**Integration owner**: P3-G1 after prerequisites land.

**Combined verification**: Run cargo metadata --locked --manifest-path apps/editor-gpui/Cargo.toml --format-version 1 and inspect every GPUI package root. Build locked, stage and sign per README. Confirm viewport, About and live resize. Check a separate fresh fork fetch can resolve F without CTRL. This proves independent consumption without asserting Tunnel builds. Record B, C, F and CTRL cutover commit. Future fixes go to the fork first, then advance the pin and recheck.

**Shared resources**: Serialize dependency staging and Cargo. Protect the original .upstream and the signed app. Use an isolated staging root for destructive cache fixtures.

### Success Criteria
- [ ] The Editor resolves only F for GPUI with no local Zed patch, on cold and warm preparation.
- [ ] All other dependency patches remain intact and independent consumers can retrieve F.

## Phase 4: Dashboard and performance acceptance
**Status**: [ ]

**Goal**: Verify the signed Editor shows the intended blur and quantify both CPU and GPU cost.

### Tasks
- [ ] P4-T1: Use P3-G1’s direct dependency. In Dashboard::backdrop request 4 logical pixels with constant 80% black and transition progress applied once via element opacity. Preserve the inactive branch, input handlers, panel, title bar and About logo scopes.
- [ ] P4-T2: Run focused interaction checks, build and sign the final app, verify binary identity and observe the full native sequence. Return renderer failures to the fork and re-pin through P3 without resurrecting the patch.
- [ ] P4-T3: Run the performance protocol and report the complete A/B0/B4 comparison before acceptance. Retain exact source identities, host settings and raw trace locations with phase evidence.

### Files
| Operation | File | Change |
|---|---|---|
| [M] | `apps/editor-gpui/src/dashboard/mod.rs` | Backdrop styling only |

### Execution
**Mode**: single-worker

**Reason**: Keep native timing and interaction checks with the owner of the final signed binary.

**Contracts**: P3-G1 verified pin, spec Editor integration, Definition of Done and performance protocol. CTRL paths.

| Group | Tasks | Wave | Depends on | Owned paths | Local verification | Model hint |
|---|---|---|---|---|---|---|
| P4-G1 | P4-T1, P4-T2, P4-T3 | 4 | P3-G1 | `apps/editor-gpui/src/dashboard/mod.rs` | Run cargo test --locked --offline --manifest-path apps/editor-gpui/Cargo.toml dashboard::. Headless tests establish interaction behavior only. | Sol |

**Integration owner**: P4-G1 after prerequisites land.

**Combined verification**: Build locked and stage using apps/editor-gpui/README.md. Open from title bar and palette over populated native text and viewport. Confirm both soften, sharp panel and title bar, single fade, rapid reopen, resize, scrolling, About rotation through outside release, Escape, outside dismissal and focus restoration. Check idle and fully restored workspace. Confirm the signed app executes the filter in a separate GPU capture. Review timing data alongside visual evidence.

**Shared resources**: Serialize profiles, lane Cargo target, local.ctrl.editor-gpui-verification, signings and trace runs. Use disposable user data on macOS.

### Success Criteria
- [ ] Signed app shows real blur and preserves interaction and idle behavior.
- [ ] Review includes valid p95 CPU and GPU timings for all three variants and both workloads.
