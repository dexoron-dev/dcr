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

/// Core build engine module for DCR.
/// This module provides the main build logic for projects and workspaces.
use crate::core::build::builder::{BuildContext, build as build_project, collect_sources};
use crate::core::build::cache::{
    collect_header_files, collect_lib_files, compute_build_fingerprint, read_external_headers,
    remove_external_headers, should_skip_build, write_build_fingerprint, write_external_headers,
};
use crate::core::build::common;
use crate::core::build::report::{
    BuildError, BuildEvent, BuildOutcome, BuildReporter, BuildRequest,
};
use crate::core::build::resolve::{
    get_bool_with_profile_and_target, get_build_string_with_profile, get_config_value,
    get_config_value_raw, get_lang_string, get_list_with_profile_and_target,
    get_string_with_profile_and_target, get_targets, resolve_cflags,
};
use crate::core::build::steps::{
    StepVars, build_step_flags, build_steps_need_run, clean_generated_files,
    get_build_steps_with_profile, run_build_steps, verify_expectations,
};
use crate::core::build_config::Config;
use crate::core::deps::common::ResolveOptions;
use crate::core::deps::resolve_deps;
use crate::core::workspace::parse_workspace;
use crate::utils::build::{
    PkgConfigOptions, default_target_triple, get_bool_with_profile, get_config_opt, get_config_str,
    get_language_with_profile, normalize_kind, normalize_platform, normalize_target_os,
    parse_version_info, prepend_clang_target_flag, primary_language, resolve_artifact_target_dir,
    resolve_pkg_config_cached, resolve_tool, substitute_vars,
};
use crate::utils::fs::check_dir;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Ensures that target directories exist for the build output.
fn ensure_target_dirs(
    project_root: &Path,
    items: &[String],
    profile: &str,
    target_dir: Option<String>,
    skip_local_target: bool,
) {
    if !skip_local_target && !items.contains(&"target".to_string()) {
        let _ = fs::create_dir_all(project_root.join("target"));
    }
    if let Some(dir) = &target_dir {
        let _ = fs::create_dir_all(dir);
    } else {
        let _ = fs::create_dir_all(
            project_root.join(crate::utils::build::native_host_target_rel(profile)),
        );
    }
}

/// Runs the project build and returns the elapsed time in seconds or an error.
fn run_compile(
    ctx: &BuildContext,
    _cancel: &Arc<AtomicBool>,
    _rep: &mut dyn BuildReporter,
) -> Result<f64, String> {
    let start_time = Instant::now();
    let result = build_project(ctx);
    common::finish_progress_line();
    match result {
        Ok(times) => {
            let times = if times == 0.0 {
                ((start_time.elapsed().as_secs_f64() * 100.0).trunc()) / 100.0
            } else {
                times
            };
            Ok(times)
        }
        Err(e) => Err(e),
    }
}

/// Library entry point: run a build described by `req`, streaming progress to
/// `rep`. The CLI wraps this with a CliReporter; TUI/GUI/MCP plug in their own.
///
/// # Parameters
/// - `root`: Project or workspace root containing `dcr.toml`.
/// - `req`: Profile, target, force/verbose, optional member, cancel flag.
/// - `rep`: Progress sink for build events.
///
/// # Returns
/// `BuildOutcome` with elapsed seconds, or `BuildError` on failure/cancel.
#[allow(dead_code)]
pub fn run_build(
    root: &Path,
    req: &BuildRequest,
    rep: &mut dyn BuildReporter,
) -> Result<BuildOutcome, BuildError> {
    let config =
        Config::open(root.join("dcr.toml").to_str().unwrap()).map_err(|err| err.to_string())?;
    run_build_with_config(root, &config, req, rep)
}

/// Same as [`run_build`], reusing an already-parsed root `Config`.
pub fn run_build_with_config(
    root: &Path,
    config: &Config,
    req: &BuildRequest,
    rep: &mut dyn BuildReporter,
) -> Result<BuildOutcome, BuildError> {
    let secs = build_all(
        root,
        config,
        &req.profile,
        req.target.as_deref(),
        req.force,
        req.verbose,
        req.workspace.as_deref(),
        ResolveOptions {
            fetch_only: false,
            force_configure: req.force,
            offline: req.offline,
            frozen: req.frozen,
        },
        &req.cancel,
        rep,
    )
    .map_err(BuildError::from)?;
    Ok(BuildOutcome { secs })
}

