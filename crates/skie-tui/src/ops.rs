//! What the engine can be asked to do that takes a moment: each [`Op`] runs on a thread of its
//! own, reports its progress and ends with one line about how it went.

use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;

use skie_extensions::RegistryLogins;
use skie_kube::{Kubectl, Target};
use skie_podman::compose::{self, ComposeAction, ComposeProject};
use skie_podman::models::Network;
use skie_podman::registry::{Credentials, RegistryAuth};
use skie_podman::tools::{Tool, Toolbox};
use skie_podman::{
    BuildSpec, Client, Limits, PodSpec, Prune, Pruned, PushOptions, RunSpec, TransferProgress,
    machine, split_image_name,
};

use crate::engine::MachineCommand;
use crate::fmt::{count, format_size};
use crate::load::Load;

/// Text that must not end up in a log or an error message.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Hidden(pub String);

impl fmt::Debug for Hidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(hidden)")
    }
}

/// What to do to one container.
#[derive(Debug, Clone, PartialEq)]
pub enum ContainerOp {
    /// Freeze its processes.
    Pause,
    /// Let them go on.
    Resume,
    /// End them at once.
    Kill,
    /// Give it this name.
    Rename(String),
    /// Save its files and settings as this image.
    Commit(String),
    /// Write its files to this tar archive.
    Export(PathBuf),
    /// Copy a file or folder from it to this computer.
    CopyOut {
        /// What, in the container.
        path: String,
        /// Where to, on this computer.
        folder: PathBuf,
    },
    /// Copy a file or folder from this computer into it.
    CopyIn {
        /// What, on this computer.
        local: PathBuf,
        /// Where to, in the container.
        folder: String,
        /// Replace what is there already.
        replace: bool,
    },
    /// Connect it to this network.
    Connect(String),
    /// Disconnect it from this network.
    Disconnect(String),
    /// Change what it may use and when it is started again.
    Limits {
        /// What applies now.
        before: Limits,
        /// What should apply.
        after: Limits,
    },
    /// Run its health check now.
    CheckHealth,
}

/// What to do to a whole compose project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectOp {
    /// Start its stopped containers.
    Start,
    /// Stop its running containers.
    Stop,
    /// Restart its containers.
    Restart,
    /// Remove its containers; networks and volumes stay.
    Remove,
    /// `compose up -d`.
    Up,
    /// `compose down`.
    Down,
}

/// Something to do, with everything needed to do it.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Something about one container.
    Container {
        /// What to do.
        op: ContainerOp,
        /// Its full id.
        id: String,
        /// Its name, for messages.
        name: String,
    },
    /// Create and start a container, pulling its image if it is missing.
    Run(Box<RunSpec>),
    /// Pull an image.
    Pull {
        /// What to pull, as typed.
        reference: String,
    },
    /// Push an image to a registry.
    Push {
        /// The local image.
        source: String,
        /// Where to, and with which credentials.
        options: PushOptions,
    },
    /// Give an image another name.
    Tag {
        /// The local image.
        source: String,
        /// The name to add.
        name: String,
    },
    /// Build an image.
    Build(Box<BuildSpec>),
    /// Write images to an archive.
    SaveImages {
        /// The images' names or ids.
        references: Vec<String>,
        /// The archive.
        dest: PathBuf,
    },
    /// Read images from an archive.
    LoadImages {
        /// The archive.
        archive: PathBuf,
    },
    /// Make an image of a tar archive of files.
    ImportImage {
        /// The archive.
        archive: PathBuf,
        /// What to call the image.
        name: String,
    },
    /// Write a volume's files to an archive.
    ExportVolume {
        /// The volume.
        name: String,
        /// The archive.
        dest: PathBuf,
    },
    /// Unpack an archive into a volume, over what is there.
    ImportVolume {
        /// The volume.
        name: String,
        /// The archive.
        archive: PathBuf,
    },
    /// Remove what is not in use.
    Prune(Prune),
    /// Restart a pod.
    RestartPod {
        /// Its full id.
        id: String,
        /// Its name, for messages.
        name: String,
    },
    /// Create a pod and move containers into it.
    CreatePod {
        /// The pod.
        spec: PodSpec,
        /// Names or ids of the containers.
        containers: Vec<String>,
    },
    /// Create the pods that Kubernetes YAML describes.
    PlayKube {
        /// The YAML.
        yaml: String,
        /// Start them too.
        start: bool,
    },
    /// Create a pod in a Kubernetes cluster.
    Deploy {
        /// The Podman pod's id.
        id: String,
        /// Its name, for messages.
        name: String,
        /// The cluster's context.
        context: String,
        /// The namespace.
        namespace: String,
        /// Add a Service for its ports.
        service: bool,
        /// Only check it.
        dry_run: bool,
    },
    /// Create a secret, or give it a new value.
    CreateSecret {
        /// Its name.
        name: String,
        /// Its value.
        value: Hidden,
        /// Replace the value of the one with this name.
        replace: bool,
    },
    /// Remove a secret.
    RemoveSecret {
        /// Its name.
        name: String,
    },
    /// Change where a network looks names up.
    NetworkDns {
        /// The network as it is.
        network: Box<Network>,
        /// Its DNS servers from now on; none for the engine's own.
        servers: Vec<IpAddr>,
    },
    /// Something about a compose project.
    Project {
        /// What to do.
        op: ProjectOp,
        /// The project.
        project: Box<ComposeProject>,
    },
    /// Keep a registry's credentials in the system keychain.
    Login {
        /// The registry.
        registry: String,
        /// The account.
        username: String,
        /// Its password or token.
        password: Hidden,
    },
    /// Forget a registry's credentials.
    Logout {
        /// The registry.
        registry: String,
    },
    /// Something about a Podman machine.
    Machine(MachineCommand),
    /// Download a command line program into Skie's own folder.
    InstallTool(Tool),
    /// Remove Skie's own copy of one.
    RemoveTool(Tool),
}

