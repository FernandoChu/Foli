//! The interactive interface: terminal setup and the event loop.

mod app;
mod editor;
mod help;
mod input;
mod jobs;
mod keys;
#[cfg(test)]
mod tests;
mod theme;
mod view;

use std::io::{self, Stdout, Write, stderr, stdout};
use std::mem::ManuallyDrop;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use crate::config::{Config, Paths};
use crate::error::{Error, Result};
use crate::text::printable;
use app::App;
use keys::KeyMap;

pub(crate) fn valid_bindings(text: &str) -> bool {
    KeyMap::parse(text).is_ok()
}

/// How long to wait for a key before looking at finished jobs and signals.
const TICK: Duration = Duration::from_millis(100);
/// How long to wait for more input before drawing. Crossterm's `use-dev-tty` input source
/// ignores events it has already read when the timeout is zero.
const MORE: Duration = Duration::from_millis(1);
/// How often to look for changes by other processes.
const EXTERNAL: Duration = Duration::from_millis(500);

/// Restores the terminal on every way out, including errors and panics.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        restore();
    }
}

fn restore() {
    let _ = execute!(
        stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
}

/// Print a message after the interface has closed. Unlike `eprintln!`, this does not panic when
/// the terminal is gone, which would abandon the tasks that are still running.
fn report(message: &str) {
    let _ = writeln!(stderr(), "foli: {message}");
}

/// Run until the user quits. Configuration problems are reported before the screen changes.
pub fn run() -> Result<ExitCode> {
    let failed = |error: io::Error| Error::io("cannot use the terminal", &error);
    let paths = Paths::from_env()?;
    let config = Config::load(&paths)?;
    let keys = KeyMap::load(&paths)?;
    let mut app = App::new(paths, config, keys)?;

    let signal = Arc::new(AtomicUsize::new(0));
    for number in [SIGTERM, SIGHUP, SIGINT] {
        signal_hook::flag::register_usize(number, Arc::clone(&signal), number as usize)
            .map_err(failed)?;
    }
    // Show a panic message on the normal screen. Panics in jobs are reported in the interface.
    let interface = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == interface {
            restore();
            previous(info);
        }
    }));

    let result = {
        let _restore = Restore;
        enable_raw_mode()
            .and_then(|()| execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste))
            .and_then(|()| Terminal::new(CrosstermBackend::new(stdout())))
            // Dropping it panics if the terminal is gone. `Restore` shows the cursor instead.
            .map(ManuallyDrop::new)
            .and_then(|mut terminal| event_loop(&mut terminal, &mut app, &signal))
            .map_err(failed)
    };
    // The screen is back to normal, so job panics may print again.
    let _ = std::panic::take_hook();

    app.quit = true;
    app.save_preferences();
    // Late results have no form to return to, so their errors become status messages.
    app.mode = app::Mode::Normal;
    if app.working() > 0 {
        report(&format!("finishing {} task(s)...", app.working()));
        app.status = None;
        while app.wait_for_job(Duration::from_secs(1)) {
            if let Some(status) = app.status.take().filter(|status| status.error) {
                report(&printable(&status.text));
            }
        }
    }
    // A closed terminal sends SIGHUP and also makes drawing fail. The signal is the reason.
    match signal.load(Ordering::Relaxed) {
        0 => result.map(|()| ExitCode::SUCCESS),
        number => Ok(ExitCode::from(128 + number as u8)),
    }
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    signal: &AtomicUsize,
) -> io::Result<()> {
    let mut redraw = true;
    let mut capturing = false;
    let mut size = terminal.size()?;
    let mut checked = Instant::now();
    while !app.quit && signal.load(Ordering::Relaxed) == 0 {
        if redraw {
            // Leave native terminal selection alone outside the library and the editor.
            let editing = matches!(app.mode, app::Mode::Normal | app::Mode::Editor(_));
            if editing != capturing {
                if editing {
                    execute!(stdout(), EnableMouseCapture)?;
                } else {
                    execute!(stdout(), DisableMouseCapture)?;
                }
                capturing = editing;
            }
            terminal.draw(|frame| view::draw(frame, app))?;
            redraw = false;
        }
        if event::poll(TICK)? {
            // Take everything that is waiting, so fast typing draws once.
            loop {
                let event = event::read()?;
                // Motion events are frequent. Only redraw for actions we handle.
                if !matches!(&event, Event::Mouse(m) if matches!(m.kind,
                    MouseEventKind::Moved | MouseEventKind::Drag(_) | MouseEventKind::Up(_)))
                {
                    let geometry_changed = matches!(event, Event::Resize(..) | Event::Mouse(_));
                    app.handle(event);
                    redraw = true;
                    // A second click must use the layout after the first click or resize.
                    if geometry_changed {
                        break;
                    }
                }
                if app.quit || !event::poll(MORE)? {
                    break;
                }
            }
        }
        redraw |= app.poll_jobs();
        // Some pseudo-terminals resize without delivering a resize event.
        // Ratatui recalculates the layout on the next draw.
        let current_size = terminal.size()?;
        if current_size != size {
            size = current_size;
            redraw = true;
        }
        if checked.elapsed() >= EXTERNAL {
            redraw |= app.check_external();
            checked = Instant::now();
        }
    }
    Ok(())
}
