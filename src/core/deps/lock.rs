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

use serde::Deserialize;
use std::{fs, path::Path};

/// Represents a locked dependency entry containing its name, version, source, and checksum.
#[derive(Debug, Clone)]
pub struct DepLock {
    pub name: String,
    pub version: String,
    pub checksum: String,
    pub source: String,
    pub metadata: String,
}

#[derive(Debug, Deserialize)]
struct LockDocument {
    package: Vec<LockPackage>,
}

#[derive(Debug, Deserialize)]
struct LockPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    metadata: Option<String>,
}

/// Reads dependency entries from an existing lockfile.
pub fn read_lock(project_root: &Path) -> Result<Vec<DepLock>, String> {
    let path = project_root.join("dcr.lock");
    let content = fs::read_to_string(&path)
        .map_err(|err| format!("Failed to read dcr.lock at {}: {err}", path.display()))?;
    let document: LockDocument =
        toml::from_str(&content).map_err(|err| format!("Failed to parse dcr.lock: {err}"))?;
    if document.package.is_empty() {
        return Err("dcr.lock has no package entries".to_string());
    }
    document
        .package
        .into_iter()
        .skip(1)
        .map(|package| {
            Ok(DepLock {
                name: package.name,
                version: package.version,
                checksum: package.checksum.unwrap_or_default(),
                source: package.source.unwrap_or_default(),
                metadata: package.metadata.unwrap_or_default(),
            })
        })
        .collect()
}

/// Writes the dcr.lock file in a Cargo-like format. The project entry comes first, followed by dependency entries.
pub fn write_lock(
    project_root: &Path,
    project_name: &str,
    project_version: &str,
    packages: &[DepLock],
) -> Result<(), String> {
    let mut out = String::new();
    out.push_str("[[package]]\n");
    out.push_str(&format!("name = \"{}\"\n", escape_value(project_name)));
    out.push_str(&format!(
        "version = \"{}\"\n",
        escape_value(project_version)
    ));
    if !packages.is_empty() {
        out.push_str(&format!(
            "dependencies = [{}]\n",
            quote_list(&packages.iter().map(|p| p.name.clone()).collect::<Vec<_>>())
        ));
    }
    out.push('\n');

    // Write metadata for each package in the dependencies list
    for pkg in packages {
        out.push_str("[[package]]\n");
        out.push_str(&format!("name = \"{}\"\n", escape_value(&pkg.name)));
        out.push_str(&format!("version = \"{}\"\n", escape_value(&pkg.version)));
        out.push_str(&format!("source = \"{}\"\n", escape_value(&pkg.source)));
        out.push_str(&format!("checksum = \"{}\"\n", escape_value(&pkg.checksum)));
        if !pkg.metadata.is_empty() {
            out.push_str(&format!("metadata = \"{}\"\n", escape_value(&pkg.metadata)));
        }
        out.push('\n');
    }
    let path = project_root.join("dcr.lock");
    if fs::read(&path).is_ok_and(|bytes| bytes == out.as_bytes()) {
        return Ok(());
    }
    fs::write(path, out).map_err(|err| format!("Failed to write dcr.lock: {err}"))?;
    Ok(())
}

/// Converts a list of strings into a comma-separated TOML array by quoting each item.
fn quote_list(items: &[String]) -> String {
    items
        .iter()
        .map(|s| format!("\"{}\"", escape_value(s)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Escapes backslashes and double quotes in a string to make it safe for TOML.
fn escape_value(input: &str) -> String {
    input.replace('\\', "\\\\").replace('"', "\\\"")
}
