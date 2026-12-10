//! Mode profiles — YAML tunables for NN + adaptive notch (refs #52, #53).
//!
//! Load order for `load(name)`:
//! 1. `$RFWHISPER_CONFIG/profiles/<name>.yaml` if set
//! 2. `~/.config/rfwhisper/profiles/<name>.yaml`
//! 3. `<repo>/profiles/<name>.yaml` next to `CARGO_MANIFEST_DIR` (dev checkouts)
//! 4. Packaged (embedded) profiles compiled into the binary

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::dsp::notch::AdaptiveNotchConfig;

/// Schema fields from issue #52, plus optional notch tracker knobs.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Profile {
    pub name: String,
    /// 0.0 = gentlest, 1.0 = most aggressive NN.
    pub nn_aggressiveness: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub notch_enable: bool,
    pub notch_bandwidth_hz: f32,
    /// Peak-vs-floor gate for the adaptive notch (dB). Default 18.
    #[serde(default = "default_detect_snr")]
    pub notch_detect_snr_db: f32,
    /// Hold time before a notch engages (ms). Default 80.
    #[serde(default = "default_hold_ms")]
    pub notch_hold_ms: f32,
    /// Max simultaneous notches. Default 4.
    #[serde(default = "default_max_carriers")]
    pub notch_max_carriers: usize,
    /// `[lo_hz, hi_hz]` audio band of interest.
    pub audio_bandpass_hz: [f32; 2],
    pub deemphasis_us: Option<f32>,
    pub blocksize_override: Option<usize>,
}

fn default_detect_snr() -> f32 {
    18.0
}
fn default_hold_ms() -> f32 {
    80.0
}
fn default_max_carriers() -> usize {
    4
}

impl Profile {
    /// Build an [`AdaptiveNotchConfig`] for this profile at `sample_rate`.
    pub fn notch_config(&self, sample_rate: u32) -> AdaptiveNotchConfig {
        AdaptiveNotchConfig {
            enable: self.notch_enable,
            sample_rate,
            bandwidth_hz: self.notch_bandwidth_hz,
            max_carriers: self.notch_max_carriers.max(1),
            detect_snr_db: self.notch_detect_snr_db,
            hold_ms: self.notch_hold_ms,
            ..AdaptiveNotchConfig::default()
        }
    }
}

/// Errors from profile load / validation.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProfileError {
    #[error("{0}")]
    Message(String),
}

impl ProfileError {
    fn new(msg: impl Into<String>) -> Self {
        Self::Message(msg.into())
    }
}

/// Names of every packaged profile (always available offline).
pub const PACKAGED_NAMES: &[&str] = &[
    "default",
    "ssb",
    "cw",
    "ft8",
    "ft4",
    "rtty",
    "am",
    "fm-narrow",
    "fm-wide",
    "vhf-ssb",
];

const EMBEDDED: &[(&str, &str)] = &[
    ("default", include_str!("../../profiles/default.yaml")),
    ("ssb", include_str!("../../profiles/ssb.yaml")),
    ("cw", include_str!("../../profiles/cw.yaml")),
    ("ft8", include_str!("../../profiles/ft8.yaml")),
    ("ft4", include_str!("../../profiles/ft4.yaml")),
    ("rtty", include_str!("../../profiles/rtty.yaml")),
    ("am", include_str!("../../profiles/am.yaml")),
    ("fm-narrow", include_str!("../../profiles/fm-narrow.yaml")),
    ("fm-wide", include_str!("../../profiles/fm-wide.yaml")),
    ("vhf-ssb", include_str!("../../profiles/vhf-ssb.yaml")),
];

