//! The terminal in full-screen mode: raw mode, the alternate screen, paste and
//! click reporting. Restored on drop.

use std::io::{self, Stdout, Write};

use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

pub struct Screen {
    pub terminal: Terminal<CrosstermBackend<Stdout>>,
}

fn enter() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
    // Clicks and drags (with SGR coordinates); the wheel scrolls the console. Mode 1002
    // reports pointer moves only while a button is held, so the shell is not flooded.
    print!("\x1b[?1002h\x1b[?1006h");
    // Where the terminal can tell Cmd+C from Ctrl+C, it says so.
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
        execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    io::stdout().flush()
}

/// Gives the terminal back as it was.
pub fn leave() {
    print!("\x1b[?1006l\x1b[?1002l");
    let _ = execute!(
        io::stdout(),
        PopKeyboardEnhancementFlags,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
}

impl Screen {
    pub fn new() -> io::Result<Self> {
        enter()?;
        let terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        Ok(Self { terminal })
    }

    /// Runs `f` on the plain terminal, for programs that draw on their own.
    pub fn suspended<T>(&mut self, f: impl FnOnce() -> T) -> T {
        leave();
        let result = f();
        let _ = enter();
        let _ = self.terminal.clear();
        result
    }

    /// Hands the cleared screen to code that draws inline (the connect wizard,
    /// the safeguard modals), then takes it back.
    pub fn inline<T>(&mut self, f: impl FnOnce() -> T) -> T {
        let _ = execute!(io::stdout(), Clear(ClearType::All), MoveTo(0, 0), Show);
        let result = f();
        let _ = enable_raw_mode();
        let _ = self.terminal.clear();
        result
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        leave();
    }
}
