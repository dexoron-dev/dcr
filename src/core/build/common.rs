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

use std::collections::HashMap;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Instant, SystemTime};

/// Per-build shared stat cache to avoid calling `fs::metadata` on the same
/// system/project header dozens of times across parallel `.d` depfile checks.
#[derive(Default)]
pub(crate) struct MtimeCache {
    entries: RwLock<HashMap<PathBuf, (Option<SystemTime>, u64)>>,
}

impl MtimeCache {
    fn lookup(&self, path: &Path) -> (Option<SystemTime>, u64) {
        if let Ok(guard) = self.entries.read()
            && let Some(&cached) = guard.get(path)
        {
            return cached;
        }
        let info = match fs::metadata(path) {
            Ok(m) => (m.modified().ok(), m.len()),
            Err(_) => (None, 0),
        };
        if let Ok(mut guard) = self.entries.write() {
            guard.insert(path.to_path_buf(), info);
        }
        info
    }

    pub(crate) fn modified(&self, path: &Path) -> Option<SystemTime> {
        self.lookup(path).0
    }

    pub(crate) fn file_len(&self, path: &Path) -> u64 {
        self.lookup(path).1
    }
}

static CTRLC_INSTALLED: AtomicBool = AtomicBool::new(false);
static ACTIVE_CANCEL: OnceLock<Mutex<Option<std::sync::Arc<AtomicBool>>>> = OnceLock::new();

/// Registers the active build's cancel flag without spawning a `ctrl-c` handler
/// thread upfront. The OS signal thread is only initialized on demand when a
/// build actually performs work (so no-op builds pay zero thread/pipe overhead).
pub(crate) fn arm_ctrlc_for_cancel(cancel: &std::sync::Arc<AtomicBool>) {
    if let Ok(mut guard) = ACTIVE_CANCEL.get_or_init(|| Mutex::new(None)).lock() {
        *guard = Some(std::sync::Arc::clone(cancel));
    }
}

/// Lazily installs the `ctrlc` signal handler once per process right before
/// launching external build tools (compilers, archivers, linkers, CMake, steps).
pub(crate) fn ensure_ctrlc_installed() {
    if ACTIVE_CANCEL.get().is_none() {
        return;
    }
    if CTRLC_INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = ctrlc::set_handler(move || {
        if let Some(cell) = ACTIVE_CANCEL.get()
            && let Ok(guard) = cell.lock()
            && let Some(flag) = guard.as_ref()
        {
            flag.store(true, Ordering::SeqCst);
        }
    });
}

/// Include libraries passed by absolute path in the link freshness check.
pub(crate) fn needs_relink(
    objects: &[String],
    output: &str,
    ctx: &super::builder::BuildContext,
) -> bool {
    if ctx.force_relink || needs_link(objects, output) {
        return true;
    }
    let owned;
    let libs: &[PathBuf] = match ctx.precollected_libs {
        Some(slice) => slice,
        None => {
            owned = super::cache::collect_lib_files(ctx);
            &owned
        }
    };
    needs_link_paths(libs, output)
}

/// A changed public definition or include path invalidates existing objects.
pub(crate) fn compile_stamp(cmd: &Command, object: &str) -> (PathBuf, String) {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(cmd.get_program().as_encoded_bytes());
    hasher.update([0]);
    for arg in cmd.get_args() {
        hasher.update(arg.as_encoded_bytes());
        hasher.update([0]);
    }
    let hash = crate::utils::fs::to_hex(&hasher.finalize());
    (Path::new(object).with_extension("cmdhash"), hash)
}

static OUTPUT_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();
static PROGRESS_LABEL: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static PROGRESS_DIRTY: AtomicBool = AtomicBool::new(false);

/// Returns a static mutex used to synchronize access to stderr during progress reporting.
/// This ensures thread-safe output when multiple build threads write to the terminal.
pub fn get_output_lock() -> &'static Mutex<()> {
    OUTPUT_MUTEX.get_or_init(|| Mutex::new(()))
}

/// Initializes the shared progress label storage.
fn progress_label_lock() -> &'static Mutex<Option<String>> {
    PROGRESS_LABEL.get_or_init(|| Mutex::new(None))
}

/// Sets the label text that will be shown next to the compile progress counter.
/// The label is cleared after the progress line is finished.
pub fn set_progress_label(label: Option<String>) {
    *progress_label_lock().lock().unwrap() = label;
}

/// Finishes the current progress line by clearing the label and flushing the line if it was dirty.
/// This is called when a build step completes normally.
pub fn finish_progress_line() {
    let was_dirty = PROGRESS_DIRTY.swap(false, Ordering::SeqCst);
    *progress_label_lock().lock().unwrap() = None;
    if !was_dirty {
        return;
    }
    if io::stderr().is_terminal() {
        let _guard = get_output_lock().lock().unwrap();
        let _ = writeln!(io::stderr());
        let _ = io::stderr().flush();
    }
}

/// Interrupts the current progress line (if any) and flushes it to stderr.
/// Used when a build step produces output that should interrupt the progress display.
pub fn interrupt_progress_for_output() {
    if !PROGRESS_DIRTY.swap(false, Ordering::SeqCst) {
        return;
    }
    if io::stderr().is_terminal() {
        let _guard = get_output_lock().lock().unwrap();
        let _ = writeln!(io::stderr());
        let _ = io::stderr().flush();
    }
}

/// Reports the current compile progress to stderr in the format "label [done/total]".
/// Only prints if the terminal is attached and the label is set.
/// Updates the dirty flag so the line can be overwritten on the next call.
fn report_compile_progress(done: usize, total: usize) {
    let label = progress_label_lock().lock().unwrap().clone();
    let Some(label) = label else {
        return;
    };
    if !io::stderr().is_terminal() {
        return;
    }
    let _guard = get_output_lock().lock().unwrap();
    let msg = format!("{label}  [{done}/{total}]");
    if PROGRESS_DIRTY.load(Ordering::SeqCst) {
        eprint!("\r{msg:<80}");
    } else {
        eprint!("{msg}");
    }
    let _ = io::stderr().flush();
    PROGRESS_DIRTY.store(true, Ordering::SeqCst);
}

