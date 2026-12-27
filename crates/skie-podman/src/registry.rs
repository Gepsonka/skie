//! Registry credentials, image search, and authenticated pull/push.
//!
//! Secrets live in the OS keychain ([`KeyringStore`]); only the non-secret index of
//! `registry -> username` is written to `~/.skie/registries.json`. Passwords are never logged:
//! [`RegistryAuth`]'s `Debug` output redacts them, and the `X-Registry-Auth` header value is
//! passed straight to the socket without ever appearing in an error.

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use serde::{Deserialize, Serialize};

use crate::{
    client::{Client, qualify_image_ref, url_encode},
    error::{Error, Result},
};

/// Podman's `X-Registry-Auth` request header.
pub const AUTH_HEADER: &str = "X-Registry-Auth";
const KEYCHAIN_SERVICE: &str = "skie-registry";
const NETWORK_TIMEOUT: Duration = Duration::from_secs(600);

/// A username/password pair for one registry.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistryAuth {
    pub registry: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryAuth")
            .field("registry", &self.registry)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl RegistryAuth {
    /// The value of `X-Registry-Auth`: URL-safe base64 of the Docker `AuthConfig` JSON.
    #[must_use]
    pub fn header_value(&self) -> String {
        let json = serde_json::json!({
            "username": self.username,
            "password": self.password,
            "serveraddress": self.registry,
        });
        URL_SAFE.encode(json.to_string())
    }
}

/// Canonical registry host: strips scheme, path and case, and folds Docker Hub's many aliases
/// into `docker.io`.
#[must_use]
pub fn normalize_registry(input: &str) -> String {
    let s = input.trim().to_lowercase();
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(&s);
    let host = s.split('/').next().unwrap_or(s);
    match host {
        "index.docker.io" | "registry-1.docker.io" | "registry.hub.docker.com" | "docker.com" => {
            "docker.io".to_owned()
        }
        h => h.to_owned(),
    }
}

/// The registry an image reference lives on (`nginx` -> `docker.io`).
#[must_use]
pub fn registry_of(reference: &str) -> String {
    normalize_registry(&qualify_image_ref(reference))
}

/// One row of `/libpod/images/search`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SearchResult {
    pub index: String,
    /// Fully qualified, e.g. `docker.io/library/nginx`.
    pub name: String,
    pub description: String,
    pub stars: i64,
    /// `"[OK]"` for official images.
    #[serde(deserialize_with = "lenient_string")]
    pub official: String,
    #[serde(deserialize_with = "lenient_string")]
    pub automated: String,
    pub tag: String,
}

impl SearchResult {
    #[must_use]
    pub const fn is_official(&self) -> bool {
        !self.official.is_empty()
    }

    /// What to pass to a pull: the name, with the tag when the registry reported one.
    #[must_use]
    pub fn pull_reference(&self) -> String {
        if self.tag.is_empty() {
            self.name.clone()
        } else {
            format!("{}:{}", self.name, self.tag)
        }
    }
}

fn lenient_string<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum V {
        S(String),
        B(bool),
        Null,
    }
    Ok(match V::deserialize(d)? {
        V::S(s) => s,
        V::B(true) => "[OK]".into(),
        V::B(false) | V::Null => String::new(),
    })
}

/// Which registry a search goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchRegistry {
    DockerHub,
    Quay,
}

impl SearchRegistry {
    #[must_use]
    pub const fn host(self) -> &'static str {
        match self {
            Self::DockerHub => "docker.io",
            Self::Quay => "quay.io",
        }
    }

    /// The `term` Podman expects. It takes what is before a slash for the registry, so only a plain
    /// name can do without one, which then means Docker Hub.
    #[must_use]
    pub fn term(self, query: &str) -> String {
        let q = query.trim();
        // The user may have typed a qualified term already.
        if q.contains('/') && q.split('/').next().is_some_and(|h| h.contains('.')) {
            return q.to_owned();
        }
        match self {
            Self::DockerHub if q.contains('/') => format!("docker.io/{q}"),
            Self::DockerHub => q.to_owned(),
            Self::Quay => format!("quay.io/{q}"),
        }
    }
}

/// First `{"error": "..."}` line of a pull/push response stream, if any.
fn stream_error(body: &[u8]) -> Option<String> {
    String::from_utf8_lossy(body).lines().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        let err = v.get("error")?.as_str()?;
        (!err.is_empty()).then(|| err.to_owned())
    })
}

