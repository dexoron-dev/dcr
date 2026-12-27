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

use crate::core::build::{builder::BuildContext, common};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Computes a build fingerprint by hashing context fields and file metadata (SHA-256).
///
/// Includes `dcr.toml` content and `dcr.lock` when present, plus path/size/mtime
/// for each source, header, external tracked header, and library file.
///
/// # Parameters
/// - `ctx`: Build context (profile, tools, flags, dirs, …).
/// - `toml_text`: Raw contents of `dcr.toml`.
/// - `lock_path`: Path to `dcr.lock` for this project.
/// - `sources` / `headers` / `external_headers` / `lib_files`: Inputs whose metadata enters the hash.
///
/// # Returns
/// Hex-encoded fingerprint, or an error if a listed project source/header cannot be read.
pub(crate) fn compute_build_fingerprint(
    ctx: &BuildContext,
    toml_text: &str,
    lock_path: &Path,
    sources: &[String],
    headers: &Headers,
    external_headers: &[PathBuf],
    lib_files: &[PathBuf],
) -> Result<String, String> {
    let mut hasher = Sha256::new();
    // Invalidate outputs cached before link inputs and v0.10.2 build options participated.
    hasher.update(b"dcr-build-v4\0");
    hasher.update(ctx.profile.as_bytes());
    hasher.update(ctx.project_name.as_bytes());
    hasher.update(ctx.compiler.as_bytes());
    hasher.update(ctx.language.as_bytes());
    hasher.update(ctx.standard.as_bytes());
    hasher.update(ctx.cxx_standard.as_bytes());
    hasher.update(ctx.kind.as_bytes());
    hasher.update([u8::from(ctx.pipe), u8::from(ctx.unity)]);
    hasher.update(ctx.unity_batch_size.to_le_bytes());
    if let Some(v) = ctx.compiler_cache {
        hasher.update(b"cache:");
        hasher.update(v.as_bytes());
    }
    if let Some(v) = ctx.pch {
        hasher.update(b"pch:");
        hasher.update(v.as_bytes());
    }
    if let Some(v) = ctx.target_dir {
        hasher.update(v.as_bytes());
    }
    if let Some(v) = ctx.platform {
        hasher.update(v.as_bytes());
    }
    if let Some(v) = ctx.linker {
        hasher.update(v.as_bytes());
    }
    if let Some(v) = ctx.archiver {
        hasher.update(v.as_bytes());
    }
    for value in ctx.include_dirs {
        hasher.update(value.as_bytes());
    }
    for value in ctx.lib_dirs {
        hasher.update(value.as_bytes());
    }
    for value in ctx.libs {
        hasher.update(value.as_bytes());
    }
    for value in ctx.cflags {
        hasher.update(value.as_bytes());
    }
    for value in ctx.ldflags {
        hasher.update(value.as_bytes());
    }
    // Include project metadata from dcr.toml in the fingerprint
    hasher.update(toml_text.as_bytes());
    if let Ok(lock) = fs::read_to_string(lock_path) {
        hasher.update(lock.as_bytes());
    }
    // Include source, header, external tracked header, and library files in the fingerprint
    for source in sources {
        let path = Path::new(source);
        update_hasher_with_file(&mut hasher, path)?;
    }
    for (header, relative) in headers {
        hasher.update(relative.as_os_str().as_encoded_bytes());
        update_hasher_with_file(&mut hasher, header)?;
    }
    for ext_header in external_headers {
        hasher.update(b"ext\0");
        if update_hasher_with_file(&mut hasher, ext_header).is_err() {
            hasher.update(ext_header.as_os_str().as_encoded_bytes());
            hasher.update(b"\0missing\0");
        }
    }
    for lib in lib_files {
        update_hasher_with_file(&mut hasher, lib)?;
    }
    Ok(to_hex(&hasher.finalize()))
}

/// Reads the persisted list of external headers tracked for incremental skipping.
/// Returns `None` if no tracking file exists yet.
pub(crate) fn read_external_headers(
    profile: &str,
    target_dir: Option<&str>,
    project_name: &str,
) -> Option<Vec<PathBuf>> {
    let path = external_headers_path(profile, target_dir, project_name);
    let content = fs::read_to_string(path).ok()?;
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed));
        }
    }
    Some(out)
}

/// Persists the list of external headers discovered from compiler `.d` files.
pub(crate) fn write_external_headers(
    profile: &str,
    target_dir: Option<&str>,
    project_name: &str,
    headers: &[PathBuf],
) -> Result<(), String> {
    let path = external_headers_path(profile, target_dir, project_name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("Failed to create cache dir: {err}"))?;
    }
    let mut content = String::new();
    for h in headers {
        content.push_str(&h.to_string_lossy());
        content.push('\n');
    }
    if fs::read_to_string(&path).ok().as_deref() == Some(content.as_str()) {
        return Ok(());
    }
    fs::write(path, content).map_err(|err| format!("Failed to write ext-headers cache: {err}"))
}

