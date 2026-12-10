import React from 'react';
import Link from '@docusaurus/Link';
import Layout from '@theme/Layout';
import CodeBlock from '@theme/CodeBlock';

import RealRunSpectrogram from '@site/src/components/landing/RealRunSpectrogram';
import BetaScope from '@site/src/components/landing/BetaScope';
import Measurements from '@site/src/components/landing/Measurements';
import DocStrip from '@site/src/components/landing/DocStrip';

const GITHUB = 'https://github.com/JakenHerman/RFWhisper';

const TRY_IT = `git clone ${GITHUB}.git
cd RFWhisper
cargo build --release            # a few minutes; the model is built in

./target/release/rfwhisper audio list
./target/release/rfwhisper denoise-live --in "USB Audio CODEC"`;

/**
 * Front page. Says what the v0.1 beta is, shows one real before/after run,
 * and gives the commands to try it. Every number sits next to its conditions
 * (components/landing/Measurements.tsx). No mock-up charts.
 */
export default function Home(): JSX.Element {
  return (
    <Layout
      title="Real-time noise reduction for ham receive audio"
      description="RFWhisper runs the DeepFilterNet3 speech denoiser on your rig's receive audio in real time, on your own computer. GPLv3 command-line tool for Linux, macOS and Windows. The v0.1 beta is for voice modes.">
      <div className="rfw-landing">
        <header className="rfw-landing__head">
          <p className="rfw-landing__kicker">Amateur radio · GPLv3 · v0.1.0-beta.1</p>
          <h1 className="rfw-landing__h1">A speech denoiser between your rig and your headphones</h1>
          <p className="rfw-landing__lede">
            RFWhisper runs the DeepFilterNet3 neural denoiser on your rig’s receive audio in
            real time and plays the result to your headphones or a virtual audio cable. It is
            one command-line program that you build from source. The model is compiled into
            it, so there is nothing to download after the build and no network use while it
            runs.
          </p>
          <p className="rfw-landing__scope">
            <strong>The beta is for voice: SSB, AM and FM.</strong> The stock speech model
            removes CW and FT8/RTTY/PSK tones along with the noise, so run those modes with{' '}
            <code>--model passthrough</code> for now.
          </p>
          <div className="rfw-landing__actions">
            <Link className="button button--primary button--lg" to="/docs/next/quickstart/">
              Quick start
            </Link>
            <Link className="button button--secondary button--lg" to="/docs/next/installation/">
              Install
            </Link>
            <a className="button button--outline button--lg" href={GITHUB}>
              Source on GitHub
            </a>
          </div>
        </header>

        <section className="rfw-landing__plot" aria-labelledby="plot-h">
          <h2 id="plot-h" className="rfw-landing__plot-title">
            One real run, before and after
          </h2>
          <p className="rfw-landing__plot-sub">
            From the maintainer’s own test: a Logitech G321 headset mic in an ordinary room,
            Windows 11, DeepFilterNet3. It is a microphone, not a radio. No on-air
            before/after has been published yet.
          </p>
          <RealRunSpectrogram />
          <p className="rfw-landing__plot-note">
            On a room mic, removing everything between words is the point. On HF the same
            behaviour can make a band sound dead, and a signal right at the noise floor can go
            with the noise. Keep the A/B toggle close, and if you catch it eating a signal,{' '}
            <a href={`${GITHUB}/issues/new`}>send us the recording</a>.
          </p>
        </section>

        <div className="rfw-landing__split">
          <section className="rfw-landing__try" aria-labelledby="try-h">
            <h2 id="try-h" className="rfw-landing__h2">
              Run it tonight
            </h2>
            <p className="rfw-landing__try-pre">
              You need the Rust toolchain from <a href="https://rustup.rs/">rustup.rs</a>. On
              Debian or Ubuntu, also <code>sudo apt install libasound2-dev</code>.
            </p>
            <CodeBlock language="bash">{TRY_IT}</CodeBlock>
            <ul className="rfw-landing__try-list">
              <li>
                <code>audio list</code> shows your devices. Pass a number or part of a name to{' '}
                <code>--in</code>; a rig’s USB codec is usually “USB Audio CODEC”. Without{' '}
                <code>--out</code> the audio goes to your default speakers or headphones.
              </li>
              <li>
                <code>b</code> + Enter switches between raw and denoised; <code>q</code> + Enter
                stops.
              </li>
              <li>
                To feed another program, add <code>--out "CABLE Input"</code> (VB-Cable on
                Windows) or <code>--out BlackHole</code> (macOS).
              </li>
              <li>
                Add <code>--record-raw raw.wav</code> and{' '}
                <code>--record-denoised denoised.wav</code> to keep a before/after pair.
              </li>
            </ul>
          </section>
          <DocStrip />
        </div>

        <BetaScope />

        <Measurements />

        <footer className="rfw-landing__foot">
          <p>
            Tried it on the air? The most useful thing you can send is a before/after pair
            from <code>--record-raw</code> and <code>--record-denoised</code>, with your rig,
            band, noise source, OS, CPU, and what it got wrong.{' '}
            <a href={`${GITHUB}/issues/new`}>Open an issue</a>.{' '}
            <span className="rfw-73" aria-label="73">
              73
            </span>
          </p>
        </footer>
      </div>
    </Layout>
  );
}