impl Client {
    /// `GET /libpod/images/search`. `auth` is only needed for private/rate-limited registries.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn search_images(
        &self,
        registry: SearchRegistry,
        query: &str,
        limit: u32,
        auth: Option<&RegistryAuth>,
    ) -> Result<Vec<SearchResult>> {
        let term = registry.term(query);
        if term.is_empty() {
            return Ok(Vec::new());
        }
        let target = format!(
            "/libpod/images/search?term={}&limit={limit}",
            url_encode(&term)
        );
        let header = auth.map(RegistryAuth::header_value);
        let headers: Vec<(&str, &str)> = header.iter().map(|h| (AUTH_HEADER, h.as_str())).collect();
        let resp =
            self.send_with_headers("GET", &target, &headers, None, Duration::from_secs(60))?;
        Ok(serde_json::from_slice(&resp.body)?)
    }

    /// Pulls `reference`, sending `auth` as `X-Registry-Auth` when given. Blocks until done.
    /// `tls_verify = false` allows plain-HTTP / self-signed registries.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the pull reports an in-band error (as [`Error::Api`]).
    pub fn pull_image_with_auth(
        &self,
        reference: &str,
        auth: Option<&RegistryAuth>,
        tls_verify: bool,
    ) -> Result<()> {
        let reference = qualify_image_ref(reference);
        let target = format!(
            "/libpod/images/pull?reference={}&quiet=false&tlsVerify={tls_verify}",
            url_encode(&reference)
        );
        let header = auth.map(RegistryAuth::header_value);
        let headers: Vec<(&str, &str)> = header.iter().map(|h| (AUTH_HEADER, h.as_str())).collect();
        let resp = self.send_with_headers("POST", &target, &headers, None, NETWORK_TIMEOUT)?;
        stream_error(&resp.body).map_or(Ok(()), |message| {
            Err(Error::Api {
                status: 500,
                message,
            })
        })
    }

    /// Pushes local image `name` to `destination` (defaults to `name`), authenticating with `auth`.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the push reports an in-band error (as [`Error::Api`]).
    pub fn push_image_with_auth(
        &self,
        name: &str,
        destination: Option<&str>,
        auth: Option<&RegistryAuth>,
        tls_verify: bool,
    ) -> Result<()> {
        let mut target = format!(
            "/libpod/images/{}/push?tlsVerify={tls_verify}",
            url_encode(name)
        );
        if let Some(dest) = destination {
            let _ = write!(target, "&destination={}", url_encode(dest));
        }
        let header = auth.map(RegistryAuth::header_value);
        let headers: Vec<(&str, &str)> = header.iter().map(|h| (AUTH_HEADER, h.as_str())).collect();
        let resp = self.send_with_headers("POST", &target, &headers, None, NETWORK_TIMEOUT)?;
        stream_error(&resp.body).map_or(Ok(()), |message| {
            Err(Error::Api {
                status: 500,
                message,
            })
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Credential storage
// ---------------------------------------------------------------------------------------------

/// A place that holds secrets, keyed by an account string.
pub trait SecretStore: Send + Sync {
    /// Stores `secret` for `account`, replacing any previous one.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot save the secret.
    fn set(&self, account: &str, secret: &str) -> Result<()>;
    /// The secret for `account`, if one is stored.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot be read; a missing secret is `Ok(None)`.
    fn get(&self, account: &str) -> Result<Option<String>>;
    /// Removes the secret for `account`.
    ///
    /// # Errors
    ///
    /// Returns an error if the store cannot delete the secret.
    fn delete(&self, account: &str) -> Result<()>;
}

fn keychain_error(e: &keyring::Error) -> Error {
    // keyring errors never contain the secret itself.
    Error::Keychain(e.to_string())
}

/// The operating system's keychain (Keychain Access, Credential Manager, keyutils), for registry
/// logins.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringStore;

impl SecretStore for KeyringStore {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        KeyringService(KEYCHAIN_SERVICE).set(account, secret)
    }

    fn get(&self, account: &str) -> Result<Option<String>> {
        KeyringService(KEYCHAIN_SERVICE).get(account)
    }

    fn delete(&self, account: &str) -> Result<()> {
        KeyringService(KEYCHAIN_SERVICE).delete(account)
    }
}

/// The operating system's keychain, for the entries under one service name.
#[derive(Debug, Clone, Copy)]
pub struct KeyringService(pub &'static str);

impl SecretStore for KeyringService {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        keyring::Entry::new(self.0, account)
            .and_then(|e| e.set_password(secret))
            .map_err(|e| keychain_error(&e))
    }

    fn get(&self, account: &str) -> Result<Option<String>> {
        let entry = keyring::Entry::new(self.0, account).map_err(|e| keychain_error(&e))?;
        match entry.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(keychain_error(&e)),
        }
    }

    fn delete(&self, account: &str) -> Result<()> {
        let entry = keyring::Entry::new(self.0, account).map_err(|e| keychain_error(&e))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_error(&e)),
        }
    }
}

