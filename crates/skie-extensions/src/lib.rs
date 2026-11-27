//! Extension host for Skie.
//!
//! Extensions are Podman Desktop-style JavaScript packages (a `package.json` plus a CommonJS
//! entry point exporting `activate`/`deactivate`) that run in QuickJS, one isolated context per
//! extension, on a dedicated host thread. They talk to Skie through a compatible subset of the
//! `@podman-desktop/api` module. WASM extensions are planned as a second extension kind.

mod host;
mod manifest;

pub use host::{
    CommandInfo, EngineProvider, ExtState, ExtensionHost, ExtensionInfo, HostEvent, Level,
    default_extensions_dir,
};
pub use manifest::{CommandContribution, Manifest};
