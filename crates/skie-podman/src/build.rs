//! Building images through `POST /libpod/build`: context tarball, `.dockerignore` handling,
//! query parameters and the streamed build log.

#![allow(
    clippy::indexing_slicing,
    reason = "the `.dockerignore` glob matcher recurses on slices after explicit emptiness checks"
)]

use std::{
    fs::File,
    io::{self, Seek as _, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};

use serde_json::Value;

use crate::{
    body_stream::{LineSplitter, Payload, StreamRequest, stream},
    client::{API_PREFIX, Client, url_encode},
    error::{Error, Result},
    manifests::temporary_name,
};

/// A quiet `RUN` step can take a long time, so the idle limit is generous.
const BUILD_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildSpec {
    /// Build context directory; everything in it (minus ignored files) is sent to the engine.
    pub context: PathBuf,
    /// Path of the Containerfile/Dockerfile, absolute or relative to `context`.
    /// `None` auto-detects `Containerfile`, then `Dockerfile`.
    pub containerfile: Option<PathBuf>,
    pub tags: Vec<String>,
    pub build_args: Vec<(String, String)>,
    /// Stop at this stage of a multi-stage build.
    pub target: Option<String>,
    /// e.g. `linux/arm64`. Several, separated by commas, make a multi-platform image.
    pub platform: Option<String>,
    pub no_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildOutcome {
    /// Id of the built image, when the log ended with one.
    pub image_id: Option<String>,
}

impl BuildSpec {
    /// The Containerfile's path relative to the context, validating that it exists inside it.
    ///
    /// # Errors
    ///
    /// Returns an error if the context or the Containerfile cannot be resolved on disk, the
    /// Containerfile lies outside the context, or (with no explicit file) neither `Containerfile`
    /// nor `Dockerfile` exists in the context.
    pub fn resolve_containerfile(&self) -> io::Result<String> {
        let context = self.context.canonicalize().map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("build context {}: {e}", self.context.display()),
            )
        })?;
        let rel = match &self.containerfile {
            Some(p) => {
                let abs = if p.is_absolute() {
                    p.clone()
                } else {
                    context.join(p)
                };
                let abs = abs
                    .canonicalize()
                    .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", abs.display())))?;
                abs.strip_prefix(&context)
                    .map_err(|_err| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "the Containerfile must be inside the build context",
                        )
                    })?
                    .to_path_buf()
            }
            None => ["Containerfile", "Dockerfile"]
                .into_iter()
                .map(PathBuf::from)
                .find(|name| context.join(name).is_file())
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "no Containerfile or Dockerfile found in {}",
                            context.display()
                        ),
                    )
                })?,
        };
        Ok(rel_to_slash(&rel))
    }

    /// The platforms to build for; empty for the engine's own.
    #[must_use]
    pub fn platforms(&self) -> Vec<&str> {
        let platforms = self.platform.as_deref().unwrap_or_default();
        platforms
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .collect()
    }

    /// The query string for `/libpod/build`, given the resolved Containerfile path. With `list`,
    /// the images are added to the multi-platform image of that name instead of being named.
    #[must_use]
    pub fn query(&self, containerfile: &str, list: Option<&str>) -> String {
        let mut q = vec![format!("dockerfile={}", url_encode(containerfile))];
        if let Some(list) = list {
            q.push(format!("manifest={}", url_encode(list)));
        } else {
            q.extend(
                self.names()
                    .iter()
                    .map(|name| format!("t={}", url_encode(name))),
            );
        }
        if !self.build_args.is_empty() {
            let args: serde_json::Map<String, Value> = self
                .build_args
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            q.push(format!(
                "buildargs={}",
                url_encode(&Value::Object(args).to_string())
            ));
        }
        if let Some(t) = self.target.as_deref().filter(|t| !t.is_empty()) {
            q.push(format!("target={}", url_encode(t)));
        }
        q.extend(
            self.platforms()
                .iter()
                .map(|p| format!("platform={}", url_encode(p))),
        );
        if self.no_cache {
            q.push("nocache=true".into());
        }
        q.push("rm=true".into());
        q.join("&")
    }

    fn names(&self) -> Vec<String> {
        let names = self.tags.iter().map(|t| t.trim().to_owned());
        names.filter(|t| !t.is_empty()).collect()
    }
}

