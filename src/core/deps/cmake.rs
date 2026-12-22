//! Obtain usage requirements from a real consumer, including aliases and
//! transitive dependencies that have no standalone File API target.
use super::{Config, ResolveOptions, ResolvedDeps};
use crate::utils::build::{get_language_with_profile_or_default, primary_language};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    generator: Option<String>,
    toolchain: Option<PathBuf>,
    build_type: Option<String>,
    #[serde(default)]
    options: BTreeMap<String, toml::Value>,
}

pub(crate) struct Project {
    source: PathBuf,
    target: String,
    settings: Settings,
    pub metadata: String,
}

impl Project {
    pub fn parse(source: PathBuf, value: &toml::Value) -> Result<Self, String> {
        if !source.join("CMakeLists.txt").is_file() {
            return Err(format!("missing CMakeLists.txt in {}", source.display()));
        }
        let target = value
            .get("target")
            .and_then(|v| v.as_str())
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_+.-:".contains(&b))
            })
            .ok_or("expected a CMake target name")?
            .to_owned();
        let settings: Settings = value
            .get("cmake")
            .cloned()
            .map(|v| v.try_into())
            .transpose()
            .map_err(|e| format!("invalid cmake settings: {e}"))?
            .unwrap_or_default();
        for (key, v) in &settings.options {
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                || !matches!(
                    v,
                    toml::Value::String(_) | toml::Value::Boolean(_) | toml::Value::Integer(_)
                )
                || matches!(
                    key.as_str(),
                    "CMAKE_BUILD_TYPE"
                        | "CMAKE_TOOLCHAIN_FILE"
                        | "FETCHCONTENT_FULLY_DISCONNECTED"
                        | "DCR_SOURCE"
                        | "DCR_TARGET"
                )
            {
                return Err(format!("invalid or reserved cmake option {key}"));
            }
        }
        let metadata = format!("cmake:{target}:{:x}", Sha256::digest(value.to_string()));
        Ok(Self {
            source,
            target,
            settings,
            metadata,
        })
    }

    pub fn resolve(
        &self,
        config: &Config,
        root: &Path,
        profile: &str,
        triple: Option<&str>,
        mode: ResolveOptions,
        build: bool,
    ) -> Result<ResolvedDeps, String> {
        let settings = &self.settings;
        let kind = settings
            .build_type
            .as_deref()
            .unwrap_or(if profile == "release" {
                "Release"
            } else {
                "Debug"
            });
        let language = get_language_with_profile_or_default(config, profile);
        let cpp = primary_language(&language) == "cxx";
        let compiler =
            crate::core::build::resolve::project_compiler(config, &language, profile, triple);
        let msvc = crate::core::build::builder::builder_for(&compiler).id() == "msvc";
        let env_generator = std::env::var("CMAKE_GENERATOR").ok();
        let generator = settings
            .generator
            .as_deref()
            .or(env_generator.as_deref())
            .or_else(|| {
                if !cfg!(windows) {
                    return None;
                }
                if Command::new("ninja")
                    .arg("--version")
                    .output()
                    .is_ok_and(|o| o.status.success())
                {
                    Some("Ninja")
                } else if msvc {
                    Some("NMake Makefiles")
                } else {
                    Some("MinGW Makefiles")
                }
            });
        let visual = generator.is_some_and(|g| g.starts_with("Visual Studio"));
        if cfg!(windows)
            && settings.toolchain.is_none()
            && ((visual && !msvc && !compiler.is_empty())
                || (msvc && generator == Some("MinGW Makefiles")))
        {
            return Err(format!(
                "CMake generator {generator:?} is incompatible with {compiler}. Use Ninja or select a matching compiler"
            ));
        }
        let (lang, ext) = if cpp { ("CXX", "cpp") } else { ("C", "c") };
        let key = format!(
            "{:x}",
            Sha256::digest(format!(
                "{}:{}:{kind}:{lang}:{triple:?}:{compiler}:{generator:?}",
                self.source.display(),
                self.metadata
            ))
        );
        let root = crate::utils::fs::canonicalize_path(root);
        let dir = root.join("target/cmake").join(&key[..20]);
        let out = dir.join("build");
        let api = out.join(".cmake/api/v1");
        fs::create_dir_all(api.join("query")).map_err(io)?;
        let lock = fs::File::create(dir.join(".lock")).map_err(io)?;
        lock.lock().map_err(io)?;
        write_changed(&api.join("query/codemodel-v2"), "")?;
        write_changed(
            &dir.join(format!("probe.{ext}")),
            "int main(void) { return 0; }\n",
        )?;
        write_changed(
            &dir.join("CMakeLists.txt"),
            &format!(
                r#"cmake_minimum_required(VERSION 3.15)
project(dcr_consumer LANGUAGES {lang})
add_subdirectory("${{DCR_SOURCE}}" dependency EXCLUDE_FROM_ALL)
if(NOT TARGET "${{DCR_TARGET}}")
  message(FATAL_ERROR "Unknown CMake target: ${{DCR_TARGET}}")
endif()
add_executable(dcr_probe probe.{ext})
target_link_libraries(dcr_probe PRIVATE "${{DCR_TARGET}}")
"#
            ),
        )?;
        let mut cmd = Command::new("cmake");
        cmd.arg("-S")
            .arg(&dir)
            .arg("-B")
            .arg(&out)
            .arg(format!("-DDCR_SOURCE:PATH={}", self.source.display()))
            .arg(format!("-DDCR_TARGET={}", self.target))
            .arg(format!("-DCMAKE_BUILD_TYPE={kind}"))
            .arg(format!(
                "-DFETCHCONTENT_FULLY_DISCONNECTED={}",
                if mode.offline || mode.frozen {
                    "ON"
                } else {
                    "OFF"
                }
            ));
        if cfg!(windows) && settings.toolchain.is_none() {
            if !visual && !compiler.is_empty() {
                cmd.arg(format!("-DCMAKE_{lang}_COMPILER={compiler}"));
            }
            if msvc {
                // cl defaults to /MT unless the application explicitly selects another CRT.
                cmd.arg("-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded");
            }
        }
        if let Some(generator) = generator {
            cmd.arg("-G").arg(generator);
        }
        if let Some(path) = &settings.toolchain {
            cmd.arg(format!(
                "-DCMAKE_TOOLCHAIN_FILE={}",
                root.join(path).display()
            ));
        }
        for (key, v) in &settings.options {
            let val = match v {
                toml::Value::Boolean(true) => "ON".into(),
                toml::Value::Boolean(false) => "OFF".into(),
                toml::Value::String(s) => s.clone(),
                _ => v.to_string(),
            };
            cmd.arg(format!("-D{key}={val}"));
        }
        let reply = api.join("reply");
        // A Ninja graph with CMake regeneration enabled already tracks the
        // project's configure inputs. Never skip Ninja: it owns source, header,
        // generated-file and custom-command dependencies.
        let ninja = generator == Some("Ninja")
            && !settings.options.contains_key("CMAKE_MAKE_PROGRAM")
            && settings.toolchain.is_none();
        let stamp = dir.join("configured");
        let signature = configure_signature(&cmd);
        let reuse = build
            && !mode.force_configure
            && ninja
            && out.join("build.ninja").is_file()
            && fs::read_to_string(&stamp).is_ok_and(|s| s == signature)
            && reusable_cache(&out);
        if !reuse {
            if ninja {
                write_changed(&stamp, "")?;
            }
            run(&mut cmd)?;
            if ninja {
                write_changed(&stamp, &signature)?;
            }
        }
        if build {
            if reuse {
                let mut backend = Command::new("ninja");
                backend.arg("-C").arg(&out);
                if let Some(jobs) =
                    std::env::var_os("CMAKE_BUILD_PARALLEL_LEVEL").filter(|s| !s.is_empty())
                {
                    backend.arg("-j").arg(jobs);
                }
                run(backend.arg("dcr_probe"))?;
                // Regeneration can replace the entire File API reply. If it
                // was removed independently, restore it via normal configure.
                if let Ok(usage) = read_usage(&out, &reply, kind) {
                    return Ok(usage);
                }
                write_changed(&stamp, "")?;
                run(&mut cmd)?;
                write_changed(&stamp, &signature)?;
            }
            run(Command::new("cmake").arg("--build").arg(&out).args([
                "--config",
                kind,
                "--target",
                "dcr_probe",
            ]))?;
        }
        read_usage(&out, &reply, kind)
    }
}

