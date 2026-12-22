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
use crate::core::deps::{common::ResolveOptions, resolve_deps};
use crate::core::workspace::parse_workspace;
use crate::utils::build::{default_target_triple, get_string_with_profile};
use crate::utils::fs::{canonicalize_path, find_project_root};
use crate::utils::{help::HelpBuilder, output};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub fn fetch(args: &[String]) -> i32 {
    let mut options = ResolveOptions {
        fetch_only: true,
        ..Default::default()
    };
    for arg in args {
        match arg.as_str() {
            "--help" | "-h" => {
                let mut help = HelpBuilder::new("dcr fetch");
                help.description("Resolve and cache dependencies without compiling.");
                help.section("USAGE")
                    .example("dcr fetch [--offline] [--frozen]");
                help.section("OPTIONS")
                    .item("--offline", "Use cached dependencies only")
                    .item(
                        "--frozen",
                        "Require matching lockfiles without rewriting them",
                    );
                help.render();
                return 0;
            }
            "--offline" => options.offline = true,
            "--frozen" => options.frozen = true,
            _ => {
                output::error!("Unknown fetch option: {arg}");
                return 1;
            }
        }
    }

    match fetch_current_project(options) {
        Ok(()) => {
            output::success("Fetched project dependencies");
            0
        }
        Err(message) => {
            output::error!("{message}");
            1
        }
    }
}

fn fetch_current_project(options: ResolveOptions) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let root = find_project_root(&cwd)
        .map_err(|e| e.to_string())?
        .ok_or("dcr.toml file not found")?;
    fetch_project(&root, options, &mut HashSet::new())
}

fn fetch_project(
    root: &Path,
    options: ResolveOptions,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    let root = canonicalize_path(root);
    if !visited.insert(root.clone()) {
        return Ok(());
    }
    let manifest = root.join("dcr.toml");
    let config = Config::open(&manifest.to_string_lossy())
        .map_err(|e| format!("{}: {e}", manifest.display()))?;
    let configured = get_string_with_profile(&config, "target", "debug");
    let target = if configured.is_empty() {
        default_target_triple()
    } else {
        configured
    };
    if let Some(ws) = parse_workspace(&config, "debug", Some(&target), &root)? {
        for member in ws.members {
            fetch_project(&member.path, options, visited)?;
        }
    }
    if !config.is_workspace_only() {
        let resolved = resolve_deps(&config, "debug", Some(&target), &root, options)?;
        for child in resolved.package_roots {
            fetch_project(Path::new(&child), options, visited)?;
        }
    }
    Ok(())
}
