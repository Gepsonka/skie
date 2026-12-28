//! What the detail tabs show, as text: summaries built from `inspect` output, processes and
//! image history. Pure, so it is tested without an engine.

use serde_json::Value;
use skie_extensions::{ImageReport, Severity};
use skie_podman::models::{Container, PortMapping, parse_rfc3339};
use skie_podman::stats::History;
use skie_podman::{
    Connections, HealthCheck, HistoryEntry, PlatformImage, Processes, SshConnection,
};

use crate::fmt::{bar, format_age, format_size, sparkline};

/// Width of the labels in front of the values.
const LABEL: usize = 16;
/// Width of the usage histories.
const GRAPH: usize = 40;

/// Lines of labelled values, in sections.
#[derive(Debug, Default)]
pub struct Text(String);

impl Text {
    /// A line with a label; left out when there is nothing to say.
    pub fn pair(&mut self, label: &str, value: &str) {
        if !value.is_empty() {
            for part in [&format!("{label:<LABEL$}"), value, "\n"] {
                self.0.push_str(part);
            }
        }
    }

    /// Several values under one label, one per line.
    pub fn pairs(&mut self, label: &str, values: impl IntoIterator<Item = String>) {
        let mut label = label;
        for value in values {
            self.pair(label, &value);
            label = "";
        }
    }

    /// A heading, with an empty line before it.
    pub fn heading(&mut self, title: &str) {
        if !self.0.is_empty() {
            self.0.push('\n');
        }
        self.line(title);
    }

    /// A line of its own.
    pub fn line(&mut self, line: &str) {
        self.0.push_str(line);
        self.0.push('\n');
    }

    /// The whole text.
    #[must_use]
    pub fn finish(self) -> String {
        self.0
    }
}

/// The string at a JSON pointer, or nothing.
fn string<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn number(value: &Value, pointer: &str) -> i64 {
    value.pointer(pointer).and_then(Value::as_i64).unwrap_or(0)
}

/// The strings of an array joined by spaces, or a plain string as it is.
fn words(value: &Value, pointer: &str) -> String {
    match value.pointer(pointer) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// `2026-01-05 10:00:00 (3 days ago)`, or nothing for the zero time.
fn when(timestamp: &str, now: i64) -> String {
    let Some(at) = parse_rfc3339(timestamp).filter(|at| *at > 0) else {
        return String::new();
    };
    let clock: String = timestamp
        .chars()
        .take(19)
        .map(|letter| if letter == 'T' { ' ' } else { letter })
        .collect();
    format!("{clock} ({})", format_age(at, now))
}

/// The labels, sorted by name.
fn labels(value: &Value, pointer: &str) -> Vec<String> {
    let mut found: Vec<String> = value
        .pointer(pointer)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(key, value)| format!("{key}={}", value.as_str().unwrap_or_default()))
        .collect();
    found.sort();
    found
}

/// The published ports of an `inspect` answer: `http://localhost:8080 → 80/tcp`.
fn ports(inspect: &Value, engine: Option<&SshConnection>) -> Vec<String> {
    let mut found = Vec::new();
    let published = inspect
        .pointer("/NetworkSettings/Ports")
        .and_then(Value::as_object);
    for (inside, hosts) in published.into_iter().flatten() {
        for host in hosts.as_array().into_iter().flatten() {
            let (port, protocol) = inside.split_once('/').unwrap_or((inside, "tcp"));
            let mapping = PortMapping {
                host_ip: string(host, "/HostIp").to_owned(),
                host_port: string(host, "/HostPort").parse().unwrap_or(0),
                container_port: port.parse().unwrap_or(0),
                range: 1,
                protocol: protocol.to_owned(),
            };
            let from = mapping
                .url_on(engine)
                .unwrap_or_else(|| mapping.host_port.to_string());
            found.push(format!("{from} → {inside}"));
        }
    }
    found.sort();
    found
}