/// What an operation says while it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// How far it is, replacing what was said before (`45% of 120 MB`).
    Status(String),
    /// Output to keep, which may end in the middle of a line.
    Output(String),
}

/// The error for anything that needs an engine while there is none.
pub(crate) const NOT_CONNECTED: &str = "Podman is not connected";

impl Op {
    /// What is happening while it runs: `Pulling alpine:3.20`.
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::Container { op, name, .. } => match op {
                ContainerOp::Pause => format!("Pausing {name}"),
                ContainerOp::Resume => format!("Resuming {name}"),
                ContainerOp::Kill => format!("Killing {name}"),
                ContainerOp::Rename(to) => format!("Renaming {name} to {to}"),
                ContainerOp::Commit(image) => format!("Saving {name} as {image}"),
                ContainerOp::Export(_) => format!("Exporting {name}"),
                ContainerOp::CopyOut { path, .. } => format!("Copying {path} from {name}"),
                ContainerOp::CopyIn { local, .. } => {
                    format!("Copying {} into {name}", local.display())
                }
                ContainerOp::Connect(network) => format!("Connecting {name} to {network}"),
                ContainerOp::Disconnect(network) => {
                    format!("Disconnecting {name} from {network}")
                }
                ContainerOp::Limits { .. } => format!("Changing the limits of {name}"),
                ContainerOp::CheckHealth => format!("Checking the health of {name}"),
            },
            Self::Run(spec) => format!("Starting {}", spec.image),
            Self::Pull { reference } => format!("Pulling {reference}"),
            Self::Push { source, options } => {
                format!("Pushing {}", destination(source, options))
            }
            Self::Tag { source, name } => format!("Naming {source} {name}"),
            Self::Build(spec) => format!(
                "Building {}",
                spec.tags
                    .first()
                    .cloned()
                    .unwrap_or_else(|| spec.context.display().to_string())
            ),
            Self::SaveImages { references, dest } => {
                format!("Saving {} to {}", list(references), dest.display())
            }
            Self::LoadImages { archive } => format!("Loading {}", archive.display()),
            Self::ImportImage { archive, name } => {
                format!("Importing {} as {name}", archive.display())
            }
            Self::ExportVolume { name, .. } => format!("Exporting volume {name}"),
            Self::ImportVolume { name, archive } => {
                format!("Importing {} into volume {name}", archive.display())
            }
            Self::Prune(what) => format!("Removing {}s", noun(*what)),
            Self::RestartPod { name, .. } => format!("Restarting pod {name}"),
            Self::CreatePod { spec, .. } => format!("Creating pod {}", spec.name),
            Self::PlayKube { .. } => "Playing Kubernetes YAML".to_owned(),
            Self::Deploy {
                name,
                context,
                dry_run,
                ..
            } => {
                let doing = if *dry_run { "Checking" } else { "Creating" };
                format!("{doing} {name} in {context}")
            }
            Self::CreateSecret { name, .. } => format!("Saving secret {name}"),
            Self::RemoveSecret { name } => format!("Removing secret {name}"),
            Self::NetworkDns { network, .. } => {
                format!("Changing the DNS servers of {}", network.name)
            }
            Self::Project { op, project } => {
                let doing = match op {
                    ProjectOp::Start => "Starting",
                    ProjectOp::Stop => "Stopping",
                    ProjectOp::Restart => "Restarting",
                    ProjectOp::Remove => "Removing",
                    ProjectOp::Up => "Bringing up",
                    ProjectOp::Down => "Taking down",
                };
                format!("{doing} {}", project.name)
            }
            Self::Login { registry, .. } => format!("Saving the login for {registry}"),
            Self::Logout { registry } => format!("Forgetting the login for {registry}"),
            Self::InstallTool(tool) => format!("Downloading {}", tool.program()),
            Self::RemoveTool(tool) => format!("Removing Skie's {}", tool.program()),
            Self::Machine(command) => match command {
                MachineCommand::List => "Listing machines".to_owned(),
                MachineCommand::Start { name } => format!("Starting machine {name}"),
                MachineCommand::Stop { name } => format!("Stopping machine {name}"),
                MachineCommand::Restart { name } => format!("Restarting machine {name}"),
                MachineCommand::Remove { name } => format!("Removing machine {name}"),
                MachineCommand::Resources { name, .. } => format!("Changing machine {name}"),
                MachineCommand::MakeDefault { name, .. } => {
                    format!("Making machine {name} the default")
                }
                MachineCommand::Create(spec) => {
                    format!("Creating machine {} (this can take minutes)", spec.name)
                }
            },
        }
    }

    /// What nothing else may be done to while it runs: starting a machine that is just being
    /// stopped only fails in a confusing way.
    #[must_use]
    pub fn target(&self) -> Option<String> {
        match self {
            Self::Project { project, .. } => Some(format!("project {}", project.name)),
            Self::Machine(
                MachineCommand::Start { name }
                | MachineCommand::Stop { name }
                | MachineCommand::Restart { name }
                | MachineCommand::Remove { name }
                | MachineCommand::Resources { name, .. },
            ) => Some(format!("machine {name}")),
            Self::ExportVolume { name, .. } | Self::ImportVolume { name, .. } => {
                Some(format!("volume {name}"))
            }
            Self::InstallTool(tool) | Self::RemoveTool(tool) => {
                Some(format!("tool {}", tool.program()))
            }
            _ => None,
        }
    }

    /// Whether it can take long enough to be worth a place on the Tasks page.
    #[must_use]
    pub const fn is_task(&self) -> bool {
        match self {
            Self::Container { op, .. } => {
                matches!(
                    op,
                    ContainerOp::Commit(_)
                        | ContainerOp::Export(_)
                        | ContainerOp::CopyOut { .. }
                        | ContainerOp::CopyIn { .. }
                )
            }
            Self::Run(_)
            | Self::Pull { .. }
            | Self::Push { .. }
            | Self::Build(_)
            | Self::SaveImages { .. }
            | Self::LoadImages { .. }
            | Self::ImportImage { .. }
            | Self::ExportVolume { .. }
            | Self::ImportVolume { .. }
            | Self::Prune(_)
            | Self::CreatePod { .. }
            | Self::PlayKube { .. }
            | Self::Deploy { .. }
            | Self::Project { .. }
            | Self::InstallTool(_)
            | Self::Machine(_) => true,
            Self::Tag { .. }
            | Self::RestartPod { .. }
            | Self::CreateSecret { .. }
            | Self::RemoveSecret { .. }
            | Self::NetworkDns { .. }
            | Self::Login { .. }
            | Self::Logout { .. }
            | Self::RemoveTool(_) => false,
        }
    }

    /// What to read again when it is done, besides what the engine has.
    #[must_use]
    pub const fn reload(&self) -> Option<Load> {
        match self {
            Self::Login { .. } | Self::Logout { .. } => Some(Load::Registries),
            Self::InstallTool(_) | Self::RemoveTool(_) => Some(Load::Tools { check: false }),
            _ => None,
        }
    }

    /// Do it. `logins` are the ones extensions provide, for registries without a saved one. `say`
    /// hears about the progress; the result is a line for the user either way.
    ///
    /// # Errors
    ///
    /// Why it could not be done.
    pub fn run(
        self,
        client: Option<&Client>,
        logins: &RegistryLogins,
        say: &dyn Fn(Progress),
    ) -> Result<String, String> {
        let engine = || client.ok_or_else(|| NOT_CONNECTED.to_owned());
        match self {
            Self::Container { op, id, name } => container(engine()?, op, &id, &name),
            Self::Run(spec) => run(engine()?, &spec, logins, say),
            Self::Pull { reference } => {
                pull(engine()?, &reference, logins, say)?;
                Ok(format!("Pulled {reference}"))
            }
            Self::Push { source, options } => push(engine()?, &source, options, logins, say),
            Self::Tag { source, name } => {
                let (repo, tag) = split_image_name(&name)?;
                engine()?
                    .tag_image(&source, &repo, &tag)
                    .map_err(|error| format!("Could not name {source} {name}: {error}"))?;
                Ok(format!("{source} is now also {repo}:{tag}"))
            }
            Self::Build(spec) => {
                let what = spec.tags.first().cloned();
                let built = engine()?
                    .build_image(&spec, |output| say(Progress::Output(output.to_owned())))
                    .map_err(|error| format!("The build failed: {error}"))?;
                Ok(match (what, built.image_id) {
                    (Some(tag), _) => format!("Built {tag}"),
                    (None, Some(id)) => format!("Built image {}", id.get(..12).unwrap_or(&id)),
                    (None, None) => "Built".to_owned(),
                })
            }
            Self::SaveImages { references, dest } => engine()?
                .save_images_to(&references, &dest)
                .map(|size| {
                    format!(
                        "Saved {} to {} ({})",
                        list(&references),
                        dest.display(),
                        bytes(size)
                    )
                })
                .map_err(|error| format!("Could not save {}: {error}", list(&references))),
            Self::LoadImages { archive } => engine()?
                .load_images_from(&archive)
                .map(|names| format!("Loaded {}", list(&names)))
                .map_err(|error| format!("Could not load {}: {error}", archive.display())),
            Self::ImportImage { archive, name } => engine()?
                .import_image_from(&archive, &name)
                .map(|_| format!("Imported {name}"))
                .map_err(|error| format!("Could not import {}: {error}", archive.display())),
            Self::ExportVolume { name, dest } => engine()?
                .export_volume_to(&name, &dest)
                .map(|size| {
                    format!(
                        "Exported volume {name} to {} ({})",
                        dest.display(),
                        bytes(size)
                    )
                })
                .map_err(|error| format!("Could not export volume {name}: {error}")),
            Self::ImportVolume { name, archive } => engine()?
                .import_volume_from(&name, &archive)
                .map(|()| format!("Imported {} into volume {name}", archive.display()))
                .map_err(|error| format!("Could not import into volume {name}: {error}")),
            Self::Prune(what) => engine()?
                .prune(what, None)
                .map(|pruned| pruned_text(what, &pruned))
                .map_err(|error| format!("Could not remove {}s: {error}", noun(what))),
            Self::RestartPod { id, name } => engine()?
                .restart_pod(&id)
                .map(|()| format!("Restarted pod {name}"))
                .map_err(|error| format!("Could not restart pod {name}: {error}")),
            Self::CreatePod { spec, containers } => create_pod(engine()?, &spec, &containers, say),
            Self::PlayKube { yaml, start } => {
                let report = engine()?
                    .play_kube(&yaml, start)
                    .map_err(|error| format!("Could not play the YAML: {error}"))?;
                if report.errors.is_empty() {
                    Ok(report.summary())
                } else {
                    Err(format!(
                        "{}, but: {}",
                        report.summary(),
                        report.errors.join("; ")
                    ))
                }
            }
            Self::Deploy {
                id,
                name,
                context,
                namespace,
                service,
                dry_run,
            } => {
                let failed = |error: &dyn fmt::Display| format!("Could not deploy {name}: {error}");
                let yaml = engine()?
                    .generate_kube(&id, service)
                    .map_err(|error| failed(&error))?;
                let target = Target::new(context, Some(namespace)).map_err(|e| failed(&e))?;
                let output = Kubectl::new()
                    .apply(&target, &yaml, dry_run)
                    .map_err(|error| failed(&error))?;
                say(Progress::Output(output));
                Ok(if dry_run {
                    format!("{name} fits: nothing was changed")
                } else {
                    format!("Created {name} in {}", target.context())
                })
            }
            Self::CreateSecret {
                name,
                value,
                replace,
            } => engine()?
                .create_secret(&name, value.0.as_bytes(), replace)
                .map(|()| {
                    if replace {
                        format!("Replaced the value of {name}")
                    } else {
                        format!("Created secret {name}")
                    }
                })
                .map_err(|error| format!("Could not save secret {name}: {error}")),
            Self::RemoveSecret { name } => engine()?
                .remove_secret(&name)
                .map(|()| format!("Removed secret {name}"))
                .map_err(|error| format!("Could not remove secret {name}: {error}")),
            Self::NetworkDns { network, servers } => engine()?
                .set_network_dns(&network, &servers)
                .map(|()| {
                    if servers.is_empty() {
                        format!(
                            "{} uses the engine's DNS servers once one of its containers restarts",
                            network.name
                        )
                    } else {
                        format!("Changed the DNS servers of {}", network.name)
                    }
                })
                .map_err(|error| {
                    format!(
                        "Could not change the DNS servers of {}: {error}",
                        network.name
                    )
                }),
            Self::Project { op, project } => compose_project(engine()?, op, &project),
            Self::Login {
                registry,
                username,
                password,
            } => Credentials::system()
                .add(&registry, &username, &password.0)
                .map(|saved| format!("Saved the login for {}", saved.registry))
                .map_err(|error| format!("Could not save the login for {registry}: {error}")),
            Self::Logout { registry } => Credentials::system()
                .remove(&registry)
                .map(|()| format!("Forgot the login for {registry}"))
                .map_err(|error| format!("Could not forget the login for {registry}: {error}")),
            Self::Machine(command) => run_machine(command),
            Self::InstallTool(tool) => {
                let toolbox = Toolbox::system();
                toolbox
                    .install(tool)
                    .map(|version| {
                        format!(
                            "Installed {} {version} in {}",
                            tool.program(),
                            toolbox.dir().display()
                        )
                    })
                    .map_err(|error| format!("Could not install {}: {error}", tool.program()))
            }
            Self::RemoveTool(tool) => Toolbox::system()
                .remove(tool)
                .map(|()| format!("Removed Skie's {}", tool.program()))
                .map_err(|error| error.to_string()),
        }
    }
}

