//! Obtain usage requirements from a real consumer, including aliases and
//! transitive dependencies that have no standalone File API target.
use super::{Config, ResolveOptions, ResolvedDeps};
use crate::utils::build::{get_language_with_profile_or_default, primary_language};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::UNIX_EPOCH,
};

#[derive(Serialize, Deserialize)]
struct CachedUsage {
    index_file: String,
    index_mtime_nanos: u128,
    reply_dir_mtime_nanos: u128,
    build_targets: Vec<String>,
    include_dirs: Vec<String>,
    cflags: Vec<String>,
    ldflags: Vec<String>,
    #[serde(default)]
    build_ninja_mtime_nanos: u128,
    #[serde(default)]
    source_tree_digest: Option<String>,
    #[serde(default)]
    output_artifacts: Vec<(String, u64, u128)>,
}

impl CachedUsage {
    fn to_resolved_deps(&self) -> ResolvedDeps {
        ResolvedDeps {
            include_dirs: self.include_dirs.clone(),
            cflags: self.cflags.clone(),
            ldflags: self.ldflags.clone(),
            has_cmake: true,
            ..Default::default()
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    generator: Option<String>,
    toolchain: Option<PathBuf>,
    build_type: Option<String>,
    #[serde(default)]
    options: BTreeMap<String, toml::Value>,
}

pub(crate) struct Project {
    source: PathBuf,
    target: String,
    settings: Settings,
    pub metadata: String,
}

impl Project {
    pub fn parse(source: PathBuf, value: &toml::Value) -> Result<Self, String> {
        if !source.join("CMakeLists.txt").is_file() {
            return Err(format!("missing CMakeLists.txt in {}", source.display()));
        }
        let target = value
            .get("target")
            .and_then(|v| v.as_str())
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_+.-:".contains(&b))
            })
            .ok_or("expected a CMake target name")?
            .to_owned();
        let settings: Settings = value
            .get("cmake")
            .cloned()
            .map(|v| v.try_into())
            .transpose()
            .map_err(|e| format!("invalid cmake settings: {e}"))?
            .unwrap_or_default();
        for (key, v) in &settings.options {
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                || !matches!(
                    v,
                    toml::Value::String(_) | toml::Value::Boolean(_) | toml::Value::Integer(_)
                )
                || matches!(
                    key.as_str(),
                    "CMAKE_BUILD_TYPE"
                        | "CMAKE_TOOLCHAIN_FILE"
                        | "FETCHCONTENT_FULLY_DISCONNECTED"
                        | "DCR_SOURCE"
                        | "DCR_TARGET"
                )
            {
                return Err(format!("invalid or reserved cmake option {key}"));
            }
        }
        let metadata = format!("cmake:{target}:{:x}", Sha256::digest(value.to_string()));
        Ok(Self {
            source,
            target,
            settings,
            metadata,
        })
    }

