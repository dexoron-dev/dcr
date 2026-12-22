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

use crate::core::build_config::Config;
use crate::utils::build::{
    get_bool_with_profile, get_config_str, is_bare_metal_target, normalize_target_os, profile_table,
};

/// Use the same target, profile and environment precedence for DCR and CMake.
pub(crate) fn project_compiler(
    config: &Config,
    language: &str,
    profile: &str,
    target: Option<&str>,
) -> String {
    use crate::utils::build::{primary_language, resolve_compiler};
    let compiler = get_lang_string(
        config,
        &primary_language(language),
        "compiler",
        profile,
        target,
    )
    .unwrap_or_else(|| get_string_with_profile_and_target(config, "compiler", profile, target));
    let tool = |key| get_config_value(config, "toolchain", key, profile, target);
    resolve_compiler(
        language,
        &compiler,
        tool("cc").as_deref(),
        tool("cxx").as_deref(),
        tool("as").as_deref(),
    )
}

/// Retrieves a raw TOML value from the config using a prioritized lookup order based on target, profile, and base sections.
///
/// The keys are checked in this order:
/// {section}.{target}.{profile}.{field}, {section}.{profile}.{target}.{field}, {section}.{target}.{field},
/// then the same three keys with the short OS name (`linux`, `macos`, `windows`, ...),
/// then {section}.{profile}.{field}, {section}.{field}.
///
/// Returns the value if found, otherwise None.
pub(crate) fn get_config_value_raw<'a>(
    config: &'a Config,
    section: &str,
    field: &str,
    profile: &str,
    target: Option<&str>,
) -> Option<&'a toml::Value> {
    // Traverse the TOML tree directly instead of constructing and splitting
    // eight dotted strings for every field (including absent sections).
    let base = config.get(section)?;
    let lookup = |node: &'a toml::Value, key: &str| key.split('.').try_fold(node, |v, k| v.get(k));
    let profiled = lookup(base, profile);
    let at_target = |name: &str| {
        let node = lookup(base, name);
        node.and_then(|v| lookup(v, profile))
            .and_then(|v| lookup(v, field))
            .or_else(|| {
                profiled
                    .and_then(|v| lookup(v, name))
                    .and_then(|v| lookup(v, field))
            })
            .or_else(|| node.and_then(|v| lookup(v, field)))
    };
    target
        .and_then(|t| {
            let full = normalize_target_os(t);
            at_target(full).or_else(|| short_target_name(full).and_then(at_target))
        })
        .or_else(|| profiled.and_then(|v| lookup(v, field)))
        .or_else(|| lookup(base, field))
}

/// Short OS alias accepted in target-specific config sections.
fn short_target_name(target: &str) -> Option<&'static str> {
    let target = target.to_ascii_lowercase();
    if target.contains("windows") {
        Some("windows")
    } else if target.contains("darwin") || target.contains("macos") {
        Some("macos")
    } else if target.contains("linux") {
        Some("linux")
    } else if target.contains("freebsd") {
        Some("freebsd")
    } else if target.contains("openbsd") {
        Some("openbsd")
    } else if target.contains("netbsd") {
        Some("netbsd")
    } else if target.contains("dragonfly") {
        Some("dragonfly")
    } else {
        None
    }
}

