//! The command line: no arguments start the TUI; a few subcommands manage updates.

/// What the command line asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invocation {
    /// Start the terminal UI.
    Tui,
    /// Print the version.
    Version,
    /// Print [`USAGE`].
    Help,
    /// Check for a newer release and, unless `check_only`, install it.
    Update {
        /// Only report whether there is one.
        check_only: bool,
    },
    /// Turn the startup update check on or off (saved in `~/.skie/tui.json`).
    UpdateChecks(bool),
}

/// The help text.
pub const USAGE: &str = "\
Usage: skie-tui [COMMAND]

Without a command, starts the terminal UI.

Commands:
  update               Install the latest release if it is newer (verified before it is used)
  update --check       Only say whether a newer release exists
  update-checks on|off Check for a newer release each time the UI starts (off by default)
  --version, -V        Print the version
  --help, -h           Print this help
";

/// Reads the arguments after the program name.
///
/// # Errors
///
/// The usage problem, when the arguments aren't a known command.
pub fn parse<I, S>(args: I) -> Result<Invocation, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<S> = args.into_iter().collect();
    let words: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    match words.as_slice() {
        [] => Ok(Invocation::Tui),
        ["--version" | "-V"] => Ok(Invocation::Version),
        ["--help" | "-h" | "help"] => Ok(Invocation::Help),
        ["update"] => Ok(Invocation::Update { check_only: false }),
        ["update", "--check"] => Ok(Invocation::Update { check_only: true }),
        ["update-checks", "on"] => Ok(Invocation::UpdateChecks(true)),
        ["update-checks", "off"] => Ok(Invocation::UpdateChecks(false)),
        _ => Err(format!("unknown arguments: {}\n\n{USAGE}", words.join(" "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_read() {
        let none: [&str; 0] = [];
        assert_eq!(parse(none), Ok(Invocation::Tui));
        assert_eq!(parse(["-V"]), Ok(Invocation::Version));
        assert_eq!(parse(["--help"]), Ok(Invocation::Help));
        assert_eq!(
            parse(["update"]),
            Ok(Invocation::Update { check_only: false })
        );
        assert_eq!(
            parse(["update", "--check"]),
            Ok(Invocation::Update { check_only: true })
        );
        assert_eq!(
            parse(["update-checks", "on"]),
            Ok(Invocation::UpdateChecks(true))
        );
        assert_eq!(
            parse(["update-checks", "off"]),
            Ok(Invocation::UpdateChecks(false))
        );
        assert!(parse(["update-checks"]).is_err());
        assert!(parse(["frobnicate"]).unwrap_err().contains("Usage"));
    }
}
