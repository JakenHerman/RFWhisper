# Mode profiles + adaptive notch

Refs: roadmap **C4**, issues [#51](https://github.com/JakenHerman/RFWhisper/issues/51)
(ADR), [#58](https://github.com/JakenHerman/RFWhisper/issues/58) (notch),
[#52](https://github.com/JakenHerman/RFWhisper/issues/52) (YAML),
[#53](https://github.com/JakenHerman/RFWhisper/issues/53) (`--profile`).

Both offline `rfwhisper denoise --profile …` and live `denoise-live` /
`StreamPipeline` run the adaptive notch **before** the NN when the profile has
`notch_enable: true` (#58 / #59).

## Packaged profiles

| Name | Notch | Notes |
|---|---|---|
| `default` | off | v0.1-compatible untuned path |
| `ssb` | on (strict gate) | Preserve formants; long hold |
| `cw` | on | Birdie kill; long hold so keying does not lock |
| `ft8` / `ft4` / `rtty` | **off** | Tones *are* the signal |
| `am` | on | Broadcast / AM voice |
| `fm-narrow` / `fm-wide` | on | Sets `deemphasis_us` (filter stage still TODO) |
| `vhf-ssb` | on | Same formant care as HF SSB |

Override any name by dropping `<name>.yaml` in
`~/.config/rfwhisper/profiles/` (or `$RFWHISPER_CONFIG/profiles/`).

## Schema

```yaml
name: ssb
nn_aggressiveness: 0.55          # 0.0 … 1.0
attack_ms: 5.0
release_ms: 60.0
notch_enable: true
notch_bandwidth_hz: 30.0
notch_detect_snr_db: 22.0        # optional; default 18
notch_hold_ms: 150.0             # optional; default 80
notch_max_carriers: 2            # optional; default 4
audio_bandpass_hz: [300.0, 2700.0]
deemphasis_us: null              # or e.g. 75.0 for NBFM
blocksize_override: null
```

---

## TESTING (exact local commands)

Run these from the repo root. Copy-paste; do not invent flags.

### 1. Unit tests — adaptive notch (C4 + speech safety)

```bash
cargo test --lib dsp::notch -- --nocapture
```

**PASS if:** all 4 tests ok. Look for lines like:

- `C4 birdie atten=… dB` with a number **≥ 30**
- `speech-only |ΔRMS|=0.000 dB active_slots=0`
- `drifting birdie atten=… dB` with a number **≥ 20**

Single-test variants:

```bash
cargo test --lib c4_birdie_attenuation -- --nocapture
cargo test --lib speech_only_barely_changes_rms -- --nocapture
cargo test --lib slowly_moving_carrier_keeps_lock -- --nocapture
```

### 2. Unit tests — profile loader

```bash
cargo test --lib profiles -- --nocapture
```

**PASS if:** every packaged profile loads; malformed YAML error mentions
`malformed`; unknown name lists `ssb` / `cw`.

### 3. CLI — list / show / unknown profile

```bash
cargo run --quiet -- profiles list
cargo run --quiet -- profiles show cw
cargo run --quiet -- denoise --profile no-such-mode -i /dev/null -o /dev/null ; echo exit=$?
```

**PASS if:**

- `profiles list` prints `ssb`, `cw`, `ft8`, …
- `profiles show cw` prints JSON with `"notch_enable": true`
- unknown profile prints `error: unknown profile …` and **`exit=2`**
  (the `/dev/null` input is fine — the profile check fails first)

### 4. CLI — notch actually changes audio (`cw` vs `ft8`)

Build a 1 s 700 Hz birdie + weak 1 kHz tone, then `denoise` with
`--model passthrough` so only the profile notch differs:

```bash
python3 - <<'PY'
import math, struct, wave
sr, n = 48000, 48000
with wave.open('/tmp/rw-birdie.wav','w') as w:
    w.setnchannels(1); w.setsampwidth(2); w.setframerate(sr)
    frames=bytearray()
    for i in range(n):
        t=i/sr
        v=0.1*math.sin(2*math.pi*700*t)+0.02*math.sin(2*math.pi*1000*t)
        frames+=struct.pack('<h', max(-32767,min(32767,int(v*32767))))
    w.writeframes(frames)
print('wrote /tmp/rw-birdie.wav')
PY

cargo run --quiet -- denoise -i /tmp/rw-birdie.wav -o /tmp/rw-cw.wav \
  --model passthrough --profile cw
cargo run --quiet -- denoise -i /tmp/rw-birdie.wav -o /tmp/rw-ft8.wav \
  --model passthrough --profile ft8

python3 - <<'PY'
import struct, math

def read_wav_mono(path):
    """hound writes IEEE-float / WAVE_FORMAT_EXTENSIBLE — stdlib wave cannot."""
    with open(path, 'rb') as f:
        assert f.read(4) == b'RIFF'; f.read(4); assert f.read(4) == b'WAVE'
        sr = bits = fmt = None
        data = None
        chans = 1
        while True:
            hdr = f.read(8)
            if len(hdr) < 8:
                break
            chunk, size = struct.unpack('<4sI', hdr)
            payload = f.read(size)
            if size % 2:
                f.read(1)
            if chunk == b'fmt ':
                fmt, chans, sr, _, _, bits = struct.unpack('<HHIIHH', payload[:16])
                if fmt == 0xFFFE and len(payload) >= 40:
                    sub = payload[24:28]
                    fmt = 3 if sub == b'\x03\x00\x00\x00' else 1 if sub == b'\x01\x00\x00\x00' else fmt
            elif chunk == b'data':
                data = payload
        if fmt == 3 and bits == 32:
            x = list(struct.unpack('<%df' % (len(data) // 4), data))
        elif fmt == 1 and bits == 16:
            x = [v / 32768.0 for v in struct.unpack('<%dh' % (len(data) // 2), data)]
        else:
            raise SystemExit(f'unsupported fmt={fmt} bits={bits}')
        return (x[::chans] if chans != 1 else x), sr

def band_rms(x, sr, hz, skip_s=0.4):
    x = x[int(sr * skip_s):]
    w0 = 2 * math.pi * hz / sr
    c = s = 0.0
    for i, v in enumerate(x):
        c += v * math.cos(w0 * i); s += v * math.sin(w0 * i)
    return math.sqrt((c * c + s * s) / (len(x) ** 2 / 4))

b, _ = read_wav_mono('/tmp/rw-birdie.wav')
cw, _ = read_wav_mono('/tmp/rw-cw.wav')
ft, _ = read_wav_mono('/tmp/rw-ft8.wav')
def db(a, b):
    return 20 * math.log10(a / max(b, 1e-12))
print(f'birdie atten cw={db(band_rms(b,48000,700), band_rms(cw,48000,700)):.1f} dB  '
      f'ft8={db(band_rms(b,48000,700), band_rms(ft,48000,700)):.1f} dB')
assert db(band_rms(b,48000,700), band_rms(cw,48000,700)) >= 25
assert abs(db(band_rms(b,48000,700), band_rms(ft,48000,700))) < 1.0
print('PASS')
PY
```

**PASS if:** the script prints `PASS`, CW attenuation ≥ 25 dB, FT8 ≈ 0 dB.

### 5. Live pipeline notch (#59) — unit tests (no sound card)

```bash
cargo test --lib realtime::pipeline -- --nocapture
```

**PASS if:**

- `notch_in_pipeline_kills_birdie_with_passthrough` prints atten **≥ 30 dB**
- `notch_adds_under_5ms_proc_budget_vs_baseline` prints a p99 delta **≤ 5 ms**
  and algorithmic latency unchanged

### 6. Live telemetry (needs a sound device)

Play a strong birdie into your input (or loop `/tmp/rw-birdie.wav` via a
virtual cable), then:

```bash
cargo run -- denoise-live --profile cw --duration 5 --model passthrough
```

**What you should see**

- Banner: `profile: cw  notch=on (bw=…)`
- Telemetry: `profile=cw notch=[700Hz/…dB]` once locked (or `notch=on` before lock)

**What you should hear**

- With `--model passthrough` and CW profile: the 700 Hz birdie **drops** after
  ~hold_ms (CW default 200 ms). Press `b` + Enter (bypass): birdie returns
  (raw is pre-notch). Press `b` again: birdie notches out again.
- Same command with `--profile ft8`: birdie stays — notch is off for digi modes.

If you have no audio device, steps 1–5 are enough; step 6 is N/A.

### 7. Lint

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --lib dsp::notch profiles realtime::pipeline
```
