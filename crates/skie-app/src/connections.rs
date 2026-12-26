//! On a container's page: the networks it is in, its health check, and ports to open in a browser.

use std::time::{Duration, Instant};

use gpui::{ClickEvent, Context, Div, Window, div, prelude::*};
use skie_podman::{
    Connections, HealthCheck, SshConnection,
    models::{Container, ContainerState, PortMapping},
};

use crate::{
    app::{Route, Skie},
    engine::Engine,
    theme,
    ui::{Clickable as _, Kind, badge, button, card, eid, kv},
};

/// How old the shown result of a health check may get before it is read again.
const HEALTH_AGE: Duration = Duration::from_secs(5);

/// What a container's inspect output depends on that can change while its page is open.
pub type Seen = (String, String, i64, Vec<String>);

fn seen(c: &Container) -> Seen {
    (
        c.state.clone(),
        c.status.clone(),
        c.started_at,
        c.networks.clone(),
    )
}

/// Color and word for a container's state, or for its health while it runs with a health check.
pub fn container_badge(c: &Container) -> (gpui::Rgba, &'static str) {
    match (c.container_state(), c.status.as_str()) {
        (ContainerState::Running, "healthy") => (theme::green(), "Healthy"),
        (ContainerState::Running, "unhealthy") => (theme::red(), "Unhealthy"),
        (ContainerState::Running, "starting") => (theme::amber(), "Starting"),
        (ContainerState::Running, _) => (theme::green(), "Running"),
        (ContainerState::Paused, _) => (theme::amber(), "Paused"),
        (ContainerState::Created, _) => (theme::amber(), "Created"),
        (ContainerState::Exited, _) => (theme::gray(), "Exited"),
        (ContainerState::Other, _) => (theme::gray(), "Unknown"),
    }
}

/// The container's ports, each a link while there is something to open; `remote` is the SSH
/// engine it runs on. `text` words one.
pub fn port_links(
    c: &Container,
    remote: Option<&SshConnection>,
    text: impl Fn(&PortMapping) -> String,
    cx: &Context<'_, Skie>,
) -> Vec<gpui::AnyElement> {
    c.ports
        .iter()
        .filter(|p| p.host_port > 0)
        .map(|p| {
            let label = text(p);
            let Some(url) = p.url_on(remote).filter(|_| c.is_running()) else {
                return div().child(label).into_any_element();
            };
            let selector = format!("port-{}", p.host_port);
            div()
                .id(eid(format!("port-{}-{}-{}", c.id, p.host_ip, p.host_port)))
                .debug_selector(move || selector)
                .clickable()
                .text_color(theme::accent_text())
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.open_url(&url)))
                .child(label)
                .into_any_element()
        })
        .collect()
}

/// Why a container that is not in bridge mode cannot join a network.
fn fixed_network(mode: &str, in_pod: bool) -> String {
    match mode {
        "host" => "Uses the engine's own network directly, so it cannot join others.".to_owned(),
        "none" => "Has no network, and Podman cannot add one afterwards.".to_owned(),
        _ if in_pod => "Shares its pod's network. Podman cannot change that afterwards.".to_owned(),
        _ if mode.starts_with("container:") => {
            "Shares another container's network, so it cannot join others.".to_owned()
        }
        _ => format!(
            "Uses the network mode “{mode}”, which cannot be combined with networks. Pick a network when you run the image to be able to."
        ),
    }
}

impl Skie {
    /// Reads the open container's details again when they have changed, e.g. after a restart.
    pub fn container_engine_changed(&mut self, cx: &Context<'_, Self>) {
        let Route::Container(id) = &self.route else {
            return;
        };
        let engine = self.engine.read(cx);
        let Some(now) = engine.snapshot.containers.iter().find(|c| &c.id == id) else {
            return;
        };
        // A health check that keeps failing changes nothing in the list, but its count and output.
        let checked = now.is_running() && !now.status.is_empty();
        let read_at = self.detail.read_at;
        let outdated = checked && read_at.is_none_or(|at| at.elapsed() >= HEALTH_AGE);
        let before = self.detail.seen.replace(seen(now));
        if before.is_none() {
            // The page has just been opened and reads the details itself.
            self.detail.read_at = Some(Instant::now());
        } else if outdated || before != self.detail.seen {
            self.reload_inspect(cx);
        }
    }

    fn reload_inspect(&mut self, cx: &Context<'_, Self>) {
        self.detail.read_at = Some(Instant::now());
        let (Route::Container(id), Some(client)) =
            (self.route.clone(), self.engine.read(cx).client())
        else {
            return;
        };
        self.detail.inspect_task = Some(cx.spawn(async move |this, cx| {
            let work = async move { client.inspect_container(&id) };
            // A failure leaves what is shown: the container may just have been removed.
            if let Ok(fresh) = cx.background_executor().spawn(work).await {
                this.update(cx, |this, cx| {
                    this.detail.inspect = Some(Ok(fresh));
                    cx.notify();
                })
                .ok();
            }
        }));
    }

