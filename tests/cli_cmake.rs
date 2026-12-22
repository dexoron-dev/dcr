mod common;
use common::*;
use std::{fs, process::Command};

#[test]
fn cmake_usage_and_frozen_lock() {
    exercise(false);
}

#[test]
fn cmake_git_fetch_and_offline_build() {
    exercise(true);
}

fn exercise(git: bool) {
    let required = std::env::var("DCR_TEST_COMPILER").ok();
    let compiler = match required.as_deref().or_else(|| available_compiler()) {
        Some(c) => c,
        None => return,
    };
    if Command::new("cmake").arg("--version").output().is_err() || (git && !is_git_in_path()) {
        assert!(
            required.is_none(),
            "CMake and Git are required in the toolchain matrix"
        );
        return;
    }
    let root = unique_sandbox_dir("cmake");
    let lib = root.join("local library");
    let app = root.join("app");
    fs::create_dir_all(lib.join("public headers")).unwrap();
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        lib.join("CMakeLists.txt"),
        r#"cmake_minimum_required(VERSION 3.15)
project(example LANGUAGES C)
file(APPEND "${CMAKE_CURRENT_SOURCE_DIR}/configure-count" "x")
if(DEFINED ENV{DCR_TEST_COMPILER} AND NOT CMAKE_C_COMPILER_ID STREQUAL EXPECTED_ID)
  message(FATAL_ERROR "Expected ${EXPECTED_ID}, got ${CMAKE_C_COMPILER_ID}")
endif()
if(NOT ENABLE_ANSWER)
  message(FATAL_ERROR "missing option")
endif()
add_library(base STATIC base.c)
target_include_directories(base PUBLIC "public headers")
target_compile_definitions(base PUBLIC ANSWER=42)
target_compile_options(base PUBLIC -DPROPAGATED=1)
add_library(api INTERFACE)
target_link_libraries(api INTERFACE base)
add_library(example::api ALIAS api)
add_library(other STATIC other.c)
target_include_directories(other PUBLIC "public headers")
target_compile_definitions(other PUBLIC ANSWER=42)
target_compile_options(other PUBLIC -DPROPAGATED=1)
"#,
    )
    .unwrap();
    fs::write(lib.join("public headers/answer.h"), "int answer(void);\n").unwrap();
    fs::write(lib.join("base.c"), "int answer(void){return 42;}").unwrap();
    fs::write(lib.join("other.c"), "int answer(void){return 99;}").unwrap();
    let source = if git {
        for args in [
            vec!["init"],
            vec!["add", "."],
            vec![
                "-c",
                "user.name=DCR",
                "-c",
                "user.email=dcr@example.test",
                "commit",
                "-m",
                "fixture",
            ],
            vec!["tag", "v1"],
        ] {
            assert!(
                Command::new("git")
                    .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
                    .args(args)
                    .current_dir(&lib)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        format!("git = {:?}\ntag = \"v1\"", lib.to_str().unwrap())
    } else {
        "path = \"../local library\"".to_string()
    };
    let expected_id = if compiler == "cl" { "MSVC" } else { "GNU" };
    let manifest = format!(
        r#"[package]
name = "app"
version = "1.0.0"
[build]
language = "c"
compiler = "{compiler}"
[dependencies.example]
{source}
provider = "cmake"
target = "example::api"
[dependencies.example.cmake.options]
ENABLE_ANSWER = true
EXPECTED_ID = "{expected_id}"
"#
    );
    let use_ninja = !git
        && Command::new("ninja")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
    let manifest = if use_ninja {
        manifest.replace("[dependencies.example.cmake.options]", "[dependencies.example.cmake]\ngenerator = \"Ninja\"\n[dependencies.example.cmake.options]")
    } else {
        manifest
    };
    fs::write(app.join("dcr.toml"), &manifest).unwrap();
    fs::write(
        app.join("src/main.c"),
        "#include <answer.h>\nint main(void){return PROPAGATED && answer()==ANSWER ? 0 : 1;}",
    )
    .unwrap();
    let home = root.join("home");
    let run = |args: &[&str]| {
        if git {
            run_dcr_env(args, &app, &[("DCR_HOME", home.to_str().unwrap())])
        } else {
            run_dcr(args, &app)
        }
    };
    let check = |args: &[&str]| {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    check(&["fetch"]);
    assert!(!app.join("target/cmake").exists());
    let lock = fs::read_to_string(app.join("dcr.lock")).unwrap();
    assert!(lock.contains("cmake:example::api"));
    assert!(check(&["tree"]).contains("example::api"));
    check(&["build", "--offline", "--frozen"]);
    if use_ninja {
        let count = || {
            fs::read_to_string(lib.join("configure-count"))
                .unwrap()
                .len()
        };
        let initial = count();
        check(&["build", "--offline", "--frozen"]);
        assert_eq!(count(), initial, "unchanged Ninja project reconfigured");
        let cmake = lib.join("CMakeLists.txt");
        let original = fs::read_to_string(&cmake).unwrap();
        fs::write(&cmake, original.replace("ANSWER=42", "ANSWER=41")).unwrap();
        check(&["build", "--offline", "--frozen"]);
        assert!(count() > initial, "CMake input change was ignored");
        let artifact = || {
            let metadata: serde_json::Value =
                serde_json::from_slice(&fs::read(app.join(".dcr/build-info.json")).unwrap())
                    .unwrap();
            Command::new(metadata["artifact_path"].as_str().unwrap())
                .current_dir(&app)
                .status()
                .unwrap()
                .code()
        };
        assert_eq!(artifact(), Some(1), "new public definition was not applied");
        fs::write(&cmake, original).unwrap();
        check(&["build", "--offline", "--frozen"]);
        assert_eq!(artifact(), Some(0));
        let before_force = count();
        check(&["build", "--force", "--offline", "--frozen"]);
        assert!(count() > before_force);
        let before_online = count();
        check(&["build"]);
        assert!(
            count() > before_online,
            "offline settings leaked into online build"
        );
    }
    check(&["build", "--release", "--offline", "--frozen"]);
    check(&["gen", "compile-commands"]);
    let cc = fs::read_to_string(app.join(".dcr/compile_commands.json")).unwrap();
    assert!(cc.contains("ANSWER=42") && cc.contains("public headers"));
    if !git {
        check(&["test", "--init"]);
        check(&["test"]);
        check(&["run"]);
        // The original archive is older than the executable after switching back.
        fs::write(
            app.join("dcr.toml"),
            manifest.replace("example::api", "other"),
        )
        .unwrap();
        check(&["build"]);
        assert_eq!(run(&["run"]).status.code(), Some(1));
        fs::write(app.join("dcr.toml"), &manifest).unwrap();
        check(&["run"]);
        fs::write(lib.join("base.c"), "int answer(void){return 43;}").unwrap();
        check(&["build"]);
        assert_eq!(run(&["run"]).status.code(), Some(1));
        // A public header outside the application can change without rebuilding the archive.
        fs::write(
            lib.join("public headers/answer.h"),
            "int answer(void);\n#undef ANSWER\n#define ANSWER 43\n",
        )
        .unwrap();
        check(&["run"]);
    }
    fs::write(
        app.join("dcr.toml"),
        manifest.replace("example::api", "bad::target"),
    )
    .unwrap();
    let failed = run(&["build", "--frozen"]);
    assert!(!failed.status.success() && String::from_utf8_lossy(&failed.stderr).contains("frozen"));
    assert_eq!(lock, fs::read_to_string(app.join("dcr.lock")).unwrap());
    let failed = run(&["build", "--offline"]);
    assert!(
        !failed.status.success() && String::from_utf8_lossy(&failed.stderr).contains("bad::target")
    );
}
