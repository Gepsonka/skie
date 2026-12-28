//! Parsing for what people type into forms: ports, environment, volumes, limits and commands.
//! Pure functions, shared by the desktop and the terminal app.
#![allow(
    clippy::missing_errors_doc,
    reason = "every error is the message to show for that input"
)]

use std::net::IpAddr;

use crate::{Mount, SecretUse};

/// `8080:80, 9090:90` or `8080:80 9090:90` -> `[(8080, 80), (9090, 90)]`. A bare `80` maps 80 -> 80.
pub fn parse_ports(input: &str) -> Result<Vec<(u16, u16)>, String> {
    input
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|item| {
            let port = |s: &str| s.trim().parse::<u16>().ok().filter(|p| *p > 0);
            let bad =
                || format!("invalid port mapping “{item}” (expected HOST:CONTAINER, e.g. 8080:80)");
            match item.split_once(':') {
                Some((host, container)) => Ok((
                    port(host).ok_or_else(bad)?,
                    port(container).ok_or_else(bad)?,
                )),
                None => port(item).map(|p| (p, p)).ok_or_else(bad),
            }
        })
        .collect()
}

/// `A=1, B=two` (comma or newline separated) -> `[("A","1"), ("B","two")]`.
pub fn parse_env(input: &str) -> Result<Vec<(String, String)>, String> {
    input
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|item| match item.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_owned(), v.to_owned())),
            _ => Err(format!(
                "invalid environment variable “{item}” (expected KEY=value)"
            )),
        })
        .collect()
}

/// Volume mounts, one per comma/newline: `SOURCE:/container/path[:ro]`.
/// A source that is a path (`/…` or `~/…`) is a bind mount; anything else names a volume.
pub fn parse_mounts(input: &str, home: Option<&str>) -> Result<Vec<Mount>, String> {
    input
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|item| {
            let bad = || {
                format!(
                    "invalid volume “{item}” (expected /host/path:/container/path or name:/container/path, optionally :ro)"
                )
            };
            let mut parts = item.split(':');
            let source = parts.next().filter(|s| !s.is_empty()).ok_or_else(bad)?;
            let container = parts
                .next()
                .filter(|c| c.starts_with('/'))
                .ok_or_else(bad)?
                .to_owned();
            let read_only = match parts.next() {
                None | Some("rw") => false,
                Some("ro") => true,
                Some(_) => return Err(bad()),
            };
            if parts.next().is_some() {
                return Err(bad());
            }
            if source.starts_with('/') || source.starts_with('~') || source.starts_with('.') {
                let host = match (source.strip_prefix('~'), home) {
                    (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
                        format!("{}{rest}", home.trim_end_matches('/'))
                    }
                    (Some(_), _) => return Err(format!("cannot expand “{source}” in “{item}”")),
                    (None, _) if source.starts_with('.') => {
                        return Err(format!(
                            "bind mount “{item}” needs an absolute host path (or a volume name)"
                        ));
                    }
                    (None, _) => source.to_owned(),
                };
                Ok(Mount::Bind {
                    host,
                    container,
                    read_only,
                })
            } else {
                Ok(Mount::Volume {
                    name: source.to_owned(),
                    container,
                    read_only,
                })
            }
        })
        .collect()
}

/// `512m`, `2g`, `1.5g`, `65536` (bytes) -> bytes. Empty means no limit.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is finite and positive; `as` saturates and drops the fraction of a byte"
)]
pub fn parse_memory(input: &str) -> Result<Option<u64>, String> {
    let s = input.trim().to_lowercase();
    if s.is_empty() {
        return Ok(None);
    }
    let s = s.strip_suffix('b').unwrap_or(&s);
    let (num, mult) = match s.chars().last() {
        Some('k') => (&s[..s.len() - 1], 1024.0),
        Some('m') => (&s[..s.len() - 1], 1024.0 * 1024.0),
        Some('g') => (&s[..s.len() - 1], 1024.0 * 1024.0 * 1024.0),
        _ => (s, 1.0),
    };
    let value: f64 = num
        .trim()
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite() && *v > 0.0)
        .ok_or_else(|| format!("invalid memory limit “{input}” (e.g. 512m or 2g)"))?;
    Ok(Some((value * mult) as u64))
}

