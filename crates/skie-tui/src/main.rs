//! Binary entry point: sets up error reporting, the engine threads and the terminal, then runs
//! the app.

use std::sync::mpsc;

use skie_tui::app::App;
use skie_tui::engine::Engine;
use skie_tui::event::{self, AppEvent};

fn main() -> color_eyre::Result<()> {
    // Installed before `ratatui::run`, whose panic hook restores the terminal and then chains
    // to this one, so a panic prints a readable report on a sane screen.
    color_eyre::install()?;

    let (events, inbox) = mpsc::channel();
    let reader = event::spawn_terminal_reader(events.clone());
    // `CONTAINER_HOST` is honoured by the engine discovery itself, so no override is needed.
    let engine = Engine::spawn(None, events, AppEvent::Engine);
    let mut app = App::new(engine.commands()).with_reader(reader);

    ratatui::run(|terminal| app.run(terminal, &inbox))?;
    // Dropping the engine stops its threads; do it explicitly now that the UI is gone.
    drop(engine);
    Ok(())
}
