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
use crate::platform;
use crate::utils::build::is_bare_metal_target;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// Appends a library reference to a Unix-style linker command.
///
/// Dependency artifacts whose name is not linkable through `-l` are resolved to
/// absolute paths by the dependency resolver and passed through unchanged.
fn push_unix_lib(cmd: &mut Command, lib: &str) {
    if Path::new(lib).is_absolute() {
        cmd.arg(lib);
    } else {
        cmd.arg(format!("-l{lib}"));
    }
}

/// Returns the artifact directory path based on the build context.
pub(crate) fn artifact_dir(ctx: &BuildContext) -> PathBuf {
    match ctx.target_dir {
        Some(dir) => Path::new(dir).to_path_buf(),
        None => Path::new("./target").join(ctx.profile),
    }
}

/// Default file extension for a library kind on the host platform.
fn default_library_extension(kind: &str) -> &'static str {
    match kind {
        "staticlib" => {
            if cfg!(windows) {
                "lib"
            } else {
                "a"
            }
        }
        "sharedlib" => {
            if cfg!(windows) {
                "dll"
            } else if cfg!(target_os = "macos") {
                "dylib"
            } else {
                "so"
            }
        }
        _ => "",
    }
}

/// Builds the final filename for a custom `build.filename` / `build.extension`.
///
/// For libraries the platform prefix/suffix is applied only when the user did not
/// provide an explicit extension. This keeps `filename = "sct"` producing the
/// conventional `libsct.a` on Unix while `filename = "libsct"` is not prefixed twice.
pub(crate) fn custom_artifact_file_name(
    kind: &str,
    name: &str,
    output_extension: Option<&str>,
) -> String {
    if let Some(ext) = output_extension.map(str::trim).filter(|e| !e.is_empty()) {
        let suffix = format!(".{ext}");
        if name
            .to_ascii_lowercase()
            .ends_with(&suffix.to_ascii_lowercase())
        {
            return name.to_string();
        }
        return format!("{name}{suffix}");
    }

    if matches!(kind, "staticlib" | "sharedlib") {
        let file = if Path::new(name).extension().is_some() {
            name.to_string()
        } else {
            format!("{name}.{}", default_library_extension(kind))
        };
        #[cfg(not(windows))]
        let file = if !file.to_ascii_lowercase().starts_with("lib") {
            format!("lib{file}")
        } else {
            file
        };
        return file;
    }

    if kind == "efi" && Path::new(name).extension().is_none() {
        return format!("{name}.efi");
    }

    name.to_string()
}

/// Resolves the artifact path for a given kind/profile/name.
///
/// # Parameters
/// - `kind`: Artifact kind (`bin`, `staticlib`, `sharedlib`, `flat-bin`, `efi`, `elf`, …).
/// - `profile`: Build profile (`debug` / `release` / custom).
/// - `project_name`: Default basename when `output_filename` is unset.
/// - `target_dir`: Optional artifact directory override.
/// - `output_filename` / `output_extension`: Optional name/ext overrides.
///
/// # Returns
/// Relative/absolute path string, or `None` for `none` / `custom` kinds.
pub fn resolve_artifact_path(
    kind: &str,
    profile: &str,
    project_name: &str,
    target_dir: Option<&str>,
    output_filename: Option<&str>,
    output_extension: Option<&str>,
) -> Option<String> {
    if crate::utils::build::is_flat_bin(kind) {
        let name = output_filename.unwrap_or(project_name);
        let ext = output_extension.unwrap_or("bin");
        let file = if ext.is_empty() {
            name.to_string()
        } else {
            format!("{name}.{ext}")
        };
        let dir = match target_dir {
            Some(dir) => Path::new(dir).to_path_buf(),
            None => Path::new("./target").join(profile),
        };
        return Some(dir.join(file).to_string_lossy().to_string());
    }

    if matches!(kind, "none" | "custom") {
        return None;
    }

    let custom = output_filename.is_some() || output_extension.is_some();
    let name = output_filename.unwrap_or(project_name);
    let final_name = if custom {
        custom_artifact_file_name(kind, name, output_extension)
    } else {
        name.to_string()
    };

    let path = match kind {
        "staticlib" if custom => platform::lib_path_exact(profile, &final_name, target_dir),
        "staticlib" => platform::lib_path(profile, &final_name, target_dir),
        "sharedlib" if custom => platform::shared_lib_path_exact(profile, &final_name, target_dir),
        "sharedlib" => platform::shared_lib_path(profile, &final_name, target_dir),
        "efi" => platform::efi_path(profile, &final_name, target_dir),
        "elf" => platform::elf_path(profile, &final_name, target_dir),
        _ => platform::bin_path(profile, &final_name, target_dir),
    };
    Some(path)
}

