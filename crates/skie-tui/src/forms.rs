//! The concrete forms (run a container, build an image, create a volume, …): their fields, and how
//! a filled-in form becomes an engine [`Command`].
//!
//! Parsing is deliberately plain: comma-separated lists, `a:b` pairs. Every parser is a pure
//! function that says which input it did not understand.

use std::path::{Path, PathBuf};

use skie_extensions::{ConfigKind, parse_setting};
use skie_kube::KubeContext;
use skie_podman::machine::{MachineResources, MachineSpec, machine_image};
use skie_podman::models::Network;
use skie_podman::proxy::ProxyMode;
use skie_podman::registry::SearchRegistry;
use skie_podman::{
    BuildSpec, Credentials, Limits, Mount, NetworkMode, NetworkSpec, PodSpec, PushOptions,
    RestartPolicy, RunSpec, Security, SshAuth, SshConnection, VolumeSpec, input, is_cidr,
};

use crate::engine::{Command, MachineCommand, RemoteAnswer};
use crate::ext_worker::ExtCommand;
use crate::form::{Field, Form};
use crate::kube_worker::{KubeCommand, KubeObject, KubeQuery};
use crate::load::Load;
use crate::local::{EditFor, Local};
use crate::ops::{ContainerOp, Hidden, Op};
use crate::quadlet_worker::QuadletCommand;
use crate::settings::Settings;
use crate::theme;
use skie_podman::expand_home;

/// Which form is open.
#[derive(Debug, Clone, PartialEq)]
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
    /// Change the DNS servers of a network.
    NetworkDns {
        /// The network as it is.
        network: Box<Network>,
    },
    /// Add or edit a saved SSH Podman engine.
    Connection { existing: Option<SshConnection> },
    /// The password or passphrase the SSH engine in use asked for.
    RemoteSecret {
        /// The engine's name.
        engine: String,
        /// What is asked for.
        label: &'static str,
    },
    /// Create a pod.
    Pod {
        /// Names of the containers to move into it.
        containers: Vec<String>,
    },
    /// Give a container another name.
    Rename {
        /// Its id.
        id: String,
        /// Its name.
        name: String,
    },
    /// Save a container as an image.
    Commit {
        /// Its id.
        id: String,
        /// Its name.
        name: String,
    },
    /// Write a container's files to an archive.
    Export {
        /// Its id.
        id: String,
        /// Its name.
        name: String,
    },
    /// Change what a container may use and when it is started again.
    Limits {
        /// Its id.
        id: String,
        /// Its name.
        name: String,
        /// What applies now.
        before: Limits,
    },
    /// Copy a file or folder from a container to this computer.
    CopyOut {
        /// Its id.
        id: String,
        /// Its name.
        name: String,
    },
    /// Copy a file or folder from this computer into a container.
    CopyIn {
        /// Its id.
        id: String,
        /// Its name.
        name: String,
    },
    /// Give an image another name.
    Tag {
        /// The image.
        source: String,
    },
    /// Push an image to a registry.
    Push {
        /// The image.
        source: String,
    },
    /// Look for images in a registry.
    Search,
    /// List the tags an image has in its registry, to pull one.
    Tags {
        /// The image to start with.
        repository: Option<String>,
    },
    /// Build an image.
    Build,
    /// Write images to an archive.
    SaveImages {
        /// The images.
        references: Vec<String>,
    },
    /// Read images from an archive.
    LoadImages,
    /// Make an image of an archive of files.
    ImportImage,
    /// Write a volume's files to an archive.
    ExportVolume {
        /// The volume.
        name: String,
    },
    /// Unpack an archive into a volume.
    ImportVolume {
        /// The volume.
        name: String,
    },
    /// Create pods from Kubernetes YAML.
    PlayKube,
    /// Create a pod in a Kubernetes cluster.
    Deploy {
        /// The pod's id.
        id: String,
        /// The pod's name.
        name: String,
    },
    /// Create a secret, or replace the value of one.
    Secret {
        /// The secret whose value to replace.
        replace: Option<String>,
    },
    /// Save the login for a registry.
    Login {
        /// The registry, if it is known already.
        registry: String,
        /// The extension's provider that keeps the login, instead of the system's keychain.
        provider: Option<String>,
    },
    /// Change what a machine may use.
    MachineResources {
        /// The machine.
        name: String,
        /// What it may use now.
        current: MachineResources,
    },
    /// Save some text to a file.
    SaveText {
        /// The suggested file name.
        name: String,
        /// The text.
        text: String,
    },
    /// Install an extension from a folder.
    InstallFolder,
    /// Install an extension from an image.
    InstallImage,
    /// Change an extension's setting.
    ExtensionSetting {
        /// The setting's name.
        key: String,
        /// What it holds.
        kind: ConfigKind,
        /// Its value now.
        text: String,
    },
    /// Change a Kubernetes context's name and default namespace, or add a changed copy.
    Context {
        /// The context.
        context: Box<KubeContext>,
        /// Add a copy and leave the context as it is.
        copy: bool,
    },
    /// Create a namespace in a cluster.
    Namespace {
        /// The cluster's context.
        context: String,
    },
    /// Apply Kubernetes YAML to a cluster.
    Apply {
        /// The cluster and namespace, and the list to show again afterwards.
        target: KubeQuery,
    },
    /// Forward a port of something in a cluster to this computer.
    Forward {
        /// The cluster's context.
        context: String,
        /// What to forward to.
        object: KubeObject,
        /// Its port, if it is known.
        remote: Option<u16>,
    },
    /// Change the settings.
    Settings {
        /// The ones shared with the desktop app.
        settings: Settings,
        /// Whether to look for a newer release at every start.
        check_updates: bool,
    },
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
                Field::toggle("interactive", "Keep a terminal open", false),
                Field::text("entrypoint", "Entrypoint", "overrides the image's"),
                Field::text("workdir", "Directory", "where the command starts"),
                Field::text("user", "User", "name or number, with or without :group"),
                Field::text("hostname", "Hostname", "optional"),
                Field::text("dns", "DNS servers", "1.1.1.1, 9.9.9.9"),
                Field::text("hosts", "Extra hosts", "db:10.0.0.5, me:host-gateway"),
                Field::text("secrets", "Secrets", "server-key, TOKEN=api-token"),
                Field::text("cap_add", "Add capabilities", "NET_ADMIN"),
                Field::text("cap_drop", "Drop capabilities", "ALL"),
                Field::toggle("read_only", "Read-only file system", false),
                Field::toggle("no_new", "No new privileges", false),
                Field::toggle("privileged", "Privileged", false),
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
                Field::text("servers", "DNS servers", "empty for the engine's own"),
                Field::toggle("internal", "Internal (no outside access)", false),
                Field::toggle("ipv6", "IPv6", false),
                Field::text("labels", "Labels", "key=value, other=value"),
            ],
        ),
        FormKind::NetworkDns { network } => Form::new(
            &format!("DNS servers of {}", network.name),
            "Apply",
            vec![
                Field::text("servers", "DNS servers", "empty for the engine's own")
                    .with_text(&network.network_dns_servers.join(", ")),
            ],
        ),
        FormKind::Connection { existing } => connection_form(existing.as_ref()),
        FormKind::RemoteSecret { engine, label } => remote_secret_form(engine, label),
        FormKind::Machine => machine_form(),
        FormKind::Quadlet => Form::new(
            "Create a quadlet",
            "Create",
            vec![Field::text(
                "name",
                "File name",
                "web.container; also .pod .volume .network .kube .image .build",
            )],
        ),
        FormKind::Pod { containers } => Form::new(
            "Create a pod",
            "Create",
            vec![
                Field::text("name", "Name", "optional; generated if empty"),
                Field::text("ports", "Ports", "8080:80, 9090:90  (host:container)"),
                Field::text("containers", "Move in containers", "web, db; optional")
                    .with_text(&containers.join(", ")),
            ],
        ),
        FormKind::Rename { .. }
        | FormKind::Commit { .. }
        | FormKind::Export { .. }
        | FormKind::Limits { .. }
        | FormKind::CopyOut { .. }
        | FormKind::CopyIn { .. } => new_container_form(kind),
        FormKind::Tag { source } => Form::new(
            &format!("Add a name to {source}"),
            "Add",
            vec![Field::text(
                "name",
                "Name",
                "registry/name:tag, ready to push",
            )],
        ),
        FormKind::Push { source } => Form::new(
            &format!("Push {source}"),
            "Push",
            vec![
                Field::text("to", "To", "registry/name:tag").with_text(source),
                Field::text("user", "User", "empty for the saved login"),
                Field::hidden("password", "Password or token", "empty for the saved login"),
                Field::toggle("insecure", "Do not check the certificate", false),
            ],
        ),
        FormKind::MachineResources { name, current } => Form::new(
            &format!("Change machine {name}"),
            "Change",
            vec![
                Field::text("cpus", "CPUs", "").with_text(&current.cpus.to_string()),
                Field::text("memory", "Memory (MiB)", "")
                    .with_text(&current.memory_mib.to_string()),
                Field::text("disk", "Disk (GiB)", "it can only grow")
                    .with_text(&current.disk_gib.to_string()),
                Field::toggle(
                    "rootful",
                    "Rootful (containers run as root)",
                    current.rootful,
                ),
            ],
        ),
        FormKind::Secret { replace } => new_secret_form(replace.as_deref()),
        FormKind::Login { registry, provider } => new_login_form(registry, provider.as_deref()),
        FormKind::Context { context, copy } => new_context_form(context, *copy),
        FormKind::Namespace { context } => Form::new(
            &format!("Create a namespace in {context}"),
            "Create",
            vec![Field::text("name", "Name", "letters, digits and -")],
        ),
        FormKind::InstallFolder | FormKind::InstallImage | FormKind::ExtensionSetting { .. } => {
            new_extension_form(kind)
        }
        FormKind::Forward { object, remote, .. } => {
            let port = remote.map(|port| port.to_string()).unwrap_or_default();
            Form::new(
                &format!("Forward a port of {}", object.name),
                "Forward",
                vec![
                    Field::text("remote", "Its port", "the one it listens on, such as 80")
                        .with_text(&port),
                    Field::text("local", "Port on this computer", "empty for a fitting one"),
                ],
            )
        }
        FormKind::Settings {
            settings,
            check_updates,
        } => new_settings_form(settings, *check_updates),
        FormKind::Search
        | FormKind::Tags { .. }
        | FormKind::Build
        | FormKind::SaveImages { .. }
        | FormKind::LoadImages
        | FormKind::ImportImage
        | FormKind::ExportVolume { .. }
        | FormKind::ImportVolume { .. }
        | FormKind::PlayKube
        | FormKind::Deploy { .. }
        | FormKind::Apply { .. }
        | FormKind::SaveText { .. } => new_file_form(kind),
    }
}