/// Orchestrates the build for the specified profile and target, handling workspaces and projects.
#[allow(unused_variables, clippy::too_many_arguments)]
fn build_all(
    root: &Path,
    config: &Config,
    profile: &str,
    target: Option<&str>,
    force: bool,
    verbose: bool,
    workspace: Option<&str>,
    resolve_options: ResolveOptions,
    cancel: &Arc<AtomicBool>,
    rep: &mut dyn BuildReporter,
) -> Result<f64, String> {
    if config.is_workspace_only() {
        let ws = parse_workspace(config, profile, target, root)?
            .ok_or_else(|| "Workspace root has no members defined".to_string())?;
        let members: Vec<_> = if let Some(filter_name) = workspace {
            ws.members
                .iter()
                .filter(|m| m.name == filter_name)
                .cloned()
                .collect()
        } else {
            ws.members.clone()
        };
        if members.is_empty() {
            return Err("No matching workspace members to build".to_string());
        }
        let ws_ctx = WorkspaceBuildContext {
            root,
            workspace: &ws,
            root_config: config,
        };
        for member in &members {
            build_project_at(
                &member.path,
                None,
                profile,
                target,
                target.is_some_and(|t| !t.trim().is_empty()),
                &[],
                force,
                verbose,
                Some(&ws_ctx),
                resolve_options,
                cancel,
                &mut *rep,
            )?;
        }
        if let Some(archive) = &config.typed().archive {
            #[cfg(feature = "archive")]
            {
                super::archive::pack_archive(root, archive, profile)?;
            }
            #[cfg(not(feature = "archive"))]
            {
                let _ = (archive, profile);
                return Err(
                    "disk image packing requires building dcr with --features archive".to_string(),
                );
            }
        }
        return Ok(0.0);
    }

    let project_name = get_config_str(config, "package.name");
    let project_version = get_config_str(config, "package.version");

    let targets_to_build: Vec<(Option<String>, bool)> = if let Some(t) = target {
        let normalized = normalize_target_os(t);
        if normalized.is_empty() {
            vec![(Some(default_target_triple()), true)]
        } else {
            vec![(Some(normalized.to_string()), true)]
        }
    } else {
        let config_targets = get_targets(config, profile)?;
        if config_targets.is_empty() {
            vec![(Some(default_target_triple()), false)]
        } else {
            config_targets
                .into_iter()
                .map(|t| {
                    let normalized = normalize_target_os(&t);
                    if normalized.is_empty() {
                        (Some(default_target_triple()), true)
                    } else {
                        (Some(normalized.to_string()), true)
                    }
                })
                .collect()
        }
    };

    let start_time = Instant::now();
    for (i, (build_target, explicit_target)) in targets_to_build.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err("Build interrupted".to_string());
        }
        let target_label = build_target.as_ref().map_or("native", |t| t.as_str());
        if targets_to_build.len() > 1 {
            rep.on_event(BuildEvent::TargetStart {
                index: i + 1,
                total: targets_to_build.len(),
                target: target_label,
            });
        } else {
            rep.on_event(BuildEvent::ProjectStart {
                name: &project_name,
                profile,
                target: target_label,
            });
        }
        if let Some(ws) = parse_workspace(config, profile, build_target.as_deref(), root)? {
            let ws_ctx = WorkspaceBuildContext {
                root,
                workspace: &ws,
                root_config: config,
            };
            if let Some(filter_name) = workspace {
                for member in ws.members.iter().filter(|m| m.name == filter_name) {
                    build_project_at(
                        &member.path,
                        None,
                        profile,
                        build_target.as_deref(),
                        *explicit_target,
                        &[],
                        force,
                        verbose,
                        Some(&ws_ctx),
                        resolve_options,
                        cancel,
                        &mut *rep,
                    )?;
                }
            } else {
                build_workspace(
                    &ws_ctx,
                    profile,
                    build_target.as_deref(),
                    *explicit_target,
                    force,
                    verbose,
                    resolve_options,
                    cancel,
                    &mut *rep,
                )?;
                let excludes: Vec<std::path::PathBuf> =
                    ws.members.iter().map(|m| m.path.clone()).collect();
                build_project_at(
                    root,
                    Some(config),
                    profile,
                    build_target.as_deref(),
                    *explicit_target,
                    &excludes,
                    force,
                    verbose,
                    None,
                    resolve_options,
                    cancel,
                    &mut *rep,
                )?;
            }
        } else {
            build_project_at(
                root,
                Some(config),
                profile,
                build_target.as_deref(),
                *explicit_target,
                &[],
                force,
                verbose,
                None,
                resolve_options,
                cancel,
                &mut *rep,
            )?;
        }
    }
    let elapsed = ((start_time.elapsed().as_secs_f64() * 100.0).trunc()) / 100.0;
    rep.on_event(BuildEvent::Finished { secs: elapsed });
    Ok(elapsed)
}

/// Shared pre-parsed workspace context passed to every member build so the
/// root `dcr.toml` and dependency topology are not reparsed per member.
struct WorkspaceBuildContext<'a> {
    root: &'a Path,
    workspace: &'a crate::core::workspace::Workspace,
    root_config: &'a Config,
}

/// Builds each workspace member in order (flat loop, not recursive into nested workspaces).
#[allow(clippy::too_many_arguments)]
fn build_workspace(
    ws_ctx: &WorkspaceBuildContext<'_>,
    profile: &str,
    target: Option<&str>,
    explicit_target: bool,
    force: bool,
    verbose: bool,
    resolve_options: ResolveOptions,
    cancel: &Arc<AtomicBool>,
    rep: &mut dyn BuildReporter,
) -> Result<(), String> {
    for member in &ws_ctx.workspace.members {
        build_project_at(
            &member.path,
            None,
            profile,
            target,
            explicit_target,
            &[],
            force,
            verbose,
            Some(ws_ctx),
            resolve_options,
            cancel,
            &mut *rep,
        )?;
    }
    Ok(())
}

/// Builds a single project at the given root, handling configuration and steps.
#[allow(clippy::too_many_arguments)]
fn build_project_at(
    project_root: &Path,
    preloaded_config: Option<&Config>,
    profile: &str,
    target: Option<&str>,
    explicit_target: bool,
    exclude_dirs: &[std::path::PathBuf],
    force: bool,
    verbose: bool,
    workspace_ctx: Option<&WorkspaceBuildContext<'_>>,
    resolve_options: ResolveOptions,
    cancel: &Arc<AtomicBool>,
    rep: &mut dyn BuildReporter,
) -> Result<(), String> {
    let mut dependency_stack = Vec::new();
    build_project_at_with_stack(
        project_root,
        preloaded_config,
        profile,
        target,
        explicit_target,
        exclude_dirs,
        force,
        verbose,
        workspace_ctx,
        resolve_options,
        cancel,
        rep,
        &mut dependency_stack,
    )
}

/// Builds a package while tracking the dependency chain to reject cycles.
#[allow(clippy::too_many_arguments)]
fn build_project_at_with_stack(
    project_root: &Path,
    preloaded_config: Option<&Config>,
    profile: &str,
    target: Option<&str>,
    explicit_target: bool,
    exclude_dirs: &[std::path::PathBuf],
    force: bool,
    verbose: bool,
    workspace_ctx: Option<&WorkspaceBuildContext<'_>>,
    resolve_options: ResolveOptions,
    cancel: &Arc<AtomicBool>,
    rep: &mut dyn BuildReporter,
    dependency_stack: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    if let Some(index) = dependency_stack.iter().position(|item| item == &root) {
        let mut chain: Vec<String> = dependency_stack[index..]
            .iter()
            .map(|item| item.display().to_string())
            .collect();
        chain.push(root.display().to_string());
        return Err(format!("Dependency cycle detected: {}", chain.join(" -> ")));
    }
    dependency_stack.push(root);
    let result = build_project_at_inner(
        project_root,
        preloaded_config,
        profile,
        target,
        explicit_target,
        exclude_dirs,
        force,
        verbose,
        workspace_ctx,
        resolve_options,
        cancel,
        rep,
        dependency_stack,
    );
    dependency_stack.pop();
    result
}