    pub fn resolve(
        &self,
        config: &Config,
        root: &Path,
        profile: &str,
        triple: Option<&str>,
        mode: ResolveOptions,
        build: bool,
    ) -> Result<ResolvedDeps, String> {
        let settings = &self.settings;
        let kind = settings
            .build_type
            .as_deref()
            .unwrap_or(if profile == "release" {
                "Release"
            } else {
                "Debug"
            });
        let language = get_language_with_profile_or_default(config, profile);
        let cpp = primary_language(&language) == "cxx";
        let compiler =
            crate::core::build::resolve::project_compiler(config, &language, profile, triple);
        let msvc = crate::core::build::builder::builder_for(&compiler).id() == "msvc";
        let env_generator = std::env::var("CMAKE_GENERATOR").ok();
        let generator = settings
            .generator
            .as_deref()
            .or(env_generator.as_deref())
            .or_else(|| {
                if !cfg!(windows) {
                    return None;
                }
                if Command::new("ninja")
                    .arg("--version")
                    .output()
                    .is_ok_and(|o| o.status.success())
                {
                    Some("Ninja")
                } else if msvc {
                    Some("NMake Makefiles")
                } else {
                    Some("MinGW Makefiles")
                }
            });
        let visual = generator.is_some_and(|g| g.starts_with("Visual Studio"));
        if cfg!(windows)
            && settings.toolchain.is_none()
            && ((visual && !msvc && !compiler.is_empty())
                || (msvc && generator == Some("MinGW Makefiles")))
        {
            return Err(format!(
                "CMake generator {generator:?} is incompatible with {compiler}. Use Ninja or select a matching compiler"
            ));
        }
        let (lang, ext) = if cpp { ("CXX", "cpp") } else { ("C", "c") };
        let key = format!(
            "{:x}",
            Sha256::digest(format!(
                "{}:{}:{kind}:{lang}:{triple:?}:{compiler}:{generator:?}",
                self.source.display(),
                self.metadata
            ))
        );
        let root = crate::utils::fs::canonicalize_path(root);
        let dir = root.join("target/cmake").join(&key[..20]);
        let out = dir.join("build");
        let api = out.join(".cmake/api/v1");
        let mut cmd = Command::new("cmake");
        cmd.arg("-S")
            .arg(&dir)
            .arg("-B")
            .arg(&out)
            .arg(format!("-DDCR_SOURCE:PATH={}", self.source.display()))
            .arg(format!("-DDCR_TARGET={}", self.target))
            .arg(format!("-DCMAKE_BUILD_TYPE={kind}"))
            .arg(format!(
                "-DFETCHCONTENT_FULLY_DISCONNECTED={}",
                if mode.offline || mode.frozen {
                    "ON"
                } else {
                    "OFF"
                }
            ));
        if cfg!(windows) && settings.toolchain.is_none() {
            if !visual && !compiler.is_empty() {
                cmd.arg(format!("-DCMAKE_{lang}_COMPILER={compiler}"));
            }
            if msvc {
                // cl defaults to /MT unless the application explicitly selects another CRT.
                cmd.arg("-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded");
            }
        }
        if let Some(generator) = generator {
            cmd.arg("-G").arg(generator);
        }
        if let Some(path) = &settings.toolchain {
            cmd.arg(format!(
                "-DCMAKE_TOOLCHAIN_FILE={}",
                root.join(path).display()
            ));
        }
        for (key, v) in &settings.options {
            let val = match v {
                toml::Value::Boolean(true) => "ON".into(),
                toml::Value::Boolean(false) => "OFF".into(),
                toml::Value::String(s) => s.clone(),
                _ => v.to_string(),
            };
            cmd.arg(format!("-D{key}={val}"));
        }
        let reply = api.join("reply");
        let usage_cache_path = dir.join("usage-cache.json");
        // A Ninja graph with CMake regeneration enabled already tracks the
        // project's configure inputs. Never skip Ninja: it owns source, header,
        // generated-file and custom-command dependencies.
        let ninja = generator == Some("Ninja")
            && !settings.options.contains_key("CMAKE_MAKE_PROGRAM")
            && settings.toolchain.is_none();
        let stamp = dir.join("configured");
        let signature = configure_signature(&cmd);
        let cache_mtime = file_mtime_nanos(&out.join("CMakeCache.txt"));
        let expected_stamp = cache_mtime.map(|m| format!("{signature}:{m}"));
        let reuse = build
            && !mode.force_configure
            && ninja
            && out.join("build.ninja").is_file()
            && api.join("query/codemodel-v2").is_file()
            && expected_stamp
                .as_deref()
                .is_some_and(|exp| fs::read_to_string(&stamp).ok().as_deref() == Some(exp));

        if !reuse {
            fs::create_dir_all(api.join("query")).map_err(io)?;
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dir.join(".lock"))
            .map_err(io)?;
        lock.lock().map_err(io)?;

        if !reuse {
            write_changed(&api.join("query/codemodel-v2"), "")?;
            write_changed(
                &dir.join(format!("probe.{ext}")),
                "int main(void) { return 0; }\n",
            )?;
            write_changed(
                &dir.join("CMakeLists.txt"),
                &format!(
                    r#"cmake_minimum_required(VERSION 3.15)
project(dcr_consumer LANGUAGES {lang})
add_subdirectory("${{DCR_SOURCE}}" dependency EXCLUDE_FROM_ALL)
if(NOT TARGET "${{DCR_TARGET}}")
  message(FATAL_ERROR "Unknown CMake target: ${{DCR_TARGET}}")
endif()
add_executable(dcr_probe probe.{ext})
target_link_libraries(dcr_probe PRIVATE "${{DCR_TARGET}}")
"#
                ),
            )?;
            if ninja {
                write_changed(&stamp, "")?;
            }
            run(&mut cmd)?;
            if ninja
                && reusable_cache(&out)
                && let Some(m) = file_mtime_nanos(&out.join("CMakeCache.txt"))
            {
                write_changed(&stamp, &format!("{signature}:{m}"))?;
            }
        }

        if build {
            if reuse {
                let cached = read_cached_usage(&usage_cache_path, &reply);
                if let Some(ref c) = cached
                    && can_skip_ninja_build(&self.source, &out, c)
                {
                    return Ok(c.to_resolved_deps());
                }
                let initial_targets = match &cached {
                    Some(c) => c.build_targets.clone(),
                    None => match read_usage_and_targets(&out, &reply, kind) {
                        Ok(mut fresh) => {
                            run_ninja_targets(&out, &fresh.build_targets)?;
                            populate_skip_metadata(&mut fresh, &self.source, &out);
                            write_cached_usage(&usage_cache_path, &fresh);
                            return Ok(fresh.to_resolved_deps());
                        }
                        Err(_) => {
                            // Reply was removed independently: restore via normal configure.
                            write_changed(&stamp, "")?;
                            run(&mut cmd)?;
                            if reusable_cache(&out)
                                && let Some(m) = file_mtime_nanos(&out.join("CMakeCache.txt"))
                            {
                                write_changed(&stamp, &format!("{signature}:{m}"))?;
                            }
                            let mut fresh = read_usage_and_targets(&out, &reply, kind)?;
                            run_ninja_targets(&out, &fresh.build_targets)?;
                            populate_skip_metadata(&mut fresh, &self.source, &out);
                            write_cached_usage(&usage_cache_path, &fresh);
                            return Ok(fresh.to_resolved_deps());
                        }
                    },
                };
                run_ninja_targets(&out, &initial_targets)?;
                // If Ninja did not regenerate CMake, the File API reply index is
                // unchanged and we can return the cached usage without reparsing JSON.
                if let Some(mut c) = cached
                    && reply_index_matches(
                        &reply,
                        &c.index_file,
                        c.index_mtime_nanos,
                        c.reply_dir_mtime_nanos,
                    )
                {
                    populate_skip_metadata(&mut c, &self.source, &out);
                    write_cached_usage(&usage_cache_path, &c);
                    return Ok(c.to_resolved_deps());
                }
                if let Ok(mut fresh) = read_usage_and_targets(&out, &reply, kind) {
                    if fresh.build_targets != initial_targets && !fresh.build_targets.is_empty() {
                        run_ninja_targets(&out, &fresh.build_targets)?;
                    }
                    populate_skip_metadata(&mut fresh, &self.source, &out);
                    write_cached_usage(&usage_cache_path, &fresh);
                    return Ok(fresh.to_resolved_deps());
                }
                // Regeneration removed reply unexpectedly: restore via normal configure.
                write_changed(&stamp, "")?;
                run(&mut cmd)?;
                if reusable_cache(&out)
                    && let Some(m) = file_mtime_nanos(&out.join("CMakeCache.txt"))
                {
                    write_changed(&stamp, &format!("{signature}:{m}"))?;
                }
            }

            let mut fresh = read_usage_and_targets(&out, &reply, kind)?;
            if ninja {
                if !fresh.build_targets.is_empty() {
                    run_ninja_targets(&out, &fresh.build_targets)?;
                }
                populate_skip_metadata(&mut fresh, &self.source, &out);
                write_cached_usage(&usage_cache_path, &fresh);
            } else {
                write_cached_usage(&usage_cache_path, &fresh);
                if !fresh.build_targets.is_empty() {
                    let mut build_cmd = Command::new("cmake");
                    build_cmd
                        .arg("--build")
                        .arg(&out)
                        .args(["--config", kind, "--target"]);
                    build_cmd.args(&fresh.build_targets);
                    run(&mut build_cmd)?;
                }
            }
            return Ok(fresh.to_resolved_deps());
        }
        let fresh = read_usage_and_targets(&out, &reply, kind)?;
        write_cached_usage(&usage_cache_path, &fresh);
        Ok(fresh.to_resolved_deps())
    }
}