fn configure_signature(cmd: &Command) -> String {
    let mut hash = Sha256::new();
    for arg in cmd.get_args() {
        hash.update(arg.as_encoded_bytes());
        hash.update([0]);
    }
    // CMake scripts may consult arbitrary ENV variables. Persist only the
    // digest, not their contents. Sort for stable results across processes.
    for (key, value) in std::env::vars_os().collect::<BTreeMap<_, _>>() {
        hash.update(key.as_encoded_bytes());
        hash.update([0]);
        hash.update(value.as_encoded_bytes());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

fn reusable_cache(out: &Path) -> bool {
    let Ok(cache) = fs::read_to_string(out.join("CMakeCache.txt")) else {
        return false;
    };
    cache.lines().any(|l| l == "CMAKE_GENERATOR:INTERNAL=Ninja")
        && cache.lines().any(|l| {
            l.strip_prefix("CMAKE_MAKE_PROGRAM:FILEPATH=")
                .is_some_and(|p| Path::new(p).file_stem().is_some_and(|s| s == "ninja"))
        })
        && !cache
            .lines()
            .any(|l| l.starts_with("CMAKE_SUPPRESS_REGENERATION:"))
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}
fn write_changed(path: &Path, data: &str) -> Result<(), String> {
    if fs::read_to_string(path).ok().as_deref() != Some(data) {
        fs::write(path, data).map_err(io)?;
    }
    Ok(())
}
fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("cannot run cmake: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cmake failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}
fn json(path: &Path) -> Result<Value, String> {
    serde_json::from_slice(&fs::read(path).map_err(io)?).map_err(|e| e.to_string())
}
fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn words(v: &Value) -> Result<Vec<String>, String> {
    let raw = v["fragment"]
        .as_str()
        .ok_or("missing CMake command fragment")?;
    #[cfg(windows)]
    let raw = &raw.replace('\\', "/");
    shlex::split(raw).ok_or_else(|| format!("invalid CMake command fragment: {raw}"))
}
fn read_usage(out: &Path, reply: &Path, kind: &str) -> Result<ResolvedDeps, String> {
    let index = fs::read_dir(reply)
        .map_err(io)?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("index-"))
        .map(|e| e.path())
        .max()
        .ok_or("missing CMake File API index")?;
    let read = |obj: &Value| {
        json(
            &reply.join(
                obj["jsonFile"]
                    .as_str()
                    .ok_or("missing CMake File API reply")?,
            ),
        )
    };
    let model = read(&json(&index)?["reply"]["codemodel-v2"])?;
    let cfg = items(&model["configurations"])
        .find(|c| c["name"] == kind)
        .ok_or_else(|| format!("missing CMake configuration {kind}"))?;
    let probe = read(
        items(&cfg["targets"])
            .find(|t| t["name"] == "dcr_probe")
            .ok_or("missing CMake consumer")?,
    )?;
    let mut deps = ResolvedDeps {
        has_cmake: true,
        ..Default::default()
    };
    let group = &probe["compileGroups"][0];
    for inc in items(&group["includes"]) {
        deps.include_dirs.push(
            inc["path"]
                .as_str()
                .ok_or("invalid include path")?
                .to_owned(),
        );
    }
    for def in items(&group["defines"]) {
        deps.cflags.push(format!(
            "-D{}",
            def["define"].as_str().ok_or("invalid definition")?
        ));
    }
    // Fragments without backtraces come from CMake's own profile defaults.
    for f in items(&group["compileCommandFragments"]).filter(|f| f.get("backtrace").is_some()) {
        deps.cflags.extend(words(f)?);
    }
    for f in items(&probe["link"]["commandFragments"]) {
        if f["role"] == "flags" && f.get("backtrace").is_none() {
            continue;
        }
        for arg in words(f)? {
            let path = out.join(&arg);
            deps.ldflags.push(
                if !arg.starts_with('-') && (path.is_file() || arg.starts_with("dependency/")) {
                    path.to_string_lossy().into_owned()
                } else {
                    arg
                },
            );
        }
    }
    Ok(deps)
}