/// The forms that are about one container.
fn new_container_form(kind: &FormKind) -> Form {
    match kind {
        FormKind::Rename { name, .. } => Form::new(
            &format!("Rename {name}"),
            "Rename",
            vec![Field::text("name", "New name", "").with_text(name)],
        ),
        FormKind::Commit { name, .. } => Form::new(
            &format!("Save {name} as an image"),
            "Save",
            vec![Field::text("image", "Image name", "localhost/name:tag")],
        ),
        FormKind::Export { name, .. } => Form::new(
            &format!("Export the files of {name}"),
            "Export",
            vec![Field::path("path", "Archive", "").with_text(&format!("~/{name}.tar"))],
        ),
        FormKind::Limits { name, before, .. } => Form::new(
            &format!("Limits of {name}"),
            "Apply",
            vec![
                Field::text("memory", "Memory", "no limit; e.g. 512m or 2g")
                    .with_text(&before.memory_text()),
                Field::text("cpus", "CPUs", "no limit; e.g. 1.5").with_text(&before.cpus_text()),
                Field::text(
                    "restart",
                    "Restart",
                    "no, always, on-failure[:N], unless-stopped",
                )
                .with_text(&restart_text(before.restart)),
            ],
        ),
        FormKind::CopyOut { name, .. } => Form::new(
            &format!("Copy files from {name}"),
            "Copy",
            vec![
                Field::text("from", "From the container", "a file or folder: /etc/nginx"),
                Field::path("to", "To the folder", "").with_text("~"),
            ],
        ),
        FormKind::CopyIn { name, .. } => Form::new(
            &format!("Copy files into {name}"),
            "Copy",
            vec![
                Field::path("from", "File or folder", "on this computer"),
                Field::text("to", "To the folder", "one in the container: /srv"),
                Field::toggle("replace", "Replace what is there", false),
            ],
        ),
        _ => Form::new("", "", Vec::new()),
    }
}

/// The forms that are about extensions.
fn new_extension_form(kind: &FormKind) -> Form {
    match kind {
        FormKind::InstallFolder => Form::new(
            "Install an extension",
            "Install",
            vec![Field::path("folder", "Folder", "with its package.json")],
        ),
        FormKind::InstallImage => Form::new(
            "Install an extension from an image",
            "Install",
            vec![Field::text(
                "image",
                "Image",
                "ghcr.io/someone/extension:latest",
            )],
        ),
        FormKind::ExtensionSetting { key, kind, text } => Form::new(
            &format!("Change {key}"),
            "Save",
            vec![
                Field::text(
                    "value",
                    "Value",
                    match kind {
                        ConfigKind::Integer => "a whole number; empty for the default",
                        ConfigKind::Number => "a number; empty for the default",
                        _ => "empty for the default",
                    },
                )
                .with_text(text),
            ],
        ),
        _ => Form::new("", "", Vec::new()),
    }
}

