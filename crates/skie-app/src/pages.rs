//! One function per sidebar page. Each reads the cached engine state and returns an element tree.

use gpui::{App, ClickEvent, Context, Div, FontWeight, Window, div, prelude::*};
use skie_podman::{Client, models::ContainerState};

use crate::{
    app::Skie,
    engine::{Connection, Engine},
    fmt, theme,
    ui::{
        Kind, W, badge, button, card, cell, empty, page, table, table_header, table_row, text_cell,
    },
};

/// A click handler that runs a blocking engine operation in the background.
fn run(
    cx: &Context<Skie>,
    key: String,
    op: impl Fn(Client) -> skie_podman::Result<()> + Clone + Send + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |this, _: &ClickEvent, _, cx| {
        let (key, op) = (key.clone(), op.clone());
        this.engine.update(cx, |e, cx| e.run_op(key, cx, op));
    })
}

/// Shown on every page while the engine isn't connected.
fn offline(engine: &Engine, cx: &Context<Skie>) -> Div {
    match &engine.connection {
        Connection::NoPodman => empty(
            "Podman is not installed",
            "Install Podman from https://podman.io, then reopen Skie.",
        ),
        Connection::MachineStopped(name) => {
            let name = name.clone();
            let busy = engine.is_busy(&format!("machine:{name}"));
            empty(
                &format!("Podman machine “{name}” is stopped"),
                "Start the virtual machine to manage containers.",
            )
            .child(
                div().mt_3().child(
                    button(
                        "start-machine-offline",
                        "Start machine",
                        Kind::Primary,
                        busy,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let name = name.clone();
                        this.engine
                            .update(cx, |e, cx| e.set_machine_running(name, true, cx));
                    })),
                ),
            )
        }
        Connection::MachineStarting(name) => {
            empty(&format!("Starting “{name}”…"), "This can take a minute.")
        }
        Connection::Unreachable(msg) => empty("Can't reach the Podman engine", msg),
        Connection::Connecting | Connection::Running => empty("Connecting to Podman…", ""),
    }
}

fn gated(
    engine: &Engine,
    cx: &Context<Skie>,
    title: &str,
    subtitle: impl FnOnce() -> String,
    body: impl FnOnce() -> Div,
) -> Div {
    if engine.is_running() {
        page(title, Some(subtitle()), div(), body())
    } else {
        page(title, None, div(), offline(engine, cx))
    }
}

pub fn dashboard(engine: &Engine, cx: &Context<Skie>) -> Div {
    if !engine.is_running() {
        return page("Dashboard", None, div(), offline(engine, cx));
    }
    let s = &engine.snapshot;
    let running = s.containers.iter().filter(|c| c.is_running()).count();
    let tile = |label: &str, value: String, hint: String| {
        card()
            .flex_1()
            .child(
                div()
                    .text_xs()
                    .text_color(theme::text_dim())
                    .child(label.to_uppercase()),
            )
            .child(
                div()
                    .text_3xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(value),
            )
            .child(div().text_xs().text_color(theme::text_faint()).child(hint))
    };
    let host = &s.info.host;
    let kv = |k: &str, v: String| {
        div()
            .flex()
            .justify_between()
            .child(div().text_color(theme::text_dim()).child(k.to_owned()))
            .child(div().child(v))
    };

    page(
        "Dashboard",
        Some(format!("Podman {}", s.info.version.version)),
        div(),
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(tile(
                        "Containers",
                        s.containers.len().to_string(),
                        format!("{running} running"),
                    ))
                    .child(tile(
                        "Images",
                        s.images.len().to_string(),
                        fmt::bytes(s.images.iter().map(|i| i.size.max(0) as u64).sum()),
                    ))
                    .child(tile("Pods", s.pods.len().to_string(), String::new()))
                    .child(tile("Volumes", s.volumes.len().to_string(), String::new()))
                    .child(tile(
                        "Networks",
                        s.networks.len().to_string(),
                        String::new(),
                    )),
            )
            .child(
                card()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Engine"))
                    .child(kv("Host", host.hostname.clone()))
                    .child(kv("System", format!("{} / {}", host.os, host.arch)))
                    .child(kv("Kernel", host.kernel.clone()))
                    .child(kv("CPUs", host.cpus.to_string()))
                    .child(kv("Memory", fmt::bytes(host.mem_total)))
                    .child(kv("API version", s.info.version.api_version.clone())),
            ),
    )
}

