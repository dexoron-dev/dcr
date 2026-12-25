# fmtlib/fmt (CMake provider) + DCR

Real-world C++17 example linking **`fmt::fmt` 11.1.4** directly from Git using DCR's native CMake dependency provider.

## Quick Start

```sh
dcr run --release
# prints: 211
```

No manual download script is required — DCR clones `fmt` into its dependency cache, configures it with CMake + Ninja, builds `fmt::fmt`, and links it automatically.

## What `dcr.toml` demonstrates

- Git + CMake provider (`provider = "cmake"`, `target = "fmt::fmt"`)
- Passing CMake cache options (`FMT_TEST = false`, `FMT_DOC = false`)
- Selecting the Ninja generator for fast incremental rebuilds