/// Builds one DCR package after the dependency-cycle guard has been installed.
#[allow(clippy::too_many_arguments)]
fn build_project_at_inner(
    project_root: &Path,
    preloaded_config: Option<&Config>,
    profile: &str,
    target: Option<&str>,
    explicit_target: bool,
    exclude_dirs: &[std::path::PathBuf],
    force: bool,
    verbose: bool,
    workspace_ctx: Option<&WorkspaceBuildContext<'_>>,
    resolve_options: ResolveOptions,
    cancel: &Arc<AtomicBool>,
    rep: &mut dyn BuildReporter,
    dependency_stack: &mut Vec<PathBuf>,
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Build interrupted".to_string());
    }
    let workspace_root = workspace_ctx.map(|ctx| ctx.root);
    let items = check_dir(project_root.to_str())
        .map_err(|_| "Failed to read project directory".to_string())?;
    if !items.contains(&"dcr.toml".to_string()) {
        return Err("dcr.toml file not found".to_string());
    }
    let config_path = project_root.join("dcr.toml");
    let mut owned_config: Option<Config> = if preloaded_config.is_some() && workspace_ctx.is_none()
    {
        None
    } else {
        Some(Config::open(&config_path.to_string_lossy()).map_err(|err| err.to_string())?)
    };
    // Inherit build fields from workspace root if configured
    if let Some(ws_ctx) = workspace_ctx
        && let Some(cfg) = owned_config.as_mut()
    {
        let has_inherit = cfg
            .get("build.inherit")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if has_inherit {
            cfg.merge_parent(ws_ctx.root_config);
        }
    }
    let config: &Config = match (&owned_config, preloaded_config) {
        (Some(c), _) => c,
        (None, Some(c)) => c,
        (None, None) => unreachable!("config loaded when preloaded_config is None"),
    };
    let project_name = get_config_str(config, "package.name");
    let project_version = get_config_str(config, "package.version");
    let host_target = default_target_triple();
    let build_target_config = get_build_string_with_profile(config, "target", profile);
    let has_explicit_target = explicit_target || !build_target_config.is_empty();
    let explicit_build_target = explicit_target
        .then_some(target)
        .flatten()
        .filter(|t| !t.trim().is_empty())
        .map(|t| {
            let normalized = normalize_target_os(t);
            if normalized.is_empty() {
                host_target.clone()
            } else {
                normalized.to_string()
            }
        });
    let configured_build_target = || {
        if build_target_config.is_empty() {
            None
        } else {
            let normalized = normalize_target_os(&build_target_config);
            if normalized.is_empty() {
                None
            } else {
                Some(normalized.to_string())
            }
        }
    };
    let implicit_build_target = || {
        target
            .filter(|t| !t.trim().is_empty())
            .map(|t| normalize_target_os(t).to_string())
    };
    let build_target_owned = explicit_build_target
        .or_else(configured_build_target)
        .or_else(implicit_build_target)
        .unwrap_or(host_target);
    let build_target = Some(build_target_owned.as_str());
    let pkg_config_static =
        get_bool_with_profile_and_target(config, "pkg_config_static", profile, build_target, false);
    let build_language = get_language_with_profile(config, profile)?;
    let build_qt = get_bool_with_profile(config, "qt", profile, false);
    let lang_key = primary_language(&build_language);
    let build_standard = get_lang_string(config, &lang_key, "standard", profile, build_target)
        .unwrap_or_else(|| {
            get_string_with_profile_and_target(config, "standard", profile, build_target)
        });
    let build_cxx_standard =
        get_lang_string(config, &lang_key, "cxx_standard", profile, build_target).unwrap_or_else(
            || get_string_with_profile_and_target(config, "cxx_standard", profile, build_target),
        );
    let build_kind = get_string_with_profile_and_target(config, "kind", profile, build_target);
    let build_platform =
        get_string_with_profile_and_target(config, "platform", profile, build_target);
    let mut build_type = get_string_with_profile_and_target(config, "type", profile, build_target);
    if build_type.is_empty() {
        build_type = get_config_str(config, "package.type");
    }
    let tc_ar = get_config_value(config, "toolchain", "ar", profile, build_target)
        .or_else(|| get_config_opt(config, "toolchain.ar"));
    let tc_ld = get_config_value(config, "toolchain", "ld", profile, build_target)
        .or_else(|| get_config_opt(config, "toolchain.ld"));
    let tc_uic = get_config_value(config, "toolchain", "uic", profile, build_target)
        .or_else(|| get_config_opt(config, "toolchain.uic"));
    let tc_moc = get_config_value(config, "toolchain", "moc", profile, build_target)
        .or_else(|| get_config_opt(config, "toolchain.moc"));
    let tc_rcc = get_config_value(config, "toolchain", "rcc", profile, build_target)
        .or_else(|| get_config_opt(config, "toolchain.rcc"));
    let mut build_cflags = resolve_cflags(config, &lang_key, profile, build_target)?;
    let mut build_ldflags =
        get_list_with_profile_and_target(config, "ldflags", profile, build_target)?;
    let build_ldscript =
        get_string_with_profile_and_target(config, "ldscript", profile, build_target);
    if !build_ldscript.is_empty() {
        build_ldflags.push(format!("-T{}", build_ldscript));
    }

    // Новые поля: filename и extension
    let output_filename =
        get_string_with_profile_and_target(config, "filename", profile, build_target);
    let output_extension =
        get_string_with_profile_and_target(config, "extension", profile, build_target);
    let build_excludes =
        get_list_with_profile_and_target(config, "exclude", profile, build_target)?;
    let build_includes =
        get_list_with_profile_and_target(config, "include", profile, build_target)?;
    let build_roots = get_list_with_profile_and_target(config, "roots", profile, build_target)?;
    let src_disable = get_bool_with_profile(config, "src_disable", profile, false);
    let freestanding = get_bool_with_profile(config, "freestanding", profile, false);
    let lto = get_bool_with_profile(config, "lto", profile, false);
    let strip = get_bool_with_profile(config, "strip", profile, false);
    let panic_val = get_string_with_profile_and_target(config, "panic", profile, build_target);
    let panic_abort = panic_val == "abort";
    let pipe = get_bool_with_profile_and_target(config, "pipe", profile, build_target, false);
    let use_linker =
        get_string_with_profile_and_target(config, "use_linker", profile, build_target);
    let codegen_units: usize =
        get_string_with_profile_and_target(config, "codegen-units", profile, build_target)
            .parse()
            .ok()
            .or_else(|| {
                get_config_value_raw(config, "build", "jobs", profile, build_target)
                    .and_then(|v| v.as_integer())
                    .and_then(|n| usize::try_from(n).ok())
            })
            .unwrap_or(0);

    if lto {
        build_cflags.push("-flto".to_string());
        build_ldflags.push("-flto".to_string());
    }
    if strip {
        build_ldflags.push("-s".to_string());
    }

    let build_expects = get_list_with_profile_and_target(config, "expect", profile, build_target)?;
    let pkg_configs =
        get_list_with_profile_and_target(config, "pkg_config", profile, build_target)?;
    let build_generated =
        get_list_with_profile_and_target(config, "generated", profile, build_target)?;
    let build_steps = get_build_steps_with_profile(config, "steps", profile)?;
    let build_post_steps = get_build_steps_with_profile(config, "post_steps", profile)?;

    let resolved_compiler = crate::core::build::resolve::project_compiler(
        config,
        &build_language,
        profile,
        build_target,
    );
    let resolved_linker = resolve_tool("DCR_LD", tc_ld.as_deref());
    if !use_linker.is_empty()
        && resolved_linker.is_none()
        && crate::core::build::builder::builder_for(&resolved_compiler).id() == "cc"
        && !build_ldflags.iter().any(|f| f.starts_with("-fuse-ld="))
        && let Some(flavor) = resolve_linker_flavor(&use_linker)
    {
        build_ldflags.push(format!("-fuse-ld={flavor}"));
    }
    // The host triple is still used for native target-specific configuration and
    // artifact paths, but native Clang must select the platform SDK implicitly.
    // Pass --target only when the user/config explicitly requested a target.
    let compiler_target = if explicit_target { build_target } else { None };
    prepend_clang_target_flag(&mut build_cflags, compiler_target, &resolved_compiler);
    prepend_clang_target_flag(
        &mut build_ldflags,
        compiler_target,
        resolved_linker.as_deref().unwrap_or(&resolved_compiler),
    );
    let resolved_archiver = resolve_tool("DCR_AR", tc_ar.as_deref());

    let out_dir_config = get_build_string_with_profile(config, "out_dir", profile);
    let target_dir_binding = resolve_artifact_target_dir(
        project_root,
        workspace_root,
        profile,
        &build_target_owned,
        &out_dir_config,
        has_explicit_target,
    );
    let target_dir = if target_dir_binding.is_empty() {
        None
    } else {
        Some(target_dir_binding.clone())
    };
    ensure_target_dirs(
        project_root,
        &items,
        profile,
        target_dir,
        workspace_root.is_some(),
    );

    let mut ws_include_dirs = Vec::new();
    let mut ws_lib_dirs = Vec::new();
    let mut ws_libs = Vec::new();

    if let Some(ws_ctx) = workspace_ctx {
        let wroot = ws_ctx.root;
        let ws = ws_ctx.workspace;
        {
            let current_abs = project_root
                .canonicalize()
                .unwrap_or_else(|_| project_root.to_path_buf());
            if let Some(current_member) = ws
                .members
                .iter()
                .find(|m| m.path.canonicalize().unwrap_or_else(|_| m.path.clone()) == current_abs)
            {
                ws_include_dirs = ws.include_dirs(current_member, wroot);
                for dep_name in &current_member.deps {
                    if let Some(dep_member) = ws.members.iter().find(|m| &m.name == dep_name) {
                        let dep_target_lib = dep_member.path.join("target").join("lib");
                        if dep_target_lib.is_dir() {
                            ws_lib_dirs.push(dep_target_lib.to_string_lossy().to_string());
                        }
                        let target_str = build_target
                            .map(normalize_target_os)
                            .filter(|t| !t.is_empty());
                        let rel = match target_str {
                            Some(ref t) => Path::new("target").join(t).join(profile),
                            None => crate::utils::build::native_host_target_rel(profile),
                        };
                        let dep_build_lib1 = dep_member.path.join(&rel);
                        let dep_build_lib2 = wroot.join(&rel);
                        if dep_build_lib1.is_dir() {
                            ws_lib_dirs.push(dep_build_lib1.to_string_lossy().to_string());
                        }
                        if dep_build_lib2.is_dir() {
                            ws_lib_dirs.push(dep_build_lib2.to_string_lossy().to_string());
                        }
                        let dep_toml = dep_member.path.join("dcr.toml");
                        let dep_config = dep_toml
                            .is_file()
                            .then(|| Config::open(&dep_toml.to_string_lossy()).ok())
                            .flatten();
                        let is_lib = dep_config.as_ref().is_some_and(|dep_config| {
                            let kind = get_string_with_profile_and_target(
                                dep_config,
                                "kind",
                                profile,
                                build_target,
                            );
                            kind == "staticlib" || kind == "sharedlib"
                        });
                        if is_lib {
                            // Mirror `package_library`: a member's artifact is
                            // copied into the `lib` of the nearest `target`
                            // ancestor of that member's artifact directory.
                            let dep_out_dir = dep_config
                                .as_ref()
                                .map(|dep_config| {
                                    get_build_string_with_profile(dep_config, "out_dir", profile)
                                })
                                .unwrap_or_default();
                            let dep_target_dir = resolve_artifact_target_dir(
                                &dep_member.path,
                                Some(wroot),
                                profile,
                                build_target_owned.as_str(),
                                &dep_out_dir,
                                has_explicit_target,
                            );
                            let dep_lib_root =
                                find_target_root(&dep_target_dir, &dep_member.path.join("target"))
                                    .join("lib");
                            ws_libs.push(crate::core::deps::package_link_name(
                                &dep_member.path,
                                &dep_member.name,
                                profile,
                                build_target,
                                Some(&dep_lib_root),
                            ));
                        }
                    }
                }
            }
        }
    }

    let mut resolved = resolve_deps(config, profile, build_target, project_root, resolve_options)?;
    resolved.include_dirs.extend(ws_include_dirs);
    resolved.lib_dirs.extend(ws_lib_dirs);
    resolved.libs.extend(ws_libs);

    let mut built_roots = std::collections::HashSet::new();
    let mut transitive_roots = std::collections::HashSet::new();
    let direct_package_roots = resolved.package_roots.clone();
    for dep_root in &direct_package_roots {
        if !built_roots.insert(dep_root.clone()) {
            continue;
        }
        let dep_root = Path::new(dep_root);
        let dep_config =
            Config::open(&dep_root.join("dcr.toml").to_string_lossy()).map_err(|_| {
                format!(
                    "DCR dependency is missing dcr.toml at {}",
                    dep_root.display()
                )
            })?;
        let name = get_config_str(&dep_config, "package.name");
        let version = get_config_str(&dep_config, "package.version");
        let dep_has_deps = dep_config
            .get("dependencies")
            .and_then(|v| v.as_table())
            .is_some_and(|t| !t.is_empty());
        rep.on_event(BuildEvent::DepBuilding {
            name: &name,
            version: &version,
        });
        build_project_at_with_stack(
            dep_root,
            Some(&dep_config),
            profile,
            build_target,
            has_explicit_target,
            &[],
            force,
            verbose,
            None,
            resolve_options,
            cancel,
            &mut *rep,
            dependency_stack,
        )?;
        rep.on_event(BuildEvent::DepReady {
            name: &name,
            version: &version,
            rebuilt: true,
        });
        if dep_has_deps {
            extend_transitive_link_deps(
                dep_root,
                Some(&dep_config),
                profile,
                build_target,
                &mut resolved,
                &mut transitive_roots,
                resolve_options,
            )?;
        }
    }

    resolved.validate_built_dirs()?;
    let pkg_cache_dir = project_root.join("target");
    let pkg_resolution = resolve_pkg_config_cached(
        Some(&pkg_cache_dir),
        &pkg_configs,
        &build_cflags,
        &build_ldflags,
        PkgConfigOptions {
            static_linking: pkg_config_static,
        },
        force,
    )?;
    let (mut resolved_cflags, mut resolved_ldflags) =
        (pkg_resolution.cflags, pkg_resolution.ldflags);
    resolved_cflags.extend(resolved.cflags.clone());
    resolved_ldflags.extend(resolved.ldflags.clone());
    let mut combined_excludes = Vec::new();
    for dir in exclude_dirs {
        combined_excludes.push(dir.clone());
    }
    let mut exclude_patterns = Vec::new();
    for raw in build_excludes {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = trimmed.replace('\\', "/");
        if common::has_glob_magic(&normalized) {
            exclude_patterns.push(normalized);
            continue;
        }
        let p = Path::new(trimmed);
        if p.is_absolute() {
            combined_excludes.push(p.to_path_buf());
            exclude_patterns.push(normalized);
        } else {
            combined_excludes.push(project_root.join(p));
            exclude_patterns.push(normalized);
        }
    }
    let mut combined_includes: Vec<String> = Vec::new();
    combined_includes.extend(exclude_patterns.iter().map(|v| format!("!{v}")));
    combined_includes.extend(build_includes.iter().map(|v| v.replace('\\', "/")));

    let mut source_roots: Vec<PathBuf> = Vec::new();
    for raw in &build_roots {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        if p.is_absolute() {
            source_roots.push(p.to_path_buf());
        } else {
            source_roots.push(project_root.join(p));
        }
    }
    if !src_disable && source_roots.is_empty() {
        source_roots.push(project_root.join("src"));
    }

    let mut merged_include_dirs = resolved.include_dirs.clone();
    for raw in &build_includes {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = trimmed.replace('\\', "/");
        if common::has_glob_magic(&normalized) {
            continue;
        }
        let p = Path::new(trimmed);
        let dir = if p.is_absolute() {
            p.to_path_buf()
        } else {
            project_root.join(p)
        };
        if dir.is_dir() {
            merged_include_dirs.push(dir.to_string_lossy().to_string());
        }
    }

    let version_info = parse_version_info(&project_version);
    let resolved_cflags: Vec<String> = resolved_cflags
        .iter()
        .map(|f| substitute_vars(f, &version_info, profile, &project_name))
        .map(|f| absolutize_flag_path(&f, project_root, &["-isystem", "-idirafter", "-I", "-i"]))
        .collect();
    let modified_ldflags: Vec<String> = resolved_ldflags
        .iter()
        .map(|f| substitute_vars(f, &version_info, profile, &project_name))
        .map(|f| absolutize_flag_path(&f, project_root, &["-L", "-T"]))
        .collect();
    let merged_include_dirs: Vec<String> = merged_include_dirs
        .iter()
        .map(|f| substitute_vars(f, &version_info, profile, &project_name))
        .collect();
    let needs_qt_tools = build_qt || !build_steps.is_empty() || !build_post_steps.is_empty();
    let tool_execs = if needs_qt_tools {
        resolve_toolchain_execs(&tc_uic, &tc_moc, &tc_rcc, &pkg_configs)
    } else {
        ToolchainExecs {
            uic: tc_uic.unwrap_or_else(|| "uic".to_string()),
            moc: tc_moc.unwrap_or_else(|| "moc".to_string()),
            rcc: tc_rcc.unwrap_or_else(|| "rcc".to_string()),
        }
    };
    let mut ctx = BuildContext {
        force_relink: false,
        profile,
        project_name: &project_name,
        compiler: &resolved_compiler,
        language: &build_language,
        standard: &build_standard,
        cxx_standard: &build_cxx_standard,
        target: build_target,
        target_dir: if target_dir_binding.is_empty() {
            None
        } else {
            Some(target_dir_binding.as_str())
        },
        kind: normalize_kind(&build_kind),
        platform: normalize_platform(&build_platform),
        linker: resolved_linker.as_deref(),
        archiver: resolved_archiver.as_deref(),
        moc: Some(&tool_execs.moc),
        uic: Some(&tool_execs.uic),
        rcc: Some(&tool_execs.rcc),
        package_type: if build_type.is_empty() {
            None
        } else {
            Some(build_type.as_str())
        },
        freestanding,
        panic_abort,
        pipe,
        codegen_units,
        source_roots: &source_roots,
        exclude_dirs: &combined_excludes,
        include_paths: &combined_includes,
        include_dirs: &merged_include_dirs,
        lib_dirs: &resolved.lib_dirs,
        libs: &resolved.libs,
        cflags: &resolved_cflags,
        ldflags: &modified_ldflags,
        output_filename: if output_filename.is_empty() {
            None
        } else {
            Some(output_filename.as_str())
        },
        output_extension: if output_extension.is_empty() {
            None
        } else {
            Some(output_extension.as_str())
        },
        verbose,
        qt: build_qt,
        precollected_sources: None,
        precollected_libs: None,
    };
    let step_flags = build_step_flags(&resolved_cflags, &resolved.include_dirs, &resolved_compiler);
    let step_vars = StepVars {
        profile,
        version: &version_info.full,
        version_major: &version_info.major,
        version_minor: &version_info.minor,
        version_patch: &version_info.patch,
        version_suffix: &version_info.suffix,
        version_suffix_dash: &version_info.suffix_dash,
    };
    let mut steps_dirty = build_steps_need_run(&build_steps, &step_vars)?;
    if force {
        steps_dirty = true;
    }
    if steps_dirty {
        clean_generated_files(&build_generated)?;
        run_build_steps(
            &build_steps,
            &tool_execs,
            &step_flags,
            &step_vars,
            cancel,
            rep,
        )?;
    }
    let sources = collect_sources(&ctx)?;
    let headers = collect_header_files(&ctx, project_root)?;
    let lib_files = collect_lib_files(&ctx);
    let abs_project_root = crate::utils::fs::canonicalize_path(project_root);
    let external_include_roots: Vec<PathBuf> = ctx
        .include_dirs
        .iter()
        .map(|d| crate::utils::fs::absolute_join(&abs_project_root, Path::new(d)))
        .filter(|p| !common::path_is_under_normalized(p, &abs_project_root))
        .collect();
    let tracks_ext_headers = !external_include_roots.is_empty()
        && crate::core::build::builder::builder_for(&resolved_compiler).id() == "cc";
    let tracked_ext_headers = if tracks_ext_headers {
        read_external_headers(ctx.profile, ctx.target_dir, ctx.project_name)
    } else {
        None
    };
    let ext_header_slice: &[PathBuf] = tracked_ext_headers.as_deref().unwrap_or(&[]);
    let lock_path = project_root.join("dcr.lock");
    let fingerprint = compute_build_fingerprint(
        &ctx,
        config.raw_text(),
        &lock_path,
        &sources,
        &headers,
        ext_header_slice,
        &lib_files,
    )?;
    let is_library =
        ctx.package_type == Some("lib") || matches!(ctx.kind, "staticlib" | "sharedlib");
    let package_root = ctx
        .target_dir
        .map(|dir| find_target_root(dir, &project_root.join("target")))
        .unwrap_or_else(|| project_root.join("target"));
    let can_trust_ext_headers =
        !resolved.has_cmake || (tracks_ext_headers && tracked_ext_headers.is_some());
    ctx.force_relink = force || !should_skip_build(&ctx, &fingerprint);
    let mut skip = can_trust_ext_headers && !ctx.force_relink;
    if skip && is_library {
        let include = package_root.join("include");
        skip = headers
            .values()
            .all(|relative| include.join(relative).is_file());
    }
    let debug_enabled = std::env::var("DCR_DEBUG").is_ok();
    if steps_dirty {
        skip = false;
    }
    if force {
        skip = false;
    }
    if skip && !debug_enabled {
        return Ok(());
    }
    ctx.precollected_sources = Some(&sources);
    ctx.precollected_libs = Some(&lib_files);
    if !skip {
        rep.on_event(BuildEvent::Compiling {
            name: &project_name,
            version: &project_version,
        });
        run_compile(&ctx, cancel, rep)?;
        if cancel.load(Ordering::SeqCst) {
            return Err("Build interrupted".to_string());
        }
    }
    if is_library {
        let shared = workspace_root.is_some() || config.get("workspace").is_some();
        package_library(
            &ctx,
            &headers,
            &package_root,
            shared.then_some(project_root),
        )?;
    }
    if !skip {
        let final_fingerprint = if tracks_ext_headers {
            let obj_dir = match ctx.target_dir {
                Some(dir) => Path::new(dir).join("obj"),
                None => project_root.join("target").join(ctx.profile).join("obj"),
            };
            if let Some(discovered) = common::collect_external_dep_headers(
                &obj_dir,
                &sources,
                "o",
                &abs_project_root,
                &external_include_roots,
            ) {
                write_external_headers(ctx.profile, ctx.target_dir, ctx.project_name, &discovered)?;
                if discovered.as_slice() != ext_header_slice {
                    compute_build_fingerprint(
                        &ctx,
                        config.raw_text(),
                        &lock_path,
                        &sources,
                        &headers,
                        &discovered,
                        &lib_files,
                    )?
                } else {
                    fingerprint
                }
            } else {
                remove_external_headers(ctx.profile, ctx.target_dir, ctx.project_name);
                fingerprint
            }
        } else {
            fingerprint
        };
        write_build_fingerprint(&ctx, &final_fingerprint)?;
    }
    let mut post_steps_dirty = build_steps_need_run(&build_post_steps, &step_vars)?;
    if force {
        post_steps_dirty = true;
    }
    if post_steps_dirty {
        run_build_steps(
            &build_post_steps,
            &tool_execs,
            &step_flags,
            &step_vars,
            cancel,
            rep,
        )?;
    }
    verify_expectations(&build_expects, &step_vars)?;
    if let Some(archive) = &config.typed().archive {
        let out = archive.output.replace("{profile}", profile);
        rep.on_event(BuildEvent::Packing { path: &out });
        #[cfg(feature = "archive")]
        {
            super::archive::pack_archive(project_root, archive, profile)?;
        }
        #[cfg(not(feature = "archive"))]
        {
            let _ = (project_root, archive, profile, out);
            return Err(
                "disk image packing requires building dcr with --features archive".to_string(),
            );
        }
    }
    Ok(())
}

