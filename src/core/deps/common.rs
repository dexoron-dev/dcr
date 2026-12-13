/// Represents resolved dependencies for a build target, including include directories, library directories, and libraries.
#[derive(Debug, Clone, Default)]
pub struct ResolvedDeps {
    pub include_dirs: Vec<String>,
    pub lib_dirs: Vec<String>,
    pub libs: Vec<String>,
    pub cflags: Vec<String>,
    pub ldflags: Vec<String>,
    pub package_roots: Vec<String>,
}

/// Controls network access and lockfile updates during dependency resolution.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResolveOptions {
    pub offline: bool,
    pub frozen: bool,
}
