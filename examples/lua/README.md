# Lua 5.4.7 (Full Interpreter Build)

Builds the **real upstream Lua 5.4.7 interpreter (`lua`)** (~34 C files, ~30k LOC) directly with DCR — no custom wrapper code, no Makefile needed.

## Quick Start

1. Fetch pinned Lua 5.4.7 sources into `upstream/`:

```sh
python3 ../../benchmarks/fetch_real.py lua --into upstream
```

2. Build and run the real Lua interpreter:

```sh
dcr build --release
dcr run --release -- -e "local s=0; for i=1,20 do s=s+i end; print(s)"
# prints: 210
```

## What `dcr.toml` demonstrates

- Compiling an entire upstream C project directly (`roots = ["upstream/src"]`)
- Excluding alternate entrypoints (`exclude = ["upstream/src/luac.c", "upstream/src/onelua.c"]`)
- Per-OS defines and linker flags (`[build.linux]`, `[build.macos]`, `[build.windows]`)