/// A CPU limit in cores (`0.5`, `2`). Empty means no limit.
pub fn parse_cpus(input: &str) -> Result<Option<f64>, String> {
    let s = input.trim();
    if s.is_empty() {
        return Ok(None);
    }
    s.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(Some)
        .ok_or_else(|| format!("invalid CPU limit “{input}” (e.g. 0.5 or 2)"))
}

/// One `KEY=value` per line (commas are part of values). Used for build arguments.
pub fn parse_lines_env(input: &str) -> Result<Vec<(String, String)>, String> {
    input
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(|item| match item.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_owned(), v.to_owned())),
            _ => Err(format!(
                "invalid build argument “{item}” (expected KEY=value, one per line)"
            )),
        })
        .collect()
}

/// Image names separated by commas or whitespace.
#[must_use]
pub fn parse_names(input: &str) -> Vec<String> {
    input
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `1.1.1.1, 2606:4700::1111` -> addresses.
pub fn parse_dns(input: &str) -> Result<Vec<IpAddr>, String> {
    parse_names(input)
        .iter()
        .map(|item| {
            item.parse()
                .map_err(|e| format!("invalid DNS server “{item}”: {e}"))
        })
        .collect()
}

/// `db:10.0.0.5, me:host-gateway` -> `[("db", "10.0.0.5"), ("me", "host-gateway")]`.
pub fn parse_hosts(input: &str) -> Result<Vec<(String, String)>, String> {
    parse_names(input)
        .iter()
        .map(|item| {
            item.split_once(':')
                .filter(|(name, address)| {
                    !name.is_empty()
                        && (*address == "host-gateway" || address.parse::<IpAddr>().is_ok())
                })
                .map(|(name, address)| (name.to_owned(), address.to_owned()))
                .ok_or_else(|| {
                    format!("invalid host “{item}” (expected NAME:ADDRESS, e.g. db:10.0.0.5)")
                })
        })
        .collect()
}

/// `cert, TOKEN=api-token` -> the secret `cert` as a file and `api-token` in the variable `TOKEN`.
pub fn parse_secrets(input: &str) -> Result<Vec<SecretUse>, String> {
    input
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|item| {
            let (env, name) = item
                .split_once('=')
                .map_or((None, item), |(env, name)| (Some(env.trim()), name.trim()));
            if name.is_empty() || env == Some("") {
                return Err(format!(
                    "invalid secret “{item}” (expected NAME or VARIABLE=NAME)"
                ));
            }
            Ok(SecretUse {
                name: name.to_owned(),
                env: env.map(str::to_owned),
            })
        })
        .collect()
}

/// `net_admin, CAP_SYS_TIME, all` -> `["CAP_NET_ADMIN", "CAP_SYS_TIME", "ALL"]`.
pub fn parse_capabilities(input: &str) -> Result<Vec<String>, String> {
    parse_names(input)
        .iter()
        .map(|item| {
            let name = item.to_uppercase();
            let bare = name.strip_prefix("CAP_").unwrap_or(&name);
            if bare.is_empty() || !bare.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
                Err(format!(
                    "invalid capability “{item}” (expected a name such as NET_ADMIN)"
                ))
            } else if bare == "ALL" {
                Ok("ALL".into())
            } else {
                Ok(format!("CAP_{bare}"))
            }
        })
        .collect()
}

