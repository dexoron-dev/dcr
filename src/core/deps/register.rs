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

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use toml::Value as TomlValue;

const GIT_CACHE_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

struct GitCacheLock {
    path: PathBuf,
}

impl GitCacheLock {
    fn acquire(root: &Path) -> Result<Self, String> {
        let parent = root
            .parent()
            .ok_or_else(|| format!("Git cache path has no parent: {}", root.display()))?;
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "failed to create git cache directory {}: {error}",
                parent.display()
            )
        })?;
        let name = root
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("cache");
        let path = parent.join(format!(".{name}.lock"));
        let deadline = Instant::now() + GIT_CACHE_LOCK_TIMEOUT;

        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    let _ = writeln!(file, "{}", std::process::id());
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting for Git cache lock {}",
                            path.display()
                        ));
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                Err(error) => {
                    return Err(format!(
                        "failed to create Git cache lock {}: {error}",
                        path.display()
                    ));
                }
            }
        }
    }
}

impl Drop for GitCacheLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Represents a registry configuration entry with its URL and priority.
#[derive(Debug, Serialize, Deserialize)]
pub struct Registry {
    pub url: String,
    pub priority: i32,
}

/// Configuration struct for DCR registries, mapping registry names to Registry details.
#[derive(Debug, Serialize, Deserialize)]
pub struct DcrConfig {
    pub registry: std::collections::HashMap<String, Registry>,
}

/// Helper function to get the user's home directory path.
/// Helper to get the DCR config directory path.
fn dcr_config_dir() -> Option<PathBuf> {
    crate::utils::fs::dcr_config_dir()
}

/// Loads DCR registry configuration from the TOML file in the user's home directory.
pub fn get_registry_config() -> Option<DcrConfig> {
    let config_path = dcr_config_dir()?.join("config.toml");
    if !config_path.exists() {
        return None;
    }

    let content = fs::read_to_string(config_path).ok()?;
    toml::from_str(&content).ok()
}

/// Returns the local index override path or the default DCR cache index path.
pub fn get_index_path() -> PathBuf {
    std::env::var("DCR_INDEX_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dcr_config_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("index.json")
        })
}

/// Returns the root directory for registry cache, based on the index path's parent, creating it if necessary.
pub fn get_registry_cache_root() -> PathBuf {
    let index_path = get_index_path();
    if let Some(parent) = index_path.parent() {
        if parent.exists() {
            return parent.to_path_buf();
        }
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!("Warning: failed to create registry cache directory: {e}");
        }
        parent.to_path_buf()
    } else {
        PathBuf::from(".")
    }
}

fn registry_index_cache_path(registry_url: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(registry_url.trim().as_bytes());
    let key = format!("{:x}", hasher.finalize());
    get_registry_cache_root()
        .join("registry")
        .join(format!("{key}.json"))
}

fn registry_index_url(registry_url: &str) -> String {
    let url = registry_url.trim().trim_end_matches('/');
    if url.to_ascii_lowercase().ends_with(".json") {
        url.to_string()
    } else {
        format!("{url}/index.json")
    }
}

fn read_registry_index(registry_url: &str, offline: bool) -> Result<JsonValue, String> {
    let url = registry_index_url(registry_url);
    let cache = registry_index_cache_path(registry_url);
    let content = if let Some(path) = url.strip_prefix("file://") {
        fs::read_to_string(registry_path_to_pathbuf(path))
            .map_err(|e| format!("failed to read registry index {url}: {e}"))?
    } else if url.starts_with("http://") || url.starts_with("https://") {
        if offline {
            return fs::read_to_string(&cache)
                .map_err(|_| format!("offline mode: registry index is not cached for {url}"))
                .and_then(|content| {
                    serde_json::from_str(&content)
                        .map_err(|e| format!("invalid cached registry index from {url}: {e}"))
                });
        }
        match ureq::get(&url)
            .set("User-Agent", "dcr-registry-client")
            .call()
        {
            Ok(response) => response
                .into_string()
                .map_err(|e| format!("failed to read registry response {url}: {e}"))?,
            Err(ureq::Error::Status(code, _response)) if cache.is_file() => {
                fs::read_to_string(&cache).map_err(|e| {
                    format!(
                        "registry HTTP request for {url} returned status {code}, and cached index could not be read: {e}"
                    )
                })?
            }
            Err(ureq::Error::Status(code, _response)) => {
                return Err(format!(
                    "registry HTTP request for {url} returned status {code}"
                ));
            }
            Err(_error) if cache.is_file() => fs::read_to_string(&cache).map_err(|e| {
                format!(
                    "registry network request for {url} failed, and cached index could not be read: {e}"
                )
            })?,
            Err(error) => {
                return Err(format!(
                    "registry network request for {url} failed: {error}"
                ));
            }
        }
    } else {
        return Err(format!("unsupported registry URL `{registry_url}`"));
    };

    let index: JsonValue = serde_json::from_str(&content)
        .map_err(|e| format!("invalid registry index from {url}: {e}"))?;
    if !url.starts_with("file://") {
        if let Some(parent) = cache.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create registry cache: {e}"))?;
        }
        fs::write(&cache, content)
            .map_err(|e| format!("failed to cache registry index {}: {e}", cache.display()))?;
    }
    Ok(index)
}

