//! Details of a local image: `podman inspect` and `podman history`.

use serde::Deserialize;

use crate::{Client, client::url_encode, error::Result, models::nullable};

/// One step in how an image was built, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct HistoryEntry {
    /// Unix seconds.
    pub created: i64,
    /// The build step, e.g. `/bin/sh -c apk add curl` or `CMD ["nginx"]`.
    pub created_by: String,
    /// What the step added to the image, in bytes.
    pub size: i64,
    pub comment: String,
    #[serde(deserialize_with = "nullable")]
    pub tags: Vec<String>,
}

impl HistoryEntry {
    /// The step much as written in the Containerfile: without the shell wrappers builders add, and
    /// without the indentation that is left over where they joined its lines.
    #[must_use]
    pub fn instruction(&self) -> String {
        let step = self.created_by.trim();
        let step = step.strip_suffix("# buildkit").unwrap_or(step);
        let words = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        // The classic builder writes `/bin/sh -c apk add curl` for RUN, and marks steps that only
        // change settings with a no-op comment. `BuildKit` writes `RUN /bin/sh -c apk add curl`.
        if let Some(setting) = step.strip_prefix("/bin/sh -c #(nop)") {
            return words(setting);
        }
        step.strip_prefix("/bin/sh -c ")
            .or_else(|| step.strip_prefix("RUN /bin/sh -c "))
            .map_or_else(|| words(step), |cmd| format!("RUN {}", words(cmd)))
    }
}

impl Client {
    /// Pretty-printed `podman inspect` JSON for an image.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the inspect response is not valid JSON.
    pub fn inspect_image(&self, id: &str) -> Result<String> {
        let value: serde_json::Value =
            self.get_json(&format!("/libpod/images/{}/json", url_encode(id)))?;
        Ok(serde_json::to_string_pretty(&value)?)
    }

    /// The steps an image was built from, newest first (`podman history`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn image_history(&self, id: &str) -> Result<Vec<HistoryEntry>> {
        self.get_json(&format!("/libpod/images/{}/history", url_encode(id)))
    }
}

#[cfg(test)]
mod tests {
    use crate::testutil::{ok, serve};

    #[test]
    fn history_is_parsed_and_cleaned_up() {
        let (client, server) = serve(
            "history",
            vec![ok(r#"[
                {"Id":"img1","Created":1700000000,"CreatedBy":"/bin/sh -c #(nop)  CMD [\"nginx\"]","Tags":["a:1"],"Size":0,"Comment":"FROM alpine"},
                {"Id":"<missing>","Created":1690000000,"CreatedBy":"/bin/sh -c apk add     curl","Tags":null,"Size":42,"Comment":""},
                {"Id":"<missing>","Created":1680000000,"CreatedBy":"COPY . / # buildkit","Size":7},
                {"Id":"<missing>","Created":1670000000,"CreatedBy":"RUN /bin/sh -c set -x \t  && make # buildkit","Size":8}
            ]"#)],
        );
        let history = client.image_history("img1").unwrap();
        assert!(server.join().unwrap()[0].starts_with("GET /v5.0.0/libpod/images/img1/history "));
        let steps: Vec<_> = history.iter().map(|h| (h.instruction(), h.size)).collect();
        assert_eq!(
            steps,
            [
                (r#"CMD ["nginx"]"#.to_owned(), 0),
                ("RUN apk add curl".to_owned(), 42),
                ("COPY . /".to_owned(), 7),
                ("RUN set -x && make".to_owned(), 8)
            ]
        );
        assert_eq!(history[0].tags, ["a:1"]);
    }
}