/// Checks if the 'inherit' flag is enabled for the given section, profile, and target.
///
/// Returns true by default if the flag is not set.
pub(crate) fn get_inherit(
    config: &Config,
    section: &str,
    profile: &str,
    target: Option<&str>,
) -> bool {
    get_config_value_raw(config, section, "inherit", profile, target)
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Extracts a trimmed non-empty string value from the config.
///
/// Returns Some(value) if found, None otherwise.
pub(crate) fn get_config_value(
    config: &Config,
    section: &str,
    field: &str,
    profile: &str,
    target: Option<&str>,
) -> Option<String> {
    get_config_value_raw(config, section, field, profile, target)
        .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
}

/// Fetches a string value from the build section, inheriting from base if enabled.
///
/// Returns the value or default empty string if not inheriting.
pub(crate) fn get_string_with_profile_and_target(
    config: &Config,
    field: &str,
    profile: &str,
    target: Option<&str>,
) -> String {
    if get_inherit(config, "build", profile, target) {
        get_config_value(config, "build", field, profile, target)
            .unwrap_or_else(|| get_config_str(config, &format!("build.{field}")))
    } else {
        get_config_value(config, "build", field, profile, target).unwrap_or_default()
    }
}

/// Gets a boolean build setting with profile and target precedence.
pub(crate) fn get_bool_with_profile_and_target(
    config: &Config,
    field: &str,
    profile: &str,
    target: Option<&str>,
    default: bool,
) -> bool {
    get_config_value_raw(config, "build", field, profile, target)
        .and_then(|value| value.as_bool())
        .unwrap_or(default)
}

/// Gets a build string value for the given profile without a target.
pub fn get_build_string_with_profile(config: &Config, field: &str, profile: &str) -> String {
    get_string_with_profile_and_target(config, field, profile, None)
}

/// Gets a string value from the language-specific build.{lang} section.
pub(crate) fn get_lang_string(
    config: &Config,
    lang: &str,
    field: &str,
    profile: &str,
    target: Option<&str>,
) -> Option<String> {
    get_config_value(config, &format!("build.{lang}"), field, profile, target)
}

/// Gets a list of strings from the language-specific build.{lang} section.
pub(crate) fn get_lang_list(
    config: &Config,
    lang: &str,
    field: &str,
    profile: &str,
    target: Option<&str>,
) -> Result<Vec<String>, String> {
    match get_config_value_raw(config, &format!("build.{lang}"), field, profile, target) {
        Some(val) => parse_string_array(val, field),
        None => Ok(Vec::new()),
    }
}

/// Parses a TOML array into a Vec<String>, erroring if not an array of strings.
pub(crate) fn parse_string_array(value: &toml::Value, key: &str) -> Result<Vec<String>, String> {
    let arr = value
        .as_array()
        .ok_or_else(|| format!("{key} must be an array of strings"))?;
    let mut out = Vec::new();
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("{key} must be an array of strings"))?;
        out.push(s.to_string());
    }
    Ok(out)
}

/// Collects a list of strings from config, supporting inheritance from base and profile/target overrides.
///
/// If inherit is true, starts with the base list and appends custom entries if defined.
pub(crate) fn get_list_with_profile_and_target(
    config: &Config,
    field: &str,
    profile: &str,
    target: Option<&str>,
) -> Result<Vec<String>, String> {
    let inherit = get_inherit(config, "build", profile, target);
    let mut out = if inherit {
        get_config_list(config, &format!("build.{field}"))?
    } else {
        Vec::new()
    };
    if let Some(val) = get_config_value_raw(config, "build", field, profile, target) {
        if let Some(_arr) = val.as_array() {
            let is_base = inherit
                && config
                    .get(&format!("build.{field}"))
                    .map(|v| v == val)
                    .unwrap_or(false);
            // Skip re-adding the base list when this is the base definition to prevent duplication
            if !is_base {
                let custom = parse_string_array(val, &format!("build.{field}"))?;
                if inherit {
                    out.extend(custom);
                } else {
                    out = custom;
                }
            }
        }
    } else if inherit {
        if let Some(table) = profile_table(config, profile)
            && let Some(value) = table.get(field)
        {
            let mut extra = parse_string_array(value, &format!("build.{profile}.{field}"))?;
            out.append(&mut extra);
        }
        if let Some(t) = target {
            let normalized_t = normalize_target_os(t);
            if let Some(table) = profile_table(config, normalized_t)
                && let Some(value) = table.get(field)
            {
                let mut extra =
                    parse_string_array(value, &format!("build.{normalized_t}.{field}"))?;
                out.append(&mut extra);
            }
        }
    }
    Ok(out)
}