type PatternSpec = (usize, bool, usize);

enum CompiledMatcher {
    Glob(glob::Pattern),
    Prefix(PathBuf),
}

struct CompiledPattern {
    positive: bool,
    matcher: CompiledMatcher,
    specificity: PatternSpec,
}

/// Pre-parsed include/exclude filter to avoid repeated `getcwd()` calls,
/// per-file `canonicalize()`, and glob recompilation in large projects.
pub(crate) struct PathFilter {
    exclude_dirs: Vec<PathBuf>,
    patterns: Vec<CompiledPattern>,
    has_any_exclude: bool,
    has_positive_include: bool,
    cwd: Option<PathBuf>,
}

impl PathFilter {
    pub(crate) fn new(exclude_dirs: &[PathBuf], include_paths: &[String]) -> Self {
        let has_any_exclude =
            !exclude_dirs.is_empty() || include_paths.iter().any(|p| p.trim().starts_with('!'));
        if !has_any_exclude {
            return Self {
                exclude_dirs: Vec::new(),
                patterns: Vec::new(),
                has_any_exclude: false,
                has_positive_include: !include_paths.is_empty(),
                cwd: None,
            };
        }
        let cwd = std::env::current_dir().ok();
        let mut patterns = Vec::with_capacity(include_paths.len());
        let mut has_positive_include = false;
        for raw in include_paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let is_neg = trimmed.starts_with('!');
            let positive = !is_neg;
            if positive {
                has_positive_include = true;
            }
            let normalized = trimmed.trim_start_matches('!').replace('\\', "/");
            if normalized.is_empty() {
                continue;
            }
            let clean = normalized.trim_start_matches("./").trim_end_matches('/');
            if has_glob_magic(&normalized) {
                let Ok(pat) = glob::Pattern::new(&normalized) else {
                    continue;
                };
                let literal_prefix: Vec<&str> = clean
                    .split('/')
                    .take_while(|seg| !seg.is_empty() && !has_glob_magic(seg))
                    .collect();
                let specificity = (
                    literal_prefix.len(),
                    false,
                    literal_prefix.iter().map(|s| s.len()).sum(),
                );
                patterns.push(CompiledPattern {
                    positive,
                    matcher: CompiledMatcher::Glob(pat),
                    specificity,
                });
            } else {
                let norm = normalized.trim_end_matches('/');
                let candidate = Path::new(norm);
                let full = if candidate.is_absolute() {
                    candidate.to_path_buf()
                } else if let Some(base) = cwd.as_deref() {
                    base.join(candidate)
                } else {
                    candidate.to_path_buf()
                };
                let comps = clean.split('/').filter(|s| !s.is_empty()).count();
                let specificity = (comps, true, clean.len());
                patterns.push(CompiledPattern {
                    positive,
                    matcher: CompiledMatcher::Prefix(full),
                    specificity,
                });
            }
        }
        let canon_excludes: Vec<PathBuf> = exclude_dirs
            .iter()
            .map(|dir| {
                fs::canonicalize(dir)
                    .map(crate::utils::fs::strip_verbatim_prefix)
                    .unwrap_or_else(|_| dir.clone())
            })
            .collect();
        Self {
            exclude_dirs: canon_excludes,
            patterns,
            has_any_exclude,
            has_positive_include,
            cwd,
        }
    }

    #[inline]
    pub(crate) fn is_excluded(&self, path: &Path) -> bool {
        if !self.has_any_exclude {
            return false;
        }
        let (pos_spec, neg_spec) = self.match_patterns(path);
        match (pos_spec, neg_spec) {
            (Some(p), Some(n)) => n > p,
            (Some(_), None) => false,
            (None, Some(_)) => true,
            (None, None) => self.exclude_dirs.iter().any(|dir| path_is_under(path, dir)),
        }
    }

    #[inline]
    pub(crate) fn can_skip_dir(&self, dir: &Path) -> bool {
        self.has_any_exclude && !self.has_positive_include && self.is_excluded(dir)
    }

    fn match_patterns(&self, path: &Path) -> (Option<PatternSpec>, Option<PatternSpec>) {
        if self.patterns.is_empty() {
            return (None, None);
        }
        let abs_owned;
        let abs_path: &Path = if path.is_absolute() {
            path
        } else if let Some(base) = self.cwd.as_deref() {
            abs_owned = base.join(path);
            &abs_owned
        } else {
            path
        };

        // Only compute string forms lazily if at least one glob pattern exists.
        let mut glob_strings: Option<(String, String, String)> = None;
        let mut best_pos: Option<(usize, bool, usize)> = None;
        let mut best_neg: Option<(usize, bool, usize)> = None;

        for pat in &self.patterns {
            let matched = match &pat.matcher {
                CompiledMatcher::Prefix(full) => abs_path.starts_with(full),
                CompiledMatcher::Glob(glob_pat) => {
                    let (abs, rel, rel_dot) = glob_strings.get_or_insert_with(|| {
                        let abs = abs_path.to_string_lossy().replace('\\', "/");
                        let rel = self
                            .cwd
                            .as_deref()
                            .and_then(|base| abs_path.strip_prefix(base).ok())
                            .map(|p| p.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_default();
                        let rel_dot = if rel.is_empty() {
                            String::new()
                        } else {
                            format!("./{rel}")
                        };
                        (abs, rel, rel_dot)
                    });
                    glob_pat.matches(abs)
                        || (!rel.is_empty() && (glob_pat.matches(rel) || glob_pat.matches(rel_dot)))
                }
            };
            if matched {
                let slot = if pat.positive {
                    &mut best_pos
                } else {
                    &mut best_neg
                };
                if slot.is_none_or(|b| pat.specificity > b) {
                    *slot = Some(pat.specificity);
                }
            }
        }
        (best_pos, best_neg)
    }
}

