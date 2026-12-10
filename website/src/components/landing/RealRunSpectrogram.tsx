import React from 'react';
import useBaseUrl from '@docusaurus/useBaseUrl';

/*
 * Before/after spectrograms from one real run (the maintainer's headset-mic
 * test on Windows 11). The two images are the pixels of an unmodified
 * `rfwhisper denoise --spectrogram` report, written by
 * website/scripts/landing-spectrogram.mjs: one pixel per STFT frame (x) and
 * per frequency bin (y). Axes and the color bar are HTML so they follow the
 * site theme; the constants below place the ticks and come from that report.
 */
const SR = 48000; // Hz
const N_FFT = 2048; // report STFT size
const HOP = 512; // report STFT hop
const FRAMES = 1182; // image width
const BINS = 171; // image height, 0 to 3984.4 Hz
const BIN_HZ = SR / N_FFT; // 23.4375 Hz
const DB_LO = -98; // shared color scale, from the report's meta line
const DB_HI = -18;

// The report's colormap stops (CM in its script), for the color bar.
const CM = [
  [0, 0, 4],
  [40, 11, 84],
  [101, 21, 110],
  [159, 42, 99],
  [212, 72, 66],
  [245, 125, 21],
  [250, 193, 39],
  [252, 255, 164],
];

// Pixel t covers one hop centered on its frame's center; pixel f one bin.
const T_LEFT = (N_FFT / 2 - HOP / 2) / SR;
const T_RIGHT = ((FRAMES - 1) * HOP + N_FFT / 2 + HOP / 2) / SR;
const F_LOW = -BIN_HZ / 2;
const F_HIGH = (BINS - 0.5) * BIN_HZ;

const clampPct = (v: number) => Math.min(100, Math.max(0, v));
const timePct = (s: number) => clampPct(((s - T_LEFT) / (T_RIGHT - T_LEFT)) * 100);
const freqPct = (hz: number) => clampPct(((hz - F_LOW) / (F_HIGH - F_LOW)) * 100);

const TIME_TICKS = [0, 2, 4, 6, 8, 10, 12];
const FREQ_TICKS = [0, 1, 2, 3, 4];
const DB_TICKS = [-98, -78, -58, -38, -18];

const PANELS = [
  {
    key: 'raw',
    title: 'Raw input',
    src: '/img/landing/headset-mic-raw.webp',
    alt:
      'Spectrogram of the raw headset-mic recording, 0 to 4 kHz over 12.6 seconds. ' +
      'Short bursts of speech show as bright stripes of harmonics. Apart from a ' +
      'near-silent stretch in the first second, a speckled purple noise floor fills ' +
      'the whole band between and behind the words.',
  },
  {
    key: 'denoised',
    title: 'After DeepFilterNet3',
    src: '/img/landing/headset-mic-denoised.webp',
    alt:
      'Spectrogram of the same 12.6 seconds after DeepFilterNet3, on the same axes ' +
      'and color scale. The speech bursts and their harmonics remain. Between them ' +
      'the background is black, meaning nothing above the bottom of the scale at ' +
      '-98 dBFS.',
  },
] as const;

const gradient = `linear-gradient(to right, ${CM.map(
  (c, i) => `rgb(${c[0]}, ${c[1]}, ${c[2]}) ${((i / (CM.length - 1)) * 100).toFixed(2)}%`,
).join(', ')})`;

export default function RealRunSpectrogram(): JSX.Element {
  const base = useBaseUrl('/');
  return (
    <figure className="rfw-spec">
      <div className="rfw-spec__chart">
        <span className="rfw-spec__ylabel" aria-hidden="true">
          Frequency (kHz)
        </span>
        <div className="rfw-spec__panels">
          {PANELS.map((p) => (
            <div className="rfw-spec__panel" key={p.key}>
              <p className="rfw-spec__panel-title">{p.title}</p>
              <div className="rfw-spec__frame">
                <ul className="rfw-spec__yticks" aria-hidden="true">
                  {FREQ_TICKS.map((k) => (
                    <li key={k} style={{ bottom: `${freqPct(k * 1000)}%` }}>
                      {k}
                    </li>
                  ))}
                </ul>
                <img
                  className="rfw-spec__img"
                  src={`${base}${p.src.slice(1)}`}
                  alt={p.alt}
                  width={FRAMES}
                  height={BINS}
                  decoding="async"
                />
              </div>
            </div>
          ))}
          <ul className="rfw-spec__xticks" aria-hidden="true">
            {TIME_TICKS.map((s) => (
              <li key={s} style={{ left: `${timePct(s)}%` }}>
                {s}
              </li>
            ))}
          </ul>
          <p className="rfw-spec__xlabel" aria-hidden="true">
            Time (s)
          </p>
        </div>
      </div>

      <div className="rfw-spec__scale" aria-hidden="true">
        <span className="rfw-spec__scale-label">Level (dBFS)</span>
        <div className="rfw-spec__scale-body">
          <div className="rfw-spec__bar" style={{ backgroundImage: gradient }} />
          <ul className="rfw-spec__scale-ticks">
            {DB_TICKS.map((db) => (
              <li key={db} style={{ left: `${((db - DB_LO) / (DB_HI - DB_LO)) * 100}%` }}>
                {db.toString().replace('-', '−')}
              </li>
            ))}
          </ul>
        </div>
      </div>

      <figcaption className="rfw-spec__caption">
        Top: the raw input, captured live on Windows 11 by{' '}
        <code>rfwhisper denoise-live</code> (headset mic, 48 kHz, 12.6 s). Bottom: that
        recording run through DeepFilterNet3 by <code>rfwhisper denoise --spectrogram</code>,
        which drew the report these images come from (2048-point FFT, 512-sample hop). Same
        time axis, frequency axis and color scale. Between words the output is not just
        quieter but mostly digital silence: the denoised median spectrum is −240&nbsp;dB,
        the report’s floor, in every bin from 0 to 4&nbsp;kHz.
      </figcaption>
    </figure>
  );
}
