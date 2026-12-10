# ADR 0003 — Waterfall renderer: egui painter (not custom wgpu)

- **Status:** Accepted
- **Date:** 2026-12-09
- **Deciders:** maintainers (issue [#69](https://github.com/JakenHerman/RFWhisper/issues/69))
- **Tags:** gui, v0.4, D1, D2

## Context

v0.4's visual anchor is a dual before/after waterfall (raw vs denoised, synchronized
scroll). The app shell is already committed to **egui / eframe**
([#70](https://github.com/JakenHerman/RFWhisper/issues/70); `area:gui` label). This
ADR only picks *how* the spectrogram texture is drawn inside that shell.

Roadmap gates in scope:

| Gate | Threshold |
| --- | --- |
| **D1** | ≥ 30 fps on reference laptop; ≥ 20 fps on RPi 5 |
| **D2** | GUI overhead ≤ +10 % CPU vs headless |

Implementation issues blocked on this decision: [#71](https://github.com/JakenHerman/RFWhisper/issues/71)–[#73](https://github.com/JakenHerman/RFWhisper/issues/73).

## Options

### A — Custom wgpu render pipeline (inside eframe's wgpu backend)

Highest frame-rate ceiling and full control over colormaps / blending; smoothest
path on RPi 5 under dual full-height waterfalls. Cost: more GPU code, Linux
driver variance, and a higher long-term maintenance burden before we have even
shipped a single spectrogram widget.

### B — egui painter (`ColorImage` / textured mesh scroll)

Batteries-included path: upload a scrolling spectrogram texture (or mesh) through
egui's painter with no custom pipeline. Good enough for typical shack resolutions
at 30 fps on a laptop; less control, and D1 on RPi 5 with *dual* waterfalls needs
an early measurement rather than an assumption.

## Decision

**Choose B — egui painter** for v0.4.

Rationale:

1. Unblocks the waterfall widget (#71), dual composition (#72), and colormaps
   (#73) without inventing a GPU pipeline first.
2. Matches the project's "measure before specializing" posture: classical /
   stock paths until a gate fails with numbers attached.
3. The FFT ring buffer, STFT framing, and colormap API can stay
   renderer-agnostic, so a later swap to option A is a drawing-backend change,
   not a rewrite of the widget contract.

## Consequences

- `#71` implements the waterfall via egui `ColorImage` (or equivalent textured
  mesh) and cites this ADR in its plan.
- First D1 measurement must include **dual** full-height waterfalls on RPi 5,
  not only a single-widget laptop smoke test — that is where B is tightest.
- No custom wgpu shaders or eframe backend forks land in v0.4 unless a revisit
  trigger below fires.

## Revisit triggers

Promote (or spike) option A **only if** any of these hold after a profiled
build of the egui-painter waterfall:

1. **D1 miss:** sustained fps below 30 on reference laptop or below 20 on RPi 5
   with dual waterfalls at the default STFT size (2048 @ 48 kHz) and typical
   window size.
2. **D2 miss:** GUI path adds more than +10 % CPU vs headless under the same
   dual-waterfall load, and profiling attributes the excess to texture upload /
   painter path rather than FFT or UI chrome.
3. A colormap / blending feature required by a closed roadmap item cannot be
   expressed through egui painter without unacceptable quality or CPU cost.

When revisiting, keep the ring-buffer + colormap API stable; replace only the
draw backend and re-run D1/D2 before merging.

## References

- ROADMAP.md — v0.4 deliverables and D1–D5
- AGENTS.md — UI / UX Engineer role (egui default; wgpu *or* egui painter for waterfalls)
- [#69](https://github.com/JakenHerman/RFWhisper/issues/69) — decision issue
- [#70](https://github.com/JakenHerman/RFWhisper/issues/70) — egui main window skeleton
- [#71](https://github.com/JakenHerman/RFWhisper/issues/71) — FFT ring + waterfall renderer
