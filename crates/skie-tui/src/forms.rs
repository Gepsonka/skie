//! The concrete forms (run a container, create a volume, network or pod): their fields, and how
//! a filled-in form becomes an engine [`Command`].
//!
//! Parsing is deliberately plain: comma-separated lists, `a:b` pairs. Every parser is a pure
//! function that says which input it did not understand.

use skie_podman::machine::MachineSpec;
use skie_podman::{
    Mount, NetworkMode, NetworkSpec, PodSpec, RestartPolicy, RunSpec, VolumeSpec, is_cidr,
};

use crate::engine::{Command, MachineCommand};
use crate::form::{Field, Form};
use crate::quadlet_worker::QuadletCommand;

/// Which form is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormKind {
    /// Run a container; `image` presets the image field.
    Run {
        /// The image to start from, possibly empty.
        image: String,
    },
    /// Create a volume.
    Volume,
    /// Create a network.
    Network,
    /// Create a pod.
    Pod,
    /// Create a Podman machine.
    Machine,
    /// Create a quadlet from the starter template for its kind.
    Quadlet,
}

/// A fresh form of `kind`.
#[must_use]
pub fn new_form(kind: &FormKind) -> Form {
    match kind {
        FormKind::Run { image } => Form::new(
            "Run a container",
            "Run",
            vec![
                Field::text("image", "Image", "alpine:3.20").with_text(image),
                Field::text("name", "Name", "optional"),
                Field::text("ports", "Ports", "8080:80, 9090:90  (host:container)"),
                Field::text("env", "Environment", "KEY=value, OTHER=value"),
                Field::text("command", "Command", "overrides the image's, e.g. sleep 60"),
                Field::text("volumes", "Volumes", "/host:/ctr[:ro], name:/ctr"),
                Field::text(
                    "network",
                    "Network",
                    "default, host, none or a network name",
                ),
                Field::text(
                    "restart",
                    "Restart",
                    "no, always, on-failure[:N], unless-stopped",
                ),
                Field::text("memory", "Memory", "MiB, or with m/g: 512, 2g"),
                Field::text("cpus", "CPUs", "e.g. 1.5"),
                Field::toggle("remove", "Remove when it exits", false),
            ],
        ),
        FormKind::Volume => Form::new(
            "Create a volume",
            "Create",
            vec![
                Field::text("name", "Name", "optional; generated if empty"),
                Field::text("driver", "Driver", "default: local"),
                Field::text("labels", "Labels", "key=value, other=value"),
            ],
        ),
        FormKind::Network => Form::new(
            "Create a network",
            "Create",
            vec![
                Field::text("name", "Name", "required"),
                Field::text("driver", "Driver", "default: bridge"),
                Field::text("subnet", "Subnet", "10.89.0.0/24"),
                Field::text("gateway", "Gateway", "needs a subnet"),
                Field::toggle("dns", "DNS between containers", true),
                Field::toggle("internal", "Internal (no outside access)", false),
                Field::toggle("ipv6", "IPv6", false),
                Field::text("labels", "Labels", "key=value, other=value"),
            ],
        ),
        FormKind::Machine => {
            let defaults = MachineSpec::default();
            Form::new(
                "Create a Podman machine",
                "Create",
                vec![
                    Field::text("name", "Name", "letters, digits, _ . -").with_text(&defaults.name),
                    Field::text("cpus", "CPUs", "").with_text(&defaults.cpus.to_string()),
                    Field::text("memory", "Memory (MiB)", "")
                        .with_text(&defaults.memory_mib.to_string()),
                    Field::text("disk", "Disk (GiB)", "").with_text(&defaults.disk_gib.to_string()),
                    Field::toggle(
                        "rootful",
                        "Rootful (containers run as root)",
                        defaults.rootful,
                    ),
                    Field::toggle("start", "Start it once created", defaults.start_now),
                ],
            )
        }
        FormKind::Quadlet => Form::new(
            "Create a quadlet",
            "Create",
            vec![Field::text(
                "name",
                "File name",
                "web.container; also .pod .volume .network .kube .image .build",
            )],
        ),
        FormKind::Pod => Form::new(
            "Create a pod",
            "Create",
            vec![
                Field::text("name", "Name", "optional; generated if empty"),
                Field::text("ports", "Ports", "8080:80, 9090:90  (host:container)"),
            ],
        ),
    }
}

