//! Container resource usage: a polling store plus the charts that render it.
//!
//! `StatsStore` samples `/libpod/containers/stats?stream=false` every couple of seconds, but only
//! while a page that shows usage (the dashboard or a container's details) is open.

use std::{collections::VecDeque, time::Duration};

use gpui::{Context, Div, Entity, FontWeight, Hsla, Rgba, Task, div, prelude::*, px, rems};
use gpui_component::chart::LineChart;
use skie_podman::stats::{HISTORY_LEN, History, Point, StatsTracker, Totals};

use crate::{
    app::{Page, Route, Skie},
    engine::Engine,
    fmt, theme,
    ui::{card, kv},
};

const POLL_INTERVAL: Duration = Duration::from_secs(2);

pub struct StatsStore {
    pub tracker: StatsTracker,
    /// Engine-wide totals over time, for the dashboard charts.
    pub totals: VecDeque<Totals>,
    pub error: Option<String>,
    active: bool,
    _poll: Task<()>,
}

impl StatsStore {
    pub fn new(engine: Entity<Engine>, cx: &Context<'_, Self>) -> Self {
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let wanted = this.read_with(cx, |this, _| this.active).unwrap_or(false);
                let client = engine.read_with(cx, |e, _| e.client()).ok().flatten();
                if let (true, Some(client)) = (wanted, client) {
                    let report = cx
                        .background_executor()
                        .spawn(async move { client.container_stats(&[]) })
                        .await;
                    let alive = this.update(cx, |this, cx| {
                        // The page may have been closed while the request was in flight.
                        if this.active {
                            this.apply(report.map_err(|e| e.to_string()));
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(POLL_INTERVAL).await;
            }
        });
        Self {
            tracker: StatsTracker::default(),
            totals: VecDeque::new(),
            error: None,
            active: false,
            _poll: poll,
        }
    }

    fn apply(&mut self, report: Result<Vec<skie_podman::stats::RawStats>, String>) {
        match report {
            Ok(raw) => {
                self.error = None;
                self.tracker.update(&raw);
                if self.tracker.totals().containers > 0 || raw.is_empty() {
                    if self.totals.len() == HISTORY_LEN {
                        self.totals.pop_front();
                    }
                    self.totals.push_back(self.tracker.totals());
                }
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Starts or stops sampling. Restarting begins a fresh history, since the gap would otherwise
    /// be averaged into the first point.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<'_, Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            self.tracker = StatsTracker::default();
            self.totals.clear();
            self.error = None;
        }
        cx.notify();
    }
}

/// Does this route show resource usage?
pub const fn route_wants_stats(route: &Route) -> bool {
    matches!(route, Route::Page(Page::Dashboard) | Route::Container(_))
}

fn col(c: Rgba) -> Hsla {
    c.into()
}

/// "12.3%".
fn percent(v: f64) -> String {
    if v < 10.0 {
        format!("{v:.2}%")
    } else {
        format!("{v:.1}%")
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to be non-negative; `as` saturates and drops the fraction of a byte"
)]
fn rate(bps: f64) -> String {
    format!("{}/s", fmt::bytes(bps.max(0.0) as u64))
}

/// Bytes as MiB, for charts.
#[expect(
    clippy::cast_precision_loss,
    reason = "plotted values; memory sizes lose nothing visible above 2^53 bytes"
)]
fn to_mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// One labelled line chart over the last [`HISTORY_LEN`] samples.
fn chart_card(title: &str, headline: String, values: Vec<f64>, color: Hsla) -> Div {
    let n = values.len();
    let data: Vec<(String, f64)> = values
        .into_iter()
        .enumerate()
        .map(|(i, v)| {
            let secs_ago = (n - 1 - i) as u64 * POLL_INTERVAL.as_secs();
            (format!("-{secs_ago}s"), v)
        })
        .collect();
    card()
        .flex_1()
        .min_w(rems(16.25))
        .gap_1()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .justify_between()
                .gap_x_3()
                .map(|d| {
                    if theme::is_neon() {
                        // Pastel neon: a card heading, and the figure in the chart's colour.
                        d.child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.to_owned()),
                        )
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(headline),
                        )
                    } else {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(theme::text_dim())
                                .child(title.to_uppercase()),
                        )
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(headline))
                    }
                }),
        )
        .child(
            div().h(px(130.)).w_full().child(
                LineChart::new(data)
                    .x(|d: &(String, f64)| d.0.clone())
                    .y(|d: &(String, f64)| d.1)
                    .stroke(color)
                    .linear()
                    .tick_margin(15),
            ),
        )
}

fn series(h: &History, f: impl Fn(&Point) -> f64) -> Vec<f64> {
    h.points.iter().map(f).collect()
}

fn waiting() -> Div {
    div()
        .text_sm()
        .text_color(theme::text_faint())
        .child("Collecting samples…")
}

impl Skie {
    /// Keeps the stats poller running only while a page that needs it is showing.
    pub fn sync_stats(&self, cx: &mut Context<'_, Self>) {
        let wanted = route_wants_stats(&self.route);
        self.stats.update(cx, |s, cx| s.set_active(wanted, cx));
    }