/// Removes any persisted external-header tracking file so subsequent builds do
/// not falsely skip when `.d` depfile data was unavailable.
pub(crate) fn remove_external_headers(profile: &str, target_dir: Option<&str>, project_name: &str) {
    let path = external_headers_path(profile, target_dir, project_name);
    let _ = fs::remove_file(path);
}

fn external_headers_path(profile: &str, target_dir: Option<&str>, project_name: &str) -> PathBuf {
    let file = format!(".dcr-ext-headers-{project_name}");
    match target_dir {
        Some(dir) => Path::new(dir).join(file),
        None => Path::new("./target").join(profile).join(file),
    }
}

/// Whether the build can be skipped: main artifact exists and cache hash matches.
///
/// # Parameters
/// - `ctx`: Used to locate the output artifact and `.dcr-build.hash`.
/// - `fingerprint`: Fresh hash from [`compute_build_fingerprint`].
///
/// # Returns
/// `true` only when both the artifact and matching cache file are present.
pub(crate) fn should_skip_build(ctx: &BuildContext, fingerprint: &str) -> bool {
    let output = build_output_path(ctx);
    if !Path::new(&output).is_file() {
        return false;
    }
    let cache_path = build_cache_path(ctx.profile, ctx.target_dir, ctx.project_name);
    let cached = fs::read_to_string(cache_path).unwrap_or_default();
    cached.trim() == fingerprint
}

/// Persists the build fingerprint to the cache file on disk.
pub(crate) fn write_build_fingerprint(ctx: &BuildContext, fingerprint: &str) -> Result<(), String> {
    let cache_path = build_cache_path(ctx.profile, ctx.target_dir, ctx.project_name);
    if let Some(parent) = cache_path.parent()
        && !parent.is_dir()
    {
        fs::create_dir_all(parent).map_err(|err| format!("Failed to create cache dir: {err}"))?;
    }
    fs::write(cache_path, format!("{fingerprint}\n"))
        .map_err(|err| format!("Failed to write cache: {err}"))
}

/// Returns the path to the build cache hash file based on profile, target directory, and package name.
/// Including `project_name` prevents workspace members sharing a `target/` directory from overwriting each other's fingerprint.
fn build_cache_path(profile: &str, target_dir: Option<&str>, project_name: &str) -> PathBuf {
    let file = format!(".dcr-build-{project_name}.hash");
    match target_dir {
        Some(dir) => Path::new(dir).join(file),
        None => Path::new("./target").join(profile).join(file),
    }
}

/// Resolves the output path for the build artifact using the provided context.
pub fn build_output_path(ctx: &BuildContext) -> String {
    crate::core::build::builder::artifact::output_path(ctx)
}

/// Source file mapped to its path under target/include.
pub(crate) type Headers = std::collections::BTreeMap<PathBuf, PathBuf>;

/// Collects header files from source roots and include directories, filtering out excluded paths.
pub(crate) fn collect_header_files(
    ctx: &BuildContext,
    project_root: &Path,
) -> Result<Headers, String> {
    let mut headers = Headers::new();
    let abs_root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let generated_include = abs_root.join("target/include");

    // Canonicalize each unique root at most once while preserving precedence
    // (later explicit include roots override enclosing source roots for library header packaging).
    let mut seen_raw: std::collections::HashMap<PathBuf, PathBuf> =
        std::collections::HashMap::with_capacity(ctx.source_roots.len() + ctx.include_dirs.len());
    let mut canonical_roots: Vec<PathBuf> =
        Vec::with_capacity(ctx.source_roots.len().max(1) + ctx.include_dirs.len());
    let mut canon_cached = |p: &Path| -> PathBuf {
        if let Some(existing) = seen_raw.get(p) {
            return existing.clone();
        }
        let c = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        seen_raw.insert(p.to_path_buf(), c.clone());
        c
    };
    if ctx.source_roots.is_empty() {
        let src = abs_root.join("src");
        let c = canon_cached(&src);
        if !c.starts_with(&generated_include) {
            canonical_roots.push(c);
        }
    } else {
        for root in ctx.source_roots {
            let c = canon_cached(root);
            if !c.starts_with(&generated_include) {
                canonical_roots.push(c);
            }
        }
    }
    for dir in ctx.include_dirs {
        let p = Path::new(dir);
        let c = canon_cached(p);
        if c.starts_with(&abs_root) && !c.starts_with(&generated_include) {
            canonical_roots.push(c);
        }
    }

    let is_library =
        ctx.package_type == Some("lib") || matches!(ctx.kind, "staticlib" | "sharedlib");
    let mut roots: Vec<PathBuf> = Vec::with_capacity(canonical_roots.len());
    if is_library {
        // Keep only the LAST occurrence of exact duplicate roots so explicit include
        // roots still take precedence over enclosing source roots without walking twice.
        for (idx, root) in canonical_roots.iter().enumerate() {
            if !canonical_roots[idx + 1..].iter().any(|later| later == root) {
                roots.push(root.clone());
            }
        }
    } else {
        // For non-library builds, relative header paths are only hashed for the
        // fingerprint; skip any root already enclosed by a broader directory root.
        canonical_roots.sort();
        canonical_roots.dedup();
        for root in canonical_roots {
            if !roots
                .iter()
                .any(|parent| parent.is_dir() && root.starts_with(parent))
            {
                roots.push(root);
            }
        }
    }

    let filter = common::PathFilter::new(ctx.exclude_dirs, ctx.include_paths);
    for root in roots {
        if root.is_file() && is_header_file(&root) {
            if !filter.is_excluded(&root) {
                headers.insert(root.clone(), PathBuf::from(root.file_name().unwrap()));
            }
        } else if root.is_dir() {
            collect_header_files_rec(&root, &root, &generated_include, &mut headers, &filter)?;
        }
    }
    Ok(headers)
}

