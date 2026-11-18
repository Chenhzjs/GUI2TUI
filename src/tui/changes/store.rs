//! Explicitly attached private archive. Never selects an application or dispatches.
use super::experience::Experience;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{File, OpenOptions},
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
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        let lock = options
            .open(PathBuf::from(lock_name))
            .map_err(|e| e.to_string())?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            .map_err(|e| format!("Relation archive already in use or lock unavailable: {e}"))?;
        let memory = match File::open(&path) {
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
        File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
        self.last = bytes;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restart_lock_context_and_corruption_preserve_archive() {
        let dir = tempfile::tempdir().unwrap();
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
