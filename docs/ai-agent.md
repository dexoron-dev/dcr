# DCR Guide for AI Agents

This guide defines a predictable workflow for an AI agent working in a DCR project. It is also the starting contract for a future DCR MCP server.

## Project Discovery

Run these commands before editing a project:

```sh
dcr --version
dcr gen project-info
dcr tree
```

Read `dcr.toml` and `dcr.lock` before changing dependencies. Treat the project manifest as the source of truth for build settings and the lock file as the record of resolved sources and commits.

Use `dcr gen project-info` to discover the project root, target, artifact kind, artifact path, source roots, include directories, libraries, and compiler flags. Do not construct `target` paths from assumptions about the host operating system.

## Normal Workflow

Use the smallest command that answers the current question:

```sh
dcr gen project-info
dcr tree
dcr build --debug
dcr test
dcr gen compile-commands
```

Use `--output json` when the command supports structured output:

```sh
dcr --output json build
```

JSON output is newline-delimited. Keep `stderr` available because compiler diagnostics and errors are reported there.

After changing `dcr.toml`, dependencies, source roots, compiler settings, or target settings, run the smallest relevant build or test command again.

## Dependency Rules

- Prefer an existing `path` dependency for a local package.
- Use a `git` dependency when the source must be fetched from a repository.
- Use `pkg-config` only for an installed system package that provides a `.pc` file.
- Treat a dependency with `dcr.toml` as a DCR package unless `mode = "prebuild"` is explicit.
- For a prebuilt library, declare all three fields: `include`, `lib`, and `libs`.
- Use only one Git ref: `branch`, `tag`, or `rev`.
- Do not edit `dcr.lock` by hand. Run a build after changing dependency declarations.

Example DCR package dependency:

```toml
[dependencies]
simple_types = { git = "https://github.com/example/simple-types.git", branch = "main" }
```

Example prebuilt dependency:

```toml
[dependencies]
vendor = {
    git = "https://github.com/example/vendor.git",
    tag = "v1.2.3",
    mode = "prebuild",
    include = ["include"],
    lib = ["lib"],
    libs = ["vendor"]
}
```

## Platform Rules

Use a basename for library filenames and let DCR choose the platform extension:

```toml
[build]
kind = "staticlib"
filename = "libsct"
```

Do not add `.a` when the same project must build on Windows. Use `[build.windows]` only for a real platform-specific override.

Use target-aware settings through DCR's target sections. Prefer a short operating-system alias when a full target triple is unnecessary:

```toml
[build.windows]
cflags = ["-DWIN32"]
```

## Safe Editing

Before editing, inspect the current file and preserve unrelated user changes. Prefer the existing DCR command or configuration field over adding a parallel mechanism.

Do not delete `target`, `.dcr`, `dcr.lock`, or dependency caches to solve a build error unless the user explicitly asks for cleanup. If a Git dependency appears stale, rerun the build first. DCR refreshes cached branches and records the selected ref and commit.

Do not run commands that publish, push, release, or remove files without an explicit user request.

## Reporting Results

Report:

- the command that was run;
- the files changed;
- the build or test result;
- the first actionable compiler or dependency error when a command fails;
- any platform assumption that still needs verification.

When a command fails, preserve its full `stderr` in the working context and avoid replacing a dependency error with a generic build failure.

## MCP Integration

DCR does not ship an MCP server yet. A future server should expose the same operations through stable, typed tools instead of asking agents to parse human output:

- `project_info` for `dcr gen project-info` data;
- `dependency_tree` for dependency inspection;
- `build` and `test` with streamed structured events;
- `add_dependency` for validated manifest edits;
- `generate_compile_commands` for IDE metadata;
- resources for `dcr.toml`, `dcr.lock`, `.dcr/build-info.json`, `.dcr/toolchain.json`, and `.dcr/compile_commands.json`.

Mutating tools should return a diff or a structured change summary. Build and test tools should return exit status, diagnostics, artifact paths, and the target used. Destructive operations and network-backed dependency updates should require an explicit confirmation from the calling agent.
