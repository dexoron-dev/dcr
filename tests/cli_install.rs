mod common;
use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn application(root: &Path) {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("dcr.toml"),
        r#"[package]
name = "demo"
version = "1.0.0"

[build]
language = "c"
kind = "bin"

[build.release]
filename = "demo-tool"
out_dir = "release output"
"#,
    )
    .unwrap();
    fs::write(root.join("src/main.c"), "int main(void) { return 42; }\n").unwrap();
}

fn installed(bin: &Path) -> PathBuf {
    bin.join(format!("demo-tool{}", std::env::consts::EXE_SUFFIX))
}

#[test]
fn install_path_uses_release_output_and_preserves_a_working_install_on_error() {
    let Some(compiler) = available_compiler() else {
        return;
    };
    let dir = unique_sandbox_dir("install_path");
    let app = dir.join("my app");
    let bin = dir.join("bin");
    application(&app);
    let env = [
        ("DCR_COMPILER", compiler),
        ("DCRUP_BIN", bin.to_str().unwrap()),
    ];
    let out = run_dcr_env(&["install", "--path", "."], &app, &env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let binary = installed(&bin);
    let original = fs::read(&binary).unwrap();
    assert_eq!(
        original,
        fs::read(installed(&app.join("release output"))).unwrap()
    );
    assert_eq!(Command::new(&binary).status().unwrap().code(), Some(42));

    let repeat = run_dcr_env(&["install", "--path", "my app"], &dir, &env);
    assert!(!repeat.status.success());
    assert!(String::from_utf8_lossy(&repeat.stderr).contains("--force"));
    fs::write(app.join("src/broken.c"), "#error broken\n").unwrap();
    let failed = run_dcr_env(&["install", "--force", "--path", "my app"], &dir, &env);
    assert!(!failed.status.success());
    assert_eq!(original, fs::read(&binary).unwrap());

    fs::remove_file(app.join("src/broken.c")).unwrap();
    fs::write(&binary, b"old version").unwrap();
    let replaced = run_dcr_env(
        &["--output", "json", "install", "--path", "my app", "--force"],
        &dir,
        &env,
    );
    assert!(
        replaced.status.success(),
        "{}",
        String::from_utf8_lossy(&replaced.stderr)
    );
    assert_eq!(Command::new(&binary).status().unwrap().code(), Some(42));
    assert!(
        String::from_utf8_lossy(&replaced.stderr)
            .lines()
            .any(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .is_ok_and(|event| event["event"] == "installed")
            })
    );
}