/// Extracts the package root path from registry info. If the path points to a dcr.toml manifest, returns its parent directory.
pub fn package_root_from_registry_info(pkg_info: &JsonValue) -> Result<PathBuf, String> {
    let raw_path = pkg_info
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Registry package is missing path")?;
    if raw_path.trim().is_empty() {
        return Err("Registry package path is empty".to_string());
    }

    let full_path = registry_path_to_pathbuf(raw_path.trim());

    if full_path.file_name().and_then(|v| v.to_str()) == Some("dcr.toml") {
        return full_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| format!("Invalid registry package path: {}", full_path.display()));
    }

    Ok(full_path)
}

/// Converts a raw registry path string to a PathBuf, handling file:// prefixes, Windows extended paths, and relative paths by joining to cache root.
pub fn registry_path_to_pathbuf(raw: &str) -> PathBuf {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix("file://") {
        if rest.len() >= 3 && rest.as_bytes()[0] == b'/' && rest.as_bytes()[2] == b':' {
            return PathBuf::from(&rest[1..]);
        }
        if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
            return PathBuf::from(rest);
        }
        if rest.starts_with('/') {
            return PathBuf::from(rest);
        }
        return PathBuf::from(format!("/{rest}"));
    }

    let mut s = s.replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("//./") {
        s = rest.to_string();
    }
    if s.len() >= 3 && s.as_bytes()[0] == b'/' && s.as_bytes()[2] == b':' {
        s = s[1..].to_string();
    }

    let path = PathBuf::from(&s);
    if path.is_absolute() || (s.len() >= 2 && s.as_bytes()[1] == b':') || s.starts_with('/') {
        path
    } else {
        get_registry_cache_root().join(path)
    }
}

/// Returns the include directory path for a dependency root, typically under target/include.
pub fn registry_include_dir(dep_root: &Path) -> PathBuf {
    dep_root.join("target").join("include")
}

/// Returns the library directory path for a dependency root, typically under target/lib.
pub fn registry_lib_dir(dep_root: &Path) -> PathBuf {
    dep_root.join("target").join("lib")
}