fn run_ninja_targets(out: &Path, targets: &[String]) -> Result<(), String> {
    let mut backend = Command::new("ninja");
    backend.arg("-C").arg(out);
    if let Some(jobs) = std::env::var_os("CMAKE_BUILD_PARALLEL_LEVEL").filter(|s| !s.is_empty()) {
        backend.arg("-j").arg(jobs);
    }
    if targets.is_empty() {
        // Header-only target: still check build.ninja so CMakeLists.txt edits regenerate.
        backend.arg("build.ninja");
    } else {
        backend.args(targets);
    }
    run(&mut backend)
}

fn file_mtime_nanos(path: &Path) -> Option<u128> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

fn latest_reply_index(reply: &Path) -> Result<(PathBuf, String, u128), String> {
    let path = fs::read_dir(reply)
        .map_err(io)?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("index-"))
        .map(|e| e.path())
        .max()
        .ok_or("missing CMake File API index")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid CMake File API index name")?
        .to_owned();
    let mtime = file_mtime_nanos(&path).unwrap_or(0);
    Ok((path, name, mtime))
}

fn reply_index_matches(
    reply: &Path,
    expected_name: &str,
    expected_mtime: u128,
    expected_dir_mtime: u128,
) -> bool {
    file_mtime_nanos(&reply.join(expected_name)) == Some(expected_mtime)
        && file_mtime_nanos(reply) == Some(expected_dir_mtime)
}