fn container(client: &Client, op: ContainerOp, id: &str, name: &str) -> Result<String, String> {
    let (done, failed, result) = match op {
        ContainerOp::Pause => (
            format!("Paused {name}"),
            format!("pause {name}"),
            client.pause_container(id),
        ),
        ContainerOp::Resume => (
            format!("Resumed {name}"),
            format!("resume {name}"),
            client.unpause_container(id),
        ),
        ContainerOp::Kill => (
            format!("Killed {name}"),
            format!("kill {name}"),
            client.kill_container(id),
        ),
        ContainerOp::Rename(to) => (
            format!("{name} is now called {to}"),
            format!("rename {name}"),
            client.rename_container(id, &to),
        ),
        ContainerOp::Commit(image) => (
            format!("Saved {name} as {image}"),
            format!("save {name} as an image"),
            client.commit_container(id, &image),
        ),
        ContainerOp::Export(dest) => {
            return client
                .export_container_to(id, &dest)
                .map(|size| format!("Exported {name} to {} ({})", dest.display(), bytes(size)))
                .map_err(|error| format!("Could not export {name}: {error}"));
        }
        ContainerOp::CopyOut { path, folder } => {
            return client
                .copy_out(id, &path, &folder)
                .map(|copied| copied.to_string())
                .map_err(|error| format!("Could not copy {path} from {name}: {error}"));
        }
        ContainerOp::CopyIn {
            local,
            folder,
            replace,
        } => {
            return client
                .copy_in(id, &local, &folder, replace)
                .map(|copied| format!("{copied} in {name}"))
                .map_err(|error| {
                    format!("Could not copy {} into {name}: {error}", local.display())
                });
        }
        ContainerOp::Connect(network) => (
            format!("Connected {name} to {network}"),
            format!("connect {name} to {network}"),
            client.connect_network(&network, id),
        ),
        ContainerOp::Disconnect(network) => (
            format!("Disconnected {name} from {network}"),
            format!("disconnect {name} from {network}"),
            client.disconnect_network(&network, id),
        ),
        ContainerOp::Limits { before, after } => (
            if before.is_running() {
                format!("Changed the limits of {name}")
            } else {
                format!("{name} has its new limits when it is started")
            },
            format!("change the limits of {name}"),
            client.set_limits(id, &before, &after),
        ),
        ContainerOp::CheckHealth => {
            return client
                .check_health(id)
                .map(|status| format!("{name} is {status}"))
                .map_err(|error| format!("Could not check the health of {name}: {error}"));
        }
    };
    result
        .map(|()| done)
        .map_err(|error| format!("Could not {failed}: {error}"))
}

