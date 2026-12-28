//! The proxy for the programs Skie starts: this computer's own, one the user typed, or none.
//!
//! `podman machine start` also copies these variables into the machine, so the engine there pulls
//! through the same proxy from its next start on.

use std::process::Command;
use std::sync::{Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use crate::machine::output_within;
use crate::process::no_console;

/// Every spelling of the variables, since programs disagree.
const VARIABLES: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// How long what this computer said is used before it is asked again.
const FRESH: Duration = Duration::from_secs(10);

/// How long to wait for this computer's answer.
const ASK_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the proxy comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProxyMode {
    /// The environment's, else what is set on this computer.
    #[default]
    System,
    /// What the user typed.
    Manual,
    /// None, whatever the environment says.
    Off,
}

impl ProxyMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Manual, Self::Off];

    /// Its name in the settings file.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Manual => "manual",
            Self::Off => "off",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Manual => "Manual",
            Self::Off => "No proxy",
        }
    }

    /// The mode a settings file asks for. One from before there was a choice has only addresses,
    /// which then still count.
    #[must_use]
    pub fn from_settings(slug: &str, proxy: &Proxy) -> Self {
        Self::ALL
            .into_iter()
            .find(|mode| mode.slug() == slug)
            .unwrap_or_else(|| {
                if proxy.is_none() {
                    Self::System
                } else {
                    Self::Manual
                }
            })
    }
}

/// Addresses of proxies; empty where there is none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Proxy {
    pub http: String,
    pub https: String,
    /// Hosts that are reached without it, separated by commas.
    pub bypass: String,
}

impl Proxy {
    /// Whether nothing goes through a proxy.
    #[must_use]
    pub fn is_none(&self) -> bool {
        self.http.trim().is_empty() && self.https.trim().is_empty()
    }

    /// The environment variables for it. Blank ones are left out.
    #[must_use]
    pub fn env(&self) -> Vec<(String, String)> {
        [
            ("HTTP_PROXY", &self.http),
            ("HTTPS_PROXY", &self.https),
            ("NO_PROXY", &self.bypass),
        ]
        .into_iter()
        .map(|(name, value)| (name, value.trim()))
        .filter(|(_, value)| !value.is_empty())
        .flat_map(|(name, value)| [name.to_owned(), name.to_lowercase()].map(|n| (n, value.into())))
        .collect()
    }
}

/// What this computer says about proxies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemProxy {
    pub proxy: Proxy,
    /// It uses a script to pick a proxy for each address, which Skie cannot run.
    pub script: bool,
}

impl SystemProxy {
    /// What to tell the user about it.
    #[must_use]
    pub fn describe(&self) -> String {
        let Proxy { http, https, .. } = &self.proxy;
        match (http.is_empty(), https.is_empty()) {
            (true, true) if self.script => {
                "This computer picks its proxy with a script, which Skie cannot use. \
                 Type the address under Manual."
                    .into()
            }
            (true, true) => "No proxy is set on this computer.".into(),
            (false, false) if http != https => format!("Using {http} and {https} (HTTPS)."),
            (_, false) => format!("Using {https}."),
            (false, true) => format!("Using {http}, not for HTTPS."),
        }
    }
}

static CHOICE: RwLock<Option<(ProxyMode, Proxy)>> = RwLock::new(None);
static SYSTEM: Mutex<Option<(Instant, SystemProxy)>> = Mutex::new(None);

/// Chooses the proxy for every program started from now on. `manual` counts only in that mode.
pub fn set(mode: ProxyMode, manual: Proxy) {
    if let Ok(mut choice) = CHOICE.write() {
        *choice = Some((mode, manual));
    }
}

/// Gives `cmd` the chosen proxy. It may ask this computer for it, so not for the UI thread.
pub fn add_to(cmd: &mut Command) -> &mut Command {
    let choice = CHOICE.read().ok().and_then(|choice| choice.clone());
    match choice {
        None => cmd,
        Some((ProxyMode::System, _)) if in_environment() => cmd,
        Some((ProxyMode::System, _)) => cmd.envs(system().proxy.env()),
        Some((ProxyMode::Manual, proxy)) => cmd.envs(proxy.env()),
        Some((ProxyMode::Off, _)) => {
            for name in VARIABLES {
                cmd.env_remove(name);
            }
            cmd
        }
    }
}

/// What [`ProxyMode::System`] comes to right now, for the user. Not for the UI thread.
#[must_use]
pub fn describe_system() -> String {
    if in_environment() {
        "Using the proxy from the environment Skie was started in.".into()
    } else {
        system().describe()
    }
}