/// Adds link flags needed by dependencies of a static DCR library.
/// Static archives do not contain their own dependency objects, so the final
/// consumer must link every transitive package in dependency order.
fn extend_transitive_link_deps(
    package_root: &Path,
    preloaded_config: Option<&Config>,
    profile: &str,
    target: Option<&str>,
    consumer_deps: &mut crate::core::deps::common::ResolvedDeps,
    visited: &mut std::collections::HashSet<PathBuf>,
    resolve_options: ResolveOptions,
) -> Result<(), String> {
    let root = package_root
        .canonicalize()
        .unwrap_or_else(|_| package_root.to_path_buf());
    if !visited.insert(root.clone()) {
        return Ok(());
    }
    let owned_config;
    let config: &Config = match preloaded_config {
        Some(c) => c,
        None => {
            owned_config = Config::open(&root.join("dcr.toml").to_string_lossy())
                .map_err(|err| err.to_string())?;
            &owned_config
        }
    };
    let deps = resolve_deps(config, profile, target, &root, resolve_options)?;
    consumer_deps.include_dirs.extend(deps.include_dirs);
    consumer_deps.lib_dirs.extend(deps.lib_dirs);
    consumer_deps.libs.extend(deps.libs);
    consumer_deps.has_cmake |= deps.has_cmake;
    consumer_deps.cflags.extend(deps.cflags);
    consumer_deps.ldflags.extend(deps.ldflags);
    for child_root in deps.package_roots {
        extend_transitive_link_deps(
            Path::new(&child_root),
            None,
            profile,
            target,
            consumer_deps,
            visited,
            resolve_options,
        )?;
    }
    Ok(())
}

