#!/usr/bin/env python3
"""Run real build commands on disposable copies of the checked-in projects."""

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
CASES = ("tiny", "c", "cpp", "native", "cmake", "pkg", "static", "shared")
STEPS = ("clean", "noop", "source", "header", "library", "rebuild")
TOOLS = ("dcr", "make", "ninja", "cmake", "meson")
PRESETS = {
    "release": "target/release/dcr",
    "fast": "target/fast/dcr",
    "o3": "target/bench-o3/release/dcr",
    "dev": "target/debug/dcr",
}
FLAGS = "-O2 -DNDEBUG"
LIBRARIES = {"native", "cmake", "static", "shared"}
ALL = [
    (c, s) for c in CASES for s in STEPS if s != "library" or c in ("native", "cmake")
]


def select(args):
    chosen = set(args.tests or [f"{c}:{s}" for c, s in ALL])
    result = [
        (c, s)
        for c, s in ALL
        if c in args.cases and s in args.steps and f"{c}:{s}" in chosen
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
    matrix = tomllib.loads(path.read_text())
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


def environment(jobs):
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
        CC="gcc",
        CXX="g++",
        CMAKE_BUILD_PARALLEL_LEVEL=str(jobs),
        CCACHE_DISABLE="1",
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


def materialize(p, case, env):
    """Populate an empty project, compiling only prebuilt inputs outside the timer."""
    p.mkdir(parents=True, exist_ok=True)
    if any(p.iterdir()):
        raise ValueError(f"Destination is not empty: {p}")
    shutil.copytree(PROJECTS / case, p, dirs_exist_ok=True)
    if case != "tiny":
        shutil.copytree(
            PROJECTS / "common" / ("cpp" if case == "cpp" else "c"),
            p / "src",
            dirs_exist_ok=True,
        )
    if case in LIBRARIES:
        shutil.copytree(PROJECTS / "common/lib", p / "lib/src")
    if case in ("static", "shared"):
        objects = []
        for f in sorted((p / "lib/src").glob("*.c")):
            obj = f"lib/{f.stem}.o"
            run(
                [
                    "gcc",
                    *FLAGS.split(),
                    "-fPIC",
                    "-c",
                    str(f.relative_to(p)),
                    "-o",
                    obj,
                ],
                p,
                env,
            )
            objects.append(obj)
        cmd = (
            ["ar", "rcs", "lib/libcore.a"]
            if case == "static"
            else ["gcc", "-shared", "-o", "lib/libcore.so"]
        )
        run(cmd + objects, p, env)


def commands(case, tool, binary, jobs):
    j = f"-j{jobs}"
    setup, pre = [], []
    if case == "cmake" and tool not in ("dcr", "cmake"):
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
                "-DCMAKE_C_FLAGS_RELEASE=" + FLAGS,
            ]
        )
        pre = [["ninja", "-C", "dep", j]]
    if tool == "cmake":
        lang = "CXX" if case == "cpp" else "C"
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
                f"-DCMAKE_{lang}_FLAGS_RELEASE=" + FLAGS,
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
    text = path.read_text()
    if text.count(old) != 1:
        raise ValueError(f"Expected one {old!r} in {path}")
    path.write_text(text.replace(old, new))