/// The forms that are about files and archives.
fn new_file_form(kind: &FormKind) -> Form {
    match kind {
        FormKind::Search => Form::new(
            "Look for images in a registry",
            "Search",
            vec![
                Field::text("query", "Look for", "nginx"),
                Field::choice("registry", "In", REGISTRIES),
            ],
        ),
        FormKind::Tags { repository } => Form::new(
            "Choose a tag to pull",
            "List tags",
            vec![
                Field::text("image", "Image", "nginx or registry.k8s.io/pause")
                    .with_text(repository.as_deref().unwrap_or_default()),
            ],
        ),
        FormKind::Build => Form::new(
            "Build an image",
            "Build",
            vec![
                Field::path("context", "Folder", "with everything the build needs"),
                Field::path("file", "Containerfile", "empty to look for it there"),
                Field::text("tag", "Image name", "localhost/name:tag"),
                Field::text("args", "Build arguments", "KEY=value, OTHER=value"),
                Field::text("target", "Stage", "empty for the last one"),
                Field::text("platform", "Platforms", "linux/amd64, linux/arm64"),
                Field::toggle("no_cache", "Build every step again", false),
            ],
        ),
        FormKind::SaveImages { references } => {
            let name = match references.as_slice() {
                [one] => one
                    .rsplit('/')
                    .next()
                    .unwrap_or(one)
                    .chars()
                    .map(|letter| if letter == ':' { '-' } else { letter })
                    .collect(),
                _ => "images".to_owned(),
            };
            Form::new(
                &format!(
                    "Save {} to an archive",
                    crate::fmt::count(references.len(), "image")
                ),
                "Save",
                vec![Field::path("path", "Archive", "").with_text(&format!("~/{name}.tar"))],
            )
        }
        FormKind::LoadImages => Form::new(
            "Load images from an archive",
            "Load",
            vec![Field::path("path", "Archive", "made by podman save")],
        ),
        FormKind::ImportImage => Form::new(
            "Make an image of an archive of files",
            "Import",
            vec![
                Field::path("path", "Archive", "a .tar with a file system"),
                Field::text("name", "Image name", "localhost/name:tag"),
            ],
        ),
        FormKind::ExportVolume { name } => Form::new(
            &format!("Export the files of volume {name}"),
            "Export",
            vec![Field::path("path", "Archive", "").with_text(&format!("~/{name}.tar"))],
        ),
        FormKind::ImportVolume { name } => Form::new(
            &format!("Unpack an archive into volume {name}"),
            "Import",
            vec![Field::path("path", "Archive", "a .tar of files")],
        ),
        FormKind::PlayKube => Form::new(
            "Create pods from Kubernetes YAML",
            "Create",
            vec![
                Field::path("path", "File", "empty to write it in your editor"),
                Field::toggle("start", "Start them", true),
            ],
        ),
        FormKind::Deploy { name, .. } => Form::new(
            &format!("Create pod {name} in Kubernetes"),
            "Create",
            vec![
                Field::text("context", "Context", "as on the Kubernetes page"),
                Field::text("namespace", "Namespace", "").with_text("default"),
                Field::toggle("service", "With a Service for its ports", true),
                Field::toggle("dry_run", "Only check it", false),
            ],
        ),
        FormKind::Apply { target } => Form::new(
            &format!("Apply Kubernetes YAML to {}", target.context),
            "Apply",
            vec![
                Field::path("path", "File", "empty to write it in your editor"),
                Field::text("namespace", "Namespace", "")
                    .with_text(target.namespace.as_deref().unwrap_or("default")),
                Field::toggle("dry_run", "Only check it", false),
            ],
        ),
        FormKind::SaveText { name, .. } => Form::new(
            "Save to a file",
            "Save",
            vec![Field::path("path", "File", "").with_text(&format!("~/{name}"))],
        ),
        _ => Form::new("", "", Vec::new()),
    }
}

fn new_context_form(context: &KubeContext, copy: bool) -> Form {
    let old = &context.name;
    let (title, submit, name) = if copy {
        (format!("Copy {old}"), "Copy", format!("{old}-copy"))
    } else {
        (format!("Change {old}"), "Save", old.clone())
    };
    Form::new(
        &title,
        submit,
        vec![
            Field::text("name", "Name", "").with_text(&name),
            Field::text("namespace", "Default namespace", "empty for none")
                .with_text(context.namespace.as_deref().unwrap_or_default()),
        ],
    )
}

fn new_login_form(registry: &str, provider: Option<&str>) -> Form {
    let (title, keeper) = provider.map_or_else(
        || ("Save a registry login".to_owned(), "kept in the keychain"),
        |provider| {
            (
                format!("Log in to a registry with {provider}"),
                "given to the extension",
            )
        },
    );
    Form::new(
        &title,
        "Save",
        vec![
            Field::text("registry", "Registry", "docker.io, quay.io, ghcr.io …")
                .with_text(registry),
            Field::text("user", "User", ""),
            Field::hidden("password", "Password or token", keeper),
        ],
    )
}

/// Where images can be looked for.
const REGISTRIES: &[&str] = &["Docker Hub", "Quay"];

fn new_secret_form(replace: Option<&str>) -> Form {
    let mut fields = Vec::new();
    if replace.is_none() {
        fields.push(Field::text("name", "Name", "letters, digits, _ . -"));
    }
    fields.push(Field::hidden("value", "Value", "type or paste it"));
    fields.push(Field::path(
        "path",
        "Or from a file",
        "for keys and certificates",
    ));
    replace
        .map_or_else(
            || Form::new("Create a secret", "Create", Vec::new()),
            |name| {
                Form::new(
                    &format!("Give secret {name} a new value"),
                    "Replace",
                    Vec::new(),
                )
            },
        )
        .with_fields(fields)
}

fn new_settings_form(settings: &Settings, check_updates: bool) -> Form {
    Form::new(
        "Settings",
        "Save",
        vec![
            Field::path("podman", "Podman program", "empty to look for it")
                .with_text(&settings.podman_path),
            Field::path("socket", "Engine socket", "empty to look for it")
                .with_text(&settings.socket_path),
            Field::choice("proxy", "Proxy", PROXY_LABELS).with_text(settings.proxy_mode().label()),
            Field::text("http", "Manual HTTP proxy", "http://proxy:3128")
                .with_text(&settings.http_proxy),
            Field::text("https", "Manual HTTPS proxy", "http://proxy:3128")
                .with_text(&settings.https_proxy),
            Field::text("no_proxy", "Hosts without it", "localhost,.example.com")
                .with_text(&settings.no_proxy),
            Field::choice("appearance", "Appearance", APPEARANCE_LABELS).with_text(
                theme::APPEARANCES
                    .iter()
                    .find(|(_, value)| *value == settings.appearance)
                    .map_or("System", |(label, _)| *label),
            ),
            Field::choice("startup", "First page", STARTUP_PAGES).with_text(
                STARTUP_PAGES
                    .iter()
                    .find(|page| page.to_lowercase() == settings.startup_page)
                    .or_else(|| STARTUP_PAGES.first())
                    .copied()
                    .unwrap_or_default(),
            ),
            Field::toggle(
                "updates",
                "Look for a newer skie-tui at every start",
                check_updates,
            ),
        ],
    )
}

/// The labels of [`ProxyMode`].
const PROXY_LABELS: &[&str] = &[
    ProxyMode::System.label(),
    ProxyMode::Manual.label(),
    ProxyMode::Off.label(),
];