/// The login for the registry of `reference`: the one the user saved, else an extension's.
fn login_for(reference: &str, logins: &RegistryLogins) -> Result<Option<RegistryAuth>, String> {
    let saved = Credentials::system()
        .auth_for_reference(reference)
        .map_err(|error| format!("Could not read the saved login: {error}"))?;
    Ok(saved.or_else(|| logins.auth_for_reference(reference)))
}

/// Pull with the credentials saved for the image's registry, if there are any.
fn pull(
    client: &Client,
    reference: &str,
    logins: &RegistryLogins,
    say: &dyn Fn(Progress),
) -> Result<(), String> {
    let auth = login_for(reference, logins)?;
    let mut last = String::new();
    client
        .pull_image_with_progress_auth(reference, auth.as_ref(), |progress| {
            say_transfer(progress, &mut last, say);
        })
        .map(drop)
        .map_err(|error| format!("Could not pull {reference}: {error}"))
}

fn push(
    client: &Client,
    source: &str,
    mut options: PushOptions,
    logins: &RegistryLogins,
    say: &dyn Fn(Progress),
) -> Result<String, String> {
    let to = destination(source, &options);
    if options.credentials.is_none() {
        options.credentials = login_for(&to, logins)?.map(|auth| skie_podman::Credentials {
            username: auth.username,
            password: auth.password,
        });
    }
    let mut last = String::new();
    client
        .push_image(source, &options, |progress| {
            say_transfer(progress, &mut last, say);
        })
        .map(|_| format!("Pushed {to}"))
        .map_err(|error| format!("Could not push {to}: {error}"))
}

