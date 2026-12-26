//! Image transfers with streamed progress (pull, push) and tagging.
//!
//! These are blocking calls meant for a background thread. Progress is reported through a
//! callback after every parsed line; callers decide how often to repaint.

use std::time::Duration;

use crate::{
    body_stream::{LineSplitter, Payload, StreamRequest, stream},
    client::{API_PREFIX, Client, qualify_image_ref, url_encode},
    error::{Error, Result},
    manifests::push_list_target,
    progress::TransferProgress,
};

/// Registry credentials sent as the `X-Registry-Auth` header.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the secret.
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

impl Credentials {
    pub(crate) fn header_value(&self) -> String {
        let json = serde_json::json!({"username": self.username, "password": self.password});
        base64_encode(json.to_string().as_bytes())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushOptions {
    /// Full destination reference, e.g. `quay.io/me/app:1`. Defaults to the source name when empty.
    pub destination: String,
    /// Set false for plain-HTTP or self-signed registries (like a local `registry:2`).
    pub skip_tls_verify: bool,
    pub credentials: Option<Credentials>,
}

const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

impl Client {
    /// Pulls an image and reports per-layer progress as it streams in.
    ///
    /// Uses the Docker-compatible endpoint because it is the one that carries byte counts.
    /// In-band failures (`{"error": …}`) become an [`Error::Api`].
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, the stream breaks or stays idle past the timeout, or the pull reports an in-band
    /// error.
    pub fn pull_image_with_progress(
        &self,
        reference: &str,
        on_progress: impl FnMut(&TransferProgress),
    ) -> Result<TransferProgress> {
        self.pull_image_with_progress_auth(reference, None, on_progress)
    }

    /// Like [`Client::pull_image_with_progress`], authenticating with stored registry credentials.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, the stream breaks or stays idle past the timeout, or the pull reports an in-band
    /// error.
    pub fn pull_image_with_progress_auth(
        &self,
        reference: &str,
        auth: Option<&crate::registry::RegistryAuth>,
        mut on_progress: impl FnMut(&TransferProgress),
    ) -> Result<TransferProgress> {
        let reference = qualify_image_ref(reference);
        let target = format!(
            "{API_PREFIX}/images/create?fromImage={}",
            url_encode(&reference)
        );
        let headers: Vec<(&str, String)> = auth
            .iter()
            .map(|a| ("X-Registry-Auth", a.header_value()))
            .collect();
        self.run_transfer("POST", &target, &headers, &mut on_progress)
    }

    /// Pushes `source` to a registry, reporting progress as it streams. A multi-platform image is
    /// pushed with the images of all its platforms.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, the stream breaks or stays idle past the timeout, or the push reports an in-band
    /// error.
    pub fn push_image(
        &self,
        source: &str,
        options: &PushOptions,
        mut on_progress: impl FnMut(&TransferProgress),
    ) -> Result<TransferProgress> {
        let target = if self.is_multi_platform(source) {
            push_list_target(source, destination(source, options), options)
        } else {
            push_target(source, options)
        };
        let headers: Vec<(&str, String)> = options
            .credentials
            .iter()
            .map(|c| ("X-Registry-Auth", c.header_value()))
            .collect();
        self.run_transfer("POST", &target, &headers, &mut on_progress)
    }

    /// Adds `repo:tag` as another name for `source` (an id or an existing reference).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status. (e.g. `source` does not exist).
    pub fn tag_image(&self, source: &str, repo: &str, tag: &str) -> Result<()> {
        self.send_with_timeout(
            "POST",
            &tag_path(source, repo, tag),
            None,
            crate::http::DEFAULT_TIMEOUT,
        )
        .map(|_| ())
    }

    fn run_transfer(
        &self,
        method: &str,
        target: &str,
        headers: &[(&str, String)],
        on_progress: &mut dyn FnMut(&TransferProgress),
    ) -> Result<TransferProgress> {
        let mut progress = TransferProgress::default();
        let mut lines = LineSplitter::default();
        on_progress(&progress);
        let result = stream(
            self.socket(),
            StreamRequest {
                method,
                target,
                headers,
                payload: Payload::Empty,
                idle_timeout: IDLE_TIMEOUT,
            },
            &mut |chunk| {
                lines.push(chunk, |l| progress.apply_line(l));
                on_progress(&progress);
            },
        );
        // A partial last line is rare but cheap to handle.
        lines.finish(|l| progress.apply_line(l));
        result?;
        if let Some(message) = progress.error.clone() {
            progress.finish();
            on_progress(&progress);
            return Err(Error::Api {
                status: 500,
                message,
            });
        }
        progress.finish();
        on_progress(&progress);
        Ok(progress)
    }
}

fn destination<'a>(source: &'a str, options: &'a PushOptions) -> &'a str {
    match options.destination.trim() {
        "" => source.trim(),
        destination => destination,
    }
}

pub fn push_target(source: &str, options: &PushOptions) -> String {
    format!(
        "{API_PREFIX}/libpod/images/{}/push?destination={}&tlsVerify={}&quiet=false",
        url_encode(source.trim()),
        url_encode(destination(source, options)),
        !options.skip_tls_verify
    )
}

pub fn tag_path(source: &str, repo: &str, tag: &str) -> String {
    format!(
        "/libpod/images/{}/tag?repo={}&tag={}",
        url_encode(source.trim()),
        url_encode(repo.trim()),
        url_encode(tag.trim())
    )
}

/// Splits `quay.io/me/app:1.2` into `("quay.io/me/app", "1.2")`. A missing tag becomes `latest`.
///
/// A colon belongs to the tag only when it comes after the last `/` (so `localhost:5000/app`
/// has no tag). Digest references (`@sha256:…`) are rejected: they cannot be tag targets.
///
/// # Errors
///
/// Returns a user-facing message if the reference is empty, contains a digest, whitespace or a
/// leading/trailing `/`, has an empty repository or tag, or has upper-case letters in the
/// repository.
pub fn split_image_name(reference: &str) -> std::result::Result<(String, String), String> {
    let r = reference.trim();
    if r.is_empty() {
        return Err("Enter a name like myapp:1.0".into());
    }
    if r.contains('@') {
        return Err("A digest cannot be used as a tag".into());
    }
    if r.contains(char::is_whitespace) || r.starts_with('/') || r.ends_with('/') {
        return Err(format!("“{r}” is not a valid image name"));
    }
    let last_slash = r.rfind('/').map_or(0, |i| i + 1);
    let (repo, tag) = r[last_slash..].rfind(':').map_or((r, "latest"), |i| {
        (&r[..last_slash + i], &r[last_slash + i + 1..])
    });
    if repo.is_empty() || tag.is_empty() {
        return Err(format!("“{r}” is not a valid image name"));
    }
    if repo.chars().any(|c| c.is_ascii_uppercase()) {
        return Err("Repository names must be lowercase".into());
    }
    Ok((repo.to_owned(), tag.to_owned()))
}

/// Minimal standard-alphabet base64 with padding (enough for one small header).
#[allow(
    clippy::indexing_slicing,
    reason = "every index is masked to 6 bits before it is used on the 64-entry alphabet"
)]
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(input.as_bytes()), expected);
        }
    }

    #[test]
    fn credentials_header_is_base64_json_and_debug_hides_the_password() {
        let c = Credentials {
            username: "me".into(),
            password: "s3cret".into(),
        };
        // Key order depends on serde_json features unified across the workspace, so compare
        // the decoded JSON via the RFC vector helper instead of the raw string.
        let header = c.header_value();
        assert!(!header.is_empty() && header.len().is_multiple_of(4));
        let expected_a = base64_encode(br#"{"password":"s3cret","username":"me"}"#);
        let expected_b = base64_encode(br#"{"username":"me","password":"s3cret"}"#);
        assert!(header == expected_a || header == expected_b);
        assert!(!format!("{c:?}").contains("s3cret"));
    }

    #[test]
    fn splits_image_names() {
        let ok = |s: &str| split_image_name(s).unwrap();
        assert_eq!(ok("app"), ("app".into(), "latest".into()));
        assert_eq!(ok("app:1.0"), ("app".into(), "1.0".into()));
        assert_eq!(ok("me/app:v2"), ("me/app".into(), "v2".into()));
        assert_eq!(
            ok("localhost:5000/app"),
            ("localhost:5000/app".into(), "latest".into())
        );
        assert_eq!(
            ok("localhost:5000/team/app:3"),
            ("localhost:5000/team/app".into(), "3".into())
        );
        assert!(split_image_name("").is_err());
        assert!(split_image_name("app:").is_err());
        assert!(split_image_name("App:1").is_err());
        assert!(split_image_name("app@sha256:abc").is_err());
        assert!(split_image_name("has space").is_err());
    }

    #[test]
    fn builds_tag_and_push_urls() {
        assert_eq!(
            tag_path("localhost/app:1", "quay.io/me/app", "v1"),
            "/libpod/images/localhost/app:1/tag?repo=quay.io/me/app&tag=v1"
        );
        let opts = PushOptions {
            destination: "localhost:5000/app:1".into(),
            skip_tls_verify: true,
            credentials: None,
        };
        assert_eq!(
            push_target("localhost/app:1", &opts),
            "/v5.0.0/libpod/images/localhost/app:1/push?destination=localhost:5000/app:1&tlsVerify=false&quiet=false"
        );
        // Empty destination falls back to the source name; TLS is verified by default.
        let target = push_target("quay.io/me/app:1", &PushOptions::default());
        assert!(target.contains("destination=quay.io/me/app:1&tlsVerify=true"));
    }
}
