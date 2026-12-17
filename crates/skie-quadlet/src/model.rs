//! Quadlet kinds, listing, starter templates and a light linter. Pure data, no I/O.

use serde::Deserialize;

use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Container,
    Pod,
    Volume,
    Network,
    Kube,
    Image,
    Build,
}

impl Kind {
    pub const ALL: [Self; 7] = [
        Self::Container,
        Self::Pod,
        Self::Volume,
        Self::Network,
        Self::Kube,
        Self::Image,
        Self::Build,
    ];

    /// File extension, without the dot.
    #[must_use]
    pub const fn ext(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Pod => "pod",
            Self::Volume => "volume",
            Self::Network => "network",
            Self::Kube => "kube",
            Self::Image => "image",
            Self::Build => "build",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Container => "Container",
            Self::Pod => "Pod",
            Self::Volume => "Volume",
            Self::Network => "Network",
            Self::Kube => "Kube",
            Self::Image => "Image",
            Self::Build => "Build",
        }
    }

    /// The `[Section]` that holds the kind's own keys.
    #[must_use]
    pub const fn section(self) -> &'static str {
        self.label()
    }

    #[must_use]
    pub fn from_file_name(name: &str) -> Option<Self> {
        let ext = name.rsplit_once('.')?.1;
        Self::ALL.into_iter().find(|k| k.ext() == ext)
    }

    /// A key the kind cannot work without, if any.
    const fn required_key(self) -> Option<&'static str> {
        match self {
            Self::Container | Self::Image => Some("Image"),
            Self::Kube => Some("Yaml"),
            Self::Build => Some("ImageTag"),
            Self::Pod | Self::Volume | Self::Network => None,
        }
    }

    /// Starter content for a new quadlet called `base` (no extension).
    #[must_use]
    pub fn template(self, base: &str) -> String {
        match self {
            Self::Container => format!(
                "[Unit]\nDescription={base}\nAfter=network-online.target\n\n\
[Container]\nImage=docker.io/library/nginx:alpine\nContainerName={base}\nPublishPort=8080:80\n\
# Volume=%h/data:/data:Z\n# Environment=KEY=value\nAutoUpdate=registry\n\n\
[Service]\nRestart=always\n\n[Install]\nWantedBy=default.target\n"
            ),
            Self::Pod => format!(
                "[Pod]\nPodName={base}\nPublishPort=8080:80\n\n[Install]\nWantedBy=default.target\n"
            ),
            Self::Volume => format!("[Volume]\nVolumeName={base}\n"),
            Self::Network => {
                format!("[Network]\nNetworkName={base}\nSubnet=10.89.0.0/24\nGateway=10.89.0.1\n")
            }
            Self::Kube => format!(
                "[Unit]\nDescription={base}\n\n[Kube]\nYaml=%h/{base}.yaml\n\n[Install]\nWantedBy=default.target\n"
            ),
            Self::Image => "[Image]\nImage=docker.io/library/alpine:latest\n".to_owned(),
            Self::Build => format!(
                "[Build]\nImageTag=localhost/{base}:latest\nFile=%h/{base}/Containerfile\nSetWorkingDirectory=%h/{base}\n"
            ),
        }
    }
}

/// One installed quadlet, as `podman quadlet list` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Quadlet {
    /// File name, e.g. `web.container`.
    pub name: String,
    /// The generated systemd unit, e.g. `web.service`.
    #[serde(default)]
    pub unit_name: String,
    #[serde(default)]
    pub path: String,
    /// systemd's `active/running`-style state.
    #[serde(default)]
    pub status: String,
    /// The multi-file application this quadlet belongs to, if any.
    #[serde(default)]
    pub app: String,
}

impl Quadlet {
    #[must_use]
    pub fn kind(&self) -> Option<Kind> {
        Kind::from_file_name(&self.name)
    }

    /// The file name without its extension.
    #[must_use]
    pub fn base(&self) -> &str {
        self.name.rsplit_once('.').map_or(&self.name, |(b, _)| b)
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.status.starts_with("active") || self.status.starts_with("activating")
    }

    #[must_use]
    pub fn is_failed(&self) -> bool {
        self.status.starts_with("failed")
    }
}