/// An in-process store, for tests and headless environments.
#[derive(Debug, Default)]
pub struct MemoryStore(Mutex<HashMap<String, String>>);

impl SecretStore for MemoryStore {
    fn set(&self, account: &str, secret: &str) -> Result<()> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(account.to_owned(), secret.to_owned());
        Ok(())
    }

    fn get(&self, account: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(account)
            .cloned())
    }

    fn delete(&self, account: &str) -> Result<()> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(account);
        Ok(())
    }
}

/// The non-secret half of a stored credential.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RegistryEntry {
    pub registry: String,
    pub username: String,
}

/// Registry credentials: usernames in a small JSON index, passwords in a [`SecretStore`].
pub struct Credentials<S: SecretStore = KeyringStore> {
    index: PathBuf,
    store: S,
}

impl Credentials<KeyringStore> {
    /// The default location: `$SKIE_HOME/registries.json` or `~/.skie/registries.json`.
    #[must_use]
    pub fn system() -> Self {
        Self::new(default_index_path(), KeyringStore)
    }
}

pub fn default_index_path() -> PathBuf {
    std::env::var_os("SKIE_HOME")
        .map(PathBuf::from)
        .or_else(|| crate::home_dir().map(|h| h.join(".skie")))
        .unwrap_or_else(|| PathBuf::from(".skie"))
        .join("registries.json")
}

impl<S: SecretStore> Credentials<S> {
    pub fn new(index: impl Into<PathBuf>, store: S) -> Self {
        Self {
            index: index.into(),
            store,
        }
    }

    /// The saved registry logins, without their passwords.
    ///
    /// # Errors
    ///
    /// Returns an error if the index file exists but cannot be read or is not valid JSON.
    pub fn list(&self) -> Result<Vec<RegistryEntry>> {
        read_index(&self.index)
    }

    /// Saves (or replaces) the credential for `registry`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the registry, username or password is empty; otherwise an
    /// error if the secret store refuses the password or the index file cannot be read or written.
    pub fn add(&self, registry: &str, username: &str, password: &str) -> Result<RegistryEntry> {
        let registry = normalize_registry(registry);
        let username = username.trim();
        if registry.is_empty() {
            return Err(Error::Invalid("enter a registry host, e.g. quay.io".into()));
        }
        if username.is_empty() || password.is_empty() {
            return Err(Error::Invalid(
                "enter both a username and a password".into(),
            ));
        }
        self.store.set(&registry, password)?;
        let entry = RegistryEntry {
            registry: registry.clone(),
            username: username.to_owned(),
        };
        let mut entries = read_index(&self.index)?;
        entries.retain(|e| e.registry != registry);
        entries.push(entry.clone());
        entries.sort_by(|a, b| a.registry.cmp(&b.registry));
        write_index(&self.index, &entries)?;
        Ok(entry)
    }

    /// Forgets the credential for `registry`.
    ///
    /// # Errors
    ///
    /// Returns an error if the secret store cannot delete the password, or the index file cannot be
    /// read or written.
    pub fn remove(&self, registry: &str) -> Result<()> {
        let registry = normalize_registry(registry);
        self.store.delete(&registry)?;
        let mut entries = read_index(&self.index)?;
        entries.retain(|e| e.registry != registry);
        write_index(&self.index, &entries)
    }

    /// The credential for `registry`, if one is stored (and its secret still exists).
    ///
    /// # Errors
    ///
    /// Returns an error if the index file cannot be read or parsed, or the secret store cannot be
    /// read.
    pub fn auth_for(&self, registry: &str) -> Result<Option<RegistryAuth>> {
        let registry = normalize_registry(registry);
        let Some(entry) = read_index(&self.index)?
            .into_iter()
            .find(|e| e.registry == registry)
        else {
            return Ok(None);
        };
        Ok(self.store.get(&registry)?.map(|password| RegistryAuth {
            registry,
            username: entry.username,
            password,
        }))
    }

