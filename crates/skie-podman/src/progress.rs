//! Parsing and aggregation of image pull/push progress streams.
//!
//! Podman emits two dialects, and we understand both:
//!
//! * Docker-compatible (`/images/create`): `{"status":"Downloading","progressDetail":{"current":1,"total":9},"id":"abc123"}`
//!   which carries real per-layer byte counts. Pulls use this endpoint.
//! * libpod (`/libpod/images/*`): `{"stream":"Copying blob sha256:… \n"}` lines without byte counts.
//!   Pushes use this one, so a pushed layer only has a coarse state.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerState {
    Pending,
    Active,
    /// Transferred, still being verified or unpacked.
    Downloaded,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    pub id: String,
    pub state: LayerState,
    pub current: u64,
    pub total: u64,
}

impl Layer {
    /// 0.0–1.0 when the byte total is known (or the layer is finished).
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "a progress ratio; losing precision beyond 2^52 bytes is invisible"
    )]
    pub fn fraction(&self) -> Option<f64> {
        match self.state {
            LayerState::Done | LayerState::Downloaded => Some(1.0),
            _ if self.total > 0 => Some((self.current as f64 / self.total as f64).min(1.0)),
            _ => None,
        }
    }
}

/// Aggregate state of one pull or push, updated line by line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferProgress {
    pub layers: Vec<Layer>,
    /// Non-layer status lines ("Trying to pull …", "Writing manifest …"), oldest first.
    pub messages: Vec<String>,
    pub image_id: Option<String>,
    pub error: Option<String>,
    pub finished: bool,
}

const MAX_MESSAGES: usize = 50;

impl TransferProgress {
    /// Feeds one JSON line from the stream. Unparsable lines are kept as plain messages.
    pub fn apply_line(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            self.message(line.trim());
            return;
        };

        if let Some(err) = v
            .get("error")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
            .or_else(|| {
                v.pointer("/errorDetail/message")
                    .and_then(Value::as_str)
                    .filter(|e| !e.is_empty())
            })
        {
            self.error = Some(err.to_owned());
            return;
        }
        if let Some(id) = v.get("id").and_then(Value::as_str)
            && v.get("images").is_some()
        {
            self.image_id = Some(id.to_owned());
            return;
        }
        if let Some(digest) = v.get("manifestdigest").and_then(Value::as_str) {
            self.message(&format!("Manifest digest {digest}"));
            return;
        }
        if let Some(stream) = v.get("stream").and_then(Value::as_str) {
            self.apply_stream(stream);
            return;
        }
        if let Some(status) = v.get("status").and_then(Value::as_str) {
            let id = v.get("id").and_then(Value::as_str);
            let detail = v.get("progressDetail");
            let num = |k: &str| {
                detail
                    .and_then(|d| d.get(k))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            self.apply_status(status, id, num("current"), num("total"));
        }
    }

    fn apply_stream(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if let Some(rest) = text.strip_prefix("Copying blob ") {
            let digest = rest.split_whitespace().next().unwrap_or("");
            let id = short_digest(digest);
            let skipped = rest.contains("skipped");
            let layer = self.layer(&id);
            layer.state = if skipped {
                LayerState::Done
            } else {
                LayerState::Active
            };
            return;
        }
        // Once the config/manifest is written every blob has been transferred.
        if text.starts_with("Copying config") || text.starts_with("Writing manifest") {
            for l in &mut self.layers {
                l.state = LayerState::Done;
            }
        }
        self.message(text);
    }