/// Whether Skie was started with a proxy, as from a terminal that has one.
fn in_environment() -> bool {
    VARIABLES
        .into_iter()
        .filter(|name| !name.eq_ignore_ascii_case("no_proxy"))
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// What is set on this computer.
fn system() -> SystemProxy {
    let mut known = SYSTEM.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((asked, proxy)) = &*known
        && asked.elapsed() < FRESH
    {
        return proxy.clone();
    }
    let proxy = Source::here().ask().unwrap_or_default();
    *known = Some((Instant::now(), proxy.clone()));
    proxy
}

/// What knows the proxy of this computer.
#[derive(Clone, Copy)]
enum Source {
    /// macOS.
    Scutil,
    /// Windows.
    Registry,
    /// GNOME, and the desktops that share its settings.
    Gsettings,
}

impl Source {
    const fn here() -> Self {
        if cfg!(target_os = "macos") {
            Self::Scutil
        } else if cfg!(windows) {
            Self::Registry
        } else {
            Self::Gsettings
        }
    }

    /// `None` if it is not there or does not answer.
    fn ask(self) -> Option<SystemProxy> {
        let (program, args): (_, &[&str]) = match self {
            Self::Scutil => ("/usr/sbin/scutil", &["--proxy"]),
            Self::Registry => (
                "reg",
                &[
                    "query",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
                ],
            ),
            Self::Gsettings => ("gsettings", &["list-recursively", "org.gnome.system.proxy"]),
        };
        let mut cmd = Command::new(program);
        no_console(&mut cmd).args(args);
        let out = output_within(&mut cmd, ASK_TIMEOUT).ok()??;
        out.status
            .success()
            .then(|| self.parse(&String::from_utf8_lossy(&out.stdout)))
    }

    fn parse(self, text: &str) -> SystemProxy {
        let mut found = match self {
            Self::Scutil => scutil(text),
            Self::Registry => registry(text),
            Self::Gsettings => gsettings(text),
        };
        if found.proxy.is_none() {
            found.proxy.bypass.clear();
        }
        found
    }
}

/// `http://host:port`; empty without a host.
fn address(host: &str, port: &str) -> String {
    let host = host.trim();
    if host.is_empty() {
        return String::new();
    }
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    match port.trim() {
        "" | "0" => format!("http://{host}"),
        port => format!("http://{host}:{port}"),
    }
}

/// `NO_PROXY` for the hosts a system lists. This computer itself is always among them.
fn bypass<'a>(hosts: impl Iterator<Item = &'a str>) -> String {
    let mut all: Vec<String> = ["localhost", "127.0.0.1", "::1"].map(String::from).into();
    for host in hosts.map(str::trim) {
        // `<local>` and the like are words of Windows, not hosts.
        if host.is_empty() || host.starts_with('<') {
            continue;
        }
        let host =
            network(host).unwrap_or_else(|| host.strip_prefix('*').unwrap_or(host).to_owned());
        if !host.is_empty() && !all.contains(&host) {
            all.push(host);
        }
    }
    all.join(",")
}

/// `169.254/16` and `10.*` written out as programs know them: `169.254.0.0/16`, `10.0.0.0/8`.
fn network(host: &str) -> Option<String> {
    let (start, bits) = match host.split_once('/') {
        Some((start, bits)) => (start, Some(bits)),
        None => (host.split_once(".*")?.0, None),
    };
    let mut parts: Vec<&str> = start.split('.').collect();
    if parts.len() > 4 || parts.iter().any(|part| part.parse::<u8>().is_err()) {
        return None;
    }
    let bits = bits.map_or_else(|| (parts.len() * 8).to_string(), str::to_owned);
    parts.resize(4, "0");
    Some(format!("{}/{bits}", parts.join(".")))
}

/// Reads `scutil --proxy`: one dictionary, with a list of exceptions and maybe more dictionaries
/// for single network interfaces, which do not count.
fn scutil(text: &str) -> SystemProxy {
    let mut open: Vec<&str> = Vec::new();
    let mut settings: Vec<(&str, &str)> = Vec::new();
    let mut exceptions = Vec::new();
    for line in text.lines().map(str::trim) {
        let (key, value) = line.split_once(" : ").unwrap_or((line, ""));
        if line.ends_with('{') {
            open.push(key);
        } else if line == "}" {
            open.pop();
        } else if open.len() == 1 {
            settings.push((key, value));
        } else if open.len() == 2 && open.last() == Some(&"ExceptionsList") {
            exceptions.push(value);
        }
    }
    let get = |key: &str| {
        settings
            .iter()
            .find(|(name, _)| *name == key)
            .map_or("", |(_, value)| *value)
    };
    let proxy = |enabled: &str, host: &str, port: &str| {
        if get(enabled) == "1" {
            address(get(host), get(port))
        } else {
            String::new()
        }
    };
    SystemProxy {
        proxy: Proxy {
            http: proxy("HTTPEnable", "HTTPProxy", "HTTPPort"),
            https: proxy("HTTPSEnable", "HTTPSProxy", "HTTPSPort"),
            bypass: bypass(exceptions.into_iter()),
        },
        script: get("ProxyAutoConfigEnable") == "1" || get("ProxyAutoDiscoveryEnable") == "1",
    }
}

