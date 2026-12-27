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

use crate::core::build::{builder::BuildContext, builder::artifact, common};
use crate::utils::build::{is_bare_metal_target, is_compile_only, is_flat_bin};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// A prepared single-object compile job that can be executed either within a
/// single project or combined across multiple workspace members in one pool.
pub(crate) struct CompileJob {
    pub(crate) cmd: Command,
    pub(crate) stamp: PathBuf,
    pub(crate) hash: String,
    pub(crate) verbose: bool,
    /// Source file size in bytes, used for LPT (largest-first) parallel scheduling.
    pub(crate) file_size: u64,
}

/// Prepared compilation plan for a single `cc` package.
pub(crate) struct PreparedPackageCompile {
    pub(crate) objects: Vec<String>,
    pub(crate) jobs: Vec<CompileJob>,
}

/// Compiles C/C++ sources and links/archives by kind (`bin`, libs, `flat-bin`, or compile-only).
///
/// Handles Qt preprocessing, PCH, unity builds, and compiler cache wrappers. Returns elapsed seconds.
pub fn build(ctx: &BuildContext) -> Result<f64, String> {
    let compiler = if ctx.compiler.is_empty() {
        "cc"
    } else {
        ctx.compiler
    };
    // Reject unsupported flat-bin with Qt
    if is_flat_bin(ctx.kind) && ctx.qt {
        return Err("flat-bin is not supported with build.qt = true".to_string());
    }
    let start_time = Instant::now();
    let plan = prepare_package_compile(ctx)?;
    execute_compile_jobs(plan.jobs, ctx.codegen_units)?;
    finish_package_build(ctx, &plan.objects, compiler, start_time)
}

/// Prepares dirty compile jobs for a single `cc` package (including optional Qt,
/// unity batching, and precompiled header build).
pub(crate) fn prepare_package_compile(
    ctx: &BuildContext,
) -> Result<PreparedPackageCompile, String> {
    let mtime_cache = common::MtimeCache::default();
    prepare_package_compile_with_cache(ctx, &mtime_cache)
}

/// Same as [`prepare_package_compile`], reusing a shared [`common::MtimeCache`]
/// across workspace members to avoid re-stat'ing shared/system headers.
pub(crate) fn prepare_package_compile_with_cache(
    ctx: &BuildContext,
    mtime_cache: &common::MtimeCache,
) -> Result<PreparedPackageCompile, String> {
    let compiler = if ctx.compiler.is_empty() {
        "cc"
    } else {
        ctx.compiler
    };
    let obj_dir = match ctx.target_dir {
        Some(dir) => Path::new(dir).join("obj"),
        None => Path::new("./target").join(ctx.profile).join("obj"),
    };
    let qt_include_path = if ctx.qt {
        crate::core::build::language::cxx::qt::process_qt(ctx, &obj_dir)?
    } else {
        None
    };

    let owned_sources;
    let raw_sources: &[String] = match ctx.precollected_sources {
        Some(pre) if qt_include_path.is_none() => pre,
        _ => {
            let mut all_source_roots = ctx.source_roots.to_vec();
            if let Some(qt_path) = &qt_include_path {
                all_source_roots.push(qt_path.clone());
            }
            let extensions = source_extensions(ctx.language);
            owned_sources = common::collect_sources(
                &all_source_roots,
                &extensions,
                ctx.exclude_dirs,
                ctx.include_paths,
            )?;
            &owned_sources
        }
    };

    let unity_sources;
    let sources: &[String] = if ctx.unity && raw_sources.len() > 1 {
        unity_sources = materialize_unity_batches(raw_sources, &obj_dir, ctx.unity_batch_size)?;
        &unity_sources
    } else {
        raw_sources
    };

    let pch_info = match ctx.pch {
        Some(pch_path) => Some(prepare_pch(
            compiler,
            pch_path,
            &obj_dir,
            ctx,
            qt_include_path.as_deref(),
        )?),
        None => None,
    };

    let objects: Vec<String> = sources
        .iter()
        .map(|s| common::object_path(&obj_dir, s, "o"))
        .collect();

    // Create unique object parent directories once instead of calling create_dir_all
    // per compilation unit inside the parallel worker loop.
    let mut created_dirs = std::collections::HashSet::new();
    for obj in &objects {
        if let Some(parent) = Path::new(obj).parent()
            && created_dirs.insert(parent.to_path_buf())
            && !parent.is_dir()
        {
            fs::create_dir_all(parent).map_err(|err| format!("obj dir error: {err}"))?;
        }
    }

    let verbose = ctx.verbose || std::env::var("DCR_DEBUG").is_ok();
    let mut jobs = Vec::new();
    for (source, obj_path) in sources.iter().zip(objects.iter()) {
        if let Some(job) = prepare_object_job(
            compiler,
            source,
            obj_path,
            ctx,
            qt_include_path.as_deref(),
            pch_info.as_ref(),
            mtime_cache,
            verbose,
        ) {
            jobs.push(job);
        }
    }

    Ok(PreparedPackageCompile { objects, jobs })
}

