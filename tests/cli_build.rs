mod common;
use common::*;

#[test]
fn init_and_clean_remove_target() {
    let dir = unique_sandbox_dir("init");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    let target_debug = dir.join("target").join("debug");
    std::fs::create_dir_all(&target_debug).expect("failed to create target/debug");
    std::fs::write(target_debug.join("dummy.o"), "x").expect("failed to write dummy file");

    let out = run_dcr(&["clean"], &dir);
    assert!(out.status.success(), "dcr clean should succeed");
    assert!(!dir.join("target").exists(), "target should be removed");
}

#[test]
fn add_preserves_run_and_untyped_keys() {
    // Regression: `dcr add` used to drop the [run] section and non-whitelisted
    // [build] keys (filename/extension/include) when re-serializing dcr.toml.
    let dir = unique_sandbox_dir("preserve_add");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    let toml_path = dir.join("dcr.toml");
    let toml = std::fs::read_to_string(&toml_path).expect("failed to read dcr.toml");
    let updated = toml.replace(
        "[build]",
        "[build]\nfilename = \"KERNEL\"\nextension = \"ELF\"\ninclude = [\"src/include\"]",
    ) + "\n[run]\ncmd = \"qemu-system-aarch64 -kernel KERNEL\"\n";
    std::fs::write(&toml_path, updated).expect("failed to write dcr.toml");

    let out = run_dcr(&["add", "zlib", "path:../zlib"], &dir);
    assert!(out.status.success(), "dcr add should succeed");

    let saved = std::fs::read_to_string(&toml_path).expect("failed to read dcr.toml");
    assert!(
        saved.contains("filename = \"KERNEL\""),
        "build.filename lost:\n{saved}"
    );
    assert!(
        saved.contains("extension = \"ELF\""),
        "build.extension lost:\n{saved}"
    );
    assert!(
        saved.contains("include = [\"src/include\"]"),
        "build.include lost:\n{saved}"
    );
    assert!(
        saved.contains("[run]") && saved.contains("qemu-system-aarch64"),
        "[run] section lost:\n{saved}"
    );
    assert!(
        saved.contains("zlib = { path = \"../zlib\" }"),
        "dependency not added as inline table:\n{saved}"
    );
}

#[test]
fn build_run_clean_flags_normal_project() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping build/run test");
        return;
    };

    let dir = unique_sandbox_dir("normal");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    let envs = [("DCR_COMPILER", compiler)];
    let out = run_dcr_env(&["build"], &dir, &envs);
    assert!(out.status.success(), "dcr build should succeed");

    let out = run_dcr_env(&["build", "--release"], &dir, &envs);
    assert!(out.status.success(), "dcr build --release should succeed");

    let out = run_dcr_env(&["run"], &dir, &envs);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("run") || combined.contains("Running"),
        "dcr run should start"
    );

    std::fs::write(
        dir.join("src/main.c"),
        r#"#include <stdio.h>
int main(int argc, char **argv) {
    for (int i = 1; i < argc; i++) {
        printf("ARG:%s\n", argv[i]);
    }
    return 0;
}
"#,
    )
    .expect("rewrite main.c");
    let out = run_dcr_env(&["run", "--force", "--", "--test_help", "foo"], &dir, &envs);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "dcr run -- <args> should succeed:\n{combined}"
    );
    assert!(
        combined.contains("ARG:--test_help") && combined.contains("ARG:foo"),
        "binary should receive args after `--`:\n{combined}"
    );

    let out = run_dcr_env(&["clean", "--release"], &dir, &envs);
    assert!(out.status.success(), "dcr clean --release should succeed");
    let release_dir = host_profile_dir(&dir, "release");
    let debug_dir = host_profile_dir(&dir, "debug");
    assert!(
        !release_dir.exists(),
        "release profile dir should be removed: {}",
        release_dir.display()
    );
    assert!(
        debug_dir.is_dir(),
        "debug profile dir should remain: {}",
        debug_dir.display()
    );

    let out = run_dcr_env(&["clean"], &dir, &envs);
    assert!(out.status.success(), "dcr clean should succeed");
    assert!(!dir.join("target").exists(), "target should be removed");
}

