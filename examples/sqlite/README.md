# SQLite 3 (Full CLI Build)

Builds the **real upstream `sqlite3` CLI** (`sqlite3.c` + `shell.c`, ~280k LOC) directly with DCR — no custom wrapper code.

## Quick Start

1. Fetch the pinned SQLite 3 amalgamation into `upstream/`:

```sh
python3 ../../benchmarks/fetch_real.py sqlite --into upstream
```

2. Build and run the real `sqlite3` shell:

```sh
dcr build --release
dcr run --release -- :memory: "SELECT 10+20+30+40+50;"
# prints: 150
```

## What `dcr.toml` demonstrates

- Compiling a ~250k-line C amalgamation (`sqlite3.c`) alongside the ~28k-line CLI (`shell.c`)
- Incremental rebuild performance: editing `upstream/shell.c` recompiles only `shell.c`, leaving `sqlite3.c.o` untouched