/// Runs a batch of dirty compile jobs across a single parallel worker pool.
pub(crate) fn execute_compile_jobs(
    mut jobs: Vec<CompileJob>,
    max_jobs: usize,
) -> Result<(), String> {
    if jobs.is_empty() {
        return Ok(());
    }
    common::ensure_ctrlc_installed();
    // LPT (Longest Processing Time first) scheduling: launch the largest
    // translation units first so small files backfill the tail instead of
    // leaving one heavy TU running alone at the end of the build.
    if jobs.len() > 1 {
        jobs.sort_by_key(|j| std::cmp::Reverse(j.file_size));
    }
    let slots: Vec<std::sync::Mutex<Option<CompileJob>>> = jobs
        .into_iter()
        .map(|j| std::sync::Mutex::new(Some(j)))
        .collect();
    common::parallel_build(
        slots.len(),
        |i| {
            let mut job = slots[i]
                .lock()
                .map_err(|_| "compile queue poisoned".to_string())?
                .take()
                .ok_or_else(|| "missing compile job".to_string())?;
            if job.verbose {
                eprintln!("[dcr] {:?}", job.cmd);
            }
            common::run_command_sync_output(&mut job.cmd)?;
            fs::write(job.stamp, job.hash).map_err(|e| e.to_string())
        },
        max_jobs,
    )
}

/// Archives or links the compiled object files for a `cc` package.
pub(crate) fn finish_package_build(
    ctx: &BuildContext,
    objects: &[String],
    compiler: &str,
    start_time: Instant,
) -> Result<f64, String> {
    if is_compile_only(ctx.kind) && !is_flat_bin(ctx.kind) {
        return Ok(common::elapsed_secs(start_time));
    }

    if ctx.kind == "staticlib" {
        return artifact::archive_static(ctx, objects, start_time);
    }

    artifact::link_binary(ctx, objects, compiler, start_time)
}

/// Creates a compiler `Command`, optionally wrapped with a compiler cache (`sccache`/`ccache`).
pub(crate) fn make_compiler_command(compiler: &str, compiler_cache: Option<&str>) -> Command {
    if let Some(wrapper) = compiler_cache
        && !wrapper.is_empty()
    {
        let mut cmd = Command::new(wrapper);
        cmd.arg(compiler);
        return cmd;
    }
    Command::new(compiler)
}

fn is_clang_compiler(compiler: &str) -> bool {
    let base = compiler
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(compiler)
        .to_ascii_lowercase();
    base.contains("clang")
}

struct PreparedPch {
    is_cpp: bool,
    is_clang: bool,
    /// Clang: path to `.pch` (passed to `-include-pch`).
    /// GCC: path to copied header (passed to `-include`, with `.gch` sibling).
    include_arg: PathBuf,
    /// Actual compiled PCH/GCH artifact whose mtime invalidates dependent objects.
    artifact_path: PathBuf,
}

