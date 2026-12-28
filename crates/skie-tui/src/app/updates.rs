//! The self-update: `U` and the update thread's reports.

use super::{App, Notice, UpdateStatus};
use crate::update::{Available, UpdateReport, UpdateRequest};

impl App {
    /// Ask for the quiet startup check (the user opted in to it).
    pub fn check_for_updates_quietly(&mut self) {
        if self.request_update(UpdateRequest::Check { explicit: false }) {
            self.update = UpdateStatus::Checking;
        }
    }

    /// Fold a report from the update thread into the state.
    pub fn handle_update(&mut self, report: UpdateReport) {
        match report {
            UpdateReport::Checked { explicit, result } => match result {
                Ok(Some(available)) => {
                    if explicit {
                        self.notice = Some(Notice {
                            text: available_text(&available),
                            is_error: false,
                        });
                    }
                    self.update = UpdateStatus::Available(available);
                }
                Ok(None) => {
                    self.update = UpdateStatus::Idle;
                    if explicit {
                        self.notice = Some(Notice {
                            text: format!(
                                "skie-tui {} is the latest release",
                                crate::update::CURRENT_VERSION
                            ),
                            is_error: false,
                        });
                    }
                }
                // A failed startup check is not worth interrupting anyone for.
                Err(error) => {
                    self.update = UpdateStatus::Idle;
                    if explicit {
                        self.notice = Some(Notice {
                            text: error,
                            is_error: true,
                        });
                    }
                }
            },
            UpdateReport::Installed(Ok(version)) => {
                self.notice = Some(Notice {
                    text: format!(
                        "Installed skie-tui {version}: quit and start it again to use it"
                    ),
                    is_error: false,
                });
                self.update = UpdateStatus::Installed(version);
            }
            UpdateReport::Installed(Err(error)) => {
                self.notice = Some(Notice {
                    text: error,
                    is_error: true,
                });
                if let UpdateStatus::Installing(available) = std::mem::take(&mut self.update) {
                    self.update = UpdateStatus::Available(available);
                }
            }
        }
    }

    /// `U`: check for a newer release, or install the one already found.
    pub(super) fn update_key(&mut self) {
        let notice = match &self.update {
            _ if self.updates.is_none() => {
                Err("Updates are not available in this session".to_owned())
            }
            UpdateStatus::Idle => {
                if self.request_update(UpdateRequest::Check { explicit: true }) {
                    self.update = UpdateStatus::Checking;
                    Ok("Checking for a newer skie-tui…".to_owned())
                } else {
                    Err("The update thread has stopped".to_owned())
                }
            }
            UpdateStatus::Checking => Ok("Still checking for a newer skie-tui…".to_owned()),
            UpdateStatus::Available(available) if available.refusal.is_none() => {
                let available = available.clone();
                self.install_update(available)
            }
            UpdateStatus::Available(available) => Err(format!(
                "skie-tui {} cannot update itself: {}. Get it from {}",
                available.info.version,
                available.refusal.as_deref().unwrap_or_default(),
                available.info.url
            )),
            UpdateStatus::Installing(available) => Ok(format!(
                "Still installing skie-tui {}…",
                available.info.version
            )),
            UpdateStatus::Installed(version) => Ok(format!(
                "skie-tui {version} is installed: quit and start it again to use it"
            )),
        };
        self.notice = Some(match notice {
            Ok(text) => Notice {
                text,
                is_error: false,
            },
            Err(text) => Notice {
                text,
                is_error: true,
            },
        });
    }

    /// Start installing `available`; the notice to show.
    fn install_update(&mut self, available: Available) -> Result<String, String> {
        let version = available.info.version.clone();
        if self.request_update(UpdateRequest::Install(available.info.clone())) {
            self.update = UpdateStatus::Installing(available);
            Ok(format!("Downloading and verifying skie-tui {version}…"))
        } else {
            Err("The update thread has stopped".to_owned())
        }
    }

    /// Hand `request` to the update thread; `false` if there is none (any more).
    fn request_update(&self, request: UpdateRequest) -> bool {
        self.updates
            .as_ref()
            .is_some_and(|updates| updates.send(request).is_ok())
    }
}

/// What to say when a newer release is found.
fn available_text(available: &Available) -> String {
    let version = &available.info.version;
    available.refusal.as_ref().map_or_else(
        || format!("skie-tui {version} is available: press U to install it"),
        |reason| {
            format!(
                "skie-tui {version} is available ({}), but this copy cannot update itself: {reason}",
                available.info.url
            )
        },
    )
}
