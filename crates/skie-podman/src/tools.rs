//! The command line programs Skie uses besides Podman: `docker-compose` and `kubectl`.
//!
//! Skie finds the ones that are installed, and can keep copies of its own in `~/.skie/bin`. Those
//! come from where their projects publish them, are checked against the published SHA-256, and
//! are used before any other copy. Nothing outside that folder is ever changed.

use std::{
    env,
    fmt::Write as _,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use sha2::{Digest as _, Sha256};

use crate::{Error, Result, machine, process::no_console};

/// A program Skie can install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    /// `docker-compose`, which `podman compose` runs.
    Compose,
    /// `kubectl`, for everything about Kubernetes.
    Kubectl,
}

impl Tool {
    /// Every tool, in the order they are shown.
    pub const ALL: [Self; 2] = [Self::Compose, Self::Kubectl];

    /// The program's name, without `.exe`.
    #[must_use]
    pub const fn program(self) -> &'static str {
        match self {
            Self::Compose => "docker-compose",
            Self::Kubectl => "kubectl",
        }
    }

    /// What Skie uses it for.
    #[must_use]
    pub const fn purpose(self) -> &'static str {
        match self {
            Self::Compose => "Up and Down of Compose projects",
            Self::Kubectl => "Everything about Kubernetes clusters",
        }
    }

    /// Where it comes from.
    #[must_use]
    pub const fn source(self) -> &'static str {
        match self {
            Self::Compose => "github.com/docker/compose",
            Self::Kubectl => "dl.k8s.io",
        }
    }

    /// The programs that do its job, best first.
    const fn programs(self) -> &'static [&'static str] {
        match self {
            Self::Compose => &["docker-compose", "podman-compose"],
            Self::Kubectl => &["kubectl"],
        }
    }

    /// The download for a system, as Rust names it: its address and that of its checksum.
    fn download(self, version: &str, os: &str, arch: &str) -> Option<Download> {
        let exe = if os == "windows" { ".exe" } else { "" };
        match self {
            Self::Compose => {
                let os = match os {
                    "macos" => "darwin",
                    "linux" | "windows" => os,
                    _ => return None,
                };
                let arch = Some(arch).filter(|a| matches!(*a, "x86_64" | "aarch64"))?;
                let base = format!("https://github.com/docker/compose/releases/download/{version}");
                let file = format!("docker-compose-{os}-{arch}{exe}");
                Some(Download {
                    url: format!("{base}/{file}"),
                    checksum_url: format!("{base}/checksums.txt"),
                    file,
                })
            }
            Self::Kubectl => {
                let os = match os {
                    "macos" => "darwin",
                    "linux" | "windows" => os,
                    _ => return None,
                };
                let arch = match arch {
                    "x86_64" => "amd64",
                    "aarch64" => "arm64",
                    _ => return None,
                };
                let file = format!("kubectl{exe}");
                let url = format!("https://dl.k8s.io/release/{version}/bin/{os}/{arch}/{file}");
                Some(Download {
                    checksum_url: format!("{url}.sha256"),
                    url,
                    file,
                })
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Download {
    url: String,
    checksum_url: String,
    /// The name it is listed under where one file has the checksums of all.
    file: String,
}

/// An installed program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Where it is.
    pub path: PathBuf,
    /// Its version without the `v`, if it says one.
    pub version: Option<String>,
    /// Whether it is Skie's own copy.
    pub own: bool,
}

impl Found {
    /// Whether `latest` is newer than this one. A program that does not say its version is not
    /// called old, and neither is another program that does the same job.
    #[must_use]
    pub fn is_older_than(&self, tool: Tool, latest: &str) -> bool {
        self.path.file_stem().and_then(|name| name.to_str()) == Some(tool.program())
            && match (
                self.version.as_deref().and_then(numbers),
                numbers(latest.trim_start_matches('v')),
            ) {
                (Some(have), Some(latest)) => have < latest,
                _ => false,
            }
    }
}

/// What is known about a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// Which one.
    pub tool: Tool,
    /// The program Skie uses for it, if there is one.
    pub found: Option<Found>,
    /// Its newest version, like `v1.38.0`, or why that is not known. `None` until somebody asks.
    pub latest: Option<std::result::Result<String, String>>,
}

impl Seen {
    /// The newer version there is, for a program that is installed.
    #[must_use]
    pub fn newer(&self) -> Option<&str> {
        let latest = self.latest.as_ref()?.as_deref().ok()?;
        self.found
            .as_ref()
            .filter(|found| found.is_older_than(self.tool, latest))
            .map(|_| latest)
    }

    /// Whether Skie has a copy of its own.
    #[must_use]
    pub fn is_own(&self) -> bool {
        self.found.as_ref().is_some_and(|found| found.own)
    }
}

/// How [`Toolbox`] gets things from the internet.
pub trait Fetch: Send + Sync {
    /// The text at `url`.
    ///
    /// # Errors
    ///
    /// Why it could not be read.
    fn text(&self, url: &str) -> Result<String>;

    /// Where `url` sends its visitors.
    ///
    /// # Errors
    ///
    /// Why it could not be asked, or that it sends them nowhere.
    fn redirect(&self, url: &str) -> Result<String>;

    /// Writes what is at `url` to a file.
    ///
    /// # Errors
    ///
    /// Why it could not be downloaded.
    fn save(&self, url: &str, to: &Path) -> Result<()>;
}

/// The `curl` every supported system comes with. Only ever talks HTTPS.
struct Curl;

impl Curl {
    fn run(what: &str, configure: impl FnOnce(&mut Command)) -> Result<String> {
        let mut curl = Command::new("curl");
        no_console(&mut curl)
            .args(["--silent", "--show-error", "--fail"])
            .args(["--proto", "=https", "--retry", "2"])
            .envs(machine::proxy_env());
        configure(&mut curl);
        let out = curl
            .output()
            .map_err(|error| Error::Invalid(format!("could not run curl: {error}")))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(Error::Invalid(format!(
                "could not download {what}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

impl Fetch for Curl {
    fn text(&self, url: &str) -> Result<String> {
        Self::run(url, |curl| {
            curl.args(["--location", "--max-time", "30"]).arg(url);
        })
    }

    fn redirect(&self, url: &str) -> Result<String> {
        let head = Self::run(url, |curl| {
            curl.args(["--head", "--max-time", "30"]).arg(url);
        })?;
        location(&head)
            .map(str::to_owned)
            .ok_or_else(|| Error::Invalid(format!("{url} did not name a release")))
    }

    fn save(&self, url: &str, to: &Path) -> Result<()> {
        Self::run(url, |curl| {
            curl.args(["--location", "--max-time", "900", "--output"])
                .arg(to)
                .arg(url);
        })
        .map(drop)
    }
}

/// The `Location` in the head of an HTTP answer.
fn location(head: &str) -> Option<&str> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("location").then(|| value.trim())
    })
}

/// Skie's own copies of the tools, and a view of the ones that are installed.
#[derive(Clone)]
pub struct Toolbox {
    dir: PathBuf,
    fetch: Arc<dyn Fetch>,
}

impl Toolbox {
    /// The one in the user's Skie folder, filled from the internet.
    #[must_use]
    pub fn system() -> Self {
        Self::new(own_dir(), Arc::new(Curl))
    }

    /// One in `dir`, filled by `fetch`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, fetch: Arc<dyn Fetch>) -> Self {
        Self {
            dir: dir.into(),
            fetch,
        }
    }

    /// The folder with Skie's own copies. It may not exist yet.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Looks at every tool. Asks the internet for the newest versions only if `check` is set.
    #[must_use]
    pub fn look(&self, check: bool) -> Vec<Seen> {
        Tool::ALL
            .into_iter()
            .map(|tool| Seen {
                tool,
                found: self.find(tool),
                latest: check.then(|| self.latest(tool).map_err(|error| error.to_string())),
            })
            .collect()
    }

    /// The program Skie uses for `tool`, if there is one. Asks it for its version, so it takes a
    /// moment.
    #[must_use]
    pub fn find(&self, tool: Tool) -> Option<Found> {
        let path = tool
            .programs()
            .iter()
            .find_map(|name| find_in(Some(&self.dir), name))?;
        Some(Found {
            version: version_of(tool, &path),
            own: path.starts_with(&self.dir),
            path,
        })
    }

    /// The newest release, like `v1.38.0`.
    ///
    /// # Errors
    ///
    /// Why it is not known.
    pub fn latest(&self, tool: Tool) -> Result<String> {
        let text = match tool {
            Tool::Kubectl => self
                .fetch
                .text("https://dl.k8s.io/release/stable.txt")?
                .trim()
                .to_owned(),
            Tool::Compose => {
                let release = self
                    .fetch
                    .redirect("https://github.com/docker/compose/releases/latest")?;
                release.rsplit('/').next().unwrap_or_default().to_owned()
            }
        };
        // It becomes part of an address, so it has to be a version and nothing else.
        let is_version = text
            .strip_prefix('v')
            .is_some_and(|v| v.split('.').count() == 3 && numbers(v).is_some());
        if is_version {
            Ok(text)
        } else {
            Err(Error::Invalid(format!(
                "{} did not name the newest {}",
                tool.source(),
                tool.program()
            )))
        }
    }

    /// Puts the newest release into Skie's own folder, in place of an older one there, and
    /// returns its version.
    ///
    /// # Errors
    ///
    /// Why there is no download for this computer, why it could not be downloaded or written, or
    /// that it is not what its project published. An older copy is then still there.
    pub fn install(&self, tool: Tool) -> Result<String> {
        self.install_for(tool, env::consts::OS, env::consts::ARCH)
    }

    fn install_for(&self, tool: Tool, os: &str, arch: &str) -> Result<String> {
        let name = tool.program();
        let version = self.latest(tool)?;
        let download = tool.download(&version, os, arch).ok_or_else(|| {
            Error::Invalid(format!("there is no {name} to download for {os} on {arch}"))
        })?;
        let published = listed_hash(&self.fetch.text(&download.checksum_url)?, &download.file)
            .ok_or_else(|| Error::Invalid(format!("{name} {version} has no published checksum")))?;

        let cannot = |doing: &str, error: std::io::Error| {
            Error::Invalid(format!(
                "could not {doing} in {}: {error}",
                self.dir.display()
            ))
        };
        fs::create_dir_all(&self.dir).map_err(|e| cannot("make a folder", e))?;
        // Next to where it goes, so that moving it there is one step.
        let work = tempfile::Builder::new()
            .prefix(".download-")
            .tempdir_in(&self.dir)
            .map_err(|e| cannot("make a folder", e))?;
        let file = work.path().join(executable(name));
        self.fetch.save(&download.url, &file)?;
        let got = sha256(&file).map_err(|e| cannot("read the download", e))?;
        if got != published {
            return Err(Error::Invalid(format!(
                "the download of {name} {version} does not match its published checksum, so it was thrown away"
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755))
                .map_err(|e| cannot("make the program runnable", e))?;
        }
        fs::rename(&file, self.own_path(tool)).map_err(|e| cannot("put the program", e))?;
        Ok(version)
    }

    /// Removes Skie's own copy. Other copies are never touched.
    ///
    /// # Errors
    ///
    /// Why it could not be removed.
    pub fn remove(&self, tool: Tool) -> Result<()> {
        let path = self.own_path(tool);
        fs::remove_file(&path).map_err(|error| {
            Error::Invalid(format!("could not remove {}: {error}", path.display()))
        })
    }

    fn own_path(&self, tool: Tool) -> PathBuf {
        self.dir.join(executable(tool.program()))
    }
}

/// The line that makes a terminal find the programs in `dir`.
#[must_use]
pub fn path_line(dir: &Path) -> String {
    if cfg!(windows) {
        format!("$env:Path = \"{};$env:Path\"", dir.display())
    } else {
        format!("export PATH=\"{}:$PATH\"", dir.display())
    }
}

/// Where Skie keeps its own copies: `$SKIE_HOME/bin` or `~/.skie/bin`.
fn own_dir() -> PathBuf {
    crate::registry::default_index_path().with_file_name("bin")
}

/// Where programs often are that a `PATH` does not name: one that was started from the Finder or
/// a dock gets a short one.
const USUAL_DIRS: [&str; 5] = [
    "/opt/podman/bin",
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/usr/bin",
    "/snap/bin",
];

/// Finds a program by its name without `.exe`: Skie's own copy, then `$PATH`, then the usual
/// folders.
#[must_use]
pub fn find(name: &str) -> Option<PathBuf> {
    find_in(Some(&own_dir()), name)
}

/// Skie's own copy of a program, if there is one.
#[must_use]
pub fn find_own(name: &str) -> Option<PathBuf> {
    Some(own_dir().join(executable(name))).filter(|path| path.is_file())
}

fn find_in(own: Option<&Path>, name: &str) -> Option<PathBuf> {
    let file = executable(name);
    search_dirs(own)
        .into_iter()
        .map(|dir| dir.join(&file))
        .find(|path| path.is_file())
}

fn search_dirs(own: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = own.map(Path::to_path_buf).into_iter().collect();
    if let Some(path) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path));
    }
    for usual in USUAL_DIRS {
        let usual = PathBuf::from(usual);
        if !dirs.contains(&usual) {
            dirs.push(usual);
        }
    }
    dirs
}

