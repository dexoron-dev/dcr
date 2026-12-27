"""Small runner and report tests. No compiler or installed DCR required."""

import argparse
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import bench
import report


class BenchmarkTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_selection(self):
        # 10 synthetic cases (56) + 4 real cases * 5 steps (20) = 76 scenarios
        self.assertEqual(len(bench.ALL), 76)
        args = argparse.Namespace(
            suite="synthetic",
            tests=["cmake:noop", "c:source", "cmake:dep_header"],
            cases=["cmake"],
            steps=["noop", "dep_header"],
        )
        self.assertEqual(
            bench.select(args), [("cmake", "noop"), ("cmake", "dep_header")]
        )
        real_args = argparse.Namespace(
            suite="real",
            tests=None,
            cases=None,
            steps=bench.STEPS,
        )
        self.assertEqual(len(bench.select(real_args)), 20)
        args.steps = ["library"]
        with self.assertRaises(ValueError):
            bench.select(args)

    def test_paths_stay_under_target(self):
        paths = bench.variants(["release", "mine=target/foo/release/dcr"], self.root)
        self.assertEqual(paths["release"], Path("target/release/dcr"))
        (self.root / "target").mkdir()
        (self.root / "target/outside").symlink_to(self.root)
        for value in [
            "x=/bin/dcr",
            "x=target/../dcr",
            "x=target/outside/dcr",
            "x=bin/dcr",
            "make=target/dcr",
        ]:
            with self.subTest(value=value), self.assertRaises(ValueError):
                bench.variants([value], self.root)

    def test_cargo_matrix(self):
        matrix = bench.matrix_builds(bench.HERE / "matrix.toml")
        with patch("bench.subprocess.run") as run:
            bench.build_preset("speed", matrix["speed"])
            self.assertIn("target/bench-matrix/speed", run.call_args.args[0])
            self.assertEqual(
                run.call_args.kwargs["env"]["CARGO_PROFILE_RELEASE_OPT_LEVEL"], "3"
            )
            self.assertEqual(
                run.call_args.kwargs["env"]["CARGO_PROFILE_RELEASE_CODEGEN_UNITS"], "1"
            )
        for text in [
            "[bad]\\nopt-level=5",
            '[bad]\\nlto="unknown"',
            '[bad]\\ncommand="test"',
            '["../bad"]\\nlto=true',
        ]:
            p = self.root / "invalid.toml"
            p.write_text(text.replace("\\n", "\n"))
            with self.assertRaises(ValueError):
                bench.matrix_builds(p)

    def test_exports_are_isolated_and_clang_default(self):
        bench.materialize(
            self.root, "cmake", bench.environment(1, "clang"), compiler="clang"
        )
        self.assertTrue((self.root / "lib/src/b0.c").is_file())
        self.assertTrue((self.root / "src/u11.c").is_file())
        self.assertIn('compiler = "clang"', (self.root / "dcr.toml").read_text())
        self.assertIn("clang ", (self.root / "Makefile").read_text())
        ninja_text = (self.root / "build.ninja").read_text()
        self.assertIn("clang ", ninja_text)
        self.assertIn("deps = gcc", ninja_text)
        bench.change(self.root / "src/common.h", "OFFSET 1", "OFFSET 2")
        self.assertIn("OFFSET 1", (bench.PROJECTS / "cmake/src/common.h").read_text())
        with self.assertRaises(ValueError):
            bench.materialize(self.root, "cpp", bench.environment(1))

    def test_materialize_scale_and_workspace(self):
        scale_dir = self.root / "scale"
        bench.materialize(scale_dir, "scale", bench.environment(1), compiler="clang")
        self.assertTrue((scale_dir / "src/u63.c").is_file())
        self.assertIn('compiler = "clang"', (scale_dir / "dcr.toml").read_text())

        ws_dir = self.root / "workspace"
        bench.materialize(ws_dir, "workspace", bench.environment(1), compiler="gcc")
        self.assertTrue((ws_dir / "math/src/math_api.h").is_file())
        self.assertTrue((ws_dir / "core/dcr.toml").is_file())
        self.assertIn('compiler = "gcc"', (ws_dir / "app/dcr.toml").read_text())

        # Offline mock materialize for full real CLI projects (lua, zstd, fmt)
        fake_lua = self.root / "fake-lua"
        (fake_lua / "src").mkdir(parents=True)
        (fake_lua / "src/lua.c").write_text("int main(void){return 0;}\n")
        (fake_lua / "src/lapi.c").write_text("int lapi(void){return 1;}\n")
        (fake_lua / "src/lua.h").write_text("#define LUA_OK 0\n")
        lua_dir = self.root / "out-lua"
        bench.materialize(
            lua_dir,
            "lua",
            bench.environment(1),
            compiler="clang",
            real_sources={"lua": fake_lua},
        )
        self.assertTrue((lua_dir / "dcr.toml").is_file())
        self.assertIn("upstream/src/lua.c", (lua_dir / "Makefile").read_text())

        fake_zstd = self.root / "fake-zstd"
        for sub in (
            "lib/common",
            "lib/compress",
            "lib/decompress",
            "lib/dictBuilder",
            "programs",
        ):
            (fake_zstd / sub).mkdir(parents=True)
        (fake_zstd / "lib/zstd.h").write_text("#define ZSTD_VERSION 1\n")
        (fake_zstd / "lib/common/zstd_common.c").write_text("int zc(void){return 1;}\n")
        (fake_zstd / "programs/zstdcli.c").write_text("int main(void){return 0;}\n")
        zstd_dir = self.root / "out-zstd"
        bench.materialize(
            zstd_dir,
            "zstd",
            bench.environment(1),
            compiler="clang",
            real_sources={"zstd": fake_zstd},
        )
        self.assertIn("upstream/programs/zstdcli.c", (zstd_dir / "build.ninja").read_text())

        fake_fmt = self.root / "fake-fmt"
        (fake_fmt / "include").mkdir(parents=True)
        (fake_fmt / "CMakeLists.txt").write_text("project(fmt)\n")
        fmt_dir = self.root / "out-fmt"
        bench.materialize(
            fmt_dir,
            "fmt",
            bench.environment(1),
            compiler="clang",
            real_sources={"fmt": fake_fmt},
        )
        self.assertIn('provider = "cmake"', (fmt_dir / "dcr.toml").read_text())

    def test_partial_run_and_invalid_outputs(self):
        meta = {
            "complete": True,
            "tests": [["c", "clean"]],
            "tools": ["a", "b"],
            "steady": False,
            "rounds": 1,
        }
        (self.root / "environment.json").write_text(json.dumps(meta))
        path = self.root / "raw.csv"
        header = "round,case,tool,step,ms,output\n"
        first = "1,c,a,clean,1,199\n"
        second = "1,c,b,clean,2,199\n"
        for data in [
            first,
            first + first + second,
            first + second.replace("199", "200"),
        ]:
            path.write_text(header + data)
            with self.assertRaises(ValueError):
                report.read_run(self.root)
        path.write_text(header + first + second)
        _, _, scores = report.aggregate(*report.read_run(self.root))
        self.assertEqual(scores["a"], (1, 1, 0))
        self.assertEqual(scores["b"], (2, 0, 1))

    def test_compare_runs(self):
        base = self.root / "base"
        cand = self.root / "cand"
        out = self.root / "cmp"
        base.mkdir()
        cand.mkdir()
        out.mkdir()
        meta = {
            "complete": True,
            "compiler": "clang",
            "date": "2026-12-25T00:00:00+00:00",
            "tests": [["c", "noop"], ["cmake", "library"]],
            "tools": ["release"],
            "builds": {"release": {"version": "dcr 0.10.0", "path": "target/release/dcr", "bytes": 100}},
            "steady": False,
            "rounds": 1,
        }
        (base / "environment.json").write_text(json.dumps(meta))
        (cand / "environment.json").write_text(json.dumps(meta))
        (base / "raw.csv").write_text(
            "round,case,tool,step,ms,output\n1,c,release,noop,2.0,199\n1,cmake,release,library,86.0,242\n"
        )
        (cand / "raw.csv").write_text(
            "round,case,tool,step,ms,output\n1,c,release,noop,1.0,199\n1,cmake,release,library,68.0,242\n"
        )
        report.render_compare(base, cand, out, ["csv", "md", "html"])
        self.assertTrue((out / "compare.csv").is_file())
        md = (out / "compare.md").read_text(encoding="utf-8")
        self.assertIn("-50.0%", md)
        self.assertTrue((out / "compare.html").is_file())

    def test_badge_generation(self):
        meta = {
            "compiler": "clang",
            "tests": [["c", "noop"], ["c", "clean"]],
            "builds": {"release": {"version": "dcr 0.10.0"}},
        }
        scores = {"release": (1.02, 2, 0), "ninja": (1.07, 0, 0)}
        report.write_badge(
            self.root, meta, scores, ["release", "ninja"], lambda t: "Ninja" if t == "ninja" else "DCR"
        )
        badge = json.loads((self.root / "badge.json").read_text(encoding="utf-8"))
        self.assertEqual(badge["schemaVersion"], 1)
        self.assertEqual(badge["color"], "22c55e")
        self.assertIn("1.020x vs Ninja 1.070x", badge["message"])

    def test_artifact_size_and_runtime_sections(self):
        meta = {
            "mode": "systems",
            "suite": "synthetic",
            "compiler": "clang",
            "cc": "clang",
            "cxx": "clang++",
            "date": "2026-12-27T00:00:00Z",
            "platform": "Linux x86_64",
            "cpu": "test",
            "cpus": [0, 1],
            "flags": "-O2 -DNDEBUG",
            "tools": ["release", "ninja"],
            "versions": {"clang": "21.0", "ninja": "1.13"},
            "builds": {
                "release": {
                    "path": "target/release/dcr",
                    "version": "dcr 0.10.2",
                    "sha256": "0",
                    "bytes": 1,
                }
            },
            "tests": [["tiny", "clean"]],
            "cargo_overrides": {},
            "rounds": 2,
            "seed": 1,
            "steady": False,
            "complete": True,
        }
        (self.root / "environment.json").write_text(json.dumps(meta), encoding="utf-8")
        (self.root / "raw.csv").write_text(
            "round,case,tool,step,ms,output,binary_bytes,run_ms\n"
            "1,tiny,release,clean,10,1,16384,1.5\n"
            "2,tiny,release,clean,11,1,16384,1.4\n"
            "1,tiny,ninja,clean,12,1,16384,1.6\n"
            "2,tiny,ninja,clean,13,1,16384,1.5\n",
            encoding="utf-8",
        )
        report.render(self.root, ["csv", "md", "html"])
        self.assertTrue((self.root / "artifacts.csv").is_file())
        md = (self.root / "results.md").read_text(encoding="utf-8")
        self.assertIn("Размер итогового бинарника", md)
        self.assertIn("Скорость работы собранного бинарника", md)
        html = (self.root / "index.html").read_text(encoding="utf-8")
        self.assertIn("Размер итогового бинарника", html)
        self.assertIn("Скорость работы собранного бинарника", html)

    def test_materialize_msvc_projects(self):
        env = bench.environment(1, "msvc")
        for case in ("tiny", "cpp", "native", "cmake", "scale", "workspace"):
            d = self.root / f"msvc-{case}"
            bench.materialize(d, case, env, compiler="msvc")
            toml_text = (d / ("app/dcr.toml" if case == "workspace" else "dcr.toml")).read_text()
            self.assertIn('compiler = "cl"', toml_text)
            self.assertIn('"/O2"', toml_text)
            ninja_text = (d / "build.ninja").read_text()
            self.assertIn("msvc_deps_prefix = Note: including file:", ninja_text)
            self.assertIn("deps = msvc", ninja_text)
            self.assertIn("/showIncludes", ninja_text)
            self.assertIn("/Fo$out", ninja_text)
            self.assertIn("/Fe$out", ninja_text)
            if case == "cpp":
                self.assertIn("/EHsc", toml_text)
                self.assertIn("/TP", ninja_text)
            if case in ("native", "workspace"):
                self.assertIn("lib /nologo /OUT:$out $in", ninja_text)

        fake_lua = self.root / "fake-lua-msvc"
        (fake_lua / "src").mkdir(parents=True)
        (fake_lua / "src/lua.c").write_text("int main(void){return 0;}\n")
        (fake_lua / "src/lua.h").write_text("#define LUA_OK 0\n")
        lua_dir = self.root / "msvc-lua"
        bench.materialize(lua_dir, "lua", env, compiler="msvc", real_sources={"lua": fake_lua})
        self.assertIn('standard = "c11"', (lua_dir / "dcr.toml").read_text())
        self.assertIn("/std:c11", (lua_dir / "build.ninja").read_text())

        fake_fmt = self.root / "fake-fmt-msvc"
        (fake_fmt / "include").mkdir(parents=True)
        (fake_fmt / "CMakeLists.txt").write_text("cmake_minimum_required(VERSION 3.15)\n")
        fmt_dir = self.root / "msvc-fmt"
        bench.materialize(fmt_dir, "fmt", env, compiler="msvc", real_sources={"fmt": fake_fmt})
        self.assertIn("/utf-8", (fmt_dir / "dcr.toml").read_text())
        self.assertIn("dep/fmt.lib", (fmt_dir / "build.ninja").read_text())


if __name__ == "__main__":
    unittest.main()