/// Recursively collects all source files under the given roots that match the provided extensions.
/// Directories listed in exclude_dirs are skipped unless overridden by include_paths.
/// Returns a sorted list of normalized source paths or an error string.
pub fn collect_sources(
    roots: &[PathBuf],
    extensions: &[&str],
    exclude_dirs: &[PathBuf],
    include_paths: &[String],
) -> Result<Vec<String>, String> {
    let filter = PathFilter::new(exclude_dirs, include_paths);
    let cwd = filter.cwd.clone().or_else(|| std::env::current_dir().ok());
    let mut sources = Vec::new();
    for root in roots {
        if root.is_file() {
            if !filter.is_excluded(root)
                && let Some(ext) = root.extension().and_then(|e| e.to_str())
                && extensions.contains(&ext.to_lowercase().as_str())
            {
                sources.push(root.to_string_lossy().to_string());
            }
        } else {
            collect_sources_rec(root, extensions, &mut sources, &filter, cwd.as_deref())?;
        }
    }
    sources.sort();
    sources.dedup();
    Ok(sources)
}

/// Recursively walks a directory tree to collect source files.
/// Skips excluded directories unless they are explicitly allowed by include_paths.
fn collect_sources_rec(
    dir: &Path,
    extensions: &[&str],
    out: &mut Vec<String>,
    filter: &PathFilter,
    cwd: Option<&Path>,
) -> Result<(), String> {
    let full_dir = if dir.is_absolute() {
        dir.to_path_buf()
    } else if let Some(base) = cwd {
        base.join(dir)
    } else {
        std::env::current_dir()
            .map_err(|err| format!("src dir error: {err}"))?
            .join(dir)
    };
    if filter.can_skip_dir(&full_dir) {
        return Ok(());
    }
    let entries = fs::read_dir(&full_dir)
        .map_err(|err| format!("src dir error for {:?}: {err}", full_dir))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("src dir error for {:?}: {err}", full_dir))?;
        let path = entry.path();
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
            collect_sources_rec(&path, extensions, out, filter, cwd)?;
            continue;
        }
        let is_file = ft
            .as_ref()
            .map(|t| t.is_file())
            .unwrap_or_else(|| path.is_file());
        if !(is_file || (is_symlink && path.is_file())) {
            continue;
        }
        if filter.is_excluded(&path) {
            continue;
        }
        let ext_raw = path.extension().and_then(|v| v.to_str()).unwrap_or("");
        let matched = extensions
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(ext_raw));
        if matched {
            out.push(normalize_source_path_with_cwd(&path, cwd));
        }
    }
    Ok(())
}

/// Determines whether a path should be excluded from source collection.
/// More specific patterns win regardless of sign (so `exclude = ["src/luac.c"]`
/// overrides `include = ["src"]`, while `include = ["src/legacy/allow/**"]`
/// overrides `exclude = ["src/legacy/**"]`). Ties prefer `include`.
#[allow(dead_code)]
pub fn is_excluded(path: &Path, exclude_dirs: &[PathBuf], include_paths: &[String]) -> bool {
    PathFilter::new(exclude_dirs, include_paths).is_excluded(path)
}

/// Checks if a path is under a given prefix, handling both absolute and relative paths,
/// Windows verbatim prefixes (`\\?\`), and mixed separators for cross-platform comparison.
fn path_is_under(path: &Path, prefix: &Path) -> bool {
    if path.starts_with(prefix) || path_is_under_normalized(path, prefix) {
        return true;
    }
    let p_str = path.to_string_lossy();
    let pref_str = prefix.to_string_lossy();
    let p_norm = p_str.strip_prefix("/private").unwrap_or(&p_str);
    let pref_norm = pref_str.strip_prefix("/private").unwrap_or(&pref_str);
    if p_norm == pref_norm || p_norm.starts_with(&format!("{pref_norm}/")) {
        return true;
    }
    if path.is_absolute() && prefix.is_absolute() {
        return false;
    }
    if let (Ok(cp), Ok(cpref)) = (fs::canonicalize(path), fs::canonicalize(prefix)) {
        let cp = crate::utils::fs::strip_verbatim_prefix(cp);
        let cpref = crate::utils::fs::strip_verbatim_prefix(cpref);
        return path_is_under_normalized(&cp, &cpref);
    }
    false
}

/// Returns true if the string contains any glob magic characters (*, ?, or [).
pub fn has_glob_magic(value: &str) -> bool {
    value.chars().any(|c| matches!(c, '*' | '?' | '['))
}

/// Returns a GCC/Clang `-x` language for assembly sources.
///
/// # Parameters
/// - `source`: Source file path (extension decides the dialect).
///
/// # Returns
/// - `Some("assembler-with-cpp")` for `.S`
/// - `Some("assembler")` for `.s` / `.asm`
/// - `None` for other extensions
pub fn asm_lang_flag(source: &str) -> Option<&'static str> {
    let ext = Path::new(source).extension().and_then(|v| v.to_str())?;
    match ext {
        "S" => Some("assembler-with-cpp"),
        "s" | "asm" => Some("assembler"),
        _ => None,
    }
}

/// Returns the list of file extensions associated with the given language token(s).
/// Splits comma-separated tokens and falls back to .c if no language is recognized.
pub fn source_extensions(language: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for part in language.split(',').map(|s| s.trim()) {
        if let Some(lang) = crate::core::build::language::language_for_token(part) {
            out.extend(lang.extensions().iter().copied());
        }
    }
    if out.is_empty() {
        out.extend(["c"]);
    }
    out
}

/// Returns elapsed time in seconds with two decimal places for display purposes.
pub fn elapsed_secs(start: Instant) -> f64 {
    ((start.elapsed().as_secs_f64() * 100.0).trunc()) / 100.0
}