fn destination(source: &str, options: &PushOptions) -> String {
    if options.destination.is_empty() {
        source.to_owned()
    } else {
        options.destination.clone()
    }
}

/// Report a transfer, but only when what the user would see changed.
fn say_transfer(progress: &TransferProgress, last: &mut String, say: &dyn Fn(Progress)) {
    let text = transfer_text(progress);
    if text != *last && !text.is_empty() {
        say(Progress::Status(text.clone()));
        *last = text;
    }
}

/// `45% · 2 of 5 layers`.
fn transfer_text(progress: &TransferProgress) -> String {
    let layers = progress.layers.len();
    if layers == 0 {
        return progress.messages.last().cloned().unwrap_or_default();
    }
    let done = format!("{} of {}", progress.layers_done(), count(layers, "layer"));
    progress.fraction().map_or_else(
        || done.clone(),
        |fraction| format!("{:.0}% · {done}", fraction * 100.0),
    )
}

/// Create and start a container, pulling the image first when the engine does not have it.
fn run(
    client: &Client,
    spec: &RunSpec,
    logins: &RegistryLogins,
    say: &dyn Fn(Progress),
) -> Result<String, String> {
    let failed = |error: &dyn fmt::Display| format!("Could not run {}: {error}", spec.image);
    let mut outcome = client.run_container(spec, true);
    if let Err(error) = &outcome
        && is_missing_image(&error.to_string())
    {
        say(Progress::Status(format!("pulling {}", spec.image)));
        pull(client, &spec.image, logins, say).map_err(|error| failed(&error))?;
        outcome = client.run_container(spec, true);
    }
    outcome
        .map(|id| {
            format!(
                "Started {} from {}",
                display_name(&spec.name, &id),
                spec.image
            )
        })
        .map_err(|error| failed(&error))
}

