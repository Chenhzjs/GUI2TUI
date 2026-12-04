//! Explicitly attached private archive. Never selects an application or dispatches.
use super::experience::Experience;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    version: String,
    context: String,
    memory: Value,
}
pub(super) struct Store {
    path: PathBuf,
    context: String,
    _lock: File,
    last: Vec<u8>,
}
impl Store {
    pub(super) fn open(path: &Path, context: &str) -> Result<(Self, Experience), String> {
        if context.trim().is_empty() || context.len() > 1024 {
            return Err("Explicit nonempty relation context required".into());
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = parent
            .canonicalize()
            .map_err(|e| e.to_string())?
            .join(path.file_name().ok_or("Archive filename required")?);
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err("Relation archive must not be a symlink".into());
        }
        let mut lock_name = path.as_os_str().to_os_string();
        lock_name.push(".lock");
        let lock = lock_archive(Path::new(&lock_name))
            .map_err(|e| format!("Relation archive already in use or lock unavailable: {e}"))?;
        #[cfg(unix)]
        let archive = File::open(&path);
        #[cfg(windows)]
        let archive = crate::runtime::windows_files::open_private_file(&path, false);
        let memory = match archive {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(16 * 1024 * 1024 + 4097)
                    .read_to_end(&mut bytes)
                    .map_err(|e| e.to_string())?;
                if bytes.len() > 16 * 1024 * 1024 + 4096 {
                    return Err("Archive exceeds limit; no partial import".into());
                }
                let archive: Archive = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("Invalid archive; preserved without overwrite: {e}"))?;
                if archive.version != "gui2tui.relation-store.v1" || archive.context != context {
                    return Err(
                        "Archive version/context mismatch; use a separately qualified archive"
                            .into(),
                    );
                }
                Experience::parse(archive.memory)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Experience::default(),
            Err(e) => return Err(e.to_string()),
        };
        Ok((
            Self {
                path,
                context: context.into(),
                _lock: lock,
                last: vec![],
            },
            memory,
        ))
    }
    pub(super) fn save(&mut self, memory: Value) -> Result<(), String> {
        Experience::parse(memory.clone())?; // shared schema and hard size bound
        let bytes = serde_json::to_vec(&Archive {
            version: "gui2tui.relation-store.v1".into(),
            context: self.context.clone(),
            memory,
        })
        .map_err(|e| e.to_string())?;
        if bytes == self.last {
            return Ok(());
        }
        let parent = self.path.parent().unwrap();
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        file.write_all(&bytes)
            .and_then(|_| file.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        file.persist(&self.path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
        self.last = bytes;
        Ok(())
    }
}

#[cfg(unix)]
fn lock_archive(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
    Ok(file)
}

#[cfg(windows)]
fn lock_archive(path: &Path) -> std::io::Result<File> {
    use crate::runtime::windows_files::{
        create_private_file, open_private_file, verify_private_dir,
    };
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx},
        System::IO::OVERLAPPED,
    };

    verify_private_dir(path.parent().expect("absolute archive lock path"))?;
    let file = match create_private_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            open_private_file(path, true)
        }
        created => created,
    }?;
    let mut operation = OVERLAPPED::default();
    // SAFETY: The handle and zero-offset operation are valid through the nonblocking call.
    let locked = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut operation,
        )
    };
    if locked == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restart_lock_context_and_corruption_preserve_archive() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let path = {
            let private = dir.path().join("private");
            crate::runtime::windows_files::create_private_dir(&private).unwrap();
            private.join("relations.json")
        };
        #[cfg(unix)]
        let path = dir.path().join("relations.json");
        let (mut store, _) = Store::open(&path, "fixture-v1").unwrap();
        store
            .save(serde_json::to_value(Experience::default()).unwrap())
            .unwrap();
        assert!(Store::open(&path, "fixture-v1").is_err());
        drop(store);
        assert!(Store::open(&path, "fixture-v2").is_err());
        let (store, memory) = Store::open(&path, "fixture-v1").unwrap();
        assert!(memory.observations.is_empty());
        drop(store);
        std::fs::write(&path, b"broken").unwrap();
        assert!(Store::open(&path, "fixture-v1").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
    }
}