fn read_cached_usage(cache_path: &Path, reply: &Path) -> Option<CachedUsage> {
    let bytes = fs::read(cache_path).ok()?;
    let cached: CachedUsage = serde_json::from_slice(&bytes).ok()?;
    if reply_index_matches(
        reply,
        &cached.index_file,
        cached.index_mtime_nanos,
        cached.reply_dir_mtime_nanos,
    ) {
        Some(cached)
    } else {
        None
    }
}

fn write_cached_usage(cache_path: &Path, cached: &CachedUsage) {
    if let Ok(bytes) = serde_json::to_vec(cached) {
        let _ = fs::write(cache_path, bytes);
    }
}

const MAX_FAST_SKIP_ENTRIES: usize = 512;

fn file_len_and_mtime(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((meta.len(), mtime))
}

/// Computes a deterministic metadata digest of the CMake dependency's source
/// tree (up to `MAX_FAST_SKIP_ENTRIES` files/dirs). Returns `None` if the tree
/// is larger, contains symlinks, or cannot be read — forcing a normal Ninja run.
fn source_tree_digest(source: &Path) -> Option<String> {
    let mut entries: Vec<(PathBuf, bool, u64, u128)> = Vec::new();
    collect_source_tree_entries(source, source, &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hash = Sha256::new();
    for (rel, is_dir, len, mtime) in entries {
        hash.update([u8::from(is_dir)]);
        hash.update(rel.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(len.to_le_bytes());
        hash.update(mtime.to_le_bytes());
    }
    Some(format!("{:x}", hash.finalize()))
}

fn collect_source_tree_entries(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(PathBuf, bool, u64, u128)>,
) -> Option<()> {
    if out.len() >= MAX_FAST_SKIP_ENTRIES {
        return None;
    }
    let dir_meta = fs::symlink_metadata(dir).ok()?;
    if dir_meta.file_type().is_symlink() {
        return None;
    }
    let dir_mtime = dir_meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let rel_dir = dir.strip_prefix(root).unwrap_or(dir).to_path_buf();
    out.push((rel_dir, true, 0, dir_mtime));

    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        if matches!(name.to_str(), Some(".git" | "target" | ".dcr" | ".cache")) {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        if meta.is_dir() {
            collect_source_tree_entries(root, &path, out)?;
        } else if meta.is_file() {
            if out.len() >= MAX_FAST_SKIP_ENTRIES {
                return None;
            }
            let mtime = meta
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_nanos();
            let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            out.push((rel, false, meta.len(), mtime));
        }
    }
    Some(())
}

fn collect_output_artifacts(out: &Path, ldflags: &[String]) -> Vec<(String, u64, u128)> {
    let mut artifacts = Vec::new();
    for flag in ldflags {
        if flag.starts_with('-') {
            continue;
        }
        let path = Path::new(flag);
        if path.starts_with(out)
            && let Some((len, mtime)) = file_len_and_mtime(path)
        {
            artifacts.push((flag.clone(), len, mtime));
        }
    }
    artifacts
}

fn populate_skip_metadata(cached: &mut CachedUsage, source: &Path, out: &Path) {
    cached.build_ninja_mtime_nanos = file_mtime_nanos(&out.join("build.ninja")).unwrap_or(0);
    cached.source_tree_digest = source_tree_digest(source);
    cached.output_artifacts = collect_output_artifacts(out, &cached.ldflags);
}

/// Returns `true` only when every input in the CMake source tree, `build.ninja`,
/// and every built output library is provably unchanged since the last Ninja run.
fn can_skip_ninja_build(source: &Path, out: &Path, cached: &CachedUsage) -> bool {
    if cached.build_ninja_mtime_nanos == 0
        || file_mtime_nanos(&out.join("build.ninja")) != Some(cached.build_ninja_mtime_nanos)
    {
        return false;
    }
    if !cached.build_targets.is_empty() && cached.output_artifacts.is_empty() {
        return false;
    }
    let Some(expected_digest) = cached.source_tree_digest.as_deref() else {
        return false;
    };
    for (path_str, expected_len, expected_mtime) in &cached.output_artifacts {
        if file_len_and_mtime(Path::new(path_str)) != Some((*expected_len, *expected_mtime)) {
            return false;
        }
    }
    source_tree_digest(source).as_deref() == Some(expected_digest)
}

fn configure_signature(cmd: &Command) -> String {
    let mut hash = Sha256::new();
    for arg in cmd.get_args() {
        hash.update(arg.as_encoded_bytes());
        hash.update([0]);
    }
    // CMake scripts may consult arbitrary ENV variables. Persist only the
    // digest, not their contents. Sort for stable results across processes.
    for (key, value) in std::env::vars_os().collect::<BTreeMap<_, _>>() {
        hash.update(key.as_encoded_bytes());
        hash.update([0]);
        hash.update(value.as_encoded_bytes());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

fn reusable_cache(out: &Path) -> bool {
    let Ok(cache) = fs::read_to_string(out.join("CMakeCache.txt")) else {
        return false;
    };
    cache.lines().any(|l| l == "CMAKE_GENERATOR:INTERNAL=Ninja")
        && cache.lines().any(|l| {
            l.strip_prefix("CMAKE_MAKE_PROGRAM:FILEPATH=")
                .is_some_and(|p| {
                    Path::new(p)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case("ninja"))
                })
        })
        && !cache
            .lines()
            .any(|l| l.starts_with("CMAKE_SUPPRESS_REGENERATION:"))
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}
fn write_changed(path: &Path, data: &str) -> Result<(), String> {
    if fs::read_to_string(path).ok().as_deref() != Some(data) {
        fs::write(path, data).map_err(io)?;
    }
    Ok(())
}
fn run(cmd: &mut Command) -> Result<(), String> {
    crate::core::build::common::ensure_ctrlc_installed();
    let out = cmd.output().map_err(|e| format!("cannot run cmake: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cmake failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}
fn json(path: &Path) -> Result<Value, String> {
    serde_json::from_slice(&fs::read(path).map_err(io)?).map_err(|e| e.to_string())
}
fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn words(v: &Value) -> Result<Vec<String>, String> {
    let raw = v["fragment"]
        .as_str()
        .ok_or("missing CMake command fragment")?;
    #[cfg(windows)]
    let raw = &raw.replace('\\', "/");
    shlex::split(raw).ok_or_else(|| format!("invalid CMake command fragment: {raw}"))
}
fn read_usage_and_targets(out: &Path, reply: &Path, kind: &str) -> Result<CachedUsage, String> {
    let (index, index_file, index_mtime_nanos) = latest_reply_index(reply)?;
    let read = |obj: &Value| {
        json(
            &reply.join(
                obj["jsonFile"]
                    .as_str()
                    .ok_or("missing CMake File API reply")?,
            ),
        )
    };
    let model = read(&json(&index)?["reply"]["codemodel-v2"])?;
    let cfg = items(&model["configurations"])
        .find(|c| c["name"] == kind)
        .ok_or_else(|| format!("missing CMake configuration {kind}"))?;
    let targets_by_id: BTreeMap<&str, &str> = items(&cfg["targets"])
        .filter_map(|t| Some((t["id"].as_str()?, t["name"].as_str()?)))
        .collect();
    let probe = read(
        items(&cfg["targets"])
            .find(|t| t["name"] == "dcr_probe")
            .ok_or("missing CMake consumer")?,
    )?;
    let mut build_targets = Vec::new();
    for dep in items(&probe["dependencies"]) {
        if let Some(id) = dep["id"].as_str()
            && let Some(&name) = targets_by_id.get(id)
            && name != "dcr_probe"
            && !build_targets.iter().any(|existing| existing == name)
        {
            build_targets.push(name.to_owned());
        }
    }
    let mut include_dirs = Vec::new();
    let mut cflags = Vec::new();
    let mut ldflags = Vec::new();
    let group = &probe["compileGroups"][0];
    for inc in items(&group["includes"]) {
        include_dirs.push(
            inc["path"]
                .as_str()
                .ok_or("invalid include path")?
                .to_owned(),
        );
    }
    for def in items(&group["defines"]) {
        cflags.push(format!(
            "-D{}",
            def["define"].as_str().ok_or("invalid definition")?
        ));
    }
    // Fragments without backtraces come from CMake's own profile defaults.
    for f in items(&group["compileCommandFragments"]).filter(|f| f.get("backtrace").is_some()) {
        cflags.extend(words(f)?);
    }
    for f in items(&probe["link"]["commandFragments"]) {
        if f["role"] == "flags" && f.get("backtrace").is_none() {
            continue;
        }
        for arg in words(f)? {
            let path = out.join(&arg);
            ldflags.push(
                if !arg.starts_with('-') && (path.is_file() || arg.starts_with("dependency/")) {
                    path.to_string_lossy().into_owned()
                } else {
                    arg
                },
            );
        }
    }
    Ok(CachedUsage {
        index_file,
        index_mtime_nanos,
        reply_dir_mtime_nanos: file_mtime_nanos(reply).unwrap_or(0),
        build_targets,
        include_dirs,
        cflags,
        ldflags,
        build_ninja_mtime_nanos: 0,
        source_tree_digest: None,
        output_artifacts: Vec::new(),
    })
}
