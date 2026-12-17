//! Container resource statistics: parsing `/libpod/containers/stats` and deriving rates.
//!
//! With `stream=false` Podman reports *cumulative* CPU time (`CPUNano`) alongside a wall-clock
//! `SystemNano`, so CPU usage is the delta of the former over the delta of the latter between two
//! polls. 100% means one fully busy core (the same convention as `docker stats`).

use std::collections::{HashMap, VecDeque};

use serde::Deserialize;

use crate::{client::Client, error::Result};

fn nullable<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct NetStats {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

/// One container's entry in the stats report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RawStats {
    #[serde(rename = "ContainerID")]
    pub id: String,
    #[serde(rename = "Name")]
    pub name: String,
    /// Cumulative CPU time in nanoseconds.
    #[serde(rename = "CPUNano")]
    pub cpu_nano: u64,
    /// Wall-clock time of the measurement in nanoseconds.
    #[serde(rename = "SystemNano")]
    pub system_nano: u64,
    #[serde(rename = "MemUsage")]
    pub mem_usage: u64,
    #[serde(rename = "MemLimit")]
    pub mem_limit: u64,
    #[serde(rename = "Network", deserialize_with = "nullable")]
    pub network: HashMap<String, NetStats>,
    #[serde(rename = "BlockInput")]
    pub block_input: u64,
    #[serde(rename = "BlockOutput")]
    pub block_output: u64,
    #[serde(rename = "PIDs")]
    pub pids: u64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Report {
    #[serde(rename = "Error")]
    error: Option<serde_json::Value>,
    #[serde(rename = "Stats", deserialize_with = "nullable")]
    stats: Vec<RawStats>,
}

/// Parses a `/libpod/containers/stats` response body.
///
/// # Errors
///
/// Returns an error if `body` is not a stats report, or [`crate::Error::Api`] if the report carries an
/// `Error`.
pub fn parse_report(body: &[u8]) -> Result<Vec<RawStats>> {
    let report: Report = serde_json::from_slice(body)?;
    if let Some(err) = report.error.filter(|e| !e.is_null()) {
        let message = err
            .get("Message")
            .and_then(|m| m.as_str())
            .map_or_else(|| err.to_string(), str::to_owned);
        return Err(crate::Error::Api {
            status: 500,
            message,
        });
    }
    Ok(report.stats)
}

impl Client {
    /// A single stats snapshot for the given containers, or for every running one when empty.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the report is malformed or carries an `Error` (e.g. a container is not running).
    pub fn container_stats(&self, ids: &[&str]) -> Result<Vec<RawStats>> {
        let mut target = String::from("/libpod/containers/stats?stream=false");
        for id in ids {
            target.push_str("&containers=");
            target.push_str(&crate::client::url_encode(id));
        }
        let resp = self.send("GET", &target, None)?;
        parse_report(&resp.body)
    }
}

/// A raw measurement reduced to the counters we difference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sample {
    pub system_nano: u64,
    pub cpu_nano: u64,
    pub mem_usage: u64,
    pub mem_limit: u64,
    pub net_rx: u64,
    pub net_tx: u64,
    pub block_in: u64,
    pub block_out: u64,
    pub pids: u64,
}

impl From<&RawStats> for Sample {
    fn from(r: &RawStats) -> Self {
        Self {
            system_nano: r.system_nano,
            cpu_nano: r.cpu_nano,
            mem_usage: r.mem_usage,
            mem_limit: r.mem_limit,
            net_rx: r.network.values().map(|n| n.rx_bytes).sum(),
            net_tx: r.network.values().map(|n| n.tx_bytes).sum(),
            block_in: r.block_input,
            block_out: r.block_output,
            pids: r.pids,
        }
    }
}

/// CPU usage between two samples, in percent of one core. `None` when the interval is empty or
/// the counter went backwards (the container restarted).
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "a percentage for display; nanosecond deltas beyond 2^52 (52 days) lose only sub-ns precision"
)]
pub fn cpu_percent(prev: &Sample, cur: &Sample) -> Option<f64> {
    let wall = cur
        .system_nano
        .checked_sub(prev.system_nano)
        .filter(|d| *d > 0)?;
    let cpu = cur.cpu_nano.checked_sub(prev.cpu_nano)?;
    Some(cpu as f64 / wall as f64 * 100.0)
}