/// Shell-like word splitting with single and double quotes.
pub fn split_command(input: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for c in input.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            (None, c) => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in command".into());
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        assert_eq!(
            parse_ports("8080:80, 9090:90").unwrap(),
            vec![(8080, 80), (9090, 90)]
        );
        assert_eq!(parse_ports("80").unwrap(), vec![(80, 80)]);
        assert_eq!(parse_ports("").unwrap(), vec![]);
        assert!(parse_ports("abc").is_err());
        assert!(parse_ports("0:80").is_err());
        assert!(parse_ports("70000:80").is_err());
    }

    #[test]
    fn env() {
        assert_eq!(
            parse_env("A=1, B=two words\nC=").unwrap(),
            vec![
                ("A".into(), "1".into()),
                ("B".into(), "two words".into()),
                ("C".into(), String::new())
            ]
        );
        assert!(parse_env("novalue").is_err());
        assert!(parse_env("=x").is_err());
    }

    #[test]
    fn dns_servers() {
        assert_eq!(
            parse_dns("1.1.1.1, ::1").unwrap(),
            [
                IpAddr::from([1, 1, 1, 1]),
                IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1])
            ]
        );
        assert_eq!(parse_dns(" ").unwrap(), Vec::<IpAddr>::new());
        assert!(
            parse_dns("dns.example")
                .unwrap_err()
                .contains("dns.example")
        );
    }

    #[test]
    fn extra_hosts() {
        let host = |name: &str, address: &str| (name.to_owned(), address.to_owned());
        assert_eq!(
            parse_hosts("db:10.0.0.5, six:fe80::1 me:host-gateway").unwrap(),
            [
                host("db", "10.0.0.5"),
                host("six", "fe80::1"),
                host("me", "host-gateway")
            ]
        );
        for bad in ["db", ":10.0.0.5", "db:", "db:other"] {
            assert!(parse_hosts(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn secrets() {
        let used = |name: &str, env: Option<&str>| SecretUse {
            name: name.into(),
            env: env.map(str::to_owned),
        };
        assert_eq!(
            parse_secrets("cert, TOKEN=api-token").unwrap(),
            [used("cert", None), used("api-token", Some("TOKEN"))]
        );
        assert!(parse_secrets("").unwrap().is_empty());
        for bad in ["=x", "X="] {
            assert!(parse_secrets(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn capabilities() {
        assert_eq!(
            parse_capabilities("net_admin, CAP_SYS_TIME all").unwrap(),
            ["CAP_NET_ADMIN", "CAP_SYS_TIME", "ALL"]
        );
        for bad in ["CAP_", "net-admin", "7"] {
            assert!(parse_capabilities(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn commands() {
        assert_eq!(
            split_command("sh -c 'echo hi; sleep 5'").unwrap(),
            vec!["sh", "-c", "echo hi; sleep 5"]
        );
        assert_eq!(split_command("  a   b ").unwrap(), vec!["a", "b"]);
        assert_eq!(split_command("x \"\"").unwrap(), vec!["x", ""]);
        assert!(split_command("echo 'oops").is_err());
        assert!(split_command("").unwrap().is_empty());
    }

    #[test]
    fn mounts() {
        assert_eq!(
            parse_mounts(
                "/data:/d, mydata:/var/lib/x:ro\n~/site:/www",
                Some("/Users/me")
            )
            .unwrap(),
            vec![
                Mount::Bind {
                    host: "/data".into(),
                    container: "/d".into(),
                    read_only: false
                },
                Mount::Volume {
                    name: "mydata".into(),
                    container: "/var/lib/x".into(),
                    read_only: true
                },
                Mount::Bind {
                    host: "/Users/me/site".into(),
                    container: "/www".into(),
                    read_only: false
                },
            ]
        );
        assert!(parse_mounts("", None).unwrap().is_empty());
        assert!(
            parse_mounts("/data", None).is_err(),
            "needs a container path"
        );
        assert!(parse_mounts("/data:rel", None).is_err());
        assert!(parse_mounts("/a:/b:zz", None).is_err());
        assert!(parse_mounts("/a:/b:ro:x", None).is_err());
        assert!(parse_mounts("./rel:/b", None).is_err());
        assert!(parse_mounts("~/x:/b", None).is_err(), "no home known");
    }

    #[test]
    fn memory_and_cpus() {
        assert_eq!(parse_memory("").unwrap(), None);
        assert_eq!(parse_memory("512m").unwrap(), Some(512 * 1024 * 1024));
        assert_eq!(parse_memory("2GB").unwrap(), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_memory("1.5g").unwrap(), Some(1_610_612_736));
        assert_eq!(parse_memory("65536").unwrap(), Some(0x0001_0000));
        assert!(parse_memory("lots").is_err());
        assert!(parse_memory("0").is_err());
        assert!(parse_memory("-1m").is_err());
        assert_eq!(parse_cpus(" 1.5 ").unwrap(), Some(1.5));
        assert_eq!(parse_cpus("").unwrap(), None);
        assert!(parse_cpus("0").is_err());
        assert!(parse_cpus("abc").is_err());
    }

    #[test]
    fn build_args_and_names() {
        assert_eq!(
            parse_lines_env("A=1\n# note\n\nB=x,y z\n").unwrap(),
            vec![("A".into(), "1".into()), ("B".into(), "x,y z".into())]
        );
        assert!(parse_lines_env("oops").is_err());
        assert_eq!(parse_names("a:1, b:2  c"), vec!["a:1", "b:2", "c"]);
    }
}