fn prepare_pch(
    compiler: &str,
    pch_header: &str,
    obj_dir: &Path,
    ctx: &BuildContext,
    qt_include_dir: Option<&Path>,
) -> Result<PreparedPch, String> {
    let pch_path = Path::new(pch_header);
    if !pch_path.is_file() {
        return Err(format!("Precompiled header not found: {pch_header}"));
    }
    let pch_dir = obj_dir.join("pch");
    fs::create_dir_all(&pch_dir).map_err(|err| format!("pch dir error: {err}"))?;

    let ext = pch_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let lang_lower = ctx.language.to_ascii_lowercase();
    let is_cpp = matches!(ext.as_str(), "hpp" | "hxx" | "hh")
        || lang_lower.contains("++")
        || lang_lower.contains("cpp")
        || lang_lower.contains("cxx");
    let is_clang = is_clang_compiler(compiler);
    let file_name = pch_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pch.h");

    let (include_arg, artifact_path) = if is_clang {
        let out = pch_dir.join(format!("{file_name}.pch"));
        (out.clone(), out)
    } else {
        // GCC resolves `<path>.gch` next to the header passed to `-include <path>`.
        let mirror = pch_dir.join(file_name);
        let src_bytes = fs::read(pch_path)
            .map_err(|err| format!("Failed to read PCH header {pch_header}: {err}"))?;
        let unchanged = fs::read(&mirror)
            .ok()
            .is_some_and(|existing| existing == src_bytes);
        if !unchanged {
            fs::write(&mirror, src_bytes)
                .map_err(|err| format!("Failed to stage PCH header: {err}"))?;
        }
        let gch = pch_dir.join(format!("{file_name}.gch"));
        (mirror, gch)
    };

    let mut cmd = make_compiler_command(compiler, ctx.compiler_cache);
    cmd.arg("-x")
        .arg(if is_cpp { "c++-header" } else { "c-header" });
    if ctx.pipe {
        cmd.arg("-pipe");
    }
    cmd.arg(pch_header).arg("-o").arg(&artifact_path);
    push_common_cc_flags(&mut cmd, is_cpp, ctx, qt_include_dir);

    let d_path = artifact_path.with_extension("d");
    cmd.arg("-MMD").arg("-MF").arg(&d_path);

    let artifact_str = artifact_path.to_string_lossy().into_owned();
    let (stamp, hash) = common::compile_stamp(&cmd, &artifact_str);
    let stamp_ok = fs::read_to_string(&stamp).ok().as_ref() == Some(&hash);
    if !(stamp_ok && !common::needs_rebuild(pch_header, &artifact_str)) {
        if ctx.verbose || std::env::var("DCR_DEBUG").is_ok() {
            eprintln!("[dcr] {:?}", cmd);
        }
        common::run_command_sync_output(&mut cmd)?;
        fs::write(stamp, hash).map_err(|e| e.to_string())?;
    }

    Ok(PreparedPch {
        is_cpp,
        is_clang,
        include_arg,
        artifact_path,
    })
}

fn materialize_unity_batches(
    sources: &[String],
    obj_dir: &Path,
    batch_size: usize,
) -> Result<Vec<String>, String> {
    let batch_size = batch_size.max(1);
    let unity_dir = obj_dir.join("unity");
    fs::create_dir_all(&unity_dir).map_err(|e| format!("unity dir error: {e}"))?;

    let mut c_files = Vec::new();
    let mut cpp_files = Vec::new();
    let mut passthrough = Vec::new();
    for src in sources {
        let ext = Path::new(src)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "c" => c_files.push(src.as_str()),
            "cpp" | "cxx" | "cc" => cpp_files.push(src.as_str()),
            _ => passthrough.push(src.clone()),
        }
    }

    let mut expected_files = std::collections::HashSet::new();
    let mut result = Vec::new();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    for (tag, ext, group) in [("c", "c", &c_files), ("cpp", "cpp", &cpp_files)] {
        if group.len() <= 1 {
            result.extend(group.iter().map(|s| (*s).to_string()));
            continue;
        }
        for (idx, chunk) in group.chunks(batch_size).enumerate() {
            let file_name = format!("unity_{tag}_{idx}.{ext}");
            let path = unity_dir.join(&file_name);
            let mut body = String::from("/* Generated by DCR unity build */\n");
            for src in chunk {
                let abs = {
                    let p = Path::new(src);
                    if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        cwd.join(p)
                    }
                };
                let escaped = abs
                    .to_string_lossy()
                    .replace('\\', "/")
                    .replace('"', "\\\"");
                body.push_str(&format!("#include \"{escaped}\"\n"));
            }
            if fs::read_to_string(&path).ok().as_deref() != Some(body.as_str()) {
                fs::write(&path, body).map_err(|e| format!("unity write error: {e}"))?;
            }
            expected_files.insert(file_name);
            result.push(path.to_string_lossy().into_owned());
        }
    }
    result.extend(passthrough);

    if let Ok(entries) = fs::read_dir(&unity_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("unity_") && !expected_files.contains(&name) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    Ok(result)
}