#[test]
fn install_from_registry_fetches_the_selected_git_revision() {
    let Some(compiler) = available_compiler() else {
        return;
    };
    if !is_git_in_path() {
        return;
    }
    let dir = unique_sandbox_dir("install_registry");
    let origin = dir.join("origin");
    let home = dir.join("dcrup");
    let cache = dir.join("cache");
    application(&origin);
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&origin)
            .args([
                "-c",
                "user.name=DCR",
                "-c",
                "user.email=dcr@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["init"]);
    git(&["add", "."]);
    git(&["commit", "-m", "working"]);
    let rev = git(&["rev-parse", "HEAD"]);
    fs::write(origin.join("src/main.c"), "#error wrong revision\n").unwrap();
    git(&["commit", "-am", "broken"]);
    let index = dir.join("index.json");
    fs::write(
        &index,
        serde_json::json!({"packages": [
            {"name": "demo", "git": origin.to_string_lossy().replace('\\', "/"), "rev": rev}
        ]})
        .to_string(),
    )
    .unwrap();

    let out = Command::new(bin_path())
        .current_dir(&dir)
        .env_remove("DCRUP_BIN")
        .env("DCRUP_HOME", &home)
        .env("DCR_HOME", &cache)
        .env("DCR_INDEX_PATH", &index)
        .env("DCR_COMPILER", compiler)
        .args(["install", "demo"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        Command::new(installed(&home.join("bin")))
            .status()
            .unwrap()
            .code(),
        Some(42)
    );
    assert!(!dir.join("dcr.lock").exists());
    assert!(cache.join("git").is_dir());
    assert!(!cache.join("bin").exists());
    assert!(!origin.join("target").exists());
    let removed = run_dcr_env(
        &["uninstall", "demo"],
        &dir,
        &[("DCRUP_BIN", home.join("bin").to_str().unwrap())],
    );
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(!installed(&home.join("bin")).exists());
    assert!(cache.join("git").is_dir());
}

#[test]
fn install_rejects_invalid_sources_and_libraries() {
    let dir = unique_sandbox_dir("install_invalid");
    let help = run_dcr(&["install", "--help"], &dir);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--path"));
    let bin = dir.join("bin");
    let env = [
        ("DCRUP_BIN", bin.to_str().unwrap()),
        ("DCR_HOME", dir.to_str().unwrap()),
    ];
    for args in [
        &["install"][..],
        &["install", "--path"],
        &["install", "--path", "missing"],
        &["install", "--path", ".", "demo"],
        &["install", "demo", "--path", "."],
        &["install", "--unknown"],
    ] {
        assert!(!run_dcr_env(args, &dir, &env).status.success(), "{args:?}");
    }
    fs::write(
        dir.join("dcr.toml"),
        "[package]\nname='mylib'\nversion='1.0.0'\n[build]\nkind='staticlib'\n",
    )
    .unwrap();
    let out = run_dcr_env(&["install", "--path", "."], &dir, &env);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("binary application"));
    assert!(!bin.exists());
    assert!(!dir.join("target").exists());
    application(&dir);
    let manifest = dir.join("dcr.toml");
    let renamed = fs::read_to_string(&manifest)
        .unwrap()
        .replace("demo-tool", "dcr");
    fs::write(manifest, renamed).unwrap();
    let out = run_dcr_env(&["install", "--path", ".", "--force"], &dir, &env);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Cannot overwrite DCR"));
}

#[test]
fn install_from_cargo_uses_dcrup_bin_for_paths_and_registry_packages() {
    let Some(compiler) = available_compiler() else {
        return;
    };
    let root = unique_sandbox_dir("install_bin");
    let cargo_bin = root.join(".cargo/bin");
    let bin = root.join(".dcr/bin");
    fs::create_dir_all(&cargo_bin).unwrap();
    let dcr = cargo_bin.join(format!("dcr{}", std::env::consts::EXE_SUFFIX));
    fs::copy(bin_path(), &dcr).unwrap();
    application(&root.join("app"));
    let index = root.join("index.json");
    fs::write(
        &index,
        r#"{"packages":[{"name":"demo","path":"app/dcr.toml"}]}"#,
    )
    .unwrap();
    for args in [
        &["install", "--path", "."][..],
        &["install", "demo", "--force"],
    ] {
        let out = Command::new(&dcr)
            .current_dir(root.join("app"))
            .env("HOME", &root)
            .env("USERPROFILE", &root)
            .env_remove("DCRUP_BIN")
            .env_remove("DCRUP_HOME")
            .env_remove("DCRUP_SYSTEM")
            .env("DCR_HOME", root.join("cache"))
            .env("XDG_CACHE_HOME", root.join("xdg"))
            .env("DCR_INDEX_PATH", &index)
            .env("DCR_COMPILER", compiler)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            Command::new(installed(&bin)).status().unwrap().code(),
            Some(42)
        );
        assert!(!installed(&cargo_bin).exists());
        assert!(!root.join("cache/bin").exists());
    }
}

#[test]
fn fetch_resolves_transitive_dependencies_without_compiling() {
    let root = unique_sandbox_dir("fetch");
    for (name, deps) in [
        ("app", "first = { path = '../first' }"),
        ("first", "second = { path = '../second' }"),
        ("second", ""),
    ] {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("dcr.toml"),format!("[package]\nname='{name}'\nversion='1.0.0'\n[build]\nkind='staticlib'\n[dependencies]\n{deps}\n")).unwrap();
    }
    let app = root.join("app");
    let env = [("DCR_COMPILER", "intentionally-missing-compiler")];
    for args in [&["fetch"][..], &["fetch", "--offline", "--frozen"]] {
        let out = run_dcr_env(args, &app, &env);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for name in ["app", "first", "second"] {
        assert!(root.join(name).join("dcr.lock").is_file());
        assert!(!root.join(name).join("target").exists());
    }
}

