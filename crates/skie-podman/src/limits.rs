//! Changing what a container that exists may use, and when it is started again (`podman update`).

use serde_json::{Map, Value, json};

use crate::{
    Client, RestartPolicy,
    client::url_encode,
    error::{Error, Result},
    run_spec::cpu_quota,
};

const MIB: u64 = 1024 * 1024;
/// Docker's minimum. With less, most programs are ended as soon as they start.
const MIN_MEMORY: u64 = 6 * MIB;

/// What a container may use, and when it is started again.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Limits {
    /// In bytes; `None` for as much as there is.
    pub memory: Option<u64>,
    /// As a number of cores; `None` for all.
    pub cpus: Option<f64>,
    pub restart: RestartPolicy,
    /// Memory and swap together, in bytes; -1 for no limit and 0 if Podman was not told.
    swap: i64,
    running: bool,
}

impl Limits {
    fn from_inspect(inspect: &Value) -> Self {
        let number = |path: &str| inspect.pointer(path).and_then(Value::as_i64).unwrap_or(0);
        let name = inspect
            .pointer("/HostConfig/RestartPolicy/Name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let retries = number("/HostConfig/RestartPolicy/MaximumRetryCount");
        Self {
            // Podman reports -1 where a limit was taken away.
            memory: u64::try_from(number("/HostConfig/Memory"))
                .ok()
                .filter(|&bytes| bytes > 0),
            cpus: cores(
                number("/HostConfig/CpuQuota"),
                number("/HostConfig/CpuPeriod"),
            )
            .or_else(|| cores(number("/HostConfig/NanoCpus"), 1_000_000_000)),
            restart: match name {
                "always" => RestartPolicy::Always,
                "unless-stopped" => RestartPolicy::UnlessStopped,
                "on-failure" => RestartPolicy::OnFailure(u32::try_from(retries).unwrap_or(0)),
                _ => RestartPolicy::No,
            },
            swap: number("/HostConfig/MemorySwap"),
            running: inspect
                .pointer("/State/Running")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// Whether changes apply at once, rather than at the next start.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        self.running
    }

    /// The memory limit as one would type it: `2g` or `512m`, rounded up; empty for none.
    #[must_use]
    pub fn memory_text(&self) -> String {
        self.memory.map_or_else(String::new, |bytes| {
            let mebibytes = bytes.div_ceil(MIB);
            if mebibytes.is_multiple_of(1024) {
                format!("{}g", mebibytes / 1024)
            } else {
                format!("{mebibytes}m")
            }
        })
    }

    /// The CPU limit as one would type it; empty for none.
    #[must_use]
    pub fn cpus_text(&self) -> String {
        self.cpus.map_or_else(String::new, |cpus| cpus.to_string())
    }

    /// Says what is wrong with these limits, if anything is.
    ///
    /// # Errors
    ///
    /// When there would be too little memory to run anything.
    pub fn check(&self) -> std::result::Result<(), String> {
        if self.memory.is_some_and(|bytes| bytes < MIN_MEMORY) {
            return Err("Memory: a container needs at least 6m".into());
        }
        Ok(())
    }

    /// The request that turns `before` into this; `None` if nothing is different.
    fn request(&self, before: &Self) -> Option<(String, Value)> {
        // Podman shows changes to a stopped container only once it runs, so `before` can be out of
        // date. Sending everything is right in any case then.
        let all = !before.running;
        let mut body = Map::new();
        if all || self.memory != before.memory {
            let memory = self.memory.and_then(|bytes| i64::try_from(bytes).ok());
            // As `podman run` does it: as much swap as memory. A limit for both that is lower than
            // the one for memory alone would be refused.
            let swap = match memory {
                Some(_) if self.memory == before.memory && before.swap != 0 => before.swap,
                Some(bytes) => bytes.saturating_mul(2),
                None => -1,
            };
            let limits = json!({"limit": memory.unwrap_or(-1), "swap": swap});
            body.insert("memory".into(), limits);
        }
        if all || self.cpus != before.cpus {
            let (quota, period) = self.cpus.map_or_else(|| (-1, cpu_quota(0.0).1), cpu_quota);
            body.insert("cpu".into(), json!({"quota": quota, "period": period}));
        }
        let query = if all || self.restart != before.restart {
            match self.restart {
                RestartPolicy::OnFailure(retries) if retries > 0 => {
                    format!("?restartPolicy=on-failure&restartRetries={retries}")
                }
                policy => format!("?restartPolicy={}", policy.name()),
            }
        } else {
            String::new()
        };
        (!body.is_empty() || !query.is_empty()).then_some((query, Value::Object(body)))
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "CPU quotas are far below what an f64 holds exactly"
)]
fn cores(quota: i64, period: i64) -> Option<f64> {
    (quota > 0 && period > 0).then(|| quota as f64 / period as f64)
}

impl Client {
    /// What a container may use now.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn limits(&self, id: &str) -> Result<Limits> {
        let inspect: Value =
            self.get_json(&format!("/libpod/containers/{}/json", url_encode(id)))?;
        Ok(Limits::from_inspect(&inspect))
    }

    /// Changes a container's limits from `before`, which [`Client::limits`] gave. A running
    /// container has them at once, a stopped one when it is started.
    ///
    /// # Errors
    ///
    /// Returns an error if the limits are too low, the Podman socket cannot be reached, or Podman
    /// answers with a non-2xx status.
    pub fn set_limits(&self, id: &str, before: &Limits, limits: &Limits) -> Result<()> {
        limits.check().map_err(Error::Invalid)?;
        let Some((query, body)) = limits.request(before) else {
            return Ok(());
        };
        self.send(
            "POST",
            &format!("/libpod/containers/{}/update{query}", url_encode(id)),
            Some(&serde_json::to_vec(&body)?),
        )
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};

    fn inspect(running: bool, host: &Value) -> Limits {
        Limits::from_inspect(&json!({"State": {"Running": running}, "HostConfig": host}))
    }

    #[test]
    fn limits_are_read_as_they_would_be_typed() {
        let limits = inspect(
            true,
            &json!({
                "Memory": 512 * MIB, "CpuQuota": 150_000, "CpuPeriod": 100_000,
                "RestartPolicy": {"Name": "on-failure", "MaximumRetryCount": 3},
            }),
        );
        assert_eq!(limits.memory_text(), "512m");
        assert_eq!(limits.cpus_text(), "1.5");
        assert_eq!(limits.restart, RestartPolicy::OnFailure(3));
        assert!(limits.is_running());

        // What Podman reports where limits were taken away.
        let none = inspect(
            true,
            &json!({"Memory": -1, "NanoCpus": -10_000, "CpuQuota": -1, "CpuPeriod": 100_000}),
        );
        assert_eq!((none.memory, none.cpus), (None, None));
        assert_eq!(none.memory_text() + &none.cpus_text(), "");

        let other = inspect(
            false,
            &json!({"Memory": 2048 * MIB, "NanoCpus": 500_000_000}),
        );
        assert_eq!(other.memory_text(), "2g");
        assert_eq!(other.cpus_text(), "0.5");
        assert_eq!(
            inspect(true, &json!({"Memory": 1_000_000})).memory_text(),
            "1m"
        );
    }

    #[test]
    fn a_running_container_gets_only_what_changed() {
        let before = inspect(true, &json!({"Memory": 512 * MIB, "MemorySwap": 600 * MIB}));
        assert_eq!(before.request(&before), None);
        let after = Limits {
            restart: RestartPolicy::OnFailure(2),
            ..before
        };
        assert_eq!(
            after.request(&before),
            Some((
                "?restartPolicy=on-failure&restartRetries=2".into(),
                json!({})
            ))
        );
        let after = Limits {
            memory: Some(MIB * 1024),
            cpus: Some(0.5),
            ..before
        };
        assert_eq!(
            after.request(&before),
            Some((
                String::new(),
                json!({
                    "memory": {"limit": 1024 * MIB, "swap": 2048 * MIB},
                    "cpu": {"quota": 50_000, "period": 100_000},
                })
            ))
        );
        let after = Limits {
            memory: None,
            ..before
        };
        assert_eq!(
            after.request(&before),
            Some((String::new(), json!({"memory": {"limit": -1, "swap": -1}})))
        );
    }

    #[test]
    fn a_stopped_container_gets_everything() {
        let before = inspect(
            false,
            &json!({"Memory": 512 * MIB, "MemorySwap": 600 * MIB}),
        );
        assert_eq!(
            before.request(&before),
            Some((
                "?restartPolicy=no".into(),
                json!({
                    "memory": {"limit": 512 * MIB, "swap": 600 * MIB},
                    "cpu": {"quota": -1, "period": 100_000},
                })
            ))
        );
    }

    #[test]
    fn limits_are_checked_and_sent() {
        let (client, server) = serve(
            "limits",
            vec![ok(r#"{"State":{"Running":true},"HostConfig":{}}"#), ok("")],
        );
        let before = client.limits("abc").unwrap();
        let with = |memory| Limits {
            memory: Some(memory),
            ..before
        };
        let error = client.set_limits("abc", &before, &with(1000)).unwrap_err();
        assert!(error.to_string().contains("at least 6m"), "{error}");
        client.set_limits("abc", &before, &before).unwrap();
        client.set_limits("abc", &before, &with(8 * MIB)).unwrap();
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("GET /v5.0.0/libpod/containers/abc/json "));
        assert!(requests[1].starts_with("POST /v5.0.0/libpod/containers/abc/update "));
        assert!(
            requests[1].contains(r#""limit":8388608"#),
            "{}",
            requests[1]
        );
    }
}
