//! Binary entry point: reads the command line, then sets up error reporting, the engine and
//! update threads and the terminal, and runs the app.

use std::process::ExitCode;
use std::sync::mpsc;

use skie_tui::app::App;
use skie_tui::cli::{self, Invocation};
use skie_tui::connections::RemoteConnections;
use skie_tui::engine::Engine;
use skie_tui::event::{self, AppEvent};
use skie_tui::settings::Settings;
use skie_tui::theme;
use skie_tui::update;

fn main() -> color_eyre::Result<ExitCode> {
    // OpenSSH starts this program to ask for the password of an SSH engine.
    if let Some(code) = skie_podman::run_askpass() {
        return Ok(ExitCode::from(code));
    }
    // A previous self-update on Windows leaves the replaced executable behind.
    update::install::remove_old_executable();
    let invocation = match cli::parse(std::env::args().skip(1)) {
        Ok(invocation) => invocation,
        Err(error) => return Ok(fail(&error)),
    };
    match invocation {
        Invocation::Tui => run_tui().map(|()| ExitCode::SUCCESS),
        Invocation::Version => Ok(say(&format!("skie-tui {}", update::CURRENT_VERSION))),
        Invocation::Help => Ok(say(cli::USAGE)),
        Invocation::Update { check_only } => Ok(update_now(check_only)),
        Invocation::UpdateChecks(on) => Ok(set_update_checks(on)),
    }
}

fn run_tui() -> color_eyre::Result<()> {
    // Installed before `ratatui::run`, whose panic hook restores the terminal and then chains
    // to this one, so a panic prints a readable report on a sane screen.
    color_eyre::install()?;

    let (events, inbox) = mpsc::channel();
    let reader = event::spawn_terminal_reader(events.clone());
    let updates = {
        let events = events.clone();
        update::spawn_worker(move |report| events.send(AppEvent::Update(report)).is_ok())
    };
    // Shared with the desktop app. `CONTAINER_HOST` is honoured by the engine discovery itself.
    let path = Settings::path();
    let settings = path.as_deref().map(Settings::load).unwrap_or_default();
    settings.apply();
    theme::set_depth(theme::detect_depth());
    theme::set_palette(theme::for_appearance(&settings.appearance));
    let check_updates = update::Settings::load().check_updates;
    // Never replace an unreadable or newer-version shared file with an empty collection.
    let connections = RemoteConnections::load()
        .map_err(|error| color_eyre::eyre::eyre!("Could not load saved SSH engines: {error}"))?;
    let engine = Engine::spawn(
        settings.socket(),
        Some(skie_extensions::default_extensions_dir()),
        events,
        AppEvent::Engine,
    );
    let mut app = App::new(engine.commands())
        .with_reader(reader)
        .with_updates(updates)
        .with_settings(settings, path, check_updates, update::Settings::path())
        .with_connections(connections);
    if check_updates {
        app.check_for_updates_quietly();
    }

    ratatui::run(|terminal| app.run(terminal, &inbox))?;
    // Dropping the engine stops its threads; do it explicitly now that the UI is gone.
    drop(engine);
    Ok(())
}

/// `skie-tui update [--check]`: the same as `U` in the UI, for a plain terminal or a script.
fn update_now(check_only: bool) -> ExitCode {
    let current = update::CURRENT_VERSION;
    let info = match update::check_for_update(current) {
        Ok(Some(info)) => info,
        Ok(None) => return say(&format!("skie-tui {current} is the latest release")),
        Err(error) => return fail(&error.to_string()),
    };
    print(&format!(
        "skie-tui {} is available ({current} is running): {}",
        info.version, info.url
    ));
    if check_only {
        return ExitCode::SUCCESS;
    }
    let exe = match update::installable() {
        Ok(exe) => exe,
        Err(reason) => return fail(&format!("This copy cannot update itself: {reason}")),
    };
    print(&format!(
        "Downloading and verifying skie-tui {}…",
        info.version
    ));
    match update::apply(&info, &exe) {
        Ok(()) => say(&format!(
            "Installed skie-tui {} at {}",
            info.version,
            exe.display()
        )),
        Err(error) => fail(&error.to_string()),
    }
}

/// `skie-tui update-checks on|off`.
fn set_update_checks(on: bool) -> ExitCode {
    let settings = update::Settings { check_updates: on };
    match settings.save() {
        Ok(()) => say(&format!(
            "Update checks at startup are {} ({})",
            if on { "on" } else { "off" },
            update::Settings::path().display()
        )),
        Err(error) => fail(&format!(
            "Cannot save {}: {error}",
            update::Settings::path().display()
        )),
    }
}

#[expect(
    clippy::print_stdout,
    reason = "command-line output, with no TUI running"
)]
fn print(text: &str) {
    println!("{}", text.trim_end());
}

/// Prints `text` and reports success.
fn say(text: &str) -> ExitCode {
    print(text);
    ExitCode::SUCCESS
}

#[expect(
    clippy::print_stderr,
    reason = "command-line output, with no TUI running"
)]
fn fail(text: &str) -> ExitCode {
    eprintln!("skie-tui: {}", text.trim_end());
    ExitCode::FAILURE
}