#[test]
fn list_and_uninstall_use_package_name_even_with_custom_filename() {
    let Some(compiler) = available_compiler() else {
        return;
    };
    let root = unique_sandbox_dir("uninstall");
    let app = root.join("my app");
    let bin = root.join("bin");
    let env = [
        ("DCR_COMPILER", compiler),
        ("DCRUP_BIN", bin.to_str().unwrap()),
    ];
    let list = || {
        let out = run_dcr_env(&["--output", "json", "install", "--list"], &root, &env);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(data["schema_version"], 1);
        data["packages"].clone()
    };
    assert_eq!(list(), serde_json::json!([]));
    assert!(!bin.exists());
    application(&app);
    let out = run_dcr_env(&["install", "--path", "."], &app, &env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let binary = installed(&bin);
    let entries = list();
    assert_eq!(entries[0]["name"], "demo");
    assert_eq!(entries[0]["version"], "1.0.0");
    assert_eq!(entries[0]["path"], serde_json::json!(binary));
    assert_eq!(entries[0]["present"], true);
    let text = run_dcr_env(&["install", "--list"], &root, &env);
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("demo v1.0.0") && stdout.contains("demo-tool"));

    let unrelated = bin.join("manual");
    fs::write(&unrelated, "outside DCR").unwrap();
    let out = run_dcr_env(&["uninstall", "manual"], &root, &env);
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(unrelated).unwrap(), "outside DCR");

    let out = run_dcr_env(&["--output", "json", "uninstall", "demo"], &root, &env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let event: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(event["event"], "uninstalled");
    assert!(!binary.exists());
    assert_eq!(list(), serde_json::json!([]));
    assert!(
        !run_dcr_env(&["uninstall", "demo"], &root, &env)
            .status
            .success()
    );
}

#[test]
fn uninstall_keeps_modified_binaries_and_can_forget_missing_files() {
    let Some(compiler) = available_compiler() else {
        return;
    };
    let root = unique_sandbox_dir("uninstall_modified");
    let bin = root.join("bin");
    let env = [
        ("DCR_COMPILER", compiler),
        ("DCRUP_BIN", bin.to_str().unwrap()),
    ];
    application(&root);
    let out = run_dcr_env(&["install", "--path", "."], &root, &env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let binary = installed(&bin);
    fs::write(&binary, "replacement").unwrap();
    let out = run_dcr_env(&["uninstall", "demo"], &root, &env);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("changed since installation"));
    assert_eq!(fs::read_to_string(&binary).unwrap(), "replacement");
    fs::remove_file(&binary).unwrap();
    let out = run_dcr_env(&["install", "--list"], &root, &env);
    assert!(String::from_utf8_lossy(&out.stdout).contains("(missing)"));
    assert!(
        run_dcr_env(&["uninstall", "demo"], &root, &env)
            .status
            .success()
    );
}

#[test]
fn force_transfers_binary_ownership_to_the_new_package() {
    let Some(compiler) = available_compiler() else {
        return;
    };
    let root = unique_sandbox_dir("install_ownership");
    let bin = root.join("bin");
    let env = [
        ("DCR_COMPILER", compiler),
        ("DCRUP_BIN", bin.to_str().unwrap()),
    ];
    application(&root);
    assert!(
        run_dcr_env(&["install", "--path", "."], &root, &env)
            .status
            .success()
    );
    let manifest = root.join("dcr.toml");
    let text = fs::read_to_string(&manifest)
        .unwrap()
        .replacen("demo", "other", 1);
    fs::write(manifest, text).unwrap();
    let out = run_dcr_env(&["install", "--path", ".", "--force"], &root, &env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !run_dcr_env(&["uninstall", "demo"], &root, &env)
            .status
            .success()
    );
    assert!(installed(&bin).is_file());
    assert!(
        run_dcr_env(&["uninstall", "other"], &root, &env)
            .status
            .success()
    );
    assert!(!installed(&bin).exists());
}

#[test]
fn parallel_installs_keep_both_records_and_failed_replacement_rolls_back() {
    let Some(compiler) = available_compiler() else {
        return;
    };
    let root = unique_sandbox_dir("parallel_install");
    let bin = root.join("bin");
    let env = [
        ("DCR_COMPILER", compiler),
        ("DCRUP_BIN", bin.to_str().unwrap()),
    ];
    let mut builds = Vec::new();
    for name in ["alpha", "beta"] {
        let app = root.join(name);
        application(&app);
        let manifest = app.join("dcr.toml");
        let text = fs::read_to_string(&manifest).unwrap().replace("demo", name);
        fs::write(manifest, text).unwrap();
        builds.push(
            Command::new(bin_path())
                .current_dir(&app)
                .envs(env)
                .args(["install", "--path", "."])
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    for build in builds {
        let out = build.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let list = || {
        let out = run_dcr_env(&["--output", "json", "install", "--list"], &root, &env);
        assert!(out.status.success());
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let before = list();
    assert_eq!(before["packages"][0]["name"], "alpha");
    assert_eq!(before["packages"][1]["name"], "beta");

    // A directory in the destination slot makes the final rename fail.
    application(&root.join("demo"));
    fs::create_dir(installed(&bin)).unwrap();
    let out = run_dcr_env(&["install", "--path", "demo", "--force"], &root, &env);
    assert!(!out.status.success());
    assert_eq!(list(), before);
    assert!(installed(&bin).is_dir());
}