/// Turn a filled-in form into the command that carries it out, or say what is wrong with it.
///
/// # Errors
///
/// What is wrong with the form, ready to show the user.
pub fn build(kind: &FormKind, form: &Form) -> Result<Command, String> {
    match kind {
        FormKind::Run { .. } => build_run(form).map(|spec| Command::RunContainer(Box::new(spec))),
        FormKind::Volume => Ok(Command::CreateVolume(VolumeSpec {
            name: form.text("name").to_owned(),
            driver: form.text("driver").to_owned(),
            labels: parse_pairs(form.text("labels"), "Labels")?,
        })),
        FormKind::Network => build_network(form).map(Command::CreateNetwork),
        FormKind::Machine => {
            build_machine(form).map(|spec| Command::Machine(MachineCommand::Create(spec)))
        }
        FormKind::Quadlet => {
            let name = form.text("name").trim();
            skie_quadlet::model::validate_name(name).map_err(|error| error.to_string())?;
            Ok(Command::Quadlet(QuadletCommand::Create {
                name: name.to_owned(),
            }))
        }
        FormKind::Pod => Ok(Command::CreatePod(PodSpec {
            name: form.text("name").to_owned(),
            ports: parse_ports(form.text("ports"))?,
        })),
    }
}

fn build_run(form: &Form) -> Result<RunSpec, String> {
    let image = form.text("image");
    if image.is_empty() {
        return Err("Image is required".to_owned());
    }
    Ok(RunSpec {
        image: image.to_owned(),
        name: form.text("name").to_owned(),
        ports: parse_ports(form.text("ports"))?,
        env: parse_pairs(form.text("env"), "Environment")?,
        command: form
            .text("command")
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
        remove_on_exit: form.is_on("remove"),
        mounts: parse_mounts(form.text("volumes"))?,
        network: parse_network(form.text("network")),
        restart: parse_restart(form.text("restart"))?,
        memory_bytes: parse_memory(form.text("memory"))?,
        cpus: parse_cpus(form.text("cpus"))?,
        ..RunSpec::default()
    })
}

fn build_machine(form: &Form) -> Result<MachineSpec, String> {
    let number = |id: &str, label: &str| {
        form.text(id)
            .parse::<u64>()
            .map_err(|_error| format!("{label}: \"{}\" is not a whole number", form.text(id)))
    };
    let spec = MachineSpec {
        name: form.text("name").to_owned(),
        cpus: u32::try_from(number("cpus", "CPUs")?)
            .map_err(|_error| "CPUs: that is too many".to_owned())?,
        memory_mib: number("memory", "Memory")?,
        disk_gib: number("disk", "Disk")?,
        rootful: form.is_on("rootful"),
        start_now: form.is_on("start"),
    };
    spec.validate()?;
    Ok(spec)
}

fn build_network(form: &Form) -> Result<NetworkSpec, String> {
    let name = form.text("name");
    if name.is_empty() {
        return Err("Name is required".to_owned());
    }
    let subnet = form.text("subnet");
    if !subnet.is_empty() && !is_cidr(subnet) {
        return Err(format!(
            "Subnet \"{subnet}\" is not a CIDR like 10.89.0.0/24"
        ));
    }
    let gateway = form.text("gateway");
    if !gateway.is_empty() && subnet.is_empty() {
        return Err("A gateway needs a subnet".to_owned());
    }
    Ok(NetworkSpec {
        name: name.to_owned(),
        driver: form.text("driver").to_owned(),
        subnet: subnet.to_owned(),
        gateway: gateway.to_owned(),
        dns_enabled: form.is_on("dns"),
        internal: form.is_on("internal"),
        ipv6_enabled: form.is_on("ipv6"),
        labels: parse_pairs(form.text("labels"), "Labels")?,
    })
}

/// The comma-separated, non-empty items of `text`.
fn items(text: &str) -> impl Iterator<Item = &str> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

/// `8080:80, 9090:90` as (host, container) pairs; a lone `80` means `80:80`.
///
/// # Errors
///
/// When an item isn't a port mapping.
pub fn parse_ports(text: &str) -> Result<Vec<(u16, u16)>, String> {
    let port = |part: &str, item: &str| match part.trim().parse::<u16>() {
        Ok(number) if number > 0 => Ok(number),
        _ => Err(format!("\"{item}\" is not a port mapping like 8080:80")),
    };
    items(text)
        .map(|item| match item.split_once(':') {
            Some((host, container)) => Ok((port(host, item)?, port(container, item)?)),
            None => port(item, item).map(|both| (both, both)),
        })
        .collect()
}

