//! Assets compiled into the binary: Skie's own icons, then everything gpui-component ships.
//!
//! The page icons are Lucide icons (ISC licence, see `assets/icons/LICENSE`) that gpui-component's
//! bundled subset lacks. They are served under [`PREFIX`]; any other path goes to
//! `gpui_component_assets`.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// Asset path prefix of Skie's own icons: `skie/icons/<page>.svg`.
pub const PREFIX: &str = "skie/icons/";

const ICONS: &[(&str, &[u8])] = &[
    ("compose", include_bytes!("../assets/icons/compose.svg")),
    (
        "connections",
        include_bytes!("../assets/icons/connections.svg"),
    ),
    (
        "containers",
        include_bytes!("../assets/icons/containers.svg"),
    ),
    ("dashboard", include_bytes!("../assets/icons/dashboard.svg")),
    ("docker", include_bytes!("../assets/icons/docker.svg")),
    (
        "extensions",
        include_bytes!("../assets/icons/extensions.svg"),
    ),
    ("images", include_bytes!("../assets/icons/images.svg")),
    (
        "kubernetes",
        include_bytes!("../assets/icons/kubernetes.svg"),
    ),
    ("machines", include_bytes!("../assets/icons/machines.svg")),
    ("networks", include_bytes!("../assets/icons/networks.svg")),
    ("pods", include_bytes!("../assets/icons/pods.svg")),
    ("quadlets", include_bytes!("../assets/icons/quadlets.svg")),
    (
        "registries",
        include_bytes!("../assets/icons/registries.svg"),
    ),
    ("secrets", include_bytes!("../assets/icons/secrets.svg")),
    ("settings", include_bytes!("../assets/icons/settings.svg")),
    ("tasks", include_bytes!("../assets/icons/tasks.svg")),
    ("tools", include_bytes!("../assets/icons/tools.svg")),
    ("volumes", include_bytes!("../assets/icons/volumes.svg")),
];

/// The path of the icon for a page slug (see `Page::slug`), if Skie has one.
pub fn page_icon(slug: &str) -> Option<SharedString> {
    ICONS
        .iter()
        .any(|(name, _)| *name == slug)
        .then(|| SharedString::from(format!("{PREFIX}{slug}.svg")))
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(file) = path.strip_prefix(PREFIX) {
            let name = file.strip_suffix(".svg").unwrap_or(file);
            return Ok(ICONS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, bytes)| Cow::Borrowed(*bytes)));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> = ICONS
            .iter()
            .map(|(name, _)| SharedString::from(format!("{PREFIX}{name}.svg")))
            .filter(|p| p.starts_with(path))
            .collect();
        out.extend(gpui_component_assets::Assets.list(path)?);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Page;

    #[test]
    fn every_page_has_an_icon_and_it_loads() {
        for page in Page::ALL {
            let path =
                page_icon(page.slug()).unwrap_or_else(|| panic!("no icon for {}", page.slug()));
            let svg = Assets.load(&path).unwrap().unwrap();
            assert!(svg.starts_with(b"<svg"), "{path}");
        }
        assert!(Assets.load("skie/icons/nope.svg").unwrap().is_none());
    }

    #[test]
    fn other_paths_fall_through_to_gpui_component() {
        assert!(Assets.load("icons/search.svg").unwrap().is_some());
        assert!(Assets.list("skie/icons/").unwrap().len() >= Page::ALL.len());
    }
}
