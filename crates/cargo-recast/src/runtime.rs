//! A separate child runs the user's main on its main thread. Only our two
//! no-argument C entry points cross this boundary. All user types and Rust
//! function pointers belong to the same rustc build of recast_resident.
use anyhow::{Context, Result, ensure};
use libloading::{Library, Symbol};
use std::{
    env,
    ffi::OsString,
    fs,
    path::Path,
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

use crate::{
    compiler::{self, Plan},
    disk,
};

const RUN: &str = "_CARGO_RECAST_RUN";
const TICK: Duration = Duration::from_millis(8);
const LIB_PATH: &str = if cfg!(windows) {
    "PATH"
} else if cfg!(target_os = "macos") {
    "DYLD_LIBRARY_PATH"
} else {
    "LD_LIBRARY_PATH"
};

// Each process has its own parent-held lease, including private previews.
pub struct App {
    pub child: Child,
    _lease: fs::File,
}
impl Drop for App {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl App {
    pub fn start(
        plan: &Plan,
        dir: &Path,
        args: &[OsString],
        preview: Option<&Path>,
    ) -> Result<Self> {
        let paths = env::var_os(LIB_PATH).unwrap_or_default();
        let mut cmd = Command::new(env::current_exe()?);
        cmd.args(args).env(RUN, dir).env(
            LIB_PATH,
            env::join_paths(
                [dir.to_owned(), plan.libdir.clone()]
                    .into_iter()
                    .chain(env::split_paths(&paths)),
            )?,
        );
        if let Some(folder) = preview {
            cmd.env("RECAST_PREVIEW", folder)
                .env_remove("RECAST_SESSION");
        } else {
            cmd.env("RECAST_SESSION", dir).env_remove("RECAST_PREVIEW");
        }
        let lease = fs::File::create_new(preview.unwrap_or(dir).join("owner"))?;
        lease.try_lock()?;
        Ok(Self {
            child: cmd.spawn().context("start application")?,
            _lease: lease,
        })
    }

    // Wait for this specific ticket. A suspended app can still commit the
    // library once it resumes, so a timeout cannot be treated as a rejection.
    pub fn activate(&mut self, dir: &Path, id: u64, cancel: &AtomicBool) -> Result<Option<String>> {
        let response = dir.join(format!("response-{id}"));
        let listener = dir.join("listener");
        disk::write(&dir.join("update"), &id)?;
        while !response.try_exists()? {
            ensure!(!cancel.load(Ordering::Acquire), "activation cancelled");
            ensure!(
                self.child.try_wait()?.is_none(),
                "application exited while activating"
            );
            if listener.try_exists()? {
                let lease = fs::File::open(&listener)?;
                ensure!(
                    matches!(lease.try_lock_shared(), Err(fs::TryLockError::WouldBlock)),
                    "the application's reload listener stopped during activation"
                );
            }
            thread::sleep(TICK);
        }
        let error: Option<String> = disk::read(&response)?;
        let _ = fs::remove_file(response);
        Ok(error)
    }
}

// The first report is published by atomic rename after accepted.json and
// contains this child's PID. The lease thread handles a lost parent.
fn await_status(dir: &Path) -> Result<()> {
    let status = dir.join("status.json");
    while !status.try_exists()? {
        thread::sleep(TICK);
    }
    Ok(())
}

pub fn run() -> Result<Option<bool>> {
    let Some(path) = env::var_os(RUN) else {
        return Ok(None);
    };
    // SAFETY: this is the first operation in the single-threaded child.
    unsafe {
        env::remove_var(RUN);
    }
    let dir = Path::new(&path);
    let preview = env::var_os("RECAST_PREVIEW");
    let owner = preview
        .as_deref()
        .map(Path::new)
        .unwrap_or(dir)
        .join("owner");
    let lease = fs::File::open(owner)?;
    thread::spawn(move || {
        loop {
            if lease.try_lock_shared().is_ok() {
                // Parent disappeared without running App::drop (e.g. SIGKILL).
                std::process::exit(1);
            }
            thread::sleep(Duration::from_millis(500));
        }
    });
    let host = compiler::library(dir, "recast_boot");
    // SAFETY: a fresh child opens the host just built in our private session.
    let library = unsafe { Library::new(host) }.context("load the generated host")?;
    // SAFETY: the generator always exports this exact C signature.
    let entry: Symbol<unsafe extern "C" fn() -> bool> = unsafe { library.get(b"recast_start")? };
    if let Some(preview) = preview {
        let change = compiler::library(Path::new(&preview), "preview");
        if change.is_file() {
            install(&change)?;
        }
    } else {
        let directory = dir.to_path_buf();
        // Publish an already locked file. On a listener failure the lock
        // disappears without requiring another successful disk write.
        let marker = tempfile::NamedTempFile::new_in(dir)?;
        marker.as_file().try_lock()?;
        let listener = disk::persist(marker, &dir.join("listener"))?;
        thread::spawn(move || {
            if let Err(e) = listen(&directory) {
                eprintln!("recast: {e:#}");
            }
            drop(listener);
        });
        await_status(dir)?;
    }
    // SAFETY: the symbol belongs to this library and remains mapped.
    let success = unsafe { entry() };
    std::mem::forget(library);
    Ok(Some(success))
}

fn listen(dir: &Path) -> Result<()> {
    let update = dir.join("update");
    while dir.is_dir() {
        if update.exists() {
            let id: u64 = disk::read(&update)?;
            fs::remove_file(&update)?;
            let path = compiler::library(dir, &format!("edit_{id}"));
            let error = install(&path)
                .err()
                .map(|e| disk::bounded(&format!("{e:#}"), 450));
            disk::write(&dir.join(format!("response-{id}")), &error)?;
        }
        thread::sleep(TICK);
    }
    Ok(())
}

fn install(path: &Path) -> Result<()> {
    // SAFETY: only the local trusted compiler writes these session artifacts.
    let lib = unsafe { Library::new(path) }.context("load revision")?;
    // SAFETY: the generated entry point takes no arguments and returns nothing.
    let commit: Symbol<unsafe extern "C" fn()> = unsafe { lib.get(b"recast_commit")? };
    // SAFETY: all registration is serialized by the host and uses typed slots.
    unsafe { commit() };
    // Live callbacks and stack frames may still point at any accepted image.
    std::mem::forget(lib);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn child_waits_for_the_first_published_status() {
        let dir = tempfile::tempdir().unwrap();
        let (send, done) = mpsc::channel();
        let path = dir.path().to_owned();
        let waiter = thread::spawn(move || {
            await_status(&path).unwrap();
            send.send(()).unwrap();
        });
        thread::sleep(TICK * 10);
        assert!(done.try_recv().is_err());
        disk::write(&dir.path().join("status.json"), &"ready").unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        waiter.join().unwrap();
    }
}
