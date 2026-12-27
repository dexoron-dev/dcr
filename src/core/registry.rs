// DCR — Cargo-like C/C++ project manager.
//
// Copyright (C) 2026 Dexoron (Bezotechestvo Vladimir) <main@dexoron.su>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

/// Registry configuration management for DCR.
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, path::PathBuf};

/// Represents a registry configuration entry with its URL and priority.
#[derive(Debug, Serialize, Deserialize)]
pub struct Registry {
    pub url: String,
    pub priority: i32,
}

/// Global default build settings loaded from `~/.dcr/config.toml` (`[build]`).
/// Project-level `dcr.toml` values always take precedence over these defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GlobalBuildConfig {
    #[serde(default)]
    pub compiler_cache: Option<String>,
    #[serde(default)]
    pub use_linker: Option<String>,
    #[serde(default)]
    pub pipe: Option<bool>,
    #[serde(default)]
    pub jobs: Option<usize>,
    #[serde(default)]
    pub compiler: Option<String>,
    #[serde(default)]
    pub split_dwarf: Option<bool>,
}

/// Represents the overall configuration loaded from config.toml, mapping registry names to their details.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub registry: HashMap<String, Registry>,
    #[serde(default)]
    pub build: GlobalBuildConfig,
}

/// Loads optional global `[build]` defaults from `$DCR_HOME/config.toml` (or `~/.dcr/config.toml`).
///
/// Returns defaults when `DCR_NO_GLOBAL_CONFIG` is set (`1`/`true`) or when the
/// config file does not exist or has no `[build]` table.
pub fn load_global_build_config() -> GlobalBuildConfig {
    if std::env::var("DCR_NO_GLOBAL_CONFIG")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    {
        return GlobalBuildConfig::default();
    }
    let Some(dcr_dir) = crate::utils::fs::dcr_config_dir() else {
        return GlobalBuildConfig::default();
    };
    let config_path = dcr_dir.join("config.toml");
    let Ok(content) = fs::read_to_string(&config_path) else {
        return GlobalBuildConfig::default();
    };
    toml::from_str::<Config>(&content)
        .map(|cfg| cfg.build)
        .unwrap_or_default()
}

/// Manages the DCR registry configuration, loading from ~/.dcr/config.toml.
pub struct RegistryManager {
    pub config: Config,
    #[allow(dead_code)]
    pub path: PathBuf,
}

impl RegistryManager {
    /// Loads the registry configuration from ~/.dcr/config.toml.
    /// Returns an error if the config file is missing.
    pub fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let dcr_dir =
            crate::utils::fs::dcr_config_dir().ok_or("Cannot determine DCR config directory")?;
        let config_path = dcr_dir.join("config.toml");

        if !config_path.exists() {
            return Err(format!("Config file {} not found", config_path.display()).into());
        }

        let content = fs::read_to_string(&config_path)?;
        // Deserialize the TOML content into the Config struct
        let config: Config = toml::from_str(&content)?;

        Ok(Self {
            config,
            path: dcr_dir,
        })
    }
}