/// A container: what it is, how it is doing, and what it is connected to.
#[must_use]
pub fn container(
    inspect: &Value,
    engine: Option<&SshConnection>,
    usage: Option<&History>,
    now: i64,
) -> String {
    let mut text = Text::default();
    let status = string(inspect, "/State/Status");
    let exit = number(inspect, "/State/ExitCode");
    let state = match status {
        "exited" | "stopped" => format!("{status} with code {exit}"),
        _ => status.to_owned(),
    };
    text.pair("State", &state);
    text.pair("Image", string(inspect, "/ImageName"));
    text.pair("Id", string(inspect, "/Id"));
    text.pair("Created", &when(string(inspect, "/Created"), now));
    text.pair("Started", &when(string(inspect, "/State/StartedAt"), now));
    if matches!(status, "exited" | "stopped") {
        text.pair("Finished", &when(string(inspect, "/State/FinishedAt"), now));
    }
    text.pair("Entrypoint", &words(inspect, "/Config/Entrypoint"));
    text.pair("Command", &words(inspect, "/Config/Cmd"));
    text.pair("Directory", string(inspect, "/Config/WorkingDir"));
    text.pair("User", string(inspect, "/Config/User"));
    text.pair("Hostname", string(inspect, "/Config/Hostname"));
    text.pair("Restart", string(inspect, "/HostConfig/RestartPolicy/Name"));
    let memory = number(inspect, "/HostConfig/Memory");
    if memory > 0 {
        text.pair("Memory limit", &format_size(memory));
    }
    let quota = number(inspect, "/HostConfig/CpuQuota");
    let period = number(inspect, "/HostConfig/CpuPeriod");
    if quota > 0 && period > 0 {
        let hundredths = quota.saturating_mul(100) / period;
        let (cores, part) = (hundredths / 100, hundredths % 100);
        text.pair("CPU limit", &format!("{cores}.{part:02}"));
    }
    text.pairs("Ports", ports(inspect, engine));

    if let Some(point) = usage.and_then(History::latest) {
        text.heading("Usage");
        let history = |value: fn(&skie_podman::stats::Point) -> f64, top| {
            let values: Vec<f64> = usage
                .into_iter()
                .flat_map(|history| history.points.iter().map(value))
                .collect();
            sparkline(&values, GRAPH, top)
        };
        text.pair(
            "CPU",
            &format!(
                "{:>6.1}%    {}",
                point.cpu_percent,
                history(|point| point.cpu_percent, 10.0)
            ),
        );
        text.pair(
            "Memory",
            &format!(
                "{:>9}  {} of {}",
                size(point.mem_usage),
                bar(point.mem_percent() / 100.0, GRAPH / 2),
                size(point.mem_limit)
            ),
        );
        text.pair(
            "Network",
            &format!(
                "{}/s in, {}/s out",
                rate(point.net_rx_bps),
                rate(point.net_tx_bps)
            ),
        );
        text.pair("Processes", &point.pids.to_string());
    }

    if let Some(health) = HealthCheck::from_inspect(inspect) {
        text.heading("Health check (H runs it now)");
        text.pair("Status", &health.status);
        text.pair("Runs", &health.command);
        if health.failures > 0 {
            text.pair("Failed", &format!("{} in a row", health.failures));
        }
        text.pairs("Last output", health.output.lines().map(str::to_owned));
    }

    let connections = Connections::from_inspect(inspect);
    if !connections.networks.is_empty() {
        text.heading("Networks");
        for network in &connections.networks {
            text.pair(&network.network, &shown(&network.addresses.join(", ")));
        }
    } else if !connections.mode.is_empty() {
        text.heading("Networks");
        text.pair("Mode", &connections.mode);
    }

    let mounts = inspect.pointer("/Mounts").and_then(Value::as_array);
    if let Some(mounts) = mounts.filter(|mounts| !mounts.is_empty()) {
        text.heading("Volumes");
        for mount in mounts {
            let name = string(mount, "/Name");
            let source = if name.is_empty() {
                string(mount, "/Source")
            } else {
                name
            };
            let access = if mount.pointer("/RW") == Some(&Value::Bool(false)) {
                " (read-only)"
            } else {
                ""
            };
            text.line(&format!(
                "{} ← {source}{access}",
                string(mount, "/Destination")
            ));
        }
    }

    let labels = labels(inspect, "/Config/Labels");
    if !labels.is_empty() {
        text.heading("Labels");
        for label in labels {
            text.line(&label);
        }
    }
    text.finish()
}

/// Something in place of an empty value, so that its line is not left out.
fn shown(text: &str) -> String {
    if text.is_empty() {
        "no address".to_owned()
    } else {
        text.to_owned()
    }
}

fn size(bytes: u64) -> String {
    format_size(i64::try_from(bytes).unwrap_or(i64::MAX))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::as_conversions,
    reason = "a rate is far below what an i64 holds, and `as` saturates"
)]
fn rate(bytes: f64) -> String {
    format_size(bytes as i64)
}

