//! Top-level pages, in the order of the sidebar.

/// A top-level page, mirroring the sections of the Skie desktop app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    /// What is there and how busy it is.
    Dashboard,
    /// Running and stopped containers.
    #[default]
    Containers,
    /// Podman pods.
    Pods,
    /// Local images.
    Images,
    /// Named volumes.
    Volumes,
    /// Container networks.
    Networks,
    /// Kubernetes clusters and workloads.
    Kubernetes,
    /// Podman machines (the VMs Podman runs in on macOS and Windows).
    Machines,
    /// Quadlets: containers and friends run as systemd services.
    Quadlets,
    /// Compose projects.
    Compose,
    /// Saved SSH Podman engines.
    Connections,
    /// Podman secrets.
    Secrets,
    /// Registries with a saved login.
    Registries,
    /// Who answers `docker` commands.
    Docker,
    /// The command line programs Skie uses.
    Tools,
    /// Why Podman cannot be reached.
    Troubleshooting,
    /// What is running and what was run.
    Tasks,
    /// Programs that add to Skie.
    Extensions,
    /// Settings, shared with the desktop app.
    Settings,
}

impl Page {
    /// Every page, in display order.
    pub const ALL: [Self; 19] = [
        Self::Dashboard,
        Self::Containers,
        Self::Pods,
        Self::Images,
        Self::Volumes,
        Self::Networks,
        Self::Kubernetes,
        Self::Machines,
        Self::Quadlets,
        Self::Compose,
        Self::Connections,
        Self::Secrets,
        Self::Registries,
        Self::Docker,
        Self::Tools,
        Self::Troubleshooting,
        Self::Tasks,
        Self::Extensions,
        Self::Settings,
    ];

    /// The label shown in the sidebar.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Containers => "Containers",
            Self::Pods => "Pods",
            Self::Images => "Images",
            Self::Volumes => "Volumes",
            Self::Networks => "Networks",
            Self::Kubernetes => "Kubernetes",
            Self::Machines => "Machines",
            Self::Quadlets => "Quadlets",
            Self::Compose => "Compose",
            Self::Connections => "Connections",
            Self::Secrets => "Secrets",
            Self::Registries => "Registries",
            Self::Docker => "Docker",
            Self::Tools => "Tools",
            Self::Troubleshooting => "Troubleshooting",
            Self::Tasks => "Tasks",
            Self::Extensions => "Extensions",
            Self::Settings => "Settings",
        }
    }

    /// The name used in the settings file.
    #[must_use]
    pub fn slug(self) -> String {
        self.title().to_lowercase()
    }

    /// The page with this [`Page::slug`].
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|page| page.slug() == slug)
    }

    /// Position in [`Page::ALL`].
    #[must_use]
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|page| *page == self)
            .unwrap_or_default()
    }

    /// The page after this one, wrapping around.
    #[must_use]
    pub fn next(self) -> Self {
        Self::ALL
            .get(self.index().saturating_add(1))
            .or_else(|| Self::ALL.first())
            .copied()
            .unwrap_or_default()
    }

    /// The page before this one, wrapping around.
    #[must_use]
    pub fn previous(self) -> Self {
        self.index()
            .checked_sub(1)
            .and_then(|index| Self::ALL.get(index))
            .or_else(|| Self::ALL.last())
            .copied()
            .unwrap_or_default()
    }

    /// The digit that opens this page, for the first ten.
    #[must_use]
    pub fn digit(self) -> Option<char> {
        char::from_digit(u32::try_from(self.index()).ok()?, 10)
    }

    /// The page behind a shortcut digit.
    #[must_use]
    pub fn from_digit(digit: u32) -> Option<Self> {
        Self::ALL.get(usize::try_from(digit).ok()?).copied()
    }

    /// Whether the page shows what the engine has, and so has nothing to show without one.
    #[must_use]
    pub const fn needs_engine(self) -> bool {
        matches!(
            self,
            Self::Containers
                | Self::Pods
                | Self::Images
                | Self::Volumes
                | Self::Networks
                | Self::Compose
                | Self::Secrets
        )
    }
}

#[cfg(test)]
mod tests {
    use super::Page;

    #[test]
    fn next_and_previous_wrap_and_invert() {
        for page in Page::ALL {
            assert_eq!(page.next().previous(), page, "next/previous must invert");
            assert_eq!(page.previous().next(), page, "previous/next must invert");
        }
        assert_eq!(Page::Settings.next(), Page::Dashboard, "next wraps");
        assert_eq!(Page::Dashboard.previous(), Page::Settings, "previous wraps");
    }

    #[test]
    fn digits_open_the_first_ten_pages() {
        assert_eq!(Page::from_digit(0), Some(Page::Dashboard));
        assert_eq!(Page::from_digit(1), Some(Page::Containers));
        assert_eq!(Page::from_digit(7), Some(Page::Machines));
        assert_eq!(Page::from_digit(9), Some(Page::Compose));
        assert_eq!(Page::Machines.digit(), Some('7'));
        assert_eq!(Page::Secrets.digit(), None, "reached with : or Tab");
    }

    #[test]
    fn slugs_name_one_page_each() {
        for page in Page::ALL {
            assert_eq!(Page::from_slug(&page.slug()), Some(page));
        }
        assert_eq!(Page::from_slug(""), None);
    }
}