def measure(p, case, steps, tool, binary, jobs, env, steady=False):
    materialize(p, case, env)
    clean, repeat = commands(case, tool, binary, jobs)
    n = 0 if case == "tiny" else 6 if case == "cpp" else 12
    expected = (
        1
        + 11 * n
        + n * (n - 1) // 2
        + (42 if case in LIBRARIES else 23 if case == "pkg" else 0)
    )
    exe = None
    for step in STEPS:
        if step != "clean" and step not in steps:
            continue
        if step == "source":
            change(
                p / "src" / ("main.cpp" if case == "cpp" else "main.c"),
                "OFFSET+0",
                "OFFSET+5",
            )
            expected += 5
        elif step == "header":
            change(p / "src/common.h", "OFFSET 1", "OFFSET 2")
            expected += n + 1
        elif step == "library":
            change(p / "lib/src/b0.c", "return 36", "return 37")
            expected += 1
        elif step == "rebuild":
            assert exe is not None
            exe.unlink()
            for f in p.rglob("*"):
                if f.is_file() and f.suffix in (".o", ".a") and f.parent != p / "lib":
                    f.unlink()
        cmds = clean if step == "clean" else repeat
        start = time.perf_counter_ns()
        for cmd in cmds:
            run(cmd, p, env)
        duration = (time.perf_counter_ns() - start) / 1e6
        if step == "clean":
            (exe,) = [x for x in p.rglob("bench") if x.is_file()]
        actual = run([str(exe)], p, {**env, "LD_LIBRARY_PATH": str(p / "lib")})
        if actual != str(expected):
            raise RuntimeError(
                f"{case}:{step} {tool}: expected {expected}, got {actual}"
            )
        if step in steps:
            yield step, round(duration, 4), actual
        if steady and step == "noop" and tool == "dcr":
            for extra in ("noop2", "noop3"):
                start = time.perf_counter_ns()
                for cmd in repeat:
                    run(cmd, p, env)
                elapsed = (time.perf_counter_ns() - start) / 1e6
                value = run([str(exe)], p, {**env, "LD_LIBRARY_PATH": str(p / "lib")})
                if value != actual:
                    raise RuntimeError(f"Unexpected output for {case}:{extra}")
                yield extra, round(elapsed, 4), value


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
        specs = [f"{name}=target/bench-matrix/{name}/release/dcr" for name in matrix]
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
    env = environment(args.jobs)
    for name, path in builds.items():
        if not (ROOT / path).is_file() or not os.access(ROOT / path, os.X_OK):
            raise ValueError(
                f"Missing {path}. Build it first or use --build with presets."
            )
    available = sorted(os.sched_getaffinity(0))
    if args.jobs > len(available):
        raise ValueError(f"Only {len(available)} CPUs available")
    os.sched_setaffinity(0, available[: args.jobs])
    needs = {"gcc"}
    if "cpp" in cases:
        needs.add("g++")
    if "pkg" in cases:
        needs.add("pkg-config")
    if {"static", "native", "cmake"}.intersection(cases):
        needs.add("ar")
    needs.update(set(systems) - {"dcr"})
    if "cmake" in cases:
        needs.add("cmake")
    if {"meson", "cmake"}.intersection(needs):
        needs.add("ninja")
    versions = {
        t: run([t, "--version"], ROOT, env).splitlines()[0] for t in sorted(needs)
    }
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
    cpu = next(
        (
            x.split(":", 1)[1].strip()
            for x in Path("/proc/cpuinfo").read_text().splitlines()
            if x.startswith("model name")
        ),
        platform.machine(),
    )
    info = {
        "mode": args.mode,
        "date": datetime.now(UTC).isoformat(),
        "platform": platform.system() + " " + platform.machine(),
        "cpu": cpu,
        "cpus": available[: args.jobs],
        "flags": FLAGS,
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
        (out / "environment.json").write_text(json.dumps(info, indent=2) + "\n")

    save()
    rng = random.Random(args.seed)
    with (out / "raw.csv").open("w") as stream:
        writer = csv.writer(stream, lineterminator="\n")
        writer.writerow(["round", "case", "tool", "step", "ms", "output"])
        for r in range(1, args.rounds + 1):
            pairs = [(c, t) for c in cases for t in tools]
            rng.shuffle(pairs)
            for c, t in pairs:
                print(f"[{r}/{args.rounds}] {c} · {t}", flush=True)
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
                    ):
                        writer.writerow([r, c, t, *row])
                    stream.flush()
    for name, path in builds.items():
        if sha(ROOT / path) != binaries[name]["sha256"]:
            raise RuntimeError(f"{name} changed during measurement")
    info["complete"] = True
    save()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=["systems", "builds"], default="systems")
    parser.add_argument("--systems", nargs="+", choices=TOOLS, default=TOOLS)
    parser.add_argument("--cases", nargs="+", choices=CASES, default=CASES)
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
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--seed", type=int, default=12345)
    parser.add_argument(
        "--jobs", type=int, default=min(4, len(os.sched_getaffinity(0)))
    )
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
            materialize(args.export.resolve() / case, case, environment(args.jobs))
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
