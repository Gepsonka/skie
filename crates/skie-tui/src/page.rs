//! Top-level pages shown in the tab bar.

/// A top-level page, mirroring the sections of the Skie desktop app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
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
}

impl Page {
    /// Every page, in tab-bar order.
    pub const ALL: [Self; 8] = [
        Self::Containers,
        Self::Pods,
        Self::Images,
        Self::Volumes,
        Self::Networks,
        Self::Kubernetes,
        Self::Machines,
        Self::Quadlets,
    ];

    /// The label shown in the tab bar.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Containers => "Containers",
            Self::Pods => "Pods",
            Self::Images => "Images",
            Self::Volumes => "Volumes",
            Self::Networks => "Networks",
            Self::Kubernetes => "Kubernetes",
            Self::Machines => "Machines",
            Self::Quadlets => "Quadlets",
        }
    }

    /// Zero-based position in [`Page::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Containers => 0,
            Self::Pods => 1,
            Self::Images => 2,
            Self::Volumes => 3,
            Self::Networks => 4,
            Self::Kubernetes => 5,
            Self::Machines => 6,
            Self::Quadlets => 7,
        }
    }

    /// The page to the right, wrapping around.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Containers => Self::Pods,
            Self::Pods => Self::Images,
            Self::Images => Self::Volumes,
            Self::Volumes => Self::Networks,
            Self::Networks => Self::Kubernetes,
            Self::Kubernetes => Self::Machines,
            Self::Machines => Self::Quadlets,
            Self::Quadlets => Self::Containers,
        }
    }

    /// The page to the left, wrapping around.
    #[must_use]
    pub const fn previous(self) -> Self {
        match self {
            Self::Containers => Self::Quadlets,
            Self::Quadlets => Self::Machines,
            Self::Machines => Self::Kubernetes,
            Self::Pods => Self::Containers,
            Self::Images => Self::Pods,
            Self::Volumes => Self::Images,
            Self::Networks => Self::Volumes,
            Self::Kubernetes => Self::Networks,
        }
    }

    /// The page behind the one-based shortcut digit (`1` is the first tab).
    #[must_use]
    pub fn from_number(number: u32) -> Option<Self> {
        let position = usize::try_from(number).ok()?.checked_sub(1)?;
        Self::ALL.get(position).copied()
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
        assert_eq!(Page::Quadlets.next(), Page::Containers, "next wraps");
        assert_eq!(
            Page::Containers.previous(),
            Page::Quadlets,
            "previous wraps"
        );
    }

    #[test]
    fn index_matches_position_in_all() {
        for (position, page) in Page::ALL.into_iter().enumerate() {
            assert_eq!(page.index(), position, "index of {page:?}");
        }
    }

    #[test]
    fn from_number_is_one_based_and_bounded() {
        assert_eq!(Page::from_number(1), Some(Page::Containers));
        assert_eq!(Page::from_number(6), Some(Page::Kubernetes));
        assert_eq!(Page::from_number(0), None);
        assert_eq!(Page::from_number(7), Some(Page::Machines));
        assert_eq!(Page::from_number(8), Some(Page::Quadlets));
        assert_eq!(Page::from_number(9), None);
    }
}
