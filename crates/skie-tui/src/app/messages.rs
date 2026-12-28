//! Reports from the engine threads.

use std::collections::BTreeMap;

use skie_extensions::HostEvent;
use skie_podman::compose::group_projects;
use skie_podman::registry::SearchResult;
use skie_podman::tools::Tool;

use super::{App, MAX_HISTORY, Pending};
use crate::detail::{Detail, Tab};
use skie_podman::{Limits, SshProblem};

use crate::engine::{Command, Connection, Msg, RemoteAnswer, Resource, Snapshot};
use crate::forms::FormKind;
use crate::load::{Load, Loaded};
use crate::local::{EditFor, Local};
use crate::ops::{Op, Progress};
use crate::page::Page;
use crate::picker::{Choice, Item, Picker};
use crate::tasks::{TaskEvent, TaskState};
use crate::watch::now_unix;

impl App {
    /// Fold a report from the engine into the state.
    pub fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::State {
                connection,
                snapshot,
            } => {
                self.apply_state(connection, snapshot.map(|boxed| *boxed).unwrap_or_default());
            }
            Msg::Done(outcome) => self.notice = Some(outcome.into()),
            Msg::Task { number, event } => self.apply_task(number, event),
            Msg::Loaded(loaded) => self.apply_loaded(loaded),
            Msg::Usage(usage) => self.usage = usage,
            Msg::TabText {
                session,
                tab,
                result,
            } => {
                if let Some(detail) = self.detail_for(session) {
                    detail.set_text(tab, result);
                }
            }
            Msg::Machines(result) => self.machines.apply(result),
            Msg::Cluster(report) => {
                let applied = self.kube.local_mut().apply(report);
                if let Some(outcome) = applied.notice {
                    self.notice = Some(outcome.into());
                }
                if let Some(command) = applied.command {
                    self.send(command);
                }
            }
            Msg::Extensions(installed) => {
                self.extensions.apply(installed);
                self.update_extension_viewer();
            }
            Msg::ExtensionEvent(HostEvent::OpenExternal { uri }) => {
                self.send(Command::Local(Local::OpenUrl(uri)));
            }
            Msg::ExtensionEvent(event) => {
                if let Some(said) = self.extensions.event(event) {
                    self.notice = Some(said.into());
                }
                self.update_extension_viewer();
            }
            Msg::Quadlets(result) => self.quadlets.apply(result),
            Msg::QuadletSource { name, result } => match result {
                Ok(text) => {
                    self.pending = Some(Pending::Edit {
                        name: name.clone(),
                        text,
                        purpose: EditFor::Quadlet { name },
                    });
                }
                Err(error) => {
                    self.notice = Some(Err(format!("Could not read {name}: {error}")).into());
                }
            },
            Msg::KubeSource {
                refresh,
                object,
                result,
            } => match result {
                Ok(yaml) => self.send(Command::Local(Local::Edit(EditFor::Object {
                    refresh,
                    object,
                    yaml,
                }))),
                Err(error) => {
                    let name = &object.name;
                    self.notice = Some(Err(format!("Could not read {name}: {error}")).into());
                }
            },
            Msg::KubeRefused {
                refresh,
                object,
                yaml,
                error,
            } => {
                let name = object.name.clone();
                self.notice = Some(
                    Err(format!(
                        "{name} was not saved; press e on it to go on editing"
                    ))
                    .into(),
                );
                self.kube.keep_unsaved(EditFor::Object {
                    refresh,
                    object,
                    yaml,
                });
                // The reason can be long. Leave alone whatever the user has opened meanwhile.
                if self.detail.is_none()
                    && self.form.is_none()
                    && self.picker.is_none()
                    && self.question.is_none()
                {
                    self.open_viewer(format!("refused:{name}"), name, "Not saved");
                    if let Some(detail) = &mut self.detail {
                        detail.set_text(Tab::Inspect, Err(error));
                    }
                }
            }
            Msg::KubeConfig {
                contexts,
                current,
                warnings,
                kubectl_installed,
            } => {
                self.kube
                    .apply_config(contexts, current, warnings, kubectl_installed);
                self.prefill_context();
            }
            Msg::KubeNamespaces { context, result } => {
                if let Some(command) = self.kube.apply_namespaces(&context, result) {
                    self.send(command);
                }
            }
            Msg::KubeItems { query, result } => self.kube.apply_items(&query, result),
            Msg::Forwards(forwards) => self.kube.apply_forwards(forwards),
            Msg::Inspect {
                resource,
                id,
                result,
            } => {
                if let Some(detail) = self
                    .detail
                    .as_mut()
                    .filter(|open| open.resource() == resource && open.id() == id)
                {
                    detail.set_text(Tab::Inspect, result);
                }
            }
            Msg::LogChunk { session, text } => {
                if let Some(detail) = self.detail_for(session) {
                    detail.push_logs(&text);
                }
            }
            Msg::LogEnded { session, error } => {
                if let Some(detail) = self.detail_for(session) {
                    detail.end_logs(error);
                }
            }
        }
    }

    /// Bring an open viewer on an extension up to date.
    fn update_extension_viewer(&mut self) {
        if let Some(detail) = &mut self.detail
            && detail.resource() == Resource::Kube
            && let Some(text) = self.extensions.viewer_text(detail.id())
        {
            detail.set_text(Tab::Inspect, Ok(text));
        }
    }

    fn apply_state(&mut self, connection: Connection, snapshot: Snapshot) {
        if self.connection != connection {
            let change = (now_unix(), connection.describe());
            self.history.push(change);
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
            // What is watched ends with the connection, so ask again on the new one.
            self.watching = None;
            self.usage = None;
            self.ask_for_engine(&connection);
        }
        self.containers.set_engine(snapshot.remote.clone());
        let came_back = self.connection != Connection::Running && connection == Connection::Running;
        let volumes = |snapshot: &Snapshot| snapshot.volumes.len();
        let other_volumes = volumes(&self.snapshot) != volumes(&snapshot);
        self.connection = connection;
        self.projects = group_projects(&snapshot.containers);
        self.snapshot = snapshot;
        if (came_back || other_volumes)
            && self.connection == Connection::Running
            && matches!(self.page, Page::Dashboard | Page::Volumes)
        {
            self.send(Command::Load(Load::Disk));
        }
        self.follow_screen();
    }

    /// Ask for what an SSH engine needs before it can be used, unless something else is open.
    fn ask_for_engine(&mut self, connection: &Connection) {
        let Connection::Ssh { name, problem, .. } = connection else {
            return;
        };
        if self.form.is_some() || self.picker.is_some() || self.question.is_some() {
            return;
        }
        if let Some(label) = problem.wanted_secret() {
            self.open_form(FormKind::RemoteSecret {
                engine: name.clone(),
                label,
            });
            if matches!(
                problem,
                SshProblem::PasswordRejected | SshProblem::PassphraseRejected
            ) && let Some(open) = &mut self.form
            {
                open.form.set_error(problem.to_string());
            }
        } else if let SshProblem::UnknownHost { host, fingerprint } = problem {
            let trust = Command::AnswerRemote(RemoteAnswer::Trust {
                fingerprint: fingerprint.clone(),
            });
            let items = vec![
                Item::new("Do not connect", "", Choice::Nothing),
                Item::new("Trust this server", fingerprint.clone(), Choice::Run(trust)),
            ];
            self.picker = Some(Picker::new(
                format!("New server {host}: is this its key?"),
                items,
            ));
        } else {
            self.notice = Some(Err(connection.describe()).into());
        }
    }

    fn apply_task(&mut self, number: u64, event: TaskEvent) {
        self.tasks.apply(number, &event, now_unix());
        let id = number.to_string();
        if let Some(detail) = self
            .detail
            .as_mut()
            .filter(|open| open.resource() == Resource::Task && open.id() == id)
        {
            match &event {
                TaskEvent::Progress(Progress::Output(text)) => detail.push_logs(text),
                TaskEvent::Finished(outcome) => detail.end_logs(outcome.clone().err()),
                TaskEvent::Started { .. } | TaskEvent::Progress(Progress::Status(_)) => {}
            }
        }
        // Of several that end together, the failure is the one to read.
        let failed = self.notice.as_ref().is_some_and(|notice| {
            self.tasks.items().iter().any(
                |task| matches!(&task.state, TaskState::Failed(error) if *error == notice.text),
            )
        });
        if let TaskEvent::Finished(outcome) = event
            && (outcome.is_err() || !failed)
            // What worked without a word has nothing to replace a message with.
            && outcome.as_ref().map_or(true, |done| !done.is_empty())
        {
            self.notice = Some(outcome.into());
        }
    }

    fn apply_loaded(&mut self, loaded: Loaded) {
        match loaded {
            Loaded::Registries(entries) => self.registries.apply(entries),
            Loaded::Search { query, result } => self.show_found(&query, result),
            Loaded::Tags { repository, result } => self.show_tags(&repository, result),
            Loaded::Limits { id, name, result } => self.ask_limits(id, name, result),
            Loaded::Disk(disk) => {
                if let Ok(disk) = &disk {
                    let sizes: BTreeMap<String, i64> = disk
                        .volume_sizes
                        .iter()
                        .map(|(name, size)| {
                            // Largest first.
                            let size = i64::try_from(*size).unwrap_or(i64::MAX);
                            (name.clone(), size.saturating_neg())
                        })
                        .collect();
                    self.volumes.set_weights(sizes);
                }
                self.disk = Some(disk);
            }
            Loaded::Tools(seen) => {
                self.kube.kubectl_found(
                    seen.iter()
                        .any(|seen| seen.tool == Tool::Kubectl && seen.found.is_some()),
                );
                let why = seen
                    .iter()
                    .find_map(|seen| seen.latest.as_ref()?.as_ref().err());
                if let Some(why) = why {
                    self.notice = Some(Err(why.clone()).into());
                }
                self.tools.apply(seen);
            }
            Loaded::Docker(compat, socket) => self.docker = Some((*compat, socket)),
            Loaded::Diagnosis(found) => self.diagnosis = Some(*found),
        }
    }

    /// Offer to pull one of the images found in a registry, unless the user has moved on to
    /// something else.
    fn show_found(&mut self, query: &str, result: Result<Vec<SearchResult>, String>) {
        let found = match result {
            Ok(found) if found.is_empty() => Err(format!("No image was found for {query}")),
            Ok(found) => Ok(found),
            Err(error) => Err(format!("Could not look for {query}: {error}")),
        };
        match found {
            Err(error) => self.notice = Some(Err(error).into()),
            Ok(_) if self.form.is_some() || self.picker.is_some() || self.question.is_some() => {}
            Ok(found) => {
                let items = found
                    .into_iter()
                    .map(|image| {
                        let official = if image.official.is_empty() {
                            ""
                        } else {
                            "official  "
                        };
                        let note = format!("★ {}  {official}{}", image.stars, image.description);
                        let tags = Command::Load(Load::Tags {
                            reference: image.name.clone(),
                        });
                        Item::new(image.name, note, Choice::Run(tags))
                    })
                    .collect();
                self.picker = Some(Picker::new(format!("Pull an image for {query}"), items));
            }
        }
    }

    /// Ask for new limits, unless the user has moved on to something else.
    fn ask_limits(&mut self, id: String, name: String, result: Result<Limits, String>) {
        match result {
            Err(error) => {
                let error = format!("Could not read the limits of {name}: {error}");
                self.notice = Some(Err(error).into());
            }
            Ok(_) if self.form.is_some() || self.picker.is_some() || self.question.is_some() => {}
            Ok(before) => self.open_form(FormKind::Limits { id, name, before }),
        }
    }

    /// Offer the tags of an image to pull, unless the user has moved on to something else.
    fn show_tags(&mut self, repository: &str, result: Result<Vec<String>, String>) {
        let tags = match result {
            Ok(tags) if tags.is_empty() => Err(format!("{repository} has no tags")),
            Ok(tags) => Ok(tags),
            Err(error) => Err(format!("Could not list the tags of {repository}: {error}")),
        };
        match tags {
            Err(error) => self.notice = Some(Err(error).into()),
            Ok(_) if self.form.is_some() || self.picker.is_some() || self.question.is_some() => {}
            Ok(tags) => {
                self.notice = None;
                let items = tags
                    .into_iter()
                    .map(|tag| {
                        let pull = Command::Op(Op::Pull {
                            reference: format!("{repository}:{tag}"),
                        });
                        Item::new(tag, "", Choice::Run(pull))
                    })
                    .collect();
                self.picker = Some(Picker::new(format!("Pull a tag of {repository}"), items));
            }
        }
    }

    /// The open detail view, if it is the one `session` belongs to. Chunks from a stream that
    /// was closed (or replaced by another container's) must not leak into the current view.
    fn detail_for(&mut self, session: u64) -> Option<&mut Detail> {
        self.detail
            .as_mut()
            .filter(|open| open.session() == session)
    }
}