    fn apply_status(&mut self, status: &str, id: Option<&str>, current: u64, total: u64) {
        let state = match status {
            "Pulling fs layer" | "Waiting" | "Preparing" => Some(LayerState::Pending),
            "Downloading" | "Pushing" => Some(LayerState::Active),
            "Verifying Checksum" | "Download complete" | "Extracting" | "Pushed" => {
                Some(LayerState::Downloaded)
            }
            "Pull complete" | "Already exists" | "Layer already exists" => Some(LayerState::Done),
            _ => None,
        };
        if let (Some(state), Some(id)) = (state, id) {
            let layer = self.layer(id);
            // Late "Download complete" lines must not regress a finished layer.
            if layer.state != LayerState::Done {
                layer.state = state;
            }
            if total > 0 {
                layer.current = current;
                layer.total = total;
            } else if matches!(state, LayerState::Downloaded | LayerState::Done) {
                layer.current = layer.total;
            }
        } else {
            let line = match id {
                Some(id) if !id.is_empty() => format!("{status} {id}"),
                _ => status.to_owned(),
            };
            self.message(&line);
        }
    }

    #[allow(
        clippy::expect_used,
        reason = "the layer was pushed on the previous line"
    )]
    #[allow(
        clippy::indexing_slicing,
        reason = "the index comes from a `position` search over the same list"
    )]
    fn layer(&mut self, id: &str) -> &mut Layer {
        if let Some(i) = self.layers.iter().position(|l| l.id == id) {
            return &mut self.layers[i];
        }
        self.layers.push(Layer {
            id: id.to_owned(),
            state: LayerState::Pending,
            current: 0,
            total: 0,
        });
        self.layers.last_mut().expect("just pushed")
    }

    fn message(&mut self, text: &str) {
        if text.is_empty() || self.messages.last().is_some_and(|m| m == text) {
            return;
        }
        self.messages.push(text.to_owned());
        if self.messages.len() > MAX_MESSAGES {
            self.messages.remove(0);
        }
    }

    /// Marks the transfer as complete. On success every layer is shown as done.
    pub fn finish(&mut self) {
        self.finished = true;
        if self.error.is_none() {
            for l in &mut self.layers {
                l.state = LayerState::Done;
            }
        }
    }

    #[must_use]
    pub fn layers_done(&self) -> usize {
        self.layers
            .iter()
            .filter(|l| l.state == LayerState::Done)
            .count()
    }

    /// Overall completion, 0.0–1.0, weighting layers by size when sizes are known.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "a progress ratio; losing precision beyond 2^52 bytes or layers is invisible"
    )]
    pub fn fraction(&self) -> Option<f64> {
        if self.layers.is_empty() {
            return None;
        }
        let known: Vec<&Layer> = self.layers.iter().filter(|l| l.total > 0).collect();
        if known.is_empty() {
            return Some(self.layers_done() as f64 / self.layers.len() as f64);
        }
        let total: u64 = known.iter().map(|l| l.total).sum();
        let done: u64 = known
            .iter()
            .map(|l| match l.state {
                LayerState::Done | LayerState::Downloaded => l.total,
                _ => l.current.min(l.total),
            })
            .sum();
        Some(done as f64 / total as f64)
    }
}

