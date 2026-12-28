use crate::{Client, Error as PodmanError, SshConnection};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;

const VERSION: u8 = 1;
#[cfg(test)]
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Saved SSH engines. Passwords and private-key contents are never stored here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteEngines {
    connections: BTreeMap<String, SshConnection>,
    default: Option<String>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct DiskFormat {
    version: u8,
    #[serde(default)]
    connections: BTreeMap<String, SshConnection>,
    #[serde(default)]
    default: Option<String>,
}

impl RemoteEngines {
    /// Shared saved-connection file. It contains endpoints and key paths, never key contents.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        crate::home_dir().map(|home| home.join(".skie/connections.json"))
    }

    /// Read saved endpoints. A missing file is an empty collection.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or contains invalid JSON, an unsupported
    /// version, invalid endpoints, or a default that is not saved.
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let disk: DiskFormat = serde_json::from_str(&text).map_err(invalid_data)?;
        if disk.version != VERSION {
            return Err(invalid_data(format!(
                "unsupported remote-engine file version {}",
                disk.version
            )));
        }
        for (name, connection) in &disk.connections {
            if name != &connection.name {
                return Err(invalid_data(format!(
                    "remote-engine key {name:?} does not match its name"
                )));
            }
            connection.validate().map_err(invalid_data)?;
        }
        if let Some(default) = &disk.default
            && !disk.connections.contains_key(default)
        {
            return Err(invalid_data(format!(
                "default remote engine {default:?} is not saved"
            )));
        }
        Ok(Self {
            connections: disk.connections,
            default: disk.default,
        })
    }

    /// Atomically save endpoints without passwords or private-key contents.
    ///
    /// # Errors
    /// Returns an error if the update lock, parent directory, temporary file, sync, or rename fails.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let _lock = UpdateLock::acquire(path)?;
        self.save_unlocked(path)
    }

    /// Reload, change and atomically save the latest file while holding its update lock.
    /// This prevents one app from replacing entries another app wrote since startup.
    ///
    /// # Errors
    /// Returns an error if locking, loading, the update, or saving fails.
    pub fn update(
        path: &Path,
        update: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        let _lock = UpdateLock::acquire(path)?;
        let mut latest = Self::load(path)?;
        update(&mut latest)?;
        latest.save_unlocked(path)?;
        Ok(latest)
    }

    fn save_unlocked(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let disk = DiskFormat {
            version: VERSION,
            connections: self.connections.clone(),
            default: self.default.clone(),
        };
        let json = serde_json::to_string_pretty(&disk).map_err(invalid_data)? + "\n";
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(json.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    #[must_use]
    pub fn connections(&self) -> Vec<SshConnection> {
        self.connections.values().cloned().collect()
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SshConnection> {
        self.connections.get(name)
    }

    #[must_use]
    pub fn default_connection(&self) -> Option<&SshConnection> {
        self.default
            .as_deref()
            .and_then(|name| self.connections.get(name))
    }

    #[must_use]
    pub fn default_name(&self) -> Option<&str> {
        self.default.as_deref()
    }

    /// Add or replace one endpoint without changing the startup default.
    ///
    /// # Errors
    /// Returns an error if the endpoint fails SSH field validation.
    pub fn upsert(&mut self, connection: SshConnection) -> Result<(), PodmanError> {
        connection.validate()?;
        self.connections.insert(connection.name.clone(), connection);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> Option<SshConnection> {
        let removed = self.connections.remove(name);
        if self.default.as_deref() == Some(name) {
            self.default = None;
        }
        removed
    }

    /// Choose the startup endpoint, or `None` for local discovery.
    ///
    /// # Errors
    /// Returns an error if `name` is not in the saved collection.
    pub fn set_default(&mut self, name: Option<&str>) -> Result<(), PodmanError> {
        if let Some(name) = name
            && !self.connections.contains_key(name)
        {
            return Err(PodmanError::Protocol(format!(
                "remote engine {name:?} is not saved"
            )));
        }
        self.default = name.map(str::to_owned);
        Ok(())
    }

    pub fn client(&self, name: &str) -> Option<Arc<Client>> {
        self.get(name)
            .cloned()
            .and_then(|connection| Client::over_ssh(connection).ok())
            .map(Arc::new)
    }
}

struct UpdateLock {
    // Closing this handle releases the OS lock, including during process termination.
    _file: fs::File,
}

impl UpdateLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("remote-engines.json");
        let lock_path = path.with_file_name(format!(".{name}.lock"));
        let started = Instant::now();
        loop {
            let mut options = fs::OpenOptions::new();
            options.read(true).write(true).create(true);
            #[cfg(unix)]
            options.mode(0o600);
            let file = options.open(&lock_path)?;
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(fs::TryLockError::WouldBlock) => {
                    if started.elapsed() > Duration::from_secs(10) {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "timed out waiting for the connection-file lock {}",
                                lock_path.display()
                            ),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn invalid_data(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn connection(name: &str) -> SshConnection {
        SshConnection {
            name: name.into(),
            host: format!("{name}.example.test"),
            user: "podman".into(),
            port: 2222,
            identity_file: Some("keys/id_ed25519".into()),
        }
    }

    #[test]
    fn saved_connections_round_trip_and_track_a_default() {
        let path = std::env::temp_dir().join(format!(
            "skie-remote-engines-{}-{}.json",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut saved = RemoteEngines::default();
        saved.upsert(connection("beta")).unwrap();
        saved.upsert(connection("alpha")).unwrap();
        saved.set_default(Some("beta")).unwrap();
        saved.save(&path).unwrap();

        let loaded = RemoteEngines::load(&path).unwrap();
        assert_eq!(loaded, saved);
        assert_eq!(loaded.connections()[0].name, "alpha");
        assert_eq!(loaded.default_name(), Some("beta"));
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("private-key-data")
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn missing_files_are_empty_and_invalid_defaults_are_rejected() {
        let path = std::env::temp_dir().join(format!(
            "skie-missing-remote-engines-{}.json",
            std::process::id()
        ));
        assert_eq!(
            RemoteEngines::load(&path).unwrap(),
            RemoteEngines::default()
        );

        let mut saved = RemoteEngines::default();
        saved.upsert(connection("alpha")).unwrap();
        assert!(saved.set_default(Some("missing")).is_err());
        saved.remove("alpha");
        assert_eq!(saved.default_name(), None);
    }

    #[test]
    fn malformed_files_are_not_silently_replaced() {
        let path = std::env::temp_dir().join(format!(
            "skie-invalid-remote-engines-{}.json",
            std::process::id()
        ));
        fs::write(&path, "{not json").unwrap();
        assert_eq!(
            RemoteEngines::load(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "{not json");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn concurrent_updates_reload_and_retain_every_connection() {
        let path = std::env::temp_dir().join(format!(
            "skie-concurrent-remote-engines-{}.json",
            std::process::id()
        ));
        let lock_path = path.with_file_name(format!(
            ".{}.lock",
            path.file_name().unwrap().to_string_lossy()
        ));
        // A crashed process can leave the file, but never an OS lock tied to its closed handle.
        fs::write(&lock_path, "stale").unwrap();
        let path = Arc::new(path);
        let workers: Vec<_> = (0..8)
            .map(|index| {
                let path = Arc::clone(&path);
                std::thread::spawn(move || {
                    RemoteEngines::update(&path, |engines| {
                        engines
                            .upsert(connection(&format!("engine-{index}")))
                            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
                    })
                    .unwrap();
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(RemoteEngines::load(&path).unwrap().connections().len(), 8);
        fs::remove_file(path.as_path()).unwrap();
        fs::remove_file(lock_path).unwrap();
    }
}
