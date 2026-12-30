//! Safe Windows entry/working-directory resolution (doc/03 搂5, 搂24).
//!
//! Executable and working-directory declarations are resolved without shell
//! interpolation. Bare program names are searched only through the explicit
//! current-user `PATH` / `PATHEXT`; the current directory and package root are
//! never searched implicitly. Package-relative paths are canonicalized and must
//! stay inside the canonical package root, so `..`, symlinks and reparse points
//! cannot escape the package boundary.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";
const MAX_WINDOWS_PATH_UTF16: usize = 32_767;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathErrorKind {
    InvalidSyntax,
    UncOrDevicePath,
    EscapesPackage,
    ReparsePointEscape,
    NotFound,
    NotFile,
    NotDirectory,
    BareProgramNotFound,
    PackageRootInvalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathError {
    pub kind: PathErrorKind,
    pub message: String,
}

impl PathError {
    fn new(kind: PathErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for PathError {}

/// Filesystem operations abstracted so reparse-point/symlink escapes can be
/// tested deterministically without requiring Windows symlink privileges.
pub trait PathOps {
    fn canonicalize(&self, path: &Path) -> std::io::Result<PathBuf>;
    fn is_file(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;
    fn exists(&self, path: &Path) -> bool;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RealPathOps;

impl PathOps for RealPathOps {
    fn canonicalize(&self, path: &Path) -> std::io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
}

/// Current-user `PATH` / `PATHEXT` values read explicitly by the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsPathEnv {
    pub path: Option<String>,
    pub path_ext: Option<String>,
}

impl WindowsPathEnv {
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn from_vars(path: Option<&str>, path_ext: Option<&str>) -> Self {
        Self {
            path: path.map(str::to_owned),
            path_ext: path_ext.map(str::to_owned),
        }
    }

    pub fn from_current_process() -> Self {
        Self {
            path: std::env::var("PATH").ok(),
            path_ext: std::env::var("PATHEXT").ok(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutableOrigin {
    BareName,
    LocalAbsolute,
    PackageRelative,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExecutable {
    pub original: String,
    pub resolved_path: PathBuf,
    pub origin: ExecutableOrigin,
}

fn has_control(raw: &str) -> bool {
    raw.chars().any(|c| c.is_control())
}

fn is_windows_separator(byte: u8) -> bool {
    byte == b'\\' || byte == b'/'
}

fn looks_unc_or_device(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && is_windows_separator(bytes[0]) && is_windows_separator(bytes[1]) {
        return true;
    }
    raw.starts_with("\\\\?\\") || raw.starts_with("\\\\.\\")
}

/// Validate the syntax of a local drive absolute path (`C:\...` / `C:/...`).
/// Relative, UNC (`\\server\share`, `\\?\UNC\`), device (`\\.\`, `\\?\`) and
/// rooted (`\foo`) paths are rejected.
pub fn validate_local_drive_absolute_path(raw: &str) -> Result<(), PathError> {
    if raw.is_empty() {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "path must not be empty",
        ));
    }
    if has_control(raw) {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "path must not contain control characters",
        ));
    }
    if raw.encode_utf16().count() > MAX_WINDOWS_PATH_UTF16 {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "path exceeds 32767 UTF-16 code units",
        ));
    }
    if looks_unc_or_device(raw) {
        return Err(PathError::new(
            PathErrorKind::UncOrDevicePath,
            "UNC and device paths are forbidden; use a local drive absolute path",
        ));
    }
    let bytes = raw.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !is_windows_separator(bytes[2])
    {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "path must be a local drive absolute path such as `C:\\...`",
        ));
    }
    Ok(())
}

/// Classify an executable declaration without touching the filesystem.
pub fn classify_executable(raw: &str) -> Result<ExecutableOrigin, PathError> {
    if raw.is_empty() {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "executable must not be empty",
        ));
    }
    if has_control(raw) {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "executable must not contain control characters",
        ));
    }
    if raw.encode_utf16().count() > MAX_WINDOWS_PATH_UTF16 {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "executable exceeds 32767 UTF-16 code units",
        ));
    }
    if looks_unc_or_device(raw) {
        return Err(PathError::new(
            PathErrorKind::UncOrDevicePath,
            "UNC and device executable paths are forbidden",
        ));
    }
    let bytes = raw.as_bytes();
    if is_windows_separator(bytes[0]) {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "rooted executable paths are forbidden; use a package-relative path",
        ));
    }
    if bytes.len() >= 2 && bytes[1] == b':' {
        if !bytes[0].is_ascii_alphabetic() || bytes.len() < 3 || !is_windows_separator(bytes[2]) {
            return Err(PathError::new(
                PathErrorKind::InvalidSyntax,
                "drive-relative executable paths are forbidden",
            ));
        }
        validate_local_drive_absolute_path(raw)?;
        return Ok(ExecutableOrigin::LocalAbsolute);
    }
    if raw.contains(':') {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "executable names must not contain `:`",
        ));
    }
    if raw.contains('/') || raw.contains('\\') {
        return Ok(ExecutableOrigin::PackageRelative);
    }
    // Bare program name: only PATH/PATHEXT resolution is allowed.
    if raw == "."
        || raw == ".."
        || raw.ends_with('.')
        || raw.ends_with(' ')
        || raw.trim().is_empty()
    {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "invalid bare program name",
        ));
    }
    Ok(ExecutableOrigin::BareName)
}

