//! Named waterfall colormaps (#73) — accessibility + field-ops sunlight.
//!
//! Viridis is the default (perceptually uniform). Inferno for high ambient light.
//! Greyscale for low-end displays. High-contrast mono for WCAG AA / outdoor use.

use eframe::egui::Color32;

use crate::gui::waterfall::ColorMap;

/// Selectable palette shown in the waterfall controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaletteKind {
    #[default]
    Viridis,
    Inferno,
    Greyscale,
    /// Near-black → bright amber/white; designed for sunlight + WCAG AA endpoints.
    HighContrastMono,
}

impl PaletteKind {
    pub const ALL: [Self; 4] = [
        Self::Viridis,
        Self::Inferno,
        Self::Greyscale,
        Self::HighContrastMono,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Viridis => "Viridis",
            Self::Inferno => "Inferno",
            Self::Greyscale => "Greyscale",
            Self::HighContrastMono => "High-contrast mono",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Viridis => "viridis",
            Self::Inferno => "inferno",
            Self::Greyscale => "greyscale",
            Self::HighContrastMono => "high_contrast_mono",
        }
    }

    pub fn as_map(self) -> Box<dyn ColorMap> {
        match self {
            Self::Viridis => Box::new(Viridis),
            Self::Inferno => Box::new(Inferno),
            Self::Greyscale => Box::new(Greyscale),
            Self::HighContrastMono => Box::new(HighContrastMono),
        }
    }
}

/// Relative luminance (sRGB, WCAG 2.x).
pub fn relative_luminance(c: Color32) -> f64 {
    fn lin(u: u8) -> f64 {
        let s = u as f64 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// Contrast ratio between two sRGB colors (WCAG 2.x), ≥ 1.
pub fn contrast_ratio(a: Color32, b: Color32) -> f64 {
    let (l1, l2) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn lerp3(a: (f32, f32, f32), b: (f32, f32, f32), t: f32) -> (f32, f32, f32) {
    (
        a.0 + (b.0 - a.0) * t,
        a.1 + (b.1 - a.1) * t,
        a.2 + (b.2 - a.2) * t,
    )
}

fn sample_stops(stops: &[(f32, f32, f32)], t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    if stops.is_empty() {
        return Color32::BLACK;
    }
    if t <= 0.0 {
        let (r, g, b) = stops[0];
        return Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8);
    }
    if t >= 1.0 {
        let (r, g, b) = *stops.last().unwrap();
        return Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8);
    }
    let n = stops.len() - 1;
    let x = t * n as f32;
    let i = (x.floor() as usize).min(n - 1);
    let u = x - i as f32;
    let (r, g, b) = lerp3(stops[i], stops[i + 1], u);
    Color32::from_rgb(
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Matplotlib-viridis-inspired stops (perceptually uniform, colorblind-friendly).
#[derive(Debug, Default, Clone, Copy)]
pub struct Viridis;

impl ColorMap for Viridis {
    fn map(&self, t: f32) -> Color32 {
        // Sampled from matplotlib's viridis (normalized RGB).
        const STOPS: [(f32, f32, f32); 6] = [
            (0.267, 0.005, 0.329),
            (0.283, 0.141, 0.458),
            (0.254, 0.265, 0.530),
            (0.164, 0.471, 0.558),
            (0.128, 0.659, 0.517),
            (0.993, 0.906, 0.144),
        ];
        sample_stops(&STOPS, t)
    }
}

/// Matplotlib-inferno-inspired — high ambient / sunlight friendly.
#[derive(Debug, Default, Clone, Copy)]
pub struct Inferno;

impl ColorMap for Inferno {
    fn map(&self, t: f32) -> Color32 {
        const STOPS: [(f32, f32, f32); 6] = [
            (0.001, 0.000, 0.014),
            (0.259, 0.039, 0.407),
            (0.578, 0.148, 0.404),
            (0.867, 0.319, 0.227),
            (0.988, 0.647, 0.040),
            (0.988, 0.998, 0.645),
        ];
        sample_stops(&STOPS, t)
    }
}

/// Low-end / monochrome displays.
#[derive(Debug, Default, Clone, Copy)]
pub struct Greyscale;

impl ColorMap for Greyscale {
    fn map(&self, t: f32) -> Color32 {
        let v = (t.clamp(0.0, 1.0) * 255.0).round() as u8;
        Color32::from_rgb(v, v, v)
    }
}

/// High-contrast mono: near-black → bright amber → white (outdoor / WCAG AA).
#[derive(Debug, Default, Clone, Copy)]
pub struct HighContrastMono;

impl ColorMap for HighContrastMono {
    fn map(&self, t: f32) -> Color32 {
        const STOPS: [(f32, f32, f32); 4] = [
            (0.00, 0.00, 0.00),
            (0.55, 0.20, 0.00),
            (1.00, 0.85, 0.10),
            (1.00, 1.00, 1.00),
        ];
        sample_stops(&STOPS, t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_palettes_are_deterministic_at_endpoints() {
        for kind in PaletteKind::ALL {
            let m = kind.as_map();
            let a = m.map(0.0);
            let b = m.map(1.0);
            assert_eq!(a, m.map(0.0));
            assert_eq!(b, m.map(1.0));
            assert_ne!(a, b, "{} endpoints must differ", kind.id());
        }
    }

    #[test]
    fn high_contrast_mono_meets_wcag_aa_on_light_and_dark() {
        let map = HighContrastMono;
        let lo = map.map(0.0); // near black
        let hi = map.map(1.0); // white
        let mid = map.map(0.7); // bright amber-ish

        let dark_bg = Color32::from_rgb(18, 18, 18);
        let light_bg = Color32::from_rgb(245, 245, 245);

        // Hot end must be readable on dark UI chrome (typical shack dark mode).
        assert!(
            contrast_ratio(hi, dark_bg) >= 4.5,
            "hi vs dark = {}",
            contrast_ratio(hi, dark_bg)
        );
        assert!(
            contrast_ratio(mid, dark_bg) >= 4.5,
            "mid vs dark = {}",
            contrast_ratio(mid, dark_bg)
        );
        // Cold end (ink) must be readable on light UI chrome.
        assert!(
            contrast_ratio(lo, light_bg) >= 4.5,
            "lo vs light = {}",
            contrast_ratio(lo, light_bg)
        );
        // Palette span itself is high contrast (shape+color; not color-only).
        assert!(
            contrast_ratio(lo, hi) >= 7.0,
            "lo vs hi = {}",
            contrast_ratio(lo, hi)
        );
    }

    #[test]
    fn viridis_is_default_palette() {
        assert_eq!(PaletteKind::default(), PaletteKind::Viridis);
    }
}
