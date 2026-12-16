//! The session is private to the running project. Readers open a complete
//! snapshot or the previous one, even when a build and a check overlap.
use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempDir};

pub fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(
        &fs::read(path).with_context(|| format!("open {}", path.display()))?,
    )?)
}

pub fn write(path: &Path, data: &impl Serialize) -> Result<()> {
    let mut staged = NamedTempFile::new_in(path.parent().context("no session directory")?)?;
    {
        let mut writer = BufWriter::new(staged.as_file_mut());
        serde_json::to_writer(&mut writer, data)?;
        writer.flush()?;
    }
    persist(staged, path)?;
    Ok(())
}

pub fn persist(mut staged: NamedTempFile, path: &Path) -> Result<File> {
    // On Windows a reader can temporarily deny delete sharing. Retry the
    // same atomic rename without removing the last complete report.
    let mut delays = [2, 4, 8, 16, 32, 64].into_iter();
    loop {
        let error = match staged.persist(path) {
            Ok(file) => return Ok(file),
            Err(error) => error,
        };
        if cfg!(windows)
            && matches!(error.error.raw_os_error(), Some(5 | 32 | 33))
            && let Some(ms) = delays.next()
        {
            staged = error.file;
            std::thread::sleep(std::time::Duration::from_millis(ms));
        } else {
            return Err(error.error).with_context(|| format!("publish {}", path.display()));
        }
    }
}

pub fn bounded(message: &str, limit: usize) -> String {
    let mut chars = message.chars();
    let mut short: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        short.push('…')
    }
    short
}

pub struct Session {
    pub dir: TempDir,
    _lock: Exclusive,
}

struct Exclusive(File);

impl Drop for Exclusive {
    fn drop(&mut self) {
        // A concurrently spawned child may still hold a duplicate until exec.
        let _ = self.0.unlock();
    }
}

impl Session {
    pub fn create(base: &Path) -> Result<Self> {
        fs::create_dir_all(base)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(base.join("live"))?;
        lock.try_lock()
            .context("a Recast session already owns this project. Try cargo recast status")?;
        let lock = Exclusive(lock);
        let pointer = base.join("current");
        let old: String = if pointer.is_file() {
            read(&pointer)?
        } else {
            String::new()
        };
        if !old.is_empty()
            && let Ok(path) = owned(base, &old)
            && path.is_dir()
        {
            fs::remove_dir_all(path)?;
        }
        let mut scratch = tempfile::Builder::new();
        scratch.prefix("session-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            scratch.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = scratch.tempdir_in(base)?;
        write(&pointer, &dir.path().file_name().unwrap().to_string_lossy())?;
        Ok(Self { dir, _lock: lock })
    }

    pub fn active(base: &Path) -> Result<PathBuf> {
        let lock = File::open(base.join("live"))
            .context("no session. Start cargo recast in the main checkout")?;
        ensure!(
            owner_running(lock)?,
            "session stopped. Start cargo recast in the main checkout"
        );
        owned(base, &read::<String>(&base.join("current"))?)
    }
}

fn owner_running(lock: File) -> std::io::Result<bool> {
    match lock.try_lock_shared() {
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
        Ok(()) => {
            // Closing our handle alone can leave the probe locked until a
            // concurrently spawned child execs. A new owner may start now.
            lock.unlock()?;
            Ok(false)
        }
    }
}

fn owned(base: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        name.starts_with("session-") && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
        "session is still starting"
    );
    Ok(base.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lock_excludes_other_writers_and_cleanup_is_scoped() {
        let temp = TempDir::new().unwrap();
        let base = temp.path();
        assert!(Session::active(base).is_err());
        let first = Session::create(base).unwrap();
        assert_eq!(Session::active(base).unwrap(), first.dir.path());
        assert!(Session::create(base).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                first.dir.path().metadata().unwrap().permissions().mode() & 0o077,
                0
            );
        }
        let stale = first.dir.keep();
        drop(first._lock);
        assert!(Session::active(base).is_err());
        let second = Session::create(base).unwrap();
        assert!(!stale.exists());
        let current = second.dir.path().to_owned();
        drop(second);
        assert!(!current.exists());
        for invalid in ["", "foo", "session-../xyz", "session-thing\\other"] {
            assert!(owned(base, invalid).is_err());
        }
    }

    #[test]
    #[cfg(unix)]
    fn probing_a_stopped_session_releases_inherited_descriptors() {
        let temp = TempDir::new().unwrap();
        let probe = File::create_new(temp.path().join("live")).unwrap();
        // A child spawned on another thread can keep a copy until exec.
        let inherited = probe.try_clone().unwrap();
        assert!(!owner_running(probe).unwrap());
        let session = Session::create(temp.path()).unwrap();
        drop(inherited);
        assert_eq!(Session::active(temp.path()).unwrap(), session.dir.path());
    }

    #[test]
    fn atomically_replace_and_limit_output() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("message");
        write(&path, &4).unwrap();
        write(&path, &5).unwrap();
        assert_eq!(read::<usize>(&path).unwrap(), 5);
        assert_eq!(bounded("ミラー", 2), "ミラ…");
        assert_eq!(bounded("a", 1), "a");
    }

    #[test]
    fn a_persistent_publish_error_keeps_the_destination_and_drops_the_tempfile() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("status.json");
        fs::create_dir(&path).unwrap();
        let marker = path.join("original");
        fs::write(&marker, b"intact").unwrap();
        let error = write(&path, &42).unwrap_err();
        assert!(error.to_string().contains("status.json"), "{error}");
        assert_eq!(fs::read(marker).unwrap(), b"intact");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    #[cfg(windows)]
    fn a_reader_can_briefly_block_replacing_a_report() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("status.json");
        write(&path, &41).unwrap();
        let reader = File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let denied = NamedTempFile::new_in(dir.path())
            .unwrap()
            .persist(&path)
            .unwrap_err();
        assert!(
            matches!(denied.error.raw_os_error(), Some(5 | 32 | 33)),
            "{denied}"
        );
        drop(denied);
        assert_eq!(read::<u32>(&path).unwrap(), 41);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                drop(reader);
            });
            write(&path, &42).unwrap();
        });
        assert_eq!(read::<u32>(&path).unwrap(), 42);
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }
}