/// Syntax-only check for a package-relative path (used by manifest parsing
/// before a package root is available). `..` segments are allowed here and
/// rejected later by canonical containment.
pub fn validate_relative_path_syntax(raw: &str) -> Result<(), PathError> {
    if raw.is_empty() {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "relative path must not be empty",
        ));
    }
    if has_control(raw) {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "path must not contain control characters",
        ));
    }
    if raw.encode_utf16().count() > MAX_WINDOWS_PATH_UTF16 {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "path exceeds 32767 UTF-16 code units",
        ));
    }
    if looks_unc_or_device(raw) {
        return Err(PathError::new(
            PathErrorKind::UncOrDevicePath,
            "UNC and device paths are forbidden",
        ));
    }
    for component in Path::new(raw).components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                return Err(PathError::new(
                    PathErrorKind::InvalidSyntax,
                    "absolute paths are forbidden for package-relative paths",
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

fn normalize_relative_components(raw: &str) -> Result<Vec<OsString>, PathError> {
    if raw.is_empty() {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "package-relative path must not be empty",
        ));
    }
    if has_control(raw) {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "path must not contain control characters",
        ));
    }
    if raw.encode_utf16().count() > MAX_WINDOWS_PATH_UTF16 {
        return Err(PathError::new(
            PathErrorKind::InvalidSyntax,
            "path exceeds 32767 UTF-16 code units",
        ));
    }
    if looks_unc_or_device(raw) {
        return Err(PathError::new(
            PathErrorKind::UncOrDevicePath,
            "UNC and device paths are forbidden",
        ));
    }
    let mut stack: Vec<OsString> = Vec::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Prefix(_) => {
                return Err(PathError::new(
                    PathErrorKind::InvalidSyntax,
                    "absolute or prefixed paths are forbidden for package-relative paths",
                ))
            }
            Component::RootDir => {
                return Err(PathError::new(
                    PathErrorKind::InvalidSyntax,
                    "rooted paths are forbidden for package-relative paths",
                ))
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return Err(PathError::new(
                        PathErrorKind::EscapesPackage,
                        "relative path escapes the package root",
                    ));
                }
            }
            Component::Normal(segment) => stack.push(segment.to_os_string()),
        }
    }
    Ok(stack)
}

