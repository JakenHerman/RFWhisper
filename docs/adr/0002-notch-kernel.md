# ADR 0002 — Adaptive notch kernel

- **Status:** Accepted
- **Date:** 2026-12-10
- **Issue:** [#51](https://github.com/JakenHerman/RFWhisper/issues/51)
- **Blocks:** [#58](https://github.com/JakenHerman/RFWhisper/issues/58), [#59](https://github.com/JakenHerman/RFWhisper/issues/59), [#64](https://github.com/JakenHerman/RFWhisper/issues/64)

## Context

v0.3 needs a classical pre-NN notch that kills stable carriers / birdies before
DeepFilterNet3. The ROADMAP originally framed the choice as liquid-dsp `iirfilt`
vs a VOLK-accelerated LMS. The runtime is now the Rust `rfwhisper` crate (not a
GNU Radio block for the primary path), so the decision must also cover “pure
Rust in-crate” vs pulling C DSP via FFI.

## Options

### A — liquid-dsp `iirfilt` (IIR notch + slow retune)

Mature IIR primitives, deterministic coefficients, already named in AGENTS.md for
the GR side. Adaptation would be an outer loop that retunes the notch center.
Cross-platform parity is good once linked. For the Rust binary this implies an
FFI dependency (or a GR-only implementation), packaging pain on Win/macOS, and a
split brain between CLI/GUI and flowgraphs.

### B — VOLK-accelerated LMS notch

Truly adaptive single-sample tracking with SIMD. Higher artifact risk on SSB
formants and CW onsets if the step size is wrong; more tuning surface. VOLK is
a GR/C++ stack dependency — same FFI / packaging cost for the Rust runtime.

### C — Pure-Rust gated IIR notch (chosen)

Second-order IIR notches (Audio-EQ-Cookbook form) whose centers are chosen by a
gated spectral peak tracker: a bin must beat the noise floor by a threshold and
stay stable for a hold time before a notch engages. Multiple slots (default 4).
No FFI. Same code path for offline `denoise`, `denoise-live`, and (later) GUI
markers (#59 / #72). Matches AGENTS.md: “gating thresholds, not unconditional
narrow filters”; CW/FT8 protected by hold-time + SNR gate so keying transients
and hopping MFSK do not instantly lock a notch.

## Decision

**Option C for the Rust runtime.** Document Options A/B as the preferred kernels
if/when a `gr-rfwhisper` OOT reimplements the same contract in-tree for GR 3.10
(revisit then — liquid-dsp IIR is the default GR-side candidate).

## Consequences

- `#58` implements `src/dsp/notch.rs` (`AdaptiveNotch`) with C4 unit tests.
- `#59` inserts it **before** the NN in `StreamPipeline`.
- Profile YAML (`notch_enable`, `notch_bandwidth_hz`, …) drives parameters (#52).
- C4 gate measures ≥ 30 dB attenuation on a synthetic birdie.

## Revisit triggers

- Measured notch CPU > ~2 % of one core on RPi 5 at 48 kHz.
- On-air CW/FT8 regression attributable to the tracker (lower gate / longer hold).
- A `gr-rfwhisper` OOT needs a shared C++ kernel — prefer liquid-dsp IIR there.
