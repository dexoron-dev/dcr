#!/usr/bin/env python3
"""Run real build commands on disposable copies of the checked-in projects.

Supports Linux, macOS, and Windows with Clang (default) or GCC, across both
synthetic micro-benchmarks and real-world projects (Lua, SQLite, fmt).
"""

import argparse
import csv
import hashlib
import json
import os
import platform
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
PROJECTS = HERE / "projects"
EXAMPLES = ROOT / "examples"

IS_WINDOWS = sys.platform == "win32"
IS_MACOS = sys.platform == "darwin"
IS_LINUX = sys.platform.startswith("linux")
EXE_SUFFIX = ".exe" if IS_WINDOWS else ""
SHARED_EXT = "dll" if IS_WINDOWS else ("dylib" if IS_MACOS else "so")
SHARED_FLAG = "-dynamiclib" if IS_MACOS else "-shared"

SYNTHETIC_CASES = (
    "tiny",
    "c",
    "cpp",
    "scale",
    "native",
    "workspace",
    "cmake",
    "pkg",
    "static",
    "shared",
)
REAL_CASES = ("lua", "sqlite", "zstd", "fmt")
CASES = SYNTHETIC_CASES + REAL_CASES
STEPS = ("clean", "noop", "source", "header", "library", "dep_header", "rebuild")
TOOLS = ("dcr", "make", "ninja", "cmake", "meson")
COMPILERS = {
    "clang": ("clang", "clang++"),
    "gcc": ("gcc", "g++"),
    "msvc": ("cl", "cl"),
}
PRESETS = {
    "release": f"target/release/dcr{EXE_SUFFIX}",
    "fast": f"target/fast/dcr{EXE_SUFFIX}",
    "o3": f"target/bench-o3/release/dcr{EXE_SUFFIX}",
    "dev": f"target/debug/dcr{EXE_SUFFIX}",
}
FLAGS = "-O2 -DNDEBUG"
WIN_CXX_EXTRA = "-D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH" if IS_WINDOWS else ""
CXX_FLAGS = f"{FLAGS} {WIN_CXX_EXTRA}".strip()
MSVC_C_FLAGS = "/O2 /DNDEBUG /MT"
MSVC_CXX_FLAGS = "/O2 /DNDEBUG /EHsc /MT /utf-8"
MSVC_CMAKE_C_FLAGS = "/O2 /DNDEBUG"
MSVC_CMAKE_CXX_FLAGS = "/O2 /DNDEBUG /EHsc /utf-8"
LIBRARIES = {"native", "cmake", "static", "shared"}
LIB_EDIT_CASES = {"native", "cmake", "workspace"}
CMAKE_PROVIDER_CASES = {"cmake", "fmt"}
SCALE_UNITS = 64
ALL = [
    (c, s)
    for c in CASES
    for s in STEPS
    if (s not in ("library", "dep_header") or c in LIB_EDIT_CASES)
]


def available_cpus():
    if hasattr(os, "sched_getaffinity"):
        return sorted(os.sched_getaffinity(0))
    return list(range(os.cpu_count() or 1))


def detect_cpu_name():
    if IS_LINUX:
        cpuinfo = Path("/proc/cpuinfo")
        if cpuinfo.is_file():
            for line in cpuinfo.read_text(errors="replace").splitlines():
                if line.startswith("model name"):
                    return line.split(":", 1)[1].strip()
    elif IS_MACOS:
        res = subprocess.run(
            ["sysctl", "-n", "machdep.cpu.brand_string"],
            capture_output=True,
            text=True,
            check=False,
        )
        if res.returncode == 0 and res.stdout.strip():
            return res.stdout.strip()
    return (
        platform.processor()
        or os.environ.get("PROCESSOR_IDENTIFIER")
        or platform.machine()
    )


def find_archiver(compiler="clang"):
    if compiler == "msvc":
        return "lib"
    candidates = ("llvm-ar", "ar") if IS_WINDOWS else ("ar", "llvm-ar")
    for candidate in candidates:
        if shutil.which(candidate):
            return candidate
    return candidates[0]


def tool_version(tool, env):
    if tool in ("cl", "lib"):
        cmd = ["cl"] if tool == "cl" else ["lib", "/?"]
        res = subprocess.run(
            cmd,
            cwd=ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
            check=False,
        )
        for line in res.stdout.splitlines():
            line = line.strip()
            if line:
                return line
        return "MSVC cl" if tool == "cl" else "MSVC lib"
    try:
        out = run([tool, "--version"], ROOT, env)
        return out.splitlines()[0] if out else tool
    except RuntimeError:
        if tool == "ar":
            return "BSD ar" if IS_MACOS else "ar"
        raise


def select(args):
    suite = getattr(args, "suite", "synthetic")
    if args.cases is not None:
        allowed_cases = set(args.cases)
    elif args.tests:
        allowed_cases = set(CASES)
    elif suite == "real":
        allowed_cases = set(REAL_CASES)
    elif suite == "all":
        allowed_cases = set(CASES)
    else:
        allowed_cases = set(SYNTHETIC_CASES)
    chosen = set(args.tests or [f"{c}:{s}" for c, s in ALL])
    result = [
        (c, s)
        for c, s in ALL
        if c in allowed_cases and s in args.steps and f"{c}:{s}" in chosen
    ]
    if not result:
        raise ValueError("No matching tests. See --list.")
    return result


def variants(specs, root=ROOT):
    result = {}
    for spec in specs:
        if spec in PRESETS:
            label, raw = spec, PRESETS[spec]
        else:
            label, sep, raw = spec.partition("=")
            if not sep or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,30}", label):
                raise ValueError(
                    f"Expected a preset or NAME=target/.../dcr, got {spec}"
                )
        if label in result or label in TOOLS:
            raise ValueError(f"Duplicate or reserved build label: {label}")
        path = Path(raw)
        if (
            path.is_absolute()
            or path.parts[:1] != ("target",)
            or ".." in path.parts
            or not (root / path).resolve().is_relative_to((root / "target").resolve())
        ):
            raise ValueError(
                f"Binary must be relative to the repository under target/: {raw}"
            )
        result[label] = path
    return result


def matrix_builds(path):
    """Allow only profile overrides, never commands or arbitrary environment keys."""
    matrix = tomllib.loads(path.read_text(encoding="utf-8"))
    if not matrix:
        raise ValueError("Empty Cargo matrix")
    for name, options in matrix.items():
        if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,30}", name) or name in (
            *TOOLS,
            *PRESETS,
        ):
            raise ValueError(f"Invalid or reserved matrix name: {name}")
        if not isinstance(options, dict) or not options:
            raise ValueError(f"Expected Cargo options for {name}")
        for key, v in options.items():
            valid = {
                "opt-level": type(v) is int and 0 <= v <= 3 or v in ("s", "z"),
                "lto": isinstance(v, bool) or v in ("off", "thin", "fat"),
                "codegen-units": type(v) is int and v > 0,
                "panic": v in ("abort", "unwind"),
                "strip": isinstance(v, bool) or v in ("none", "debuginfo", "symbols"),
            }
            if not valid.get(key, False):
                raise ValueError(f"Unsupported Cargo setting: {name}.{key}={v}")
    return matrix


def build_preset(name, options=None):
    if not options and name not in PRESETS:
        raise ValueError(
            "--build only accepts release, fast, dev or o3. Prepare custom binaries separately."
        )
    cmd = [
        "cargo",
        "build",
        "--locked",
        "--profile",
        "release" if options or name == "o3" else name,
    ]
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(ROOT / "target")
    if options:
        cmd.extend(["--target-dir", f"target/bench-matrix/{name}"])
        for key, value in options.items():
            env["CARGO_PROFILE_RELEASE_" + key.replace("-", "_").upper()] = str(
                value
            ).lower()
    elif name == "o3":
        env["CARGO_PROFILE_RELEASE_OPT_LEVEL"] = "3"
        cmd.extend(["--target-dir", "target/bench-o3"])
    subprocess.run(cmd, cwd=ROOT, env=env, check=True)