/// Recursively scans a directory to collect header files, respecting exclusion rules.
fn collect_header_files_rec(
    root: &Path,
    dir: &Path,
    generated_include: &Path,
    out: &mut Headers,
    filter: &common::PathFilter,
) -> Result<(), String> {
    if filter.can_skip_dir(dir) {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(|err| format!("read_dir error: {err}"))? {
        let entry = entry.map_err(|err| format!("read_dir error: {err}"))?;
        let path = entry.path();
        // A broad root such as "." also contains the previous package output.
        if path == generated_include {
            continue;
        }
        let ft = entry.file_type().ok();
        let is_dir = ft
            .as_ref()
            .map(|t| t.is_dir())
            .unwrap_or_else(|| path.is_dir());
        let is_symlink = ft.as_ref().is_some_and(|t| t.is_symlink());
        if is_dir || (is_symlink && path.is_dir()) {
            if filter.can_skip_dir(&path) {
                continue;
            }
            collect_header_files_rec(root, &path, generated_include, out, filter)?;
            continue;
        }
        let is_file = ft
            .as_ref()
            .map(|t| t.is_file())
            .unwrap_or_else(|| path.is_file());
        if !(is_file || (is_symlink && path.is_file())) {
            continue;
        }
        if !is_header_file(&path) {
            continue;
        }
        if filter.is_excluded(&path) {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|err| err.to_string())?
            .to_path_buf();
        out.insert(path, relative);
    }
    Ok(())
}

/// Checks if the given path has a header file extension.
fn is_header_file(path: &Path) -> bool {
    let ext = path.extension().and_then(|v| v.to_str()).unwrap_or("");
    matches!(ext, "h" | "hpp" | "hh" | "hxx" | "inc")
}

/// Collects library files from lib directories using platform-specific candidates.
pub(crate) fn collect_lib_files(ctx: &BuildContext) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = ctx
        .ldflags
        .iter()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
        .collect();
    for dir in ctx.lib_dirs {
        let dir_path = Path::new(dir);
        for lib in ctx.libs {
            for candidate in lib_candidates(lib) {
                let path = dir_path.join(candidate);
                if path.is_file() {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// Candidate library filenames for the **host** OS (`cfg!(target_os = …)`).
fn lib_candidates(name: &str) -> Vec<String> {
    if cfg!(target_os = "windows") {
        return vec![format!("{name}.lib")];
    }
    if cfg!(target_os = "macos") {
        return vec![
            format!("lib{name}.a"),
            format!("lib{name}.dylib"),
            format!("lib{name}.so"),
        ];
    }
    vec![
        format!("lib{name}.a"),
        format!("lib{name}.so"),
        format!("lib{name}.so.0"),
    ]
}

/// Updates the hasher with the file's path, size, and last modification time.
fn update_hasher_with_file(hasher: &mut Sha256, path: &Path) -> Result<(), String> {
    hasher.update(path.to_string_lossy().as_bytes());
    let meta = fs::metadata(path).map_err(|err| format!("source read error: {err}"))?;
    hasher.update(meta.len().to_le_bytes());
    if let Ok(modified) = meta.modified()
        && let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        hasher.update(duration.as_nanos().to_le_bytes());
    }
    Ok(())
}

/// Converts a byte slice containing the SHA256 hash to a hexadecimal string.
fn to_hex(bytes: &[u8]) -> String {
    crate::utils::fs::to_hex(bytes)
}
