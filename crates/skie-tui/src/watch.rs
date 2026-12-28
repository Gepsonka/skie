//! What is read again and again while it is on the screen: the live detail tabs and the
//! dashboard's usage. Only one thing is watched at a time.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use skie_extensions::ExtensionHost;
use skie_podman::Client;
use skie_podman::models::Container;
use skie_podman::stats::{StatsTracker, Totals};

use crate::describe;
use crate::detail::Tab;
use crate::engine::{Msg, Resource};

/// How long to wait between two looks.
const EVERY: Duration = Duration::from_secs(2);

/// Something to keep an eye on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Watch {
    /// What all containers together use.
    Usage,
    /// One tab of a detail view.
    Tab {
        /// The view.
        session: u64,
        /// The tab.
        tab: Tab,
        /// What kind of thing it is about.
        resource: Resource,
        /// Its id.
        id: String,
        /// Whether Kubernetes YAML gets a Service.
        service: bool,
    },
}

impl Watch {
    /// Whether what it shows can change by itself.
    const fn repeats(&self) -> bool {
        match self {
            Self::Usage => true,
            Self::Tab { tab, resource, .. } => match tab {
                Tab::Summary => matches!(
                    resource,
                    Resource::Container | Resource::Pod | Resource::Network | Resource::Volume
                ),
                Tab::Processes => true,
                Tab::Logs | Tab::Kube | Tab::History | Tab::Checks | Tab::Inspect => false,
            },
        }
    }
}

/// Seconds since the epoch.
#[must_use]
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
        .unwrap_or(0)
}

/// Report what `watch` is about until `stop` is set or the UI is gone.
pub(crate) fn run(
    watch: &Watch,
    client: &Client,
    extensions: Option<&ExtensionHost>,
    stop: &Arc<AtomicBool>,
    send: &dyn Fn(Msg) -> bool,
) {
    let mut usage = StatsTracker::default();
    loop {
        let report = match watch {
            Watch::Usage => Msg::Usage(totals(client, &mut usage)),
            Watch::Tab {
                session,
                tab: Tab::Checks,
                id,
                ..
            } => Msg::TabText {
                session: *session,
                tab: Tab::Checks,
                result: checks(client, extensions, id),
            },
            Watch::Tab {
                session,
                tab,
                resource,
                id,
                service,
            } => Msg::TabText {
                session: *session,
                tab: *tab,
                result: text(client, *resource, id, *tab, *service, &mut usage),
            },
        };
        if stop.load(Ordering::Acquire) || !send(report) || !watch.repeats() {
            return;
        }
        let looked = Instant::now();
        while looked.elapsed() < EVERY {
            if stop.load(Ordering::Acquire) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// `None` until there are two samples to compare.
fn totals(client: &Client, usage: &mut StatsTracker) -> Option<Totals> {
    let report = client.container_stats(&[]).ok()?;
    usage.update(&report);
    Some(usage.totals())
}

fn checks(client: &Client, extensions: Option<&ExtensionHost>, id: &str) -> Result<String, String> {
    let images = client.images().map_err(|error| error.to_string())?;
    let image = images
        .iter()
        .find(|image| image.id == id)
        .ok_or("this image no longer exists")?;
    let reports = extensions.map_or_else(Vec::new, |host| host.check_image(image));
    Ok(describe::checks(&reports))
}

fn text(
    client: &Client,
    resource: Resource,
    id: &str,
    tab: Tab,
    service: bool,
    usage: &mut StatsTracker,
) -> Result<String, String> {
    let now = now_unix();
    let mut read = || -> skie_podman::Result<String> {
        Ok(match tab {
            Tab::Processes => describe::processes(&client.processes(id)?),
            Tab::Kube => client.generate_kube(id, service)?,
            Tab::History => describe::history(&client.image_history(id)?, now),
            Tab::Summary => return summary(client, resource, id, usage, now),
            Tab::Logs | Tab::Checks | Tab::Inspect => String::new(),
        })
    };
    read().map_err(|error| error.to_string())
}

fn summary(
    client: &Client,
    resource: Resource,
    id: &str,
    usage: &mut StatsTracker,
    now: i64,
) -> skie_podman::Result<String> {
    let parse = |text: String| -> skie_podman::Result<Value> { Ok(serde_json::from_str(&text)?) };
    Ok(match resource {
        Resource::Container => {
            let inspect = parse(client.inspect_container(id)?)?;
            let running =
                inspect.pointer("/State/Status").and_then(Value::as_str) == Some("running");
            if running && let Ok(report) = client.container_stats(&[id]) {
                usage.update(&report);
            }
            let history = if running { usage.get(id) } else { None };
            describe::container(&inspect, client.remote(), history, now)
        }
        Resource::Pod => describe::pod(&parse(client.inspect_pod(id)?)?, now),
        Resource::Volume => describe::volume(
            &parse(client.inspect_volume(id)?)?,
            &client.containers_using_volume(id)?,
            now,
        ),
        Resource::Network => describe::network(
            &parse(client.inspect_network(id)?)?,
            &client.containers_on_network(id)?,
            now,
        ),
        Resource::Image => {
            let several = client.is_multi_platform(id);
            let (inspect, platforms) = if several {
                (client.inspect_multi_platform(id)?, client.platforms(id)?)
            } else {
                (client.inspect_image(id)?, Vec::new())
            };
            let bare = id.trim_start_matches("sha256:");
            let users: Vec<Container> = client
                .containers()?
                .into_iter()
                .filter(|container| container.image_id.trim_start_matches("sha256:") == bare)
                .collect();
            describe::image(&parse(inspect)?, &platforms, &users, now)
        }
        Resource::Kube | Resource::Task => String::new(),
    })
}