/// The labels of [`theme::APPEARANCES`].
const APPEARANCE_LABELS: &[&str] = &["System", "Light", "Dark", "Pastel neon"];

/// The pages to start on; the first stands for no choice.
const STARTUP_PAGES: &[&str] = &[
    "Not set",
    "Dashboard",
    "Containers",
    "Pods",
    "Images",
    "Volumes",
    "Networks",
    "Kubernetes",
    "Machines",
    "Quadlets",
    "Compose",
    "Secrets",
    "Registries",
    "Connections",
    "Tasks",
];

fn connection_form(existing: Option<&SshConnection>) -> Form {
    let current = existing.cloned().unwrap_or_else(|| SshConnection {
        name: String::new(),
        host: String::new(),
        user: "podman".to_owned(),
        port: 22,
        auth: SshAuth::Key,
        identity_file: None,
        read_only: true,
    });
    Form::new(
        if existing.is_some() {
            "Edit SSH engine"
        } else {
            "Add SSH engine"
        },
        "Save",
        vec![
            Field::text("name", "Name", "production").with_text(&current.name),
            Field::text("host", "Host", "server.example.com").with_text(&current.host),
            Field::text("user", "User", "podman").with_text(&current.user),
            Field::text("port", "Port", "22").with_text(&current.port.to_string()),
            Field::choice("auth", "Log in with", LOGINS).with_text(match current.auth {
                SshAuth::Key => KEY_LOGIN,
                SshAuth::Password => PASSWORD_LOGIN,
            }),
            Field::path(
                "identity",
                "Key file",
                "~/.ssh/id_ed25519 (empty for the SSH agent and default keys)",
            )
            .with_text(
                &current
                    .identity_file
                    .as_ref()
                    .map_or_else(String::new, |path| path.display().to_string()),
            ),
            Field::toggle(
                "changes",
                "Allow changes (start, stop, create, remove, shells)",
                !current.read_only,
            ),
        ],
    )
}

fn remote_secret_form(engine: &str, label: &'static str) -> Form {
    Form::new(
        &format!("Connect to {engine}"),
        "Connect",
        vec![
            Field::hidden("secret", label, ""),
            Field::toggle("remember", "Remember it in the system keychain", false),
        ],
    )
}

const KEY_LOGIN: &str = "Key";
/// The password itself is asked for when connecting.
const PASSWORD_LOGIN: &str = "Password";
const LOGINS: &[&str] = &[KEY_LOGIN, PASSWORD_LOGIN];

/// Turn a filled-in form into the command that carries it out, or say what is wrong with it.
///
/// # Errors
///
/// What is wrong with the form, ready to show the user.
pub fn build(kind: &FormKind, form: &Form) -> Result<Command, String> {
    match kind {
        FormKind::Run { .. } => build_run(form).map(|spec| Command::Op(Op::Run(Box::new(spec)))),
        FormKind::Volume => Ok(Command::CreateVolume(VolumeSpec {
            name: form.text("name").to_owned(),
            driver: form.text("driver").to_owned(),
            labels: parse_pairs(form.text("labels"), "Labels")?,
        })),
        FormKind::Network => build_network(form).map(Command::CreateNetwork),
        FormKind::NetworkDns { network } => Ok(Command::Op(Op::NetworkDns {
            network: network.clone(),
            servers: input::parse_dns(form.text("servers"))?,
        })),
        FormKind::Connection { existing } => build_connection(existing.as_ref(), form),
        FormKind::RemoteSecret { label, .. } => {
            // As typed: a password may start or end with a space.
            let secret = form.raw("secret").to_owned();
            if secret.is_empty() {
                return Err(format!("{label} is required"));
            }
            Ok(Command::AnswerRemote(RemoteAnswer::Secret {
                secret: Hidden(secret),
                remember: form.is_on("remember"),
            }))
        }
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
        FormKind::Pod { .. } => Ok(Command::Op(Op::CreatePod {
            spec: PodSpec {
                name: form.text("name").to_owned(),
                ports: parse_ports(form.text("ports"))?,
            },
            containers: input::parse_names(form.text("containers")),
        })),
        FormKind::Rename { .. }
        | FormKind::Commit { .. }
        | FormKind::Export { .. }
        | FormKind::Limits { .. }
        | FormKind::CopyOut { .. }
        | FormKind::CopyIn { .. } => build_container_form(kind, form),
        FormKind::Tag { source } => Ok(Command::Op(Op::Tag {
            source: source.clone(),
            name: required(form, "name", "A name")?,
        })),
        FormKind::Push { source } => build_push(source, form),
        FormKind::MachineResources { name, current } => {
            let resources = MachineResources {
                cpus: whole_number(form, "cpus", "CPUs")?,
                memory_mib: whole_number(form, "memory", "Memory")?,
                disk_gib: whole_number(form, "disk", "Disk")?,
                rootful: form.is_on("rootful"),
            };
            resources.validate()?;
            if resources.disk_gib < current.disk_gib {
                return Err(format!(
                    "Disk: it cannot shrink below {} GiB",
                    current.disk_gib
                ));
            }
            Ok(Command::Machine(MachineCommand::Resources {
                name: name.clone(),
                resources,
            }))
        }
        FormKind::Secret { replace } => build_secret(replace.as_deref(), form),
        FormKind::Login { provider, .. } => {
            let registry = required(form, "registry", "A registry")?;
            let username = required(form, "user", "A user")?;
            let password = Hidden(required(form, "password", "A password or token")?);
            Ok(match provider.clone() {
                Some(provider) => Command::Extension(ExtCommand::LogIn {
                    provider,
                    registry,
                    username,
                    password,
                }),
                None => Command::Op(Op::Login {
                    registry,
                    username,
                    password,
                }),
            })
        }
        FormKind::Context { context, copy } => {
            let name = required(form, "name", "A name")?;
            Ok(Command::Kube(KubeCommand::EditContext {
                context: context.clone(),
                name,
                namespace: form.text("namespace").to_owned(),
                copy: *copy,
            }))
        }
        FormKind::Namespace { context } => Ok(Command::Kube(KubeCommand::CreateNamespace {
            context: context.clone(),
            name: required(form, "name", "A name")?,
        })),
        FormKind::InstallFolder => {
            let folder = expand_home(&required(form, "folder", "A folder")?);
            if !folder.is_dir() {
                return Err(format!("{} is not a folder", folder.display()));
            }
            Ok(Command::Extension(ExtCommand::InstallFolder(folder)))
        }
        FormKind::InstallImage => Ok(Command::Extension(ExtCommand::InstallImage(required(
            form, "image", "An image",
        )?))),
        FormKind::ExtensionSetting { key, kind, .. } => {
            Ok(Command::Extension(ExtCommand::SetConfig {
                key: key.clone(),
                value: parse_setting(*kind, form.text("value"))?,
            }))
        }
        FormKind::Forward {
            context, object, ..
        } => Ok(Command::Kube(KubeCommand::Forward {
            context: context.clone(),
            object: object.clone(),
            remote: whole_number(form, "remote", "Its port")?,
            local: if form.text("local").is_empty() {
                None
            } else {
                Some(whole_number(form, "local", "Port on this computer")?)
            },
        })),
        FormKind::Settings { settings, .. } => {
            let page = form.text("startup").to_lowercase();
            Ok(Command::Local(Local::SaveSettings {
                settings: Box::new(Settings {
                    podman_path: form.text("podman").to_owned(),
                    socket_path: form.text("socket").to_owned(),
                    proxy_mode: ProxyMode::ALL
                        .into_iter()
                        .find(|mode| mode.label() == form.text("proxy"))
                        .unwrap_or_default()
                        .slug()
                        .to_owned(),
                    http_proxy: form.text("http").to_owned(),
                    https_proxy: form.text("https").to_owned(),
                    no_proxy: form.text("no_proxy").to_owned(),
                    startup_page: if page == "not set" {
                        String::new()
                    } else {
                        page
                    },
                    appearance: theme::APPEARANCES
                        .iter()
                        .find(|(label, _)| *label == form.text("appearance"))
                        .map(|(_, value)| (*value).to_owned())
                        // Left as it was: following the system is also what no choice means.
                        .filter(|value| value != "system" || !settings.appearance.is_empty())
                        .unwrap_or_default(),
                }),
                check_updates: form.is_on("updates"),
            }))
        }
        FormKind::Search
        | FormKind::Tags { .. }
        | FormKind::Build
        | FormKind::SaveImages { .. }
        | FormKind::LoadImages
        | FormKind::ImportImage
        | FormKind::ExportVolume { .. }
        | FormKind::ImportVolume { .. }
        | FormKind::PlayKube
        | FormKind::Deploy { .. }
        | FormKind::Apply { .. }
        | FormKind::SaveText { .. } => build_file_form(kind, form),
    }
}

