import React from 'react';
import Link from '@docusaurus/Link';

/* What the v0.1.0-beta.1 binary does, and what it does not do yet (ROADMAP.md). */
const WORKS: React.ReactNode[] = [
  <>
    <code>denoise-live</code>: any input sound device, through DeepFilterNet3, to speakers,
    headphones, or a <Link to="/docs/next/hardware/virtual-cables">virtual audio cable</Link>.
    Mismatched rates (a 44.1 kHz codec into a 48 kHz cable) are resampled.
  </>,
  <>
    A/B bypass: <code>b</code> + Enter. Raw and denoised are time-aligned with a 5 ms
    crossfade, so the switch is click-free.
  </>,
  <>
    <code>--record-raw</code> / <code>--record-denoised</code>: a sample-aligned before/after
    WAV pair.
  </>,
  <>
    <code>denoise</code>: WAV in, WAV out, with a JSON report and an HTML spectrogram page like
    the one above.
  </>,
  <>
    A status line once a second: latency estimate, processing time, CPU load, dropouts.
  </>,
  <>
    <code>bench latency</code> and <code>bench rtf</code>: time the same streaming chain on
    your own computer.
  </>,
];

const NOT_YET: React.ReactNode[] = [
  <>
    <strong>CW and digital modes.</strong> The stock speech model removes CW, FT8, RTTY and PSK
    tones along with the noise. Use <code>--model passthrough</code> until per-mode profiles
    (v0.3).
  </>,
  <>
    <strong>Ham-tuned model.</strong> This is stock DeepFilterNet3, trained on speech. Fine-tuning
    on recorded band noise is v0.5.
  </>,
  <>
    <strong>On-air validation.</strong> The SNR, FT8 and CW gates (A1–A3) need real on-air
    recordings, and none have been published yet.
  </>,
  <>
    <strong>A GUI.</strong> Command line only for now.
  </>,
  <>
    <strong>Direct SDR input.</strong> SoapySDR and GNU Radio come in v0.2. Today the input is a
    sound device, which can be your SDR program’s audio output.
  </>,
  <>
    <strong>Raspberry Pi 5.</strong> Expected to work, not yet tested.
  </>,
];

export default function BetaScope(): JSX.Element {
  return (
    <section className="rfw-scope" aria-labelledby="scope-h">
      <h2 id="scope-h" className="rfw-landing__h2">
        What v0.1.0-beta.1 does, and what it doesn’t yet
      </h2>
      <div className="rfw-scope__cols">
        <div>
          <h3 className="rfw-scope__h3">Works today</h3>
          <ul className="rfw-scope__list">
            {WORKS.map((w, i) => (
              <li key={i}>{w}</li>
            ))}
          </ul>
        </div>
        <div>
          <h3 className="rfw-scope__h3">Not yet</h3>
          <ul className="rfw-scope__list rfw-scope__list--todo">
            {NOT_YET.map((w, i) => (
              <li key={i}>{w}</li>
            ))}
          </ul>
          <p className="rfw-scope__more">
            Scope and pass/fail criteria for each phase:{' '}
            <Link to="/docs/next/roadmap">roadmap</Link>.
          </p>
        </div>
      </div>
    </section>
  );
}