pub fn containers(engine: &Engine, cx: &Context<Skie>) -> Div {
    let s = &engine.snapshot;
    gated(
        engine,
        cx,
        "Containers",
        || {
            format!(
                "{} total, {} running",
                s.containers.len(),
                s.containers.iter().filter(|c| c.is_running()).count()
            )
        },
        || {
            if s.containers.is_empty() {
                return empty("No containers", "Run an image to see it here.");
            }
            let cols = [
                ("State", W::Fixed(110.)),
                ("Name", W::Flex),
                ("Image", W::Flex),
                ("Ports", W::Fixed(150.)),
                ("Created", W::Fixed(90.)),
                ("", W::Fixed(220.)),
            ];
            let rows =
                s.containers
                    .iter()
                    .map(|c| {
                        let key = format!("container:{}", c.id);
                        let busy = engine.is_busy(&key);
                        let (color, label) = match c.container_state() {
                            ContainerState::Running => (theme::green(), "Running"),
                            ContainerState::Paused => (theme::amber(), "Paused"),
                            ContainerState::Created => (theme::amber(), "Created"),
                            ContainerState::Exited => (theme::gray(), "Exited"),
                            ContainerState::Other => (theme::gray(), "Unknown"),
                        };
                        let ports = c
                            .ports
                            .iter()
                            .filter(|p| p.host_port > 0)
                            .map(|p| format!("{}→{}", p.host_port, p.container_port))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let id = c.id.clone();
                        let toggle = if c.is_running() {
                            let id = id.clone();
                            button(format!("stop-{}", c.id), "Stop", Kind::Subtle, busy)
                                .on_click(run(cx, key.clone(), move |cl| cl.stop_container(&id)))
                        } else {
                            let id = id.clone();
                            button(format!("start-{}", c.id), "Start", Kind::Subtle, busy)
                                .on_click(run(cx, key.clone(), move |cl| cl.start_container(&id)))
                        };
                        let restart = {
                            let id = id.clone();
                            button(format!("restart-{}", c.id), "Restart", Kind::Subtle, busy)
                                .on_click(run(cx, key.clone(), move |cl| cl.restart_container(&id)))
                        };
                        let delete = {
                            let id = id.clone();
                            button(format!("rm-{}", c.id), "Delete", Kind::Danger, busy).on_click(
                                run(cx, key.clone(), move |cl| cl.remove_container(&id, true)),
                            )
                        };
                        table_row()
                            .child(cell(cols[0].1, badge(label, color)))
                            .child(cell(
                                cols[1].1,
                                div()
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(div().truncate().child(c.name().to_owned()))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(theme::text_faint())
                                            .child(c.short_id().to_owned()),
                                    ),
                            ))
                            .child(text_cell(cols[2].1, c.image.clone()))
                            .child(text_cell(cols[3].1, ports))
                            .child(text_cell(
                                cols[4].1,
                                fmt::ago(c.created_unix().unwrap_or(0)),
                            ))
                            .child(cell(
                                cols[5].1,
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(toggle)
                                    .child(restart)
                                    .child(delete),
                            ))
                    })
                    .collect();
            table("containers-table", table_header(&cols), rows)
        },
    )
}

