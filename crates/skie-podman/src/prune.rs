//! Removing everything of one kind that is not in use (`podman … prune`).

use std::time::Duration;

use serde_json::Value;

use crate::{Client, error::Result, volumes::prune_target};

/// Deleting many images takes a while, and Podman only answers at the end.
const TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prune {
    /// Containers that are not running.
    Containers,
    /// Pods whose containers have all exited.
    Pods,
    /// Images without a name, left behind by builds and by pulls of a newer version.
    UntaggedImages,
    /// All images no container uses, named or not.
    UnusedImages,
    /// Volumes no container uses.
    Volumes,
    /// Networks no container uses, except the default one.
    Networks,
}

/// One object a prune removed, or tried to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pruned {
    /// The id, or the name of a volume or network.
    pub name: String,
    /// Disk space freed, in bytes (0 where Podman does not say).
    pub size: u64,
    /// Why it is still there.
    pub error: Option<String>,
}

impl Client {
    /// Removes every unused object of a kind; with `label`, only those carrying it.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON. Objects that could not be removed are
    /// not an error here: see [`Pruned::error`].
    pub fn prune(&self, what: Prune, label: Option<&str>) -> Result<Vec<Pruned>> {
        let path = match what {
            Prune::Containers => "containers",
            Prune::Pods => "pods",
            Prune::UntaggedImages | Prune::UnusedImages => "images",
            Prune::Volumes => "volumes",
            Prune::Networks => "networks",
        };
        let mut target = prune_target(path, label);
        if what == Prune::UnusedImages {
            target.push(if target.contains('?') { '&' } else { '?' });
            target.push_str("all=true");
        }
        let resp = self.send_with_timeout("POST", &target, None, TIMEOUT)?;
        let report: Value = serde_json::from_slice(&resp.body)?;
        // Networks are reported by `Name` and `Error`, everything else by `Id` and `Err`.
        let text = |entry: &Value, keys: [&str; 2]| {
            keys.iter()
                .find_map(|key| entry.get(key)?.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Ok(report
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| Pruned {
                name: text(entry, ["Id", "Name"]).unwrap_or_default(),
                size: entry.get("Size").and_then(Value::as_u64).unwrap_or(0),
                error: text(entry, ["Err", "Error"]),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};

    #[test]
    fn each_kind_has_its_own_request() {
        let kinds = [
            (Prune::Containers, "containers/prune"),
            (Prune::Pods, "pods/prune"),
            (Prune::UntaggedImages, "images/prune"),
            (Prune::UnusedImages, "images/prune?all=true"),
            (Prune::Volumes, "volumes/prune"),
            (Prune::Networks, "networks/prune"),
        ];
        let (client, server) = serve("prune", kinds.iter().map(|_| ok("null")).collect());
        for (kind, _) in kinds {
            assert!(client.prune(kind, None).unwrap().is_empty());
        }
        for (request, (_, path)) in server.join().unwrap().iter().zip(kinds) {
            let expected = format!("POST /v5.0.0/libpod/{path} HTTP");
            assert!(request.starts_with(&expected), "{request}");
        }
    }

    #[test]
    fn a_label_is_combined_with_all() {
        let (client, server) = serve("prunelabel", vec![ok("[]")]);
        client.prune(Prune::UnusedImages, Some("t")).unwrap();
        let request = &server.join().unwrap()[0];
        assert!(request.contains("images/prune?filters=%7B"), "{request}");
        assert!(request.contains("&all=true HTTP"), "{request}");
    }

    #[test]
    fn both_report_formats_are_read() {
        let (client, _server) = serve(
            "prunereport",
            vec![
                ok(r#"[{"Id":"a","Size":7},{"Id":"b","Err":"in use","Size":0}]"#),
                ok(r#"[{"Name":"n","Error":null},{"Name":"m","Error":"busy"}]"#),
            ],
        );
        let pruned = |name: &str, size, error: Option<&str>| Pruned {
            name: name.into(),
            size,
            error: error.map(str::to_owned),
        };
        assert_eq!(
            client.prune(Prune::Containers, None).unwrap(),
            [pruned("a", 7, None), pruned("b", 0, Some("in use"))]
        );
        assert_eq!(
            client.prune(Prune::Networks, None).unwrap(),
            [pruned("n", 0, None), pruned("m", 0, Some("busy"))]
        );
    }
}