    /// CPU / memory / network charts for one container (container details, summary tab).
    #[allow(
        clippy::expect_used,
        reason = "the empty history was filtered out above"
    )]
    pub fn container_stats_panel(&self, id: &str, running: bool, cx: &Context<'_, Self>) -> Div {
        if !running {
            return card().child(
                div()
                    .text_sm()
                    .text_color(theme::text_dim())
                    .child("Resource usage is only available while the container is running."),
            );
        }
        let store = self.stats.read(cx);
        let Some(history) = store.tracker.get(id).filter(|h| h.latest().is_some()) else {
            return card().child(store.error.as_ref().map_or_else(waiting, |e| {
                div()
                    .text_sm()
                    .text_color(theme::red())
                    .child(format!("Couldn't read stats: {e}"))
            }));
        };
        let p = *history.latest().expect("filtered above");
        let mib = |v: &Point| to_mib(v.mem_usage);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .flex_wrap()
                    .child(chart_card(
                        "CPU",
                        percent(p.cpu_percent),
                        series(history, |v| v.cpu_percent),
                        col(theme::accent()),
                    ))
                    .child(chart_card(
                        "Memory",
                        if p.mem_limit > 0 {
                            format!(
                                "{} / {} ({})",
                                fmt::bytes(p.mem_usage),
                                fmt::bytes(p.mem_limit),
                                percent(p.mem_percent())
                            )
                        } else {
                            fmt::bytes(p.mem_usage)
                        },
                        series(history, mib),
                        col(theme::green()),
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .flex_wrap()
                    .child(chart_card(
                        "Network in",
                        rate(p.net_rx_bps),
                        series(history, |v| v.net_rx_bps),
                        col(theme::amber()),
                    ))
                    .child(chart_card(
                        "Network out",
                        rate(p.net_tx_bps),
                        series(history, |v| v.net_tx_bps),
                        col(theme::red()),
                    )),
            )
            .child(
                card()
                    .child(kv("Processes", p.pids.to_string()))
                    .child(kv("Block read", rate(p.block_read_bps)))
                    .child(kv("Block write", rate(p.block_write_bps))),
            )
    }

    /// Engine-wide resource usage for the dashboard.
    pub fn dashboard_usage(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let store = self.stats.read(cx);
        let cpus = f64::from(engine.snapshot.info.host.cpus.max(1));
        let mem_total = engine.snapshot.info.host.mem_total;
        let Some(now) = store.totals.back().copied() else {
            return card()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Resource usage"),
                )
                .child(store.error.as_ref().map_or_else(waiting, |e| {
                    div()
                        .text_sm()
                        .text_color(theme::red())
                        .child(format!("Couldn't read stats: {e}"))
                }));
        };
        let mib = |t: &Totals| to_mib(t.mem_usage);
        let cpu_series: Vec<f64> = store.totals.iter().map(|t| t.cpu_percent / cpus).collect();
        let mem_series: Vec<f64> = store.totals.iter().map(mib).collect();

        // Busiest containers right now.
        let mut top: Vec<(String, Point)> = store
            .tracker
            .containers
            .iter()
            .filter_map(|(id, h)| {
                let name = engine
                    .snapshot
                    .containers
                    .iter()
                    .find(|c| &c.id == id)
                    .map_or_else(|| id.chars().take(12).collect(), |c| c.name().to_owned());
                h.latest().map(|p| (name, *p))
            })
            .collect();
        top.sort_by(|a, b| b.1.cpu_percent.total_cmp(&a.1.cpu_percent));
        let cell = |text: String, w: f32| div().w(px(w)).flex_none().truncate().child(text);

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .flex_wrap()
                    .child(chart_card(
                        "CPU (all containers)",
                        format!(
                            "{} of {} CPUs",
                            percent(now.cpu_percent / cpus),
                            engine.snapshot.info.host.cpus
                        ),
                        cpu_series,
                        col(theme::accent()),
                    ))
                    .child(chart_card(
                        "Memory (all containers)",
                        if mem_total > 0 {
                            format!("{} of {}", fmt::bytes(now.mem_usage), fmt::bytes(mem_total))
                        } else {
                            fmt::bytes(now.mem_usage)
                        },
                        mem_series,
                        col(theme::green()),
                    )),
            )
            .child(
                card()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Busiest containers"),
                    )
                    .children(top.iter().take(5).enumerate().map(|(i, (name, p))| {
                        let neon = theme::is_neon();
                        // Pastel neon: rules between rows, a semibold name, CPU in lavender and
                        // memory in mint (the charts' colours), the rates dimmed.
                        let tint = |d: Div, c| if neon { d.text_color(c) } else { d };
                        div()
                            .flex()
                            .gap_3()
                            .text_sm()
                            .when(neon, |d| {
                                d.py_2().when(i + 1 < top.len().min(5), |d| {
                                    d.border_b_2().border_color(theme::divider())
                                })
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(neon, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(name.clone()),
                            )
                            .child(tint(
                                cell(percent(p.cpu_percent), 80.),
                                theme::accent_text(),
                            ))
                            .child(tint(cell(fmt::bytes(p.mem_usage), 90.), theme::green()))
                            .child(tint(
                                cell(
                                    format!("↓ {}  ↑ {}", rate(p.net_rx_bps), rate(p.net_tx_bps)),
                                    220.,
                                ),
                                theme::text_dim(),
                            ))
                    }))
                    .when(top.is_empty(), |c| {
                        c.child(
                            div()
                                .text_sm()
                                .text_color(theme::text_dim())
                                .child("No running containers."),
                        )
                    }),
            )
    }
}