#[test]
fn build_with_target_config() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping target config test");
        return;
    };

    let dir = unique_sandbox_dir("target_cfg");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    let toml_path = dir.join("dcr.toml");
    let toml = std::fs::read_to_string(&toml_path).expect("failed to read dcr.toml");
    let project_name = parse_project_name(&toml);
    let updated = toml.replace("[build]", "[build]\ntarget = \"linux\"");
    std::fs::write(&toml_path, updated).expect("failed to write dcr.toml");

    let envs = [("DCR_COMPILER", compiler)];
    let out = run_dcr_env(&["build"], &dir, &envs);
    if !out.status.success() {
        eprintln!("stdout: {}", String::from_utf8_lossy(&out.stdout));
        eprintln!("stderr: {}", String::from_utf8_lossy(&out.stderr));
        eprintln!("skipping linux-target path assert: build failed (no suitable toolchain)");
        return;
    }

    let out_dir = dir
        .join("target")
        .join("x86_64-unknown-linux-gnu")
        .join("debug");
    assert_artifact_in(
        &out_dir,
        &project_name,
        "build.target=linux should place artifact under target/x86_64-unknown-linux-gnu/debug",
    );
}

#[test]
fn build_with_out_dir() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping out_dir test");
        return;
    };

    let dir = unique_sandbox_dir("out_dir");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    let toml_path = dir.join("dcr.toml");
    let toml = std::fs::read_to_string(&toml_path).expect("failed to read dcr.toml");
    let project_name = parse_project_name(&toml);
    let updated = toml.replace("[build]", "[build]\nout_dir = \"./_BUILD\"");
    std::fs::write(&toml_path, updated).expect("failed to write dcr.toml");

    let envs = [("DCR_COMPILER", compiler)];
    let out = run_dcr_env(&["build"], &dir, &envs);
    if !out.status.success() {
        eprintln!("stdout: {}", String::from_utf8_lossy(&out.stdout));
        eprintln!("stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
    assert!(
        out.status.success(),
        "dcr build with out_dir should succeed"
    );

    assert_artifact_in(
        &dir.join("_BUILD"),
        &project_name,
        "artifact should be under custom out_dir _BUILD",
    );

    let default_path = default_artifact_path(&dir, &project_name);
    assert!(
        !default_path.exists(),
        "artifact should NOT be at default path when out_dir is set"
    );
}

#[test]
fn flat_bin_nasm_build() {
    let nasm_ok = std::process::Command::new("nasm")
        .arg("-v")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !nasm_ok {
        eprintln!("nasm not found; skipping flat-bin test");
        return;
    }

    let dir = unique_sandbox_dir("flat_bin");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    std::fs::write(
        dir.join("dcr.toml"),
        r#"[package]
name = "flatdemo"
version = "0.1.0"

[build]
language = "asm"
compiler = "nasm"
kind = "flat-bin"
extension = "bin"
roots = ["src"]
"#,
    )
    .expect("write dcr.toml");

    std::fs::create_dir_all(dir.join("src")).expect("src");
    std::fs::write(
        dir.join("src/boot.asm"),
        "bits 16\norg 0x7c00\ncli\nhlt\ntimes 510-($-$$) db 0\ndw 0xaa55\n",
    )
    .expect("write boot.asm");

    let out = run_dcr(&["build"], &dir);
    if !out.status.success() {
        eprintln!("stdout: {}", String::from_utf8_lossy(&out.stdout));
        eprintln!("stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
    assert!(out.status.success(), "flat-bin nasm build should succeed");

    let boot = host_profile_dir(&dir, "debug").join("boot.bin");
    assert!(
        boot.is_file(),
        "expected boot.bin under host profile dir: {}",
        boot.display()
    );
}

#[test]
fn package_build_target_used_without_cli_flag() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping package target test");
        return;
    };

    let dir = unique_sandbox_dir("pkg_target");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success());

    let toml_path = dir.join("dcr.toml");
    let toml = std::fs::read_to_string(&toml_path).unwrap();
    let project_name = parse_project_name(&toml);
    let updated = toml.replace("[build]", "[build]\ntarget = \"x86_64-unknown-linux-gnu\"");
    std::fs::write(&toml_path, updated).unwrap();

    let envs = [("DCR_COMPILER", compiler)];
    let out = run_dcr_env(&["build"], &dir, &envs);
    if !out.status.success() {
        eprintln!("stdout: {}", String::from_utf8_lossy(&out.stdout));
        eprintln!("stderr: {}", String::from_utf8_lossy(&out.stderr));
        eprintln!("skipping package-target path assert: build failed (no suitable toolchain)");
        return;
    }

    let out_dir = dir
        .join("target")
        .join("x86_64-unknown-linux-gnu")
        .join("debug");
    assert_artifact_in(
        &out_dir,
        &project_name,
        "artifact should be under package build.target path",
    );
}