/// What to call something the user may have left unnamed: its name, else the short id.
pub(crate) fn display_name<'a>(name: &'a str, id: &'a str) -> &'a str {
    if name.is_empty() {
        id.get(..12).unwrap_or(id)
    } else {
        name
    }
}

/// Whether an error from creating a container means its image is not local (so pulling it and
/// trying again can help).
pub(crate) fn is_missing_image(error: &str) -> bool {
    let lower = error.to_lowercase();
    lower.contains("image not known") || lower.contains("no such image")
}

fn create_pod(
    client: &Client,
    spec: &PodSpec,
    containers: &[String],
    say: &dyn Fn(Progress),
) -> Result<String, String> {
    let pod = client
        .create_pod(spec)
        .map_err(|error| format!("Could not create pod: {error}"))?;
    let name = display_name(&spec.name, &pod);
    let mut any_running = false;
    for container in containers {
        say(Progress::Status(format!("moving {container}")));
        let (_, was_running) = client.adopt_container(container, &pod).map_err(|error| {
            format!("Pod {name} was created, but moving {container} into it failed: {error}")
        })?;
        any_running |= was_running;
    }
    if any_running {
        client
            .start_pod(&pod)
            .map_err(|error| format!("Pod {name} was created, but did not start: {error}"))?;
    }
    Ok(if containers.is_empty() {
        format!("Created pod {name}")
    } else {
        format!(
            "Created pod {name} with {}",
            count(containers.len(), "container")
        )
    })
}

