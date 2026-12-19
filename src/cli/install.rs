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

mod inventory;

use crate::cli::build::{build, project_build_info};
use crate::cli::r#gen::ProjectInfo;
use crate::core::build::resolve::get_targets;
use crate::core::build_config::{Config, validate_package_name};
use crate::core::deps::register;
use crate::core::workspace::parse_workspace;
use crate::utils::build::{get_config_str, get_string_with_profile};
use crate::utils::fs::{canonicalize_path, home_dir, with_dir};
use crate::utils::{help::HelpBuilder, output};
use std::env;
use std::path::{Path, PathBuf};

enum Source<'a> {
    Path(&'a str),
    Registry(&'a str),
}

pub fn install(args: &[String]) -> i32 {
    if args.first().is_some_and(|s| s == "--help" || s == "-h") {
        let mut help = HelpBuilder::new("dcr install");
        help.description("Build a release application and install it in dcrup's bin directory.")
            .note("Defaults to ~/.dcr/bin. Set DCRUP_BIN to override the destination.");
        help.section("USAGE")
            .example("dcr install --path <directory> [--force]")
            .example("dcr install <name> [--force]")
            .example("dcr install --list");
        help.section("OPTIONS")
            .item(
                "--path <directory>",
                "Use a local project containing dcr.toml",
            )
            .item("--force", "Replace an existing executable")
            .item(
                "--list",
                "Show installed packages, versions and executable paths",
            );
        help.example("dcr install --path .");
        help.render();
        return 0;
    }
    let result = if matches!(args, [flag] if flag == "--list") {
        install_dir().and_then(|bin| inventory::list(&bin))
    } else {
        run(args)
    };
    exit_code(result)
}

pub fn uninstall(args: &[String]) -> i32 {
    match args {
        [arg] if arg == "--help" || arg == "-h" => {
            let mut help = HelpBuilder::new("dcr uninstall");
            help.description("Remove an installed application by its package name.")
                .note("Use dcr install --list to find the package name.");
            help.section("USAGE").example("dcr uninstall <name>");
            help.render();
            0
        }
        [name] if !name.is_empty() && !name.starts_with('-') => {
            exit_code(install_dir().and_then(|bin| inventory::uninstall(&bin, name)))
        }
        _ => exit_code(Err("Usage: dcr uninstall <name>".into())),
    }
}

fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(message) => {
            output::error!("{message}");
            1
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let mut source = None;
    let mut force = false;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--force" => force = true,
            "--path" if source.is_none() => {
                let dir = args
                    .next()
                    .filter(|dir| !dir.is_empty() && !dir.starts_with("--"))
                    .ok_or("--path requires a project directory")?;
                source = Some(Source::Path(dir));
            }
            name if !name.starts_with('-') && !name.is_empty() && source.is_none() => {
                validate_package_name(name).map_err(|e| e.to_string())?;
                source = Some(Source::Registry(name));
            }
            _ => {
                return Err(format!(
                    "Unexpected argument `{arg}`. Use dcr install --path <directory> or dcr install <name>"
                ));
            }
        }
    }
    let source = source.ok_or("Usage: dcr install --path <directory> or dcr install <name>")?;
    let root = match source {
        Source::Path(dir) => PathBuf::from(dir),
        Source::Registry(name) => registry_source(name)?,
    };
    let root = canonicalize_path(&root);
    let manifest = root.join("dcr.toml");
    let config = Config::open(&manifest.to_string_lossy())
        .map_err(|e| format!("Cannot install from {}: {e}", manifest.display()))?;
    if let Source::Registry(name) = source
        && get_config_str(&config, "package.name") != name
    {
        return Err(format!(
            "Registry entry `{name}` does not match package.name in {}",
            manifest.display()
        ));
    }

    let info = application_info(&root, &config)?;
    let artifact = Path::new(
        info.artifact_path
            .as_deref()
            .ok_or("Missing binary output path")?,
    );
    let filename = artifact
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Missing executable filename")?;
    let bin = install_dir()?;
    let destination = inventory::binary_path(&bin, filename)?;
    if !force && destination.symlink_metadata().is_ok() {
        return Err(format!(
            "{} already exists. Use --force to replace it",
            destination.display()
        ));
    }
    if canonicalize_path(&destination) == artifact {
        return Err("The build output already points to the install destination".into());
    }

    with_dir(&root, || {
        if build(&["--release".to_string()]) != 0 {
            return Err("Installation stopped because the release build failed".into());
        }
        Ok(())
    })?;
    let name = match source {
        Source::Registry(name) => name,
        Source::Path(_) => &info.name,
    };
    inventory::install(&bin, name, &info.version, filename, artifact, force).map_err(|e| {
        format!(
            "Cannot install {} to {}: {e}",
            artifact.display(),
            destination.display()
        )
    })?;
    output::emit_event(
        "installed",
        serde_json::json!({"name": name, "version": info.version, "path": destination}),
        &format!("installed {}", destination.display()),
    );
    Ok(())
}

