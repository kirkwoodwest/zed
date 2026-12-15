# GPUI backdrop blur — Handoff
> **Spec** [Backdrop blur](./backdrop-blur.spec.md) · **Plan** [Implementation](./backdrop-blur.plan.md)
> **Checkout** ctrl-vesper/.worktrees/zed-canonical · **Branch** feat/ctrl-gpui-canonical
> **Range** 344bcda06a42124147911e689684d48a8853ef6b..9e5fa542a78eadfdda1afa3401db48cedc5cf830
> **Repositories** kirkwoodwest/zed canonical plan at 9e5fa542a7, original planning branch feat/ctrl-gpui-compatibility at fe0531a, CTRL feat/gpui-early-structures at db4c26dcb2e164f785efc5e989518aa8a80c27a3
> **Implementation** Phases 1–2 committed locally. Phase 3 staged outside CTRL. No push or PR.
> **Written** 2026-12-14

## What shipped locally

- Phase 1 imported all 32 original patch paths onto complete upstream ancestry in 5dacb58966 and reconciled Cargo.lock in 1db86678ce. See [fork changes](./fork-changes.md).
- Phase 2 implemented styled rendering barriers, Metal blur, ordinary fallback and regression coverage in a7f6158a4f969248693dabf9042561c13f383039 (F). Pin this exact commit. Later commits are bookkeeping.

## Verification state

- P1 review passed with notes. Worker baseline on the M1 Max, three warmed batches, CPU/GPU p95 in ms for open/close 7.197/3.788 and scroll 7.599/3.569. The calibrated run supersedes the incomplete first trace. See /private/tmp/gpui-blur-M/README.md.
- P2 review passed with notes after two fixes. Workers verified seven scene tests, three styled tests, six Metal blur tests with validation and a WGPU build check. Signed disposable dashboard showed softened native controls and external geometry with a sharp panel. Earlier successful-path Metal traces showed seven active encoders versus one inactive. Final build verified after retry changes in /private/tmp/gpui-blur-RV. Native 2× only, simulated 1× and 2×. Foreign targets and offline Metal compilation unverified.
- P3 worker verified local transport only. See /private/tmp/gpui-blur-P3/EVIDENCE.md. The signed patch-free dependency build passed viewport, About and edge resize. No dashboard edit in active CTRL. Independent review of the actual migration remains pending.

## Blocker

A fresh GitHub fetch after escalation returned `fatal: remote error: upload-pack: not our ref a7f6158a4f969248693dabf9042561c13f383039`. No push, PR, CTRL edits or migration commits. Resume when the exact F commit is reachable from kirkwoodwest/zed. Publishing the branch requires explicit authorization outside mk-phase.

## Next actions

1. Confirm authorization to publish the fork branch containing F, including fork documentation. Check remote fetchability before changing the active dependency.
2. From ctrl-vesper resume with the canonical files. The original planning branch stops at phase 1. Retain the original patch until the direct clean fetch, signed verification and review succeed. Local replay diffs and timing scripts are in .worktrees/gpui-blur-migration-a7f6158a4f/.
3. Complete Phase 4 in CTRL, including interleaved A/B0/B4 CPU and GPU p95 before acceptance. Rebuild disposable inputs if temporary evidence has expired.

```sh
$mk-phase SPEC=".worktrees/zed-canonical/crates/gpui/docs/backdrop-blur.spec.md" PLAN=".worktrees/zed-canonical/crates/gpui/docs/backdrop-blur.plan.md" --start-phase=3
```