/// Computes the checkout path without fetching or changing the selected ref.
pub(crate) fn git_cache_path(
    url: &str,
    branch: Option<&str>,
    tag: Option<&str>,
    rev: Option<&str>,
) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(url.as_bytes());
    hasher.update(b"\0");
    hasher.update(branch.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(tag.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(rev.unwrap_or("").as_bytes());
    let key = format!("{:x}", hasher.finalize());
    dcr_config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("git")
        .join(key)
}

/// Fetches a Git dependency while optionally restricting network access and ref selection.
pub(crate) fn fetch_git_dependency_with_options(
    url: &str,
    branch: Option<&str>,
    tag: Option<&str>,
    rev: Option<&str>,
    offline: bool,
    locked_commit: Option<&str>,
) -> Result<PathBuf, String> {
    if !crate::utils::git::is_git_available() {
        return Err("git executable not found in PATH".to_string());
    }
    let root = git_cache_path(url, branch, tag, rev);
    let _cache_lock = GitCacheLock::acquire(&root)?;
    if root.join(".git").is_dir() {
        if !offline {
            let status = Command::new("git")
                .args(["fetch", "--all", "--tags", "--prune"])
                .current_dir(&root)
                .status()
                .map_err(|e| format!("failed to execute git fetch: {e}"))?;
            if !status.success() {
                eprintln!("Warning: git fetch failed for {url}; using the cached checkout");
            }
        }
        return checkout_git_ref(&root, branch, tag, locked_commit.or(rev));
    }
    if offline {
        return Err(format!("offline mode: Git dependency is not cached: {url}"));
    }
    if root.exists() {
        return Err(format!(
            "git cache path is not a repository: {}",
            root.display()
        ));
    }
    if let Some(parent) = root.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("failed to create git cache: {e}"))?;
    }
    let cache_name = root
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("cache");
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary_root = root.with_file_name(format!(
        ".{cache_name}.tmp.{}.{}",
        std::process::id(),
        timestamp
    ));
    let status = Command::new("git")
        .args(["clone", "--", url])
        .arg(&temporary_root)
        .status()
        .map_err(|e| format!("failed to execute git clone: {e}"))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&temporary_root);
        return Err(format!("git clone failed for {url}"));
    }
    if let Err(error) = fs::rename(&temporary_root, &root) {
        let _ = fs::remove_dir_all(&temporary_root);
        return Err(format!(
            "failed to install Git cache for {url} at {}: {error}",
            root.display()
        ));
    }
    checkout_git_ref(&root, branch, tag, rev)
}