fn registry_source(name: &str) -> Result<PathBuf, String> {
    let package = register::resolve_package_from_registry(name).map_err(|e| {
        format!("Cannot install `{name}`: {e}. For local projects use dcr install --path .")
    })?;
    if package.get("git").is_none() {
        return register::package_root_from_registry_info(&package);
    }
    let field = |key: &str| package.get(key).and_then(|v| v.as_str());
    let url = field("git")
        .filter(|url| !url.trim().is_empty())
        .ok_or("Registry entry requires a non-empty Git URL")?;
    let refs = ["branch", "tag", "rev"];
    if refs
        .iter()
        .filter(|key| package.get(**key).is_some())
        .count()
        > 1
        || refs.iter().any(|key| {
            package.get(*key).is_some()
                && field(key).is_none_or(|r| r.trim().is_empty() || r.starts_with('-'))
        })
    {
        return Err(format!(
            "Invalid Git ref for `{name}`. Specify at most one branch, tag or rev"
        ));
    }
    register::fetch_git_dependency_with_options(
        url,
        field("branch"),
        field("tag"),
        field("rev"),
        false,
        None,
    )
}

fn application_info(root: &Path, config: &Config) -> Result<ProjectInfo, String> {
    let mut member_config;
    let workspace;
    let (project, config, workspace_root) = if config.is_workspace_only() {
        workspace =
            parse_workspace(config, "release", None, root)?.ok_or("Workspace has no members")?;
        let member = workspace
            .main_member()
            .ok_or("Workspace has no main application")?;
        member_config = Config::open(&member.path.join("dcr.toml").to_string_lossy())
            .map_err(|e| e.to_string())?;
        if member_config.get("build.inherit").and_then(|v| v.as_bool()) == Some(true) {
            member_config.merge_parent(config);
        }
        (member.path.as_path(), &member_config, Some(root))
    } else {
        (root, config, None)
    };
    let targets = get_targets(config, "release")?;
    let target = get_string_with_profile(config, "target", "release");
    let selected = if workspace_root.is_some() || !target.is_empty() {
        None
    } else {
        match targets.as_slice() {
            [] => None,
            [one] => Some(one.as_str()),
            _ => return Err("dcr install requires a single build target".into()),
        }
    };
    project_build_info(project, config, "release", selected, workspace_root)
        .filter(|info| info.kind == "bin" && get_config_str(config, "package.type") != "lib")
        .ok_or_else(|| "dcr install requires a binary application (build.kind = 'bin')".into())
}

/// Match the public PATH entry chosen by dcrup.sh and dcrup.ps1.
fn install_dir() -> Result<PathBuf, String> {
    let configured = |key| {
        env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(bin) = configured("DCRUP_BIN") {
        return Ok(bin);
    }
    if let Some(home) = configured("DCRUP_HOME") {
        return Ok(home.join("bin"));
    }
    #[cfg(windows)]
    if let Some(data) = configured("ProgramData") {
        let system_bin = data.join("dcr").join("bin");
        let system = env::var("DCRUP_SYSTEM").is_ok_and(|value| {
            !matches!(
                value.to_ascii_lowercase().as_str(),
                "" | "0" | "false" | "no" | "off"
            )
        });
        if system
            || env::current_exe()
                .map_err(|e| e.to_string())?
                .parent()
                .is_some_and(|dir| dir.as_os_str().eq_ignore_ascii_case(system_bin.as_os_str()))
        {
            return Ok(system_bin);
        }
    }
    home_dir()
        .filter(|home| !home.as_os_str().is_empty())
        .map(|home| home.join(".dcr").join("bin"))
        .ok_or_else(|| "Cannot locate the DCR bin directory. Set DCRUP_BIN".into())
}