    /// The networks and health cards; empty until the container's details have loaded.
    pub fn connection_cards(
        &self,
        c: &Container,
        engine: &Engine,
        cx: &Context<'_, Self>,
    ) -> Vec<Div> {
        let Some(Ok(inspect)) = &self.detail.inspect else {
            return Vec::new();
        };
        let inspect = serde_json::from_str(inspect).unwrap_or_default();
        let health = HealthCheck::from_inspect(&inspect);
        let busy = engine.is_busy(&format!("container:{}", c.id));
        let networks = Connections::from_inspect(&inspect);
        health
            .map(|h| Self::health_card(c, &h, busy, cx))
            .into_iter()
            .chain([Self::networks_card(c, &networks, busy, engine, cx)])
            .collect()
    }

    fn health_card(c: &Container, health: &HealthCheck, busy: bool, cx: &Context<'_, Self>) -> Div {
        let id = c.id.clone();
        let check = button("health-check", "Check now", Kind::Subtle, busy).on_click(cx.listener(
            move |this, _: &ClickEvent, window, cx| {
                let (id, route) = (id.clone(), this.route.clone());
                this.res_op(
                    format!("container:{id}"),
                    window,
                    cx,
                    move |c| c.check_health(&id),
                    move |this, status, _, cx| {
                        if this.route == route {
                            this.res.notice = Some(format!("The health check says: {status}."));
                            this.reload_inspect(cx);
                        }
                    },
                );
            },
        ));
        let (color, word) = match health.status.as_str() {
            _ if !c.is_running() => (theme::gray(), "Not running"),
            "healthy" => (theme::green(), "Healthy"),
            "unhealthy" => (theme::red(), "Unhealthy"),
            _ => (theme::amber(), "Starting"),
        };
        card()
            .flex_none()
            .child(
                heading("HEALTH CHECK")
                    .child(badge(word, color))
                    .child(div().flex_1())
                    .children(c.is_running().then_some(check)),
            )
            .child(kv("Command", health.command.clone()))
            .children((health.failures > 0).then(|| {
                let times = match health.failures {
                    1 => "once".to_owned(),
                    n => format!("{n} times in a row"),
                };
                kv("Failed", times)
            }))
            .children((!health.output.is_empty()).then(|| kv("Last output", health.output.clone())))
    }

    fn networks_card(
        c: &Container,
        found: &Connections,
        busy: bool,
        engine: &Engine,
        cx: &Context<'_, Self>,
    ) -> Div {
        let all = card().flex_none().child(heading("NETWORKS"));
        let dim = || div().text_sm().text_color(theme::text_dim());
        if !found.can_change() {
            return all.child(dim().child(fixed_network(&found.mode, !c.pod.is_empty())));
        }
        let rows = found.networks.iter().map(|connection| {
            let name = connection.network.clone();
            let addresses = connection.addresses.join(", ");
            let leave = button(
                format!("net-leave-{name}"),
                "Disconnect",
                Kind::Subtle,
                busy,
            )
            .on_click(Self::change_network(c, &name, false, cx));
            div()
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .id(eid(format!("net-open-{name}")))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .clickable()
                        .text_color(theme::accent_text())
                        .on_click(cx.listener({
                            let name = name.clone();
                            move |this, _: &ClickEvent, window, cx| {
                                this.go(Route::Network(name.clone()), window, cx);
                            }
                        }))
                        .child(name),
                )
                .child(dim().child(if addresses.is_empty() {
                    "no address while stopped".to_owned()
                } else {
                    addresses
                }))
                .child(leave)
        });
        let none = found
            .networks
            .is_empty()
            .then(|| dim().child("In no network: nothing can reach it, and it can reach nothing."));
        let mut others: Vec<&str> = engine
            .snapshot
            .networks
            .iter()
            .map(|n| n.name.as_str())
            .filter(|name| !found.networks.iter().any(|c| c.network == *name))
            .collect();
        // Podman lists them in a different order each time; buttons must not swap places.
        others.sort_unstable();
        let join = (!others.is_empty()).then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(dim().child("Connect to"))
                .children(others.into_iter().map(|name| {
                    button(format!("net-join-{name}"), name, Kind::Subtle, busy)
                        .on_click(Self::change_network(c, name, true, cx))
                }))
        });
        all.children(rows).children(none).children(join)
    }

    fn change_network(
        c: &Container,
        network: &str,
        join: bool,
        cx: &Context<'_, Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static {
        let (id, network) = (c.id.clone(), network.to_owned());
        cx.listener(move |this, _: &ClickEvent, window, cx| {
            let (id, network) = (id.clone(), network.clone());
            let route = this.route.clone();
            this.res_op(
                format!("container:{id}"),
                window,
                cx,
                move |c| {
                    if join {
                        c.connect_network(&network, &id)
                    } else {
                        c.disconnect_network(&network, &id)
                    }
                },
                move |this, (), _, cx| {
                    if this.route == route {
                        this.reload_inspect(cx);
                    }
                },
            );
        })
    }
}

fn heading(title: &str) -> Div {
    div().flex().items_center().gap_3().child(
        div()
            .text_xs()
            .text_color(theme::text_dim())
            .child(title.to_owned()),
    )
}