/// Bytes per second of a monotonically increasing counter.
#[expect(
    clippy::cast_precision_loss,
    reason = "a rate for display; precision lost beyond 2^52 bytes or ns is invisible"
)]
pub fn rate(prev: &Sample, cur: &Sample, field: fn(&Sample) -> u64) -> Option<f64> {
    let wall = cur
        .system_nano
        .checked_sub(prev.system_nano)
        .filter(|d| *d > 0)?;
    let delta = field(cur).checked_sub(field(prev))?;
    Some(delta as f64 / (wall as f64 / 1e9))
}

/// A derived data point for charts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub cpu_percent: f64,
    pub mem_usage: u64,
    pub mem_limit: u64,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    pub block_read_bps: f64,
    pub block_write_bps: f64,
    pub pids: u64,
}

impl Point {
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "a percentage for display; precision lost beyond 2^52 bytes is invisible"
    )]
    pub fn mem_percent(&self) -> f64 {
        if self.mem_limit == 0 {
            0.0
        } else {
            self.mem_usage as f64 / self.mem_limit as f64 * 100.0
        }
    }
}

/// Number of points kept per container (at ~2 s per sample, about two minutes).
pub const HISTORY_LEN: usize = 60;

/// Rolling history for one container.
#[derive(Debug, Clone, Default)]
pub struct History {
    last: Option<Sample>,
    pub points: VecDeque<Point>,
}

impl History {
    /// Records `sample`; returns the derived point when there was a previous sample to diff.
    pub fn push(&mut self, sample: Sample) -> Option<Point> {
        let point = self.last.as_ref().and_then(|prev| {
            Some(Point {
                cpu_percent: cpu_percent(prev, &sample)?,
                mem_usage: sample.mem_usage,
                mem_limit: sample.mem_limit,
                net_rx_bps: rate(prev, &sample, |s| s.net_rx).unwrap_or(0.0),
                net_tx_bps: rate(prev, &sample, |s| s.net_tx).unwrap_or(0.0),
                block_read_bps: rate(prev, &sample, |s| s.block_in).unwrap_or(0.0),
                block_write_bps: rate(prev, &sample, |s| s.block_out).unwrap_or(0.0),
                pids: sample.pids,
            })
        });
        self.last = Some(sample);
        if let Some(p) = point {
            if self.points.len() == HISTORY_LEN {
                self.points.pop_front();
            }
            self.points.push_back(p);
        }
        point
    }

    #[must_use]
    pub fn latest(&self) -> Option<&Point> {
        self.points.back()
    }
}

/// Histories for every running container, fed by successive stats reports.
#[derive(Debug, Clone, Default)]
pub struct StatsTracker {
    pub containers: HashMap<String, History>,
}