/// `$PATH` for the programs Skie starts, with every folder [`find`] looks in.
pub(crate) fn search_path() -> std::ffi::OsString {
    env::join_paths(search_dirs(Some(&own_dir())))
        .unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
}

fn executable(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

/// The version a program says it has. Not every program answers, and none may keep Skie waiting.
fn version_of(tool: Tool, path: &Path) -> Option<String> {
    let mut cmd = Command::new(path);
    no_console(&mut cmd).args(match tool {
        Tool::Compose => ["version", "--short"],
        Tool::Kubectl => ["version", "--client"],
    });
    let out = machine::output_within(&mut cmd, Duration::from_secs(10)).ok()??;
    first_version(&String::from_utf8_lossy(&out.stdout))
}

/// The first thing in `text` that looks like a version, without its `v`.
fn first_version(text: &str) -> Option<String> {
    text.split(|c: char| c.is_whitespace() || "\",".contains(c))
        .map(|word| word.trim_start_matches('v'))
        .find(|word| numbers(word).is_some())
        .map(str::to_owned)
}

/// `1.38.0` as numbers that can be compared; what follows a `-` or `+` does not count.
fn numbers(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
    let (major, minor) = (parts.next()??, parts.next()??);
    let patch = parts.next().unwrap_or(Some(0))?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// The SHA-256 for `file` in a published list, or the only one in a file with just one.
fn listed_hash(text: &str, file: &str) -> Option<String> {
    let is_hash = |word: &&str| word.len() == 64 && word.bytes().all(|b| b.is_ascii_hexdigit());
    text.lines()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            let hash = words.next().filter(is_hash)?;
            let named = words
                .next()
                .is_none_or(|name| name.trim_start_matches('*') == file);
            named.then_some(hash)
        })
        .map(str::to_ascii_lowercase)
}

