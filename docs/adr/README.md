# Architecture Decision Records

Short, numbered ADRs for choices that unblock a milestone. Each meta "Decide:"
issue ships one file here before implementation PRs land.

| ADR | Title | Status |
| --- | --- | --- |
| 0001 | gr-dnn recipe vs `gr-rfwhisper` OOT | Planned ([#29](https://github.com/JakenHerman/RFWhisper/issues/29)) |
| [0002](./0002-notch-kernel.md) | Notch kernel (pure-Rust gated IIR) | Accepted ([#51](https://github.com/JakenHerman/RFWhisper/issues/51)) |
| [0003](./0003-waterfall-renderer.md) | Waterfall renderer (egui painter vs wgpu) | Accepted ([#69](https://github.com/JakenHerman/RFWhisper/issues/69)) |

Convention: status, context, options (≥1 paragraph each), decision, consequences,
and explicit revisit triggers.