/// The containers that use something, or a line saying that none do.
fn users(text: &mut Text, containers: &[Container]) {
    text.heading("Used by");
    if containers.is_empty() {
        text.line("no container");
    }
    for container in containers {
        text.pair(container.name(), &format!(" {}", container.state));
    }
}

/// A pod and its containers.
#[must_use]
pub fn pod(inspect: &Value, now: i64) -> String {
    let mut text = Text::default();
    text.pair("State", string(inspect, "/State"));
    text.pair("Id", string(inspect, "/Id"));
    text.pair("Created", &when(string(inspect, "/Created"), now));
    text.pair("Hostname", string(inspect, "/Hostname"));
    text.pair("Shares", &words(inspect, "/SharedNamespaces"));
    text.heading("Containers");
    let infra = string(inspect, "/InfraContainerID");
    let containers = inspect.pointer("/Containers").and_then(Value::as_array);
    for container in containers.into_iter().flatten() {
        let role = if string(container, "/Id") == infra {
            " (holds the pod together)"
        } else {
            ""
        };
        text.line(&format!(
            "{}  {}{role}",
            string(container, "/Name"),
            string(container, "/State")
        ));
    }
    text.finish()
}

/// A volume and the containers that use it.
#[must_use]
pub fn volume(inspect: &Value, containers: &[Container], now: i64) -> String {
    let mut text = Text::default();
    text.pair("Name", string(inspect, "/Name"));
    text.pair("Driver", string(inspect, "/Driver"));
    text.pair("Created", &when(string(inspect, "/CreatedAt"), now));
    text.pair("Mountpoint", string(inspect, "/Mountpoint"));
    text.pairs("Labels", labels(inspect, "/Labels"));
    users(&mut text, containers);
    text.finish()
}