impl StatsTracker {
    /// Folds in a report; containers missing from it (stopped or removed) are dropped.
    pub fn update(&mut self, report: &[RawStats]) {
        self.containers
            .retain(|id, _| report.iter().any(|r| &r.id == id));
        for raw in report {
            self.containers
                .entry(raw.id.clone())
                .or_default()
                .push(Sample::from(raw));
        }
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&History> {
        self.containers.get(id)
    }

    /// Sum over containers that have a derived point: total CPU (percent of one core) and memory.
    pub fn totals(&self) -> Totals {
        self.containers
            .values()
            .filter_map(History::latest)
            .fold(Totals::default(), |mut t, p| {
                t.cpu_percent += p.cpu_percent;
                t.mem_usage += p.mem_usage;
                t.net_rx_bps += p.net_rx_bps;
                t.net_tx_bps += p.net_tx_bps;
                t.containers += 1;
                t
            })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
    pub cpu_percent: f64,
    pub mem_usage: u64,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    pub containers: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const REPORT: &str = r#"{"Error":null,"Stats":[{
        "AvgCPU":0.2,"ContainerID":"abc","Name":"web","PerCPU":null,"CPU":0.2,
        "CPUNano":9215000,"CPUSystemNano":9215,"SystemNano":1795775307187953535,
        "MemUsage":458752,"MemLimit":4075700224,"MemPerc":0.011,
        "Network":{"eth0":{"RxBytes":586,"RxDropped":0,"TxBytes":558},"eth1":{"RxBytes":14,"TxBytes":2}},
        "BlockInput":10,"BlockOutput":20,"PIDs":3,"UpTime":9215000,"Duration":9215000}]}"#;

    #[test]
    fn parses_a_report() {
        let stats = parse_report(REPORT.as_bytes()).unwrap();
        assert_eq!(stats.len(), 1);
        let s = &stats[0];
        assert_eq!((s.id.as_str(), s.name.as_str()), ("abc", "web"));
        assert_eq!(s.mem_usage, 0x0007_0000);
        let sample = Sample::from(s);
        assert_eq!((sample.net_rx, sample.net_tx), (600, 560));
        assert_eq!(sample.pids, 3);
    }

    #[test]
    fn tolerates_empty_and_null_reports() {
        assert!(
            parse_report(br#"{"Error":null,"Stats":null}"#)
                .unwrap()
                .is_empty()
        );
        assert!(parse_report(b"{}").unwrap().is_empty());
        let one = parse_report(br#"{"Stats":[{"ContainerID":"x","Network":null}]}"#).unwrap();
        assert!(one[0].network.is_empty());
    }

    #[test]
    fn surfaces_report_errors() {
        let err =
            parse_report(br#"{"Error":{"Message":"no such container"},"Stats":[]}"#).unwrap_err();
        assert!(err.to_string().contains("no such container"));
    }

    fn nanos(secs: f64) -> u64 {
        u64::try_from(Duration::from_secs_f64(secs).as_nanos()).unwrap()
    }

    fn sample(system_s: f64, cpu_s: f64) -> Sample {
        Sample {
            system_nano: nanos(system_s),
            cpu_nano: nanos(cpu_s),
            ..Default::default()
        }
    }

    #[test]
    fn cpu_percent_is_cpu_delta_over_wall_delta() {
        // 1s of CPU in 2s of wall time = 50% of one core.
        let p = cpu_percent(&sample(10.0, 5.0), &sample(12.0, 6.0)).unwrap();
        assert!((p - 50.0).abs() < 1e-9, "{p}");
        // Two cores saturated for the whole interval = 200%.
        let p = cpu_percent(&sample(0.0, 0.0), &sample(1.0, 2.0)).unwrap();
        assert!((p - 200.0).abs() < 1e-9);
        // Idle.
        assert_eq!(cpu_percent(&sample(1.0, 3.0), &sample(2.0, 3.0)), Some(0.0));
    }

    #[test]
    fn cpu_percent_rejects_degenerate_intervals() {
        assert_eq!(cpu_percent(&sample(1.0, 1.0), &sample(1.0, 2.0)), None); // no time passed
        assert_eq!(cpu_percent(&sample(2.0, 1.0), &sample(1.0, 2.0)), None); // clock went back
        assert_eq!(cpu_percent(&sample(1.0, 5.0), &sample(2.0, 1.0)), None); // restarted container
    }

    #[test]
    fn byte_rates_use_seconds() {
        let mut a = sample(0.0, 0.0);
        let mut b = sample(2.0, 0.0);
        a.net_rx = 1000;
        b.net_rx = 5000;
        assert_eq!(rate(&a, &b, |s| s.net_rx), Some(2000.0));
        assert_eq!(rate(&b, &a, |s| s.net_rx), None);
    }

    #[test]
    fn history_needs_two_samples_and_caps_its_length() {
        let mut h = History::default();
        assert!(h.push(sample(0.0, 0.0)).is_none());
        assert!(h.latest().is_none());
        for i in 1..=(HISTORY_LEN + 10) {
            let i = f64::from(u32::try_from(i).unwrap());
            let p = h.push(sample(i, i * 0.25)).unwrap();
            assert!((p.cpu_percent - 25.0).abs() < 1e-9);
        }
        assert_eq!(h.points.len(), HISTORY_LEN);
    }

    #[test]
    fn tracker_drops_stopped_containers_and_sums_totals() {
        let raw = |id: &str, t: f64, cpu: f64, mem: u64| RawStats {
            id: id.into(),
            system_nano: nanos(t),
            cpu_nano: nanos(cpu),
            mem_usage: mem,
            ..Default::default()
        };
        let mut t = StatsTracker::default();
        t.update(&[raw("a", 0.0, 0.0, 100), raw("b", 0.0, 0.0, 200)]);
        assert_eq!(t.totals().containers, 0);
        t.update(&[raw("a", 1.0, 0.5, 110), raw("b", 1.0, 0.25, 210)]);
        let totals = t.totals();
        assert_eq!(totals.containers, 2);
        assert!((totals.cpu_percent - 75.0).abs() < 1e-9);
        assert_eq!(totals.mem_usage, 320);
        t.update(&[raw("a", 2.0, 1.0, 120)]);
        assert!(t.get("b").is_none());
        assert_eq!(t.totals().containers, 1);
    }
}