/// Converts relative paths in flags to absolute paths based on project root for include and link flags.
fn absolutize_flag_path(flag: &str, project_root: &Path, prefixes: &[&str]) -> String {
    for prefix in prefixes {
        if let Some(rest) = flag.strip_prefix(prefix) {
            if rest.is_empty() {
                return flag.to_string();
            }
            if rest.starts_with('/') || rest.starts_with('@') {
                return flag.to_string();
            }
            if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
                return flag.to_string();
            }
            let abs = project_root.join(rest);
            let path = abs.to_string_lossy().replace('\\', "/");
            return format!("{prefix}{path}");
        }
    }
    flag.to_string()
}

/// Finds the nearest ancestor directory named "target" starting from the given dir.
fn find_target_root(dir: &str, fallback: &Path) -> PathBuf {
    let p = Path::new(dir);
    for ancestor in p.ancestors() {
        if ancestor.file_name().and_then(|n| n.to_str()) == Some("target") {
            return ancestor.to_path_buf();
        }
    }
    fallback.to_path_buf()
}

/// Packages the built library by copying headers and libs to the target include and lib directories.
fn package_library(
    ctx: &BuildContext,
    headers: &super::cache::Headers,
    target_root: &Path,
    workspace_member: Option<&Path>,
) -> Result<(), String> {
    let include_dir = target_root.join("include");
    let lib_dir = target_root.join("lib");

    // A standalone package owns its entire include directory. Sync
    // incrementally so unchanged headers keep their mtime and do not trigger
    // unnecessary recompilation of downstream consumers.
    fs::create_dir_all(&include_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(&lib_dir).map_err(|e| e.to_string())?;

    if let Some(member) = workspace_member {
        package_workspace_headers(target_root, member, headers)?;
    } else {
        sync_standalone_headers(&include_dir, headers)?;
    }

    let mut outputs = Vec::new();
    if ctx.kind == "staticlib" || ctx.kind == "sharedlib" {
        outputs.push(crate::core::build::cache::build_output_path(ctx));
    } else if ctx.kind == "any" {
        if let Some(path) = crate::core::build::builder::artifact::resolve_artifact_path(
            "staticlib",
            ctx.profile,
            ctx.project_name,
            ctx.target_dir,
            ctx.output_filename,
            ctx.output_extension,
        ) {
            outputs.push(path);
        }
        if let Some(path) = crate::core::build::builder::artifact::resolve_artifact_path(
            "sharedlib",
            ctx.profile,
            ctx.project_name,
            ctx.target_dir,
            ctx.output_filename,
            ctx.output_extension,
        ) {
            outputs.push(path);
        }
    }

    for output in outputs {
        let path = Path::new(&output);
        if path.exists()
            && let Some(name) = path.file_name()
        {
            let dest = lib_dir.join(name);
            if file_differs(path, &dest) {
                fs::copy(path, dest)
                    .map_err(|e| format!("Failed to copy lib {:?}: {}", path, e))?;
            }
        }
    }

    Ok(())
}

fn file_differs(src: &Path, dest: &Path) -> bool {
    let Ok(src_meta) = fs::metadata(src) else {
        return true;
    };
    let Ok(dest_meta) = fs::metadata(dest) else {
        return true;
    };
    if src_meta.len() != dest_meta.len() {
        return true;
    }
    !matches!((src_meta.modified(), dest_meta.modified()), (Ok(s), Ok(d)) if d >= s)
}

fn sync_standalone_headers(
    include_dir: &Path,
    headers: &super::cache::Headers,
) -> Result<(), String> {
    let expected: std::collections::HashSet<&Path> =
        headers.values().map(PathBuf::as_path).collect();
    prune_stale_headers(include_dir, include_dir, &expected)?;
    copy_headers(include_dir, headers)
}

fn prune_stale_headers(
    root: &Path,
    dir: &Path,
    expected: &std::collections::HashSet<&Path>,
) -> Result<(), String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if path.is_dir() {
            prune_stale_headers(root, &path, expected)?;
            if fs::read_dir(&path)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false)
            {
                let _ = fs::remove_dir(&path);
            }
        } else if let Ok(rel) = path.strip_prefix(root)
            && !expected.contains(rel)
        {
            fs::remove_file(&path)
                .map_err(|e| format!("Failed to remove stale header {:?}: {}", path, e))?;
        }
    }
    Ok(())
}