fn compose_project(
    client: &Client,
    op: ProjectOp,
    project: &ComposeProject,
) -> Result<String, String> {
    let name = &project.name;
    let with_cli = |action| {
        let cli = compose::detect_cli().ok_or_else(|| {
            skie_podman::Error::Io(std::io::Error::other(
                "neither docker-compose nor podman-compose is installed: see the Tools page",
            ))
        })?;
        compose::run_compose(&cli, client.socket(), project, action)
    };
    let (done, verb, result) = match op {
        ProjectOp::Start => ("Started", "start", client.start_project(project)),
        ProjectOp::Stop => ("Stopped", "stop", client.stop_project(project)),
        ProjectOp::Restart => ("Restarted", "restart", client.restart_project(project)),
        ProjectOp::Remove => ("Removed", "remove", client.remove_project(project)),
        ProjectOp::Up => ("Brought up", "bring up", with_cli(ComposeAction::Up)),
        ProjectOp::Down => ("Took down", "take down", with_cli(ComposeAction::Down)),
    };
    result
        .map(|()| format!("{done} {name}"))
        .map_err(|error| format!("Could not {verb} {name}: {error}"))
}

fn run_machine(command: MachineCommand) -> Result<String, String> {
    let (done, failed, result) = match command {
        MachineCommand::List => return Ok(String::new()),
        MachineCommand::Start { name } => (
            format!("Started machine {name}"),
            format!("start machine {name}"),
            machine::start_machine(&name),
        ),
        MachineCommand::Stop { name } => (
            format!("Stopped machine {name}"),
            format!("stop machine {name}"),
            machine::stop_machine(&name),
        ),
        MachineCommand::Restart { name } => (
            format!("Restarted machine {name}"),
            format!("restart machine {name}"),
            machine::restart_machine(&name),
        ),
        MachineCommand::Remove { name } => (
            format!("Removed machine {name}"),
            format!("remove machine {name}"),
            machine::remove_machine(&name),
        ),
        MachineCommand::Resources { name, resources } => (
            format!("Changed machine {name}"),
            format!("change machine {name}"),
            machine::set_machine_resources(&name, &resources),
        ),
        MachineCommand::MakeDefault { name, rootful } => (
            format!("{name} is now the default machine"),
            format!("make {name} the default machine"),
            machine::set_default_connection(&name, rootful),
        ),
        MachineCommand::Create(spec) => (
            format!("Created machine {}", spec.name),
            format!("create machine {}", spec.name),
            machine::create_machine(&spec),
        ),
    };
    result
        .map(|()| done)
        .map_err(|error| format!("Could not {failed}: {error}"))
}