/// Spawns a fixed number of worker threads to parallelize a build task.
/// Reports progress after each task completes.
pub fn parallel_build<F>(total_tasks: usize, task_fn: F, max_jobs: usize) -> Result<(), String>
where
    F: Fn(usize) -> Result<(), String> + Sync + Send,
{
    if total_tasks == 0 {
        return Ok(());
    }

    let available = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let num_threads = if max_jobs > 0 {
        max_jobs.min(available)
    } else {
        available
    }
    .min(total_tasks);

    report_compile_progress(0, total_tasks);

    // Avoid OS thread creation and synchronization overhead for single-task builds
    // (common in incremental single-file edits).
    if num_threads <= 1 {
        for i in 0..total_tasks {
            task_fn(i)?;
            report_compile_progress(i + 1, total_tasks);
        }
        return Ok(());
    }

    let counter = std::sync::atomic::AtomicUsize::new(0);
    let completed = std::sync::atomic::AtomicUsize::new(0);
    let err_msg = std::sync::Mutex::new(None);

    std::thread::scope(|s| {
        for _ in 0..num_threads {
            s.spawn(|| {
                loop {
                    if err_msg.lock().unwrap().is_some() {
                        break;
                    }

                    let i = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= total_tasks {
                        break;
                    }

                    if let Err(e) = task_fn(i) {
                        let mut err = err_msg.lock().unwrap();
                        if err.is_none() {
                            *err = Some(e);
                        }
                        break;
                    }

                    let done = completed.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    report_compile_progress(done, total_tasks);
                }
            });
        }
    });

    if let Some(err) = err_msg.into_inner().unwrap() {
        return Err(err);
    }

    Ok(())
}

/// Runs a command, prints stdout/stderr to the terminal (interrupting progress),
/// and returns `Ok(())` or `Err` based on exit status.
pub fn run_command_sync_output(cmd: &mut Command) -> Result<(), String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd.output().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!("{program} not found (check PATH / [toolchain])")
        } else {
            format!("Build failed: {err}")
        }
    })?;
    let has_out = !output.stdout.is_empty() || !output.stderr.is_empty();
    if has_out {
        interrupt_progress_for_output();
    }
    let _guard = get_output_lock().lock().unwrap();
    if !output.stdout.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stdout));
    }
    if !output.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    if output.status.success() {
        Ok(())
    } else {
        Err("Build failed".to_string())
    }
}

/// Normalizes a source path to be relative to the current working directory when possible.
/// Returns the original path unchanged if it cannot be made relative.
#[allow(dead_code)]
pub fn normalize_source_path(path: &Path) -> String {
    let cwd = std::env::current_dir().ok();
    normalize_source_path_with_cwd(path, cwd.as_deref())
}

fn normalize_source_path_with_cwd(path: &Path, cwd: Option<&Path>) -> String {
    if !path.is_absolute() {
        return path.to_string_lossy().to_string();
    }
    if let Some(base) = cwd
        && let Ok(rel) = path.strip_prefix(base)
    {
        return format!("./{}", rel.to_string_lossy());
    }
    path.to_string_lossy().to_string()
}

/// Computes the output object file path by stripping the leading ./ and adjusting the extension.
/// Places the object in the specified obj_dir while preserving directory structure.
pub fn object_path(obj_dir: &Path, source: &str, obj_ext: &str) -> String {
    let src_path = Path::new(source);
    let stripped = src_path.strip_prefix("./").unwrap_or(src_path);
    let rel = stripped
        .components()
        .skip(1)
        .collect::<std::path::PathBuf>();
    let rel = if rel.components().next().is_some() {
        rel
    } else {
        stripped.to_path_buf()
    };
    let mut out = obj_dir.join(rel);
    let ext = out
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_string();
    let obj_ext = obj_ext.trim_start_matches('.');
    if !ext.is_empty() {
        let stem = out
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        out.set_file_name(format!("{stem}.{ext}.{obj_ext}"));
    } else {
        out.set_extension(obj_ext);
    }
    out.to_string_lossy().replace('\\', "/")
}

/// Checks whether a source file needs to be rebuilt.
///
/// Compares mtimes of the source, object, and deps listed in the sibling `.d` file.
///
/// # Parameters
/// - `source`: Source path.
/// - `object`: Object path (`.d` is derived by changing the extension).
///
/// # Returns
/// `true` if the object is missing, older than source/deps, or a dep is missing.
pub fn needs_rebuild(source: &str, object: &str) -> bool {
    needs_rebuild_with_cache(source, object, None)
}

/// Same as [`needs_rebuild`], reusing `mtime_cache` across translation units.
pub(crate) fn needs_rebuild_with_cache(
    source: &str,
    object: &str,
    mtime_cache: Option<&MtimeCache>,
) -> bool {
    let get_mtime = |p: &Path| -> Option<SystemTime> {
        match mtime_cache {
            Some(cache) => cache.modified(p),
            None => fs::metadata(p).and_then(|m| m.modified()).ok(),
        }
    };
    let o_time = match fs::metadata(object).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(_) => return true,
    };
    match get_mtime(Path::new(source)) {
        Some(s) if s > o_time => return true,
        None => return true,
        _ => {}
    }

    let d_file = PathBuf::from(object).with_extension("d");
    if let Ok(content) = fs::read_to_string(&d_file) {
        let deps = parse_d_file(&content);
        let obj_path = Path::new(object);
        let src_path = Path::new(source);
        for dep in deps {
            let dep_path = Path::new(&dep);
            if dep_path == obj_path || dep_path == src_path {
                continue;
            }
            match get_mtime(dep_path) {
                Some(dep_time) if dep_time > o_time => return true,
                None => return true,
                _ => {}
            }
        }
    }
    false
}

