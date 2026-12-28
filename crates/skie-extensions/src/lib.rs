//! Extension host for Skie.
//!
//! Extensions are Podman Desktop-style packages (a `package.json` plus either a `CommonJS` entry point
//! exporting `activate`/`deactivate` or a WebAssembly component) run on a dedicated host thread.
//! JavaScript extensions run in `QuickJS`, one isolated context each, against a compatible subset of
//! the `@podman-desktop/api` module; WASM extensions run in wasmtime (see the `skie-wasm` crate).
//! Both kinds share one native bridge, so they see the same commands, window, engine,
//! configuration and provider APIs.

mod bridge;
mod checks;
mod host;
pub mod install;
mod listing;
mod manifest;
pub(crate) mod services;
mod state;
pub mod when;

pub use bridge::{ConnectionInfo, ProviderInfo, RegistrySuggestion};
pub use checks::{ImageCheck, ImageReport, Severity};
pub use host::{
    CommandInfo, ConfigField, ConfigKind, EngineProvider, ExtState, ExtensionHost, ExtensionInfo,
    HostEvent, Level, MenuInfo, default_extensions_dir,
};
pub use listing::{
    ProvidedLogin, RegistryProvider, SuggestedRegistry, image_checkers, menu_items, parse_setting,
    provided_logins, providers, registry_providers, setting_text, suggested_registries,
};
pub use manifest::{
    CommandContribution, ConfigProperty, ConfigSection, Kind, Manifest, MenuContribution,
};
pub use services::{Account, ImageChecker, RegistryLogins, SignIn, Wanted};
pub use state::STATE_FILE;
