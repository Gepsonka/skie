//! GPUI-side model for the extension host: installed extensions, toast notices, status bar items.

use std::{collections::BTreeMap, path::PathBuf, sync::mpsc::Receiver, time::Duration};

use gpui::{Context, Task};
use skie_extensions::{
    EngineProvider, ExtensionHost, ExtensionInfo, HostEvent, Level, default_extensions_dir,
};

#[derive(Clone, Debug)]
pub struct Notice {
    pub id: u64,
    pub level: Level,
    pub text: String,
}

pub struct Extensions {
    host: ExtensionHost,
    pub dir: PathBuf,
    pub list: Vec<ExtensionInfo>,
    pub notices: Vec<Notice>,
    /// `(extension, item id)` -> text, for visible status bar items.
    pub status_items: BTreeMap<(String, String), String>,
    pub logs: Vec<(String, Level, String)>,
    next_notice: u64,
    _events: Task<()>,
}

impl Extensions {
    pub fn new(engine: EngineProvider, cx: &mut Context<Self>) -> Self {
        let dir = default_extensions_dir();
        let (host, events) = ExtensionHost::start(dir.clone(), engine);
        let task = Self::drain_events(events, cx);
        Self {
            host,
            dir,
            list: Vec::new(),
            notices: Vec::new(),
            status_items: BTreeMap::new(),
            logs: Vec::new(),
            next_notice: 0,
            _events: task,
        }
    }

    /// Polls the host's event channel; cheap (a non-blocking `try_recv` every 150 ms).
    fn drain_events(events: Receiver<HostEvent>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let mut batch = Vec::new();
                while let Ok(ev) = events.try_recv() {
                    batch.push(ev);
                }
                if !batch.is_empty() && this.update(cx, |this, cx| this.handle(batch, cx)).is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
        })
    }

    fn handle(&mut self, events: Vec<HostEvent>, cx: &mut Context<Self>) {
        let mut changed = false;
        for ev in events {
            match ev {
                HostEvent::Message {
                    extension,
                    level,
                    text,
                } => {
                    self.notify(level, format!("{extension}: {text}"));
                }
                HostEvent::Log {
                    extension,
                    level,
                    text,
                } => {
                    self.logs.push((extension, level, text));
                    if self.logs.len() > 500 {
                        self.logs.remove(0);
                    }
                }
                HostEvent::StatusBar {
                    extension,
                    id,
                    text,
                    visible,
                    ..
                } => {
                    if visible {
                        self.status_items.insert((extension, id), text);
                    } else {
                        self.status_items.remove(&(extension, id));
                    }
                }
                HostEvent::OpenExternal { uri } => cx.open_url(&uri),
                HostEvent::Changed => changed = true,
            }
        }
        if changed {
            self.refresh_list(cx);
        }
        cx.notify();
    }

    pub fn notify(&mut self, level: Level, text: String) {
        self.next_notice += 1;
        self.notices.push(Notice {
            id: self.next_notice,
            level,
            text,
        });
    }

    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.notices.retain(|n| n.id != id);
        cx.notify();
    }

    pub fn refresh_list(&mut self, cx: &mut Context<Self>) {
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            let list = cx
                .background_executor()
                .spawn(async move { host.list() })
                .await;
            this.update(cx, |this, cx| {
                this.list = list;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let host = self.host.clone();
        self.status_items.clear();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move { host.reload() })
                .await;
            this.update(cx, |this, cx| this.refresh_list(cx)).ok();
        })
        .detach();
    }

    pub fn run_command(&mut self, extension: String, command: String, cx: &mut Context<Self>) {
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            let result = {
                let (ext, cmd) = (extension.clone(), command.clone());
                cx.background_executor()
                    .spawn(async move { host.execute(&ext, &cmd) })
                    .await
            };
            this.update(cx, |this, cx| {
                if let Err(e) = result {
                    this.notify(Level::Error, format!("{extension}: {command} failed: {e}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}