fn cache() -> &'static Mutex<HashMap<String, Profile>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Profile>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Validate ranges; returns a clear error for malformed values.
pub fn validate(p: &Profile) -> Result<(), ProfileError> {
    if p.name.trim().is_empty() {
        return Err(ProfileError::new("profile name must be non-empty"));
    }
    if !(0.0..=1.0).contains(&p.nn_aggressiveness) {
        return Err(ProfileError::new(format!(
            "nn_aggressiveness must be in [0, 1] (got {})",
            p.nn_aggressiveness
        )));
    }
    if !(p.attack_ms.is_finite() && p.attack_ms >= 0.0) {
        return Err(ProfileError::new("attack_ms must be finite and ≥ 0"));
    }
    if !(p.release_ms.is_finite() && p.release_ms >= 0.0) {
        return Err(ProfileError::new("release_ms must be finite and ≥ 0"));
    }
    if !(p.notch_bandwidth_hz.is_finite() && p.notch_bandwidth_hz > 0.0) {
        return Err(ProfileError::new("notch_bandwidth_hz must be > 0"));
    }
    let [lo, hi] = p.audio_bandpass_hz;
    if !(lo.is_finite() && hi.is_finite() && lo > 0.0 && hi > lo) {
        return Err(ProfileError::new(
            "audio_bandpass_hz must be [lo, hi] with 0 < lo < hi",
        ));
    }
    if let Some(us) = p.deemphasis_us {
        if !(us.is_finite() && us > 0.0) {
            return Err(ProfileError::new("deemphasis_us must be > 0 when set"));
        }
    }
    if let Some(bs) = p.blocksize_override {
        if bs == 0 {
            return Err(ProfileError::new("blocksize_override must be > 0 when set"));
        }
    }
    Ok(())
}

fn parse_yaml(text: &str, source: &str) -> Result<Profile, ProfileError> {
    let p: Profile = serde_yaml::from_str(text)
        .map_err(|e| ProfileError::new(format!("malformed profile YAML ({source}): {e}")))?;
    validate(&p)?;
    Ok(p)
}

fn user_config_dir() -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("RFWHISPER_CONFIG") {
        return Some(PathBuf::from(override_dir));
    }
    dirs_next_home().map(|h| h.join(".config").join("rfwhisper"))
}

/// Minimal home lookup without pulling a dirs crate (local-first, few deps).
fn dirs_next_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn try_load_path(path: &Path) -> Option<Result<Profile, ProfileError>> {
    if !path.is_file() {
        return None;
    }
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            return Some(Err(ProfileError::new(format!(
                "cannot read {}: {e}",
                path.display()
            ))))
        }
    };
    Some(parse_yaml(&text, &path.display().to_string()))
}

fn embedded(name: &str) -> Option<&'static str> {
    EMBEDDED.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// Load a profile by name. Cached after the first successful load (< 5 ms repeat).
pub fn load(name: &str) -> Result<Profile, ProfileError> {
    let key = name.trim().to_ascii_lowercase();
    if key.is_empty() {
        return Err(ProfileError::new("profile name must be non-empty"));
    }
    if let Ok(guard) = cache().lock() {
        if let Some(p) = guard.get(&key) {
            return Ok(p.clone());
        }
    }

    let file = format!("{key}.yaml");
    // 1–2. User config.
    if let Some(cfg) = user_config_dir() {
        if let Some(res) = try_load_path(&cfg.join("profiles").join(&file)) {
            let p = res?;
            cache_insert(&key, p.clone());
            return Ok(p);
        }
    }
    // 3. Dev checkout next to Cargo.toml.
    let manifest_profiles = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("profiles")
        .join(&file);
    if let Some(res) = try_load_path(&manifest_profiles) {
        let p = res?;
        cache_insert(&key, p.clone());
        return Ok(p);
    }
    // 4. Embedded.
    if let Some(text) = embedded(&key) {
        let p = parse_yaml(text, &format!("packaged:{key}"))?;
        cache_insert(&key, p.clone());
        return Ok(p);
    }

    Err(ProfileError::new(format!(
        "unknown profile {name:?}; try one of: {}",
        PACKAGED_NAMES.join(", ")
    )))
}

fn cache_insert(key: &str, p: Profile) {
    if let Ok(mut guard) = cache().lock() {
        guard.insert(key.to_string(), p);
    }
}