fn build_container_form(kind: &FormKind, form: &Form) -> Result<Command, String> {
    match kind {
        FormKind::Rename { id, name } => Ok(container_op(
            id,
            name,
            ContainerOp::Rename(required(form, "name", "A name")?),
        )),
        FormKind::Commit { id, name } => {
            let image = required(form, "image", "An image name")?;
            Ok(container_op(id, name, ContainerOp::Commit(image)))
        }
        FormKind::Export { id, name } => Ok(container_op(
            id,
            name,
            ContainerOp::Export(file(form, "path")?),
        )),
        FormKind::Limits { id, name, before } => {
            let mut after = *before;
            // What is shown is rounded, so an untouched field keeps the exact limit.
            if form.text("memory") != before.memory_text() {
                after.memory = parse_memory(form.text("memory"))?;
            }
            if form.text("cpus") != before.cpus_text() {
                after.cpus = parse_cpus(form.text("cpus"))?;
            }
            after.restart = parse_restart(form.text("restart"))?;
            after.check()?;
            Ok(container_op(
                id,
                name,
                ContainerOp::Limits {
                    before: *before,
                    after,
                },
            ))
        }
        FormKind::CopyOut { id, name } => {
            let folder = expand_home(&required(form, "to", "A folder")?);
            let path = required(form, "from", "A file or folder")?;
            Ok(container_op(
                id,
                name,
                ContainerOp::CopyOut { path, folder },
            ))
        }
        FormKind::CopyIn { id, name } => {
            let local = expand_home(&required(form, "from", "A file or folder")?);
            if !local.exists() {
                return Err(format!("{} does not exist", local.display()));
            }
            Ok(container_op(
                id,
                name,
                ContainerOp::CopyIn {
                    local,
                    folder: required(form, "to", "A folder in the container")?,
                    replace: form.is_on("replace"),
                },
            ))
        }
        _ => Err("This form cannot be sent".to_owned()),
    }
}

fn build_file_form(kind: &FormKind, form: &Form) -> Result<Command, String> {
    match kind {
        FormKind::Search => Ok(Command::Load(Load::Search {
            registry: if form.text("registry") == "Quay" {
                SearchRegistry::Quay
            } else {
                SearchRegistry::DockerHub
            },
            query: required(form, "query", "Something to look for")?,
        })),
        FormKind::Tags { .. } => Ok(Command::Load(Load::Tags {
            reference: required(form, "image", "An image")?,
        })),
        FormKind::Build => build_image(form),
        FormKind::SaveImages { references } => Ok(Command::Op(Op::SaveImages {
            references: references.clone(),
            dest: file(form, "path")?,
        })),
        FormKind::LoadImages => Ok(Command::Op(Op::LoadImages {
            archive: existing_file(form, "path")?,
        })),
        FormKind::ImportImage => Ok(Command::Op(Op::ImportImage {
            archive: existing_file(form, "path")?,
            name: required(form, "name", "An image name")?,
        })),
        FormKind::ExportVolume { name } => Ok(Command::Op(Op::ExportVolume {
            name: name.clone(),
            dest: file(form, "path")?,
        })),
        FormKind::ImportVolume { name } => Ok(Command::Op(Op::ImportVolume {
            name: name.clone(),
            archive: existing_file(form, "path")?,
        })),
        FormKind::PlayKube => {
            let start = form.is_on("start");
            if form.text("path").is_empty() {
                return Ok(Command::Local(Local::Edit(EditFor::PlayKube { start })));
            }
            Ok(Command::Op(Op::PlayKube {
                yaml: read_text(form, "path")?,
                start,
            }))
        }
        FormKind::Deploy { id, name } => Ok(Command::Op(Op::Deploy {
            id: id.clone(),
            name: name.clone(),
            context: required(form, "context", "A context")?,
            namespace: required(form, "namespace", "A namespace")?,
            service: form.is_on("service"),
            dry_run: form.is_on("dry_run"),
        })),
        FormKind::Apply { target } => {
            let target = KubeQuery {
                namespace: Some(required(form, "namespace", "A namespace")?),
                ..target.clone()
            };
            let dry_run = form.is_on("dry_run");
            if form.text("path").is_empty() {
                return Ok(Command::Local(Local::Edit(EditFor::Apply {
                    target,
                    dry_run,
                })));
            }
            Ok(Command::Kube(KubeCommand::Apply {
                target,
                yaml: read_text(form, "path")?,
                dry_run,
            }))
        }
        FormKind::SaveText { text, .. } => Ok(Command::Local(Local::SaveText {
            path: file(form, "path")?,
            text: text.clone(),
        })),
        _ => Err("This form cannot be sent".to_owned()),
    }
}

