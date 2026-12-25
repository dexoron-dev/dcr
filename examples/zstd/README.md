# Zstandard (Full `zstd` CLI Build)

Builds the **real upstream Meta `zstd` 1.5.7 CLI** (~40 production C files across 5 nested directories, ~100k+ LOC) directly with DCR — no Makefile or CMake needed.

## Quick Start

1. Fetch pinned Zstandard 1.5.7 sources into `upstream/`:

```sh
python3 ../../benchmarks/fetch_real.py zstd --into upstream
```

2. Build and run the real `zstd` binary:

```sh
dcr build --release
dcr run --release -- --version
```

## What `dcr.toml` demonstrates

- Large multi-directory C project with 5 source roots (`lib/common`, `lib/compress`, `lib/decompress`, `lib/dictBuilder`, `programs`)
- Parallel compilation across ~40 production C units and fast incremental rebuilds when modifying a single CLI file (`zstdcli.c`) or core header (`zstd.h`)
