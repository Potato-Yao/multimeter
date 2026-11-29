//! Detection for the runtime DirectX Shader Compiler shared library.
//!
//! The DLL is only meaningful on Windows. Detection checks the locations that
//! the Windows loader uses for a bare `dxcompiler.dll` import. It deliberately
//! only checks for file presence instead of loading the library, because
//! loading an arbitrary DLL would execute code in an elevated process.

#[cfg(windows)]
const DXC_DLL_NAME: &str = "dxcompiler.dll";

#[cfg(windows)]
#[allow(dead_code)] // consumed by the machine info probe added next
pub(crate) fn has_dxcompiler_dll() -> bool {
    use std::env;
    use std::path::PathBuf;

    let mut directories = Vec::new();
    if let Ok(executable) = env::current_exe()
        && let Some(parent) = executable.parent()
    {
        directories.push(parent.to_path_buf());
    }
    if let Ok(current_dir) = env::current_dir() {
        directories.push(current_dir);
    }
    if let Some(system_root) = env::var_os("SystemRoot") {
        let system_root = PathBuf::from(system_root);
        directories.push(system_root.join("System32"));
        directories.push(system_root);
    }
    if let Some(path) = env::var_os("PATH") {
        directories.extend(env::split_paths(&path));
    }

    contains_file(directories, DXC_DLL_NAME)
}

#[cfg(not(windows))]
#[allow(dead_code)] // consumed by the machine info probe added next
pub(crate) fn has_dxcompiler_dll() -> bool {
    false
}

#[cfg(any(windows, test))]
fn contains_file(
    directories: impl IntoIterator<Item = std::path::PathBuf>,
    file_name: &str,
) -> bool {
    directories
        .into_iter()
        .any(|directory| directory.join(file_name).is_file())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{contains_file, has_dxcompiler_dll};

    #[test]
    fn finds_files_in_candidate_directories() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

        assert!(contains_file([manifest_dir.clone()], "Cargo.toml"));
        assert!(!contains_file(
            [manifest_dir],
            "multimeter-test-file-that-does-not-exist.dll"
        ));
    }

    #[test]
    fn detects_dxcompiler_dll_without_panicking() {
        let _ = has_dxcompiler_dll();
    }
}