#[test]
fn host_target_section_ldflags_apply_without_cli_target() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping host target ldflags test");
        return;
    };

    let dir = unique_sandbox_dir("host_ldflags");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    let host = if cfg!(target_os = "linux") {
        let arch = std::env::consts::ARCH;
        let env = if cfg!(target_env = "musl") {
            "musl"
        } else {
            "gnu"
        };
        format!("{arch}-unknown-linux-{env}")
    } else if cfg!(target_os = "macos") {
        format!("{}-apple-darwin", std::env::consts::ARCH)
    } else if cfg!(target_os = "windows") {
        let env = if cfg!(target_env = "gnu") {
            "gnu"
        } else {
            "msvc"
        };
        format!("{}-pc-windows-{env}", std::env::consts::ARCH)
    } else {
        eprintln!("unsupported host for host_target_section test; skipping");
        return;
    };

    let toml_path = dir.join("dcr.toml");
    let toml = std::fs::read_to_string(&toml_path).expect("read dcr.toml");
    let updated = format!(
        "{toml}\n[build.{host}]\nldflags = [\"-Wl,-rpath,/nonexistent-dcr-host-ldflags\"]\n"
    );
    std::fs::write(&toml_path, updated).expect("write dcr.toml");

    let envs = [("DCR_COMPILER", compiler), ("DCR_DEBUG", "1")];
    let out = run_dcr_env(&["build", "--force"], &dir, &envs);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("-Wl,-rpath,/nonexistent-dcr-host-ldflags")
            || combined.contains("rpath,/nonexistent-dcr-host-ldflags"),
        "host target section ldflags must be applied on native build:\n{combined}"
    );
}

#[test]
fn run_uses_custom_binary_filename() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping custom filename run test");
        return;
    };
    let dir = unique_sandbox_dir("run_custom_name");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    let toml_path = dir.join("dcr.toml");
    let toml = std::fs::read_to_string(&toml_path).expect("read dcr.toml");
    let updated = toml.replace("kind = \"bin\"", "kind = \"bin\"\nfilename = \"renamed\"");
    assert!(
        updated.contains("filename = \"renamed\""),
        "template changed"
    );
    std::fs::write(&toml_path, updated).expect("write dcr.toml");
    std::fs::write(
        dir.join("src/main.c"),
        "#include <stdio.h>\nint main(void) { printf(\"custom-run\\n\"); return 0; }\n",
    )
    .expect("write main.c");

    let out = run_dcr_env(&["run"], &dir, &[("DCR_COMPILER", compiler)]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "dcr run with a custom binary filename failed:\n{combined}"
    );
    assert!(combined.contains("custom-run"), "program output missing");
    let custom = host_profile_dir(&dir, "debug").join(bin_name("renamed"));
    assert!(
        custom.is_file(),
        "dcr run should build/execute {}",
        custom.display()
    );
}