    /// The credential for the registry an image reference points at.
    ///
    /// # Errors
    ///
    /// Returns an error if the index file cannot be read or parsed, or the secret store cannot be
    /// read.
    pub fn auth_for_reference(&self, reference: &str) -> Result<Option<RegistryAuth>> {
        self.auth_for(&registry_of(reference))
    }
}

fn read_index(path: &Path) -> Result<Vec<RegistryEntry>> {
    match fs::read(path) {
        Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Ok(Vec::new()),
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

fn write_index(path: &Path, entries: &[RegistryEntry]) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // Write-then-rename so a crash never leaves a half-written index.
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(entries)?)?;
    fs::rename(tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth() -> RegistryAuth {
        RegistryAuth {
            registry: "quay.io".into(),
            username: "me".into(),
            password: "p@ss/w+rd?".into(),
        }
    }

    #[test]
    fn header_is_urlsafe_base64_of_auth_config() {
        let header = auth().header_value();
        let decoded = URL_SAFE.decode(&header).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(v["username"], "me");
        assert_eq!(v["password"], "p@ss/w+rd?");
        assert_eq!(v["serveraddress"], "quay.io");
    }

    #[test]
    fn header_uses_the_url_safe_alphabet() {
        // 0xfb 0xff encodes to "+/8=" in the standard alphabet and "-_8=" in the URL-safe one.
        let a = RegistryAuth {
            registry: "r".into(),
            username: "u".into(),
            password: "~~~~?????>>>>>".into(),
        };
        let header = a.header_value();
        assert!(!header.contains('+') && !header.contains('/'));
        assert!(URL_SAFE.decode(header).is_ok());
    }

    #[test]
    fn debug_output_redacts_the_password() {
        let shown = format!("{:?}", auth());
        assert!(!shown.contains("p@ss"));
        assert!(shown.contains("redacted") && shown.contains("quay.io"));
    }

    #[test]
    fn normalizes_registries() {
        assert_eq!(
            normalize_registry("https://index.docker.io/v1/"),
            "docker.io"
        );
        assert_eq!(normalize_registry(" Quay.IO/foo "), "quay.io");
        assert_eq!(normalize_registry("localhost:5000"), "localhost:5000");
        assert_eq!(registry_of("nginx"), "docker.io");
        assert_eq!(registry_of("me/app:1"), "docker.io");
        assert_eq!(registry_of("quay.io/podman/hello"), "quay.io");
        assert_eq!(registry_of("localhost:5099/p3:v1"), "localhost:5099");
    }

    #[test]
    fn search_terms() {
        assert_eq!(SearchRegistry::DockerHub.term(" nginx "), "nginx");
        assert_eq!(
            SearchRegistry::DockerHub.term("grafana/loki"),
            "docker.io/grafana/loki"
        );
        assert_eq!(SearchRegistry::Quay.term("nginx"), "quay.io/nginx");
        assert_eq!(
            SearchRegistry::Quay.term("quay.io/podman"),
            "quay.io/podman"
        );
        assert_eq!(SearchRegistry::DockerHub.term("quay.io/x"), "quay.io/x");
    }

    #[test]
    fn parses_search_results() {
        let json = r#"[
          {"Index":"docker.io","Name":"docker.io/library/nginx","Description":"Official build of Nginx.","Stars":21434,"Official":"[OK]","Automated":"","Tag":""},
          {"Index":"quay.io","Name":"quay.io/x/y","Description":"","Stars":0,"Official":"","Automated":"","Tag":"latest"}
        ]"#;
        let rs: Vec<SearchResult> = serde_json::from_str(json).unwrap();
        assert!(rs[0].is_official() && !rs[1].is_official());
        assert_eq!(rs[0].stars, 21434);
        assert_eq!(rs[0].pull_reference(), "docker.io/library/nginx");
        assert_eq!(rs[1].pull_reference(), "quay.io/x/y:latest");
    }

    #[test]
    fn finds_in_band_stream_errors() {
        let ok = b"{\"stream\":\"Copying\"}\n{\"id\":\"abc\"}\n";
        assert_eq!(stream_error(ok), None);
        let bad = b"{\"stream\":\"x\"}\n{\"error\":\"unauthorized: bad credentials\"}\n";
        assert_eq!(
            stream_error(bad).as_deref(),
            Some("unauthorized: bad credentials")
        );
    }

    /// Serves one canned response on a unix socket and returns the raw request it received.
    fn serve_once(name: &str, response: &'static str) -> (Client, std::thread::JoinHandle<String>) {
        use std::io::{Read as _, Write as _};
        let path = crate::transport::test_endpoint(&format!("r-{name}"));
        let _ = fs::remove_file(&path);
        let listener = crate::transport::Listener::bind(&path).unwrap();
        let client = Client::new(&path);
        let handle = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 8192];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(response.as_bytes()).unwrap();
            let _ = fs::remove_file(&path);
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (client, handle)
    }

    #[test]
    fn pull_sends_the_auth_header_and_reports_in_band_errors() {
        let body = "{\"error\":\"unauthorized: denied\"}\n";
        let response: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (client, server) = serve_once("pull", response);
        let err = client
            .pull_image_with_auth("quay.io/x/y:1", Some(&auth()), true)
            .unwrap_err();
        // The error names the failure but never the credential.
        assert!(err.to_string().contains("unauthorized: denied"));
        assert!(!err.to_string().contains("p@ss"));

        let request = server.join().unwrap();
        assert!(request.starts_with(
            "POST /v5.0.0/libpod/images/pull?reference=quay.io/x/y:1&quiet=false&tlsVerify=true HTTP/1.1"
        ));
        let header = request
            .lines()
            .find_map(|l| l.strip_prefix("X-Registry-Auth: "))
            .expect("auth header present");
        assert_eq!(header, auth().header_value());
    }

    #[test]
    fn tags_are_asked_for_by_full_name_and_come_back_in_order() {
        let body = r#"[{"Name":"quay.io/x/y","Tag":"1.9"},{"Name":"quay.io/x/y","Tag":"1.10"}]"#;
        let response: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (client, server) = serve_once("tags", response);
        let tags = client.image_tags("quay.io/x/y:1.9", Some(&auth())).unwrap();
        assert_eq!(tags, ["1.10", "1.9"]);
        let request = server.join().unwrap();
        assert!(request.contains("/images/search?term=quay.io/x/y&listTags=true&limit="));
        assert!(request.contains("X-Registry-Auth: "));
    }

    #[test]
    fn requests_without_credentials_send_no_auth_header() {
        let response: &'static str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]";
        let (client, server) = serve_once("search", response);
        let found = client
            .search_images(SearchRegistry::Quay, "nginx", 10, None)
            .unwrap();
        assert!(found.is_empty());
        let request = server.join().unwrap();
        assert!(request.contains("GET /v5.0.0/libpod/images/search?term=quay.io/nginx&limit=10 "));
        assert!(!request.to_lowercase().contains("x-registry-auth"));
    }

    fn temp_index(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skie-reg-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("registries.json")
    }

    #[test]
    fn credentials_round_trip() {
        let index = temp_index("rt");
        let creds = Credentials::new(&index, MemoryStore::default());
        assert!(creds.list().unwrap().is_empty());

        creds.add("https://Quay.io/", "me", "s3cret").unwrap();
        creds
            .add("index.docker.io", "dockeruser", "hunter2")
            .unwrap();
        creds.add("quay.io", "me2", "newer").unwrap(); // replaces

        let list = creds.list().unwrap();
        assert_eq!(
            list.iter().map(|e| e.registry.as_str()).collect::<Vec<_>>(),
            ["docker.io", "quay.io"]
        );
        // The index file holds no secrets.
        let on_disk = fs::read_to_string(&index).unwrap();
        assert!(!on_disk.contains("newer") && !on_disk.contains("hunter2"));

        let a = creds
            .auth_for_reference("quay.io/podman/hello")
            .unwrap()
            .unwrap();
        assert_eq!((a.username.as_str(), a.password.as_str()), ("me2", "newer"));
        let d = creds.auth_for_reference("nginx").unwrap().unwrap();
        assert_eq!(d.registry, "docker.io");
        assert!(creds.auth_for("ghcr.io").unwrap().is_none());

        creds.remove("quay.io").unwrap();
        assert!(creds.auth_for("quay.io").unwrap().is_none());
        assert_eq!(creds.list().unwrap().len(), 1);
        let _ = fs::remove_dir_all(index.parent().unwrap());
    }

    #[test]
    fn rejects_empty_credentials() {
        let creds = Credentials::new(temp_index("empty"), MemoryStore::default());
        assert!(matches!(creds.add("", "u", "p"), Err(Error::Invalid(_))));
        assert!(matches!(
            creds.add("quay.io", "", "p"),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            creds.add("quay.io", "u", ""),
            Err(Error::Invalid(_))
        ));
    }
}