/// Returns the output path for the current build context.
///
/// This is the single source of truth used by the builder, cache, IDE files and
/// packaging, so a custom `build.filename` cannot diverge between them.
pub(crate) fn output_path(ctx: &BuildContext) -> String {
    resolve_artifact_path(
        ctx.kind,
        ctx.profile,
        ctx.project_name,
        ctx.target_dir,
        ctx.output_filename,
        ctx.output_extension,
    )
    .unwrap_or_else(|| {
        platform::bin_path(
            ctx.profile,
            ctx.output_filename.unwrap_or(ctx.project_name),
            ctx.target_dir,
        )
    })
}

/// Converts a relative or absolute path to an absolute path by joining with project root if needed.
pub fn absolute_artifact_path(project_root: &Path, relative_or_abs: &str) -> PathBuf {
    let p = Path::new(relative_or_abs);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        let stripped = relative_or_abs
            .strip_prefix("./")
            .unwrap_or(relative_or_abs);
        project_root.join(stripped)
    };
    crate::utils::fs::canonicalize_path(&joined)
}

/// Returns the output path for a flat binary artifact.
pub(crate) fn flat_output_path(ctx: &BuildContext) -> String {
    let name = ctx.output_filename.unwrap_or(ctx.project_name);
    let ext = ctx.output_extension.unwrap_or("bin");
    let file = if ext.is_empty() {
        name.to_string()
    } else {
        format!("{name}.{ext}")
    };
    artifact_dir(ctx).join(file).to_string_lossy().to_string()
}

/// Returns the output path for a flat binary artifact from a source file.
pub(crate) fn flat_source_output_path(ctx: &BuildContext, source: &str) -> String {
    let stem = Path::new(source)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out");
    let ext = ctx.output_extension.unwrap_or("bin");
    let file = if ext.is_empty() {
        stem.to_string()
    } else {
        format!("{stem}.{ext}")
    };
    artifact_dir(ctx).join(file).to_string_lossy().to_string()
}

// Helper to find a suitable objcopy tool in PATH
fn resolve_objcopy() -> Result<String, String> {
    for candidate in ["llvm-objcopy", "objcopy", "gobjcopy"] {
        if Command::new(candidate)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return Ok(candidate.to_string());
        }
    }
    Err(
        "flat-bin requires llvm-objcopy, objcopy, or gobjcopy in PATH \
         (install binutils or LLVM tools)"
            .to_string(),
    )
}

/// Converts an object/ELF to a raw binary via `objcopy -O binary` (skips if up to date).
pub(crate) fn objcopy_binary(ctx: &BuildContext, input: &str, output: &str) -> Result<(), String> {
    if let Some(parent) = Path::new(output).parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("output dir error: {e}"))?;
    }
    if !common::needs_rebuild(input, output) {
        return Ok(());
    }
    let tool = resolve_objcopy()?;
    let mut cmd = Command::new(&tool);
    cmd.arg("-O").arg("binary").arg(input).arg(output);
    if ctx.verbose || std::env::var("DCR_DEBUG").is_ok() {
        eprintln!("[dcr] {:?}", cmd);
    }
    common::run_command_sync_output(&mut cmd)
}