impl Client {
    /// Builds an image from `spec`, calling `on_output` with each chunk of build log text
    /// (including its trailing newline). Blocking; run it on a background thread.
    ///
    /// # Errors
    ///
    /// Returns an error if the Containerfile cannot be resolved, the context cannot be packed into
    /// a tar (including an unreadable ignore file), the build stream fails or answers with a
    /// non-2xx status, or the build log reports an error (as [`Error::Api`]).
    pub fn build_image(
        &self,
        spec: &BuildSpec,
        mut on_output: impl FnMut(&str),
    ) -> Result<BuildOutcome> {
        let list = (spec.platforms().len() > 1).then(temporary_name);
        let names = spec.names();
        if list.is_some() && names.is_empty() {
            return Err(Error::Invalid(
                "An image for several platforms needs a name".into(),
            ));
        }
        let containerfile = spec.resolve_containerfile()?;
        let (file, len) = build_context_file(&spec.context, &containerfile)?;
        let target = format!(
            "{API_PREFIX}/libpod/build?{}",
            spec.query(&containerfile, list.as_deref())
        );

        let mut lines = LineSplitter::default();
        let mut error: Option<String> = None;
        let mut image_id: Option<String> = None;
        let mut handle = |line: &str| match parse_build_line(line) {
            Some(BuildLine::Output(text)) => {
                if is_image_id(text.trim()) {
                    image_id = Some(text.trim().to_owned());
                }
                on_output(&text);
            }
            Some(BuildLine::Error(message)) => {
                on_output(&format!("error: {message}\n"));
                error = Some(message);
            }
            None => {}
        };
        let result = stream(
            self.socket(),
            StreamRequest {
                method: "POST",
                target: &target,
                headers: &[],
                payload: Payload::Tar(file, len),
                idle_timeout: BUILD_IDLE_TIMEOUT,
            },
            &mut |chunk| lines.push(chunk, &mut handle),
        );
        lines.finish(&mut handle);
        let result = result.and_then(|()| {
            error.map_or(Ok(()), |message| {
                Err(Error::Api {
                    status: 500,
                    message,
                })
            })
        });
        let Some(list) = list else {
            return result.map(|()| BuildOutcome { image_id });
        };
        let outcome = result.and_then(|()| self.name_list(&list, &names));
        if outcome.is_err() {
            // It may hold the platforms that did build. The names still have what they had.
            let _ = self.remove_list(&list);
        }
        // The last id in the log is only that of the last platform.
        outcome.map(|()| BuildOutcome { image_id: None })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildLine {
    Output(String),
    Error(String),
}

/// One JSON line of the build stream: `{"stream":"…"}` or `{"error":"…"}`.
pub fn parse_build_line(line: &str) -> Option<BuildLine> {
    let v: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        // Not JSON: show it rather than hiding engine output.
        Err(_) => return Some(BuildLine::Output(format!("{line}\n"))),
    };
    if let Some(e) = v
        .get("error")
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
    {
        return Some(BuildLine::Error(e.to_owned()));
    }
    v.get("stream")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| BuildLine::Output(s.to_owned()))
}