/// What to ask before doing what a form says, if it would change something it cannot undo.
#[must_use]
pub fn question(command: &Command) -> Option<String> {
    let written: Option<&Path> = match command {
        Command::Op(
            Op::SaveImages { dest, .. }
            | Op::ExportVolume { dest, .. }
            | Op::Container {
                op: ContainerOp::Export(dest),
                ..
            },
        ) => Some(dest),
        Command::Local(Local::SaveText { path, .. }) => Some(path),
        Command::Op(Op::ImportVolume { name, archive }) => {
            return Some(format!(
                "Unpack {} into {name}? Files with the same names are replaced.",
                archive.display()
            ));
        }
        Command::Op(Op::Deploy {
            name,
            context,
            namespace,
            dry_run: false,
            ..
        }) => {
            return Some(format!(
                "Create {name} in {context}, namespace {namespace}?"
            ));
        }
        Command::Kube(KubeCommand::Apply {
            target,
            dry_run: false,
            ..
        }) => {
            return Some(format!(
                "Apply the YAML to {}, namespace {}?",
                target.context,
                target.namespace.as_deref().unwrap_or_default()
            ));
        }
        _ => None,
    };
    written
        .filter(|path| path.exists())
        .map(|path| format!("{} exists. Replace it?", path.display()))
}

fn container_op(id: &str, name: &str, op: ContainerOp) -> Command {
    Command::Op(Op::Container {
        op,
        id: id.to_owned(),
        name: name.to_owned(),
    })
}

fn required(form: &Form, id: &str, what: &str) -> Result<String, String> {
    let text = form.text(id);
    if text.is_empty() {
        Err(format!("{what} is needed"))
    } else {
        Ok(text.to_owned())
    }
}

/// The file a field names, whether it exists or not.
fn file(form: &Form, id: &str) -> Result<PathBuf, String> {
    let path = expand_home(&required(form, id, "A file")?);
    if path.is_dir() {
        return Err(format!("{} is a folder", path.display()));
    }
    Ok(path)
}

fn existing_file(form: &Form, id: &str) -> Result<PathBuf, String> {
    let path = file(form, id)?;
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("{} does not exist", path.display()))
    }
}

fn read_text(form: &Form, id: &str) -> Result<String, String> {
    let path = existing_file(form, id)?;
    std::fs::read_to_string(&path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))
}

fn whole_number<T: std::str::FromStr>(form: &Form, id: &str, label: &str) -> Result<T, String> {
    required(form, id, label)?
        .parse()
        .map_err(|_error| format!("{label}: \"{}\" does not fit", form.text(id)))
}

fn build_push(source: &str, form: &Form) -> Result<Command, String> {
    let credentials = match (form.text("user"), form.text("password")) {
        ("", "") => None,
        ("", _) => return Err("A user is needed with the password".to_owned()),
        (_, "") => return Err("A password or token is needed with the user".to_owned()),
        (username, password) => Some(Credentials {
            username: username.to_owned(),
            password: password.to_owned(),
        }),
    };
    Ok(Command::Op(Op::Push {
        source: source.to_owned(),
        options: PushOptions {
            destination: required(form, "to", "A destination")?,
            skip_tls_verify: form.is_on("insecure"),
            credentials,
        },
    }))
}

fn build_secret(replace: Option<&str>, form: &Form) -> Result<Command, String> {
    let name = match replace {
        Some(name) => name.to_owned(),
        None => required(form, "name", "A name")?,
    };
    let value = match (form.raw("value"), form.text("path")) {
        ("", "") => return Err("A value or a file is needed".to_owned()),
        ("", _) => read_text(form, "path")?,
        (typed, "") => typed.to_owned(),
        (_, _) => return Err("Give a value or a file, not both".to_owned()),
    };
    Ok(Command::Op(Op::CreateSecret {
        name,
        value: Hidden(value),
        replace: replace.is_some(),
    }))
}

fn build_image(form: &Form) -> Result<Command, String> {
    let context = expand_home(&required(form, "context", "A folder")?);
    if !context.is_dir() {
        return Err(format!("{} is not a folder", context.display()));
    }
    let optional = |id: &str| Some(form.text(id).to_owned()).filter(|text| !text.is_empty());
    let spec = BuildSpec {
        context,
        containerfile: optional("file").map(|path| expand_home(&path)),
        tags: input::parse_names(form.text("tag")),
        build_args: parse_pairs(form.text("args"), "Build arguments")?,
        target: optional("target"),
        platform: optional("platform"),
        no_cache: form.is_on("no_cache"),
    };
    spec.resolve_containerfile()
        .map_err(|error| error.to_string())?;
    Ok(Command::Op(Op::Build(Box::new(spec))))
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
        command: input::split_command(form.text("command"))?,
        remove_on_exit: form.is_on("remove"),
        mounts: parse_mounts(form.text("volumes"))?,
        network: parse_network(form.text("network")),
        restart: parse_restart(form.text("restart"))?,
        memory_bytes: parse_memory(form.text("memory"))?,
        cpus: parse_cpus(form.text("cpus"))?,
        interactive: form.is_on("interactive"),
        entrypoint: input::split_command(form.text("entrypoint"))?,
        workdir: form.text("workdir").to_owned(),
        user: form.text("user").to_owned(),
        hostname: form.text("hostname").to_owned(),
        dns: input::parse_dns(form.text("dns"))?,
        hosts: input::parse_hosts(form.text("hosts"))?,
        secrets: input::parse_secrets(form.text("secrets"))?,
        security: Security {
            privileged: form.is_on("privileged"),
            read_only_root: form.is_on("read_only"),
            no_new_privileges: form.is_on("no_new"),
            cap_add: input::parse_capabilities(form.text("cap_add"))?,
            cap_drop: input::parse_capabilities(form.text("cap_drop"))?,
        },
    })
}

fn machine_form() -> Form {
    let defaults = MachineSpec::default();
    Form::new(
        "Create a Podman machine",
        "Create",
        vec![
            Field::text("name", "Name", "letters, digits, _ . -").with_text(&defaults.name),
            Field::text("cpus", "CPUs", "").with_text(&defaults.cpus.to_string()),
            Field::text("memory", "Memory (MiB)", "").with_text(&defaults.memory_mib.to_string()),
            Field::text("disk", "Disk (GiB)", "").with_text(&defaults.disk_gib.to_string()),
            Field::toggle(
                "rootful",
                "Rootful (containers run as root)",
                defaults.rootful,
            ),
            Field::toggle("start", "Start it once created", defaults.start_now),
            Field::path(
                "image",
                "Image",
                "file, URL or quay.io/…; empty for Podman's own",
            ),
        ]
        .into_iter()
        .chain(cfg!(windows).then(|| {
            Field::toggle(
                "user_mode",
                "User-mode networking (helps with some VPNs)",
                defaults.user_mode_networking,
            )
        }))
        .collect(),
    )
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
        image: machine_image(form.text("image"))?,
        user_mode_networking: form.is_on("user_mode"),
    };
    spec.validate()?;
    Ok(spec)
}