/// What to call the things a prune removes.
const fn noun(what: Prune) -> &'static str {
    match what {
        Prune::Containers => "stopped container",
        Prune::Pods => "stopped pod",
        Prune::UntaggedImages => "untagged image",
        Prune::UnusedImages => "unused image",
        Prune::Volumes => "unused volume",
        Prune::Networks => "unused network",
    }
}

/// `Removed 2 unused volumes, freed 1.2 GB`.
fn pruned_text(what: Prune, pruned: &[Pruned]) -> String {
    let noun = noun(what);
    let failed: Vec<&str> = pruned
        .iter()
        .filter_map(|entry| entry.error.as_deref())
        .collect();
    let removed = pruned.len().saturating_sub(failed.len());
    let freed = pruned
        .iter()
        .filter(|entry| entry.error.is_none())
        .fold(0, |sum: u64, entry| sum.saturating_add(entry.size));
    let mut text = if removed == 0 {
        format!("No {noun}s to remove")
    } else {
        format!("Removed {}", count(removed, noun))
    };
    if freed > 0 {
        text = format!("{text}, freed {}", bytes(freed));
    }
    if !failed.is_empty() {
        text = format!(
            "{text} ({} could not be removed: {})",
            failed.len(),
            failed.join("; ")
        );
    }
    text
}

fn bytes(size: u64) -> String {
    format_size(i64::try_from(size).unwrap_or(i64::MAX))
}

/// `a, b`, or `5 images` when there are too many to name.
fn list(names: &[String]) -> String {
    if names.len() > 3 {
        count(names.len(), "image")
    } else {
        names.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use skie_extensions::RegistryLogins;
    use skie_podman::{Layer, LayerState, Prune, Pruned, TransferProgress};

    use super::{
        ContainerOp, Hidden, Op, display_name, is_missing_image, pruned_text, transfer_text,
    };

    #[test]
    fn values_stay_out_of_debug_output() {
        let op = Op::CreateSecret {
            name: "token".to_owned(),
            value: Hidden("hunter2".to_owned()),
            replace: false,
        };
        let shown = format!("{op:?} {}", op.title());
        assert!(
            shown.contains("token") && !shown.contains("hunter2"),
            "{shown}"
        );
    }

    #[test]
    fn without_an_engine_the_reason_is_given() {
        let op = Op::Container {
            op: ContainerOp::Pause,
            id: "abc".to_owned(),
            name: "web".to_owned(),
        };
        assert_eq!(
            op.run(None, &RegistryLogins::default(), &|_| {}),
            Err("Podman is not connected".to_owned())
        );
    }

    #[test]
    fn a_prune_says_what_went_and_what_did_not() {
        let entry = |size, error: Option<&str>| Pruned {
            name: "v".to_owned(),
            size,
            error: error.map(str::to_owned),
        };
        assert_eq!(
            pruned_text(Prune::Volumes, &[]),
            "No unused volumes to remove"
        );
        assert_eq!(
            pruned_text(Prune::Volumes, &[entry(2_000_000, None), entry(0, None)]),
            "Removed 2 unused volumes, freed 2.0 MB"
        );
        assert_eq!(
            pruned_text(Prune::Networks, &[entry(0, None), entry(9, Some("in use"))]),
            "Removed 1 unused network (1 could not be removed: in use)"
        );
    }

    #[test]
    fn transfers_show_how_far_they_are() {
        let layer = |state, current| Layer {
            id: "a".to_owned(),
            state,
            current,
            total: 100,
        };
        let progress = TransferProgress {
            layers: vec![layer(LayerState::Done, 100), layer(LayerState::Active, 0)],
            ..TransferProgress::default()
        };
        let text = transfer_text(&progress);
        assert!(text.ends_with("1 of 2 layers"), "{text}");
        assert_eq!(
            transfer_text(&TransferProgress::default()),
            "",
            "nothing yet"
        );
    }

    #[test]
    fn only_a_missing_image_triggers_a_pull() {
        assert!(is_missing_image("alpine:3.20: image not known"), "libpod");
        assert!(is_missing_image("No such image: x"), "compat");
        assert!(!is_missing_image("port is already allocated"), "others");
        assert_eq!(display_name("", "0123456789abcdef"), "0123456789ab");
        assert_eq!(display_name("web", "0123"), "web");
    }
}