/// Parses `podman quadlet list --format json`, sorted by name.
///
/// # Errors
///
/// [`Error::Json`] if non-blank input is not a JSON array of quadlets.
pub fn parse_list(json: &str) -> Result<Vec<Quadlet>> {
    let text = json.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let mut items: Vec<Quadlet> = serde_json::from_str(text)?;
    items.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}

/// Validates a quadlet file name such as `web.container`.
///
/// # Errors
///
/// [`Error::Invalid`] if the extension is not a quadlet kind, or the base name is empty, too
/// long, starts with `-` or `.`, or contains characters other than ASCII alphanumerics and
/// `-_.@`.
pub fn validate_name(name: &str) -> Result<Kind> {
    let kind = Kind::from_file_name(name).ok_or_else(|| {
        Error::Invalid(format!(
            "“{name}” needs one of the extensions {}",
            Kind::ALL.map(|k| format!(".{}", k.ext())).join(", ")
        ))
    })?;
    let base = name.rsplit_once('.').map_or(name, |(b, _)| b);
    let ok = !base.is_empty()
        && base.len() <= 100
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'))
        && !base.starts_with(['-', '.']);
    if ok {
        Ok(kind)
    } else {
        Err(Error::Invalid(format!(
            "“{base}” is not a valid name: use letters, digits, - _ . and @, and don't start with - or ."
        )))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// 1-based line, or 0 for the file as a whole.
    pub line: usize,
    pub message: String,
}

/// Cheap structural checks that catch the usual mistakes before Podman's own generator runs:
/// stray lines, a missing `[Kind]` section, or its required key.
#[must_use]
pub fn lint(name: &str, content: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    let Some(kind) = Kind::from_file_name(name) else {
        return vec![Problem {
            line: 0,
            message: "unknown quadlet type".into(),
        }];
    };
    if content.trim().is_empty() {
        return vec![Problem {
            line: 0,
            message: "the file is empty".into(),
        }];
    }
    let mut section: Option<String> = None;
    let mut keys: Vec<(String, String)> = Vec::new(); // (section, key)
    let mut continued = false;
    for (i, raw) in content.lines().enumerate() {
        let line = raw.trim();
        let n = i + 1;
        let was_continued = std::mem::replace(&mut continued, raw.trim_end().ends_with('\\'));
        if was_continued || line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            match rest.strip_suffix(']') {
                Some(s) if !s.is_empty() => section = Some(s.to_owned()),
                _ => problems.push(Problem {
                    line: n,
                    message: "malformed section header".into(),
                }),
            }
            continue;
        }
        match line.split_once('=') {
            Some((k, _)) if !k.trim().is_empty() => match &section {
                Some(s) => keys.push((s.clone(), k.trim().to_owned())),
                None => problems.push(Problem {
                    line: n,
                    message: "this key is outside any [Section]".into(),
                }),
            },
            _ => problems.push(Problem {
                line: n,
                message: "expected Key=Value".into(),
            }),
        }
    }
    let own = kind.section();
    let seen_section = content.lines().any(|l| l.trim() == format!("[{own}]"));
    if !seen_section {
        problems.push(Problem {
            line: 0,
            message: format!("a .{} file needs a [{own}] section", kind.ext()),
        });
    } else if let Some(req) = kind.required_key()
        && !keys.iter().any(|(s, k)| s == own && k == req)
    {
        problems.push(Problem {
            line: 0,
            message: format!("[{own}] needs {req}="),
        });
    }
    problems
}

/// Pulls one unit's text out of the generator's `--dryrun` output, which lists every unit as
/// `---name.service---` followed by its body.
#[must_use]
pub fn extract_unit(dryrun: &str, unit: &str) -> Option<String> {
    let marker = format!("---{unit}---");
    let start = dryrun.find(&marker)? + marker.len();
    let rest = &dryrun[start..];
    let end = rest.find("\n---").map_or(rest.len(), |i| i + 1);
    Some(rest[..end].trim().to_owned())
}

