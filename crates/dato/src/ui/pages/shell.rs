//! The interactive shell: a full-screen app with the editor, the results of
//! past statements and the console, wired to the session that runs them.

use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::widgets::Paragraph;

use crate::client::ResultSet;
use crate::editor::external;
use crate::paths;
use crate::refresh;
use crate::render::stacked_table;
use crate::server::Server;
use crate::tui::session::{Output, PromptInfo, Session};
use crate::tui::{self, interrupt};
use crate::ui::atoms::{InputHistory, Panel, ansi, browser};
use crate::ui::molecules::{Edit, Scope};
use crate::ui::organisms::{
    CellKey, CellModal, ConsoleKey, ConsolePanel, CopyKey, CopyMenu, EditorPanel, Entry, FilterKey,
    FilterModal, REPO_URL, ResultsKey, ResultsPanel, StatusBar, draw_quit_dialog, is_boxed_table,
};
use crate::ui::screen::{Screen, leave};
use crate::ui::templates::shell_layout;

/// Whether the text is a command, run in the console, and not a statement.
fn is_command(text: &str) -> bool {
    text.trim_start().starts_with('\\')
}

/// Runs the interactive shell until the user quits. Returns the process exit code.
pub fn run(session: Session) -> i32 {
    interrupt::install();
    let mut screen = match Screen::new() {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "{}",
                tui::error_line(format!("cannot start the shell: {e}"), true)
            );
            return 1;
        }
    };
    let mut page = ShellPage::new(session);
    match page.event_loop(&mut screen) {
        Ok(()) => 0,
        Err(e) => {
            drop(screen);
            eprintln!("{}", tui::error_line(e, tui::use_color()));
            1
        }
    }
}

/// A `SELECT` rerun on a fixed interval by `\\refresh`.
struct Refresh {
    every: Duration,
    next: Instant,
    sql: String,
    /// The connection it was started on.
    server: Server,
}

struct ShellPage {
    session: Session,
    /// Set by `\\refresh`.
    refresh: Option<Refresh>,
    /// The last statement the user ran, which `\\refresh` repeats.
    last_statement: Option<String>,
    /// The statement being run is a refresh: it runs read-only.
    refreshing: bool,
    results: ResultsPanel,
    editor: EditorPanel,
    console: ConsolePanel,
    /// A cell opened to be read in full.
    cell: Option<CellModal>,
    /// The formats to copy every row in.
    copy_menu: Option<CopyMenu>,
    /// A filter by a cell, waiting to be confirmed.
    filter: Option<FilterModal>,
    focus: Panel,
    running: bool,
    /// The editor takes the whole screen.
    fullscreen: bool,
    /// Asked whether to quit, after a first Ctrl-C.
    confirm_quit: bool,
    /// Shown in the footer until the next key.
    notice: Option<String>,
    /// A page is being read; nothing else may start meanwhile.
    loading: bool,
    /// What is being run is a command: its output goes to the console.
    to_console: bool,
    /// Where the link to contribute was drawn.
    link: Rect,
}

impl ShellPage {
    fn new(session: Session) -> Self {
        let statements = InputHistory::load_where(paths::history_file(), |e| !is_command(e));
        let commands = InputHistory::load_where(paths::history_file(), is_command);
        let mut page = Self {
            session,
            refresh: None,
            last_statement: None,
            refreshing: false,
            results: ResultsPanel::default(),
            editor: EditorPanel::new(statements),
            console: ConsolePanel::new(commands),
            cell: None,
            filter: None,
            copy_menu: None,
            focus: Panel::Editor,
            running: false,
            fullscreen: false,
            confirm_quit: false,
            notice: None,
            loading: false,
            to_console: false,
            link: Rect::default(),
        };
        page.log_loaded();
        page
    }

    fn server(&self) -> Server {
        *self.session.dialect().read().unwrap()
    }