fn copy_headers(include_dir: &Path, headers: &super::cache::Headers) -> Result<(), String> {
    for (header, relative) in headers {
        let dest = include_dir.join(relative);
        if !file_differs(header, &dest) {
            continue;
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create header directory {:?}: {}", parent, e))?;
        }
        fs::copy(header, &dest)
            .map_err(|e| format!("Failed to copy header {:?}: {}", header, e))?;
    }
    Ok(())
}

fn package_workspace_headers(
    target_root: &Path,
    member: &Path,
    headers: &super::cache::Headers,
) -> Result<(), String> {
    use std::collections::BTreeMap;

    let include = target_root.join("include");
    let index = target_root.join(".dcr-headers.json");
    // Separate the lock from the index so an atomic rename keeps the lock valid.
    let lock =
        fs::File::create(target_root.join(".dcr-headers.lock")).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let mut owners: BTreeMap<PathBuf, PathBuf> = match fs::read(&index) {
        Ok(data) => {
            serde_json::from_slice(&data).map_err(|e| format!("Invalid header index: {e}"))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(e.to_string()),
    };
    let member = crate::utils::fs::canonicalize_path(member);
    let base = crate::utils::fs::canonicalize_path(target_root);
    let member = member
        .strip_prefix(base.parent().unwrap_or(&base))
        .unwrap_or(&member)
        .to_path_buf();
    let mut stale = std::collections::BTreeSet::new();
    for (path, owner) in &owners {
        if owner == &member {
            stale.insert(path.clone());
        }
    }
    for path in headers.values() {
        if let Some(owner) = owners.get(path)
            && owner != &member
        {
            return Err(format!(
                "Workspace header {} is exported by both {} and {}",
                path.display(),
                owner.display(),
                member.display()
            ));
        }
        stale.remove(path);
        owners.insert(path.clone(), member.clone());
    }
    copy_headers(&include, headers)?;
    for path in stale {
        if !path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return Err(format!("Invalid packaged header path: {}", path.display()));
        }
        if let Err(e) = fs::remove_file(include.join(&path))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!(
                "Failed to remove old header {}: {e}",
                path.display()
            ));
        }
        owners.remove(&path);
    }
    let data = serde_json::to_vec(&owners).map_err(|e| e.to_string())?;
    crate::utils::fs::atomic_write(&index, data).map_err(|e| e.to_string())
}

