mod app;
mod book;
mod config;
mod library;
mod reader;
mod theme;

use std::io;

use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};

struct TerminalGuard {
    raw_mode: bool,
    alternate_screen: bool,
    mouse_capture: bool,
}

impl TerminalGuard {
    fn new() -> Self {
        Self {
            raw_mode: true,
            alternate_screen: false,
            mouse_capture: false,
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.mouse_capture {
            let _ = execute!(stdout, DisableMouseCapture);
        }
        if self.alternate_screen {
            let _ = execute!(stdout, LeaveAlternateScreen);
        }
        if self.raw_mode {
            let _ = disable_raw_mode();
        }
    }
}

fn main() -> io::Result<()> {
    let first_arg = std::env::args().nth(1);
    match first_arg.as_deref() {
        Some("--version") | Some("-V") => {
            println!("books {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--help") | Some("-h") => {
            println!("Uso: books [ruta | --discover | --version | --help]");
            return Ok(());
        }
        Some("--discover") => {
            return library::roots::discover_and_print();
        }
        _ => {}
    }

    enable_raw_mode()?;
    let mut guard = TerminalGuard::new();
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    guard.alternate_screen = true;
    execute!(stdout, EnableMouseCapture)?;
    guard.mouse_capture = true;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

    app::run(&mut terminal, first_arg)
}
