import React from 'react';
import Link from '@docusaurus/Link';

/*
 * Every number on the front page lives here, next to how it was measured.
 * Rows 2-4 were run for this page; paste new output verbatim when re-measuring
 * and update MEASURED_ON with the build and machine.
 */
const MEASURED_ON = (
  <>
    Rows 2–4: measured 10 December 2026 with <code>rfwhisper 0.1.0-beta.1</code>, built by{' '}
    <code>cargo build --release --locked</code> from commit <code>f3323c9</code>, on a
    4-vCPU Intel Xeon (2.30 GHz) cloud VM running Ubuntu 24.04. Run the same commands to get
    your own machine’s numbers.
  </>
);

type Row = { what: string; value: React.ReactNode; how: React.ReactNode };

const ROWS: Row[] = [
  {
    what: 'End-to-end latency, live',
    value: 'about 75 ms',
    how: (
      <>
        <code>denoise-live</code>’s own estimate (sound-card buffer timing plus processing) on
        an Apple Silicon laptop, built-in mic to speakers. Not yet confirmed with a hardware
        loopback test.{' '}
        <Link to="/docs/next/architecture/latency-budget">How it is measured</Link>
      </>
    ),
  },
  {
    what: 'Latency before sound-card buffers',
    value: '~40.4 to ~40.8 ms p99',
    how: (
      <>
        Three runs of <code>rfwhisper bench latency</code> on the built-in{' '}
        <code>ssb_powerline_s3_s7</code> test signal (10 s). 30 ms of it is DeepFilterNet3’s
        fixed look-ahead, the same on any CPU; 10 ms is block buffering.
      </>
    ),
  },
  {
    what: 'SNR gain against the clean original',
    value: (
      <>
        +0.86 dB
        <span className="rfw-numbers__sub">6.0 dB before, 6.9 dB after</span>
      </>
    ),
    how: (
      <>
        <code>rfwhisper denoise --reference</code> on DeepFilterNet’s own speech-plus-noise
        demo clip (<code>noisy_snr0.wav</code>, the one <code>demo/make-report.sh</code>{' '}
        downloads). This matched-filter SNR is strict: any change to the voice waveform counts
        as error, not only leftover noise. The v0.1 target (A1) is at least +3 dB with this
        metric on ham speech mixes, which have not been recorded yet.
      </>
    ),
  },
  {
    what: 'Processing speed (RTF)',
    value: '0.1036 to 0.1203',
    how: (
      <>
        Three runs of <code>rfwhisper bench rtf</code> on that same clip. RTF is processing
        time divided by audio length: at 0.12, ten seconds of audio take 1.2 seconds to process.
      </>
    ),
  },
];

export default function Measurements(): JSX.Element {
  return (
    <section className="rfw-numbers" aria-labelledby="numbers-h" id="numbers">
      <h2 id="numbers-h" className="rfw-landing__h2">
        Numbers, and how each was measured
      </h2>
      <dl className="rfw-numbers__list">
        {ROWS.map((r) => (
          <div className="rfw-numbers__row" key={r.what}>
            <dt className="rfw-numbers__what">{r.what}</dt>
            <dd className="rfw-numbers__value">{r.value}</dd>
            <dd className="rfw-numbers__how">{r.how}</dd>
          </div>
        ))}
      </dl>
      <p className="rfw-numbers__note">{MEASURED_ON}</p>
    </section>
  );
}
