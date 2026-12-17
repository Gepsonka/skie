use std::time::{SystemTime, UNIX_EPOCH};

#[allow(
    clippy::indexing_slicing,
    reason = "`unit` is bounded by the loop condition on `UNITS.len()`"
)]
#[expect(
    clippy::cast_precision_loss,
    reason = "shown with one decimal; byte counts lose nothing visible above 2^53"
)]
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// "1 pod", "2 pods".
pub fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// Drops the registry prefix Podman adds to Docker Hub images, so `docker.io/library/nginx`
/// reads as `nginx` and `docker.io/someone/app` as `someone/app`.
pub fn short_image(name: &str) -> &str {
    name.strip_prefix("docker.io/library/")
        .or_else(|| name.strip_prefix("docker.io/"))
        .unwrap_or(name)
}

/// "3m ago", "2d ago" from a unix timestamp in seconds.
pub fn ago(unix: i64) -> String {
    if unix <= 0 {
        return "—".into();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    ago_from(now, unix)
}

fn ago_from(now: i64, then: i64) -> String {
    let d = (now - then).max(0);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86_399 => format!("{}h ago", d / 3600),
        86_400..=2_591_999 => format!("{}d ago", d / 86_400),
        2_592_000..=31_535_999 => format!("{}mo ago", d / 2_592_000),
        _ => format!("{}y ago", d / 31_536_000),
    }
}

/// The date part of an RFC 3339 timestamp, or the input if it is shorter.
pub fn date(rfc3339: &str) -> String {
    if rfc3339.is_empty() {
        "—".into()
    } else {
        rfc3339.get(..10).unwrap_or(rfc3339).to_owned()
    }
}

/// A command line for display: arguments that contain spaces, quotes or shell metacharacters (or are
/// empty) are single-quoted, so `["sh", "-c", "echo hi; sleep 1"]` reads `sh -c 'echo hi; sleep 1'`
/// and the argument boundaries stay visible.
pub fn command_line(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            let plain = !a.is_empty()
                && a.chars().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '-' | '_' | '.' | '/' | ':' | '=' | ',' | '@' | '%' | '+')
                });
            if plain {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_quote_only_what_needs_it() {
        let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            command_line(&args(&["nginx", "-g", "daemon off;"])),
            "nginx -g 'daemon off;'"
        );
        assert_eq!(
            command_line(&args(&["sh", "-c", "echo hello-e2e; sleep 600"])),
            "sh -c 'echo hello-e2e; sleep 600'"
        );
        assert_eq!(command_line(&args(&["echo", ""])), "echo ''");
        assert_eq!(command_line(&args(&["echo", "it's"])), "echo 'it'\\''s'");
        assert_eq!(command_line(&[]), "");
    }

    #[test]
    fn pluralizes_counts() {
        assert_eq!(count(0, "pod"), "0 pods");
        assert_eq!(count(1, "pod"), "1 pod");
        assert_eq!(count(2, "image"), "2 images");
    }

    #[test]
    fn shortens_docker_hub_names_only() {
        assert_eq!(short_image("docker.io/library/nginx"), "nginx");
        assert_eq!(short_image("docker.io/someone/app"), "someone/app");
        assert_eq!(short_image("quay.io/podman/hello"), "quay.io/podman/hello");
        assert_eq!(short_image("localhost/mine"), "localhost/mine");
    }

    #[test]
    fn formats_bytes() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1_500_000), "1.5 MB");
        assert_eq!(bytes(4_000_000_000), "4.0 GB");
    }

    #[test]
    fn formats_relative_time() {
        assert_eq!(ago_from(1000, 990), "just now");
        assert_eq!(ago_from(1000, 1000 - 180), "3m ago");
        assert_eq!(ago_from(100_000, 100_000 - 7200), "2h ago");
        assert_eq!(ago_from(1_000_000, 1_000_000 - 3 * 86_400), "3d ago");
    }
}