/// `KEY=value, OTHER=value` as pairs; `what` names the field in error messages.
///
/// # Errors
///
/// When an item isn't `key=value`.
pub fn parse_pairs(text: &str, what: &str) -> Result<Vec<(String, String)>, String> {
    items(text)
        .map(|item| match item.split_once('=') {
            Some((key, value)) if !key.trim().is_empty() => {
                Ok((key.trim().to_owned(), value.trim().to_owned()))
            }
            _ => Err(format!("{what}: \"{item}\" is not key=value")),
        })
        .collect()
}

/// Whether `source` names a path on the host rather than a volume.
fn looks_like_path(source: &str) -> bool {
    source.starts_with(['/', '.', '~'])
        || source.contains(['/', '\\'])
        || source.as_bytes().get(1) == Some(&b':')
}

/// `/host:/ctr[:ro], name:/ctr` as mounts. Split from the right so that a Windows host path
/// such as `C:\data` keeps its colon.
///
/// # Errors
///
/// When an item isn't `source:/container/path[:ro]`.
pub fn parse_mounts(text: &str) -> Result<Vec<Mount>, String> {
    items(text)
        .map(|item| {
            let bad = || format!("Volumes: \"{item}\" is not source:/container/path[:ro]");
            let (spec, read_only) = match item.rsplit_once(':') {
                Some((rest, "ro")) => (rest, true),
                Some((rest, "rw")) => (rest, false),
                _ => (item, false),
            };
            let (source, container) = spec.rsplit_once(':').ok_or_else(bad)?;
            if source.is_empty() || !container.starts_with('/') {
                return Err(bad());
            }
            let container = container.to_owned();
            Ok(if looks_like_path(source) {
                Mount::Bind {
                    host: source.to_owned(),
                    container,
                    read_only,
                }
            } else {
                Mount::Volume {
                    name: source.to_owned(),
                    container,
                    read_only,
                }
            })
        })
        .collect()
}

/// `default`, `host`, `none` or a network name; empty means the default.
#[must_use]
pub fn parse_network(text: &str) -> NetworkMode {
    match text.to_lowercase().as_str() {
        "" | "default" => NetworkMode::Default,
        "host" => NetworkMode::Host,
        "none" => NetworkMode::None,
        _ => NetworkMode::Named(text.to_owned()),
    }
}

/// `no`, `always`, `on-failure[:N]` or `unless-stopped`; empty means `no`.
///
/// # Errors
///
/// When `text` isn't one of those policies.
pub fn parse_restart(text: &str) -> Result<RestartPolicy, String> {
    let lower = text.to_lowercase();
    match lower.as_str() {
        "" | "no" => Ok(RestartPolicy::No),
        "always" => Ok(RestartPolicy::Always),
        "unless-stopped" => Ok(RestartPolicy::UnlessStopped),
        "on-failure" => Ok(RestartPolicy::OnFailure(0)),
        other => other
            .strip_prefix("on-failure:")
            .and_then(|count| count.parse::<u32>().ok())
            .map(RestartPolicy::OnFailure)
            .ok_or_else(|| {
                format!("Restart: \"{text}\" is not no, always, on-failure[:N] or unless-stopped")
            }),
    }
}

/// A memory limit in bytes from `512` (MiB), `512m` or `2g`; empty means none.
///
/// # Errors
///
/// When `text` isn't an amount like 512, 512m or 2g.
pub fn parse_memory(text: &str) -> Result<Option<u64>, String> {
    if text.is_empty() {
        return Ok(None);
    }
    let lower = text.to_lowercase();
    let (digits, mebibytes) = lower.strip_suffix('g').map_or_else(
        || (lower.strip_suffix('m').unwrap_or(&lower), 1),
        |gibibytes| (gibibytes, 1024_u64),
    );
    digits
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|amount| *amount > 0)
        .and_then(|amount| amount.checked_mul(mebibytes)?.checked_mul(1024 * 1024))
        .map(Some)
        .ok_or_else(|| format!("Memory: \"{text}\" is not an amount like 512, 512m or 2g"))
}