fn path_components_lower(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

fn path_is_within(base: &Path, candidate: &Path) -> bool {
    let base_components = path_components_lower(base);
    let candidate_components = path_components_lower(candidate);
    candidate_components.len() >= base_components.len()
        && candidate_components[..base_components.len()] == base_components[..]
}

fn canonical_package_root(ops: &dyn PathOps, package_root: &Path) -> Result<PathBuf, PathError> {
    let root = ops.canonicalize(package_root).map_err(|e| {
        PathError::new(
            PathErrorKind::PackageRootInvalid,
            format!("cannot canonicalize package root {}: {e}", package_root.display()),
        )
    })?;
    if !ops.is_dir(&root) {
        return Err(PathError::new(
            PathErrorKind::PackageRootInvalid,
            "package root is not a directory",
        ));
    }
    Ok(root)
}

/// Resolve a package-relative path and require it to remain inside the
/// canonical package root. `must_exist` controls whether the leaf must exist.
pub fn resolve_package_path(
    package_root: &Path,
    raw: &str,
    must_exist: bool,
) -> Result<PathBuf, PathError> {
    resolve_package_path_with(&RealPathOps, package_root, raw, must_exist)
}

pub fn resolve_package_path_with(
    ops: &dyn PathOps,
    package_root: &Path,
    raw: &str,
    must_exist: bool,
) -> Result<PathBuf, PathError> {
    let root = canonical_package_root(ops, package_root)?;
    let components = normalize_relative_components(raw)?;
    let mut candidate = root.clone();
    for component in &components {
        candidate.push(component);
    }

    if ops.exists(&candidate) {
        let resolved = ops.canonicalize(&candidate).map_err(|e| {
            PathError::new(
                PathErrorKind::NotFound,
                format!("cannot resolve {}: {e}", candidate.display()),
            )
        })?;
        if !path_is_within(&root, &resolved) {
            return Err(PathError::new(
                PathErrorKind::ReparsePointEscape,
                format!(
                    "reparse point or symlink escapes the package root: {}",
                    resolved.display()
                ),
            ));
        }
        return Ok(resolved);
    }
    // Non-existing leaf: canonicalize the deepest existing ancestor so a
    // reparse-point parent still cannot redirect outside the package, even
    // when the final requirement is only that the path must exist.
    let mut ancestor = candidate.clone();
    let mut suffix: Vec<OsString> = Vec::new();
    while !ops.exists(&ancestor) {
        let Some(name) = ancestor.file_name().map(|name| name.to_os_string()) else {
            return Err(PathError::new(
                PathErrorKind::NotFound,
                format!("no existing ancestor for {}", candidate.display()),
            ));
        };
        suffix.push(name);
        if !ancestor.pop() || !path_is_within(&root, &ancestor) {
            return Err(PathError::new(
                PathErrorKind::EscapesPackage,
                "path escapes the package root",
            ));
        }
    }
    let canonical_ancestor = ops.canonicalize(&ancestor).map_err(|e| {
        PathError::new(
            PathErrorKind::NotFound,
            format!("cannot resolve {}: {e}", ancestor.display()),
        )
    })?;
    if !path_is_within(&root, &canonical_ancestor) {
        return Err(PathError::new(
            PathErrorKind::ReparsePointEscape,
            format!(
                "reparse point or symlink escapes the package root: {}",
                canonical_ancestor.display()
            ),
        ));
    }
    if must_exist {
        return Err(PathError::new(
            PathErrorKind::NotFound,
            format!("path does not exist: {}", candidate.display()),
        ));
    }
    let mut resolved = canonical_ancestor;
    for name in suffix.iter().rev() {
        resolved.push(name);
    }
    if !path_is_within(&root, &resolved) {
        return Err(PathError::new(
            PathErrorKind::EscapesPackage,
            "path escapes the package root",
        ));
    }
    Ok(resolved)
}

/// Resolve an `entry.workingDirectory` / `actions[].workingDirectory` value.
pub fn resolve_working_directory(package_root: &Path, raw: &str) -> Result<PathBuf, PathError> {
    resolve_working_directory_with(&RealPathOps, package_root, raw)
}

pub fn resolve_working_directory_with(
    ops: &dyn PathOps,
    package_root: &Path,
    raw: &str,
) -> Result<PathBuf, PathError> {
    let resolved = resolve_package_path_with(ops, package_root, raw, true)?;
    if !ops.is_dir(&resolved) {
        return Err(PathError::new(
            PathErrorKind::NotDirectory,
            format!("working directory is not a directory: {}", resolved.display()),
        ));
    }
    Ok(resolved)
}

fn parse_pathext(raw: Option<&str>) -> Vec<String> {
    let source = raw
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_PATHEXT);
    let mut out: Vec<String> = Vec::new();
    for item in source.split(';') {
        let ext = item.trim();
        if ext.is_empty() {
            continue;
        }
        let normalized = if ext.starts_with('.') {
            ext.to_string()
        } else {
            format!(".{ext}")
        };
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&normalized)) {
            out.push(normalized);
        }
    }
    if out.is_empty() {
        return DEFAULT_PATHEXT
            .split(';')
            .map(str::to_string)
            .collect();
    }
    out
}

