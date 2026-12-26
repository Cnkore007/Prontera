//! Owner-only filesystem permissions for server data, RSA keys and SQLite files.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SERIAL: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
const UNIX_NOFOLLOW: i32 = 0x0002_0000;
#[cfg(target_os = "linux")]
const UNIX_NONBLOCK: i32 = 0x0000_0800;
#[cfg(target_os = "linux")]
const UNIX_DIRECTORY: i32 = 0x0001_0000;
#[cfg(target_os = "macos")]
const UNIX_NOFOLLOW: i32 = 0x0000_0100;
#[cfg(target_os = "macos")]
const UNIX_NONBLOCK: i32 = 0x0000_0004;
#[cfg(target_os = "macos")]
const UNIX_DIRECTORY: i32 = 0x0010_0000;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
const UNIX_NOFOLLOW: i32 = 0;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
const UNIX_NONBLOCK: i32 = 0;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
const UNIX_DIRECTORY: i32 = 0;

#[cfg(unix)]
extern "C" {
    fn geteuid() -> u32;
    fn fchmod(fd: i32, mode: u32) -> i32;
}

#[cfg(windows)]
mod windows;

/// Creates `path` and removes every group/other permission. On Unix the final mode is 0700.
/// Existing symlinks, special files and files owned by another user are refused.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    restrict(path, true)
}

/// Creates an empty owner-only file when missing, and tightens an existing file.
/// Symlinks and special files are never opened or chmodded.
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

/// Atomically replaces `path` with owner-only contents. An existing link or special file is
/// rejected rather than replaced; the temporary file is always created with `create_new`.
pub fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        ensure_private_dir(parent)?;
    }
    verify_target(path, false, true)?;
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
        // Recheck immediately before replacement. `rename` replaces a directory entry rather
        // than following it, so a last-moment symlink cannot redirect the write.
        verify_target(path, false, true)?;
        fs::rename(&temporary, path)?;
        restrict(path, false)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn invalid_file(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} is not a regular file or directory", path.display()),
    )
}

fn verify_target(path: &Path, directory: bool, allow_missing: bool) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if if directory {
        !metadata.file_type().is_dir()
    } else {
        !metadata.file_type().is_file()
    } {
        return Err(invalid_file(path));
    }
    verify_owner(&metadata, path)
}

fn create_private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(UNIX_NOFOLLOW);
    }
    options.open(path)
}

#[cfg(unix)]
fn verify_owner(metadata: &fs::Metadata, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: `geteuid` has no arguments or memory-safety preconditions.
    if metadata.uid() == unsafe { geteuid() } {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not owned by the current user", path.display()),
        ))
    }
}

#[cfg(windows)]
fn verify_owner(_metadata: &fs::Metadata, path: &Path) -> io::Result<()> {
    windows::verify_owner(path)
}

#[cfg(not(any(unix, windows)))]
fn verify_owner(_metadata: &fs::Metadata, _path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn restrict(path: &Path, directory: bool) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    verify_target(path, directory, false)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(UNIX_NOFOLLOW | UNIX_NONBLOCK);
    if directory {
        options.custom_flags(UNIX_DIRECTORY);
    }
    // Open first and operate on the verified descriptor, so chmod cannot follow a link swapped
    // in after the path check.
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if if directory {
        !metadata.is_dir()
    } else {
        !metadata.is_file()
    } {
        return Err(invalid_file(path));
    }
    verify_owner(&metadata, path)?;
    let mode = if directory { 0o700 } else { 0o600 };
    // SAFETY: `file` is a live descriptor and the mode is valid.
    let result = unsafe { fchmod(file.as_raw_fd(), mode) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn restrict(path: &Path, directory: bool) -> io::Result<()> {
    verify_target(path, directory, false)?;
    windows::restrict(path, directory)
}

#[cfg(not(any(unix, windows)))]
fn restrict(path: &Path, directory: bool) -> io::Result<()> {
    verify_target(path, directory, false)?;
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "owner-only file permissions are unsupported on this platform",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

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

    #[test]
    fn links_and_directories_are_refused_without_touching_their_targets() {
        let root = fixture("unsafe");
        let _ = fs::remove_dir_all(&root);
        ensure_private_dir(&root).unwrap();
        let outside = root.join("outside");
        fs::write(&outside, b"untouched").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o644)).unwrap();
        let link = root.join("secret.pem");
        symlink(&outside, &link).unwrap();

        assert!(ensure_private_file(&link).is_err());
        assert!(restrict_private_file_if_exists(&link).is_err());
        assert!(write_private_file_atomic(&link, b"replacement").is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"untouched");
        assert_eq!(
            fs::metadata(&outside).unwrap().permissions().mode() & 0o777,
            0o644
        );

        let directory = root.join("not-a-file");
        fs::create_dir(&directory).unwrap();
        assert!(ensure_private_file(&directory).is_err());
        assert!(restrict_private_file_if_exists(&directory).is_err());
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
