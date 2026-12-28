//! Where the app keeps registry credentials: the system keychain, or, under test, an in-memory
//! store with its own index file so no test ever reads or writes the user's real credentials.

use std::sync::Arc;

use skie_podman::{
    Result,
    registry::{Credentials, SecretStore},
};

/// A shared, type-erased secret store (the real keychain, or the test one).
#[derive(Clone)]
pub struct Store(Arc<dyn SecretStore>);

impl SecretStore for Store {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        self.0.set(account, secret)
    }

    fn get(&self, account: &str) -> Result<Option<String>> {
        self.0.get(account)
    }

    fn delete(&self, account: &str) -> Result<()> {
        self.0.delete(account)
    }
}

/// Where SSH passwords and key passphrases are remembered. Under test, in memory.
pub fn ssh_secrets() -> Arc<dyn SecretStore> {
    #[cfg(test)]
    {
        static STORE: std::sync::OnceLock<Store> = std::sync::OnceLock::new();
        let store = || Store(Arc::new(skie_podman::registry::MemoryStore::default()));
        Arc::new(STORE.get_or_init(store).clone())
    }
    #[cfg(not(test))]
    Arc::new(skie_podman::ssh_secrets())
}

/// The credentials every part of the app uses (Registries page, pulls, pushes).
pub fn credentials() -> Credentials<Store> {
    #[cfg(test)]
    if let Some((index, store)) = TEST_STORE.get() {
        return Credentials::new(index.clone(), store.clone());
    }
    // A test that gets here forgot `open_skie`/`init_app`, and would write to the user's real
    // keychain and `~/.skie/registries.json`.
    #[cfg(test)]
    #[allow(
        clippy::panic,
        reason = "fails the test that would otherwise touch the real keychain"
    )]
    {
        panic!(
            "tests must call keychain::use_memory_store() (init_app does) before using credentials"
        );
    }
    #[cfg(not(test))]
    Credentials::new(
        skie_podman::registry::default_index_path(),
        Store(Arc::new(skie_podman::registry::KeyringStore)),
    )
}

#[cfg(test)]
static TEST_STORE: std::sync::OnceLock<(std::path::PathBuf, Store)> = std::sync::OnceLock::new();

/// Redirects [`credentials`] to an in-memory store and an index file in this process's own temp
/// directory. The first call wins; later ones (every test calls it) are no-ops.
#[cfg(test)]
pub fn use_memory_store() {
    TEST_STORE.get_or_init(|| {
        let dir =
            std::env::temp_dir().join(format!("skie-test-credentials-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the test credentials directory");
        (
            dir.join("registries.json"),
            Store(Arc::new(skie_podman::registry::MemoryStore::default())),
        )
    });
}