/// Links objects into an intermediate ELF, then converts it to a flat binary via objcopy.
pub(crate) fn link_flat_binary(
    ctx: &BuildContext,
    objects: &[String],
    default_linker: &str,
    start_time: Instant,
) -> Result<f64, String> {
    let out_path = flat_output_path(ctx);
    if !common::needs_relink(objects, &out_path, ctx) {
        return Ok(common::elapsed_secs(start_time));
    }

    let intermediate = {
        let dir = match ctx.target_dir {
            Some(dir) => Path::new(dir).join("obj"),
            None => Path::new("./target").join(ctx.profile).join("obj"),
        };
        std::fs::create_dir_all(&dir).map_err(|e| format!("obj dir error: {e}"))?;
        dir.join(format!("{}.flat.elf", ctx.project_name))
            .to_string_lossy()
            .to_string()
    };

    let mut cmd = Command::new(ctx.linker.unwrap_or(default_linker));
    cmd.arg("-nostdlib").arg("-static");
    for obj in objects {
        cmd.arg(obj);
    }
    for dir in ctx.lib_dirs {
        cmd.arg(format!("-L{dir}"));
    }
    for lib in ctx.libs {
        push_unix_lib(&mut cmd, lib);
    }
    for flag in ctx.ldflags {
        cmd.arg(flag);
    }
    cmd.arg("-o").arg(&intermediate);

    if ctx.verbose || std::env::var("DCR_DEBUG").is_ok() {
        eprintln!("[dcr] {:?}", cmd);
    }
    let program = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd.output().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!("linker not found: {program} (check [toolchain].ld / PATH)")
        } else {
            format!("flat-bin link failed: {err}")
        }
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "flat-bin link failed:\nstdout: {stdout}\nstderr: {stderr}"
        ));
    }

    objcopy_binary(ctx, &intermediate, &out_path)?;
    Ok(common::elapsed_secs(start_time))
}

/// Archives objects into a static library.
pub(crate) fn archive_static(
    ctx: &BuildContext,
    objects: &[String],
    start_time: Instant,
) -> Result<f64, String> {
    let lib_path = output_path(ctx);
    if !common::needs_link(objects, &lib_path) {
        return Ok(common::elapsed_secs(start_time));
    }

    // Fast path on ELF Unix hosts when no custom archiver is configured: build
    // a standard deterministic GNU `.a` archive with `/` symbol index in-process,
    // avoiding external `ar` startup and `bfd-plugins` (e.g. `LLVMgold.so`) loading.
    // Non-ELF inputs (such as LLVM LTO bitcode or GCC slim LTO objects) return
    // `Ok(false)` and fall back transparently to the external archiver.
    #[cfg(all(unix, not(target_os = "macos")))]
    if ctx.archiver.is_none() && !objects.is_empty() && try_archive_elf_static(objects, &lib_path)?
    {
        if ctx.verbose || std::env::var("DCR_DEBUG").is_ok() {
            eprintln!("[dcr] archive (elf) {lib_path} ({} objects)", objects.len());
        }
        return Ok(common::elapsed_secs(start_time));
    }

    let archiver = ctx
        .archiver
        .unwrap_or_else(|| default_archiver(ctx.compiler));

    let mut cmd = Command::new(archiver);
    if cfg!(target_os = "windows") && is_msvc_lib(archiver) {
        cmd.arg("/nologo").arg(format!("/OUT:{lib_path}"));
    } else {
        cmd.arg("rcs").arg(&lib_path);
    }
    for obj in objects {
        cmd.arg(obj);
    }
    run(ctx, cmd, start_time)
}

/// Links objects into a binary or library based on artifact kind.
pub(crate) fn link_binary(
    ctx: &BuildContext,
    objects: &[String],
    default_linker: &str,
    start_time: Instant,
) -> Result<f64, String> {
    if crate::utils::build::is_flat_bin(ctx.kind) {
        return link_flat_binary(ctx, objects, default_linker, start_time);
    }

    let mut cmd = Command::new(ctx.linker.unwrap_or(default_linker));
    if ctx.kind == "sharedlib" {
        if cfg!(target_os = "macos") {
            cmd.arg("-dynamiclib");
        } else {
            cmd.arg("-shared");
        }
    }
    if ctx.kind == "efi" {
        cmd.arg("-shared");
        cmd.arg("-nostdlib");
        cmd.arg("-Wl,-dll");
        cmd.arg("-Wl,--subsystem,10");
    } else if ctx.freestanding || is_bare_metal_target(ctx.target) {
        cmd.arg("-nostdlib");
        cmd.arg("-static");
    }
    for obj in objects {
        cmd.arg(obj);
    }
    for dir in ctx.lib_dirs {
        cmd.arg(format!("-L{dir}"));
    }
    for lib in ctx.libs {
        push_unix_lib(&mut cmd, lib);
    }
    for flag in ctx.ldflags {
        cmd.arg(flag);
    }

    let out_path = output_path(ctx);

    if !common::needs_relink(objects, &out_path, ctx) {
        return Ok(common::elapsed_secs(start_time));
    }
    cmd.arg("-o").arg(out_path);
    run(ctx, cmd, start_time)
}