/// Resolve compiler flags before adding toolchain and dependency options.
pub(crate) fn resolve_cflags(
    config: &Config,
    lang_key: &str,
    profile: &str,
    build_target: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut build_cflags =
        get_list_with_profile_and_target(config, "cflags", profile, build_target)?;
    let freestanding = get_bool_with_profile(config, "freestanding", profile, false);
    let opt_level = get_string_with_profile_and_target(config, "opt_level", profile, build_target);
    let debug = get_bool_with_profile(config, "debug", profile, profile != "release");
    let warnings = get_list_with_profile_and_target(config, "warnings", profile, build_target)?;
    if build_cflags.is_empty() && !freestanding && !is_bare_metal_target(build_target) {
        if super::builder::builder_for(&project_compiler(config, lang_key, profile, build_target))
            .id()
            == "msvc"
        {
            build_cflags.extend(
                super::builder::msvc::default_flags(profile)
                    .iter()
                    .map(|s| s.to_string()),
            );
        } else {
            if !opt_level.is_empty() {
                build_cflags.push(format!("-O{opt_level}"));
            } else {
                build_cflags.push(match profile {
                    "release" => "-O3".to_string(),
                    _ => "-O0".to_string(),
                });
            }
            if debug {
                build_cflags.push("-g".to_string());
            }
            if warnings.is_empty() {
                if profile == "debug" {
                    build_cflags.push("-Wall".to_string());
                    build_cflags.push("-Wextra".to_string());
                }
            } else {
                for w in &warnings {
                    build_cflags.push(format!("-W{w}"));
                }
            }
            match profile {
                "debug" => {
                    build_cflags.push("-fno-omit-frame-pointer".to_string());
                    build_cflags.push("-DDCR_DEBUG".to_string());
                }
                "release" => {
                    build_cflags.push("-DNDEBUG".to_string());
                }
                _ => {}
            }
        }
    }
    for flag in get_lang_list(config, lang_key, "flags", profile, build_target)? {
        build_cflags.push(flag);
    }

    Ok(build_cflags)
}

/// Gets the list of strings for the given profile without a target.
pub(crate) fn get_list_with_profile(
    config: &Config,
    field: &str,
    profile: &str,
) -> Result<Vec<String>, String> {
    get_list_with_profile_and_target(config, field, profile, None)
}

/// Returns the list of targets for the given profile.
pub(crate) fn get_targets(config: &Config, profile: &str) -> Result<Vec<String>, String> {
    get_list_with_profile(config, "targets", profile)
}

/// Parses the config value as a list of strings.
///
/// # Parameters
/// - `config`: Project config.
/// - `key`: Dot-path key (e.g. `build.sources`).
///
/// # Returns
/// - `Ok([])` if the key is missing.
/// - `Ok(vec)` for an array of strings.
/// - `Err` if present but not an array of strings.
pub(crate) fn get_config_list(config: &Config, key: &str) -> Result<Vec<String>, String> {
    let value = match config.get(key) {
        Some(v) => v,
        None => return Ok(Vec::new()),
    };
    let arr = value
        .as_array()
        .ok_or_else(|| format!("{key} must be an array of strings"))?;
    let mut out = Vec::new();
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("{key} must be an array of strings"))?;
        out.push(s.to_string());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::get_string_with_profile_and_target;
    use crate::core::build_config::Config;
    use crate::utils::build::normalize_target_os;

    #[test]
    fn test_normalize_target_os() {
        assert_eq!(normalize_target_os("linux"), "x86_64-unknown-linux-gnu");
        assert_eq!(normalize_target_os("macos"), "x86_64-apple-darwin");
        assert_eq!(normalize_target_os("windows"), "x86_64-pc-windows-msvc");
        assert_eq!(
            normalize_target_os("x86_64-unknown-linux-gnu"),
            "x86_64-unknown-linux-gnu"
        );
        assert_eq!(normalize_target_os("unknown"), "unknown");
    }

    #[test]
    fn short_target_section_is_an_alias_for_the_full_triple() {
        let dir = std::env::temp_dir().join(format!(
            "dcr_resolve_short_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dcr.toml");
        std::fs::write(
            &path,
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[build]\nkind = \"bin\"\n\n[build.windows]\nfilename = \"win\"\n",
        )
        .unwrap();
        let config = Config::open(path.to_str().unwrap()).unwrap();
        assert_eq!(
            get_string_with_profile_and_target(
                &config,
                "filename",
                "debug",
                Some("x86_64-pc-windows-msvc")
            ),
            "win"
        );
        assert_eq!(
            get_string_with_profile_and_target(
                &config,
                "filename",
                "debug",
                Some("x86_64-unknown-linux-gnu")
            ),
            ""
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