fn sha256(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(path)?;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        let Some(chunk) = buffer.get(..read).filter(|chunk| !chunk.is_empty()) else {
            break;
        };
        hasher.update(chunk);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(64), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// The project servers, in memory.
    #[derive(Default)]
    struct Shelf {
        program: Vec<u8>,
        /// Sent instead of the right checksum.
        wrong: Option<&'static str>,
        stable: Option<&'static str>,
        asked: Mutex<Vec<String>>,
    }

    impl Shelf {
        fn hash(&self) -> String {
            self.wrong
                .map_or_else(|| hex(&Sha256::digest(&self.program)), str::to_owned)
        }
    }

    impl Fetch for Shelf {
        fn text(&self, url: &str) -> Result<String> {
            self.asked.lock().unwrap().push(url.to_owned());
            if url.ends_with("/stable.txt") {
                return Ok(format!("{}\n", self.stable.unwrap_or("v1.38.0")));
            }
            if url.ends_with("/checksums.txt") {
                return Ok(format!(
                    "{} *docker-compose-darwin-x86_64\n{} *docker-compose-linux-x86_64\n",
                    "0".repeat(64),
                    self.hash()
                ));
            }
            Ok(self.hash())
        }

        fn redirect(&self, _: &str) -> Result<String> {
            Ok("https://github.com/docker/compose/releases/tag/v5.8.1".to_owned())
        }

        fn save(&self, url: &str, to: &Path) -> Result<()> {
            self.asked.lock().unwrap().push(url.to_owned());
            fs::write(to, &self.program)?;
            Ok(())
        }
    }

    fn toolbox(shelf: Shelf) -> (tempfile::TempDir, Arc<Shelf>, Toolbox) {
        let home = tempfile::tempdir().unwrap();
        let shelf = Arc::new(shelf);
        let fetch: Arc<dyn Fetch> = Arc::<Shelf>::clone(&shelf);
        let toolbox = Toolbox::new(home.path().join("bin"), fetch);
        (home, shelf, toolbox)
    }

    fn files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir).map_or_else(
            |_| Vec::new(),
            |all| {
                all.map(|f| f.unwrap().file_name().into_string().unwrap())
                    .collect()
            },
        )
    }

    #[test]
    fn installs_what_the_project_published_and_removes_it_again() {
        let (_home, shelf, toolbox) = toolbox(Shelf {
            program: b"#!/bin/sh\necho 'Client Version: v1.38.0'\n".to_vec(),
            ..Shelf::default()
        });
        assert_eq!(
            toolbox
                .install_for(Tool::Kubectl, "linux", "aarch64")
                .unwrap(),
            "v1.38.0"
        );
        assert_eq!(
            *shelf.asked.lock().unwrap(),
            [
                "https://dl.k8s.io/release/stable.txt",
                "https://dl.k8s.io/release/v1.38.0/bin/linux/arm64/kubectl.sha256",
                "https://dl.k8s.io/release/v1.38.0/bin/linux/arm64/kubectl",
            ]
        );
        // Only the program is left, not the folder it was downloaded to.
        assert_eq!(files(toolbox.dir()), [executable("kubectl")]);
        let found = toolbox.find(Tool::Kubectl).unwrap();
        assert!(found.own, "Skie's copy comes before any other");
        let asked = shelf.asked.lock().unwrap().len();
        let seen = toolbox.look(false);
        assert!(seen.iter().all(|seen| seen.latest.is_none()));
        assert_eq!(shelf.asked.lock().unwrap().len(), asked, "nobody was asked");
        let seen = toolbox.look(true);
        let kubectl = seen.iter().find(|s| s.tool == Tool::Kubectl).unwrap();
        assert!(kubectl.is_own());
        assert_eq!(kubectl.latest, Some(Ok("v1.38.0".to_owned())));
        assert_eq!(kubectl.newer(), None);
        // Linux does not start a file while a program that another test just started still has it
        // open.
        #[cfg(unix)]
        assert!((0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            version_of(Tool::Kubectl, &found.path).as_deref() == Some("1.38.0")
        }));

        toolbox.remove(Tool::Kubectl).unwrap();
        assert!(files(toolbox.dir()).is_empty());
        assert!(toolbox.find(Tool::Kubectl).is_none_or(|found| !found.own));
        assert!(toolbox.remove(Tool::Kubectl).is_err());
    }

    #[test]
    fn compose_is_checked_against_its_own_line_of_the_list() {
        let (_home, shelf, toolbox) = toolbox(Shelf {
            program: b"compose".to_vec(),
            ..Shelf::default()
        });
        toolbox
            .install_for(Tool::Compose, "linux", "x86_64")
            .unwrap();
        assert_eq!(
            shelf.asked.lock().unwrap().last().unwrap(),
            "https://github.com/docker/compose/releases/download/v5.8.1/docker-compose-linux-x86_64"
        );
        // The same bytes are not the Mac's program.
        assert!(
            toolbox
                .install_for(Tool::Compose, "macos", "x86_64")
                .is_err()
        );
        // One that is not in the list at all.
        let missing = toolbox.install_for(Tool::Compose, "linux", "aarch64");
        assert!(
            missing
                .unwrap_err()
                .to_string()
                .contains("no published checksum")
        );
    }

    #[test]
    fn a_download_that_does_not_match_changes_nothing() {
        let (_home, _, toolbox) = toolbox(Shelf {
            program: b"something else".to_vec(),
            wrong: Some("6a684d35df8804a63611144380b918cbcc0874a316f0c41917fbb1c167b2b978"),
            ..Shelf::default()
        });
        fs::create_dir_all(toolbox.dir()).unwrap();
        fs::write(toolbox.own_path(Tool::Kubectl), "the old one").unwrap();
        let error = toolbox
            .install_for(Tool::Kubectl, "macos", "aarch64")
            .unwrap_err();
        assert!(error.to_string().contains("does not match"), "{error}");
        assert_eq!(files(toolbox.dir()), [executable("kubectl")]);
        assert_eq!(
            fs::read_to_string(toolbox.own_path(Tool::Kubectl)).unwrap(),
            "the old one"
        );
    }

    #[test]
    fn only_a_version_gets_into_an_address() {
        for answer in [
            "v1.38.0/../../evil",
            "<html>",
            "",
            "1.38.0",
            "v1.38",
            "v1.38.0-rc.1/x",
        ] {
            let (_home, shelf, toolbox) = toolbox(Shelf {
                stable: Some(answer),
                ..Shelf::default()
            });
            assert!(
                toolbox
                    .install_for(Tool::Kubectl, "linux", "x86_64")
                    .is_err()
            );
            assert_eq!(shelf.asked.lock().unwrap().len(), 1, "{answer}");
        }
    }

    #[test]
    fn a_computer_without_a_download_is_told_so() {
        let (_home, _, toolbox) = toolbox(Shelf::default());
        for tool in Tool::ALL {
            for (os, arch) in [("freebsd", "x86_64"), ("linux", "mips")] {
                let error = toolbox.install_for(tool, os, arch).unwrap_err();
                assert!(error.to_string().contains("there is no"), "{error}");
            }
            let windows = tool.download("v1.2.3", "windows", "x86_64").unwrap();
            assert_eq!(
                Path::new(&windows.url).extension().unwrap(),
                "exe",
                "{windows:?}"
            );
        }
    }

    #[test]
    fn reads_versions_as_the_programs_print_them() {
        let version = |text| first_version(text);
        assert_eq!(
            version("Client Version: v1.31.0\nKustomize Version: v5.4.2\n").as_deref(),
            Some("1.31.0")
        );
        assert_eq!(version("5.6.0\n").as_deref(), Some("5.6.0"));
        assert_eq!(
            version("Client Version: version.Info{Major:\"1\", GitVersion:\"v1.27.3+k3s1\"}")
                .as_deref(),
            Some("1.27.3+k3s1")
        );
        assert_eq!(
            version("podman-compose version 1.0.6\n").as_deref(),
            Some("1.0.6")
        );
        assert_eq!(version("command not found"), None);
    }

    #[test]
    fn knows_an_old_version() {
        let found = |name: &str, version: Option<&str>| Found {
            path: PathBuf::from("/bin").join(executable(name)),
            version: version.map(str::to_owned),
            own: false,
        };
        let old = |version, latest| found("kubectl", version).is_older_than(Tool::Kubectl, latest);
        assert!(old(Some("1.9.0"), "v1.31.0"));
        assert!(!old(Some("1.31.0"), "v1.31.0"));
        assert!(!old(Some("1.32.0"), "v1.31.0"));
        assert!(!old(None, "v1.31.0"));
        // podman-compose counts its versions differently.
        assert!(!found("podman-compose", Some("1.0.6")).is_older_than(Tool::Compose, "v5.8.1"));
    }

    #[test]
    fn finds_where_a_release_page_leads() {
        let head = "HTTP/2 302 \r\nserver: github.com\r\nlocation: https://github.com/docker/compose/releases/tag/v5.8.1\r\n\r\n";
        assert_eq!(
            location(head),
            Some("https://github.com/docker/compose/releases/tag/v5.8.1")
        );
        assert_eq!(location("HTTP/2 200 \r\n\r\n"), None);
    }

    #[test]
    fn programs_skie_starts_find_its_own_copies_first() {
        let dirs = search_dirs(Some(Path::new("/own")));
        assert_eq!(dirs.first().unwrap(), Path::new("/own"));
        for usual in USUAL_DIRS {
            assert!(dirs.contains(&PathBuf::from(usual)));
        }
        assert!(path_line(Path::new("/own")).contains("/own"));
    }
}