/// Returns the default archiver name based on compiler and platform.
fn default_archiver(compiler: &str) -> &'static str {
    let c = compiler.to_lowercase();
    if cfg!(target_os = "windows") {
        if c.contains("cl") && !c.contains("clang") {
            "lib"
        } else if c.contains("clang") {
            "llvm-ar"
        } else {
            "ar"
        }
    } else if cfg!(all(unix, not(target_os = "macos"))) {
        if c.contains("clang") && tool_on_path_cached("llvm-ar") {
            "llvm-ar"
        } else if (c.contains("gcc") || c.contains("g++")) && tool_on_path_cached("gcc-ar") {
            "gcc-ar"
        } else {
            "ar"
        }
    } else {
        "ar"
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn tool_on_path_cached(name: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = map.lock()
        && let Some(&present) = guard.get(name)
    {
        return present;
    }
    let found = std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).is_file()));
    if let Ok(mut guard) = map.lock() {
        guard.insert(name.to_string(), found);
    }
    found
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn tool_on_path_cached(_name: &str) -> bool {
    false
}

/// Builds a standard deterministic GNU static archive (`!<arch>\n` with `/`
/// symbol index and optional `//` long filename table) directly in memory from
/// little-endian ELF32/ELF64 relocatable object files.
///
/// Returns `Ok(true)` if the archive was written, or `Ok(false)` to fall back
/// to the external archiver (e.g. LTO bitcode, GCC slim LTO, big-endian,
/// non-ELF objects, or archives exceeding 32-bit GNU `/` symbol table offsets).
#[cfg(all(unix, not(target_os = "macos")))]
fn try_archive_elf_static(objects: &[String], lib_path: &str) -> Result<bool, String> {
    struct ElfMember {
        name: String,
        data: Vec<u8>,
        symbols: Vec<Vec<u8>>,
    }

    let mut members: Vec<ElfMember> = Vec::with_capacity(objects.len());
    let mut total_syms: usize = 0;

    for obj_path in objects {
        let data = std::fs::read(obj_path)
            .map_err(|e| format!("Failed to read object {obj_path}: {e}"))?;
        let Some(symbols) = extract_elf_defined_symbols(&data) else {
            return Ok(false);
        };
        let name = Path::new(obj_path)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("Invalid object filename: {obj_path}"))?
            .to_string();
        total_syms = total_syms.saturating_add(symbols.len());
        members.push(ElfMember {
            name,
            data,
            symbols,
        });
    }

    // Build GNU `//` extended filename table for member names longer than 15 bytes.
    let mut long_names = Vec::new();
    let mut header_names: Vec<[u8; 16]> = Vec::with_capacity(members.len());
    for m in &members {
        let mut field = [b' '; 16];
        if m.name.len() <= 15 {
            field[..m.name.len()].copy_from_slice(m.name.as_bytes());
            field[m.name.len()] = b'/';
        } else {
            let offset = long_names.len();
            long_names.extend_from_slice(m.name.as_bytes());
            long_names.extend_from_slice(b"/\n");
            let tag = format!("/{offset}");
            if tag.len() > 16 {
                return Ok(false);
            }
            field[..tag.len()].copy_from_slice(tag.as_bytes());
        }
        header_names.push(field);
    }

    // Compute symbol table size and exact byte offset of each member header.
    let sym_names_bytes: usize = members
        .iter()
        .flat_map(|m| m.symbols.iter())
        .map(|s| s.len() + 1)
        .sum();
    let sym_body_len: usize = if total_syms > 0 {
        4usize
            .checked_add(total_syms.saturating_mul(4))
            .and_then(|n| n.checked_add(sym_names_bytes))
            .unwrap_or(usize::MAX)
    } else {
        0
    };
    if sym_body_len == usize::MAX || u32::try_from(total_syms).is_err() {
        return Ok(false);
    }

    let mut offset: usize = 8; // "!<arch>\n"
    if total_syms > 0 {
        offset = offset
            .saturating_add(60)
            .saturating_add(sym_body_len)
            .saturating_add(sym_body_len & 1);
    }
    if !long_names.is_empty() {
        offset = offset
            .saturating_add(60)
            .saturating_add(long_names.len())
            .saturating_add(long_names.len() & 1);
    }

    let mut member_offsets: Vec<u32> = Vec::with_capacity(members.len());
    for m in &members {
        let Ok(off32) = u32::try_from(offset) else {
            return Ok(false);
        };
        member_offsets.push(off32);
        let Some(next) = offset
            .checked_add(60)
            .and_then(|n| n.checked_add(m.data.len()))
            .and_then(|n| n.checked_add(m.data.len() & 1))
        else {
            return Ok(false);
        };
        offset = next;
    }

    let mut out = Vec::with_capacity(offset);
    out.extend_from_slice(b"!<arch>\n");

    if total_syms > 0 {
        write_ar_header(&mut out, b"/               ", false, sym_body_len);
        out.extend_from_slice(&(total_syms as u32).to_be_bytes());
        for (idx, m) in members.iter().enumerate() {
            let off_be = member_offsets[idx].to_be_bytes();
            for _ in &m.symbols {
                out.extend_from_slice(&off_be);
            }
        }
        for m in &members {
            for sym in &m.symbols {
                out.extend_from_slice(sym);
                out.push(0);
            }
        }
        if sym_body_len & 1 == 1 {
            out.push(b'\n');
        }
    }

    if !long_names.is_empty() {
        write_ar_header(&mut out, b"//              ", false, long_names.len());
        out.extend_from_slice(&long_names);
        if long_names.len() & 1 == 1 {
            out.push(b'\n');
        }
    }

    for (idx, m) in members.iter().enumerate() {
        write_ar_header(&mut out, &header_names[idx], true, m.data.len());
        out.extend_from_slice(&m.data);
        if m.data.len() & 1 == 1 {
            out.push(b'\n');
        }
    }

    crate::utils::fs::atomic_write_no_sync(Path::new(lib_path), &out)
        .map_err(|e| format!("Failed to write static archive {lib_path}: {e}"))?;
    Ok(true)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn write_ar_header(out: &mut Vec<u8>, name: &[u8; 16], is_file: bool, size: usize) {
    use std::io::Write;
    out.extend_from_slice(name);
    if is_file {
        // Deterministic archive header (matches `ar rcsD`): mtime=0, uid=0, gid=0, mode=100644.
        out.extend_from_slice(b"0           0     0     100644  ");
    } else {
        out.extend_from_slice(b"0           0     0     0       ");
    }
    let mut size_buf = [b' '; 10];
    let _ = write!(&mut size_buf[..], "{size}");
    out.extend_from_slice(&size_buf);
    out.extend_from_slice(b"`\n");
}