#[test]
fn short_target_section_sets_binary_filename() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping short target section test");
        return;
    };
    let short = if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        eprintln!("unsupported host for short target section test; skipping");
        return;
    };
    let dir = unique_sandbox_dir("short_target_name");
    let out = run_dcr(&["init"], &dir);
    assert!(out.status.success(), "dcr init should succeed");

    let toml_path = dir.join("dcr.toml");
    let toml = std::fs::read_to_string(&toml_path).expect("read dcr.toml");
    let updated = format!("{toml}\n[build.{short}]\nfilename = \"hostname\"\n");
    std::fs::write(&toml_path, updated).expect("write dcr.toml");

    let envs = [("DCR_COMPILER", compiler)];
    let out = run_dcr_env(&["build"], &dir, &envs);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "build with [build.{short}] filename failed:\n{combined}"
    );
    let custom = host_profile_dir(&dir, "debug").join(bin_name("hostname"));
    assert!(
        custom.is_file(),
        "short target section should produce {}",
        custom.display()
    );

    let out = run_dcr_env(&["build", "--print-artifact-path"], &dir, &envs);
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "--print-artifact-path failed:\n{printed}"
    );
    assert!(
        printed.contains("hostname"),
        "--print-artifact-path should use the target-specific filename:\n{printed}"
    );
}

#[test]
fn build_with_pch_rebuilds_when_header_changes() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping pch test");
        return;
    };
    if compiler == "cl" {
        return;
    }

    let dir = unique_sandbox_dir("pch_build");
    std::fs::create_dir_all(dir.join("src")).expect("create src");
    std::fs::write(
        dir.join("dcr.toml"),
        format!(
            r#"[package]
name = "pchdemo"
version = "0.1.0"
dcr-version = "{}"

[build]
language = "c"
standard = "c11"
compiler = "{compiler}"
kind = "bin"
pch = "src/pch.h"
"#,
            env!("CARGO_PKG_VERSION")
        ),
    )
    .expect("write dcr.toml");
    std::fs::write(
        dir.join("src/pch.h"),
        "#pragma once\n#include <stdio.h>\n#define PCH_VAL 10\n",
    )
    .expect("write pch.h");
    std::fs::write(
        dir.join("src/main.c"),
        "int main(void) { printf(\"%d\\n\", PCH_VAL); return 0; }\n",
    )
    .expect("write main.c");

    let envs = [("DCR_NO_GLOBAL_CONFIG", "1")];
    let first = run_dcr_env(&["run"], &dir, &envs);
    assert!(
        first.status.success(),
        "pch build/run failed:\n{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        String::from_utf8_lossy(&first.stdout).contains("10"),
        "expected 10 in stdout, got: {}",
        String::from_utf8_lossy(&first.stdout)
    );

    // Edit the PCH header and verify both PCH and object rebuild cleanly.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(
        dir.join("src/pch.h"),
        "#pragma once\n#include <stdio.h>\n#define PCH_VAL 42\n",
    )
    .expect("update pch.h");
    let second = run_dcr_env(&["run"], &dir, &envs);
    assert!(
        second.status.success(),
        "pch rebuild failed:\n{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(
        String::from_utf8_lossy(&second.stdout).contains("42"),
        "expected updated 42 in stdout, got: {}",
        String::from_utf8_lossy(&second.stdout)
    );
}