/// Checks whether `path` is equal to or inside `root` after stripping Windows
/// verbatim prefixes (`\\?\`, `\\.\`) and unifying path separators.
pub(crate) fn path_is_under_normalized(path: &Path, root: &Path) -> bool {
    if path.starts_with(root) {
        return true;
    }
    let p_clean = crate::utils::fs::strip_verbatim_prefix(path.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/");
    let r_clean = crate::utils::fs::strip_verbatim_prefix(root.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/");
    let p_trimmed = p_clean.trim_end_matches('/');
    let r_trimmed = r_clean.trim_end_matches('/');
    if r_trimmed.is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        if p_trimmed.eq_ignore_ascii_case(r_trimmed) {
            return true;
        }
        let prefix = format!("{r_trimmed}/");
        p_trimmed.len() > prefix.len()
            && p_trimmed
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
    }
    #[cfg(not(windows))]
    {
        p_trimmed == r_trimmed
            || p_trimmed
                .strip_prefix(r_trimmed)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// Extracts deduplicated external header paths (outside `project_root`, inside
/// any directory in `external_roots`) from the `.d` depfiles corresponding to
/// `sources`. Returns `None` if any source is missing its `.d` depfile so
/// callers never trust an incomplete header set for build skipping.
pub(crate) fn collect_external_dep_headers(
    obj_dir: &Path,
    sources: &[String],
    obj_ext: &str,
    project_root: &Path,
    external_roots: &[PathBuf],
) -> Option<Vec<PathBuf>> {
    use std::collections::BTreeSet;
    if external_roots.is_empty() {
        return Some(Vec::new());
    }
    let norm_project_root = crate::utils::fs::canonicalize_path(project_root);
    let norm_external_roots: Vec<PathBuf> = external_roots
        .iter()
        .map(|r| crate::utils::fs::canonicalize_path(r))
        .collect();
    let mut found = BTreeSet::new();
    for source in sources {
        let obj = object_path(obj_dir, source, obj_ext);
        let d_file = PathBuf::from(obj).with_extension("d");
        let content = fs::read_to_string(&d_file).ok()?;
        for dep in parse_d_file(&content) {
            let p = Path::new(&dep);
            let joined = if p.is_absolute() {
                p.to_path_buf()
            } else {
                norm_project_root.join(p)
            };
            let abs = crate::utils::fs::canonicalize_path(&joined);
            if path_is_under_normalized(&abs, &norm_project_root) {
                continue;
            }
            if norm_external_roots
                .iter()
                .any(|root| path_is_under_normalized(&abs, root))
            {
                found.insert(abs);
            }
        }
    }
    Some(found.into_iter().collect())
}

/// Checks whether the output executable needs to be relinked.
///
/// # Parameters
/// - `objects`: Object file paths that feed the link step.
/// - `output_path`: Linked artifact path.
///
/// # Returns
/// `true` if the output is missing or any object is newer than it.
pub fn needs_link(objects: &[String], output_path: &str) -> bool {
    let out_meta = match fs::metadata(output_path) {
        Ok(m) => m,
        Err(_) => return true,
    };
    let out_time = match out_meta.modified() {
        Ok(t) => t,
        Err(_) => return true,
    };
    for obj in objects {
        let obj_meta = match fs::metadata(obj) {
            Ok(m) => m,
            Err(_) => return true,
        };
        let obj_time = match obj_meta.modified() {
            Ok(t) => t,
            Err(_) => return true,
        };
        if obj_time > out_time {
            return true;
        }
    }
    false
}

fn needs_link_paths(paths: &[PathBuf], output_path: &str) -> bool {
    if paths.is_empty() {
        return false;
    }
    let out_time = match fs::metadata(output_path).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(_) => return true,
    };
    for path in paths {
        let obj_time = match fs::metadata(path).and_then(|m| m.modified()) {
            Ok(t) => t,
            Err(_) => return true,
        };
        if obj_time > out_time {
            return true;
        }
    }
    false
}

/// Parses a dependency file (.d) produced by GCC or MSVC compilers.
/// Extracts all dependency paths, handling escaped newlines and Windows-style paths.
fn parse_d_file(content: &str) -> Vec<String> {
    let mut deps = Vec::new();
    let mut target_end = 0;
    let bytes = content.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b':' {
            if i == 1
                && bytes[0].is_ascii_alphabetic()
                && i + 1 < bytes.len()
                && (bytes[i + 1] == b'\\' || bytes[i + 1] == b'/')
            {
                continue;
            }
            target_end = i + 1;
            break;
        }
    }

    let deps_str = if target_end > 0 {
        &content[target_end..]
    } else {
        content
    };

    let mut current_path = String::new();
    let mut in_escape = false;
    let mut chars = deps_str.chars().peekable();

    while let Some(c) = chars.next() {
        if in_escape {
            if c == '\n' {
            } else if c == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
            } else {
                current_path.push(c);
            }
            in_escape = false;
        } else if c == '\\' {
            match chars.peek() {
                Some('\n' | '\r' | ' ' | '\t') => in_escape = true,
                Some('\\') if !current_path.is_empty() => in_escape = true,
                Some(_) => current_path.push('\\'),
                None => current_path.push('\\'),
            }
        } else if c.is_whitespace() {
            if !current_path.is_empty() {
                deps.push(std::mem::take(&mut current_path));
            }
        } else {
            current_path.push(c);
        }
    }
    if !current_path.is_empty() {
        deps.push(current_path);
    }
    deps
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);
    static CWD_LOCK: Mutex<()> = Mutex::new(());

    fn cwd_lock() -> std::sync::MutexGuard<'static, ()> {
        CWD_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("dcr_test_{prefix}_{n}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap_or(dir)
    }

    fn default_roots() -> Vec<PathBuf> {
        vec![PathBuf::from("src")]
    }

    #[test]
    fn object_path_basic() {
        let obj_dir = Path::new("target/debug/obj");
        let result = object_path(obj_dir, "./src/main.c", "o");
        assert_eq!(result, "target/debug/obj/main.c.o");
    }

    #[test]
    fn object_path_nested() {
        let obj_dir = Path::new("target/debug/obj");
        let result = object_path(obj_dir, "./src/core/utils.c", "o");
        assert_eq!(result, "target/debug/obj/core/utils.c.o");
    }

    #[test]
    fn object_path_no_prefix() {
        let obj_dir = Path::new("target/debug/obj");
        let result = object_path(obj_dir, "src/main.c", "o");
        assert_eq!(result, "target/debug/obj/main.c.o");
    }

    #[test]
    fn object_path_msvc_ext() {
        let obj_dir = Path::new("target/debug/obj");
        let result = object_path(obj_dir, "./src/main.c", "obj");
        assert_eq!(result, "target/debug/obj/main.c.obj");
    }

    #[test]
    fn needs_link_no_output() {
        let dir = temp_dir("link_no_out");
        let obj1 = dir.join("test1.o");
        let obj2 = dir.join("test2.o");
        let out = dir.join("app");
        fs::write(&obj1, "").unwrap();
        fs::write(&obj2, "").unwrap();
        let objs = vec![
            obj1.to_string_lossy().to_string(),
            obj2.to_string_lossy().to_string(),
        ];
        assert!(needs_link(&objs, &out.to_string_lossy()));
    }

    #[test]
    fn needs_link_fresh() {
        let dir = temp_dir("link_fresh");
        let obj1 = dir.join("test1.o");
        let obj2 = dir.join("test2.o");
        let out = dir.join("app");
        fs::write(&obj1, "").unwrap();
        fs::write(&obj2, "").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&out, "").unwrap();
        let objs = vec![
            obj1.to_string_lossy().to_string(),
            obj2.to_string_lossy().to_string(),
        ];
        assert!(!needs_link(&objs, &out.to_string_lossy()));
    }

    #[test]
    fn needs_link_stale() {
        let dir = temp_dir("link_stale");
        let obj1 = dir.join("test1.o");
        let obj2 = dir.join("test2.o");
        let out = dir.join("app");
        fs::write(&obj1, "").unwrap();
        fs::write(&out, "").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&obj2, "").unwrap();
        let objs = vec![
            obj1.to_string_lossy().to_string(),
            obj2.to_string_lossy().to_string(),
        ];
        assert!(needs_link(&objs, &out.to_string_lossy()));
    }

    #[test]
    fn needs_rebuild_no_object() {
        let dir = temp_dir("rebuild_no_obj");
        let src = dir.join("test.c");
        fs::write(&src, "int main() {}").unwrap();
        let obj = dir.join("test.o");
        assert!(needs_rebuild(
            &src.to_string_lossy(),
            &obj.to_string_lossy()
        ));
    }

    #[test]
    fn needs_rebuild_fresh() {
        let dir = temp_dir("rebuild_fresh");
        let src = dir.join("test.c");
        let obj = dir.join("test.o");
        fs::write(&src, "int main() {}").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&obj, "").unwrap();
        assert!(!needs_rebuild(
            &src.to_string_lossy(),
            &obj.to_string_lossy()
        ));
    }

    #[test]
    fn needs_rebuild_stale() {
        let dir = temp_dir("rebuild_stale");
        let src = dir.join("test.c");
        let obj = dir.join("test.o");
        fs::write(&obj, "").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&src, "int main() { return 1; }").unwrap();
        assert!(needs_rebuild(
            &src.to_string_lossy(),
            &obj.to_string_lossy()
        ));
    }

    #[test]
    fn is_excluded_match() {
        let include: Vec<String> = Vec::new();
        let excluded = vec![PathBuf::from("/project/src/vendor")];
        assert!(is_excluded(
            Path::new("/project/src/vendor"),
            &excluded,
            &include
        ));
        assert!(is_excluded(
            Path::new("/project/src/vendor/lib.c"),
            &excluded,
            &include
        ));
    }

    #[test]
    fn is_excluded_no_match() {
        let include: Vec<String> = Vec::new();
        let excluded = vec![PathBuf::from("/project/src/vendor")];
        assert!(!is_excluded(
            Path::new("/project/src/main.c"),
            &excluded,
            &include
        ));
        assert!(!is_excluded(
            Path::new("/other/vendor"),
            &excluded,
            &include
        ));
    }

    #[test]
    fn collect_sources_c_files() {
        let dir = temp_dir("collect_c");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("main.c"), "").unwrap();
        fs::write(src.join("utils.c"), "").unwrap();
        fs::write(src.join("README.md"), "").unwrap(); // should be ignored

        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let include: Vec<String> = Vec::new();
        let roots = default_roots();
        let result = collect_sources(&roots, &["c"], &[], &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("should find sources");
        assert_eq!(sources.len(), 2);
        assert!(sources.iter().any(|s| s.ends_with("main.c")));
        assert!(sources.iter().any(|s| s.ends_with("utils.c")));
    }

    #[test]
    fn collect_sources_cpp_files() {
        let dir = temp_dir("collect_cpp");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("main.cpp"), "").unwrap();
        fs::write(src.join("helper.cxx"), "").unwrap();
        fs::write(src.join("other.cc"), "").unwrap();
        fs::write(src.join("skip.c"), "").unwrap(); // should be ignored

        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let include: Vec<String> = Vec::new();
        let roots = default_roots();
        let result = collect_sources(&roots, &["cpp", "cxx", "cc"], &[], &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("should find sources");
        assert_eq!(sources.len(), 3);
    }

    #[test]
    fn collect_sources_empty_dir() {
        let dir = temp_dir("collect_empty");
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();

        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let include: Vec<String> = Vec::new();
        let roots = default_roots();
        let result = collect_sources(&roots, &["c"], &[], &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("empty src should return Ok");
        assert!(sources.is_empty(), "empty src should return empty vec");
    }

    #[test]
    fn collect_sources_respects_excludes() {
        let dir = temp_dir("collect_exclude");
        let src = dir.join("src");
        let vendor = src.join("vendor");
        fs::create_dir_all(&vendor).unwrap();
        fs::write(src.join("main.c"), "").unwrap();
        fs::write(vendor.join("lib.c"), "").unwrap(); // should be excluded

        let exclude = vec![vendor.clone()];
        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let include: Vec<String> = Vec::new();
        let roots = default_roots();
        let result = collect_sources(&roots, &["c"], &exclude, &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("should find sources");
        assert_eq!(sources.len(), 1);
        assert!(sources[0].ends_with("main.c"));
    }

    #[test]
    fn collect_sources_nested() {
        let dir = temp_dir("collect_nested");
        let src = dir.join("src");
        let sub = src.join("core").join("deep");
        fs::create_dir_all(&sub).unwrap();
        fs::write(src.join("main.c"), "").unwrap();
        fs::write(sub.join("nested.c"), "").unwrap();

        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let include: Vec<String> = Vec::new();
        let roots = default_roots();
        let result = collect_sources(&roots, &["c"], &[], &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("should find sources");
        assert_eq!(sources.len(), 2);
    }

    #[test]
    fn include_overrides_exclude() {
        let dir = temp_dir("include_override");
        let src = dir.join("src");
        let boot = src.join("boot");
        let arch = boot.join("arch");
        fs::create_dir_all(&arch).unwrap();
        fs::write(arch.join("start.s"), "").unwrap();
        fs::write(boot.join("skip.c"), "").unwrap();

        let exclude = vec![boot.clone()];
        let include = vec!["src/boot/arch/**".to_string()];
        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let roots = default_roots();
        let result = collect_sources(&roots, &["s", "c"], &exclude, &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("should find sources");
        assert_eq!(sources.len(), 1);
        assert!(sources[0].ends_with("start.s"));
    }

    #[test]
    fn exclude_glob_with_include_override() {
        let dir = temp_dir("exclude_glob");
        let src = dir.join("src");
        let legacy = src.join("legacy");
        let allow = legacy.join("allow");
        fs::create_dir_all(&allow).unwrap();
        fs::write(legacy.join("skip.c"), "").unwrap();
        fs::write(allow.join("keep.c"), "").unwrap();

        let exclude = vec![dir.join("src"), dir.join(".")];
        let include = vec![
            "!src/legacy/**".to_string(),
            "src/legacy/allow/**".to_string(),
        ];
        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let roots = default_roots();
        let result = collect_sources(&roots, &["c"], &exclude, &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("should find sources");
        assert_eq!(sources.len(), 1);
        assert!(sources[0].ends_with("keep.c"));
    }

    #[test]
    fn exclude_glob_without_include_keeps_other_files() {
        let dir = temp_dir("exclude_glob_only");
        let src = dir.join("src");
        let gen_dir = src.join("gen");
        fs::create_dir_all(&gen_dir).unwrap();
        fs::write(src.join("main.c"), "").unwrap();
        fs::write(gen_dir.join("skip.c"), "").unwrap();

        let exclude: Vec<PathBuf> = Vec::new();
        let include = vec!["!src/gen/**".to_string()];
        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let roots = default_roots();
        let result = collect_sources(&roots, &["c"], &exclude, &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("should find sources");
        assert_eq!(sources.len(), 1);
        assert!(sources[0].ends_with("main.c"));
    }

    #[test]
    fn specific_exclude_overrides_broader_include_dir() {
        let dir = temp_dir("specific_exclude");
        let src = dir.join("upstream/src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("lua.c"), "").unwrap();
        fs::write(src.join("luac.c"), "").unwrap();

        let exclude = vec![dir.join("upstream/src/luac.c")];
        let include = vec![
            "!upstream/src/luac.c".to_string(),
            "upstream/src".to_string(),
        ];
        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();
        let result = collect_sources(&[PathBuf::from("upstream/src")], &["c"], &exclude, &include);
        std::env::set_current_dir(prev).unwrap();

        let sources = result.expect("should find sources");
        assert_eq!(sources.len(), 1);
        assert!(sources[0].ends_with("lua.c"));
    }

    #[test]
    fn normalize_relative_path() {
        let result = normalize_source_path(Path::new("./src/main.c"));
        assert_eq!(result, "./src/main.c");
    }

    #[test]
    fn parse_d_file_gcc_format() {
        let content = "target/obj/main.o: src/main.c src/utils.h \\\n src/core/types.h";
        let deps = parse_d_file(content);
        assert_eq!(deps, vec!["src/main.c", "src/utils.h", "src/core/types.h"]);
    }

    #[test]
    fn parse_d_file_msvc_format() {
        let content = "target/obj/main.obj: \\\n  C:/sdk/include/windows.h \\\n  src/main.c";
        let deps = parse_d_file(content);
        assert_eq!(deps, vec!["C:/sdk/include/windows.h", "src/main.c"]);
    }

    #[test]
    fn needs_rebuild_header_modified() {
        let dir = temp_dir("rebuild_header");
        fs::write(dir.join("test.c"), "int main() {}").unwrap();
        fs::write(dir.join("test.h"), "#define A 1").unwrap();
        fs::write(dir.join("test.o"), "").unwrap();

        let _guard = cwd_lock();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(&dir).unwrap();

        fs::write("test.d", "test.o: test.c missing.h").unwrap();
        assert!(
            needs_rebuild("test.c", "test.o"),
            "missing dep in .d must force rebuild"
        );

        fs::write("test.h", "#define A 1").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        fs::write("test.o", "obj").unwrap();
        fs::write("test.d", "test.o: test.c test.h").unwrap();
        assert!(
            !needs_rebuild("test.c", "test.o"),
            "object newer than source and headers should be fresh"
        );

        std::thread::sleep(std::time::Duration::from_secs(2));
        fs::write("test.h", "#define A 2").unwrap();
        assert!(
            needs_rebuild("test.c", "test.o"),
            "changed header should trigger rebuild"
        );

        std::env::set_current_dir(prev).unwrap();
    }

    #[test]
    fn parse_d_file_keeps_windows_path_separators() {
        let content = r"target\obj\main.obj: src\main.c src\utils.h";
        let deps = parse_d_file(content);
        assert_eq!(deps, vec![r"src\main.c", r"src\utils.h"]);
    }

    #[test]
    fn parse_d_file_handles_windows_paths_with_escaped_spaces() {
        let clang_win = "target/debug/obj/main.c.o: ./src/main.c \\\r\n  D:\\a\\dcr\\local\\ library\\public\\ headers\\answer.h\r\n";
        let deps = parse_d_file(clang_win);
        assert_eq!(
            deps,
            vec![
                "./src/main.c",
                r"D:\a\dcr\local library\public headers\answer.h"
            ]
        );

        let mingw = "target/debug/obj/main.c.o: src/main.c \\\n  D:/a/dcr/local\\ library/public\\ headers/answer.h\n";
        let deps = parse_d_file(mingw);
        assert_eq!(
            deps,
            vec![
                "src/main.c",
                "D:/a/dcr/local library/public headers/answer.h"
            ]
        );

        let unc =
            "target/obj/main.o: src/main.c \\\\?\\C:\\Users\\test\\local\\ library\\answer.h\n";
        let deps = parse_d_file(unc);
        assert_eq!(
            deps,
            vec!["src/main.c", r"\\?\C:\Users\test\local library\answer.h"]
        );
    }

    #[test]
    fn path_is_under_normalized_handles_verbatim_and_mixed_slashes() {
        let root = Path::new(r"\\?\D:\a\dcr\local library\public headers");
        let header_fwd = Path::new("D:/a/dcr/local library/public headers/answer.h");
        let header_back = Path::new(r"D:\a\dcr\local library\public headers\answer.h");
        let sibling = Path::new(r"D:\a\dcr\local library\public headers_other\answer.h");
        assert!(path_is_under_normalized(header_fwd, root));
        assert!(path_is_under_normalized(header_back, root));
        assert!(!path_is_under_normalized(sibling, root));
    }

    #[test]
    fn collect_external_dep_headers_tracks_headers_with_spaces() {
        let dir = temp_dir("ext_headers_spaces");
        let app = dir.join("app");
        let ext_inc = dir.join("local library").join("public headers");
        let obj_dir = app.join("target/debug/obj");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::create_dir_all(&ext_inc).unwrap();
        fs::create_dir_all(&obj_dir).unwrap();

        let src_file = app.join("src/main.c");
        let header = ext_inc.join("answer.h");
        fs::write(
            &src_file,
            "#include <answer.h>\nint main(void){return 0;}\n",
        )
        .unwrap();
        fs::write(&header, "int answer(void);\n").unwrap();

        let clean_header = crate::utils::fs::canonicalize_path(&header);
        let d_path = PathBuf::from(object_path(&obj_dir, "./src/main.c", "o")).with_extension("d");

        for dep_str in [
            clean_header.to_string_lossy().replace(' ', "\\ "),
            clean_header
                .to_string_lossy()
                .replace('\\', "/")
                .replace(' ', "\\ "),
            header.to_string_lossy().replace(' ', "\\ "),
        ] {
            fs::write(
                &d_path,
                format!("target/debug/obj/main.c.o: ./src/main.c {dep_str}\n"),
            )
            .unwrap();

            let discovered = collect_external_dep_headers(
                &obj_dir,
                &["./src/main.c".to_string()],
                "o",
                &app,
                std::slice::from_ref(&ext_inc),
            )
            .expect("all .d files present");
            assert_eq!(discovered, vec![clean_header.clone()]);
        }
    }

    #[test]
    fn collect_external_dep_headers_tracks_msvc_obj_depfiles() {
        let root =
            std::env::temp_dir().join(format!("dcr_ext_headers_msvc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let project = root.join("app");
        let obj_dir = root.join("target/release/obj");
        let ext_inc = root.join("target/include");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::create_dir_all(&obj_dir).unwrap();
        fs::create_dir_all(&ext_inc).unwrap();

        let ext_hdr = ext_inc.join("math_api.h");
        fs::write(&ext_hdr, "#define API_BONUS 7\n").unwrap();

        let src = project.join("src/main.c");
        fs::write(&src, "#include \"math_api.h\"\n").unwrap();
        let obj = object_path(&obj_dir, &src.to_string_lossy(), "obj");
        let d_file = PathBuf::from(&obj).with_extension("d");
        fs::create_dir_all(d_file.parent().unwrap()).unwrap();
        fs::write(
            &d_file,
            format!(
                "{}: \\\n  {} \\\n",
                obj.replace('\\', "/"),
                ext_hdr
                    .to_string_lossy()
                    .replace('\\', "/")
                    .replace(' ', "\\ ")
            ),
        )
        .unwrap();

        let discovered = collect_external_dep_headers(
            &obj_dir,
            &[src.to_string_lossy().to_string()],
            "obj",
            &project,
            std::slice::from_ref(&ext_inc),
        )
        .expect("msvc .d depfile should be discovered");
        assert_eq!(
            discovered,
            vec![crate::utils::fs::canonicalize_path(&ext_hdr)]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn collect_external_dep_headers_returns_none_when_depfile_missing() {
        let dir = temp_dir("ext_headers_missing_d");
        let app = dir.join("app");
        let ext_inc = dir.join("ext/include");
        let obj_dir = app.join("target/debug/obj");
        fs::create_dir_all(&obj_dir).unwrap();
        fs::create_dir_all(&ext_inc).unwrap();

        let discovered = collect_external_dep_headers(
            &obj_dir,
            &["./src/main.c".to_string()],
            "o",
            &app,
            &[ext_inc],
        );
        assert!(discovered.is_none());
    }

    #[test]
    fn asm_lang_flag_returns_correct_flag() {
        assert_eq!(asm_lang_flag("foo.S"), Some("assembler-with-cpp"));
        assert_eq!(asm_lang_flag("bar.s"), Some("assembler"));
        assert_eq!(asm_lang_flag("baz.asm"), Some("assembler"));
        assert_eq!(asm_lang_flag("main.c"), None);
    }

    #[test]
    fn source_extensions_parses_language_string() {
        let c = source_extensions("c");
        assert!(c.contains(&"c"));
        assert!(!c.contains(&"cpp"));

        let cpp = source_extensions("c++");
        assert!(cpp.contains(&"cpp"));
        assert!(cpp.contains(&"cxx"));
        assert!(cpp.contains(&"cc"));

        let asm = source_extensions("asm");
        assert!(asm.contains(&"s"));
        assert!(asm.contains(&"S"));
        assert!(asm.contains(&"asm"));

        let mixed = source_extensions("c, c++");
        assert!(mixed.contains(&"c"));
        assert!(mixed.contains(&"cpp"));

        let unknown = source_extensions("rust");
        assert_eq!(unknown, vec!["c"]);
    }

    #[test]
    fn elapsed_secs_returns_positive() {
        let start = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let elapsed = elapsed_secs(start);
        assert!(elapsed > 0.0);
    }
}
