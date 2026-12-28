//! The tags an image has in its registry, to choose from when pulling it.

use std::cmp::Reverse;

use crate::{
    Client, Error, Result,
    client::{qualify_image_ref, url_encode},
    registry::{AUTH_HEADER, RegistryAuth, SearchResult},
};

/// Podman stops at 25 without a limit. It asks the registry for all of them either way.
const LIMIT: u32 = 100_000;

/// The full name of the image `reference` is about, without its tag or digest.
#[must_use]
pub fn repository(reference: &str) -> String {
    let full = qualify_image_ref(reference);
    let name = full.split_once('@').map_or(full.as_str(), |(name, _)| name);
    match name.rsplit_once(':') {
        // A colon before a slash belongs to the registry's port.
        Some((name, tag)) if !tag.contains('/') => name.to_owned(),
        _ => name.to_owned(),
    }
}

/// From what is most likely wanted: `latest`, versions, their variants and pre-releases (each
/// from the newest), names, and dates.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Latest,
    Version(Reverse<Vec<u64>>, String),
    /// Such as `3.22-slim`, by its numbers and what follows them.
    Variant(Reverse<Vec<u64>>, String),
    /// Such as `3.16.0a1` or `4.0-rc1`.
    PreRelease(Reverse<Vec<u64>>, String),
    Name(String),
    Date(Reverse<u64>, String),
}

fn order(tag: &str) -> Order {
    if tag == "latest" {
        return Order::Latest;
    }
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let mut numbers = Vec::new();
    let mut rest = version;
    loop {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let (digits, after) = rest.split_at(end);
        let Ok(number) = digits.parse() else {
            break;
        };
        numbers.push(number);
        rest = after;
        match after.strip_prefix('.') {
            Some(next) if next.starts_with(|c: char| c.is_ascii_digit()) => rest = next,
            _ => break,
        }
    }
    let name = || Order::Name(tag.to_owned());
    match numbers.as_slice() {
        [] => name(),
        // Such as 20260127, which is not a newer version than 3.22.
        [date] if *date > 9999 && rest.is_empty() => Order::Date(Reverse(*date), tag.to_owned()),
        // A commit such as 3f2a9c1.
        [_] if rest.starts_with(|c: char| c.is_ascii_alphanumeric()) => name(),
        _ if rest.is_empty() => Order::Version(Reverse(numbers), tag.to_owned()),
        _ if is_pre_release(rest) => Order::PreRelease(Reverse(numbers), rest.to_owned()),
        _ => Order::Variant(Reverse(numbers), rest.to_owned()),
    }
}

/// Whether what follows a version's numbers says that it is not finished.
fn is_pre_release(rest: &str) -> bool {
    let rest = rest.to_lowercase();
    // Python's way: 3.16.0a1.
    let short = rest
        .strip_prefix(['a', 'b'])
        .is_some_and(|after| after.starts_with(|c: char| c.is_ascii_digit()));
    let word = rest.trim_start_matches(['-', '.', '_']);
    short
        || ["rc", "alpha", "beta", "pre", "dev", "nightly", "snapshot"]
            .iter()
            .any(|name| word.starts_with(name))
}

/// Signatures and the like, which registries keep as tags but nobody can run.
fn is_attachment(tag: &str) -> bool {
    tag.strip_prefix("sha256-").is_some_and(|digest| {
        digest
            .get(..64)
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

/// The useful tags, best first.
fn arrange(mut tags: Vec<String>) -> Vec<String> {
    tags.retain(|tag| !tag.is_empty() && !is_attachment(tag));
    tags.sort_by_cached_key(|tag| order(tag));
    tags
}

impl Client {
    /// The tags that the image `reference` names has in its registry: `latest` first, then the
    /// newest versions and their variants. `auth` is only needed for private images.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, the registry does not know the
    /// image or does not show it to this login, or the response is not the expected JSON.
    pub fn image_tags(&self, reference: &str, auth: Option<&RegistryAuth>) -> Result<Vec<String>> {
        let target = format!(
            "/libpod/images/search?term={}&listTags=true&limit={LIMIT}",
            url_encode(&repository(reference))
        );
        let header = auth.map(RegistryAuth::header_value);
        let headers: Vec<(&str, &str)> = header.iter().map(|h| (AUTH_HEADER, h.as_str())).collect();
        let timeout = std::time::Duration::from_secs(60);
        let response = self
            .send_with_headers("GET", &target, &headers, None, timeout)
            .map_err(plain)?;
        let found: Vec<SearchResult> = serde_json::from_slice(&response.body)?;
        Ok(arrange(found.into_iter().map(|image| image.tag).collect()))
    }
}

/// Podman wraps what the registry said as "1 error occurred:\n\t* getting repository tags: …".
fn plain(error: Error) -> Error {
    match error {
        Error::Api { status, message } => Error::Api {
            status,
            message: message
                .rsplit_once("tags list: ")
                .map_or(message.as_str(), |(_, said)| said)
                .trim()
                .to_owned(),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repository_is_the_name_without_tag_or_digest() {
        for (reference, expected) in [
            ("nginx", "docker.io/library/nginx"),
            ("me/app:1", "docker.io/me/app"),
            ("quay.io/x/y:v1@sha256:ab", "quay.io/x/y"),
            ("localhost:5000/app", "localhost:5000/app"),
            ("localhost:5000/app:2", "localhost:5000/app"),
        ] {
            assert_eq!(repository(reference), expected);
        }
    }

    #[test]
    fn the_newest_versions_come_first() {
        let signature = format!("sha256-{}.sig", "0f".repeat(32));
        let tags = [
            "20190508",
            "20260127",
            "3.2",
            "3.22",
            "3.22-slim",
            "3.22.1",
            "3.9.6",
            "3f2a9c1",
            "edge",
            "latest",
            "v4.0",
            "4.1-rc1",
            "4.1.0a2",
            "3.9-alpine",
            &signature,
            "",
        ];
        assert_eq!(
            arrange(tags.map(str::to_owned).to_vec()),
            [
                "latest",
                "v4.0",
                "3.22.1",
                "3.22",
                "3.9.6",
                "3.2",
                "3.22-slim",
                "3.9-alpine",
                "4.1.0a2",
                "4.1-rc1",
                "3f2a9c1",
                "edge",
                "20260127",
                "20190508",
            ]
        );
    }

    #[test]
    fn what_the_registry_said_is_shown_without_podmans_wrapping() {
        let error = Error::Api {
            status: 500,
            message: "1 error occurred:\n\t* getting repository tags: fetching tags list: access is denied\n\n".into(),
        };
        let Error::Api { message, .. } = plain(error) else {
            panic!("still an API error");
        };
        assert_eq!(message, "access is denied");
    }
}