fn is_image_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn rel_to_slash(p: &Path) -> String {
    p.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

// ---------------------------------------------------------------------------------------------
// Context tarball
// ---------------------------------------------------------------------------------------------

/// Writes the build context into an anonymous temporary file and returns it rewound, with its size.
/// A file (not memory) keeps big contexts from ballooning RAM.
pub fn build_context_file(context: &Path, containerfile: &str) -> io::Result<(File, u64)> {
    let mut file = tempfile::tempfile()?;
    write_context_tar(context, containerfile, &mut file)?;
    file.flush()?;
    let len = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    Ok((file, len))
}

/// Streams a tar of `context` to `out`, honouring `.containerignore` / `.dockerignore`.
/// The Containerfile and the ignore files themselves are always included, as Docker does.
pub fn write_context_tar<W: Write>(context: &Path, containerfile: &str, out: W) -> io::Result<()> {
    let ignore = IgnoreRules::load(context)?;
    let mut builder = tar::Builder::new(out);
    builder.follow_symlinks(false);
    let always = [
        containerfile,
        ".dockerignore",
        ".containerignore",
        "Containerfile.dockerignore",
    ];
    walk(&mut builder, context, "", &ignore, &always)?;
    builder.into_inner()?.flush()
}

fn walk<W: Write>(
    builder: &mut tar::Builder<W>,
    root: &Path,
    rel: &str,
    ignore: &IgnoreRules,
    always: &[&str],
) -> io::Result<()> {
    let dir = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let mut entries: Vec<_> = std::fs::read_dir(&dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let child = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        let file_type = entry.file_type()?;
        let forced = always.contains(&child.as_str());
        let ignored = !forced && ignore.is_ignored(&child);
        if file_type.is_dir() {
            if ignored && !ignore.may_reinclude_under(&child) {
                continue;
            }
            // An ignored directory is only entered to look for re-included files; it is
            // still emitted so those files have a parent.
            builder.append_dir(&child, entry.path())?;
            walk(builder, root, &child, ignore, always)?;
        } else if !ignored && (file_type.is_file() || file_type.is_symlink()) {
            builder.append_path_with_name(entry.path(), &child)?;
        }
        // Sockets, FIFOs and devices cannot be part of a build context.
    }
    Ok(())
}

/// A `.dockerignore`-style pattern list. The last matching pattern decides, `!` re-includes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IgnoreRules {
    patterns: Vec<(Vec<String>, bool)>,
}

impl IgnoreRules {
    /// Reads `.containerignore` or `.dockerignore` from `context` (the former wins), if present.
    ///
    /// # Errors
    ///
    /// Returns an error if an ignore file exists but cannot be read (a missing file is not an
    /// error).
    pub fn load(context: &Path) -> io::Result<Self> {
        for name in [".containerignore", ".dockerignore"] {
            match std::fs::read_to_string(context.join(name)) {
                Ok(text) => return Ok(Self::parse(&text)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Self::default())
    }

    pub fn parse(text: &str) -> Self {
        let patterns = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|line| {
                let (negated, pat) = line
                    .strip_prefix('!')
                    .map_or((false, line), |rest| (true, rest.trim()));
                let pat = pat.trim_start_matches("./").trim_matches('/');
                let segments: Vec<String> = pat
                    .split('/')
                    .filter(|s| !s.is_empty() && *s != ".")
                    .map(str::to_owned)
                    .collect();
                (!segments.is_empty()).then_some((segments, negated))
            })
            .collect();
        Self { patterns }
    }

    #[must_use]
    pub fn has_negations(&self) -> bool {
        self.patterns.iter().any(|(_, negated)| *negated)
    }

    /// Whether a `!pattern` could re-include something below the ignored directory `dir`,
    /// i.e. whether it is worth descending into it.
    #[must_use]
    pub fn may_reinclude_under(&self, dir: &str) -> bool {
        let segments: Vec<&str> = dir.split('/').collect();
        self.patterns
            .iter()
            .filter(|(_, negated)| *negated)
            .any(|(pattern, _)| {
                segments
                    .iter()
                    .enumerate()
                    .all(|(i, seg)| match pattern.get(i) {
                        None => false,
                        Some(p) if p == "**" => true,
                        Some(p) => glob(p.as_bytes(), seg.as_bytes()),
                    })
            })
    }

    /// `path` is relative to the context with `/` separators. A path is ignored when a pattern
    /// matches it or one of its parent directories.
    #[must_use]
    pub fn is_ignored(&self, path: &str) -> bool {
        let segments: Vec<&str> = path.split('/').collect();
        let mut ignored = false;
        for (pattern, negated) in &self.patterns {
            let matches = (1..=segments.len()).any(|n| match_segments(pattern, &segments[..n]));
            if matches {
                ignored = !negated;
            }
        }
        ignored
    }
}

/// Matches pattern segments against path segments; `**` spans any number of segments.
fn match_segments(pattern: &[String], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((p, rest)) if p == "**" => {
            (0..=path.len()).any(|skip| match_segments(rest, &path[skip..]))
        }
        Some((p, rest)) => match path.split_first() {
            Some((first, tail)) => {
                glob(p.as_bytes(), first.as_bytes()) && match_segments(rest, tail)
            }
            None => false,
        },
    }
}

