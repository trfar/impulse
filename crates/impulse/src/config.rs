//! Optional user configuration.
//!
//! Impulse reads `config.toml` from the platform config directory —
//! `~/.config/impulse/config.toml` on Linux, `~/Library/Application Support/
//! impulse/config.toml` on macOS. The file is entirely optional: when it is
//! missing, or a key is missing from it, the built-in defaults apply.
//!
//! Precedence is **environment variable → config file → default**, so env
//! vars keep working as one-off overrides (and as the test harness knob).
//!
//! Example:
//!
//! ```toml
//! [cache]
//! # Decoded-image RAM budget for grid thumbnails, in bytes (default 24 MiB).
//! image_budget_bytes = 33554432
//!
//! [scan]
//! # Minimum seconds between automatic library scans per source (default 6 h).
//! cooldown_secs = 3600
//! ```

use std::sync::OnceLock;

/// The whole config file. Every section and key is optional.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub cache: CacheSection,
    #[serde(default)]
    pub scan: ScanSection,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheSection {
    /// Decoded-image RAM budget for the grid thumbnail cache, in bytes.
    pub image_budget_bytes: Option<u64>,
    /// The same, for the hi-res (player-mode) artwork cache.
    pub hires_budget_bytes: Option<u64>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScanSection {
    /// Minimum interval between automatic library scans per source, in seconds.
    pub cooldown_secs: Option<u64>,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

/// The loaded config. Empty defaults when no file exists; a file that fails
/// to parse is reported on stderr and ignored (defaults apply) rather than
/// being fatal — a typo in a tuning knob should not brick the player.
pub fn load() -> &'static Config {
    CONFIG.get_or_init(|| {
        let Some(dir) = dirs::config_dir() else {
            return Config::default();
        };
        let path = dir.join("impulse").join("config.toml");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Config::default();
        };
        match toml::from_str::<Config>(&text) {
            Ok(cfg) => cfg,
            Err(e) => {
                eprintln!("[impulse] ignoring {}: {e}", path.display());
                Config::default()
            }
        }
    })
}

/// Resolve a numeric setting: the environment variable wins (one-off
/// overrides and tests), then the config file, then the built-in default.
pub fn resolve_u64(env_var: &str, from_config: Option<u64>, default: u64) -> u64 {
    std::env::var(env_var)
        .ok()
        .and_then(|v| v.parse().ok())
        .or(from_config)
        .unwrap_or(default)
}
