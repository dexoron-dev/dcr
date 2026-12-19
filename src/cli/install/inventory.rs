//! Application ownership is scoped to the selected dcrup bin directory.
use crate::utils::{fs::canonicalize_path, output};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Seek};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const INDEX: &str = ".dcr-installed.json";
const LOCK: &str = ".dcr-installed.lock";
const RESERVED: &[&str] = &[
    "dcr",
    "dcr.exe",
    "dcrup",
    "dcrup.exe",
    "dcrup.ps1",
    "dcrup.cmd",
    INDEX,
    LOCK,
];

#[derive(Deserialize, Serialize)]
struct Package {
    version: String,
    binary: String,
    sha256: String,
}

type Packages = BTreeMap<String, Package>;

/// Validate both the build output name and names read back from disk.
pub(super) fn binary_path(bin: &Path, filename: &str) -> Result<PathBuf, String> {
    if Path::new(filename).file_name().and_then(|s| s.to_str()) != Some(filename)
        || filename.contains(['/', '\\', ':'])
    {
        return Err(format!("Invalid installed filename: {filename}"));
    }
    let path = bin.join(filename);
    let current = std::env::current_exe().map_err(|e| e.to_string())?;
    if RESERVED
        .iter()
        .any(|reserved| filename.eq_ignore_ascii_case(reserved))
        || canonicalize_path(&path) == canonicalize_path(&current)
    {
        return Err(format!(
            "Cannot overwrite DCR or its installation files: {filename}"
        ));
    }
    Ok(path)
}

fn read_packages(bin: &Path) -> Result<Packages, String> {
    let path = bin.join(INDEX);
    let data = match fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Packages::new()),
        Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
    };
    serde_json::from_slice(&data).map_err(|e| format!("Invalid {}: {e}", path.display()))
}

fn checksum(reader: &mut File) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(reader, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn list(bin: &Path) -> Result<(), String> {
    // On a fresh installation listing must not create the bin directory.
    let _lock = match File::open(bin.join(LOCK)) {
        Ok(file) => {
            file.lock_shared().map_err(|e| e.to_string())?;
            Some(file)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("Cannot open installation lock: {e}")),
    };
    let packages = read_packages(bin)?;
    let json = output::mode() == output::Mode::Json;
    let mut entries = Vec::new();
    if packages.is_empty() && !json {
        output::say("No applications installed by DCR.");
    }
    for (name, package) in packages {
        let path = binary_path(bin, &package.binary)?;
        let present = path
            .try_exists()
            .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
        if json {
            entries.push(serde_json::json!({
                "name": name, "version": package.version, "path": path, "present": present,
            }));
        } else {
            let status = if present { "" } else { " (missing)" };
            output::say(format!(
                "{name} v{}  {}{status}",
                package.version,
                path.display()
            ));
        }
    }
    if json {
        let data = serde_json::json!({"schema_version": 1, "packages": entries});
        output::write_stdout_raw(&format!("{data}\n"));
    }
    Ok(())
}

// The index is replaced atomically, so use a separate, stable file for locking.
fn lock(bin: &Path) -> Result<File, String> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(bin.join(LOCK))
        .map_err(|e| format!("Cannot open installation lock: {e}"))?;
    file.lock()
        .map_err(|e| format!("Cannot lock {}: {e}", bin.display()))?;
    Ok(file)
}

fn stage_index(bin: &Path, packages: &Packages) -> io::Result<NamedTempFile> {
    let mut temp = NamedTempFile::new_in(bin)?;
    serde_json::to_writer_pretty(&mut temp, packages)?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

fn same_binary(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

pub(super) fn install(
    bin: &Path,
    name: &str,
    version: &str,
    filename: &str,
    artifact: &Path,
    force: bool,
) -> Result<(), String> {
    let destination = binary_path(bin, filename)?;
    fs::create_dir_all(bin).map_err(|e| e.to_string())?;
    let _lock = lock(bin)?;
    let packages = read_packages(bin)?;
    if let Some(previous) = packages.get(name)
        && !same_binary(&previous.binary, filename)
        && binary_path(bin, &previous.binary)?
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        return Err(format!(
            "Package `{name}` already owns {}. Run dcr uninstall {name} first",
            previous.binary
        ));
    }

    let mut temp = stage_binary(artifact, bin).map_err(|e| e.to_string())?;
    let sha256 = checksum(temp.as_file_mut()).map_err(|e| e.to_string())?;
    let package = Package {
        version: version.into(),
        binary: filename.into(),
        sha256,
    };

    // Save ownership before publishing. If publication fails, restore the previous
    // records while the directory is still locked.
    let index = bin.join(INDEX);
    let restore = stage_index(bin, &packages).map_err(|e| e.to_string())?;
    let mut updated = packages;
    updated.retain(|_, record| !same_binary(&record.binary, filename));
    updated.insert(name.into(), package);
    stage_index(bin, &updated)
        .map_err(|e| e.to_string())?
        .persist(&index)
        .map_err(|e| format!("Cannot record installation: {e}"))?;
    let result = if force {
        temp.persist(&destination)
    } else {
        temp.persist_noclobber(&destination)
    };
    if let Err(e) = result {
        restore
            .persist(index)
            .map_err(|restore| format!("{e}. Cannot restore installation index: {restore}"))?;
        return Err(e.to_string());
    }
    Ok(())
}

fn stage_binary(artifact: &Path, bin: &Path) -> io::Result<NamedTempFile> {
    let mut source = File::open(artifact)?;
    let mut temp = NamedTempFile::new_in(bin)?;
    io::copy(&mut source, &mut temp)?;
    temp.as_file()
        .set_permissions(source.metadata()?.permissions())?;
    temp.as_file().sync_all()?;
    temp.rewind()?;
    Ok(temp)
}

pub(super) fn uninstall(bin: &Path, name: &str) -> Result<(), String> {
    let missing = || format!("Package `{name}` is not installed. Run dcr install --list");
    if !bin.is_dir() {
        return Err(missing());
    }
    let _lock = lock(bin)?;
    let mut packages = read_packages(bin)?;
    let package = packages.remove(name).ok_or_else(missing)?;
    let path = binary_path(bin, &package.binary)?;
    let updated = stage_index(bin, &packages)
        .map_err(|e| format!("Cannot prepare installation index: {e}"))?;
    let present = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => true,
        Ok(_) => return Err(format!("Expected a regular file at {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("Cannot inspect {}: {e}", path.display())),
    };
    if present {
        let mut file =
            File::open(&path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
        if checksum(&mut file).map_err(|e| e.to_string())? != package.sha256 {
            return Err(format!(
                "{} has changed since installation. Keeping the file",
                path.display()
            ));
        }
        drop(file);
        fs::remove_file(&path).map_err(|e| format!("Cannot remove {}: {e}", path.display()))?;
    }
    updated.persist(bin.join(INDEX)).map_err(|e| format!(
        "Executable is gone, but the index could not be updated: {e}. Retry dcr uninstall {name}"
    ))?;
    output::emit_event(
        "uninstalled",
        serde_json::json!({"name": name, "version": package.version, "path": path}),
        &format!(
            "uninstalled {name} v{} ({})",
            package.version,
            path.display()
        ),
    );
    Ok(())
}