fn build_connection(existing: Option<&SshConnection>, form: &Form) -> Result<Command, String> {
    let connection = SshConnection {
        name: required(form, "name", "A name")?,
        host: required(form, "host", "A host")?,
        user: required(form, "user", "A user")?,
        port: form
            .text("port")
            .parse::<u16>()
            .map_err(|_error| "Port must be a number from 1 to 65535".to_owned())?,
        auth: if form.text("auth") == PASSWORD_LOGIN {
            SshAuth::Password
        } else {
            SshAuth::Key
        },
        identity_file: Some(form.text("identity"))
            .filter(|path| !path.is_empty())
            .map(expand_home),
        read_only: !form.is_on("changes"),
    };
    connection.validate().map_err(|error| error.to_string())?;
    Ok(Command::SaveConnection {
        connection,
        previous: existing.map(|connection| connection.name.clone()),
    })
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
    let dns_servers = input::parse_dns(form.text("servers"))?;
    if !dns_servers.is_empty() && !form.is_on("dns") {
        return Err("DNS servers need DNS between containers".to_owned());
    }
    Ok(NetworkSpec {
        name: name.to_owned(),
        driver: form.text("driver").to_owned(),
        subnet: subnet.to_owned(),
        gateway: gateway.to_owned(),
        dns_enabled: form.is_on("dns"),
        dns_servers,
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
                    host: expand_home(source).display().to_string(),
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

/// A policy as [`parse_restart`] reads it.
fn restart_text(policy: RestartPolicy) -> String {
    match policy {
        RestartPolicy::OnFailure(tries) if tries > 0 => format!("{}:{tries}", policy.name()),
        _ => policy.name().to_owned(),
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
    use skie_podman::{Limits, Mount, NetworkMode, RestartPolicy};

    use skie_podman::{SshAuth, SshConnection};

    use super::{
        FormKind, build, new_form, parse_cpus, parse_memory, parse_mounts, parse_network,
        parse_pairs, parse_ports, parse_restart,
    };
    use crate::engine::{Command, MachineCommand};
    use crate::form::Form;
    use crate::forms::question;
    use crate::kube_worker::{KubeCommand, KubeQuery};
    use crate::local::{EditFor, Local};
    use crate::ops::{ContainerOp, Op};
    use crate::quadlet_worker::QuadletCommand;
    use skie_podman::machine::MachineResources;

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
        fill(&mut form, "command", "nginx -g  'daemon off;'");
        fill(&mut form, "volumes", "html:/usr/share/nginx/html:ro");
        fill(&mut form, "network", "host");
        fill(&mut form, "restart", "always");
        fill(&mut form, "memory", "256");
        fill(&mut form, "cpus", "0.5");
        let Ok(Command::Op(Op::Run(spec))) = build(&kind, &form) else {
            panic!("expected a run command");
        };
        assert_eq!(spec.image, "nginx", "image");
        assert_eq!(spec.name, "web", "name");
        assert_eq!(spec.ports, [(8080, 80)], "ports");
        assert_eq!(spec.env, [("MODE".to_owned(), "prod".to_owned())], "env");
        assert_eq!(
            spec.command,
            ["nginx", "-g", "daemon off;"],
            "split like a shell does"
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
    fn a_network_s_dns_servers_are_changed_from_what_they_are() {
        let network = skie_podman::models::Network {
            name: "app".to_owned(),
            dns_enabled: true,
            network_dns_servers: vec!["1.1.1.1".to_owned(), "9.9.9.9".to_owned()],
            ..Default::default()
        };
        let kind = FormKind::NetworkDns {
            network: Box::new(network),
        };
        let mut form = new_form(&kind);
        assert_eq!(form.text("servers"), "1.1.1.1, 9.9.9.9");
        let clear = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        form.handle_key(clear);
        fill(&mut form, "servers", "dns.example");
        assert!(build(&kind, &form).is_err(), "a name is not an address");
        form.handle_key(clear);
        assert!(matches!(
            build(&kind, &form),
            Ok(Command::Op(Op::NetworkDns { servers, .. })) if servers.is_empty()
        ));

        let mut form = new_form(&FormKind::Network);
        fill(&mut form, "name", "app");
        fill(&mut form, "servers", "9.9.9.9");
        let Ok(Command::CreateNetwork(spec)) = build(&FormKind::Network, &form) else {
            panic!("expected a create command");
        };
        assert_eq!(spec.dns_servers.len(), 1);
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
    fn the_connection_form_validates_and_saves_only_ssh_settings() {
        let kind = FormKind::Connection { existing: None };
        let mut form = new_form(&kind);
        fill(&mut form, "name", "build");
        fill(&mut form, "host", "builder.example.test");
        fill(&mut form, "user", "podman");
        fill(&mut form, "port", "");
        form.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        fill(&mut form, "port", "2222");
        fill(&mut form, "identity", "/keys/id_ed25519");
        let Ok(Command::SaveConnection {
            connection,
            previous,
        }) = build(&kind, &form)
        else {
            panic!("expected a save-connection command");
        };
        assert_eq!(connection.name, "build");
        assert_eq!(connection.port, 2222);
        assert_eq!(
            connection.identity_file,
            Some(std::path::PathBuf::from("/keys/id_ed25519"))
        );
        assert_eq!(previous, None);
        assert_eq!(connection.auth, SshAuth::Key);
        assert!(connection.read_only, "changes are only allowed on request");

        let password = SshConnection {
            auth: SshAuth::Password,
            read_only: false,
            ..connection
        };
        let kind = FormKind::Connection {
            existing: Some(password.clone()),
        };
        let Ok(Command::SaveConnection { connection, .. }) = build(&kind, &new_form(&kind)) else {
            panic!("expected a save-connection command");
        };
        assert_eq!(connection, password, "editing keeps what is not touched");

        let mut form = new_form(&kind);
        fill(&mut form, "name", "bad");
        fill(&mut form, "host", "host name");
        fill(&mut form, "user", "podman");
        assert!(build(&kind, &form).is_err());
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
            ("image", "machine-os", "Image"),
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
        let kind = FormKind::Pod {
            containers: vec!["web".to_owned(), "db".to_owned()],
        };
        let mut form = new_form(&kind);
        fill(&mut form, "name", "api");
        fill(&mut form, "ports", "8080:80");
        let Ok(Command::Op(Op::CreatePod { spec, containers })) = build(&kind, &form) else {
            panic!("expected a create command");
        };
        assert_eq!(
            (spec.name.as_str(), spec.ports.as_slice()),
            ("api", &[(8080, 80)][..]),
            "pod spec"
        );
        assert_eq!(containers, ["web", "db"], "the marked ones");
    }

    #[test]
    fn the_run_form_has_the_less_common_options_too() {
        let kind = FormKind::Run {
            image: "nginx".to_owned(),
        };
        let mut form = new_form(&kind);
        fill(&mut form, "user", "1000:1000");
        fill(&mut form, "dns", "1.1.1.1");
        fill(&mut form, "secrets", "server-key");
        fill(&mut form, "cap_drop", "all");
        let Ok(Command::Op(Op::Run(spec))) = build(&kind, &form) else {
            panic!("expected a run command");
        };
        assert_eq!(spec.user, "1000:1000");
        assert_eq!(spec.dns.len(), 1);
        assert_eq!(spec.secrets.len(), 1);
        assert_eq!(spec.security.cap_drop, ["ALL"]);
        assert!(!spec.security.privileged);
    }

    #[test]
    fn a_secret_is_typed_or_read_from_a_file_but_not_both() {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("key.pem");
        std::fs::write(&path, " from a file\n").expect("write");
        let kind = FormKind::Secret { replace: None };
        let value = |form: &Form| match build(&kind, form) {
            Ok(Command::Op(Op::CreateSecret { value, .. })) => Ok(value.0),
            Ok(other) => panic!("{other:?}"),
            Err(error) => Err(error),
        };
        let mut form = new_form(&kind);
        fill(&mut form, "name", "server-key");
        assert!(value(&form).is_err(), "neither");
        fill(&mut form, "value", " spaces count ");
        assert_eq!(value(&form), Ok(" spaces count ".to_owned()));
        fill(&mut form, "path", &path.display().to_string());
        assert!(value(&form).is_err(), "both");
        let mut form = new_form(&kind);
        fill(&mut form, "name", "server-key");
        fill(&mut form, "path", &path.display().to_string());
        assert_eq!(value(&form), Ok(" from a file\n".to_owned()));
    }

    #[test]
    fn a_machine_s_disk_only_grows() {
        let kind = FormKind::MachineResources {
            name: "dev".to_owned(),
            current: MachineResources {
                cpus: 4,
                memory_mib: 4096,
                disk_gib: 100,
                rootful: false,
            },
        };
        assert!(build(&kind, &new_form(&kind)).is_ok(), "unchanged");
        let mut form = new_form(&kind);
        form.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        form.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        form.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert!(
            build(&kind, &form).is_err_and(|error| error.contains("shrink")),
            "10 GiB is less than 100"
        );
    }

    #[test]
    fn unpacking_into_a_volume_asks_first() {
        let folder = tempfile::tempdir().expect("a folder");
        let archive = folder.path().join("db.tar");
        let kind = FormKind::ImportVolume {
            name: "db".to_owned(),
        };
        let mut form = new_form(&kind);
        fill(&mut form, "path", &archive.display().to_string());
        assert!(build(&kind, &form).is_err(), "there is no such file");
        std::fs::write(&archive, "TAR").expect("write");
        let command = build(&kind, &form).expect("a command");
        assert!(question(&command).is_some_and(|text| text.contains("are replaced")));

        let kind = FormKind::ExportVolume {
            name: "db".to_owned(),
        };
        let mut form = new_form(&kind);
        assert!(
            form.text("path").ends_with("/db.tar"),
            "a name to start with"
        );
        while !form.text("path").is_empty() {
            form.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        fill(&mut form, "path", &archive.display().to_string());
        let command = build(&kind, &form).expect("a command");
        assert!(question(&command).is_some_and(|text| text.contains("Replace it?")));
    }

    #[test]
    fn limits_start_from_what_applies() {
        let mut before = Limits::default();
        before.memory = Some(1_000_000_000);
        before.restart = RestartPolicy::OnFailure(3);
        let kind = FormKind::Limits {
            id: "abc".to_owned(),
            name: "web".to_owned(),
            before,
        };
        let after = |form: &Form| match build(&kind, form) {
            Ok(Command::Op(Op::Container {
                op: ContainerOp::Limits { after, .. },
                ..
            })) => after,
            other => panic!("{other:?}"),
        };
        let mut form = new_form(&kind);
        assert_eq!(form.text("memory"), "954m", "rounded up");
        assert_eq!(form.text("restart"), "on-failure:3");
        assert_eq!(after(&form), before, "nothing changes by itself");
        while !form.text("memory").is_empty() {
            form.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        assert_eq!(after(&form).memory, None);
        fill(&mut form, "memory", "1m");
        assert!(build(&kind, &form).is_err_and(|error| error.contains("at least")));
        let mut form = new_form(&kind);
        fill(&mut form, "cpus", "1.5");
        assert_eq!(after(&form).cpus, Some(1.5));
    }

    #[test]
    fn files_are_copied_out_of_and_into_a_container() {
        let folder = tempfile::tempdir().expect("a folder");
        let here = folder.path().display().to_string();
        let (id, name) = ("abc".to_owned(), "web".to_owned());
        let op = |op| {
            Ok(Command::Op(Op::Container {
                op,
                id: "abc".to_owned(),
                name: "web".to_owned(),
            }))
        };
        let kind = FormKind::CopyOut {
            id: id.clone(),
            name: name.clone(),
        };
        let mut form = new_form(&kind);
        assert!(build(&kind, &form).is_err(), "nothing to copy yet");
        fill(&mut form, "from", "/etc/hosts");
        form.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        form.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        fill(&mut form, "to", &here);
        let copy = ContainerOp::CopyOut {
            path: "/etc/hosts".to_owned(),
            folder: folder.path().to_owned(),
        };
        assert_eq!(build(&kind, &form), op(copy));

        let kind = FormKind::CopyIn { id, name };
        let mut form = new_form(&kind);
        fill(&mut form, "from", &format!("{here}/gone"));
        fill(&mut form, "to", "/srv");
        assert!(build(&kind, &form).is_err_and(|error| error.contains("does not exist")));
        let mut form = new_form(&kind);
        fill(&mut form, "from", &here);
        fill(&mut form, "to", "/srv");
        let copy = ContainerOp::CopyIn {
            local: folder.path().to_owned(),
            folder: "/srv".to_owned(),
            replace: false,
        };
        assert_eq!(build(&kind, &form), op(copy), "replaces nothing unasked");
    }

    #[test]
    fn yaml_comes_from_a_file_or_from_the_editor() {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("pod.yaml");
        std::fs::write(&path, "kind: Pod\n").expect("write");
        let kind = FormKind::PlayKube;
        let mut form = new_form(&kind);
        assert_eq!(
            build(&kind, &form),
            Ok(Command::Local(Local::Edit(EditFor::PlayKube {
                start: true
            })))
        );
        fill(&mut form, "path", &path.display().to_string());
        assert_eq!(
            build(&kind, &form),
            Ok(Command::Op(Op::PlayKube {
                yaml: "kind: Pod\n".to_owned(),
                start: true
            }))
        );
        let mut form = new_form(&kind);
        fill(&mut form, "path", "/no/such/file.yaml");
        assert!(build(&kind, &form).is_err_and(|error| error.contains("does not exist")));
    }

    #[test]
    fn changing_a_cluster_is_asked_about_but_checking_is_not() {
        let apply = |dry_run| {
            Command::Kube(KubeCommand::Apply {
                target: KubeQuery {
                    context: "prod".to_owned(),
                    namespace: Some("apps".to_owned()),
                    kind: skie_kube::ResourceKind::Pod,
                },
                yaml: String::new(),
                dry_run,
            })
        };
        assert!(question(&apply(false)).is_some_and(|text| text.contains("prod, namespace apps")),);
        assert_eq!(question(&apply(true)), None);
    }

    #[test]
    fn a_push_needs_both_halves_of_a_login_or_neither() {
        let kind = FormKind::Push {
            source: "quay.io/me/app:1".to_owned(),
        };
        let mut form = new_form(&kind);
        assert!(build(&kind, &form).is_ok(), "the saved login is used");
        fill(&mut form, "user", "me");
        assert!(build(&kind, &form).is_err());
        fill(&mut form, "password", "token");
        assert!(build(&kind, &form).is_ok());
    }
}
