#!/usr/bin/env node
/**
 * landing-spectrogram.mjs
 *
 * Turns a `rfwhisper denoise --spectrogram` HTML report into the two static
 * spectrogram images on the front page (static/img/landing/*.webp).
 *
 * Usage (from website/):
 *   node scripts/landing-spectrogram.mjs <report.html> [out-dir] [name-prefix]
 *
 *   out-dir      default: static/img/landing
 *   name-prefix  default: headset-mic   (writes <prefix>-raw.webp, <prefix>-denoised.webp)
 *
 * The images are the report's own pixels, nothing redrawn or resampled: one
 * pixel per STFT frame (x) and per frequency bin (y, 0 Hz at the bottom),
 * colored with the report's colormap (`CM`) on the report's shared dB scale.
 * Lossless WebP, so the noise floor is not smoothed by compression.
 * Axes, tick labels and the color bar are drawn in HTML by
 * src/components/landing/RealRunSpectrogram.tsx, so they follow the site theme.
 *
 * The report is parsed as data (JSON), never executed. The front-page images
 * come from the project owner's own run (Windows 11, headset mic, made with
 * demo/make-report.ps1); that report file is not committed.
 *
 * Needs `sharp`, which the site already installs for @docusaurus/plugin-ideal-image.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import sharp from 'sharp';

const here = path.dirname(fileURLToPath(import.meta.url));
const siteRoot = path.resolve(here, '..');

const [reportPath, outArg, prefixArg] = process.argv.slice(2);
if (!reportPath) {
  console.error('usage: node scripts/landing-spectrogram.mjs <report.html> [out-dir] [name-prefix]');
  process.exit(2);
}
const outDir = path.resolve(siteRoot, outArg ?? 'static/img/landing');
const prefix = prefixArg ?? 'headset-mic';

const html = fs.readFileSync(reportPath, 'utf8');

/** Pull `const NAME=<literal>;` out of the report's inline script, as JSON. */
function extract(name, re) {
  const m = html.match(re);
  if (!m) throw new Error(`report has no "const ${name}=…" — is this a rfwhisper report?`);
  // The report writes plain identifiers as object keys; quote them for JSON.
  // Safe here: base64 data has no ',' or ':' and the numbers are plain decimals.
  const json = m[1].replace(/([{,])([A-Za-z_][A-Za-z0-9_]*):/g, '$1"$2":');
  return JSON.parse(json);
}

const D = extract('D', /const D=(\{[\s\S]*?\});\n/);
const CM = extract('CM', /const CM=(\[\[[\s\S]*?\]\]);/);
const meta = (html.match(/<p class=meta>([\s\S]*?)<\/p>/) ?? [])[1]?.replace(/<[^>]+>/g, '') ?? '';

/** The report's color(t): linear interpolation across the CM stops. */
function color(t) {
  t = Math.max(0, Math.min(1, t));
  const x = t * (CM.length - 1);
  const i = Math.floor(x);
  const f = x - i;
  const a = CM[i];
  const b = CM[Math.min(i + 1, CM.length - 1)];
  return [0, 1, 2].map((k) => Math.round(a[k] + (b[k] - a[k]) * f));
}
const LUT = Array.from({ length: 256 }, (_, v) => color(v / 255));

async function writeSpec(key, file) {
  const s = D.specs?.[key];
  if (!s) throw new Error(`report has no ${key} spectrogram`);
  const px = Buffer.from(s.data, 'base64');
  if (px.length !== s.w * s.h) {
    throw new Error(`${key}: ${px.length} bytes, expected w*h = ${s.w * s.h}`);
  }
  const rgb = Buffer.alloc(s.w * s.h * 3);
  for (let t = 0; t < s.w; t++) {
    for (let f = 0; f < s.h; f++) {
      const c = LUT[px[t * s.h + f]];
      const o = ((s.h - 1 - f) * s.w + t) * 3; // f = 0 at the bottom, as in the report
      rgb[o] = c[0];
      rgb[o + 1] = c[1];
      rgb[o + 2] = c[2];
    }
  }
  const out = path.join(outDir, file);
  await sharp(rgb, { raw: { width: s.w, height: s.h, channels: 3 } })
    .webp({ lossless: true, effort: 6 })
    .toFile(out);
  // Share of frames where every bin sits at the bottom of the shared scale.
  let floorFrames = 0;
  for (let t = 0; t < s.w; t++) {
    let all = true;
    for (let f = 0; f < s.h && all; f++) all = px[t * s.h + f] === 0;
    if (all) floorFrames++;
  }
  return { key, out: path.relative(siteRoot, out), w: s.w, h: s.h, topHz: s.top, bytes: fs.statSync(out).size, floorFrames: floorFrames / s.w };
}

fs.mkdirSync(outDir, { recursive: true });
const results = [
  await writeSpec('noisy', `${prefix}-raw.webp`),
  await writeSpec('denoised', `${prefix}-denoised.webp`),
];

const range = (a) => (a ? [Math.min(...a), Math.max(...a)] : null);
console.log(JSON.stringify({
  meta,
  sr: D.sr,
  hasClean: D.hasClean,
  medianNoisyDb: range(D.medianNoisy),
  medianDenoisedDb: range(D.medianDenoised),
  images: results,
}, null, 2));
