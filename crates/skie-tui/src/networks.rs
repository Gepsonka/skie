//! The Networks page: the shared list behaviour plus removing networks.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::Prune;
use skie_podman::models::{Network, parse_rfc3339};

use crate::detail::Tab;
use crate::engine::{Command, Resource};
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, SortKey, dispatch};
use crate::ops::Op;

impl Row for Network {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        [self.name.as_str(), self.driver.as_str()]
            .into_iter()
            .chain(self.subnets.iter().map(|subnet| subnet.subnet.as_str()))
            .any(|field| field.to_lowercase().contains(needle))
    }

    fn sort_columns() -> &'static [&'static str] {
        &["name", "newest", "driver"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        match column {
            1 => SortKey::Number(parse_rfc3339(&self.created).unwrap_or(0).saturating_neg()),
            2 => SortKey::Text(self.driver.to_lowercase()),
            _ => SortKey::Text(self.name.to_lowercase()),
        }
    }
}

/// The subnets as one cell: `10.89.0.0/24, fd00::/64`.
#[must_use]
pub fn format_subnets(network: &Network) -> String {
    network
        .subnets
        .iter()
        .map(|subnet| subnet.subnet.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The enabled options as one cell: `dns, ipv6, internal`.
#[must_use]
pub fn format_flags(network: &Network) -> String {
    [
        (network.dns_enabled, "dns"),
        (network.ipv6_enabled, "ipv6"),
        (network.internal, "internal"),
    ]
    .into_iter()
    .filter_map(|(enabled, name)| enabled.then_some(name))
    .collect::<Vec<_>>()
    .join(", ")
}

/// Handle one key press against the current network list.
pub fn handle_key(list: &mut ListState, key: KeyEvent, all: &[Network]) -> PageKey {
    dispatch(
        list,
        key,
        all,
        |name, _| Command::RemoveNetwork { name },
        Some(Command::Op(Op::Prune(Prune::Networks))),
        own_key,
    )
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Network]) -> PageKey {
    match key.code {
        KeyCode::Char('n') => PageKey::Form(FormKind::Network),
        KeyCode::Char('e') => match list.selected(all) {
            None => PageKey::Handled,
            Some(network) if !network.dns_enabled => PageKey::Refused(format!(
                "{} has DNS turned off, so it has no DNS servers",
                network.name
            )),
            Some(network) => PageKey::Form(FormKind::NetworkDns {
                network: Box::new(network.clone()),
            }),
        },
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Char('P') => {
            list.ask_prune();
            PageKey::Handled
        }
        KeyCode::Enter | KeyCode::Char('v') => open(list, all, Tab::Summary),
        KeyCode::Char('i') => open(list, all, Tab::Inspect),
        _ => PageKey::Ignored,
    }
}

fn open(list: &ListState, all: &[Network], tab: Tab) -> PageKey {
    list.selected(all)
        .map_or(PageKey::Handled, |row| PageKey::Open {
            resource: Resource::Network,
            id: row.name.clone(),
            name: row.name.clone(),
            tab,
        })
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::models::{Network, Subnet};

    use super::{format_flags, format_subnets, handle_key};
    use crate::engine::Command;
    use crate::list::{ListState, Mode, PageKey};
    use crate::ops::Op;
    use skie_podman::Prune;

    fn network(name: &str, subnet: &str) -> Network {
        Network {
            name: name.to_owned(),
            id: format!("id-{name}"),
            driver: "bridge".to_owned(),
            subnets: vec![Subnet {
                subnet: subnet.to_owned(),
                gateway: String::new(),
            }],
            ..Network::default()
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn removal_is_confirmed_and_uses_the_network_name() {
        let all = [
            network("podman", "10.88.0.0/16"),
            network("app", "10.89.0.0/24"),
        ];
        let mut list = ListState::default();
        handle_key(&mut list, key(KeyCode::Char('d')), &all);
        assert!(
            matches!(list.mode(), Mode::ConfirmRemove { .. }),
            "asks first"
        );
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('y')), &all),
            PageKey::Command(Command::RemoveNetwork {
                name: "app".to_owned()
            }),
            "y removes the selected network"
        );
    }

    #[test]
    fn the_filter_matches_subnets() {
        let all = [
            network("podman", "10.88.0.0/16"),
            network("app", "10.89.0.0/24"),
        ];
        let mut list = ListState::default();
        handle_key(&mut list, key(KeyCode::Char('/')), &all);
        for typed in "10.89".chars() {
            handle_key(&mut list, key(KeyCode::Char(typed)), &all);
        }
        assert_eq!(list.visible(&all).len(), 1, "subnet matches");
    }

    #[test]
    fn subnets_and_flags_are_summarised() {
        let mut net = network("app", "10.89.0.0/24");
        assert_eq!(format_subnets(&net), "10.89.0.0/24", "one subnet");
        net.subnets.push(Subnet {
            subnet: "fd00::/64".to_owned(),
            gateway: String::new(),
        });
        assert_eq!(
            format_subnets(&net),
            "10.89.0.0/24, fd00::/64",
            "several subnets"
        );
        assert_eq!(format_flags(&net), "", "no flags");
        net.dns_enabled = true;
        net.internal = true;
        assert_eq!(format_flags(&net), "dns, internal", "enabled flags only");
    }

    #[test]
    fn capital_p_then_y_prunes_unused_networks() {
        let all = [network("app", "10.89.0.0/24")];
        let mut list = ListState::default();
        handle_key(&mut list, key(KeyCode::Char('P')), &all);
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('y')), &all),
            PageKey::Command(Command::Op(Op::Prune(Prune::Networks))),
            "y prunes"
        );
    }

    #[test]
    fn other_keys_are_left_alone() {
        let all = [network("app", "10.89.0.0/24")];
        let mut list = ListState::default();
        for code in ['s', 'x', 'p'] {
            assert_eq!(
                handle_key(&mut list, key(KeyCode::Char(code)), &all),
                PageKey::Ignored,
                "{code}"
            );
        }
    }
}
