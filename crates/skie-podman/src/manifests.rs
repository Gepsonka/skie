//! Multi-platform images. Podman stores one as a list that names an image per platform, and has
//! separate endpoints for such lists: the image ones mostly act on the image for this machine's
//! platform instead, or refuse.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::{
    Client,
    client::{API_PREFIX, url_encode},
    error::Result,
    transfer::{PushOptions, split_image_name},
};

/// One platform's image in a multi-platform image.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlatformImage {
    /// `os/architecture[/variant]`, e.g. `linux/arm64/v8`.
    pub platform: String,
    pub digest: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawList {
    manifests: Option<Vec<RawEntry>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawEntry {
    digest: String,
    platform: RawPlatform,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawPlatform {
    os: String,
    architecture: String,
    variant: String,
}

impl Client {
    /// Whether this local image (by name or id) is a multi-platform one.
    #[must_use]
    pub fn is_multi_platform(&self, image: &str) -> bool {
        // 204 for a list, 404 for nothing, and 500 for an ordinary image.
        self.send("GET", &format!("{}/exists", list_path(image)), None)
            .is_ok()
    }

    /// The list itself, as indented JSON. (Inspecting it as an image describes the image for this
    /// machine's platform.)
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not JSON.
    pub fn inspect_multi_platform(&self, image: &str) -> Result<String> {
        let list: serde_json::Value = self.get_json(&format!("{}/json", list_path(image)))?;
        Ok(serde_json::to_string_pretty(&list)?)
    }

    /// The platforms a multi-platform image has an image for.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn platforms(&self, image: &str) -> Result<Vec<PlatformImage>> {
        let list: RawList = self.get_json(&format!("{}/json", list_path(image)))?;
        Ok(list
            .manifests
            .unwrap_or_default()
            .into_iter()
            .map(|entry| {
                let p = entry.platform;
                let parts = [p.os, p.architecture, p.variant];
                let parts: Vec<String> = parts.into_iter().filter(|s| !s.is_empty()).collect();
                PlatformImage {
                    platform: parts.join("/"),
                    digest: entry.digest,
                }
            })
            .collect())
    }

    /// Removes a list, or only this name of it when it has others. The images in it stay.
    pub(crate) fn remove_list(&self, image: &str) -> Result<()> {
        self.send("DELETE", &list_path(image), None).map(|_| ())
    }

    /// Gives the list built as `temporary` its real names, which move there from whatever had
    /// them, and drops the temporary one.
    pub(crate) fn name_list(&self, temporary: &str, names: &[String]) -> Result<()> {
        for name in names {
            let (repo, tag) = split_image_name(name).map_err(crate::Error::Invalid)?;
            self.tag_image(temporary, &repo, &tag)?;
        }
        self.remove_list(temporary)
    }
}

fn list_path(image: &str) -> String {
    format!("/libpod/manifests/{}", url_encode(image.trim()))
}

pub fn push_list_target(source: &str, destination: &str, options: &PushOptions) -> String {
    format!(
        "{API_PREFIX}{}/registry/{}?all=true&tlsVerify={}&quiet=false",
        list_path(source),
        url_encode(destination),
        !options.skip_tls_verify
    )
}

/// A name no other build uses. Podman adds to a list that exists, so building under the real name
/// would leave the images of earlier builds in it.
pub fn temporary_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("localhost/skie-build-{}-{nanos}:latest", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};

    #[test]
    fn platforms_are_read_from_the_list() {
        let body = r#"{"schemaVersion":2,"manifests":[
            {"digest":"sha256:a","platform":{"os":"linux","architecture":"arm64","variant":"v8"}},
            {"digest":"sha256:b","platform":{"os":"linux","architecture":"amd64"}},
            {"digest":"sha256:c"}
        ]}"#;
        let (client, server) = serve("platforms", vec![ok(body), ok(r#"{"manifests":null}"#)]);
        let found = client.platforms("localhost/app:1").unwrap();
        let found: Vec<_> = found
            .iter()
            .map(|p| (p.platform.as_str(), p.digest.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("linux/arm64/v8", "sha256:a"),
                ("linux/amd64", "sha256:b"),
                ("", "sha256:c")
            ]
        );
        assert!(client.platforms("x").unwrap().is_empty());
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("GET /v5.0.0/libpod/manifests/localhost/app:1/json "));
    }

    #[test]
    fn pushing_a_list_takes_all_its_images_along() {
        let options = PushOptions {
            skip_tls_verify: true,
            ..Default::default()
        };
        assert_eq!(
            push_list_target("localhost/app:1", "localhost:5000/app:1", &options),
            "/v5.0.0/libpod/manifests/localhost/app:1/registry/localhost:5000/app:1?all=true&tlsVerify=false&quiet=false"
        );
    }
}