/// Reads `reg query` of the Internet Settings: `    ProxyServer    REG_SZ    proxy:8080`.
fn registry(text: &str) -> SystemProxy {
    let get = |key: &str| {
        text.lines()
            .find_map(|line| {
                let rest = line.trim().strip_prefix(key)?;
                let (kind, value) = rest.trim_start().split_once(char::is_whitespace)?;
                (rest.starts_with(char::is_whitespace) && kind.starts_with("REG_"))
                    .then(|| value.trim())
            })
            .unwrap_or_default()
    };
    let server = if get("ProxyEnable") == "0x1" {
        get("ProxyServer")
    } else {
        ""
    };
    // One for everything, or `http=a:1;https=b:2`.
    let proxy = |kind: &str| {
        let found = if server.contains('=') {
            server
                .split(';')
                .filter_map(|part| part.split_once('='))
                .find(|(name, _)| name.trim() == kind)
                .map_or("", |(_, at)| at.trim())
        } else {
            server
        };
        if found.is_empty() || found.contains("://") {
            found.to_owned()
        } else {
            format!("http://{found}")
        }
    };
    SystemProxy {
        proxy: Proxy {
            http: proxy("http"),
            https: proxy("https"),
            bypass: bypass(get("ProxyOverride").split(';')),
        },
        script: !get("AutoConfigURL").is_empty(),
    }
}