/// Holds the resolved executable paths for Qt tools.
pub(crate) struct ToolchainExecs {
    pub(crate) uic: String,
    pub(crate) moc: String,
    pub(crate) rcc: String,
}

/// Resolves the paths for uic, moc, and rcc tools, preferring configured values or pkg-config/Qt6 variants.
fn resolve_toolchain_execs(
    uic: &Option<String>,
    moc: &Option<String>,
    rcc: &Option<String>,
    pkg_configs: &[String],
) -> ToolchainExecs {
    let qt_bins = resolve_qt_host_bins(pkg_configs);
    ToolchainExecs {
        uic: resolve_qt_tool(uic, qt_bins.as_deref(), "uic"),
        moc: resolve_qt_tool(moc, qt_bins.as_deref(), "moc"),
        rcc: resolve_qt_tool(rcc, qt_bins.as_deref(), "rcc"),
    }
}

/// Resolves a Qt tool path, falling back to Qt6 variants if not found in standard locations.
fn resolve_qt_tool(configured: &Option<String>, qt_bins: Option<&Path>, tool: &str) -> String {
    if let Some(value) = configured {
        return value.clone();
    }
    if let Some(dir) = qt_bins {
        let candidate = dir.join(tool);
        if candidate.is_file() {
            return candidate.to_string_lossy().to_string();
        }
        if cfg!(target_os = "windows") {
            let candidate = dir.join(format!("{tool}.exe"));
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
        }
    }
    if let Some(candidate) = detect_qt6_tool_variant(tool) {
        return candidate;
    }
    tool.to_string()
}