pub fn images(engine: &Engine, cx: &Context<Skie>) -> Div {
    let s = &engine.snapshot;
    gated(
        engine,
        cx,
        "Images",
        || format!("{} images", s.images.len()),
        || {
            if s.images.is_empty() {
                return empty("No images", "Pull an image to get started.");
            }
            let cols = [
                ("Repository", W::Flex),
                ("Tag", W::Fixed(140.)),
                ("Image ID", W::Fixed(130.)),
                ("Size", W::Fixed(100.)),
                ("Created", W::Fixed(90.)),
                ("In use", W::Fixed(70.)),
                ("", W::Fixed(90.)),
            ];
            let rows = s
                .images
                .iter()
                .map(|i| {
                    let (repo, tag) = i.primary_tag();
                    let key = format!("image:{}", i.id);
                    let id = i.id.clone();
                    table_row()
                        .child(text_cell(cols[0].1, repo))
                        .child(text_cell(cols[1].1, tag))
                        .child(text_cell(cols[2].1, i.short_id().to_owned()))
                        .child(text_cell(cols[3].1, fmt::bytes(i.size.max(0) as u64)))
                        .child(text_cell(cols[4].1, fmt::ago(i.created)))
                        .child(text_cell(
                            cols[5].1,
                            if i.containers > 0 { "Yes" } else { "No" },
                        ))
                        .child(cell(
                            cols[6].1,
                            button(
                                format!("rm-img-{}", i.id),
                                "Delete",
                                Kind::Danger,
                                engine.is_busy(&key),
                            )
                            .on_click(run(cx, key, move |cl| cl.remove_image(&id, false))),
                        ))
                })
                .collect();
            table("images-table", table_header(&cols), rows)
        },
    )
}

pub fn pods(engine: &Engine, cx: &Context<Skie>) -> Div {
    let s = &engine.snapshot;
    gated(
        engine,
        cx,
        "Pods",
        || format!("{} pods", s.pods.len()),
        || {
            if s.pods.is_empty() {
                return empty("No pods", "Create a pod or play a Kubernetes YAML file.");
            }
            let cols = [
                ("Status", W::Fixed(110.)),
                ("Name", W::Flex),
                ("ID", W::Fixed(130.)),
                ("Containers", W::Fixed(100.)),
                ("Created", W::Fixed(110.)),
                ("", W::Fixed(170.)),
            ];
            let rows = s
                .pods
                .iter()
                .map(|p| {
                    let key = format!("pod:{}", p.id);
                    let busy = engine.is_busy(&key);
                    let running = p.status == "Running";
                    let color = match p.status.as_str() {
                        "Running" => theme::green(),
                        "Degraded" | "Paused" => theme::amber(),
                        _ => theme::gray(),
                    };
                    let id = p.id.clone();
                    let toggle = if running {
                        let id = id.clone();
                        button(format!("stop-pod-{}", p.id), "Stop", Kind::Subtle, busy)
                            .on_click(run(cx, key.clone(), move |cl| cl.stop_pod(&id)))
                    } else {
                        let id = id.clone();
                        button(format!("start-pod-{}", p.id), "Start", Kind::Subtle, busy)
                            .on_click(run(cx, key.clone(), move |cl| cl.start_pod(&id)))
                    };
                    let delete = button(format!("rm-pod-{}", p.id), "Delete", Kind::Danger, busy)
                        .on_click(run(cx, key.clone(), move |cl| cl.remove_pod(&id, true)));
                    table_row()
                        .child(cell(cols[0].1, badge(p.status.clone(), color)))
                        .child(text_cell(cols[1].1, p.name.clone()))
                        .child(text_cell(cols[2].1, p.short_id().to_owned()))
                        .child(text_cell(cols[3].1, p.containers.len().to_string()))
                        .child(text_cell(cols[4].1, fmt::date(&p.created)))
                        .child(cell(
                            cols[5].1,
                            div().flex().gap_2().child(toggle).child(delete),
                        ))
                })
                .collect();
            table("pods-table", table_header(&cols), rows)
        },
    )
}

pub fn volumes(engine: &Engine, cx: &Context<Skie>) -> Div {
    let s = &engine.snapshot;
    gated(
        engine,
        cx,
        "Volumes",
        || format!("{} volumes", s.volumes.len()),
        || {
            if s.volumes.is_empty() {
                return empty("No volumes", "Volumes created by containers appear here.");
            }
            let cols = [
                ("Name", W::Flex),
                ("Driver", W::Fixed(90.)),
                ("Mountpoint", W::Flex),
                ("Created", W::Fixed(110.)),
                ("", W::Fixed(90.)),
            ];
            let rows = s
                .volumes
                .iter()
                .map(|v| {
                    let key = format!("volume:{}", v.name);
                    let name = v.name.clone();
                    table_row()
                        .child(text_cell(cols[0].1, v.name.clone()))
                        .child(text_cell(cols[1].1, v.driver.clone()))
                        .child(text_cell(cols[2].1, v.mountpoint.clone()))
                        .child(text_cell(cols[3].1, fmt::date(&v.created_at)))
                        .child(cell(
                            cols[4].1,
                            button(
                                format!("rm-vol-{}", v.name),
                                "Delete",
                                Kind::Danger,
                                engine.is_busy(&key),
                            )
                            .on_click(run(cx, key, move |cl| cl.remove_volume(&name, false))),
                        ))
                })
                .collect();
            table("volumes-table", table_header(&cols), rows)
        },
    )
}

