//! Atomic file writes and an exclusive cross-process lock, translated from
//! grokcli's `fsutil.py`. grokcli's lock uses `fcntl` and is a no-op on
//! Windows; this one uses `File::lock`, which works everywhere.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::auth::oauth::{hex, random_bytes};
use crate::errors::{Error, Result};

/// Writes `data` to a temp file beside `path`, flushes it to disk, then
/// renames it over `path`, so a crash never leaves a half-written file.
pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| Error::general(format!("Could not create {}: {e}", parent.display())))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = path.with_file_name(format!(
        "{name}.part.{}.{}",
        std::process::id(),
        hex(&random_bytes::<8>())
    ));
    let written = File::create(&temp)
        .and_then(|mut file| {
            file.write_all(data)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written.map_err(|e| Error::general(format!("Could not write {}: {e}", path.display())))
}

/// Held for as long as the value lives; dropping it releases the lock.
pub struct FileLock {
    _file: File,
}

pub fn file_lock(lock_path: &PathBuf) -> Result<FileLock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)
        .map_err(|e| Error::general(format!("Could not open {}: {e}", lock_path.display())))?;
    file.lock()
        .map_err(|e| Error::general(format!("Could not lock {}: {e}", lock_path.display())))?;
    Ok(FileLock { _file: file })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("gpt-image-fsutil-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_replace_the_file_and_leave_no_temp_files() {
        let dir = temp_dir("write");
        let path = dir.join("a.txt");
        atomic_write(&path, b"one").unwrap();
        atomic_write(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn the_lock_serialises_two_holders() {
        let path = temp_dir("lock").join("x.lock");
        let held = file_lock(&path).unwrap();
        let other = {
            let path = path.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                let _lock = file_lock(&path).unwrap();
                started.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
        assert!(other.join().unwrap() >= Duration::from_millis(250));
    }
}