fn find_bare_program(
    ops: &dyn PathOps,
    name: &str,
    env: &WindowsPathEnv,
) -> Result<PathBuf, PathError> {
    let extensions = parse_pathext(env.path_ext.as_deref());
    let has_extension = Path::new(name).extension().is_some();
    let candidates: Vec<String> = if has_extension {
        vec![name.to_string()]
    } else {
        extensions
            .iter()
            .map(|ext| format!("{name}{ext}"))
            .collect()
    };
    let path_value = env.path.as_deref().unwrap_or("");
    for entry in path_value.split(';') {
        let trimmed = entry.trim().trim_matches('"').trim();
        if trimmed.is_empty() {
            continue;
        }
        // Relative PATH entries (".", "bin", empty) are ignored so the current
        // directory or package root is never searched implicitly.
        if validate_local_drive_absolute_path(trimmed).is_err() {
            continue;
        }
        let directory = Path::new(trimmed);
        for candidate in &candidates {
            let path = directory.join(candidate);
            if ops.is_file(&path) {
                let resolved = ops.canonicalize(&path).unwrap_or(path);
                return Ok(resolved);
            }
        }
    }
    Err(PathError::new(
        PathErrorKind::BareProgramNotFound,
        format!("program `{name}` was not found in PATH/PATHEXT"),
    ))
}

/// Resolve an executable declaration according to doc/03 搂5.1.
pub fn resolve_executable(
    package_root: &Path,
    raw: &str,
    env: &WindowsPathEnv,
) -> Result<ResolvedExecutable, PathError> {
    resolve_executable_with(&RealPathOps, package_root, raw, env)
}

