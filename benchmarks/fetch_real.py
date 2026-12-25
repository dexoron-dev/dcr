#!/usr/bin/env python3
"""Download and cache pinned upstream sources for real-world DCR examples and benchmarks."""

import argparse
import io
import shutil
import sys
import tarfile
import urllib.request
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
DEFAULT_CACHE = ROOT / "target/benchmarks-cache"

SOURCES = {
    "lua": {
        "version": "5.4.7",
        "urls": [
            "https://www.lua.org/ftp/lua-5.4.7.tar.gz",
            "https://github.com/lua/lua/archive/refs/tags/v5.4.7.tar.gz",
        ],
        "marker": "src/lua.h",
    },
    "sqlite": {
        "version": "3.49.1",
        "urls": [
            "https://www.sqlite.org/2025/sqlite-amalgamation-3490100.zip",
            "https://www.sqlite.org/2024/sqlite-amalgamation-3470200.zip",
        ],
        "marker": "sqlite3.c",
    },
    "zstd": {
        "version": "1.5.7",
        "urls": [
            "https://github.com/facebook/zstd/releases/download/v1.5.7/zstd-1.5.7.tar.gz",
            "https://github.com/facebook/zstd/archive/refs/tags/v1.5.7.tar.gz",
        ],
        "marker": "lib/zstd.h",
    },
    "fmt": {
        "version": "11.1.4",
        "urls": [
            "https://github.com/fmtlib/fmt/archive/refs/tags/11.1.4.tar.gz",
        ],
        "marker": "CMakeLists.txt",
    },
}


def _download(urls):
    last_err = None
    for url in urls:
        try:
            req = urllib.request.Request(
                url, headers={"User-Agent": "dcr-benchmark-fetcher/1.0"}
            )
            with urllib.request.urlopen(req, timeout=60) as resp:
                return url, resp.read()
        except Exception as err:
            last_err = err
    raise RuntimeError(f"Failed to download from {urls}: {last_err}")


def _extract(data, url, dest):
    tmp = dest.parent / f".tmp-{dest.name}"
    if tmp.exists():
        shutil.rmtree(tmp)
    tmp.mkdir(parents=True)
    try:
        if url.endswith(".zip"):
            with zipfile.ZipFile(io.BytesIO(data)) as zf:
                zf.extractall(tmp)
        else:
            with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tf:
                tf.extractall(tmp, filter="data")
        entries = list(tmp.iterdir())
        src_root = entries[0] if len(entries) == 1 and entries[0].is_dir() else tmp
        # Normalize github lua repo (which puts .c/.h at repo root instead of src/)
        if not (src_root / "src/lua.h").is_file() and (src_root / "lua.h").is_file():
            sub = src_root / "src"
            sub.mkdir()
            for item in list(src_root.iterdir()):
                if item.is_file() and item.suffix in (".c", ".h"):
                    shutil.move(str(item), str(sub / item.name))
        if dest.exists():
            shutil.rmtree(dest)
        shutil.move(str(src_root), str(dest))
    finally:
        if tmp.exists():
            shutil.rmtree(tmp)


def ensure_source(name, cache_dir=DEFAULT_CACHE):
    if name not in SOURCES:
        raise ValueError(f"Unknown real project {name!r}. Expected one of: {', '.join(SOURCES)}")
    spec = SOURCES[name]
    dest = Path(cache_dir) / name
    if (dest / spec["marker"]).is_file():
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    url, data = _download(spec["urls"])
    _extract(data, url, dest)
    if not (dest / spec["marker"]).is_file():
        raise RuntimeError(f"Downloaded {name} from {url} is missing {spec['marker']}")
    return dest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", choices=(*SOURCES, "all"))
    parser.add_argument(
        "--into",
        type=Path,
        help="Copy/extract directly into this directory (only for a single project)",
    )
    parser.add_argument("--cache", type=Path, default=DEFAULT_CACHE)
    args = parser.parse_args()
    if args.into and args.project == "all":
        parser.error("--into cannot be used with 'all'")
    names = list(SOURCES) if args.project == "all" else [args.project]
    for name in names:
        cached = ensure_source(name, args.cache)
        if args.into:
            target = args.into.resolve()
            if target.exists():
                shutil.rmtree(target)
            shutil.copytree(cached, target)
            print(f"{name} -> {target}")
        else:
            print(f"{name} -> {cached}")


if __name__ == "__main__":
    try:
        main()
    except Exception as e:
        sys.exit(f"fetch_real failed: {e}")