/// Reads `gsettings list-recursively`: `org.gnome.system.proxy.http host 'proxy'`.
fn gsettings(text: &str) -> SystemProxy {
    let get = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(' '))
            .unwrap_or_default()
            .trim()
    };
    let word = |key: &str| get(key).trim_matches('\'');
    let mode = word("org.gnome.system.proxy mode");
    let proxy = |host: &str, port: &str| {
        if mode == "manual" {
            address(word(host), get(port))
        } else {
            String::new()
        }
    };
    let ignored = get("org.gnome.system.proxy ignore-hosts");
    let ignored = ignored.strip_prefix("@as ").unwrap_or(ignored);
    SystemProxy {
        proxy: Proxy {
            http: proxy(
                "org.gnome.system.proxy.http host",
                "org.gnome.system.proxy.http port",
            ),
            https: proxy(
                "org.gnome.system.proxy.https host",
                "org.gnome.system.proxy.https port",
            ),
            bypass: bypass(
                ignored
                    .trim_matches(['[', ']'])
                    .split(',')
                    .map(|host| host.trim().trim_matches('\'')),
            ),
        },
        script: mode == "auto",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const LOCAL: &str = "localhost,127.0.0.1,::1";

    #[test]
    fn macos_settings_are_read() {
        let text = "<dictionary> {\n  ExceptionsList : <array> {\n    0 : *.local\n    1 : 169.254/16\n  }\n  \
                    HTTPEnable : 1\n  HTTPPort : 3128\n  HTTPProxy : proxy.test\n  HTTPSEnable : 0\n  \
                    HTTPSProxy : old.test\n  __SCOPED__ : <dictionary> {\n    en0 : <dictionary> {\n      \
                    HTTPSEnable : 1\n      HTTPSProxy : other.test\n    }\n  }\n}\n";
        let found = Source::Scutil.parse(text);
        assert_eq!(found.proxy.http, "http://proxy.test:3128");
        assert_eq!(found.proxy.https, "", "off, or only for one interface");
        assert_eq!(found.proxy.bypass, format!("{LOCAL},.local,169.254.0.0/16"));
        assert!(found.describe().contains("not for HTTPS"));

        let none = "<dictionary> {\n  ExceptionsList : <array> {\n    0 : *.local\n  }\n  FTPPassive : 1\n}\n";
        assert_eq!(Source::Scutil.parse(none), SystemProxy::default());
        let script = Source::Scutil.parse("<dictionary> {\n  ProxyAutoConfigEnable : 1\n}\n");
        assert!(script.proxy.is_none() && script.describe().contains("script"));
    }

    #[test]
    fn windows_settings_are_read() {
        let query = |enabled: u8, server: &str| {
            Source::Registry.parse(&format!(
                "\r\nHKEY_CURRENT_USER\\Software\\Internet Settings\r\n    \
                 ProxyEnable    REG_DWORD    0x{enabled}\r\n    \
                 ProxyServer    REG_SZ    {server}\r\n    \
                 ProxyOverride    REG_SZ    *.corp.test;10.*;<local>\r\n"
            ))
        };
        let one = query(1, "proxy.test:8080");
        assert_eq!(one.proxy.http, "http://proxy.test:8080");
        assert_eq!(one.proxy.https, one.proxy.http);
        assert_eq!(one.proxy.bypass, format!("{LOCAL},.corp.test,10.0.0.0/8"));
        assert_eq!(one.describe(), "Using http://proxy.test:8080.");

        let each = query(1, "http=a.test:1;https=b.test:2;socks=c.test:3");
        assert_eq!(each.proxy.http, "http://a.test:1");
        assert_eq!(each.proxy.https, "http://b.test:2");
        assert_eq!(query(0, "proxy.test:8080"), SystemProxy::default());
    }

    #[test]
    fn gnome_settings_are_read() {
        let list = |mode: &str| {
            Source::Gsettings.parse(&format!(
                "org.gnome.system.proxy autoconfig-url ''\n\
                 org.gnome.system.proxy ignore-hosts ['localhost', '127.0.0.0/8', '::1', 'a.test']\n\
                 org.gnome.system.proxy mode '{mode}'\n\
                 org.gnome.system.proxy.http host 'proxy.test'\n\
                 org.gnome.system.proxy.http port 8080\n\
                 org.gnome.system.proxy.https host ''\n\
                 org.gnome.system.proxy.https port 0\n"
            ))
        };
        let manual = list("manual");
        assert_eq!(manual.proxy.http, "http://proxy.test:8080");
        assert_eq!(manual.proxy.https, "");
        assert_eq!(manual.proxy.bypass, format!("{LOCAL},127.0.0.0/8,a.test"));
        assert_eq!(list("none"), SystemProxy::default());
        assert!(list("auto").script);
    }

    #[test]
    fn odd_hosts_are_kept_or_left_out() {
        assert_eq!(address("::1", "80"), "http://[::1]:80");
        assert_eq!(address("a", "0"), "http://a");
        assert_eq!(address(" ", "80"), "");
        assert_eq!(network("192.168.*"), Some("192.168.0.0/16".into()));
        for name in ["a.test", "a/b", "1.2.3.4.5/8", "fe80::/10"] {
            assert_eq!(network(name), None, "{name}");
        }
    }

    #[test]
    fn older_settings_keep_their_proxy() {
        let typed = Proxy {
            http: "http://p:1".into(),
            ..Proxy::default()
        };
        let mode = ProxyMode::from_settings;
        assert_eq!(mode("", &Proxy::default()), ProxyMode::System);
        assert_eq!(mode("", &typed), ProxyMode::Manual);
        assert_eq!(mode("off", &typed), ProxyMode::Off);
        assert_eq!(mode("later", &Proxy::default()), ProxyMode::System);
    }

    #[test]
    fn a_proxy_is_passed_on_in_both_spellings() {
        let proxy = Proxy {
            http: " http://p:1 ".into(),
            https: String::new(),
            bypass: "   ".into(),
        };
        let expected = ["HTTP_PROXY", "http_proxy"].map(|n| (n.into(), "http://p:1".into()));
        assert_eq!(proxy.env(), expected);
    }

    /// The only test that sets the choice, which all of them share.
    #[test]
    fn programs_get_the_chosen_proxy() {
        // Windows takes both spellings for one variable, so the names are compared in lower case.
        let vars = |mode, proxy: &Proxy| {
            set(mode, proxy.clone());
            let mut cmd = Command::new("x");
            add_to(&mut cmd);
            cmd.get_envs()
                .map(|(name, value)| {
                    (
                        name.to_ascii_lowercase().into_string().unwrap(),
                        value.map(ToOwned::to_owned),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        };
        let typed = Proxy {
            https: "http://p:1".into(),
            ..Proxy::default()
        };
        assert_eq!(
            vars(ProxyMode::Manual, &typed),
            BTreeMap::from([("https_proxy".to_owned(), Some("http://p:1".into()))])
        );
        let off = vars(ProxyMode::Off, &typed);
        let names: Vec<&str> = off.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            ["all_proxy", "http_proxy", "https_proxy", "no_proxy"]
        );
        assert!(off.values().all(Option::is_none), "taken away");
        *CHOICE.write().unwrap() = None;
    }
}