/// `sha256:<64 hex>` -> first 12 hex chars, matching Docker-style layer ids.
fn short_digest(digest: &str) -> String {
    digest
        .rsplit(':')
        .next()
        .unwrap_or(digest)
        .chars()
        .take(12)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(lines: &[&str]) -> TransferProgress {
        let mut p = TransferProgress::default();
        for l in lines {
            p.apply_line(l);
        }
        p
    }

    #[test]
    fn docker_style_layer_progress() {
        let p = apply(&[
            r#"{"status":"Pulling fs layer","progressDetail":{},"id":"aaa"}"#,
            r#"{"status":"Pulling fs layer","progressDetail":{},"id":"bbb"}"#,
            r#"{"status":"Downloading","progressDetail":{"current":50,"total":100},"id":"aaa"}"#,
            r#"{"status":"Downloading","progressDetail":{"current":10,"total":300},"id":"bbb"}"#,
        ]);
        assert_eq!(p.layers.len(), 2);
        assert_eq!(p.layers[0].state, LayerState::Active);
        assert_eq!(p.layers[0].fraction(), Some(0.5));
        // (50 + 10) / (100 + 300)
        assert!((p.fraction().unwrap() - 0.15).abs() < 1e-9);
        assert_eq!(p.layers_done(), 0);
    }

    #[test]
    fn completion_does_not_regress_and_counts_as_full() {
        let p = apply(&[
            r#"{"status":"Downloading","progressDetail":{"current":40,"total":100},"id":"aaa"}"#,
            r#"{"status":"Download complete","progressDetail":{},"id":"aaa"}"#,
            r#"{"status":"Already exists","progressDetail":{},"id":"bbb"}"#,
            r#"{"status":"Download complete","progressDetail":{},"id":"bbb"}"#,
        ]);
        assert_eq!(p.layers[0].state, LayerState::Downloaded);
        assert_eq!(p.layers[0].current, 100);
        assert_eq!(p.layers[1].state, LayerState::Done, "Done must stick");
        assert_eq!(p.fraction(), Some(1.0));
    }

    #[test]
    fn libpod_stream_lines() {
        let mut p = apply(&[
            r#"{"stream":"Trying to pull docker.io/library/x:1...\n"}"#,
            r#"{"stream":"Getting image source signatures\n"}"#,
            r#"{"stream":"Copying blob sha256:4f4fb700ef54461cfa02571ae0db9a0dc1e0cdb5577484a6d75e68dc38e8acc1\n"}"#,
            r#"{"stream":"Copying blob sha256:fea5b91588ca539ff8a89d7d5df6c6d65d6ab7bd89145ba57f32c302cf02ffbe skipped: already exists\n"}"#,
        ]);
        assert_eq!(p.layers.len(), 2);
        assert_eq!(p.layers[0].id, "4f4fb700ef54");
        assert_eq!(p.layers[0].state, LayerState::Active);
        assert_eq!(p.layers[1].state, LayerState::Done);
        assert_eq!(p.messages.len(), 2);
        assert_eq!(p.fraction(), Some(0.5));

        p.apply_line(r#"{"stream":"Copying config sha256:eab7\n"}"#);
        p.apply_line(r#"{"stream":"Writing manifest to image destination\n"}"#);
        assert_eq!(p.layers_done(), 2);
        p.apply_line(r#"{"images":["abc"],"id":"abc"}"#);
        assert_eq!(p.image_id.as_deref(), Some("abc"));
    }

    #[test]
    fn errors_are_captured_in_both_shapes() {
        let p = apply(&[r#"{"error":"manifest unknown","stream":""}"#]);
        assert_eq!(p.error.as_deref(), Some("manifest unknown"));
        let p = apply(&[r#"{"errorDetail":{"message":"denied"},"error":""}"#]);
        assert_eq!(p.error.as_deref(), Some("denied"));
        // An empty "error" field is not an error.
        let p = apply(&[r#"{"error":"","stream":"ok\n"}"#]);
        assert_eq!(p.error, None);
    }

    #[test]
    fn non_layer_statuses_become_messages() {
        let p = apply(&[
            r#"{"status":"Pulling from library/alpine","id":"3.20"}"#,
            r#"{"status":"The push refers to repository [localhost:5000/x:1]"}"#,
            "not json at all",
        ]);
        assert!(p.layers.is_empty());
        assert_eq!(p.messages.len(), 3);
        assert_eq!(p.messages[0], "Pulling from library/alpine 3.20");
    }

    #[test]
    fn finish_marks_layers_done_only_on_success() {
        let mut p = apply(&[r#"{"status":"Pulling fs layer","id":"a"}"#]);
        p.finish();
        assert_eq!(p.layers[0].state, LayerState::Done);
        assert!(p.finished);

        let mut p = apply(&[
            r#"{"status":"Pulling fs layer","id":"a"}"#,
            r#"{"error":"boom"}"#,
        ]);
        p.finish();
        assert_eq!(p.layers[0].state, LayerState::Pending);
    }
}
