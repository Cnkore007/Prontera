//! Owner-only filesystem permissions for server data, RSA keys and SQLite files.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SERIAL: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
mod windows;

/// Creates `path` and removes every group/other permission. On Unix the final mode is 0700.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    restrict(path, true)
}

/// Creates an empty owner-only file when missing, and tightens an existing file.
pub fn ensure_private_file(path: &Path) -> io::Result<()> {
    match create_private_file(path) {
        Ok(file) => {
            drop(file);
            restrict(path, false)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => restrict(path, false),
        Err(error) => Err(error),
    }
}

/// Tightens one existing file. Missing sidecar files are ignored.
pub fn restrict_private_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => restrict(path, false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Atomically replaces `path` with owner-only contents.
pub fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        ensure_private_dir(parent)?;
    }
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        TEMP_SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let temporary = PathBuf::from(name);
    let result = (|| {
        let mut file = create_private_file(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        restrict(&temporary, false)?;
        fs::rename(&temporary, path)?;
        restrict(path, false)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn create_private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(unix)]
fn restrict(path: &Path, directory: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if directory { 0o700 } else { 0o600 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
fn restrict(path: &Path, directory: bool) -> io::Result<()> {
    windows::restrict(path, directory)
}

#[cfg(not(any(unix, windows)))]
fn restrict(_path: &Path, _directory: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "owner-only file permissions are unsupported on this platform",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ro3-private-files-{label}-{}", std::process::id()))
    }

    #[test]
    fn directories_and_files_are_owner_only_and_existing_modes_are_repaired() {
        let root = fixture("modes");
        let _ = fs::remove_dir_all(&root);
        ensure_private_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
        ensure_private_dir(&root).unwrap();
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let file = root.join("secret.pem");
        ensure_private_file(&file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
        restrict_private_file_if_exists(&file).unwrap();
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn atomic_write_replaces_the_target_and_leaves_no_temporary_file() {
        let root = fixture("atomic");
        let _ = fs::remove_dir_all(&root);
        ensure_private_dir(&root).unwrap();
        let file = root.join("secret.pem");
        write_private_file_atomic(&file, b"first").unwrap();
        write_private_file_atomic(&file, b"second").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"second");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn missing_optional_sidecar_is_ignored() {
        let root =
            std::env::temp_dir().join(format!("ro3-private-files-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        ensure_private_dir(&root).unwrap();
        restrict_private_file_if_exists(&root.join("db-wal")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