pub fn resolve_executable_with(
    ops: &dyn PathOps,
    package_root: &Path,
    raw: &str,
    env: &WindowsPathEnv,
) -> Result<ResolvedExecutable, PathError> {
    let origin = classify_executable(raw)?;
    let resolved_path = match origin {
        ExecutableOrigin::BareName => find_bare_program(ops, raw, env)?,
        ExecutableOrigin::LocalAbsolute => {
            validate_local_drive_absolute_path(raw)?;
            let resolved = ops.canonicalize(Path::new(raw)).map_err(|e| {
                PathError::new(
                    PathErrorKind::NotFound,
                    format!("executable does not exist: {raw} ({e})"),
                )
            })?;
            if !ops.is_file(&resolved) {
                return Err(PathError::new(
                    PathErrorKind::NotFile,
                    format!("executable is not a file: {raw}"),
                ));
            }
            resolved
        }
        ExecutableOrigin::PackageRelative => {
            let resolved = resolve_package_path_with(ops, package_root, raw, true)?;
            if !ops.is_file(&resolved) {
                return Err(PathError::new(
                    PathErrorKind::NotFile,
                    format!("executable is not a file: {raw}"),
                ));
            }
            resolved
        }
    };
    Ok(ResolvedExecutable {
        original: raw.to_string(),
        resolved_path,
        origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    fn k(path: &Path) -> String {
        path.to_string_lossy().replace('/', "\\").to_lowercase()
    }

    #[derive(Default)]
    struct MockOps {
        canonical: HashMap<String, PathBuf>,
        files: HashSet<String>,
        dirs: HashSet<String>,
        existing: HashSet<String>,
    }

    impl MockOps {
        fn root(&mut self, path: &str) {
            let p = PathBuf::from(path);
            self.canonical.insert(k(&p), p.clone());
            self.dirs.insert(k(&p));
            self.existing.insert(k(&p));
        }
        fn dir(&mut self, path: &str) {
            let p = PathBuf::from(path);
            self.canonical.insert(k(&p), p.clone());
            self.dirs.insert(k(&p));
            self.existing.insert(k(&p));
        }
        fn file(&mut self, path: &str) {
            let p = PathBuf::from(path);
            self.canonical.insert(k(&p), p.clone());
            self.files.insert(k(&p));
            self.existing.insert(k(&p));
        }
        fn link(&mut self, from: &str, to: &str, target_is_dir: bool) {
            let from_p = PathBuf::from(from);
            let to_p = PathBuf::from(to);
            self.canonical.insert(k(&from_p), to_p.clone());
            self.existing.insert(k(&from_p));
            if target_is_dir {
                self.dirs.insert(k(&from_p));
                self.dirs.insert(k(&to_p));
            } else {
                self.files.insert(k(&from_p));
                self.files.insert(k(&to_p));
            }
        }
    }

    impl PathOps for MockOps {
        fn canonicalize(&self, path: &Path) -> std::io::Result<PathBuf> {
            if let Some(found) = self.canonical.get(&k(path)) {
                return Ok(found.clone());
            }
            if self.existing.contains(&k(path)) {
                return Ok(path.to_path_buf());
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("mock canonicalize missing: {}", path.display()),
            ))
        }
        fn is_file(&self, path: &Path) -> bool {
            self.files.contains(&k(path))
        }
        fn is_dir(&self, path: &Path) -> bool {
            self.dirs.contains(&k(path))
        }
        fn exists(&self, path: &Path) -> bool {
            self.existing.contains(&k(path))
        }
    }

    fn env(path: Option<&str>, pathext: Option<&str>) -> WindowsPathEnv {
        WindowsPathEnv::from_vars(path, pathext)
    }

    #[test]
    fn local_drive_absolute_path_syntax_is_strict() {
        assert!(validate_local_drive_absolute_path("C:\\Python312\\python.exe").is_ok());
        assert!(validate_local_drive_absolute_path("D:/Scripts/run.exe").is_ok());
        for bad in [
            "",
            "python.exe",
            "run.ps1",
            ".\\run.exe",
            "sub\\run.exe",
            "\\rooted\\run.exe",
            "/rooted/run.exe",
            "C:relative.exe",
            "\\\\server\\share\\run.exe",
            "//server/share/run.exe",
            "\\\\?\\C:\\run.exe",
            "\\\\?\\UNC\\server\\share\\run.exe",
            "\\\\.\\pipe\\x",
            "1:\\run.exe",
            "C:\\bad\u{0}name.exe",
        ] {
            let err = validate_local_drive_absolute_path(bad).unwrap_err();
            assert!(
                matches!(
                    err.kind,
                    PathErrorKind::InvalidSyntax | PathErrorKind::UncOrDevicePath
                ),
                "bad={bad:?} err={err:?}"
            );
        }
        let too_long = format!("C:\\{}", "a".repeat(MAX_WINDOWS_PATH_UTF16));
        assert_eq!(
            validate_local_drive_absolute_path(&too_long)
                .unwrap_err()
                .kind,
            PathErrorKind::InvalidSyntax
        );
    }

    #[test]
    fn classify_executable_separates_bare_absolute_and_relative() {
        assert_eq!(
            classify_executable("powershell.exe").unwrap(),
            ExecutableOrigin::BareName
        );
        assert_eq!(
            classify_executable("C:\\Python312\\python.exe").unwrap(),
            ExecutableOrigin::LocalAbsolute
        );
        assert_eq!(
            classify_executable(".venv/Scripts/python.exe").unwrap(),
            ExecutableOrigin::PackageRelative
        );
        assert_eq!(
            classify_executable(".\\run.exe").unwrap(),
            ExecutableOrigin::PackageRelative
        );
        for bad in ["", "\\run.exe", "/run.exe", "C:relative.exe", "C:"] {
            assert!(classify_executable(bad).is_err(), "bad={bad:?}");
        }
        for bad in [
            "\\\\server\\share\\run.exe",
            "//server/share/run.exe",
            "\\\\?\\C:\\run.exe",
            "\\\\.\\x",
        ] {
            assert_eq!(
                classify_executable(bad).unwrap_err().kind,
                PathErrorKind::UncOrDevicePath,
                "bad={bad:?}"
            );
        }
    }

    #[test]
    fn working_directory_defaults_to_root_and_stays_inside_package() {
        let mut ops = MockOps::default();
        ops.root("C:\\pkg");
        ops.dir("C:\\pkg\\sub");
        ops.file("C:\\pkg\\not-a-dir");

        let root = Path::new("C:\\pkg");
        assert_eq!(
            resolve_working_directory_with(&ops, root, ".").unwrap(),
            PathBuf::from("C:\\pkg")
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "sub").unwrap(),
            PathBuf::from("C:\\pkg\\sub")
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "./sub")
                .unwrap()
                .to_string_lossy(),
            "C:\\pkg\\sub"
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "not-a-dir")
                .unwrap_err()
                .kind,
            PathErrorKind::NotDirectory
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "missing")
                .unwrap_err()
                .kind,
            PathErrorKind::NotFound
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "..\\outside")
                .unwrap_err()
                .kind,
            PathErrorKind::EscapesPackage
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "C:\\pkg")
                .unwrap_err()
                .kind,
            PathErrorKind::InvalidSyntax
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "\\pkg")
                .unwrap_err()
                .kind,
            PathErrorKind::InvalidSyntax
        );
    }

    #[test]
    fn working_directory_rejects_reparse_point_escape_but_allows_internal_target() {
        let mut ops = MockOps::default();
        ops.root("C:\\pkg");
        ops.root("C:\\pkg\\real");
        ops.link("C:\\pkg\\escape", "D:\\outside", true);
        ops.link("C:\\pkg\\internal-link", "C:\\pkg\\real", true);

        let root = Path::new("C:\\pkg");
        assert_eq!(
            resolve_working_directory_with(&ops, root, "escape")
                .unwrap_err()
                .kind,
            PathErrorKind::ReparsePointEscape
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "escape\\nested")
                .unwrap_err()
                .kind,
            PathErrorKind::ReparsePointEscape
        );
        assert_eq!(
            resolve_working_directory_with(&ops, root, "internal-link").unwrap(),
            PathBuf::from("C:\\pkg\\real")
        );
    }

    #[test]
    fn package_paths_are_lexically_normalized_and_repares_cannot_escape() {
        let mut ops = MockOps::default();
        ops.root("C:\\pkg");
        ops.dir("C:\\pkg\\ui");
        ops.file("C:\\pkg\\ui\\index.html");
        ops.file("C:\\pkg\\config.json");
        ops.link("C:\\pkg\\linked", "D:\\outside", false);
        ops.link("C:\\pkg\\linked-dir", "D:\\outside-dir", true);

        let root = Path::new("C:\\pkg");
        assert_eq!(
            resolve_package_path_with(&ops, root, "config.json", true).unwrap(),
            PathBuf::from("C:\\pkg\\config.json")
        );
        assert_eq!(
            resolve_package_path_with(&ops, root, "ui\\index.html", true)
                .unwrap()
                .to_string_lossy(),
            "C:\\pkg\\ui\\index.html"
        );
        // Lexical normalization stays inside and resolves the existing leaf.
        assert_eq!(
            resolve_package_path_with(&ops, root, "ui\\..\\config.json", true).unwrap(),
            PathBuf::from("C:\\pkg\\config.json")
        );
        // Non-existing leaf under the root is allowed only when optional, and
        // still normalized.
        let missing = resolve_package_path_with(&ops, root, "ui\\new\\file.js", false).unwrap();
        assert_eq!(missing.to_string_lossy(), "C:\\pkg\\ui\\new\\file.js");
        assert_eq!(
            resolve_package_path_with(&ops, root, "ui\\new\\file.js", true)
                .unwrap_err()
                .kind,
            PathErrorKind::NotFound
        );
        for escape in ["..\\outside.txt", "ui\\..\\..\\outside.txt"] {
            assert_eq!(
                resolve_package_path_with(&ops, root, escape, false)
                    .unwrap_err()
                    .kind,
                PathErrorKind::EscapesPackage,
                "escape={escape:?}"
            );
        }
        for absolute in ["C:\\Windows\\system.ini", "\\Windows\\system.ini", "\\\\server\\share\\x"] {
            assert!(matches!(
                resolve_package_path_with(&ops, root, absolute, false)
                    .unwrap_err()
                    .kind,
                PathErrorKind::InvalidSyntax
                    | PathErrorKind::UncOrDevicePath
                    | PathErrorKind::EscapesPackage
            ));
        }
        // A reparse point inside the package pointing outside is rejected even
        // when the final leaf does not exist yet.
        assert_eq!(
            resolve_package_path_with(&ops, root, "linked", true)
                .unwrap_err()
                .kind,
            PathErrorKind::ReparsePointEscape
        );
        assert_eq!(
            resolve_package_path_with(&ops, root, "linked", false)
                .unwrap_err()
                .kind,
            PathErrorKind::ReparsePointEscape
        );
        assert_eq!(
            resolve_package_path_with(&ops, root, "linked-dir\\new.txt", false)
                .unwrap_err()
                .kind,
            PathErrorKind::ReparsePointEscape
        );
    }

    #[test]
    fn relative_and_absolute_executables_resolve_safely() {
        let mut ops = MockOps::default();
        ops.root("C:\\pkg");
        ops.dir("C:\\pkg\\.venv");
        ops.dir("C:\\pkg\\.venv\\Scripts");
        ops.file("C:\\pkg\\.venv\\Scripts\\python.exe");
        ops.dir("C:\\Python312");
        ops.file("C:\\Python312\\python.exe");
        ops.file("C:\\pkg\\run.exe");
        ops.link("C:\\pkg\\escape.exe", "D:\\outside\\escape.exe", false);

        let root = Path::new("C:\\pkg");
        let resolved = resolve_executable_with(
            &ops,
            root,
            ".venv/Scripts/python.exe",
            &env(None, None),
        )
        .unwrap();
        assert_eq!(resolved.origin, ExecutableOrigin::PackageRelative);
        assert_eq!(
            resolved.resolved_path,
            PathBuf::from("C:\\pkg\\.venv\\Scripts\\python.exe")
        );

        let absolute = resolve_executable_with(
            &ops,
            root,
            "C:\\Python312\\python.exe",
            &env(None, None),
        )
        .unwrap();
        assert_eq!(absolute.origin, ExecutableOrigin::LocalAbsolute);
        assert_eq!(absolute.resolved_path, PathBuf::from("C:\\Python312\\python.exe"));

        assert_eq!(
            resolve_executable_with(&ops, root, "..\\outside.exe", &env(None, None))
                .unwrap_err()
                .kind,
            PathErrorKind::EscapesPackage
        );
        assert_eq!(
            resolve_executable_with(&ops, root, ".\\escape.exe", &env(None, None))
                .unwrap_err()
                .kind,
            PathErrorKind::ReparsePointEscape
        );
        assert_eq!(
            resolve_executable_with(&ops, root, "C:\\missing.exe", &env(None, None))
                .unwrap_err()
                .kind,
            PathErrorKind::NotFound
        );
        // Relative path resolving to a directory is not an executable.
        assert_eq!(
            resolve_executable_with(&ops, root, ".venv/Scripts", &env(None, None))
                .unwrap_err()
                .kind,
            PathErrorKind::NotFile
        );
    }

    #[test]
    fn bare_program_search_uses_only_path_and_pathext_never_package_or_cwd() {
        let mut ops = MockOps::default();
        ops.root("C:\\pkg");
        ops.file("C:\\pkg\\tool.exe");
        ops.dir("C:\\bin");
        ops.file("C:\\bin\\tool.EXE");
        ops.dir("C:\\bin2");
        ops.file("C:\\bin2\\script.cmd");
        ops.file("C:\\bin2\\node.exe");

        let root = Path::new("C:\\pkg");

        // Even though tool.exe exists in the package root, a bare name is not
        // searched there.
        let err = resolve_executable_with(&ops, root, "tool.exe", &env(Some("C:\\empty"), Some(".EXE")))
            .unwrap_err();
        assert_eq!(err.kind, PathErrorKind::BareProgramNotFound);

        // Relative PATH entries such as "." or "bin" are not treated as an
        // implicit cwd/package search.
        let err = resolve_executable_with(&ops, root, "tool", &env(Some(".;relative"), Some(".EXE")))
            .unwrap_err();
        assert_eq!(err.kind, PathErrorKind::BareProgramNotFound);

        let resolved = resolve_executable_with(
            &ops,
            root,
            "tool",
            &env(Some("C:\\missing;C:\\bin"), Some(".CMD;.EXE")),
        )
        .unwrap();
        assert_eq!(resolved.origin, ExecutableOrigin::BareName);
        assert_eq!(resolved.resolved_path, PathBuf::from("C:\\bin\\tool.EXE"));

        let explicit_entry = resolve_executable_with(
            &ops,
            root,
            "tool.EXE",
            &env(Some("C:\\pkg"), Some(".EXE")),
        )
        .unwrap();
        assert_eq!(explicit_entry.resolved_path, PathBuf::from("C:\\pkg\\tool.exe"));

        // Default PATHEXT is used when the variable is absent.
        let default_ext = resolve_executable_with(
            &ops,
            root,
            "tool",
            &env(Some("C:\\bin"), None),
        )
        .unwrap();
        assert_eq!(default_ext.resolved_path, PathBuf::from("C:\\bin\\tool.EXE"));

        let node = resolve_executable_with(
            &ops,
            root,
            "node",
            &env(Some("C:\\bin2"), Some(".EXE")),
        )
        .unwrap();
        assert_eq!(node.resolved_path, PathBuf::from("C:\\bin2\\node.exe"));

        let script = resolve_executable_with(
            &ops,
            root,
            "script",
            &env(Some("C:\\bin2"), Some(".CMD;.EXE")),
        )
        .unwrap();
        assert_eq!(script.resolved_path, PathBuf::from("C:\\bin2\\script.cmd"));
    }
}