/// Single-segment glob: `*` (any run), `?` (any one char), `\x` escapes.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|i| glob(rest, &text[i..])),
        Some((b'?', rest)) => !text.is_empty() && glob(rest, &text[1..]),
        Some((b'\\', rest)) if !rest.is_empty() => {
            text.first() == Some(&rest[0]) && glob(&rest[1..], &text[1..])
        }
        Some((c, rest)) => text.first() == Some(c) && glob(rest, &text[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};
    use std::{collections::BTreeMap, io::Read as _};

    fn temp_context() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write(root: &Path, rel: &str, contents: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, contents).unwrap();
    }

    /// name -> (entry type is dir, contents)
    fn read_tar(bytes: &[u8]) -> BTreeMap<String, (bool, String)> {
        let mut archive = tar::Archive::new(bytes);
        let mut out = BTreeMap::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry
                .path()
                .unwrap()
                .to_string_lossy()
                .trim_end_matches('/')
                .to_owned();
            let is_dir = entry.header().entry_type().is_dir();
            let mut s = String::new();
            if !is_dir {
                let _ = entry.read_to_string(&mut s);
            }
            out.insert(name, (is_dir, s));
        }
        out
    }

    #[test]
    fn tars_a_context_with_nested_files() {
        let dir = temp_context();
        write(dir.path(), "Containerfile", "FROM scratch\n");
        write(dir.path(), "src/main.sh", "echo hi\n");
        write(dir.path(), "src/deep/data.txt", "data");
        let mut buf = Vec::new();
        write_context_tar(dir.path(), "Containerfile", &mut buf).unwrap();
        let entries = read_tar(&buf);
        assert_eq!(entries["Containerfile"].1, "FROM scratch\n");
        assert_eq!(entries["src/main.sh"].1, "echo hi\n");
        assert_eq!(entries["src/deep/data.txt"].1, "data");
        assert!(entries["src"].0 && entries["src/deep"].0);
    }

    #[test]
    fn honours_ignore_rules_but_always_sends_the_containerfile() {
        let dir = temp_context();
        write(dir.path(), "Containerfile", "FROM scratch\n");
        write(dir.path(), "keep.txt", "k");
        write(dir.path(), "skip.log", "x");
        write(dir.path(), "node_modules/a/b.js", "x");
        write(dir.path(), "docs/readme.md", "x");
        write(dir.path(), "docs/keep.md", "k");
        write(
            dir.path(),
            ".dockerignore",
            "# comment\n*.log\nnode_modules\ndocs/*\n!docs/keep.md\nContainerfile\n",
        );
        let mut buf = Vec::new();
        write_context_tar(dir.path(), "Containerfile", &mut buf).unwrap();
        let entries = read_tar(&buf);
        assert!(entries.contains_key("keep.txt"));
        assert!(
            entries.contains_key("Containerfile"),
            "Containerfile is forced in"
        );
        assert!(entries.contains_key(".dockerignore"));
        assert!(entries.contains_key("docs/keep.md"));
        assert!(!entries.contains_key("skip.log"));
        assert!(!entries.contains_key("docs/readme.md"));
        assert!(!entries.keys().any(|k| k.starts_with("node_modules")));
    }

    #[cfg(unix)]
    #[test]
    fn preserves_symlinks_and_exec_bits() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let dir = temp_context();
        write(dir.path(), "Containerfile", "FROM scratch\n");
        write(dir.path(), "run.sh", "#!/bin/sh\n");
        std::fs::set_permissions(
            dir.path().join("run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        symlink("run.sh", dir.path().join("link")).unwrap();
        let mut buf = Vec::new();
        write_context_tar(dir.path(), "Containerfile", &mut buf).unwrap();
        let mut archive = tar::Archive::new(buf.as_slice());
        let mut seen_link = false;
        let mut mode = 0;
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            if name == "link" {
                assert!(entry.header().entry_type().is_symlink());
                assert_eq!(
                    entry.link_name().unwrap().unwrap().to_string_lossy(),
                    "run.sh"
                );
                seen_link = true;
            }
            if name == "run.sh" {
                mode = entry.header().mode().unwrap();
            }
        }
        assert!(seen_link);
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    #[allow(
        clippy::verbose_file_reads,
        reason = "reads from the open handle returned by the function under test"
    )]
    fn context_file_is_rewound_with_correct_length() {
        let dir = temp_context();
        write(dir.path(), "Containerfile", "FROM scratch\n");
        let (mut file, len) = build_context_file(dir.path(), "Containerfile").unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len() as u64, len);
        assert!(read_tar(&bytes).contains_key("Containerfile"));
    }

    #[test]
    fn ignore_pattern_semantics() {
        let rules = IgnoreRules::parse("*.log\n/build\n**/tmp\nsrc/*.o\n!src/keep.o\n");
        assert!(rules.is_ignored("a.log"));
        assert!(
            !rules.is_ignored("sub/a.log"),
            "`*` does not cross directories"
        );
        assert!(rules.is_ignored("build"));
        assert!(
            rules.is_ignored("build/out/x"),
            "children of an ignored dir"
        );
        assert!(rules.is_ignored("a/b/tmp"));
        assert!(rules.is_ignored("tmp"));
        assert!(rules.is_ignored("src/a.o"));
        assert!(!rules.is_ignored("src/keep.o"), "negation re-includes");
        assert!(!rules.is_ignored("src/main.c"));
        assert!(rules.has_negations());
        assert!(rules.may_reinclude_under("src"));
        assert!(!rules.may_reinclude_under("build"));
        assert!(!IgnoreRules::parse("a\n").may_reinclude_under("a"));
    }

    #[test]
    fn resolves_containerfile_names() {
        let dir = temp_context();
        write(dir.path(), "Dockerfile", "FROM scratch\n");
        write(dir.path(), "sub/Custom.containerfile", "FROM scratch\n");
        let mut spec = BuildSpec {
            context: dir.path().to_path_buf(),
            ..Default::default()
        };
        assert_eq!(spec.resolve_containerfile().unwrap(), "Dockerfile");
        write(dir.path(), "Containerfile", "FROM scratch\n");
        assert_eq!(
            spec.resolve_containerfile().unwrap(),
            "Containerfile",
            "Containerfile wins"
        );
        spec.containerfile = Some("sub/Custom.containerfile".into());
        assert_eq!(
            spec.resolve_containerfile().unwrap(),
            "sub/Custom.containerfile"
        );
        spec.containerfile = Some(dir.path().join("sub/Custom.containerfile"));
        assert_eq!(
            spec.resolve_containerfile().unwrap(),
            "sub/Custom.containerfile"
        );

        let outside = temp_context();
        write(outside.path(), "Containerfile", "FROM scratch\n");
        spec.containerfile = Some(outside.path().join("Containerfile"));
        assert!(spec.resolve_containerfile().is_err());

        let empty = temp_context();
        let spec = BuildSpec {
            context: empty.path().to_path_buf(),
            ..Default::default()
        };
        assert!(
            spec.resolve_containerfile()
                .unwrap_err()
                .to_string()
                .contains("no Containerfile")
        );
    }

    #[test]
    fn builds_the_query_string() {
        let spec = BuildSpec {
            tags: vec!["localhost/app:1".into(), " ".into(), "app:latest".into()],
            build_args: vec![("GREETING".into(), "hello world".into())],
            target: Some("final".into()),
            platform: Some("linux/arm64".into()),
            no_cache: true,
            ..Default::default()
        };
        let q = spec.query("sub/Containerfile", None);
        assert!(q.starts_with("dockerfile=sub/Containerfile&"));
        assert!(q.contains("&t=localhost/app:1&t=app:latest&"));
        assert!(q.contains("buildargs=%7B%22GREETING%22:%22hello%20world%22%7D"));
        assert!(q.contains("&target=final&platform=linux/arm64&nocache=true&rm=true"));
        assert_eq!(
            BuildSpec::default().query("Containerfile", None),
            "dockerfile=Containerfile&rm=true"
        );
    }

    #[test]
    fn several_platforms_are_built_into_a_list_that_gets_the_names() {
        let dir = temp_context();
        write(dir.path(), "Containerfile", "FROM scratch\n");
        let mut spec = BuildSpec {
            context: dir.path().to_path_buf(),
            tags: vec!["app:1".into()],
            platform: Some("linux/amd64, linux/arm64".into()),
            ..Default::default()
        };
        assert_eq!(
            spec.query("Containerfile", Some("l")),
            "dockerfile=Containerfile&manifest=l&platform=linux/amd64&platform=linux/arm64&rm=true"
        );

        let built = || ok("{\"stream\":\"done\\n\"}");
        let (client, server) = serve("build-list", vec![built(), ok(""), ok("{}")]);
        client.build_image(&spec, |_| {}).unwrap();
        let requests = server.join().unwrap();
        assert!(requests[0].contains("&manifest=localhost/skie-build-"));
        assert!(!requests[0].contains("&t="));
        assert!(
            requests[1].contains("/tag?repo=app&tag=1 HTTP"),
            "{}",
            requests[1]
        );
        assert!(requests[2].starts_with("DELETE /v5.0.0/libpod/manifests/localhost/skie-build-"));

        // A failed build leaves the names alone.
        let failed = ok(r#"{"error":"no such file"}"#);
        let (client, server) = serve("build-list-fails", vec![failed, ok("{}")]);
        assert!(client.build_image(&spec, |_| {}).is_err());
        assert!(server.join().unwrap()[1].starts_with("DELETE /v5.0.0/libpod/manifests/"));

        spec.tags.clear();
        let error = client.build_image(&spec, |_| {}).unwrap_err();
        assert!(error.to_string().contains("needs a name"), "{error}");
    }

    #[test]
    fn parses_build_log_lines() {
        assert_eq!(
            parse_build_line(r#"{"stream":"STEP 1/2: FROM alpine\n"}"#),
            Some(BuildLine::Output("STEP 1/2: FROM alpine\n".into()))
        );
        assert_eq!(
            parse_build_line(r#"{"error":"building at STEP \"RUN false\": exit status 1"}"#),
            Some(BuildLine::Error(
                "building at STEP \"RUN false\": exit status 1".into()
            ))
        );
        assert_eq!(parse_build_line(r#"{"stream":""}"#), None);
        assert_eq!(
            parse_build_line("plain text"),
            Some(BuildLine::Output("plain text\n".into()))
        );
        assert!(is_image_id(&"ab".repeat(32)));
        assert!(!is_image_id("abc"));
    }
}
