use std::{
    env, fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

const LIMIT: usize = 8 * 1024 * 1024;

/// One-way, app-defined checkpoints for isolated previews. A normal Cargo
/// launch has neither a live session nor a preview, so all calls are inert.
pub struct Session {
    pub(super) live: Option<PathBuf>,
    pub(super) preview: Option<PathBuf>,
}

impl Session {
    pub fn current() -> Self {
        Self {
            live: env::var_os("RECAST_SESSION").map(Into::into),
            preview: env::var_os("RECAST_PREVIEW").map(Into::into),
        }
    }

    /// A preview should use private saves and avoid external side effects.
    pub fn is_preview(&self) -> bool {
        self.preview.is_some()
    }

    /// Returns the host's chosen bytes only for a preview started with
    /// `--from-live`. Decode and validate them in the application.
    pub fn restore(&self) -> io::Result<Option<Vec<u8>>> {
        let Some(dir) = &self.preview else {
            return Ok(None);
        };
        let path = dir.join("state");
        if !path.try_exists()? {
            return Ok(None);
        }
        let bytes = fs::read(path)?;
        validate(&bytes)?;
        Ok(Some(bytes))
    }

    /// Call from a safe point in the main loop. Only encode when a preview
    /// requests state. One checkpoint serves all current requests.
    /// Export at most 8 MiB and omit secrets, handles and external resources.
    pub fn offer(&self, encode: impl FnOnce() -> Vec<u8>) -> io::Result<usize> {
        let Some(dir) = &self.live else { return Ok(0) };
        let mut pending = Vec::new();
        for entry in fs::read_dir(dir.join("requests"))? {
            let path = entry?.path();
            if path.join("request").is_file() && !path.join("state").exists() {
                pending.push(path);
            }
        }
        if pending.is_empty() {
            return Ok(0);
        }
        let bytes = encode();
        validate(&bytes)?;
        let mut sent = 0;
        for dest in pending {
            match send(&dest, &bytes) {
                Ok(()) => sent += 1,
                // A preview can be cancelled during encoding.
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(sent)
    }
}

fn send(dir: &Path, state: &[u8]) -> io::Result<()> {
    let temp = dir.join("state.tmp");
    fs::write(&temp, state)?;
    fs::rename(temp, dir.join("state"))
}

fn validate(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > LIMIT {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "checkpoint exceeds 8 MiB",
        ));
    }
    Ok(())
}