/// A network and the containers in it.
#[must_use]
pub fn network(inspect: &Value, containers: &[Container], now: i64) -> String {
    let mut text = Text::default();
    text.pair("Name", string(inspect, "/name"));
    text.pair("Driver", string(inspect, "/driver"));
    text.pair("Interface", string(inspect, "/network_interface"));
    text.pair("Created", &when(string(inspect, "/created"), now));
    let subnets = inspect.pointer("/subnets").and_then(Value::as_array);
    text.pairs(
        "Subnets",
        subnets.into_iter().flatten().map(|subnet| {
            format!(
                "{} via {}",
                string(subnet, "/subnet"),
                string(subnet, "/gateway")
            )
        }),
    );
    for (label, key) in [
        ("DNS", "/dns_enabled"),
        ("Internal", "/internal"),
        ("IPv6", "/ipv6_enabled"),
    ] {
        let on = inspect.pointer(key) == Some(&Value::Bool(true));
        text.pair(label, if on { "yes" } else { "no" });
    }
    let servers = inspect
        .pointer("/network_dns_servers")
        .and_then(Value::as_array);
    text.pairs(
        "DNS servers",
        servers
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    text.pairs("Labels", labels(inspect, "/labels"));
    users(&mut text, containers);
    text.finish()
}

/// An image, its platforms when it has several, and the containers made from it.
#[must_use]
pub fn image(
    inspect: &Value,
    platforms: &[PlatformImage],
    containers: &[Container],
    now: i64,
) -> String {
    let mut text = Text::default();
    text.pairs(
        "Names",
        inspect
            .pointer("/RepoTags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    text.pair("Id", string(inspect, "/Id"));
    text.pair("Created", &when(string(inspect, "/Created"), now));
    let size = number(inspect, "/Size");
    if size > 0 {
        text.pair("Size", &format_size(size));
    }
    let architecture = string(inspect, "/Architecture");
    if !architecture.is_empty() {
        text.pair(
            "Platform",
            &format!("{}/{architecture}", string(inspect, "/Os")),
        );
    }
    text.pairs(
        "Platforms",
        platforms.iter().map(|image| image.platform.clone()),
    );
    text.pair("Entrypoint", &words(inspect, "/Config/Entrypoint"));
    text.pair("Command", &words(inspect, "/Config/Cmd"));
    text.pair("Directory", string(inspect, "/Config/WorkingDir"));
    text.pair("User", string(inspect, "/Config/User"));
    let exposed = inspect
        .pointer("/Config/ExposedPorts")
        .and_then(Value::as_object);
    text.pair(
        "Exposes",
        &exposed
            .into_iter()
            .flatten()
            .map(|(port, _)| port.clone())
            .collect::<Vec<_>>()
            .join(", "),
    );
    users(&mut text, containers);
    text.finish()
}

/// How an image was built, newest step first.
#[must_use]
pub fn history(steps: &[HistoryEntry], now: i64) -> String {
    let mut text = Text::default();
    for step in steps {
        let size = if step.size > 0 {
            format_size(step.size)
        } else {
            String::new()
        };
        text.line(&format!(
            "{size:>9}  {:<14}  {}",
            format_age(step.created, now),
            step.instruction()
        ));
    }
    text.finish()
}

/// How wide the prose of an extension gets.
const WRAP: usize = 72;

/// The words of `text` in lines of at most `width` characters, but for longer words.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for paragraph in text.lines().filter(|line| !line.trim().is_empty()) {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let longer = line
                .chars()
                .count()
                .saturating_add(word.chars().count())
                .saturating_add(1);
            if !line.is_empty() && longer > width {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines
}

/// Starts the line of something that is fine.
pub const PASSED: &str = "✓";
/// Starts the line of something that is not.
pub const FAILED: &str = "✗";

/// What the extensions that check images think of one, the worst first.
#[must_use]
pub fn checks(reports: &[ImageReport]) -> String {
    let mut text = Text::default();
    for report in reports {
        text.heading(&report.checker);
        let checks = match &report.result {
            Ok(checks) => checks,
            Err(error) => {
                text.line(&format!("{FAILED} Could not check this image"));
                for line in wrap(error, WRAP) {
                    text.line(&format!("  {line}"));
                }
                continue;
            }
        };
        if checks.is_empty() {
            text.line("  Nothing to say about this image");
        }
        for check in checks {
            let mark = if check.passed { PASSED } else { FAILED };
            let severity = check.severity.map_or("", Severity::label);
            text.line(&format!("{mark} {severity:<8}  {}", check.name));
            for line in wrap(&check.description, WRAP) {
                text.line(&format!("{:12}{line}", ""));
            }
        }
    }
    if reports.is_empty() {
        text.line("No extension that checks images is running");
    }
    text.finish()
}

/// What runs in a container, as columns.
#[must_use]
pub fn processes(found: &Processes) -> String {
    let rows: Vec<&Vec<String>> = std::iter::once(&found.titles)
        .chain(&found.processes)
        .collect();
    let last = found.titles.len().saturating_sub(1);
    let widths: Vec<usize> = (0..found.titles.len())
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut text = Text::default();
    for row in rows {
        let line: Vec<String> = row
            .iter()
            .zip(&widths)
            .enumerate()
            .map(|(column, (cell, width))| {
                if column == last {
                    cell.clone()
                } else {
                    format!("{cell:<width$}")
                }
            })
            .collect();
        text.line(&line.join("  "));
    }
    text.finish()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use skie_extensions::{ImageCheck, ImageReport, Severity};
    use skie_podman::models::Container;
    use skie_podman::{HistoryEntry, PlatformImage, Processes};

    use super::{checks, container, history, image, network, pod, processes, volume};

    const NOW: i64 = 1_767_607_200;

    fn user(name: &str) -> Container {
        Container {
            names: vec![name.to_owned()],
            state: "running".to_owned(),
            ..Container::default()
        }
    }

    #[test]
    fn checks_say_what_is_wrong_and_who_says_so() {
        let check = |name: &str, passed, severity, description: &str| ImageCheck {
            name: name.to_owned(),
            passed,
            severity,
            description: description.to_owned(),
        };
        let report = |checker: &str, result| ImageReport {
            checker: checker.to_owned(),
            result,
        };
        let text = checks(&[
            report(
                "Scanner",
                Ok(vec![
                    check(
                        "Old libssl",
                        false,
                        Some(Severity::Critical),
                        &format!("Update it.\n\n{}", "word ".repeat(20)),
                    ),
                    check("Unrated", false, None, ""),
                    check("Small", true, None, ""),
                ]),
            ),
            report("Broken", Err("no database".to_owned())),
            report("Silent", Ok(Vec::new())),
        ]);
        let words = |count| vec!["word"; count].join(" ");
        assert_eq!(
            text.lines().collect::<Vec<_>>(),
            [
                "Scanner",
                "✗ critical  Old libssl",
                "            Update it.",
                &format!("            {}", words(14)),
                &format!("            {}", words(6)),
                "✗           Unrated",
                "✓           Small",
                "",
                "Broken",
                "✗ Could not check this image",
                "  no database",
                "",
                "Silent",
                "  Nothing to say about this image",
            ]
        );
        assert!(checks(&[]).contains("No extension"));
    }

    #[test]
    fn a_container_shows_its_ports_networks_health_and_volumes() {
        let inspect = json!({
            "Id": "abc", "ImageName": "nginx:1", "Created": "2026-01-05T09:00:00Z",
            "State": {"Status": "running", "StartedAt": "2026-01-05T09:00:00Z",
                "Health": {"Status": "unhealthy", "FailingStreak": 2,
                    "Log": [{"Output": "refused\n"}]}},
            "Config": {"Cmd": ["nginx", "-g"], "Labels": {"b": "2", "a": "1"},
                "Healthcheck": {"Test": ["CMD-SHELL", "curl localhost"]}},
            "HostConfig": {"NetworkMode": "bridge", "Memory": 512_000_000},
            "NetworkSettings": {
                "Ports": {"80/tcp": [{"HostIp": "", "HostPort": "8080"}], "81/tcp": null},
                "Networks": {"front": {"IPAddress": "10.89.0.2"}}},
            "Mounts": [{"Name": "data", "Destination": "/data", "RW": false}]
        });
        let text = container(&inspect, None, None, NOW);
        for expected in [
            "State           running",
            "nginx -g",
            "http://localhost:8080 → 80/tcp",
            "512.0 MB",
            "unhealthy",
            "2 in a row",
            "refused",
            "front",
            "10.89.0.2",
            "/data ← data (read-only)",
            "a=1\nb=2",
        ] {
            assert!(text.contains(expected), "{expected} missing from:\n{text}");
        }
        assert!(!text.contains("81/tcp"), "not published:\n{text}");
    }

    #[test]
    fn a_stopped_container_says_how_it_ended() {
        let inspect = json!({"State": {"Status": "exited", "ExitCode": 137,
            "FinishedAt": "2026-01-05T09:59:00Z"}});
        let text = container(&inspect, None, None, NOW);
        assert!(text.contains("exited with code 137"), "{text}");
        assert!(text.contains("Finished"), "{text}");
    }

    #[test]
    fn the_others_name_who_uses_them() {
        let made = json!({"Name": "data", "Driver": "local", "Labels": {"app": "x"}});
        let text = volume(&made, &[user("web")], NOW);
        assert!(text.contains("app=x") && text.contains("web"), "{text}");
        assert!(volume(&made, &[], NOW).contains("no container"));

        let made = json!({"name": "front", "dns_enabled": true,
            "subnets": [{"subnet": "10.89.0.0/24", "gateway": "10.89.0.1"}]});
        let text = network(&made, &[user("web")], NOW);
        assert!(text.contains("10.89.0.0/24 via 10.89.0.1"), "{text}");

        let made = json!({"RepoTags": ["a:1", "b:1"], "Os": "linux", "Architecture": "arm64"});
        let platform = PlatformImage {
            platform: "linux/amd64".to_owned(),
            digest: String::new(),
        };
        let text = image(&made, &[platform], &[user("web")], NOW);
        for expected in ["a:1", "b:1", "linux/arm64", "linux/amd64", "web"] {
            assert!(text.contains(expected), "{expected} missing from:\n{text}");
        }

        let made = json!({"State": "Running", "InfraContainerID": "i",
            "Containers": [{"Id": "i", "Name": "x-infra", "State": "running"},
                {"Id": "w", "Name": "web", "State": "exited"}]});
        let text = pod(&made, NOW);
        assert!(text.contains("x-infra  running (holds"), "{text}");
        assert!(text.contains("web  exited\n"), "{text}");
    }

    #[test]
    fn processes_and_history_are_columns() {
        let cells = |row: &[&str]| row.iter().map(|cell| (*cell).to_owned()).collect();
        let found = Processes {
            titles: cells(&["USER", "PID", "COMMAND"]),
            processes: vec![
                cells(&["root", "1", "nginx -g"]),
                cells(&["www-data", "22", "nginx"]),
            ],
        };
        assert_eq!(
            processes(&found),
            "USER      PID  COMMAND\nroot      1    nginx -g\nwww-data  22   nginx\n"
        );
        let step = HistoryEntry {
            created: NOW - 7200,
            created_by: "/bin/sh -c apk add curl".to_owned(),
            size: 1_500_000,
            ..HistoryEntry::default()
        };
        let text = history(&[step], NOW);
        assert!(text.contains("1.5 MB  2 hours ago"), "{text}");
        assert!(text.contains("apk add curl"), "{text}");
    }
}
