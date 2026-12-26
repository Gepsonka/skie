//! Secrets: values Podman hands to containers without putting them in the image or the
//! container's settings. Podman never lists a secret's value, and neither does Skie.

use serde::Deserialize;

use crate::{Client, client::url_encode, error::Result, http};

/// The largest value Podman stores, in bytes.
pub const MAX_SECRET_SIZE: usize = 511_999;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Secret {
    pub id: String,
    pub name: String,
    /// Where Podman keeps the value: `file`, `pass` or `shell`.
    pub driver: String,
    /// RFC 3339.
    pub created_at: String,
    /// RFC 3339; differs from `created_at` once the value was replaced.
    pub updated_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawSecret {
    #[serde(rename = "ID")]
    id: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    spec: RawSpec,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawSpec {
    name: String,
    #[serde(default)]
    driver: RawDriver,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawDriver {
    name: String,
}

impl Client {
    /// Lists the secrets, by name.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn secrets(&self) -> Result<Vec<Secret>> {
        let raw: Option<Vec<RawSecret>> = self.get_json("/libpod/secrets/json")?;
        let mut secrets: Vec<Secret> = raw
            .unwrap_or_default()
            .into_iter()
            .map(|s| Secret {
                id: s.id,
                name: s.spec.name,
                driver: s.spec.driver.name,
                created_at: s.created_at,
                updated_at: s.updated_at,
            })
            .collect();
        secrets.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(secrets)
    }

    /// Stores `value` under `name`. With `replace`, an existing secret gets the new value.
    /// Containers that exist keep the old one in files, and get the new one in environment
    /// variables when they next start.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status: the name is taken or invalid, or the value is empty or too large.
    pub fn create_secret(&self, name: &str, value: &[u8], replace: bool) -> Result<()> {
        let replace = if replace { "&replace=true" } else { "" };
        self.send_typed(
            "POST",
            &format!("/libpod/secrets/create?name={}{replace}", url_encode(name)),
            Some(value),
            "application/octet-stream",
            http::DEFAULT_TIMEOUT,
        )
        .map(|_| ())
    }

    /// Removes a secret, by name or id. Containers keep their copy in a file, but those with it in
    /// an environment variable can no longer start.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn remove_secret(&self, name: &str) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/libpod/secrets/{}", url_encode(name)),
            None,
        )
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};

    #[test]
    fn lists_secrets_by_name() {
        let body = r#"[
            {"ID":"2","CreatedAt":"2026-01-02T00:00:00Z","UpdatedAt":"2026-01-03T00:00:00Z",
             "Spec":{"Name":"token","Driver":{"Name":"file","Options":{}},"Labels":null}},
            {"ID":"1","Spec":{"Name":"cert"}}
        ]"#;
        let (client, server) = serve("secrets", vec![ok(body), ok("null")]);
        let secrets = client.secrets().unwrap();
        assert_eq!(secrets.len(), 2);
        assert_eq!(secrets[0].name, "cert");
        assert_eq!(
            secrets[1],
            Secret {
                id: "2".into(),
                name: "token".into(),
                driver: "file".into(),
                created_at: "2026-01-02T00:00:00Z".into(),
                updated_at: "2026-01-03T00:00:00Z".into(),
            }
        );
        assert!(client.secrets().unwrap().is_empty());
        assert!(server.join().unwrap()[0].starts_with("GET /v5.0.0/libpod/secrets/json "));
    }

    #[test]
    fn creates_replaces_and_removes() {
        let done = || ok(r#"{"ID":"1"}"#);
        let (client, server) = serve("secret-new", vec![done(), done(), done()]);
        client.create_secret("a b", b"s3cret", false).unwrap();
        client.create_secret("t", b"x", true).unwrap();
        client.remove_secret("t").unwrap();
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("POST /v5.0.0/libpod/secrets/create?name=a%20b HTTP"));
        // As form data, which some clients send by default, Podman would find no value.
        assert!(requests[0].contains("Content-Type: application/octet-stream"));
        assert!(requests[0].ends_with("s3cret"));
        assert!(requests[1].contains("create?name=t&replace=true HTTP"));
        assert!(requests[2].starts_with("DELETE /v5.0.0/libpod/secrets/t HTTP"));
    }
}
