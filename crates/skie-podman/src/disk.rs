//! What images, containers and volumes take up on disk (`podman system df`).

use std::{collections::BTreeMap, time::Duration};

use serde::Deserialize;

use crate::{
    Client,
    error::{Error, Result},
    models::nullable,
};

/// Podman adds up every file of every volume.
const TIMEOUT: Duration = Duration::from_secs(600);

/// Sizes in bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiskUsage {
    pub images: u64,
    /// What removing the images no container uses would free. Parts they share with other images
    /// are left out, so it can be somewhat more.
    pub unused_images: u64,
    /// What containers have written, besides their image and volumes.
    pub containers: u64,
    pub volumes: u64,
    pub unused_volumes: u64,
    /// Each volume by name. One whose size Podman does not know is missing.
    pub volume_sizes: BTreeMap<String, u64>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawUsage {
    images_size: Option<i64>,
    #[serde(deserialize_with = "nullable")]
    images: Vec<RawImage>,
    #[serde(deserialize_with = "nullable")]
    containers: Vec<RawContainer>,
    #[serde(deserialize_with = "nullable")]
    volumes: Vec<RawVolume>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawImage {
    size: i64,
    unique_size: i64,
    containers: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawContainer {
    #[serde(rename = "RWSize")]
    written: i64,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawVolume {
    volume_name: String,
    size: i64,
    reclaimable_size: i64,
}

fn sum(sizes: impl Iterator<Item = i64>) -> u64 {
    // Podman uses negative numbers for "unknown".
    sizes.filter_map(|n| u64::try_from(n).ok()).sum()
}

impl From<RawUsage> for DiskUsage {
    fn from(raw: RawUsage) -> Self {
        let images = raw.images_size.map_or_else(
            || sum(raw.images.iter().map(|i| i.size)),
            |n| u64::try_from(n).unwrap_or(0),
        );
        let unused_images = if raw.images.iter().all(|i| i.containers < 1) {
            images
        } else {
            let unused = raw.images.iter().filter(|i| i.containers < 1);
            sum(unused.map(|i| i.unique_size))
        };
        Self {
            images,
            unused_images,
            containers: sum(raw.containers.iter().map(|c| c.written)),
            volumes: sum(raw.volumes.iter().map(|v| v.size)),
            unused_volumes: sum(raw.volumes.iter().map(|v| v.reclaimable_size)),
            volume_sizes: raw
                .volumes
                .into_iter()
                .filter_map(|v| Some((v.volume_name, u64::try_from(v.size).ok()?)))
                .collect(),
        }
    }
}

/// Podman stops at the first pod that has not run since the machine booted, because its infra
/// container's (empty) directory is gone until some pod is created.
fn explain(error: Error) -> Error {
    match error {
        Error::Api { message, .. }
            if message.contains("read/write size") && message.contains("/infra-container") =>
        {
            Error::Invalid(
                "Podman cannot measure this while there is a pod from before it was last restarted. Creating any pod, even an empty one, makes it work again.".into(),
            )
        }
        other => other,
    }
}

impl Client {
    /// Measures what images, containers and volumes take up. This can take a while.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn disk_usage(&self) -> Result<DiskUsage> {
        let answer = self
            .send_with_timeout("GET", "/libpod/system/df", None, TIMEOUT)
            .map_err(explain)?;
        let raw: RawUsage = serde_json::from_slice(&answer.body)?;
        Ok(raw.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(json: &str) -> DiskUsage {
        serde_json::from_str::<RawUsage>(json).unwrap().into()
    }

    #[test]
    fn sizes_are_added_up() {
        let used = usage(
            r#"{"ImagesSize":100,
                "Images":[{"Size":70,"UniqueSize":60,"Containers":1},{"Size":40,"UniqueSize":30,"Containers":0}],
                "Containers":[{"RWSize":5,"Size":75},{"RWSize":-1}],
                "Volumes":[{"VolumeName":"db","Size":8,"ReclaimableSize":0},{"VolumeName":"old","Size":2,"ReclaimableSize":2},{"VolumeName":"nfs","Size":-1}]}"#,
        );
        let expected = DiskUsage {
            images: 100,
            unused_images: 30,
            containers: 5,
            volumes: 10,
            unused_volumes: 2,
            volume_sizes: [("db".to_owned(), 8), ("old".to_owned(), 2)].into(),
        };
        assert_eq!(used, expected);
        // With no image in use, shared parts would go too.
        let unused = usage(r#"{"Images":[{"Size":70,"UniqueSize":60}],"Volumes":null}"#);
        assert_eq!((unused.images, unused.unused_images), (70, 70));
        assert_eq!(usage("{}"), DiskUsage::default());
    }

    #[test]
    fn a_pod_from_before_the_restart_is_explained() {
        let error = |message: &str| Error::Api {
            status: 500,
            message: message.into(),
        };
        let known = explain(error(
            "failed to get read/write size of container 98f9: open /run/user/501/libpod/tmp/infra-container: no such file or directory",
        ));
        assert!(known.to_string().contains("Creating any pod"), "{known}");
        assert!(explain(error("other")).to_string().contains("other"));
    }
}