#[test]
fn build_with_unity_batches_and_rebuilds_on_edit() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping unity test");
        return;
    };
    if compiler == "cl" {
        return;
    }

    let dir = unique_sandbox_dir("unity_build");
    std::fs::create_dir_all(dir.join("src")).expect("create src");
    std::fs::write(
        dir.join("dcr.toml"),
        format!(
            r#"[package]
name = "unitydemo"
version = "0.1.0"
dcr-version = "{}"

[build]
language = "c"
standard = "c11"
compiler = "{compiler}"
kind = "bin"
unity = true
unity_batch_size = 2
"#,
            env!("CARGO_PKG_VERSION")
        ),
    )
    .expect("write dcr.toml");
    std::fs::write(dir.join("src/a.c"), "int fa(void) { return 7; }\n").expect("write a.c");
    std::fs::write(dir.join("src/b.c"), "int fb(void) { return 8; }\n").expect("write b.c");
    std::fs::write(
        dir.join("src/main.c"),
        "#include <stdio.h>\nint fa(void);\nint fb(void);\nint main(void) { printf(\"%d\\n\", fa() + fb()); return 0; }\n",
    )
    .expect("write main.c");

    let envs = [("DCR_NO_GLOBAL_CONFIG", "1")];
    let first = run_dcr_env(&["run"], &dir, &envs);
    assert!(
        first.status.success(),
        "unity build/run failed:\n{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        String::from_utf8_lossy(&first.stdout).contains("15"),
        "expected 15 in stdout, got: {}",
        String::from_utf8_lossy(&first.stdout)
    );

    let unity_dir = host_profile_dir(&dir, "debug").join("obj").join("unity");
    assert!(
        unity_dir.join("unity_c_0.c").is_file(),
        "expected generated unity_c_0.c in {}",
        unity_dir.display()
    );

    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(dir.join("src/a.c"), "int fa(void) { return 20; }\n").expect("update a.c");
    let second = run_dcr_env(&["run"], &dir, &envs);
    assert!(second.status.success(), "unity rebuild failed");
    assert!(
        String::from_utf8_lossy(&second.stdout).contains("28"),
        "expected updated 28 in stdout, got: {}",
        String::from_utf8_lossy(&second.stdout)
    );
}

#[test]
fn global_config_build_defaults_and_setup_json() {
    let Some(compiler) = available_compiler() else {
        eprintln!("no compiler found; skipping global config test");
        return;
    };
    if compiler == "cl" {
        return;
    }

    let dir = unique_sandbox_dir("global_cfg");
    let home = dir.join("dcr-home");
    std::fs::create_dir_all(&home).expect("create dcr-home");
    std::fs::write(
        home.join("config.toml"),
        format!(
            r#"[build]
compiler = "{compiler}"
compiler_cache = "none"
pipe = true
jobs = 2
"#
        ),
    )
    .expect("write global config.toml");

    let home_str = home.to_string_lossy().into_owned();
    let setup = run_dcr_env(
        &["--output", "json", "setup"],
        &dir,
        &[("DCR_HOME", &home_str)],
    );
    assert!(
        setup.status.success(),
        "dcr setup failed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&setup.stdout).expect("valid setup JSON");
    assert_eq!(json["build"]["pipe"], serde_json::json!(true));
    assert_eq!(json["build"]["jobs"], serde_json::json!(2));
    assert_eq!(json["build"]["compiler_cache"], serde_json::json!("none"));

    // Build a project that also enables lto = "thin" and split_dwarf = true.
    let proj = dir.join("proj");
    std::fs::create_dir_all(proj.join("src")).expect("create proj/src");
    std::fs::write(
        proj.join("dcr.toml"),
        format!(
            r#"[package]
name = "globaldemo"
version = "0.1.0"
dcr-version = "{}"

[build]
language = "c"
standard = "c11"
compiler = "{compiler}"
kind = "bin"
split_dwarf = true
compiler_cache = "none"

[build.release]
lto = "thin"
"#,
            env!("CARGO_PKG_VERSION")
        ),
    )
    .expect("write dcr.toml");
    std::fs::write(proj.join("src/main.c"), "int main(void) { return 0; }\n")
        .expect("write main.c");

    let built = run_dcr_env(&["build"], &proj, &[("DCR_HOME", &home_str)]);
    assert!(
        built.status.success(),
        "build with global config + split_dwarf failed:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
}
