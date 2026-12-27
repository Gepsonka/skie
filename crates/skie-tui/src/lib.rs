//! Terminal UI for Skie, a Podman and Kubernetes manager.
//!
//! The crate is split so that everything except terminal setup is testable without a TTY or a
//! running engine:
//!
//! - [`engine`] talks to Podman on background threads and reports back with messages.
//! - [`app`] owns the state and reacts to key presses and engine messages.
//! - [`cli`] reads the command line (the TUI, or the `update` subcommands).
//! - [`containers`] holds the Containers page's selection, filter and prompts.
//! - [`list`] is the selection, filter and prompt state every list page shares; [`containers`],
//!   [`images`], [`pods`], [`volumes`] and [`networks`] add each page's rows and actions.
//! - [`fmt`] formats sizes and ages for display.
//! - [`kube`] is the Kubernetes page's state and [`kube_worker`] the thread that runs `kubectl`.
//! - [`machines`] is the Podman machines page.
//! - [`cluster_worker`] runs Skie's own local Kubernetes cluster for the Kubernetes page.
//! - [`quadlets`] is the Quadlets page's state and [`quadlet_worker`] the thread that runs them.
//! - [`help`] is the key reference behind `?`.
//! - [`form`] is the generic form state and [`forms`] the concrete create/run forms.
//! - [`detail`] holds the views about one thing (logs, summary, inspect …) and [`describe`]
//!   writes their texts.
//! - [`picker`] is the action menu, the command palette and every other choice.
//! - [`ops`] are the operations that can take a while, [`tasks`] the page that lists them.
//! - [`load`] reads what a page needs besides the engine's lists, [`watch`] what is live.
//! - [`compose`], [`secrets`] and [`registries`] are list pages; [`info`] and [`trouble`] write
//!   the pages that are text.
//! - [`extensions`] is the page and what extensions add elsewhere; [`ext_worker`] runs them.
//! - [`local`] is what the app does itself: the editor, the clipboard and the browser
//!   ([`desktop`]), and the [`settings`].
//! - [`editor`] edits text in the user's own editor.
//! - [`ui`] turns that state into widgets; it never mutates anything.
//! - [`event`] merges terminal input and engine reports into one stream.
//! - [`page`] lists the top-level pages the tab bar switches between.
//! - [`update`] checks for newer releases and, when asked, replaces this executable with one.

pub mod app;
pub mod cli;
pub mod cluster_worker;
pub mod compose;
pub mod connections;
pub mod console;
pub mod containers;
pub mod describe;
pub mod desktop;
pub mod detail;
pub mod editor;
pub mod engine;
pub mod event;
pub mod ext_worker;
pub mod extensions;
pub mod fmt;
pub mod form;
pub mod forms;
pub mod help;
pub mod images;
pub mod info;
pub mod kube;
pub mod kube_worker;
pub mod list;
pub mod load;
pub mod local;
pub mod local_cluster;
pub mod machines;
pub mod networks;
pub mod ops;
pub mod page;
pub mod picker;
pub mod pods;
pub mod quadlet_worker;
pub mod quadlets;
pub mod registries;
pub mod secrets;
pub mod settings;
pub mod tasks;
pub mod theme;
pub mod tools;
pub mod trouble;
pub mod ui;
pub mod update;
pub mod volumes;
pub mod watch;