/// Extracts all defined non-local symbol names from a little-endian ELF32/ELF64
/// relocatable object file. Returns `None` if the file is not a standard ELF
/// relocatable object or contains LTO bitcode/sections.
#[cfg(all(unix, not(target_os = "macos")))]
fn extract_elf_defined_symbols(bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
    if bytes.len() < 64 || &bytes[0..4] != b"\x7fELF" {
        return None;
    }
    let ei_class = bytes[4]; // 1 = ELF32, 2 = ELF64
    let ei_data = bytes[5]; // 1 = little-endian
    if ei_data != 1 || (ei_class != 1 && ei_class != 2) {
        return None;
    }

    let read_u16 = |off: usize| -> Option<u16> {
        Some(u16::from_le_bytes(
            bytes.get(off..off + 2)?.try_into().ok()?,
        ))
    };
    let read_u32 = |off: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(off..off + 4)?.try_into().ok()?,
        ))
    };
    let read_u64 = |off: usize| -> Option<u64> {
        Some(u64::from_le_bytes(
            bytes.get(off..off + 8)?.try_into().ok()?,
        ))
    };

    let e_type = read_u16(16)?;
    if e_type != 1 {
        // Not ET_REL.
        return None;
    }

    let (e_shoff, e_shentsize, e_shnum, e_shstrndx) = if ei_class == 2 {
        (
            usize::try_from(read_u64(40)?).ok()?,
            usize::from(read_u16(58)?),
            usize::from(read_u16(60)?),
            usize::from(read_u16(62)?),
        )
    } else {
        (
            usize::try_from(read_u32(32)?).ok()?,
            usize::from(read_u16(46)?),
            usize::from(read_u16(48)?),
            usize::from(read_u16(50)?),
        )
    };

    // Extended section numbering (>= 0xff00 sections) or missing section table -> fall back.
    if e_shoff == 0 || e_shnum == 0 || e_shstrndx >= e_shnum || e_shstrndx == 0xffff {
        return None;
    }
    let min_shent = if ei_class == 2 { 64 } else { 40 };
    if e_shentsize < min_shent {
        return None;
    }
    let sh_table_end = e_shoff.checked_add(e_shnum.checked_mul(e_shentsize)?)?;
    if sh_table_end > bytes.len() {
        return None;
    }

    let section_slice = |idx: usize| -> Option<(usize, usize)> {
        let base = e_shoff + idx * e_shentsize;
        let (off, size) = if ei_class == 2 {
            (
                usize::try_from(read_u64(base + 24)?).ok()?,
                usize::try_from(read_u64(base + 32)?).ok()?,
            )
        } else {
            (
                usize::try_from(read_u32(base + 16)?).ok()?,
                usize::try_from(read_u32(base + 20)?).ok()?,
            )
        };
        let end = off.checked_add(size)?;
        if end > bytes.len() {
            return None;
        }
        Some((off, size))
    };

    let (shstr_off, shstr_size) = section_slice(e_shstrndx)?;
    let shstrtab = &bytes[shstr_off..shstr_off + shstr_size];

    let mut symbols = Vec::new();
    for idx in 0..e_shnum {
        let base = e_shoff + idx * e_shentsize;
        let sh_name = usize::try_from(read_u32(base)?).ok()?;
        let sh_type = read_u32(base + 4)?;

        if sh_name < shstrtab.len() {
            let name_tail = &shstrtab[sh_name..];
            let name_end = name_tail
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_tail.len());
            let sec_name = &name_tail[..name_end];
            if sec_name.starts_with(b".gnu.lto_")
                || sec_name.starts_with(b".llvm.lto")
                || sec_name == b".llvmbc"
            {
                return None;
            }
        }

        // SHT_SYMTAB == 2
        if sh_type != 2 {
            continue;
        }
        let (sym_off, sym_size) = section_slice(idx)?;
        let (sh_link, sh_info, sh_entsize) = if ei_class == 2 {
            (
                usize::try_from(read_u32(base + 40)?).ok()?,
                usize::try_from(read_u32(base + 44)?).ok()?,
                usize::try_from(read_u64(base + 56)?).ok()?,
            )
        } else {
            (
                usize::try_from(read_u32(base + 24)?).ok()?,
                usize::try_from(read_u32(base + 28)?).ok()?,
                usize::try_from(read_u32(base + 36)?).ok()?,
            )
        };
        let min_sym = if ei_class == 2 { 24 } else { 16 };
        if sh_entsize < min_sym || sh_link >= e_shnum {
            return None;
        }
        let (str_off, str_size) = section_slice(sh_link)?;
        let strtab = &bytes[str_off..str_off + str_size];

        let sym_count = sym_size / sh_entsize;
        let start_idx = sh_info.min(sym_count);
        for s_idx in start_idx..sym_count {
            let s_base = sym_off + s_idx * sh_entsize;
            let (st_name, st_info, st_shndx) = if ei_class == 2 {
                (
                    usize::try_from(read_u32(s_base)?).ok()?,
                    bytes[s_base + 4],
                    read_u16(s_base + 6)?,
                )
            } else {
                (
                    usize::try_from(read_u32(s_base)?).ok()?,
                    bytes[s_base + 12],
                    read_u16(s_base + 14)?,
                )
            };
            // SHN_UNDEF == 0 -> undefined reference, not exported by this object.
            if st_shndx == 0 {
                continue;
            }
            let bind = st_info >> 4;
            let st_type = st_info & 0x0f;
            // Include STB_GLOBAL (1), STB_WEAK (2), STB_GNU_UNIQUE (10); skip STT_SECTION (3), STT_FILE (4).
            if !matches!(bind, 1 | 2 | 10) || matches!(st_type, 3 | 4) {
                continue;
            }
            if st_name >= strtab.len() {
                return None;
            }
            let tail = &strtab[st_name..];
            let end = tail.iter().position(|&b| b == 0)?;
            let name = &tail[..end];
            if name.is_empty() {
                continue;
            }
            if name == b"__gnu_lto_slim" || name == b"__gnu_lto_v1" {
                return None;
            }
            symbols.push(name.to_vec());
        }
    }

    Some(symbols)
}

