import React from 'react';
import Link from '@docusaurus/Link';

const LINKS = [
  { label: 'Quick start: build, pick devices, run', to: '/docs/next/quickstart/' },
  { label: 'Install on Linux, macOS, Windows', to: '/docs/next/installation/' },
  { label: 'Rig USB audio (IC-7300, FT-991, …)', to: '/docs/next/hardware/rigs' },
  { label: 'Virtual audio cables, per OS', to: '/docs/next/hardware/virtual-cables' },
  { label: 'Latency: budget and method', to: '/docs/next/architecture/latency-budget' },
  { label: 'v0.1 test guide (acceptance gates)', to: '/docs/next/quickstart/v0_1-test-guide' },
  { label: 'Roadmap', to: '/docs/next/roadmap' },
] as const;

export default function DocStrip(): JSX.Element {
  return (
    <nav className="rfw-landing__docstrip" aria-label="Key documentation">
      <h2 className="rfw-landing__docstrip-label">Docs</h2>
      <ul>
        {LINKS.map((l) => (
          <li key={l.to}>
            <Link to={l.to} className="rfw-landing__doclink">
              {l.label}
            </Link>
          </li>
        ))}
      </ul>
    </nav>
  );
}