fn push_common_cc_flags(
    cmd: &mut Command,
    is_cpp: bool,
    ctx: &BuildContext,
    qt_include_dir: Option<&Path>,
) {
    if ctx.kind == "sharedlib" {
        cmd.arg("-fPIC");
    }

    if (ctx.freestanding || is_bare_metal_target(ctx.target) || is_flat_bin(ctx.kind))
        && ctx.language.to_lowercase() != "asm"
    {
        cmd.arg("-ffreestanding");
    }

    if ctx.panic_abort && ctx.language.to_lowercase() != "asm" {
        if is_cpp
            || ctx.language.contains("++")
            || ctx.language.contains("cpp")
            || ctx.language.contains("cxx")
        {
            cmd.arg("-fno-exceptions");
        }
        cmd.arg("-fno-unwind-tables");
        cmd.arg("-fno-asynchronous-unwind-tables");
    }

    if let Some(platform) = ctx.platform
        && !platform.trim().is_empty()
    {
        cmd.arg(format!("-march={}", platform));
    }

    if !ctx.standard.is_empty() && ctx.language.to_lowercase() != "asm" {
        if is_cpp && !ctx.cxx_standard.is_empty() {
            cmd.arg(format!("-std={}", ctx.cxx_standard));
        } else if !is_cpp {
            cmd.arg(format!("-std={}", ctx.standard));
        }
    } else if is_cpp && !ctx.cxx_standard.is_empty() && ctx.language.to_lowercase() != "asm" {
        cmd.arg(format!("-std={}", ctx.cxx_standard));
    }

    let use_dcr_defaults = ctx.cflags.is_empty()
        && !(ctx.freestanding || is_bare_metal_target(ctx.target) || is_flat_bin(ctx.kind));

    if use_dcr_defaults {
        for flag in default_flags(ctx.profile) {
            cmd.arg(flag);
        }
    }

    for flag in ctx.cflags {
        cmd.arg(flag);
    }

    for dir in ctx.include_dirs {
        cmd.arg(format!("-I{dir}"));
    }

    if let Some(path) = qt_include_dir {
        cmd.arg(format!("-I{}", path.display()));
    }
}

/// Collects source files from the provided source roots for the build context.
///
/// Delegates to common source collection after resolving language-specific extensions.
pub(crate) fn collect_sources(ctx: &BuildContext) -> Result<Vec<String>, String> {
    let extensions = source_extensions(ctx.language);
    common::collect_sources(
        ctx.source_roots,
        &extensions,
        ctx.exclude_dirs,
        ctx.include_paths,
    )
}

/// Source file extensions for `language` (owned `Vec` of static slices).
fn source_extensions(language: &str) -> Vec<&'static str> {
    crate::core::build::common::source_extensions(language)
}

/// Retrieves default compiler flags for the specified build profile.
fn default_flags(profile: &str) -> &'static [&'static str] {
    crate::utils::build::default_profile_flags(profile)
}

/// Prepares a single object compilation command, returning `None` if the object is up to date.
#[allow(clippy::too_many_arguments)]
fn prepare_object_job(
    compiler: &str,
    source: &str,
    obj_path: &str,
    ctx: &BuildContext,
    qt_include_dir: Option<&Path>,
    pch: Option<&PreparedPch>,
    mtime_cache: &common::MtimeCache,
    verbose: bool,
) -> Option<CompileJob> {
    let mut cmd = make_compiler_command(compiler, ctx.compiler_cache);
    cmd.arg("-c");

    if ctx.pipe && ctx.language.to_lowercase() != "asm" {
        cmd.arg("-pipe");
    }

    let asm_flag = asm_lang_flag(source);
    if let Some(flag) = asm_flag {
        cmd.arg("-x").arg(flag);
    }

    cmd.arg(source).arg("-o").arg(obj_path);

    let ext = Path::new(source)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let is_cpp = matches!(ext, "cpp" | "cxx" | "cc");
    push_common_cc_flags(&mut cmd, is_cpp, ctx, qt_include_dir);

    let pch_dep = if asm_flag.is_none()
        && let Some(pch_info) = pch
        && pch_info.is_cpp == is_cpp
    {
        if pch_info.is_clang {
            cmd.arg("-include-pch").arg(&pch_info.include_arg);
        } else {
            cmd.arg("-include").arg(&pch_info.include_arg);
        }
        Some(pch_info.artifact_path.as_path())
    } else {
        None
    };

    let d_path = Path::new(obj_path).with_extension("d");
    cmd.arg("-MMD").arg("-MF").arg(&d_path);

    let (stamp, hash) = common::compile_stamp(&cmd, obj_path);
    // Check command stamp first (single file read) before parsing `.d` headers.
    let stamp_matches = fs::read_to_string(&stamp).ok().as_ref() == Some(&hash);
    if stamp_matches && !common::needs_rebuild_with_cache(source, obj_path, Some(mtime_cache)) {
        let pch_newer = pch_dep.is_some_and(|pch_file| {
            let obj_m = mtime_cache.modified(Path::new(obj_path));
            let pch_m = mtime_cache.modified(pch_file);
            matches!((obj_m, pch_m), (Some(o), Some(p)) if p > o) || pch_m.is_none()
        });
        if !pch_newer {
            return None;
        }
    }

    Some(CompileJob {
        cmd,
        stamp,
        hash,
        verbose,
        file_size: mtime_cache.file_len(Path::new(source)),
    })
}

/// Returns the assembly language flag for the compiler based on source extension.
fn asm_lang_flag(source: &str) -> Option<&'static str> {
    crate::core::build::common::asm_lang_flag(source)
}