/// Checks if the archiver is an MSVC lib tool.
fn is_msvc_lib(archiver: &str) -> bool {
    let a = archiver.to_lowercase();
    a == "lib" || a == "lib.exe" || a.ends_with("\\lib.exe") || a.ends_with("/lib.exe")
}

/// Runs a command and handles success/failure with timing.
fn run(ctx: &BuildContext, mut cmd: Command, start_time: Instant) -> Result<f64, String> {
    if ctx.verbose || std::env::var("DCR_DEBUG").is_ok() {
        eprintln!("[dcr] {:?}", cmd);
    }
    let program = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd.output().map_err(|err| {
        let msg = err.to_string();
        if err.kind() == std::io::ErrorKind::NotFound {
            format!("linker not found: {program} (check [toolchain].ld / PATH)")
        } else {
            format!("Build failed: {msg}")
        }
    })?;
    if output.status.success() {
        Ok(common::elapsed_secs(start_time))
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        Err(format!("Build failed:\nstdout: {stdout}\nstderr: {stderr}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Default `bin` kind resolves via platform bin path.
    #[test]
    fn resolve_bin_default() {
        let p = resolve_artifact_path("bin", "debug", "hello", None, None, None).unwrap();
        assert_eq!(p, platform::bin_path("debug", "hello", None));
    }

    /// Custom `target_dir` places the binary under that directory.
    #[test]
    fn resolve_bin_custom_target_dir() {
        let p = resolve_artifact_path("bin", "debug", "hello", Some("/out"), None, None).unwrap();
        let name = if cfg!(windows) { "hello.exe" } else { "hello" };
        let expected = Path::new("/out").join(name);
        assert_eq!(p, expected.to_string_lossy());
    }

    /// `staticlib` kind resolves to a platform static library path.
    #[test]
    fn resolve_staticlib() {
        let p = resolve_artifact_path("staticlib", "release", "mylib", Some("dist"), None, None)
            .unwrap();
        let name = if cfg!(windows) {
            "mylib.lib"
        } else {
            "libmylib.a"
        };
        let expected = Path::new("dist").join(name);
        assert_eq!(p, expected.to_string_lossy());
    }

    /// A custom `staticlib` filename is not prefixed twice.
    #[test]
    fn resolve_staticlib_custom_filename() {
        let p = resolve_artifact_path(
            "staticlib",
            "release",
            "Simple-C-Types",
            Some("dist"),
            Some("libsct"),
            None,
        )
        .unwrap();
        let name = if cfg!(windows) {
            "libsct.lib"
        } else {
            "libsct.a"
        };
        let expected = Path::new("dist").join(name);
        assert_eq!(p, expected.to_string_lossy());
    }

    #[test]
    fn resolve_staticlib_custom_filename_uses_platform_extension() {
        for filename in ["sct", "libsct"] {
            let p = resolve_artifact_path(
                "staticlib",
                "debug",
                "pkg",
                Some("dist"),
                Some(filename),
                None,
            )
            .unwrap();
            let suffix = if cfg!(windows) { ".lib" } else { ".a" };
            assert!(p.ends_with(&format!("{filename}{suffix}")), "{p}");
            if !cfg!(windows) && filename == "libsct" {
                assert!(!p.ends_with("liblibsct.a"), "{p}");
            }
        }
    }

    /// An explicit extension gives full control over the artifact name.
    #[test]
    fn resolve_staticlib_custom_extension() {
        let p = resolve_artifact_path(
            "staticlib",
            "release",
            "Simple-C-Types",
            Some("dist"),
            Some("KERNEL"),
            Some("EFI"),
        )
        .unwrap();
        assert_eq!(p, Path::new("dist").join("KERNEL.EFI").to_string_lossy());
    }

    /// Custom output filename and extension override the default name.
    #[test]
    fn resolve_with_filename_ext() {
        let p = resolve_artifact_path(
            "bin",
            "debug",
            "pkg",
            Some("/out"),
            Some("KERNEL"),
            Some("ELF"),
        )
        .unwrap();
        assert_eq!(
            p,
            std::path::Path::new("/out")
                .join("KERNEL.ELF")
                .to_string_lossy()
        );
    }

    /// `none` kind has no artifact path.
    #[test]
    fn resolve_none_kind() {
        assert!(resolve_artifact_path("none", "debug", "x", None, None, None).is_none());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn elf_in_process_archiver_links_and_handles_long_names() {
        let dir = std::env::temp_dir().join(format!("dcr_elf_ar_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let compiler = if tool_on_path_cached("cc") {
            "cc"
        } else if tool_on_path_cached("gcc") {
            "gcc"
        } else if tool_on_path_cached("clang") {
            "clang"
        } else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };

        let src_short = dir.join("a.c");
        let src_long = dir.join("very_long_object_unit_name_12345.c");
        let src_main = dir.join("main.c");
        std::fs::write(&src_short, "int add_a(int x) { return x + 1; }\n").unwrap();
        std::fs::write(
            &src_long,
            "__attribute__((weak)) int weak_b(int x) { return x * 2; }\n",
        )
        .unwrap();
        std::fs::write(
            &src_main,
            "int add_a(int); int weak_b(int); int main(void) { return add_a(2) + weak_b(3) == 9 ? 0 : 1; }\n",
        )
        .unwrap();

        let obj_short = dir.join("a.c.o");
        let obj_long = dir.join("very_long_object_unit_name_12345.c.o");
        for (src, obj) in [(&src_short, &obj_short), (&src_long, &obj_long)] {
            let status = Command::new(compiler)
                .args(["-c", "-O2"])
                .arg(src)
                .arg("-o")
                .arg(obj)
                .status()
                .unwrap();
            assert!(status.success());
        }

        let archive_path = dir.join("libtestar.a");
        let objs = vec![
            obj_short.to_string_lossy().into_owned(),
            obj_long.to_string_lossy().into_owned(),
        ];
        assert!(try_archive_elf_static(&objs, &archive_path.to_string_lossy()).unwrap());

        // Link a real binary against the archive and execute it.
        let bin_path = dir.join("app");
        let link = Command::new(compiler)
            .arg(&src_main)
            .arg(&archive_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .unwrap();
        assert!(
            link.status.success(),
            "link failed: {}",
            String::from_utf8_lossy(&link.stderr)
        );
        let run_status = Command::new(&bin_path).status().unwrap();
        assert!(run_status.success());

        // Verify `ar -t` parses both short and >15-char member names cleanly.
        if tool_on_path_cached("ar") {
            let list = Command::new("ar")
                .args(["-t"])
                .arg(&archive_path)
                .output()
                .unwrap();
            assert!(list.status.success());
            let stdout = String::from_utf8_lossy(&list.stdout);
            assert!(stdout.contains("a.c.o"), "stdout: {stdout}");
            assert!(
                stdout.contains("very_long_object_unit_name_12345.c.o"),
                "stdout: {stdout}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn elf_in_process_archiver_falls_back_on_non_elf_bitcode() {
        let dir = std::env::temp_dir().join(format!("dcr_elf_ar_bc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fake_bc = dir.join("fake.o");
        std::fs::write(&fake_bc, b"BC\xc0\xdeLLVM_BITCODE_PLACEHOLDER").unwrap();
        let out = dir.join("libfake.a");
        let handled = try_archive_elf_static(
            &[fake_bc.to_string_lossy().into_owned()],
            &out.to_string_lossy(),
        )
        .unwrap();
        assert!(!handled, "LLVM bitcode must fall back to external archiver");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