/// Returns the exact commit checked out in a cached git dependency.
pub fn git_commit(root: &Path) -> Result<String, String> {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("failed to execute git rev-parse: {e}"))?;
    if !output.status.success() {
        return Err(format!("failed to read git revision at {}", root.display()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn checkout_git_ref(
    root: &Path,
    branch: Option<&str>,
    tag: Option<&str>,
    rev: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(branch) = branch
        && tag.is_none()
        && rev.is_none()
    {
        // A normal `checkout branch` keeps an existing local branch at its
        // old commit. Recreate it from the fetched remote branch so a cached
        // checkout cannot hide newly added files such as dcr.toml.
        let remote = format!("origin/{branch}");
        let status = Command::new("git")
            .args(["checkout", "--force", "-B", branch, &remote])
            .current_dir(root)
            .status()
            .map_err(|e| format!("failed to execute git checkout: {e}"))?;
        if !status.success() {
            return Err(format!("git checkout failed for ref `{branch}`"));
        }
        return Ok(root.to_path_buf());
    }

    if tag.is_none() && rev.is_none() {
        // No ref means the repository's default branch. Refresh the checked
        // out local branch as well, otherwise `git fetch` leaves an old HEAD.
        let branch = Command::new("git")
            .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .current_dir(root)
            .output()
            .map_err(|e| format!("failed to inspect git branch: {e}"))?;
        if branch.status.success() {
            let branch = String::from_utf8_lossy(&branch.stdout).trim().to_string();
            if !branch.is_empty() {
                let remote = format!("origin/{branch}");
                let status = Command::new("git")
                    .args(["checkout", "--force", "-B", &branch, &remote])
                    .current_dir(root)
                    .status()
                    .map_err(|e| format!("failed to execute git checkout: {e}"))?;
                if !status.success() {
                    return Err(format!("git checkout failed for ref `{branch}`"));
                }
            }
        }
        return Ok(root.to_path_buf());
    }

    let selected = rev.or(tag);
    let Some(reference) = selected else {
        return Ok(root.to_path_buf());
    };
    let status = Command::new("git")
        .args(["checkout", "--force", reference])
        .current_dir(root)
        .status()
        .map_err(|e| format!("failed to execute git checkout: {e}"))?;
    if !status.success() {
        return Err(format!("git checkout failed for ref `{reference}`"));
    }
    Ok(root.to_path_buf())
}

/// Looks up `name` in configured registry indexes or the `DCR_INDEX_PATH` override.
///
/// Configured registries are sorted by descending priority. Each registry URL is
/// queried in that order until the package is found; `DCR_INDEX_PATH` replaces
/// the configured indexes with one explicit local index.
///
/// # Parameters
/// - `name`: Package name as in the index.
///
/// # Returns
/// Package JSON object, or an error if config/index is missing or the name is absent.
/// Looks up a registry package while optionally restricting access to local caches.
pub fn resolve_package_from_registry(name: &str) -> Result<JsonValue, String> {
    resolve_package_from_registry_with_options(name, false)
}

pub(crate) fn resolve_package_from_registry_with_options(
    name: &str,
    offline: bool,
) -> Result<JsonValue, String> {
    let config = get_registry_config();
    let mut registries: Vec<_> = config.iter().flat_map(|cfg| &cfg.registry).collect();
    registries.sort_by(|(left_name, left), (right_name, right)| {
        right
            .priority
            .cmp(&left.priority)
            .then_with(|| left_name.cmp(right_name))
    });
    if std::env::var_os("DCR_INDEX_PATH").is_some() {
        let path = get_index_path();
        let data = fs::read(&path)
            .map_err(|e| format!("failed to read registry index {}: {e}", path.display()))?;
        let index = serde_json::from_slice(&data)
            .map_err(|e| format!("invalid registry index {}: {e}", path.display()))?;
        // Preserve the configured registry identity in existing lockfiles.
        let local_url = format!("file://{}", path.display());
        let url = registries
            .first()
            .map_or(local_url.as_str(), |(_, reg)| reg.url.as_str());
        return lookup_package(&index, name, url).ok_or_else(|| {
            format!(
                "Package {name} not found in registry index {}",
                path.display()
            )
        });
    }
    if registries.is_empty() {
        return Err(
            "No registry config found. Configure a registry in config.toml or set DCR_INDEX_PATH"
                .into(),
        );
    }
    let mut errors = Vec::new();

    for (_registry_name, registry) in registries {
        match read_registry_index(&registry.url, offline) {
            Ok(index) => {
                if let Some(pkg) = lookup_package(&index, name, &registry.url) {
                    return Ok(pkg);
                }
            }
            Err(error) => errors.push(error),
        }
    }
    if errors.is_empty() {
        Err(format!("Package {name} not found in configured registries"))
    } else {
        Err(format!(
            "Package {name} not found in configured registries: {}",
            errors.join("; ")
        ))
    }
}

fn lookup_package(index: &JsonValue, name: &str, registry_url: &str) -> Option<JsonValue> {
    let mut pkg = index
        .get("packages")?
        .as_array()?
        .iter()
        .find(|pkg| pkg.get("name").and_then(JsonValue::as_str) == Some(name))?
        .clone();
    pkg.as_object_mut()?
        .entry("registry_url")
        .or_insert_with(|| JsonValue::String(registry_url.to_string()));
    Some(pkg)
}

/// True if the TOML value is a registry-style dependency.
///
/// Strings: not path-like and not git-like. Tables: have version/features/optional/registry
/// and no `git`/`path`/`url` keys.
pub fn is_registry_dep(value: &TomlValue) -> bool {
    if let Some(raw) = value.as_str() {
        let raw = raw.trim();
        return !is_path_like_string(raw) && !is_git_like_string(raw);
    }
    if let Some(table) = value.as_table() {
        if table.contains_key("git") || table.contains_key("path") || table.contains_key("url") {
            return false;
        }
        table.contains_key("version")
            || table.contains_key("features")
            || table.contains_key("optional")
            || table.contains_key("registry")
    } else {
        false
    }
}

/// Extracts the path string from a dependency value if it's a path-like dependency.
pub fn path_from_string_dep(value: &TomlValue) -> Option<&str> {
    let raw = value.as_str()?.trim();
    if let Some(path) = raw.strip_prefix("path:") {
        return Some(path);
    }
    if is_path_like_string(raw) {
        return Some(raw);
    }
    None
}

/// Helper to check if a string represents a local file path.
fn is_path_like_string(raw: &str) -> bool {
    raw.starts_with("path:")
        || raw.starts_with("./")
        || raw.starts_with("../")
        || raw.starts_with('/')
        || raw.starts_with("~/")
        || raw.contains('\\')
}

/// Helper to check if a string represents a git or remote dependency.
fn is_git_like_string(raw: &str) -> bool {
    raw.starts_with("git:")
        || raw.starts_with("github:")
        || raw.starts_with("gitlab:")
        || raw.starts_with("http://")
        || raw.starts_with("https://")
        || raw.starts_with("git@")
}

#[cfg(test)]
mod tests {
    use super::*;
    use toml::map::Map;

    #[test]
    fn registry_dep_detection_excludes_local_and_git_strings() {
        assert!(is_registry_dep(&TomlValue::String("1.2.3".to_string())));
        assert!(!is_registry_dep(&TomlValue::String(
            "path:./libs/mylib".to_string()
        )));
        assert!(!is_registry_dep(&TomlValue::String(
            "./libs/mylib".to_string()
        )));
        assert!(!is_registry_dep(&TomlValue::String(
            "git:https://example.com/repo.git".to_string()
        )));
    }

    #[test]
    fn registry_dep_detection_excludes_source_tables() {
        let mut path_table = Map::new();
        path_table.insert(
            "path".to_string(),
            TomlValue::String("./libs/mylib".to_string()),
        );
        assert!(!is_registry_dep(&TomlValue::Table(path_table)));

        let mut registry_table = Map::new();
        registry_table.insert("features".to_string(), TomlValue::Array(Vec::new()));
        assert!(is_registry_dep(&TomlValue::Table(registry_table)));
    }

    #[test]
    fn registry_package_root_accepts_package_dir_or_manifest_path() {
        let root = std::env::temp_dir().join(format!("dcr_reg_pkg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root_str = root.to_string_lossy().replace('\\', "/");

        let pkg = serde_json::json!({ "path": root_str });
        assert_eq!(
            package_root_from_registry_info(&pkg)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/"),
            root_str
        );

        let manifest = format!("{root_str}/dcr.toml");
        let pkg = serde_json::json!({ "path": manifest });
        assert_eq!(
            package_root_from_registry_info(&pkg)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/"),
            root_str
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn registry_path_strips_windows_extended_prefix() {
        let p = registry_path_to_pathbuf("//?/D:/cache/mylib");
        let s = p.to_string_lossy().replace('\\', "/");
        assert_eq!(s, "D:/cache/mylib");

        let p2 = registry_path_to_pathbuf("/D:/cache/mylib");
        let s2 = p2.to_string_lossy().replace('\\', "/");
        assert_eq!(s2, "D:/cache/mylib");

        let p3 = registry_path_to_pathbuf("file:///D:/cache/mylib");
        let s3 = p3.to_string_lossy().replace('\\', "/");
        assert_eq!(s3, "D:/cache/mylib");
    }

    #[test]
    fn registry_index_url_accepts_directory_and_json_urls() {
        assert_eq!(
            registry_index_url("https://registry.example.test"),
            "https://registry.example.test/index.json"
        );
        assert_eq!(
            registry_index_url("https://registry.example.test/index.json"),
            "https://registry.example.test/index.json"
        );
    }

    #[test]
    fn git_cache_lock_is_removed_after_release() {
        let root = std::env::temp_dir().join(format!(
            "dcr_git_lock_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let lock_path = root.parent().unwrap().join(format!(
            ".{}.lock",
            root.file_name().unwrap().to_string_lossy()
        ));
        let lock = GitCacheLock::acquire(&root).unwrap();
        assert!(lock_path.is_file());
        drop(lock);
        assert!(!lock_path.exists());
    }

    #[test]
    fn file_registry_index_is_loaded_from_configured_url() {
        let root = std::env::temp_dir().join(format!(
            "dcr_registry_url_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let index = root.join("index.json");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            &index,
            r#"{"packages":[{"name":"from-file","version":"1.0.0","path":"/tmp/from-file"}]}"#,
        )
        .unwrap();
        let value = read_registry_index(&format!("file://{}", index.display()), false).unwrap();
        assert_eq!(value["packages"][0]["name"].as_str(), Some("from-file"));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn invalid_file_registry_index_reports_json_error() {
        let root = std::env::temp_dir().join(format!(
            "dcr_registry_invalid_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let index = root.join("index.json");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&index, "{invalid json").unwrap();

        let error = read_registry_index(&format!("file://{}", index.display()), false).unwrap_err();
        assert!(error.starts_with("invalid registry index from file://"));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn http_registry_status_error_is_reported_separately() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // Read the request before closing the socket. Windows may reset a
            // connection when the peer closes while its request is unread.
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request);
            stream
                .write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            stream.flush().unwrap();
        });

        let error = read_registry_index(&format!("http://{address}"), false).unwrap_err();
        assert_eq!(
            error,
            format!("registry HTTP request for http://{address}/index.json returned status 503")
        );
        server.join().unwrap();
    }
}
