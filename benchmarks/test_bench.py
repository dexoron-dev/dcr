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
        self.assertEqual(len(bench.ALL), 42)
        args = argparse.Namespace(
            tests=["cmake:noop", "c:source"], cases=["cmake"], steps=["noop"]
        )
        self.assertEqual(bench.select(args), [("cmake", "noop")])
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

    def test_exports_are_isolated(self):
        bench.materialize(self.root, "cmake", bench.environment(1))
        self.assertTrue((self.root / "lib/src/b0.c").is_file())
        self.assertTrue((self.root / "src/u11.c").is_file())
        bench.change(self.root / "src/common.h", "OFFSET 1", "OFFSET 2")
        self.assertIn("OFFSET 1", (bench.PROJECTS / "cmake/src/common.h").read_text())
        with self.assertRaises(ValueError):
            bench.materialize(self.root, "cpp", bench.environment(1))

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


if __name__ == "__main__":
    unittest.main()
