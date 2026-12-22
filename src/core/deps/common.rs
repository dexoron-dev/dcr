/// Represents resolved dependencies for a build target, including include directories, library directories, and libraries.
#[derive(Debug, Clone, Default)]
pub struct ResolvedDeps {
    pub include_dirs: Vec<String>,
    pub lib_dirs: Vec<String>,
    pub libs: Vec<String>,
    pub cflags: Vec<String>,
    pub ldflags: Vec<String>,
    pub(super) required_dirs: Vec<RequiredDir>,
    pub(crate) has_cmake: bool,
    pub package_roots: Vec<String>,
}

/// Controls network access and lockfile updates during dependency resolution.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResolveOptions {
    pub fetch_only: bool,
    pub force_configure: bool,
    pub offline: bool,
    pub frozen: bool,
}
impl ResolvedDeps {
    pub(super) fn merge(&mut self, other: Self) {
        self.include_dirs.extend(other.include_dirs);
        self.lib_dirs.extend(other.lib_dirs);
        self.libs.extend(other.libs);
        self.cflags.extend(other.cflags);
        self.ldflags.extend(other.ldflags);
        self.has_cmake |= other.has_cmake;
        self.required_dirs.extend(other.required_dirs);
        self.package_roots.extend(other.package_roots);
    }
}

#[derive(Debug, Clone)]
pub(super) struct RequiredDir {
    pub source: &'static str,
    pub name: String,
    pub field: &'static str,
    pub declared: String,
    pub root: std::path::PathBuf,
}