/// The generator's complaints about `name`: lines that mention it and sound like errors.
#[must_use]
pub fn generator_errors(dryrun: &str, name: &str) -> Vec<String> {
    dryrun
        .lines()
        .filter(|l| {
            let low = l.to_lowercase();
            l.contains(name)
                && (low.contains("error") || low.contains("invalid") || low.contains("failed"))
        })
        .map(|l| l.split_once("]: ").map_or(l, |(_, m)| m).trim().to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"[
      {"Name":"web.container","UnitName":"web.service","Path":"/p/web.container","Status":"active/running","App":""},
      {"Name":"data.volume","UnitName":"data-volume.service","Path":"/p/data.volume","Status":"inactive/dead","App":"shop"}
    ]"#;

    #[test]
    fn parses_and_sorts_the_listing() {
        let q = parse_list(LIST).unwrap();
        assert_eq!(q[0].name, "data.volume");
        assert_eq!(q[0].kind(), Some(Kind::Volume));
        assert_eq!(q[0].base(), "data");
        assert_eq!(q[0].app, "shop");
        assert!(!q[0].is_active());
        assert!(q[1].is_active() && q[1].kind() == Some(Kind::Container));
        assert_eq!(parse_list("  ").unwrap(), vec![]);
        assert_eq!(parse_list("[]").unwrap(), vec![]);
        assert!(parse_list("nope").is_err());
    }

    #[test]
    fn names_are_validated() {
        assert_eq!(validate_name("web.container").unwrap(), Kind::Container);
        assert_eq!(validate_name("my-db_2.volume").unwrap(), Kind::Volume);
        assert!(validate_name("web").is_err());
        assert!(validate_name("web.txt").is_err());
        assert!(validate_name(".container").is_err());
        assert!(validate_name("-x.container").is_err());
        assert!(validate_name("a b.container").is_err());
        assert!(validate_name("../etc.container").is_err());
        assert!(validate_name("a/b.container").is_err());
    }

    #[test]
    fn every_template_lints_clean() {
        for kind in Kind::ALL {
            let name = format!("demo.{}", kind.ext());
            let problems = lint(&name, &kind.template("demo"));
            assert!(problems.is_empty(), "{kind:?}: {problems:?}");
        }
    }

    #[test]
    fn lint_catches_common_mistakes() {
        let msgs = |name: &str, c: &str| {
            lint(name, c)
                .into_iter()
                .map(|p| (p.line, p.message))
                .collect::<Vec<_>>()
        };
        assert_eq!(msgs("a.container", "  \n")[0].1, "the file is empty");
        assert_eq!(
            msgs("a.container", "[Container]\nPublishPort=80:80\n"),
            vec![(0, "[Container] needs Image=".into())]
        );
        assert_eq!(
            msgs("a.container", "[Volume]\nVolumeName=x\n"),
            vec![(0, "a .container file needs a [Container] section".into())]
        );
        let stray = msgs("a.volume", "VolumeName=x\n[Volume]\nbad line\n[Volume\n");
        assert_eq!(stray[0], (1, "this key is outside any [Section]".into()));
        assert_eq!(stray[1], (3, "expected Key=Value".into()));
        assert_eq!(stray[2], (4, "malformed section header".into()));
        // Comments, blanks and continuation lines are fine.
        assert!(
            msgs(
                "a.container",
                "# c\n[Container]\nImage=x\nExec=run \\\n  --flag\n"
            )
            .is_empty()
        );
        // A volume needs nothing beyond its section.
        assert!(msgs("a.volume", "[Volume]\n").is_empty());
    }

    #[test]
    fn dry_run_output_is_split_per_unit() {
        let out = "quadlet-generator[1]: Loading source unit file /x/web.container\n\
---web.service---\n[X-Container]\nImage=x\n\n[Service]\nKillMode=mixed\n\n\
---db-volume.service---\n[Volume]\n";
        assert_eq!(
            extract_unit(out, "web.service").unwrap(),
            "[X-Container]\nImage=x\n\n[Service]\nKillMode=mixed"
        );
        assert_eq!(extract_unit(out, "db-volume.service").unwrap(), "[Volume]");
        assert_eq!(extract_unit(out, "nope.service"), None);
    }

    #[test]
    fn generator_errors_are_filtered_by_file() {
        let out = "quadlet-generator[9]: Loading source unit file /x/web.container\n\
quadlet-generator[9]: converting \"web.container\": no Image key specified, error\n\
quadlet-generator[9]: converting \"other.container\": error elsewhere\n";
        assert_eq!(
            generator_errors(out, "web.container"),
            vec!["converting \"web.container\": no Image key specified, error"]
        );
    }
}