/// Queries pkg-config for Qt6 host bin directories for the given packages.
fn resolve_qt_host_bins(pkgs: &[String]) -> Option<PathBuf> {
    let qt_pkgs: Vec<&String> = pkgs.iter().filter(|p| p.starts_with("Qt6")).collect();
    if qt_pkgs.is_empty() {
        return None;
    }
    let preferred = ["Qt6Core", "Qt6Widgets", "Qt6Gui"];
    for name in preferred {
        if let Some(dir) = query_pkg_config_var(name, "host_bins") {
            return Some(dir);
        }
        if let Some(dir) = query_pkg_config_var(name, "libexecdir")
            && let Some(bin) = qt_bins_from_libexec(&dir)
        {
            return Some(bin);
        }
        if let Some(dir) = query_pkg_config_var(name, "bindir") {
            return Some(dir);
        }
    }
    for pkg in qt_pkgs {
        if let Some(dir) = query_pkg_config_var(pkg, "host_bins") {
            return Some(dir);
        }
        if let Some(dir) = query_pkg_config_var(pkg, "libexecdir")
            && let Some(bin) = qt_bins_from_libexec(&dir)
        {
            return Some(bin);
        }
        if let Some(dir) = query_pkg_config_var(pkg, "bindir") {
            return Some(dir);
        }
    }
    None
}

/// Executes pkg-config to get a variable value for a package and returns the path if valid.
fn query_pkg_config_var(pkg: &str, var: &str) -> Option<PathBuf> {
    let output = std::process::Command::new(crate::utils::build::pkg_config_executable())
        .arg(format!("--variable={var}"))
        .arg(pkg)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    if path.is_dir() { Some(path) } else { None }
}

/// Extracts tool binaries from a libexec directory or its bin subdirectory.
fn qt_bins_from_libexec(libexec: &Path) -> Option<PathBuf> {
    for tool in ["moc", "uic", "rcc"] {
        if libexec.join(tool).is_file() {
            return Some(libexec.to_path_buf());
        }
        if cfg!(target_os = "windows") && libexec.join(format!("{tool}.exe")).is_file() {
            return Some(libexec.to_path_buf());
        }
    }
    let bin = libexec.join("bin");
    if bin.is_dir() { Some(bin) } else { None }
}

/// Detects if a Qt6 tool variant (like uic6 or uic-qt6) is available on the PATH.
fn detect_qt6_tool_variant(tool: &str) -> Option<String> {
    [format!("{tool}6"), format!("{tool}-qt6")]
        .into_iter()
        .find(|candidate| is_on_path(candidate))
}

/// Resolves `build.use_linker` (e.g. `"auto"`, `"lld"`, `"mold"`, `"gold"`, `"bfd"`).
fn resolve_linker_flavor(setting: &str) -> Option<String> {
    let trimmed = setting.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("auto") {
        if cfg!(target_os = "macos") {
            return None;
        }
        if is_on_path("mold") {
            return Some("mold".to_string());
        }
        if is_on_path("ld.lld") || is_on_path("lld") {
            return Some("lld".to_string());
        }
        return None;
    }
    Some(trimmed.to_string())
}

/// Checks if a command is available either as a file or in the PATH environment variable.
fn is_on_path(cmd: &str) -> bool {
    if Path::new(cmd).is_file() {
        return true;
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(cmd).is_file()))
}

#[cfg(test)]
mod tests {
    use super::absolutize_flag_path;
    use std::path::Path;

    #[test]
    fn absolutize_prefers_long_include_prefixes() {
        let root = Path::new("/pkg");
        let prefs = ["-isystem", "-idirafter", "-I", "-i"];
        assert_eq!(
            absolutize_flag_path("-isystemvendor/inc", root, &prefs),
            "-isystem/pkg/vendor/inc"
        );
        assert_eq!(
            absolutize_flag_path("-idiraftervendor/old", root, &prefs),
            "-idirafter/pkg/vendor/old"
        );
        assert_eq!(
            absolutize_flag_path("-I../inc", root, &prefs),
            "-I/pkg/../inc"
        );
        assert_eq!(
            absolutize_flag_path("-i../inc", root, &prefs),
            "-i/pkg/../inc"
        );
        assert_eq!(
            absolutize_flag_path("-I/usr/include", root, &prefs),
            "-I/usr/include"
        );
    }
}