/// Clear the load cache (tests).
pub fn clear_cache() {
    if let Ok(mut guard) = cache().lock() {
        guard.clear();
    }
}

/// Packaged + any override files found under the user config dir.
pub fn list_available() -> Vec<String> {
    let mut names: Vec<String> = PACKAGED_NAMES.iter().map(|s| (*s).to_string()).collect();
    if let Some(cfg) = user_config_dir() {
        let dir = cfg.join("profiles");
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let path = ent.path();
                if path.extension().and_then(|e| e.to_str()) != Some("yaml") {
                    continue;
                }
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    let s = stem.to_ascii_lowercase();
                    if !names.iter().any(|n| n == &s) {
                        names.push(s);
                    }
                }
            }
        }
    }
    names.sort();
    names
}

/// Apply the adaptive notch (when enabled) to a mono buffer. No-op if disabled.
pub fn apply_notch(profile: &Profile, x: &[f32], sample_rate: u32) -> Vec<f32> {
    if !profile.notch_enable {
        return x.to_vec();
    }
    let mut notch = crate::dsp::notch::AdaptiveNotch::new(profile.notch_config(sample_rate));
    let mut y = Vec::with_capacity(x.len());
    let mut out = Vec::new();
    // Match realtime-ish block size.
    let block = profile.blocksize_override.unwrap_or(480).max(64);
    for chunk in x.chunks(block) {
        notch.process(chunk, &mut out);
        y.extend_from_slice(&out);
    }
    y
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn every_packaged_profile_loads() {
        clear_cache();
        for name in PACKAGED_NAMES {
            let p = load(name).unwrap_or_else(|e| panic!("load {name}: {e}"));
            assert_eq!(p.name, *name);
            validate(&p).unwrap();
        }
    }

    #[test]
    fn malformed_yaml_errors_clearly() {
        let err = parse_yaml("nn_aggressiveness: not_a_number\n", "test").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("malformed"),
            "expected useful error, got {msg}"
        );
    }

    #[test]
    fn unknown_profile_suggests_names() {
        clear_cache();
        let err = load("no-such-mode").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("unknown profile"));
        assert!(msg.contains("ssb"));
        assert!(msg.contains("cw"));
    }

    #[test]
    fn cached_reload_is_fast() {
        clear_cache();
        load("ssb").unwrap();
        let t0 = Instant::now();
        for _ in 0..1000 {
            load("ssb").unwrap();
        }
        let elapsed = t0.elapsed();
        // 1000 cached loads well under 5 ms each (budget is < 5 ms per load).
        assert!(
            elapsed.as_secs_f64() < 0.5,
            "cached loads too slow: {elapsed:?}"
        );
    }

    #[test]
    fn ssb_and_cw_notch_settings_differ() {
        clear_cache();
        let ssb = load("ssb").unwrap();
        let cw = load("cw").unwrap();
        assert!(ssb.notch_enable && cw.notch_enable);
        assert_ne!(ssb.notch_detect_snr_db, cw.notch_detect_snr_db);
        assert_ne!(ssb.nn_aggressiveness, cw.nn_aggressiveness);
        let ft8 = load("ft8").unwrap();
        assert!(!ft8.notch_enable);
    }

    #[test]
    fn filesystem_yaml_parses_as_override() {
        // User-dir precedence is covered by load()'s search order; this checks
        // that a hand-written override file round-trips through the same parser.
        let yaml = r#"
name: ssb
nn_aggressiveness: 0.99
attack_ms: 1.0
release_ms: 1.0
notch_enable: false
notch_bandwidth_hz: 10.0
audio_bandpass_hz: [400.0, 2000.0]
deemphasis_us: null
blocksize_override: null
"#;
        let p = parse_yaml(yaml, "override-test").unwrap();
        assert!((p.nn_aggressiveness - 0.99).abs() < 1e-6);
        assert!(!p.notch_enable);
    }
}