    fn event_loop(&mut self, screen: &mut Screen) -> io::Result<()> {
        loop {
            screen.terminal.draw(|f| self.draw(f))?;
            // Wait for input, but no longer than the next refresh.
            let input = match self.refresh.as_ref() {
                Some(r) if !event::poll(r.next.saturating_duration_since(Instant::now()))? => None,
                _ => Some(event::read()?),
            };
            let quit = match input {
                None => self.tick(screen),
                Some(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                    self.on_key(screen, key)
                }
                Some(Event::Paste(text)) => {
                    self.focus = Panel::Editor;
                    self.editor.editor.paste(&text);
                    false
                }
                Some(Event::Mouse(m)) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                    self.click(Position::new(m.column, m.row));
                    false
                }
                // Dragging over the query selects it.
                Some(Event::Mouse(m))
                    if m.kind == MouseEventKind::Drag(MouseButton::Left)
                        && self.focus == Panel::Editor
                        && self.cell.is_none()
                        && self.filter.is_none() =>
                {
                    if let Some(at) = self.editor.offset_at(Position::new(m.column, m.row)) {
                        self.editor.editor.buffer.move_to(at, true);
                        self.editor.editor.menu = None;
                    }
                    false
                }
                Some(Event::Mouse(m))
                    if matches!(
                        m.kind,
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                    ) && self.cell.is_none()
                        && self.filter.is_none()
                        && self.console.area.contains(Position::new(m.column, m.row)) =>
                {
                    let up = m.kind == MouseEventKind::ScrollUp;
                    self.console.scroll_by(if up { 3 } else { -3 });
                    false
                }
                _ => false,
            };
            if quit {
                return Ok(());
            }
        }
    }

    /// Reruns the `\\refresh` statement. Returns whether to quit.
    fn tick(&mut self, screen: &mut Screen) -> bool {
        let Some(refresh) = self.refresh.as_mut() else {
            return false;
        };
        // Not under a dialog: try again a moment later.
        if self.cell.is_some()
            || self.filter.is_some()
            || self.copy_menu.is_some()
            || self.confirm_quit
            || self.loading
        {
            refresh.next = Instant::now() + Duration::from_millis(250);
            return false;
        }
        let (sql, every, started_on) = (refresh.sql.clone(), refresh.every, refresh.server);
        if !self.session.is_connected() || self.server() != started_on {
            self.refresh = None;
            self.notice = Some("Refresh stopped: the connection changed".into());
            return false;
        }
        // The new result takes the place of the last one.
        if self.results.groups.last().is_some_and(|g| g.sql == sql) {
            self.results.groups.pop();
        }
        let focus = self.focus;
        let started = Instant::now();
        self.refreshing = true;
        let quit = self.run_text(screen, sql, false, false);
        self.refreshing = false;
        let took = started.elapsed();
        self.focus = focus;
        let failed = self
            .results
            .groups
            .last()
            .is_some_and(|g| g.entries.iter().any(|e| matches!(e, Entry::Error(_))));
        if failed {
            self.refresh = None;
            self.notice = Some("Refresh stopped: the SELECT failed".into());
        } else if let Some(refresh) = self.refresh.as_mut() {
            // Counted from the end, so slow queries never pile up.
            refresh.next = Instant::now() + every;
            if took > every {
                self.push_warning(format!(
                    "\u{26a0} refresh: the SELECT took {}, longer than the interval ({}); \
                     use a longer interval or \\refresh_stop",
                    refresh::show(took),
                    refresh::show(every)
                ));
            } else if took * 2 > every {
                self.push_warning(format!(
                    "\u{26a0} refresh: the SELECT took {}, over half of the interval ({}); \
                     it may be too expensive to repeat",
                    refresh::show(took),
                    refresh::show(every)
                ));
            }
        }
        quit
    }

    fn push_warning(&mut self, text: String) {
        self.results
            .push(Entry::Text(format!("\x1b[33m{text}\x1b[0m")));
    }

    /// Starts repeating the last statement, if it is a `SELECT`.
    fn start_refresh(&mut self, every: Duration) {
        let server = self.server();
        let sql = match self.last_statement.as_deref() {
            Some(s) if refresh::is_refreshable(s, server) => s.to_string(),
            Some(_) => {
                self.push(Entry::Error(
                    if server == Server::MongoDb {
                        "\\refresh only repeats a find; the last statement is not one"
                    } else {
                        "\\refresh only repeats a SELECT; the last statement is not one"
                    }
                    .into(),
                ));
                return;
            }
            None => {
                self.push(Entry::Error(
                    "run a SELECT (or find) first, then \\refresh".into(),
                ));
                return;
            }
        };
        self.push(Entry::Text(format!(
            "Refreshing every {} (\\refresh_stop to stop)",
            refresh::show(every)
        )));
        self.refresh = Some(Refresh {
            every,
            next: Instant::now() + every,
            sql,
            server,
        });
    }

    fn close_menus(&mut self) {
        self.editor.editor.menu = None;
        self.console.editor.menu = None;
    }

    /// A left click: focuses the panel under it, and selects the row there.
    fn click(&mut self, at: Position) {
        if self.cell.is_some() || self.filter.is_some() {
            return;
        }
        if self.link.contains(at) {
            browser::open(REPO_URL);
        } else if self.console.area.contains(at) {
            self.focus = Panel::Console;
            self.close_menus();
        } else if self.editor.area.contains(at) {
            self.focus = Panel::Editor;
            // A click puts the cursor there and drops any selection.
            if let Some(offset) = self.editor.offset_at(at) {
                self.editor.editor.buffer.move_to(offset, false);
                self.editor.editor.menu = None;
            }
        } else if self.results.area.contains(at) {
            self.focus = Panel::Results;
            self.close_menus();
            self.results.click(at.y);
        }
    }

    // ---- drawing ----

    fn draw(&mut self, f: &mut Frame) {
        let areas = shell_layout(f.area(), self.focus, self.fullscreen);
        self.draw_header(f, areas.header);
        let server = self.server();
        match (areas.console, areas.results) {
            (Some(console), Some(results)) => {
                self.results
                    .draw(f, results, self.focus == Panel::Results, self.loading);
                self.console
                    .draw(f, console, self.focus == Panel::Console, server);
                self.editor
                    .draw(f, areas.editor, self.focus == Panel::Editor, false, server);
                if self.focus == Panel::Console {
                    self.console.draw_menu(f);
                } else {
                    self.editor.draw_menu(f);
                }
            }
            _ => {
                // The other panels are not on screen, so not under a click.
                self.results.area = Rect::default();
                self.console.area = Rect::default();
                self.editor
                    .draw(f, areas.editor, self.focus == Panel::Editor, true, server);
                self.editor.draw_menu(f);
            }
        }
        self.link = StatusBar {
            notice: self.notice.as_deref(),
            cell_hint: self
                .cell
                .as_ref()
                .map(CellModal::hint)
                .or_else(|| self.copy_menu.as_ref().map(|m| m.hint().to_string()))
                .or_else(|| self.filter.as_ref().map(|f| f.hint().to_string())),
            running: self.running,
            focus: self.focus,
            wrapped: self.results.wrapped,
        }
        .draw(f, areas.footer);
        if let Some(cell) = &mut self.cell {
            cell.draw(f);
        }
        if let Some(menu) = &self.copy_menu {
            menu.draw(f);
        }
        if let Some(filter) = &self.filter {
            filter.draw(f);
        }
        if self.confirm_quit {
            draw_quit_dialog(f);
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let info: PromptInfo = self.session.prompt_info();
        let text = tui::prompt_left(&info);
        let line = ansi::parse(&text).into_iter().next().unwrap_or_default();
        f.render_widget(Paragraph::new(line), area);
    }

    // ---- keys ----

    /// Returns whether to quit.
    fn on_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        self.notice = None;
        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if self.confirm_quit {
            match key.code {
                _ if ctrl_c => {
                    // Second time: leave now, without closing the connection.
                    leave();
                    std::process::exit(130);
                }
                KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                    let _ = self.session.handle("\\disconnect");
                    return true;
                }
                KeyCode::Esc | KeyCode::Char('n' | 'N') => self.confirm_quit = false,
                _ => {}
            }
            return false;
        }
        if let Some(menu) = self.copy_menu.as_mut()
            && !ctrl_c
        {
            match menu.on_key(key) {
                CopyKey::Keep => {}
                CopyKey::Cancel => self.copy_menu = None,
                CopyKey::Pick(format) => {
                    self.copy_menu = None;
                    self.notice = Some(self.results.copy_all(format, self.server()));
                }
            }
            return false;
        }
        if let Some(filter) = self.filter.as_mut()
            && !ctrl_c
        {
            match filter.on_key(key) {
                FilterKey::Keep => {}
                FilterKey::Cancel => self.filter = None,
                FilterKey::Run(sql) => {
                    self.filter = None;
                    return self.run_text(screen, sql, false, false);
                }
            }
            return false;
        }
        if let Some(cell) = self.cell.as_mut()
            && !ctrl_c
        {
            match cell.on_key(key) {
                CellKey::Close => self.cell = None,
                CellKey::Copied => self.notice = Some("Copied the cell".into()),
                CellKey::Goto(sql) => {
                    // Run it, leaving the editor as the user wrote it.
                    self.cell = None;
                    return self.run_text(screen, sql, false, false);
                }
                CellKey::Keep => {}
            }
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && let KeyCode::Char(c @ '1'..='3') = key.code
        {
            self.focus_panel(c);
            return false;
        }
        if ctrl_c {
            self.confirm_quit = true;
            self.close_menus();
            return false;
        }
        match self.focus {
            Panel::Editor => self.on_editor_key(screen, key),
            Panel::Results => self.on_results_key(screen, key),
            Panel::Console => self.on_console_key(screen, key),
        }
    }

    fn focus_panel(&mut self, digit: char) {
        self.close_menus();
        if let Some(panel) = Panel::from_digit(digit) {
            self.focus = panel;
        }
        if self.focus != Panel::Editor {
            self.fullscreen = false;
        }
    }

    fn on_editor_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let edit = {
            let cache = self.session.schema();
            let cache = cache.read().unwrap();
            self.editor.editor.on_key(key, &cache, Scope::Sql)
        };
        match edit {
            Edit::Done => {}
            Edit::Run => return self.submit(screen),
            Edit::External => self.open_external(screen),
            Edit::Fullscreen => self.fullscreen = !self.fullscreen,
            Edit::ClearResults => self.results.clear(),
            Edit::Escape => {
                if self.fullscreen {
                    self.fullscreen = false;
                } else {
                    self.focus = Panel::Results;
                }
            }
            Edit::Page(down) => self.results.page(down),
        }
        false
    }

    fn on_console_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        let pressed = {
            let cache = self.session.schema();
            let cache = cache.read().unwrap();
            self.console.on_key(key, &cache)
        };
        match pressed {
            ConsoleKey::Done => {}
            ConsoleKey::Run(text) => return self.run_text(screen, text, true, true),
            ConsoleKey::Escape => self.focus = Panel::Results,
            ConsoleKey::ClearResults => self.results.clear(),
        }
        false
    }

    fn on_results_key(&mut self, screen: &mut Screen, key: KeyEvent) -> bool {
        match self.results.on_key(key) {
            ResultsKey::Done => {}
            ResultsKey::Focus(c) => self.focus_panel(c),
            ResultsKey::Editor => self.focus = Panel::Editor,
            ResultsKey::Turn(next) => self.turn(screen, next),
            ResultsKey::Open(cell) => self.cell = Some(*cell),
            ResultsKey::Notice(text) => self.notice = Some(text),
            ResultsKey::CopyAll => self.copy_menu = Some(CopyMenu::default()),
            ResultsKey::Filter(now) => return self.filter_by_cell(screen, now),
        }
        false
    }

    /// Filters the table behind the shown result by the selected cell: runs
    /// the statement at once, or asks first.
    fn filter_by_cell(&mut self, screen: &mut Screen, now: bool) -> bool {
        let server = self.server();
        let built = self
            .results
            .selected()
            .map(|(sql, set, row, col)| FilterModal::new(server, sql, set, row, col));
        match built {
            None => {}
            Some(Err(why)) => self.notice = Some(why),
            Some(Ok(modal)) if now => {
                return self.run_text(screen, modal.statement(), false, false);
            }
            Some(Ok(modal)) => self.filter = Some(modal),
        }
        false
    }

    fn open_external(&mut self, screen: &mut Screen) {
        let current = self.editor.editor.buffer.text().to_string();
        match screen.suspended(|| external::edit(&current)) {
            Ok(text) => self.editor.editor.buffer.set(&text),
            Err(e) => self.push(Entry::Error(format!("cannot run editor: {e}"))),
        }
        self.editor.editor.menu = None;
    }

    // ---- running statements ----

    /// Adds to the newest result, or to what the command running printed.
    fn push(&mut self, entry: Entry) {
        if self.to_console {
            self.console.print(entry.into_lines());
        } else {
            self.results.push(entry);
        }
    }

    /// Runs the editor's statement. Returns whether to quit.
    fn submit(&mut self, screen: &mut Screen) -> bool {
        // Highlighted text runs on its own; otherwise everything in the editor.
        let selected = self
            .editor
            .editor
            .buffer
            .selected_text()
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string);
        let text = selected
            .clone()
            .unwrap_or_else(|| self.editor.editor.buffer.text().to_string());
        self.editor.editor.menu = None;
        if text.trim().is_empty() {
            self.editor.editor.buffer.clear();
            return false;
        }
        if let Some(rest) = external::strip_edit_suffix(&text) {
            let rest = rest.trim_end().to_string();
            match screen.suspended(|| external::edit(&rest)) {
                Ok(edited) => self.editor.editor.buffer.set(&edited),
                Err(e) => self.push(Entry::Error(format!("cannot run editor: {e}"))),
            }
            return false;
        }
        // The statement stays in the panel to be edited and run again.
        let command = is_command(&text);
        self.run_text(screen, text, command, true)
    }

    /// Runs a statement or command and shows what came back. Returns whether
    /// to quit.
    fn run_text(&mut self, screen: &mut Screen, text: String, command: bool, typed: bool) -> bool {
        // Only what the user wrote is kept to be recalled; statements the shell
        // makes up (following a foreign key) are listed in the console only.
        if typed {
            if command {
                self.console.editor.history.push(&text);
            } else {
                self.editor.editor.history.push(&text);
            }
        }
        // A command is listed as typed. A statement is listed once it has run,
        // as what was sent to the server, which can differ from what was typed.
        if command {
            self.console.record(&text, command);
        }
        // A command shows in the console; only a statement starts a result.
        self.to_console = command;
        if !command {
            self.results.begin(text.clone());
        }
        self.fullscreen = false;
        // Only what the user typed can be refreshed, not what the shell made up.
        if typed && !command {
            self.last_statement = Some(text.clone());
        }

        self.running = true;
        let _ = screen.terminal.draw(|f| self.draw(f));
        // Raw mode would turn Ctrl-C into a key nobody reads while the
        // statement runs; cooked mode delivers it as SIGINT.
        let _ = disable_raw_mode();
        let outputs = if self.refreshing {
            self.session.handle_read_only(&text)
        } else {
            self.session.handle(&text)
        };
        let _ = enable_raw_mode();
        self.log_sent();
        while event::poll(Duration::ZERO).unwrap_or(false) {
            let _ = event::read();
        }
        self.running = false;
        // Look at what came back.
        self.focus = if command {
            Panel::Console
        } else {
            Panel::Results
        };
        let quit = self.apply(screen, outputs);
        self.to_console = false;
        quit
    }

    /// Shows what a statement produced. Returns whether to quit.
    fn apply(&mut self, screen: &mut Screen, outputs: Vec<Output>) -> bool {
        let mut quit = false;
        // The rows behind the tables, when they line up with them one to one.
        let tables = outputs
            .iter()
            .filter(|o| matches!(o, Output::Text(_) | Output::Page(_)))
            .count();
        let mut sets = self.session.take_sets().into_iter();
        let paired = |n: usize, sets: &mut std::vec::IntoIter<ResultSet>| {
            (sets.len() == n).then(|| sets.next()).flatten()
        };
        let mut left = tables;
        for output in outputs {
            match output {
                Output::Text(t) if is_boxed_table(&t) => {
                    let set = paired(left, &mut sets);
                    left = left.saturating_sub(1);
                    let text = set.as_ref().map_or(t, |s| stacked_table(s, true));
                    self.push(Entry::Table {
                        text,
                        page: None,
                        set,
                    })
                }
                Output::Text(t) => {
                    left = left.saturating_sub(1);
                    sets.next();
                    self.push(Entry::Text(t))
                }
                Output::Page(page) => {
                    let set = paired(left, &mut sets);
                    left = left.saturating_sub(1);
                    let text = match &set {
                        Some(s) if is_boxed_table(&page.text) => stacked_table(s, true),
                        _ => page.text.clone(),
                    };
                    self.push(Entry::Table {
                        text,
                        page: Some(page),
                        set,
                    })
                }
                Output::Status(s) => self.push(Entry::Status(s)),
                Output::Error(e) => self.push(Entry::Error(e)),
                Output::Disconnected(t) => {
                    self.refresh = None;
                    self.push(Entry::Text(tui::disconnected_line(&t, true)));
                }
                Output::Reconnecting(t) => {
                    self.push(Entry::Text(tui::reconnecting_line(&t, true)));
                }
                Output::Recall(n) => self.recall_result(n),
                Output::ConnectWizard => {
                    self.refresh = None;
                    self.connect(screen, None)
                }
                Output::Connect(opts) => {
                    self.refresh = None;
                    self.connect(screen, Some(*opts))
                }
                Output::Refresh(every) => self.start_refresh(every),
                Output::RefreshStop => {
                    let text = if self.refresh.take().is_some() {
                        "Refresh stopped"
                    } else {
                        "No refresh is running"
                    };
                    self.push(Entry::Text(text.into()));
                }
                Output::Quit => quit = true,
            }
        }
        quit
    }

    /// Shows the `n`-th newest result that has a table.
    fn recall_result(&mut self, n: usize) {
        if self.results.recall(n) {
            self.focus = Panel::Results;
        } else {
            self.push(Entry::Error(format!("no result {n} back")));
        }
    }

    fn connect(&mut self, screen: &mut Screen, opts: Option<crate::client::ConnectOptions>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let session = &mut self.session;
        screen.inline(|| tui::connect(session, opts, &mut out, &mut err));
        for bytes in [out, err] {
            let text = String::from_utf8_lossy(&bytes).trim_end().to_string();
            if !text.is_empty() {
                self.push(Entry::Text(text));
            }
        }
        self.log_loaded();
    }

    /// Lists in the console every statement sent to the server, exactly as
    /// sent: with the row limit, the page offset and the row counts added.
    fn log_sent(&mut self) {
        for sql in self.session.take_sent() {
            self.console.record(&sql, false);
        }
    }

    /// Lists in the console the files a file connection loaded when it opened.
    fn log_loaded(&mut self) {
        let notices = self.session.take_notices();
        if !notices.is_empty() {
            self.console
                .print(Entry::Text(notices.join("\n")).into_lines());
        }
    }

    /// Reads the next (or previous) page of the limited result on screen. One
    /// request runs at a time: keys typed meanwhile are dropped, not queued.
    fn turn(&mut self, screen: &mut Screen, next: bool) {
        if self.loading {
            return;
        }
        let offset = match self.results.current_page().filter(|p| p.is_partial()) {
            None => {
                self.notice = Some("This result has a single page".into());
                return;
            }
            Some(p) if next && p.has_next() => p.offset + p.limit,
            Some(p) if !next && p.has_previous() => p.offset.saturating_sub(p.limit),
            Some(_) => {
                let which = if next { "last" } else { "first" };
                self.notice = Some(format!("Already on the {which} page"));
                return;
            }
        };
        self.loading = true;
        self.running = true;
        let _ = screen.terminal.draw(|f| self.draw(f));
        // As for a statement: cooked mode lets Ctrl-C interrupt the request.
        let _ = disable_raw_mode();
        let result = self.read_page(offset);
        let _ = enable_raw_mode();
        self.log_sent();
        while event::poll(Duration::ZERO).unwrap_or(false) {
            let _ = event::read();
        }
        self.running = false;
        self.loading = false;
        match result {
            Ok(()) => {
                self.results.rewind();
                // The timing line belonged to the first page.
                self.results.drop_status();
            }
            Err(e) => self.push(Entry::Error(e)),
        }
    }

    fn read_page(&mut self, offset: u64) -> Result<(), String> {
        let Self {
            results, session, ..
        } = self;
        let shown = results.shown;
        let group = results.groups.get_mut(shown).ok_or("no result")?;
        let (text, page, set) = group
            .entries
            .iter_mut()
            .find_map(|e| match e {
                Entry::Table {
                    text,
                    page: Some(page),
                    set,
                } => Some((text, page, set)),
                _ => None,
            })
            .ok_or("no page")?;
        session.turn_page(page, offset)?;
        *set = session.take_sets().pop();
        *text = match set {
            Some(s) if is_boxed_table(&page.text) => stacked_table(s, true),
            _ => page.text.clone(),
        };
        Ok(())
    }
}
