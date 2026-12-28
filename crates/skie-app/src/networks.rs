//! Networks: list, create, details (usage + inspect), prune.

use crate::ui::Clickable as _;
use gpui::{ClickEvent, Context, Div, Window, div, prelude::*};
use skie_podman::{NetworkSpec, models::Network};

use crate::{
    app::{Page, Route, Skie},
    engine::Engine,
    fmt, forms,
    pages::{matches_filter, run},
    resources::{ResTab, check, form_card, form_field, input},
    sort::{List, SortKey, sort_networks},
    theme,
    ui::{Kind, W, button, card, cell, eid, empty, kv, page, table, table_row, text_cell},
};

/// Podman refuses to remove its default network.
fn is_default(name: &str) -> bool {
    name == "podman"
}

impl Skie {
    pub fn networks(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.search_box())
            .child(Self::prune_button(List::Networks, engine, cx))
            .child(
                button("create-network", "Create network", Kind::Primary, false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.go(Route::NetworkCreate, window, cx);
                    }),
                ),
            );
        self.gated(
            engine,
            cx,
            "Networks",
            fmt::count(s.networks.len(), "network"),
            actions,
            || {
                let cols = [
                    ("Name", W::Flex),
                    ("Driver", W::Fixed(90.)),
                    ("Subnet", W::Fixed(180.)),
                    ("DNS", W::Fixed(60.)),
                    ("Created", W::Fixed(110.)),
                    ("", W::Fixed(90.)),
                ];
                let mut visible: Vec<&Network> = s
                    .networks
                    .iter()
                    .filter(|n| matches_filter(&q, &[&n.name, &n.driver]))
                    .collect();
                sort_networks(&mut visible, self.lists.sort(List::Networks));
                // The default network can't be deleted, so it has no checkbox either.
                let ids = visible
                    .iter()
                    .filter(|n| !is_default(&n.name))
                    .map(|n| n.name.clone())
                    .collect();
                let rows = visible
                    .into_iter()
                    .map(|n| {
                        let key = format!("network:{}", n.name);
                        let name = n.name.clone();
                        let open = n.name.clone();
                        table_row()
                            .child(if is_default(&n.name) {
                                cell(W::Fixed(32.), div())
                            } else {
                                self.row_checkbox(List::Networks, &n.name, cx)
                            })
                            .child(cell(
                                cols[0].1,
                                div()
                                    .id(eid(format!("open-net-{}", n.name)))
                                    .truncate()
                                    .clickable()
                                    .text_color(theme::accent_text())
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.go(Route::Network(open.clone()), window, cx);
                                        },
                                    ))
                                    .child(n.name.clone()),
                            ))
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
                                div().children((!is_default(&n.name)).then(|| {
                                    button(
                                        format!("rm-net-{}", n.name),
                                        "Delete",
                                        Kind::Danger,
                                        engine.is_busy(&key),
                                    )
                                    .on_click(run(
                                        cx,
                                        format!("Remove network {name}"),
                                        key.clone(),
                                        move |cl| cl.remove_network(&name, false),
                                    ))
                                })),
                            ))
                    })
                    .collect();
                let header = self.list_header(
                    List::Networks,
                    &cols,
                    &[
                        Some(SortKey::Name),
                        None,
                        None,
                        None,
                        Some(SortKey::Age),
                        None,
                    ],
                    ids,
                    cx,
                );
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .child(self.with_bulk_bar(
                        List::Networks,
                        engine,
                        table("networks-table", header, rows),
                        cx,
                    ))
            },
        )
    }

    pub fn network_detail(&self, name: &str, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let back =
            button("back-networks", "← Networks", Kind::Subtle, false).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Networks), window, cx),
            ));
        let Some(n) = engine.snapshot.networks.iter().find(|n| n.name == name) else {
            return page(
                "Network",
                None,
                back,
                if engine.is_running() {
                    empty("This network no longer exists", "It may have been removed.")
                } else {
                    self.offline(engine, cx)
                },
            );
        };
        let key = format!("network:{}", n.name);
        let busy = engine.is_busy(&key);
        // Without DNS the servers would never be asked.
        let dns = n.dns_enabled.then(|| {
            let servers = n.network_dns_servers.join(", ");
            button("nd-dns", "DNS servers…", Kind::Subtle, busy).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    if this.res.dns_form.take().is_none() {
                        let form = input(window, cx, "empty for the engine's own");
                        let shown = servers.clone();
                        form.update(cx, |s, cx| s.set_value(shown, window, cx));
                        this.res.dns_form = Some(form);
                    }
                    cx.notify();
                },
            ))
        });
        let net_name = n.name.clone();
        let delete = (!is_default(&n.name)).then(|| {
            button("nd-delete", "Delete", Kind::Danger, engine.is_busy(&key)).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    let name = net_name.clone();
                    this.res_op(
                        key.clone(),
                        window,
                        cx,
                        move |c| c.remove_network(&name, false),
                        |this, (), window, cx| this.go(Route::Page(Page::Networks), window, cx),
                    );
                },
            ))
        });

        let tabs = self.res_tabs(
            cx,
            &[(ResTab::Summary, "Summary"), (ResTab::Inspect, "Inspect")],
        );
        let yes_no = |b: bool| if b { "Yes" } else { "No" }.to_owned();
        let body = if self.res.tab == ResTab::Inspect {
            Self::text_panel(
                cx,
                "net-inspect",
                &self.res.inspect,
                &self.res.inspect_scroll,
                "details",
                format!("{}-inspect.json", n.name),
                None,
            )
        } else {
            let subnets = n
                .subnets
                .iter()
                .map(|s| {
                    if s.gateway.is_empty() {
                        s.subnet.clone()
                    } else {
                        format!("{} (gateway {})", s.subnet, s.gateway)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    card()
                        .flex_none()
                        .child(kv("Name", n.name.clone()))
                        .child(kv("ID", n.id.clone()))
                        .child(kv("Driver", n.driver.clone()))
                        .child(kv("Interface", n.network_interface.clone()))
                        .child(kv(
                            "Subnets",
                            if subnets.is_empty() {
                                "—".into()
                            } else {
                                subnets
                            },
                        ))
                        .child(kv("DNS", yes_no(n.dns_enabled)))
                        .children(n.dns_enabled.then(|| {
                            kv(
                                "DNS servers",
                                if n.network_dns_servers.is_empty() {
                                    "The engine's own".to_owned()
                                } else {
                                    n.network_dns_servers.join(", ")
                                },
                            )
                        }))
                        .child(kv("IPv6", yes_no(n.ipv6_enabled)))
                        .child(kv("Internal", yes_no(n.internal)))
                        .child(kv("Created", fmt::date(&n.created))),
                )
                .child(self.used_by(cx, engine, "network"))
        };
        page(
            &n.name,
            Some(format!("{} network", n.driver)),
            div()
                .flex()
                .gap_2()
                .child(back)
                .children(dns)
                .children(delete),
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .children(self.dns_bar(n, busy, cx))
                .child(tabs)
                .child(body),
        )
    }

    /// The question for the network's DNS servers, while it is open.
    fn dns_bar(&self, network: &Network, busy: bool, cx: &Context<'_, Self>) -> Option<Div> {
        let form = self.res.dns_form.as_ref()?;
        let network = network.clone();
        Some(
            card()
                .flex_none()
                .child(form_field(
                    "DNS servers",
                    "Addresses, separated by commas. Names outside the network are looked up there. Running containers use new servers at once; if you remove all, they go back to the engine's own when one of them restarts.",
                    form,
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button("nd-dns-go", "Apply", Kind::Primary, busy).on_click(
                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.submit_dns(network.clone(), window, cx);
                            }),
                        ))
                        .child(
                            button("nd-dns-cancel", "Cancel", Kind::Subtle, false).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.res.dns_form = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        )
    }

    fn submit_dns(&self, network: Network, window: &Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.res.dns_form else {
            return;
        };
        let servers = match forms::parse_dns(form.read(cx).value().trim()) {
            Ok(servers) => servers,
            Err(e) => return self.toast_error(e, cx),
        };
        let route = self.route.clone();
        self.res_op(
            format!("network:{}", network.name),
            window,
            cx,
            move |c| c.set_network_dns(&network, &servers),
            move |this, (), _, cx| {
                if this.route == route {
                    this.res.dns_form = None;
                }
                cx.notify();
            },
        );
    }

    pub fn network_create(&self, cx: &Context<'_, Self>) -> Div {
        let Some(form) = &self.res.network_form else {
            return page(
                "Create network",
                None,
                div(),
                empty("Nothing to create", ""),
            );
        };
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("net-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.go(Route::Page(Page::Networks), window, cx);
                    },
                )),
            )
            .child(
                button(
                    "net-create-go",
                    "Create network",
                    Kind::Primary,
                    self.engine.read(cx).is_busy("network:create"),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.submit_network_create(window, cx);
                })),
            );
        let toggle =
            |id: &'static str, label: &str, on: bool, f: fn(&mut crate::resources::NetworkForm)| {
                check(id, label, on).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(form) = &mut this.res.network_form {
                        f(form);
                    }
                    cx.notify();
                }))
            };
        page(
            "Create network",
            Some("A virtual network that containers can join".into()),
            actions,
            form_card()
                .child(form_field("Name", "Required.", &form.name))
                .child(form_field(
                    "Driver",
                    "bridge (default), macvlan or ipvlan.",
                    &form.driver,
                ))
                .child(form_field(
                    "Subnet",
                    "CIDR notation. Leave empty to let Podman pick one.",
                    &form.subnet,
                ))
                .child(form_field(
                    "Gateway",
                    "Only with a subnet; defaults to the first address.",
                    &form.gateway,
                ))
                .child(form_field(
                    "DNS servers",
                    "Where names outside the network are looked up. Empty for the engine's own.",
                    &form.dns_servers,
                ))
                .child(form_field(
                    "Labels",
                    "Comma-separated key=value pairs.",
                    &form.labels,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(toggle(
                            "net-dns",
                            "DNS: containers can resolve each other by name",
                            form.dns,
                            |f| f.dns = !f.dns,
                        ))
                        .child(toggle(
                            "net-internal",
                            "Internal: no access to the outside world",
                            form.internal,
                            |f| f.internal = !f.internal,
                        ))
                        .child(toggle("net-ipv6", "Enable IPv6", form.ipv6, |f| {
                            f.ipv6 = !f.ipv6;
                        })),
                ),
        )
    }

    pub fn submit_network_create(&self, window: &Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.res.network_form else {
            return;
        };
        let read = |s: &gpui::Entity<gpui_component::input::InputState>| {
            s.read(cx).value().trim().to_owned()
        };
        let (name, subnet, gateway) = (read(&form.name), read(&form.subnet), read(&form.gateway));
        let checked = (|| {
            if name.is_empty() {
                return Err("Enter a name for the network".to_owned());
            }
            if !subnet.is_empty() && !skie_podman::is_cidr(&subnet) {
                return Err(format!(
                    "“{subnet}” is not a valid subnet (expected CIDR, e.g. 10.89.0.0/24)"
                ));
            }
            if !gateway.is_empty() {
                if subnet.is_empty() {
                    return Err("A gateway needs a subnet".to_owned());
                }
                if gateway.parse::<std::net::IpAddr>().is_err() {
                    return Err(format!("“{gateway}” is not a valid gateway address"));
                }
            }
            let dns_servers = forms::parse_dns(&read(&form.dns_servers))?;
            if !dns_servers.is_empty() && !form.dns {
                return Err("DNS servers need DNS to be on".to_owned());
            }
            forms::parse_env(&read(&form.labels))
                .map(|labels| (labels, dns_servers))
                .map_err(|_err| "Invalid label (expected key=value, comma-separated)".to_owned())
        })();
        let (labels, dns_servers) = match checked {
            Ok(l) => l,
            Err(msg) => {
                self.toast_error(msg, cx);
                return;
            }
        };
        let spec = NetworkSpec {
            name,
            driver: read(&form.driver),
            subnet,
            gateway,
            dns_enabled: form.dns,
            dns_servers,
            internal: form.internal,
            ipv6_enabled: form.ipv6,
            labels,
        };
        self.res_op(
            "network:create",
            window,
            cx,
            move |c| c.create_network(&spec),
            |this, net, window, cx| this.go(Route::Network(net.name), window, cx),
        );
    }
}