pub fn networks(engine: &Engine, cx: &Context<Skie>) -> Div {
    let s = &engine.snapshot;
    gated(
        engine,
        cx,
        "Networks",
        || format!("{} networks", s.networks.len()),
        || {
            let cols = [
                ("Name", W::Flex),
                ("Driver", W::Fixed(90.)),
                ("Subnet", W::Fixed(180.)),
                ("DNS", W::Fixed(60.)),
                ("Created", W::Fixed(110.)),
                ("", W::Fixed(90.)),
            ];
            let rows = s
                .networks
                .iter()
                .map(|n| {
                    let key = format!("network:{}", n.name);
                    let name = n.name.clone();
                    // Podman refuses to delete its default network; hide the button for it.
                    let removable = n.name != "podman";
                    table_row()
                        .child(text_cell(cols[0].1, n.name.clone()))
                        .child(text_cell(cols[1].1, n.driver.clone()))
                        .child(text_cell(
                            cols[2].1,
                            n.subnets
                                .first()
                                .map(|s| s.subnet.clone())
                                .unwrap_or_default(),
                        ))
                        .child(text_cell(
                            cols[3].1,
                            if n.dns_enabled { "Yes" } else { "No" },
                        ))
                        .child(text_cell(cols[4].1, fmt::date(&n.created)))
                        .child(cell(
                            cols[5].1,
                            div().children(removable.then(|| {
                                button(
                                    format!("rm-net-{}", n.name),
                                    "Delete",
                                    Kind::Danger,
                                    engine.is_busy(&key),
                                )
                                .on_click(run(
                                    cx,
                                    key.clone(),
                                    move |cl| cl.remove_network(&name, false),
                                ))
                            })),
                        ))
                })
                .collect();
            table("networks-table", table_header(&cols), rows)
        },
    )
}

pub fn machines(engine: &Engine, cx: &Context<Skie>) -> Div {
    let body = if engine.machines.is_empty() {
        empty(
            "No Podman machines",
            "On Linux Podman runs natively. On macOS and Windows, create one with `podman machine init`.",
        )
    } else {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .children(engine.machines.iter().map(|m| {
                let name = m.name.clone();
                let busy = engine.is_busy(&format!("machine:{name}")) || m.starting;
                let (color, label) = if m.starting {
                    (theme::amber(), "Starting")
                } else if m.running {
                    (theme::green(), "Running")
                } else {
                    (theme::gray(), "Stopped")
                };
                let running = m.running;
                card().child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(m.name.clone()),
                                        )
                                        .child(badge(label, color))
                                        .children(m.default.then(|| {
                                            div()
                                                .text_xs()
                                                .text_color(theme::text_faint())
                                                .child("default")
                                        })),
                                )
                                .child(div().text_xs().text_color(theme::text_dim()).child(
                                    format!(
                                        "{} · {} CPUs · {} memory · {} disk",
                                        m.vm_type,
                                        m.cpus,
                                        fmt::bytes(m.memory),
                                        fmt::bytes(m.disk_size)
                                    ),
                                )),
                        )
                        .child(
                            button(
                                format!("machine-toggle-{}", m.name),
                                if running { "Stop" } else { "Start" },
                                if running { Kind::Subtle } else { Kind::Primary },
                                busy,
                            )
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    let name = name.clone();
                                    this.engine.update(cx, |e, cx| {
                                        e.set_machine_running(name, !running, cx)
                                    });
                                },
                            )),
                        ),
                )
            }))
    };
    page(
        "Podman Machines",
        Some(format!("{} machine(s)", engine.machines.len())),
        div(),
        body,
    )
}