/// A CPU limit as a number of cores; empty means none.
///
/// # Errors
///
/// When `text` isn't a positive number.
pub fn parse_cpus(text: &str) -> Result<Option<f64>, String> {
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<f64>()
        .ok()
        .filter(|cores| cores.is_finite() && *cores > 0.0)
        .map(Some)
        .ok_or_else(|| format!("CPUs: \"{text}\" is not a positive number like 1.5"))
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::{Mount, NetworkMode, RestartPolicy};

    use super::{
        FormKind, build, new_form, parse_cpus, parse_memory, parse_mounts, parse_network,
        parse_pairs, parse_ports, parse_restart,
    };
    use crate::engine::{Command, MachineCommand};
    use crate::form::Form;
    use crate::quadlet_worker::QuadletCommand;

    fn fill(form: &mut Form, id: &str, text: &str) {
        // Focus the field by tabbing to it, type the text, then come back to the start.
        let target = form.fields().iter().position(|field| field.id == id);
        let target = target.expect("a field with that id");
        while form.focus() != target {
            form.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        for typed in text.chars() {
            form.handle_key(KeyEvent::new(KeyCode::Char(typed), KeyModifiers::NONE));
        }
    }

    #[test]
    fn ports_accept_pairs_and_single_numbers() {
        assert_eq!(parse_ports(""), Ok(vec![]), "none");
        assert_eq!(
            parse_ports("8080:80, 9090:90"),
            Ok(vec![(8080, 80), (9090, 90)]),
            "pairs"
        );
        assert_eq!(
            parse_ports("80"),
            Ok(vec![(80, 80)]),
            "a lone port maps to itself"
        );
        assert_eq!(
            parse_ports(" 1:2 ,, "),
            Ok(vec![(1, 2)]),
            "blanks are skipped"
        );
        for bad in ["abc", "80:", ":80", "0:80", "70000:80", "1:2:3"] {
            assert!(parse_ports(bad).is_err(), "{bad} must be rejected");
        }
        assert!(
            parse_ports("8080:x").is_err_and(|message| message.contains("8080:x")),
            "the message quotes the bad item"
        );
    }

    #[test]
    fn pairs_need_a_key_and_an_equals_sign() {
        assert_eq!(
            parse_pairs("A=1, B = two", "Environment"),
            Ok(vec![
                ("A".to_owned(), "1".to_owned()),
                ("B".to_owned(), "two".to_owned())
            ]),
            "trimmed"
        );
        assert_eq!(
            parse_pairs("EMPTY=", "Environment"),
            Ok(vec![("EMPTY".to_owned(), String::new())]),
            "empty values are fine"
        );
        assert_eq!(
            parse_pairs("A=b=c", "Environment"),
            Ok(vec![("A".to_owned(), "b=c".to_owned())]),
            "only the first equals splits"
        );
        for bad in ["novalue", "=x"] {
            assert!(
                parse_pairs(bad, "Labels").is_err_and(|message| message.starts_with("Labels:")),
                "{bad}"
            );
        }
    }

    #[test]
    fn mounts_tell_bind_paths_from_named_volumes() {
        assert_eq!(
            parse_mounts("/srv/data:/data:ro, pgdata:/var/lib/pg, ./code:/app"),
            Ok(vec![
                Mount::Bind {
                    host: "/srv/data".to_owned(),
                    container: "/data".to_owned(),
                    read_only: true
                },
                Mount::Volume {
                    name: "pgdata".to_owned(),
                    container: "/var/lib/pg".to_owned(),
                    read_only: false
                },
                Mount::Bind {
                    host: "./code".to_owned(),
                    container: "/app".to_owned(),
                    read_only: false
                },
            ]),
            "binds, volumes and relative paths"
        );
        assert_eq!(
            parse_mounts(r"C:\data:/data"),
            Ok(vec![Mount::Bind {
                host: r"C:\data".to_owned(),
                container: "/data".to_owned(),
                read_only: false
            }]),
            "a Windows drive letter keeps its colon"
        );
        for bad in ["justaname", "/host:", ":/ctr", "vol:relative/path"] {
            assert!(parse_mounts(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn networks_restart_policies_and_limits_parse() {
        assert_eq!(parse_network(""), NetworkMode::Default, "empty");
        assert_eq!(parse_network("HOST"), NetworkMode::Host, "case-insensitive");
        assert_eq!(parse_network("none"), NetworkMode::None, "none");
        assert_eq!(
            parse_network("App-Net"),
            NetworkMode::Named("App-Net".to_owned()),
            "named keeps case"
        );

        assert_eq!(parse_restart(""), Ok(RestartPolicy::No), "default");
        assert_eq!(parse_restart("Always"), Ok(RestartPolicy::Always), "always");
        assert_eq!(
            parse_restart("on-failure"),
            Ok(RestartPolicy::OnFailure(0)),
            "unlimited"
        );
        assert_eq!(
            parse_restart("on-failure:3"),
            Ok(RestartPolicy::OnFailure(3)),
            "limited"
        );
        assert_eq!(
            parse_restart("unless-stopped"),
            Ok(RestartPolicy::UnlessStopped),
            "unless-stopped"
        );
        assert!(parse_restart("sometimes").is_err(), "unknown policy");
        assert!(parse_restart("on-failure:x").is_err(), "bad count");

        assert_eq!(parse_memory(""), Ok(None), "no limit");
        assert_eq!(
            parse_memory("512"),
            Ok(Some(512 * 1024 * 1024)),
            "bare number is MiB"
        );
        assert_eq!(
            parse_memory("512M"),
            Ok(Some(512 * 1024 * 1024)),
            "m suffix"
        );
        assert_eq!(
            parse_memory("2g"),
            Ok(Some(2 * 1024 * 1024 * 1024)),
            "g suffix"
        );
        for bad in ["0", "-1", "abc", "1.5g", "99999999999999999999g"] {
            assert!(parse_memory(bad).is_err(), "{bad} must be rejected");
        }

        assert_eq!(parse_cpus(""), Ok(None), "no limit");
        assert_eq!(parse_cpus("1.5"), Ok(Some(1.5)), "fractional");
        for bad in ["0", "-2", "x", "inf", "NaN"] {
            assert!(parse_cpus(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn the_run_form_needs_an_image_and_prefills_it() {
        let kind = FormKind::Run {
            image: "alpine:3.20".to_owned(),
        };
        let form = new_form(&kind);
        assert_eq!(form.text("image"), "alpine:3.20", "prefilled");

        let empty = new_form(&FormKind::Run {
            image: String::new(),
        });
        assert_eq!(
            build(
                &FormKind::Run {
                    image: String::new()
                },
                &empty
            ),
            Err("Image is required".to_owned()),
            "an image is required"
        );
    }

    #[test]
    fn a_filled_run_form_becomes_a_run_command() {
        let kind = FormKind::Run {
            image: "nginx".to_owned(),
        };
        let mut form = new_form(&kind);
        fill(&mut form, "name", "web");
        fill(&mut form, "ports", "8080:80");
        fill(&mut form, "env", "MODE=prod");
        fill(&mut form, "command", "nginx -g  daemon off;");
        fill(&mut form, "volumes", "html:/usr/share/nginx/html:ro");
        fill(&mut form, "network", "host");
        fill(&mut form, "restart", "always");
        fill(&mut form, "memory", "256");
        fill(&mut form, "cpus", "0.5");
        let Ok(Command::RunContainer(spec)) = build(&kind, &form) else {
            panic!("expected a run command");
        };
        assert_eq!(spec.image, "nginx", "image");
        assert_eq!(spec.name, "web", "name");
        assert_eq!(spec.ports, [(8080, 80)], "ports");
        assert_eq!(spec.env, [("MODE".to_owned(), "prod".to_owned())], "env");
        assert_eq!(
            spec.command,
            ["nginx", "-g", "daemon", "off;"],
            "command split on whitespace"
        );
        assert_eq!(spec.mounts.len(), 1, "one mount");
        assert_eq!(spec.network, NetworkMode::Host, "network");
        assert_eq!(spec.restart, RestartPolicy::Always, "restart");
        assert_eq!(spec.memory_bytes, Some(256 * 1024 * 1024), "memory");
        assert_eq!(spec.cpus, Some(0.5), "cpus");
        assert!(!spec.remove_on_exit, "toggle default off");
    }

    #[test]
    fn a_bad_field_is_reported_by_name_and_builds_nothing() {
        let kind = FormKind::Run {
            image: "nginx".to_owned(),
        };
        for (id, text, word) in [
            ("ports", "eighty", "eighty"),
            ("env", "oops", "Environment"),
            ("volumes", "nocolon", "Volumes"),
            ("restart", "never", "Restart"),
            ("memory", "lots", "Memory"),
            ("cpus", "fast", "CPUs"),
        ] {
            let mut form = new_form(&kind);
            fill(&mut form, id, text);
            let result = build(&kind, &form);
            assert!(
                result.as_ref().is_err_and(|message| message.contains(word)),
                "{id}: {result:?}"
            );
        }
    }

    #[test]
    fn the_volume_form_builds_a_create_command_and_tolerates_empty_fields() {
        let form = new_form(&FormKind::Volume);
        assert!(
            matches!(build(&FormKind::Volume, &form), Ok(Command::CreateVolume(spec)) if spec.name.is_empty()),
            "everything is optional"
        );
        let mut form = new_form(&FormKind::Volume);
        fill(&mut form, "name", "pgdata");
        fill(&mut form, "labels", "app=db");
        let Ok(Command::CreateVolume(spec)) = build(&FormKind::Volume, &form) else {
            panic!("expected a create command");
        };
        assert_eq!(spec.name, "pgdata", "name");
        assert_eq!(spec.labels, [("app".to_owned(), "db".to_owned())], "labels");
    }

    #[test]
    fn the_network_form_validates_name_subnet_and_gateway() {
        let kind = FormKind::Network;
        let form = new_form(&kind);
        assert_eq!(
            build(&kind, &form),
            Err("Name is required".to_owned()),
            "name required"
        );

        let mut form = new_form(&kind);
        fill(&mut form, "name", "app");
        fill(&mut form, "gateway", "10.89.0.1");
        assert_eq!(
            build(&kind, &form),
            Err("A gateway needs a subnet".to_owned()),
            "gateway alone"
        );

        let mut form = new_form(&kind);
        fill(&mut form, "name", "app");
        fill(&mut form, "subnet", "10.89.0.0");
        assert!(
            build(&kind, &form).is_err_and(|message| message.contains("CIDR")),
            "not a CIDR"
        );

        let mut form = new_form(&kind);
        fill(&mut form, "name", "app");
        fill(&mut form, "subnet", "10.89.0.0/24");
        fill(&mut form, "gateway", "10.89.0.1");
        let Ok(Command::CreateNetwork(spec)) = build(&kind, &form) else {
            panic!("expected a create command");
        };
        assert!(spec.dns_enabled, "dns defaults on");
        assert!(
            !spec.internal && !spec.ipv6_enabled,
            "other toggles default off"
        );
        assert_eq!(spec.subnet, "10.89.0.0/24", "subnet");
    }

    #[test]
    fn the_machine_form_starts_with_podmans_defaults_and_builds_a_create_command() {
        let form = new_form(&FormKind::Machine);
        assert_eq!(form.text("name"), "podman-machine-default", "default name");
        assert_eq!(form.text("cpus"), "4", "default cpus");
        assert!(form.is_on("start"), "starts by default");
        let Ok(Command::Machine(MachineCommand::Create(spec))) = build(&FormKind::Machine, &form)
        else {
            panic!("expected a create command");
        };
        assert_eq!(
            spec,
            skie_podman::machine::MachineSpec::default(),
            "same as the defaults"
        );
    }

    #[test]
    fn the_machine_form_names_what_is_wrong() {
        for (id, text, word) in [
            ("name", "-bad name", "Name"),
            ("cpus", "many", "CPUs"),
            ("cpus", "0", "CPUs"),
            ("memory", "100", "Memory"),
            ("memory", "lots", "Memory"),
            ("disk", "0", "Disk"),
            ("disk", "x", "Disk"),
        ] {
            let mut form = new_form(&FormKind::Machine);
            fill(&mut form, id, "");
            // The field starts filled in, so clear it first.
            form.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
            fill(&mut form, id, text);
            let result = build(&FormKind::Machine, &form);
            assert!(
                result.as_ref().is_err_and(|message| message.contains(word)),
                "{id}={text}: {result:?}"
            );
        }
    }

    #[test]
    fn the_quadlet_form_builds_a_create_command_and_checks_the_name() {
        let mut form = new_form(&FormKind::Quadlet);
        fill(&mut form, "name", "  web.container ");
        assert_eq!(
            build(&FormKind::Quadlet, &form),
            Ok(Command::Quadlet(QuadletCommand::Create {
                name: "web.container".to_owned()
            })),
            "the name is trimmed"
        );
        for bad in ["", "web", "web.txt", "-x.container", "a b.container"] {
            let mut form = new_form(&FormKind::Quadlet);
            fill(&mut form, "name", bad);
            assert!(
                build(&FormKind::Quadlet, &form).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn the_pod_form_parses_ports() {
        let mut form = new_form(&FormKind::Pod);
        fill(&mut form, "name", "api");
        fill(&mut form, "ports", "8080:80");
        let Ok(Command::CreatePod(spec)) = build(&FormKind::Pod, &form) else {
            panic!("expected a create command");
        };
        assert_eq!(
            (spec.name.as_str(), spec.ports.as_slice()),
            ("api", &[(8080, 80)][..]),
            "pod spec"
        );
    }
}