def environment(jobs, compiler="clang"):
    cc, cxx = COMPILERS[compiler]
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith("DCR_")
        and k
        not in (
            "CFLAGS",
            "CXXFLAGS",
            "LDFLAGS",
            "CPPFLAGS",
            "MAKEFLAGS",
            "CMAKE_GENERATOR",
            "NINJAFLAGS",
        )
    }
    env.update(
        CC=cc,
        CXX=cxx,
        CMAKE_BUILD_PARALLEL_LEVEL=str(jobs),
        CCACHE_DISABLE="1",
        DCR_NO_GLOBAL_CONFIG="1",
        LC_ALL="C",
    )
    return env


def run(cmd, p, env):
    result = subprocess.run(
        cmd,
        check=False,
        cwd=p,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    if result.returncode:
        raise RuntimeError(f"{p}: {cmd}\n{result.stdout[-3500:]}")
    return result.stdout.strip()


def _rewrite_compilers(p, cc, cxx, compiler="clang"):
    ar_tool = find_archiver(compiler)
    for name in ("dcr.toml", "Makefile", "build.ninja", "CMakeLists.txt", "meson.build"):
        for path in p.rglob(name):
            text = path.read_text(encoding="utf-8")
            updated = text
            if compiler == "msvc":
                if name == "dcr.toml":
                    is_cpp = 'language = "cpp"' in updated or 'language = "c++"' in updated
                    updated = re.sub(r'compiler = "(?:gcc|g\+\+)"', 'compiler = "cl"', updated)
                    if is_cpp:
                        updated = updated.replace(
                            'cflags = ["-O2","-DNDEBUG"]',
                            'cflags = ["/O2","/DNDEBUG","/EHsc","/MT","/utf-8"]',
                        )
                    else:
                        updated = updated.replace(
                            'cflags = ["-O2","-DNDEBUG"]',
                            'cflags = ["/O2","/DNDEBUG","/MT"]',
                        )
                    updated = updated.replace(
                        'options={CMAKE_C_FLAGS_RELEASE="-O2 -DNDEBUG"}',
                        f'options={{CMAKE_C_FLAGS_RELEASE="{MSVC_CMAKE_C_FLAGS}", CMAKE_MSVC_RUNTIME_LIBRARY="MultiThreaded"}}',
                    )
                elif name == "build.ninja":
                    is_cpp = "g++" in updated
                    lang_flag = "/TP" if is_cpp else "/TC"
                    flags = MSVC_CXX_FLAGS if is_cpp else MSVC_C_FLAGS
                    inc_match = re.search(r"-I(\S+)", updated)
                    inc_flag = f"/I{inc_match.group(1)} " if inc_match else ""
                    lines = ["msvc_deps_prefix = Note: including file:"]
                    skip_depfile = False
                    for line in updated.splitlines():
                        if line.startswith("  command = ") and "-MMD -MF" in line:
                            lines.append(
                                f"  command = cl /nologo {lang_flag} {flags} {inc_flag}/showIncludes /c $in /Fo$out"
                            )
                            skip_depfile = True
                        elif skip_depfile and line.strip().startswith("depfile ="):
                            continue
                        elif skip_depfile and line.strip() == "deps = gcc":
                            lines.append("  deps = msvc")
                            skip_depfile = False
                        elif line.startswith("  command = ") and " -o $out" in line:
                            lines.append("  command = cl /nologo $in /Fe$out")
                        elif line.startswith("  command = ar rcs"):
                            lines.append("  command = lib /nologo /OUT:$out $in")
                        else:
                            l = line.replace("dep/libcore.a", "dep/core.lib")
                            l = l.replace("libcore.a", "core.lib")
                            l = re.sub(r"\b([ab]\d+)\.o\b", r"\1.obj", l)
                            l = re.sub(r"^build bench:", "build bench.exe:", l)
                            l = re.sub(r"^default bench$", "default bench.exe", l)
                            lines.append(l)
                    updated = "\n".join(lines) + "\n"
                if updated != text:
                    path.write_text(updated, encoding="utf-8")
                continue
            if name in ("dcr.toml", "Makefile", "build.ninja"):
                if cc != "gcc" or cxx != "g++":
                    updated = re.sub(r"\bg\+\+", cxx, updated)
                    updated = re.sub(r"(?<!deps = )\bgcc\b", cc, updated)
                if ar_tool != "ar":
                    updated = re.sub(r"\bar rcs\b", f"{ar_tool} rcs", updated)
            if IS_MACOS and name in ("Makefile", "build.ninja", "CMakeLists.txt", "meson.build"):
                updated = updated.replace("libcore.so", "libcore.dylib")
            elif IS_WINDOWS:
                if name == "dcr.toml":
                    if 'language = "cpp"' in updated or 'language = "c++"' in updated:
                        updated = updated.replace(
                            'cflags = ["-O2","-DNDEBUG"]',
                            f'cflags = ["-O2","-DNDEBUG","{WIN_CXX_EXTRA}"]',
                        )
                    updated = updated.replace(
                        'options={CMAKE_C_FLAGS_RELEASE="-O2 -DNDEBUG"}',
                        'options={CMAKE_C_FLAGS_RELEASE="-O2 -DNDEBUG", CMAKE_MSVC_RUNTIME_LIBRARY="MultiThreaded"}',
                    )
                if name in ("Makefile", "build.ninja", "CMakeLists.txt", "meson.build"):
                    updated = updated.replace("libcore.so", "libcore.dll")
                if name in ("Makefile", "build.ninja", "meson.build"):
                    updated = updated.replace("dep/libcore.a", "dep/core.lib")
                if name in ("Makefile", "build.ninja"):
                    updated = updated.replace(f"{cxx} {FLAGS}", f"{cxx} {CXX_FLAGS}")
                if name == "meson.build":
                    updated = updated.replace(
                        "cpp_args:['-O2', '-DNDEBUG']",
                        f"cpp_args:['-O2', '-DNDEBUG', '{WIN_CXX_EXTRA}']",
                    )
                if name == "build.ninja":
                    updated = re.sub(r"^build bench:", "build bench.exe:", updated, flags=re.M)
                    updated = re.sub(r"^default bench$", "default bench.exe", updated, flags=re.M)
                elif name == "Makefile":
                    updated = re.sub(r"^bench:", "bench.exe:", updated, flags=re.M)
            if updated != text:
                path.write_text(updated, encoding="utf-8")


def _materialize_scale(p, cc, compiler="clang"):
    src = p / "src"
    src.mkdir(parents=True)
    (src / "common.h").write_text("#define OFFSET 1\n")
    units = []
    for i in range(SCALE_UNITS):
        (src / f"u{i}.c").write_text(
            f'#include "common.h"\nint u{i}(int x){{return x+{i}+OFFSET;}}\n'
        )
        units.append(f"src/u{i}.c")
    decls = "\n".join(f"int u{i}(int);" for i in range(SCALE_UNITS))
    calls = "+".join(f"u{i}(10)" for i in range(SCALE_UNITS))
    (src / "main.c").write_text(
        f'#include <stdio.h>\n#include "common.h"\n{decls}\n'
        f'int main(void){{int v=OFFSET+0+{calls};printf("%d\\n",v);return 0;}}\n'
    )
    all_srcs = ["src/main.c", *units]
    obj_ext = "obj" if compiler == "msvc" else "o"
    objs = [f"a{i}.{obj_ext}" for i in range(len(all_srcs))]
    exe = f"bench{EXE_SUFFIX}"

    cflags_toml = '["/O2","/DNDEBUG","/MT"]' if compiler == "msvc" else '["-O2","-DNDEBUG"]'
    (p / "dcr.toml").write_text(
        '[package]\nname = "bench"\nversion = "1.0.0"\ndcr-version = "0.10.2"\n'
        f'[build]\nkind = "bin"\nlanguage = "c"\ncompiler = "{cc}"\n'
        f"cflags = {cflags_toml}\n"
    )
    make_lines = [f"{exe}: {' '.join(objs)}", f"\t{cc} $^ -o $@"]
    for obj, s in zip(objs, all_srcs):
        make_lines.append(f"{obj}: {s}\n\t{cc} {FLAGS} -MMD -MF $@.d -c $< -o $@")
    make_lines.append("-include $(wildcard *.d)\n")
    (p / "Makefile").write_text("\n".join(make_lines))

    if compiler == "msvc":
        ninja_lines = [
            "msvc_deps_prefix = Note: including file:",
            "rule cc",
            f"  command = cl /nologo /TC {MSVC_C_FLAGS} /showIncludes /c $in /Fo$out",
            "  deps = msvc",
            "rule link",
            "  command = cl /nologo $in /Fe$out",
            f"build {exe}: link {' '.join(objs)}",
        ]
    else:
        ninja_lines = [
            "rule cc",
            f"  command = {cc} {FLAGS} -MMD -MF $out.d -c $in -o $out",
            "  depfile = $out.d",
            "  deps = gcc",
            "rule link",
            f"  command = {cc} $in -o $out",
            f"build {exe}: link {' '.join(objs)}",
        ]
    for obj, s in zip(objs, all_srcs):
        ninja_lines.append(f"build {obj}: cc {s}")
    ninja_lines.append(f"default {exe}\n")
    (p / "build.ninja").write_text("\n".join(ninja_lines))

    cmake_srcs = " ".join(all_srcs)
    (p / "CMakeLists.txt").write_text(
        "cmake_minimum_required(VERSION 3.15)\n"
        "project(bench LANGUAGES C)\n"
        f"add_executable(bench {cmake_srcs})\n"
    )
    meson_srcs = ", ".join(f"'{s}'" for s in all_srcs)
    (p / "meson.build").write_text(
        "project('bench','c',default_options:['buildtype=plain','warning_level=0','b_staticpic=false'])\n"
        f"executable('bench',[{meson_srcs}],c_args:['-O2', '-DNDEBUG'])\n"
    )


def _materialize_workspace(p, cc, compiler="clang"):
    """Two static libraries (math -> core) + bench binary in one workspace."""
    ar_tool = find_archiver(compiler)
    exe = f"bench{EXE_SUFFIX}"
    cflags_toml = '["/O2","/DNDEBUG","/MT"]' if compiler == "msvc" else '["-O2","-DNDEBUG"]'
    for sub in ("math/src", "core/src", "app/src"):
        (p / sub).mkdir(parents=True)

    (p / "math/src/math_api.h").write_text(
        "#define API_BONUS 0\nint math_val(void);\n"
    )
    (p / "math/src/m0.c").write_text(
        "int m1(void),m2(void),m3(void); int math_val(void){return 36+m1()+m2()+m3();}\n"
    )
    for k in (1, 2, 3):
        (p / f"math/src/m{k}.c").write_text(f"int m{k}(void){{return {k};}}\n")
    (p / "math/dcr.toml").write_text(
        '[package]\nname = "math"\nversion = "1.0.0"\ndcr-version = "0.10.2"\n'
        f'[build]\nkind = "staticlib"\nlanguage = "c"\ncompiler = "{cc}"\n'
        f"cflags = {cflags_toml}\n"
    )

    (p / "core/src/core_api.h").write_text("int core_val(void);\n")
    (p / "core/src/c0.c").write_text(
        '#include "math_api.h"\nint c1(void),c2(void),c3(void);\n'
        "int core_val(void){return math_val()+c1()+c2()+c3()+4;}\n"
    )
    for k in (1, 2, 3):
        (p / f"core/src/c{k}.c").write_text(f"int c{k}(void){{return {k};}}\n")
    (p / "core/dcr.toml").write_text(
        '[package]\nname = "core"\nversion = "1.0.0"\ndcr-version = "0.10.2"\n'
        f'[build]\nkind = "staticlib"\nlanguage = "c"\ncompiler = "{cc}"\n'
        f"cflags = {cflags_toml}\n"
    )

    (p / "app/src/common.h").write_text("#define OFFSET 1\n")
    app_units = []
    for i in range(8):
        (p / f"app/src/u{i}.c").write_text(
            f'#include "common.h"\nint u{i}(int x){{return x+{i}+OFFSET;}}\n'
        )
        app_units.append(f"app/src/u{i}.c")
    decls = "\n".join(f"int u{i}(int);" for i in range(8))
    calls = "+".join(f"u{i}(10)" for i in range(8))
    (p / "app/src/main.c").write_text(
        '#include <stdio.h>\n#include "common.h"\n#include "math_api.h"\n#include "core_api.h"\n'
        f"{decls}\n"
        f'int main(void){{int v=OFFSET+0+API_BONUS+{calls}+core_val();printf("%d\\n",v);return 0;}}\n'
    )
    (p / "app/dcr.toml").write_text(
        '[package]\nname = "bench"\nversion = "1.0.0"\ndcr-version = "0.10.2"\n'
        f'[build]\nkind = "bin"\nlanguage = "c"\ncompiler = "{cc}"\n'
        f"cflags = {cflags_toml}\n"
    )

    (p / "dcr.toml").write_text(
        "[build]\nworkspace_only = true\n\n"
        '[workspace.math]\npath = "math"\n\n'
        '[workspace.core]\npath = "core"\ndeps = ["math"]\n\n'
        '[workspace.app]\npath = "app"\ndeps = ["core", "math"]\nmain = true\n'
    )

    math_srcs = [f"math/src/m{k}.c" for k in range(4)]
    core_srcs = [f"core/src/c{k}.c" for k in range(4)]
    app_srcs = ["app/src/main.c", *app_units]
    obj_ext = "obj" if compiler == "msvc" else "o"
    math_objs = [f"m{k}.{obj_ext}" for k in range(4)]
    core_objs = [f"c{k}.{obj_ext}" for k in range(4)]
    app_objs = [f"a{i}.{obj_ext}" for i in range(len(app_srcs))]

    mk = [
        f"{exe}: {' '.join(app_objs)} libcore.a libmath.a",
        f"\t{cc} $^ -o $@",
        f"libmath.a: {' '.join(math_objs)}",
        f"\t{ar_tool} rcs $@ $^",
        f"libcore.a: {' '.join(core_objs)}",
        f"\t{ar_tool} rcs $@ $^",
    ]
    for obj, s in zip(math_objs, math_srcs):
        mk.append(f"{obj}: {s}\n\t{cc} {FLAGS} -MMD -MF $@.d -c $< -o $@")
    for obj, s in zip(core_objs, core_srcs):
        mk.append(f"{obj}: {s}\n\t{cc} {FLAGS} -Imath/src -MMD -MF $@.d -c $< -o $@")
    for obj, s in zip(app_objs, app_srcs):
        mk.append(
            f"{obj}: {s}\n\t{cc} {FLAGS} -Imath/src -Icore/src -MMD -MF $@.d -c $< -o $@"
        )
    mk.append("-include $(wildcard *.d)\n")
    (p / "Makefile").write_text("\n".join(mk))

    if compiler == "msvc":
        math_lib, core_lib = "math.lib", "core.lib"
        nj = [
            "msvc_deps_prefix = Note: including file:",
            "rule cc",
            f"  command = cl /nologo /TC {MSVC_C_FLAGS} $inc /showIncludes /c $in /Fo$out",
            "  deps = msvc",
            "rule ar",
            "  command = lib /nologo /OUT:$out $in",
            "rule link",
            "  command = cl /nologo $in /Fe$out",
            f"build {math_lib}: ar {' '.join(math_objs)}",
            f"build {core_lib}: ar {' '.join(core_objs)}",
            f"build {exe}: link {' '.join(app_objs)} {core_lib} {math_lib}",
        ]
        for obj, s in zip(math_objs, math_srcs):
            nj.append(f"build {obj}: cc {s}\n  inc =")
        for obj, s in zip(core_objs, core_srcs):
            nj.append(f"build {obj}: cc {s}\n  inc = /Imath/src")
        for obj, s in zip(app_objs, app_srcs):
            nj.append(f"build {obj}: cc {s}\n  inc = /Imath/src /Icore/src")
    else:
        nj = [
            "rule cc",
            f"  command = {cc} {FLAGS} $inc -MMD -MF $out.d -c $in -o $out",
            "  depfile = $out.d",
            "  deps = gcc",
            "rule ar",
            f"  command = {ar_tool} rcs $out $in",
            "rule link",
            f"  command = {cc} $in -o $out",
            f"build libmath.a: ar {' '.join(math_objs)}",
            f"build libcore.a: ar {' '.join(core_objs)}",
            f"build {exe}: link {' '.join(app_objs)} libcore.a libmath.a",
        ]
        for obj, s in zip(math_objs, math_srcs):
            nj.append(f"build {obj}: cc {s}\n  inc =")
        for obj, s in zip(core_objs, core_srcs):
            nj.append(f"build {obj}: cc {s}\n  inc = -Imath/src")
        for obj, s in zip(app_objs, app_srcs):
            nj.append(f"build {obj}: cc {s}\n  inc = -Imath/src -Icore/src")
    nj.append(f"default {exe}\n")
    (p / "build.ninja").write_text("\n".join(nj))

    (p / "CMakeLists.txt").write_text(
        "cmake_minimum_required(VERSION 3.15)\n"
        "project(bench LANGUAGES C)\n"
        f"add_library(math STATIC {' '.join(math_srcs)})\n"
        "target_include_directories(math PUBLIC math/src)\n"
        f"add_library(core STATIC {' '.join(core_srcs)})\n"
        "target_include_directories(core PUBLIC core/src)\n"
        "target_link_libraries(core PUBLIC math)\n"
        f"add_executable(bench {' '.join(app_srcs)})\n"
        "target_link_libraries(bench PRIVATE core)\n"
    )

    ms_m = ", ".join(f"'{s}'" for s in math_srcs)
    ms_c = ", ".join(f"'{s}'" for s in core_srcs)
    ms_a = ", ".join(f"'{s}'" for s in app_srcs)
    (p / "meson.build").write_text(
        "project('bench','c',default_options:['buildtype=plain','warning_level=0','b_staticpic=false'])\n"
        f"m=static_library('math',[{ms_m}],c_args:['-O2','-DNDEBUG'])\n"
        f"c=static_library('core',[{ms_c}],c_args:['-O2','-DNDEBUG'],include_directories:include_directories('math/src'),link_with:m)\n"
        f"executable('bench',[{ms_a}],c_args:['-O2','-DNDEBUG'],include_directories:include_directories('math/src','core/src'),link_with:[c,m])\n"
    )


def _materialize_real_c(p, case, cc, cached_upstream, compiler="clang"):
    """Materialize full upstream C CLI projects (Lua, SQLite, zstd) with zero custom wrappers."""
    shutil.copytree(cached_upstream, p / "upstream")
    exe = f"bench{EXE_SUFFIX}"

    if case == "lua":
        excluded = {"luac.c", "onelua.c"}
        all_srcs = [
            f"upstream/src/{f.name}"
            for f in sorted((p / "upstream/src").glob("*.c"))
            if f.name not in excluded
        ]
        inc_dirs = ["upstream/src"]
        roots = ["upstream/src"]
        excludes = ["upstream/src/luac.c", "upstream/src/onelua.c"]
        std = "c11" if compiler == "msvc" else "c99"
        extra_cflags = (
            ["-DLUA_USE_LINUX"]
            if IS_LINUX
            else ["-DLUA_USE_MACOSX"]
            if IS_MACOS
            else []
        )
        ldflags = ["-lm", "-ldl"] if IS_LINUX else (["-lm"] if IS_MACOS else [])
    elif case == "sqlite":
        all_srcs = ["upstream/sqlite3.c", "upstream/shell.c"]
        inc_dirs = ["upstream"]
        roots = ["upstream"]
        excludes = []
        std = "c11"
        extra_cflags = [
            "-DSQLITE_THREADSAFE=0",
            "-DSQLITE_OMIT_LOAD_EXTENSION",
            "-DSQLITE_ENABLE_FTS5",
        ]
        if IS_LINUX:
            extra_cflags.append("-D_POSIX_C_SOURCE=200809L")
        elif IS_MACOS:
            extra_cflags.append("-D_DARWIN_C_SOURCE")
        ldflags = ["-lm"] if (IS_LINUX or IS_MACOS) else []
    else:  # zstd
        roots = [
            "upstream/lib/common",
            "upstream/lib/compress",
            "upstream/lib/decompress",
            "upstream/lib/dictBuilder",
            "upstream/programs",
        ]
        all_srcs = []
        for r in roots:
            for f in sorted((p / r).glob("*.c")):
                all_srcs.append(f"{r}/{f.name}")
        inc_dirs = ["upstream/lib", *roots]
        excludes = []
        std = "c11" if compiler == "msvc" else "c99"
        extra_cflags = [
            "-DZSTD_DISABLE_ASM=1",
            "-DXXH_NAMESPACE=ZSTD_",
            "-DZSTD_LEGACY_SUPPORT=0",
        ]
        ldflags = ["-pthread", "-lm"] if (IS_LINUX or IS_MACOS) else []

    obj_ext = "obj" if compiler == "msvc" else "o"
    objs = [f"o{i}.{obj_ext}" for i in range(len(all_srcs))]
    if compiler == "msvc":
        msvc_defs = [f"/D{d[2:]}" for d in extra_cflags]
        cflags_list = ["/O2", "/DNDEBUG", "/MT", *msvc_defs]
        inc_flags = " ".join(f"/I{d}" for d in inc_dirs)
    else:
        cflags_list = ["-O2", "-DNDEBUG", *extra_cflags]
        inc_flags = " ".join(f"-I{d}" for d in inc_dirs)
    cflags_str = " ".join(cflags_list)
    ldflags_str = " ".join(ldflags)

    roots_toml = ", ".join(f'"{r}"' for r in roots)
    inc_toml = ", ".join(f'"{d}"' for d in inc_dirs)
    excl_toml = ", ".join(f'"{e}"' for e in excludes)
    cflags_toml = ", ".join(f'"{f}"' for f in cflags_list)
    ldflags_toml = ", ".join(f'"{f}"' for f in ldflags)
    (p / "dcr.toml").write_text(
        '[package]\nname = "bench"\nversion = "1.0.0"\ndcr-version = "0.10.2"\n'
        f'[build]\nkind = "bin"\nlanguage = "c"\nstandard = "{std}"\ncompiler = "{cc}"\n'
        f"roots = [{roots_toml}]\ninclude = [{inc_toml}]\nexclude = [{excl_toml}]\n"
        f"cflags = [{cflags_toml}]\nldflags = [{ldflags_toml}]\n"
    )

    mk = [f"{exe}: {' '.join(objs)}", f"\t{cc} $^ {ldflags_str} -o $@"]
    for obj, s in zip(objs, all_srcs):
        mk.append(
            f"{obj}: {s}\n\t{cc} -std={std} {cflags_str} {inc_flags} -MMD -MF $@.d -c $< -o $@"
        )
    mk.append("-include $(wildcard *.d)\n")
    (p / "Makefile").write_text("\n".join(mk))

    if compiler == "msvc":
        nj = [
            "msvc_deps_prefix = Note: including file:",
            "rule cc",
            f"  command = cl /nologo /TC /std:{std} {cflags_str} {inc_flags} /showIncludes /c $in /Fo$out",
            "  deps = msvc",
            "rule link",
            "  command = cl /nologo $in /Fe$out",
            f"build {exe}: link {' '.join(objs)}",
        ]
    else:
        nj = [
            "rule cc",
            f"  command = {cc} -std={std} {cflags_str} {inc_flags} -MMD -MF $out.d -c $in -o $out",
            "  depfile = $out.d",
            "  deps = gcc",
            "rule link",
            f"  command = {cc} $in {ldflags_str} -o $out",
            f"build {exe}: link {' '.join(objs)}",
        ]
    for obj, s in zip(objs, all_srcs):
        nj.append(f"build {obj}: cc {s}")
    nj.append(f"default {exe}\n")
    (p / "build.ninja").write_text("\n".join(nj))

    cmake_defs = "\n".join(
        f"target_compile_definitions(bench PRIVATE {d[2:]})" for d in extra_cflags
    )
    cmake_libs_list = [l[2:] for l in ldflags if l.startswith("-l")]
    cmake_link_opts = [l for l in ldflags if not l.startswith("-l")]
    cmake_libs = (
        f"target_link_libraries(bench PRIVATE {' '.join(cmake_libs_list)})"
        if cmake_libs_list
        else ""
    )
    cmake_lopts = (
        f"target_link_options(bench PRIVATE {' '.join(cmake_link_opts)})"
        if cmake_link_opts
        else ""
    )
    (p / "CMakeLists.txt").write_text(
        "cmake_minimum_required(VERSION 3.15)\n"
        "project(bench LANGUAGES C)\n"
        f"set(CMAKE_C_STANDARD {std[1:]})\n"
        f"add_executable(bench {' '.join(all_srcs)})\n"
        f"target_include_directories(bench PRIVATE {' '.join(inc_dirs)})\n"
        f"{cmake_defs}\n{cmake_libs}\n{cmake_lopts}\n"
    )

    meson_srcs = ", ".join(f"'{s}'" for s in all_srcs)
    meson_args = ", ".join(f"'{f}'" for f in [f"-std={std}", *cflags_list])
    meson_largs = ", ".join(f"'{f}'" for f in ldflags)
    meson_incs = ", ".join(f"'{d}'" for d in inc_dirs)
    (p / "meson.build").write_text(
        "project('bench','c',default_options:['buildtype=plain','warning_level=0','b_staticpic=false'])\n"
        f"executable('bench',[{meson_srcs}],c_args:[{meson_args}],link_args:[{meson_largs}],include_directories:include_directories({meson_incs}))\n"
    )


def _materialize_fmt(p, cxx, cached_upstream, compiler="clang"):
    """Materialize examples/fmt with local cached fmt upstream (no network inside timer)."""
    shutil.copytree(EXAMPLES / "fmt/src", p / "src")
    shutil.copytree(cached_upstream, p / "lib")
    exe = f"bench{EXE_SUFFIX}"

    win_crt_opt = (
        ', CMAKE_MSVC_RUNTIME_LIBRARY = "MultiThreaded"'
        if (IS_WINDOWS or compiler == "msvc")
        else ""
    )
    if compiler == "msvc":
        cxx_cflags = ["/O2", "/DNDEBUG", "/EHsc", "/MT", "/utf-8"]
        cmake_cxx_flags = MSVC_CMAKE_CXX_FLAGS
        fmt_lib = "dep/fmt.lib"
    else:
        cxx_cflags = ["-O2", "-DNDEBUG", *([WIN_CXX_EXTRA] if WIN_CXX_EXTRA else [])]
        cmake_cxx_flags = CXX_FLAGS
        fmt_lib = "dep/fmt.lib" if IS_WINDOWS else "dep/libfmt.a"
    cxx_cflags_toml = ", ".join(f'"{f}"' for f in cxx_cflags)
    cxx_cflags_meson = ", ".join(f"'{f}'" for f in cxx_cflags)
    (p / "dcr.toml").write_text(
        '[package]\nname = "bench"\nversion = "1.0.0"\ndcr-version = "0.10.2"\n'
        f'[build]\nkind = "bin"\nlanguage = "c++"\ncxx_standard = "c++17"\ncompiler = "{cxx}"\n'
        f"cflags = [{cxx_cflags_toml}]\n"
        '[dependencies.fmt]\npath = "lib"\nprovider = "cmake"\ntarget = "fmt::fmt"\n'
        '[dependencies.fmt.cmake]\ngenerator = "Ninja"\n'
        f'options = {{ FMT_TEST = false, FMT_DOC = false, CMAKE_CXX_FLAGS_RELEASE = "{cmake_cxx_flags}"{win_crt_opt} }}\n'
    )

    (p / "Makefile").write_text(
        f"{exe}: a0.o {fmt_lib}\n"
        f"\t{cxx} $^ -o $@\n"
        f"a0.o: src/main.cpp\n"
        f"\t{cxx} -std=c++17 {CXX_FLAGS} -Ilib/include -MMD -MF $@.d -c $< -o $@\n"
        "-include $(wildcard *.d)\n"
    )
    if compiler == "msvc":
        (p / "build.ninja").write_text(
            "msvc_deps_prefix = Note: including file:\n"
            "rule cc\n"
            f"  command = cl /nologo /TP /std:c++17 {MSVC_CXX_FLAGS} /Ilib/include /showIncludes /c $in /Fo$out\n"
            "  deps = msvc\n"
            "rule link\n"
            "  command = cl /nologo $in /Fe$out\n"
            f"build {exe}: link a0.obj {fmt_lib}\n"
            "build a0.obj: cc src/main.cpp\n"
            f"default {exe}\n"
        )
    else:
        (p / "build.ninja").write_text(
            "rule cc\n"
            f"  command = {cxx} -std=c++17 {CXX_FLAGS} -Ilib/include -MMD -MF $out.d -c $in -o $out\n"
            "  depfile = $out.d\n"
            "  deps = gcc\n"
            "rule link\n"
            f"  command = {cxx} $in -o $out\n"
            f"build {exe}: link a0.o {fmt_lib}\n"
            "build a0.o: cc src/main.cpp\n"
            f"default {exe}\n"
        )
    (p / "CMakeLists.txt").write_text(
        "cmake_minimum_required(VERSION 3.15)\n"
        "project(bench LANGUAGES CXX)\n"
        "set(CMAKE_CXX_STANDARD 17)\n"
        "set(FMT_TEST OFF CACHE BOOL \"\" FORCE)\n"
        "set(FMT_DOC OFF CACHE BOOL \"\" FORCE)\n"
        "add_subdirectory(lib)\n"
        "add_executable(bench src/main.cpp)\n"
        "target_link_libraries(bench PRIVATE fmt::fmt)\n"
    )
    (p / "meson.build").write_text(
        "project('bench','cpp',default_options:['buildtype=plain','warning_level=0','cpp_std=c++17','b_staticpic=false'])\n"
        f"executable('bench',['src/main.cpp'],cpp_args:[{cxx_cflags_meson}],include_directories:include_directories('lib/include'),link_args:[meson.current_source_dir() / '{fmt_lib}'],link_depends:files('{fmt_lib}'))\n"
    )


def materialize(p, case, env, compiler="clang", real_sources=None):
    """Populate an empty project, compiling only prebuilt inputs outside the timer."""
    cc, cxx = COMPILERS[compiler]
    p.mkdir(parents=True, exist_ok=True)
    if any(p.iterdir()):
        raise ValueError(f"Destination is not empty: {p}")
    if case == "scale":
        _materialize_scale(p, cc, compiler=compiler)
        return
    if case == "workspace":
        _materialize_workspace(p, cc, compiler=compiler)
        return
    if case in REAL_CASES:
        cached = (real_sources or {}).get(case)
        if cached is None:
            from fetch_real import ensure_source

            cached = ensure_source(case)
        if case == "fmt":
            _materialize_fmt(p, cxx, cached, compiler=compiler)
        else:
            _materialize_real_c(p, case, cc, cached, compiler=compiler)
        return

    shutil.copytree(PROJECTS / case, p, dirs_exist_ok=True)
    if case != "tiny":
        shutil.copytree(
            PROJECTS / "common" / ("cpp" if case == "cpp" else "c"),
            p / "src",
            dirs_exist_ok=True,
        )
    if case in LIBRARIES:
        shutil.copytree(PROJECTS / "common/lib", p / "lib/src")
    _rewrite_compilers(p, cc, cxx, compiler=compiler)
    if case in ("static", "shared"):
        objects = []
        ar_tool = find_archiver(compiler)
        for f in sorted((p / "lib/src").glob("*.c")):
            obj = f"lib/{f.stem}.o"
            cmd = [cc, *FLAGS.split()]
            if not IS_WINDOWS:
                cmd.append("-fPIC")
            cmd.extend(["-c", str(f.relative_to(p)), "-o", obj])
            run(cmd, p, env)
            objects.append(obj)
        if case == "static":
            cmd = [ar_tool, "rcs", "lib/libcore.a"]
        else:
            cmd = [cc, SHARED_FLAG, "-o", f"lib/libcore.{SHARED_EXT}"]
            if IS_MACOS:
                cmd.extend(["-install_name", str((p / "lib/libcore.dylib").resolve())])
        run(cmd + objects, p, env)


def commands(case, tool, binary, jobs, compiler="clang"):
    cc, cxx = COMPILERS[compiler]
    j = f"-j{jobs}"
    setup, pre = [], []
    win_crt = (
        ["-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded"]
        if (IS_WINDOWS or compiler == "msvc")
        else []
    )
    cmake_c_flags = MSVC_CMAKE_C_FLAGS if compiler == "msvc" else FLAGS
    cmake_cxx_flags = MSVC_CMAKE_CXX_FLAGS if compiler == "msvc" else CXX_FLAGS
    if case in CMAKE_PROVIDER_CASES and tool not in ("dcr", "cmake"):
        if case == "fmt":
            setup.append(
                [
                    "cmake",
                    "-S",
                    "lib",
                    "-B",
                    "dep",
                    "-G",
                    "Ninja",
                    "-DCMAKE_BUILD_TYPE=Release",
                    f"-DCMAKE_CXX_COMPILER={cxx}",
                    "-DCMAKE_CXX_FLAGS_RELEASE=" + cmake_cxx_flags,
                    "-DFMT_TEST=OFF",
                    "-DFMT_DOC=OFF",
                    *win_crt,
                ]
            )
        else:
            setup.append(
                [
                    "cmake",
                    "-S",
                    "lib",
                    "-B",
                    "dep",
                    "-G",
                    "Ninja",
                    "-DCMAKE_BUILD_TYPE=Release",
                    f"-DCMAKE_C_COMPILER={cc}",
                    "-DCMAKE_C_FLAGS_RELEASE=" + cmake_c_flags,
                    *win_crt,
                ]
            )
        pre = [["ninja", "-C", "dep", j]]
    if tool == "cmake":
        lang = "CXX" if case in ("cpp", "fmt") else "C"
        comp = cxx if lang == "CXX" else cc
        lang_flags = cmake_cxx_flags if lang == "CXX" else cmake_c_flags
        setup.append(
            [
                "cmake",
                "-S",
                ".",
                "-B",
                "out",
                "-G",
                "Ninja",
                "-DCMAKE_BUILD_TYPE=Release",
                f"-DCMAKE_{lang}_COMPILER={comp}",
                f"-DCMAKE_{lang}_FLAGS_RELEASE=" + lang_flags,
                *win_crt,
            ]
        )
    if tool == "meson":
        setup += pre + [["meson", "setup", "out"]]
    else:
        setup += pre
    cmd = {
        "make": ["make", j],
        "ninja": ["ninja", j],
        "dcr": [str(binary), "build", "--release"],
    }.get(tool, ["ninja", "-C", "out", j])
    return setup + [cmd], pre + [cmd]


def change(path, old, new):
    text = path.read_text(encoding="utf-8")
    if text.count(old) != 1:
        raise ValueError(f"Expected one {old!r} in {path}")
    path.write_text(text.replace(old, new), encoding="utf-8")


def _expected_initial(case):
    if case == "lua":
        return "210"
    if case == "sqlite":
        return "150"
    if case == "zstd":
        return "dcr-zstd-ok"
    if case == "fmt":
        return "211"
    if case == "workspace":
        n = 8
        return str(1 + 11 * n + n * (n - 1) // 2 + 52)
    n = (
        0
        if case == "tiny"
        else SCALE_UNITS
        if case == "scale"
        else 6
        if case == "cpp"
        else 12
    )
    extra = 42 if case in LIBRARIES else 23 if case == "pkg" else 0
    return str(1 + 11 * n + n * (n - 1) // 2 + extra)


def _verify_exe(exe, case, p, run_env):
    if case == "lua":
        return run(
            [str(exe), "-e", "local s=0; for i=1,20 do s=s+i end; print(s)"],
            p,
            run_env,
        )
    if case == "sqlite":
        return run([str(exe), ":memory:", "SELECT 10+20+30+40+50;"], p, run_env)
    if case == "zstd":
        payload = b"dcr-zstd-ok"
        comp = subprocess.run(
            [str(exe), "-c", "-q"],
            input=payload,
            cwd=p,
            env=run_env,
            capture_output=True,
            check=False,
        )
        if comp.returncode != 0:
            raise RuntimeError(f"zstd compress failed: {comp.stderr.decode(errors='replace')}")
        decomp = subprocess.run(
            [str(exe), "-dc", "-q"],
            input=comp.stdout,
            cwd=p,
            env=run_env,
            capture_output=True,
            check=False,
        )
        if decomp.returncode != 0:
            raise RuntimeError(f"zstd decompress failed: {decomp.stderr.decode(errors='replace')}")
        return decomp.stdout.decode("utf-8", errors="replace").strip()
    return run([str(exe)], p, run_env)


_ZSTD_WORKLOAD = bytes(
    ((i * 31 + (i >> 4)) & 0xFF) if (i & 7) == 0 else ord("DCR-ZSTD-BENCH-0123456789abcdef\n"[i & 31])
    for i in range(512 * 1024)
)


def _bench_runtime(exe, case, p, run_env):
    """Measure compiled binary runtime (ms) outside the build timer."""
    if case == "lua":
        script = "local s=0; for i=1,200000 do s=(s+i*3)%1000000007 end; print(s)"
        start = time.perf_counter_ns()
        out = run([str(exe), "-e", script], p, run_env)
        elapsed_ms = (time.perf_counter_ns() - start) / 1e6
        if out != "299580":
            raise RuntimeError(f"lua runtime workload mismatch: got {out!r}")
        return elapsed_ms
    if case == "sqlite":
        sql = (
            "WITH RECURSIVE cnt(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM cnt WHERE x<50000) "
            "SELECT sum(x) FROM cnt;"
        )
        start = time.perf_counter_ns()
        out = run([str(exe), ":memory:", sql], p, run_env)
        elapsed_ms = (time.perf_counter_ns() - start) / 1e6
        if out != "1250025000":
            raise RuntimeError(f"sqlite runtime workload mismatch: got {out!r}")
        return elapsed_ms
    if case == "zstd":
        start = time.perf_counter_ns()
        comp = subprocess.run(
            [str(exe), "-c", "-q"],
            input=_ZSTD_WORKLOAD,
            cwd=p,
            env=run_env,
            capture_output=True,
            check=False,
        )
        if comp.returncode != 0:
            raise RuntimeError(
                f"zstd runtime compress failed: {comp.stderr.decode(errors='replace')}"
            )
        decomp = subprocess.run(
            [str(exe), "-dc", "-q"],
            input=comp.stdout,
            cwd=p,
            env=run_env,
            capture_output=True,
            check=False,
        )
        elapsed_ms = (time.perf_counter_ns() - start) / 1e6
        if decomp.returncode != 0 or decomp.stdout != _ZSTD_WORKLOAD:
            raise RuntimeError("zstd runtime workload verification failed")
        return elapsed_ms
    start = time.perf_counter_ns()
    run([str(exe)], p, run_env)
    return (time.perf_counter_ns() - start) / 1e6


def _run_env_with_lib(p, env):
    run_env = dict(env)
    lib_dir = str(p / "lib")
    if IS_WINDOWS:
        run_env["PATH"] = lib_dir + os.pathsep + run_env.get("PATH", "")
    elif IS_MACOS:
        run_env["DYLD_LIBRARY_PATH"] = lib_dir
    else:
        run_env["LD_LIBRARY_PATH"] = lib_dir
    return run_env


def _find_built_exe(p):
    target_name = f"bench{EXE_SUFFIX}"
    candidates = [
        x
        for x in p.rglob(target_name)
        if x.is_file() and (IS_WINDOWS or os.access(x, os.X_OK))
    ]
    if len(candidates) != 1:
        raise RuntimeError(
            f"Expected one built {target_name} under {p}, found {candidates}"
        )
    return candidates[0]


def measure(
    p,
    case,
    steps,
    tool,
    binary,
    jobs,
    env,
    steady=False,
    compiler="clang",
    real_sources=None,
    make_one_sec_mtime=False,
):
    materialize(p, case, env, compiler=compiler, real_sources=real_sources)
    clean, repeat = commands(case, tool, binary, jobs, compiler=compiler)
    n = (
        0
        if case in ("tiny", "lua", "sqlite", "zstd", "fmt")
        else SCALE_UNITS
        if case == "scale"
        else 6
        if case == "cpp"
        else 8
        if case == "workspace"
        else 12
    )
    expected = _expected_initial(case)
    exe = None
    run_env = _run_env_with_lib(p, env)
    for step in STEPS:
        if step != "clean" and step not in steps:
            continue
        prev_exe_mtime = exe.stat().st_mtime_ns if (exe and exe.exists()) else None
        if (
            make_one_sec_mtime
            and prev_exe_mtime is not None
            and step in ("source", "header", "library", "dep_header")
        ):
            prev_sec = prev_exe_mtime // 1_000_000_000
            while int(time.time()) <= prev_sec:
                time.sleep(0.05)
        expect_relink = False
        if step == "source":
            if case == "lua":
                with (p / "upstream/src/lua.c").open("a", encoding="utf-8") as f:
                    f.write("\n/* dcr-bench-source-edit */\n")
                expect_relink = True
            elif case == "sqlite":
                with (p / "upstream/shell.c").open("a", encoding="utf-8") as f:
                    f.write("\n/* dcr-bench-source-edit */\n")
                expect_relink = True
            elif case == "zstd":
                with (p / "upstream/programs/zstdcli.c").open("a", encoding="utf-8") as f:
                    f.write("\n/* dcr-bench-source-edit */\n")
                expect_relink = True
            else:
                main_path = (
                    p / "app/src/main.c"
                    if case == "workspace"
                    else p / "src" / ("main.cpp" if case in ("cpp", "fmt") else "main.c")
                )
                change(main_path, "OFFSET+0", "OFFSET+5")
                expected = str(int(expected) + 5)
        elif step == "header":
            if case == "lua":
                with (p / "upstream/src/lua.h").open("a", encoding="utf-8") as f:
                    f.write("\n/* dcr-bench-header-edit */\n")
                expect_relink = True
            elif case == "sqlite":
                with (p / "upstream/sqlite3.h").open("a", encoding="utf-8") as f:
                    f.write("\n/* dcr-bench-header-edit */\n")
                expect_relink = True
            elif case == "zstd":
                with (p / "upstream/lib/zstd.h").open("a", encoding="utf-8") as f:
                    f.write("\n/* dcr-bench-header-edit */\n")
                expect_relink = True
            else:
                hdr = p / "app/src/common.h" if case == "workspace" else p / "src/common.h"
                change(hdr, "OFFSET 1", "OFFSET 2")
                expected = str(int(expected) + n + 1)
        elif step == "library":
            lib_src = p / "math/src/m0.c" if case == "workspace" else p / "lib/src/b0.c"
            change(lib_src, "return 36", "return 37")
            expected = str(int(expected) + 1)
        elif step == "dep_header":
            dep_hdr = (
                p / "math/src/math_api.h"
                if case == "workspace"
                else p / "lib/src/api.h"
            )
            change(dep_hdr, "API_BONUS 0", "API_BONUS 7")
            expected = str(int(expected) + 7)
        elif step == "rebuild":
            assert exe is not None
            exe.unlink()
            for f in p.rglob("*"):
                if (
                    f.is_file()
                    and f.suffix in (".o", ".obj", ".a", ".lib")
                    and f.parent != p / "lib"
                ):
                    f.unlink()
        cmds = clean if step == "clean" else repeat
        start = time.perf_counter_ns()
        for cmd in cmds:
            run(cmd, p, env)
        duration = (time.perf_counter_ns() - start) / 1e6
        if step == "clean":
            exe = _find_built_exe(p)
        if expect_relink and prev_exe_mtime is not None:
            if exe.stat().st_mtime_ns <= prev_exe_mtime:
                raise RuntimeError(
                    f"{case}:{step} {tool}: executable was not rebuilt after edit"
                )
        actual = _verify_exe(exe, case, p, run_env)
        if actual != expected:
            raise RuntimeError(
                f"{case}:{step} {tool}: expected {expected}, got {actual}"
            )
        bin_bytes, run_ms = "", ""
        if step == "clean":
            bin_bytes = exe.stat().st_size
            run_ms = round(_bench_runtime(exe, case, p, run_env), 4)
        if step in steps:
            yield step, round(duration, 4), actual, bin_bytes, run_ms
        if steady and step == "noop" and tool == "dcr":
            for extra in ("noop2", "noop3"):
                start = time.perf_counter_ns()
                for cmd in repeat:
                    run(cmd, p, env)
                elapsed = (time.perf_counter_ns() - start) / 1e6
                value = _verify_exe(exe, case, p, run_env)
                if value != actual:
                    raise RuntimeError(f"Unexpected output for {case}:{extra}")
                yield extra, round(elapsed, 4), value, "", ""


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def execute(args, out):
    tests = select(args)
    cases = list(dict.fromkeys(c for c, _ in tests))
    systems = args.systems if args.mode == "systems" else ["dcr"]
    specs = args.dcr or (
        ["release", "fast", "o3"] if args.mode == "builds" else ["release"]
    )
    matrix = matrix_builds(args.matrix) if args.matrix else {}
    if matrix:
        if args.dcr or args.mode != "builds":
            raise ValueError("--matrix requires --mode builds and replaces --dcr")
        specs = [
            f"{name}=target/bench-matrix/{name}/release/dcr{EXE_SUFFIX}"
            for name in matrix
        ]
    if args.build and not matrix and any("=" in spec for spec in specs):
        raise ValueError(
            "Use preset names with --build. Custom paths must already exist."
        )
    if args.dcr and "dcr" not in systems:
        raise ValueError("--dcr needs dcr in --systems")
    builds = variants(specs) if "dcr" in systems else {}
    if args.mode == "builds" and len(builds) < 2:
        raise ValueError("Select at least two binaries for --mode builds")
    if args.build:
        for name in builds:
            build_preset(name, matrix.get(name))
    tools = list(builds) + [t for t in systems if t != "dcr"]
    if len(set(tools)) != len(tools):
        raise ValueError("Duplicate systems")
    env = environment(args.jobs, compiler=args.compiler)
    cc, cxx = COMPILERS[args.compiler]
    for name, path in builds.items():
        full = ROOT / path
        if not full.is_file() or (not IS_WINDOWS and not os.access(full, os.X_OK)):
            raise ValueError(
                f"Missing {path}. Build it first or use --build with presets."
            )
    available = available_cpus()
    if args.jobs > len(available):
        raise ValueError(f"Only {len(available)} CPUs available")
    if hasattr(os, "sched_setaffinity"):
        os.sched_setaffinity(0, available[: args.jobs])

    real_sources = {}
    selected_real = [c for c in cases if c in REAL_CASES]
    if selected_real:
        from fetch_real import ensure_source

        for rc in selected_real:
            print(f"Fetching/verifying real project source: {rc}", flush=True)
            real_sources[rc] = ensure_source(rc)

    needs = {cc}
    if {"cpp", "fmt"}.intersection(cases):
        needs.add(cxx)
    if "pkg" in cases:
        needs.add("pkg-config")
    if {"static", "native", "cmake", "workspace"}.intersection(cases):
        needs.add(find_archiver(args.compiler))
    needs.update(set(systems) - {"dcr"})
    if CMAKE_PROVIDER_CASES.intersection(cases):
        needs.add("cmake")
    if {"meson", "cmake"}.intersection(needs) or CMAKE_PROVIDER_CASES.intersection(cases):
        needs.add("ninja")
    versions = {t: tool_version(t, env) for t in sorted(needs)}
    if "pkg" in cases:
        versions["zlib"] = run(["pkg-config", "--modversion", "zlib"], ROOT, env)
    binaries = {
        name: {
            "path": str(path),
            "version": run([str(ROOT / path), "--version"], ROOT, env),
            "sha256": sha(ROOT / path),
            "bytes": (ROOT / path).stat().st_size,
        }
        for name, path in builds.items()
    }
    for name, details in binaries.items():
        if not details["version"].startswith("dcr "):
            raise ValueError(f"{name} is not a DCR binary")
    info = {
        "mode": args.mode,
        "suite": args.suite,
        "compiler": args.compiler,
        "cc": cc,
        "cxx": cxx,
        "date": datetime.now(UTC).isoformat(),
        "platform": platform.system() + " " + platform.machine(),
        "cpu": detect_cpu_name(),
        "cpus": available[: args.jobs],
        "flags": MSVC_C_FLAGS if args.compiler == "msvc" else FLAGS,
        "tools": tools,
        "versions": versions,
        "builds": binaries,
        "tests": tests,
        "cargo_overrides": matrix if args.build else {},
        "rounds": args.rounds,
        "seed": args.seed,
        "steady": args.steady,
        "complete": False,
    }
    out.mkdir(parents=True, exist_ok=False)

    def save():
        (out / "environment.json").write_text(
            json.dumps(info, indent=2) + "\n", encoding="utf-8"
        )

    save()
    rng = random.Random(args.seed)
    with (out / "raw.csv").open("w", encoding="utf-8", newline="") as stream:
        writer = csv.writer(stream, lineterminator="\n")
        writer.writerow(
            ["round", "case", "tool", "step", "ms", "output", "binary_bytes", "run_ms"]
        )
        for r in range(1, args.rounds + 1):
            pairs = [(c, t) for c in cases for t in tools]
            rng.shuffle(pairs)
            for c, t in pairs:
                print(f"[{r}/{args.rounds}] {c} · {t} ({args.compiler})", flush=True)
                steps = [s for case, s in tests if case == c]
                with tempfile.TemporaryDirectory(prefix="dcr-bench-") as tmp:
                    binary = ROOT / builds[t] if t in builds else None
                    for row in measure(
                        Path(tmp),
                        c,
                        steps,
                        "dcr" if binary else t,
                        binary,
                        args.jobs,
                        env,
                        args.steady,
                        compiler=args.compiler,
                        real_sources=real_sources,
                        make_one_sec_mtime=(
                            not binary
                            and t == "make"
                            and "3.81" in versions.get("make", "")
                        ),
                    ):
                        writer.writerow([r, c, t, *row])
                    stream.flush()
    for name, path in builds.items():
        if sha(ROOT / path) != binaries[name]["sha256"]:
            raise RuntimeError(f"{name} changed during measurement")
    info["complete"] = True
    save()


def main():
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=["systems", "builds"], default="systems")
    parser.add_argument(
        "--suite",
        choices=["synthetic", "real", "all"],
        default="synthetic",
        help="Benchmark suite: synthetic (offline, default), real (Lua/SQLite/fmt), or all",
    )
    parser.add_argument(
        "--compiler",
        choices=tuple(COMPILERS),
        default="clang",
        help="C/C++ compiler toolchain (default: clang, DCR's primary compiler)",
    )
    parser.add_argument("--systems", nargs="+", choices=TOOLS, default=TOOLS)
    parser.add_argument("--cases", nargs="+", choices=CASES, default=None)
    parser.add_argument("--steps", nargs="+", choices=STEPS, default=STEPS)
    parser.add_argument(
        "--tests", nargs="+", choices=[f"{c}:{s}" for c, s in ALL], metavar="CASE:STEP"
    )
    parser.add_argument(
        "--matrix",
        type=Path,
        help="Cargo profile variants in TOML. Use with --mode builds and optionally --build.",
    )
    parser.add_argument("--dcr", nargs="+", metavar="PRESET_OR_NAME=target/path")
    parser.add_argument(
        "--build",
        action="store_true",
        help="Build selected Cargo presets before timing",
    )
    parser.add_argument(
        "--steady", action="store_true", help="Measure two extra DCR no-op builds"
    )
    parser.add_argument("--list", action="store_true")
    parser.add_argument(
        "--export", type=Path, help="Materialize selected projects without timing"
    )
    parser.add_argument(
        "--compare",
        nargs=2,
        type=Path,
        metavar=("BASELINE", "CANDIDATE"),
        help="Compare two completed benchmark directories and render delta reports",
    )
    parser.add_argument(
        "--compare-tool",
        help="Tool/build name to compare in --compare mode (default: first DCR build in each run)",
    )
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--seed", type=int, default=12345)
    parser.add_argument("--jobs", type=int, default=min(4, len(available_cpus())))
    parser.add_argument("--out", type=Path)
    parser.add_argument(
        "--report", type=Path, help="Render a completed run without executing builds"
    )
    parser.add_argument(
        "--formats",
        nargs="+",
        choices=["csv", "html", "md", "pdf"],
        default=["csv", "html", "md", "pdf"],
    )
    args = parser.parse_args()
    if args.compare:
        out = (
            args.out
            or ROOT
            / "target/benchmarks"
            / ("compare-" + datetime.now().strftime("%Y%m%d-%H%M%S-%f"))
        ).resolve()
        out.mkdir(parents=True, exist_ok=True)
        print(out, flush=True)
        from report import render_compare

        render_compare(
            args.compare[0].resolve(),
            args.compare[1].resolve(),
            out,
            args.formats,
            tool=args.compare_tool,
        )
        return
    if args.mode == "builds" and args.systems != TOOLS:
        parser.error("--systems applies to --mode systems only")
    if args.list:
        for c, s in select(args):
            print(f"{c}:{s}")
        return
    if args.jobs < 1 or args.rounds < 1:
        parser.error("--rounds and --jobs must be positive")
    if args.export:
        for case in dict.fromkeys(c for c, _ in select(args)):
            materialize(
                args.export.resolve() / case,
                case,
                environment(args.jobs, compiler=args.compiler),
                compiler=args.compiler,
            )
        return
    out = (
        args.report
        or args.out
        or ROOT / "target/benchmarks" / datetime.now().strftime("%Y%m%d-%H%M%S-%f")
    ).resolve()
    print(out, flush=True)
    if not args.report:
        execute(args, out)
    from report import render

    render(out, args.formats)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, RuntimeError, subprocess.CalledProcessError) as e:
        sys.exit(f"Benchmark failed: {e}")
