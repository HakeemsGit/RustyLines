//! The interactive terminal view.

use std::io;

use ratatui::crossterm::event::{self, KeyCode, KeyEvent, KeyModifiers};
use ratatui::crossterm::terminal;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, HighlightSpacing, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::scan::{Stats, Tally};
use crate::themes::{Palette, Theme};

/// The smallest terminal the view fits in.
const MIN_WIDTH: u16 = 80;
const MIN_HEIGHT: u16 = 24;

/// Shows `stats` until the user quits, then puts the terminal back as it was.
pub fn run(stats: Stats, theme: Theme) -> io::Result<()> {
    let mut app = App::new(stats, theme.palette());
    // Starting can fail after raw mode is on (entering the alternate screen);
    // then put the terminal back before reporting the error. If raw mode
    // cannot be read, restoring is the safe side.
    let mut terminal = ratatui::try_init().inspect_err(|_| {
        if terminal::is_raw_mode_enabled().unwrap_or(true) {
            ratatui::restore();
        }
    })?;
    let result = app.run(&mut terminal);
    let restored = ratatui::try_restore();
    result.and(restored)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Languages,
    Contributors,
}

struct App {
    languages: Vec<(&'static str, Tally)>,
    /// `None` when the folder is not inside a git repository.
    contributors: Option<Vec<(String, Tally)>>,
    language_state: TableState,
    contributor_state: TableState,
    focus: Focus,
    showing_details: bool,
    palette: Palette,
}

impl App {
    fn new(stats: Stats, palette: Palette) -> Self {
        let languages = sorted_by_lines(stats.languages.into_iter().collect());
        let contributors = stats
            .contributors
            .map(|contributors| sorted_by_lines(contributors.into_iter().collect()));
        let first_row = |len: usize| TableState::default().with_selected((len > 0).then_some(0));
        Self {
            language_state: first_row(languages.len()),
            contributor_state: first_row(contributors.as_ref().map_or(0, Vec::len)),
            languages,
            contributors,
            focus: Focus::Languages,
            showing_details: false,
            palette,
        }
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        loop {
            terminal.draw(|frame| self.render(frame))?;
            if let Some(key) = event::read()?.as_key_press_event()
                && self.handle(key) == Handled::Quit
            {
                return Ok(());
            }
        }
    }

    /// Acts on one key press. Raw mode turns Ctrl+C into a key press, so it
    /// quits here like q; other keys held with Ctrl or Alt do nothing.
    fn handle(&mut self, key: KeyEvent) -> Handled {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return if key.code == KeyCode::Char('c') {
                Handled::Quit
            } else {
                Handled::Continue
            };
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return Handled::Continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Handled::Quit,
            KeyCode::Down | KeyCode::Char('j') => self.step(Step::Next),
            KeyCode::Up | KeyCode::Char('k') => self.step(Step::Previous),
            KeyCode::Tab => self.switch_focus(),
            KeyCode::Char('v') => self.showing_details = !self.showing_details,
            _ => {}
        }
        Handled::Continue
    }

    /// Moves the selection in the focused table, wrapping at either end.
    fn step(&mut self, step: Step) {
        if self.showing_details {
            return;
        }
        let (state, len) = match self.focus {
            Focus::Languages => (&mut self.language_state, self.languages.len()),
            Focus::Contributors => (
                &mut self.contributor_state,
                self.contributors.as_ref().map_or(0, Vec::len),
            ),
        };
        if len == 0 {
            state.select(None);
            return;
        }
        let next = match (state.selected(), step) {
            (None, Step::Next) => 0,
            (None, Step::Previous) => len - 1,
            (Some(i), Step::Next) => (i + 1) % len,
            (Some(i), Step::Previous) => (i + len - 1) % len,
        };
        state.select(Some(next));
    }

    /// Moves focus to the other table, when there is one.
    fn switch_focus(&mut self) {
        if self.showing_details || self.contributors.is_none() {
            return;
        }
        self.focus = match self.focus {
            Focus::Languages => Focus::Contributors,
            Focus::Contributors => Focus::Languages,
        };
    }

    fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
            let message = Paragraph::new(format!(
                "Please make the terminal at least {MIN_WIDTH}x{MIN_HEIGHT}."
            ))
            .alignment(Alignment::Center)
            .style(Style::default().fg(self.palette.warning));
            frame.render_widget(message, area);
            return;
        }
        if self.showing_details {
            self.render_details(frame, area);
            return;
        }

        let [title, tables, help] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .margin(1)
        .areas(area);
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                .areas(tables);

        frame.render_widget(self.title(), title);
        let focused = self.focus == Focus::Languages;
        let table = self.table("File Info", "Languages", &self.languages, focused);
        frame.render_stateful_widget(table, left, &mut self.language_state);
        match &self.contributors {
            Some(contributors) => {
                let focused = self.focus == Focus::Contributors;
                let table = self.table("Contributors", "Developers", contributors, focused);
                frame.render_stateful_widget(table, right, &mut self.contributor_state);
            }
            None => frame.render_widget(self.no_repository(), right),
        }
        frame.render_widget(self.help(), help);
    }

    fn title(&self) -> Paragraph<'static> {
        Paragraph::new("RustyLines - Where Every Line Counts")
            .style(
                Style::default()
                    .fg(self.palette.title)
                    .add_modifier(Modifier::BOLD),
            )
            .alignment(Alignment::Center)
            .block(self.block(""))
    }

    fn table<'a, N: AsRef<str>>(
        &self,
        title: &'a str,
        first_column: &'a str,
        rows: &'a [(N, Tally)],
        focused: bool,
    ) -> Table<'a> {
        let header = Row::new([first_column, "Lines", "Files"].map(|heading| {
            Cell::from(heading).style(
                Style::default()
                    .fg(self.palette.title)
                    .add_modifier(Modifier::BOLD),
            )
        }))
        .bottom_margin(1);
        let rows = rows.iter().map(|(name, tally)| {
            Row::new([
                Cell::from(name.as_ref()),
                Cell::from(thousands(tally.lines)),
                Cell::from(thousands(tally.files)),
            ])
        });
        let (highlight, symbol) = if focused {
            (
                Style::default()
                    .bg(self.palette.selected_bg)
                    .add_modifier(Modifier::BOLD),
                "> ",
            )
        } else {
            (Style::default(), "  ")
        };
        // Counts get fixed widths (up to 99,999,999 lines and 99,999 files);
        // names get the rest: 17 characters in an 80-column terminal, enough
        // for "Not committed yet".
        Table::new(
            rows,
            [
                Constraint::Fill(1),
                Constraint::Length(10),
                Constraint::Length(6),
            ],
        )
        .header(header)
        .block(self.block(title))
        .column_spacing(1)
        .style(Style::default().fg(self.palette.text))
        .row_highlight_style(highlight)
        .highlight_symbol(symbol)
        .highlight_spacing(HighlightSpacing::Always)
    }

    fn no_repository(&self) -> Paragraph<'static> {
        Paragraph::new("Not inside a git repository, so there are no contributors to show.")
            .style(Style::default().fg(self.palette.text))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .block(self.block("Contributors"))
    }

    fn help(&self) -> Paragraph<'static> {
        let key = |text: &'static str| {
            Span::styled(
                text,
                Style::default()
                    .fg(self.palette.title)
                    .add_modifier(Modifier::BOLD),
            )
        };
        let plain =
            |words: &'static str| Span::styled(words, Style::default().fg(self.palette.text));
        let mut spans = vec![key("Up/Down"), plain(" move   ")];
        if self.contributors.is_some() {
            spans.extend([key("Tab"), plain(" switch table   ")]);
        }
        spans.extend([key("v"), plain(" details   "), key("q"), plain(" quit")]);
        Paragraph::new(Line::from(spans))
            .alignment(Alignment::Center)
            .block(self.block(""))
    }

    fn render_details(&self, frame: &mut Frame, area: Rect) {
        let (title, body) = match self.focus {
            Focus::Languages => (
                "Language Details",
                self.language_state
                    .selected()
                    .and_then(|i| self.languages.get(i))
                    .map(|(name, tally)| details("Language", name, tally)),
            ),
            Focus::Contributors => (
                "Contributor Details",
                self.contributor_state
                    .selected()
                    .and_then(|i| self.contributors.as_ref()?.get(i))
                    .map(|(name, tally)| details("Contributor", name, tally)),
            ),
        };
        let body = body.unwrap_or_else(|| "Nothing selected.".to_string());
        let paragraph = Paragraph::new(body)
            .style(Style::default().fg(self.palette.text))
            .wrap(Wrap { trim: true })
            .block(self.block(title));
        frame.render_widget(paragraph, area);
    }

    fn block<'a>(&self, title: &'a str) -> Block<'a> {
        Block::bordered()
            .title(title)
            .border_style(Style::default().fg(self.palette.border))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handled {
    Continue,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Next,
    Previous,
}

/// Most lines first; equal counts by name, so the order is the same every run.
fn sorted_by_lines<N: Ord>(mut rows: Vec<(N, Tally)>) -> Vec<(N, Tally)> {
    rows.sort_by(|a, b| b.1.lines.cmp(&a.1.lines).then_with(|| a.0.cmp(&b.0)));
    rows
}

fn details(kind: &str, name: &str, tally: &Tally) -> String {
    format!(
        "{kind}: {name}\nTotal lines: {}\nFiles: {}",
        thousands(tally.lines),
        thousands(tally.files)
    )
}

/// Writes a count with commas between thousands: 1234567 becomes "1,234,567".
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::{App, Focus, Handled, Step, thousands};
    use crate::scan::{Stats, Tally};
    use crate::themes::Theme;

    fn tally(lines: usize) -> Tally {
        Tally { lines, files: 1 }
    }

    /// Draws the app on an in-memory terminal and returns the screen's text,
    /// one string per row. The screen is printed too, so CI logs show it.
    fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.render(frame)).unwrap();
        let rows: Vec<String> = terminal
            .backend()
            .buffer()
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        println!("{}", rows.join("\n"));
        rows
    }

    fn shows(rows: &[String], text: &str) -> bool {
        rows.iter().any(|row| row.contains(text))
    }

    #[test]
    fn the_main_screen_shows_both_tables_and_the_keys() {
        let stats = Stats {
            languages: HashMap::from([
                (
                    "Rust",
                    Tally {
                        lines: 12_345,
                        files: 7,
                    },
                ),
                ("TOML", tally(20)),
            ]),
            contributors: Some(HashMap::from([
                (
                    "Ada Lovelace".to_string(),
                    Tally {
                        lines: 10_000,
                        files: 6,
                    },
                ),
                ("Not committed yet".to_string(), tally(2_365)),
            ])),
        };
        let mut app = App::new(stats, Theme::Zinc.palette());
        let rows = screen(&mut app, 80, 24);

        for text in [
            "RustyLines - Where Every Line Counts",
            "File Info",
            "Contributors",
            "Languages",
            "Developers",
            "> Rust",
            "12,345",
            "TOML",
            "Ada Lovelace",
            "10,000",
            "Not committed yet",
            "Up/Down move",
            "Tab switch table",
            "v details",
            "q quit",
        ] {
            assert!(shows(&rows, text), "the screen should show {text:?}");
        }
        assert!(
            !shows(&rows, "> Ada"),
            "only the focused table marks its row"
        );
    }

    #[test]
    fn outside_a_repository_the_screen_says_so() {
        let stats = Stats {
            languages: HashMap::from([("Go", tally(3))]),
            contributors: None,
        };
        let mut app = App::new(stats, Theme::Rust.palette());
        let rows = screen(&mut app, 100, 30);

        assert!(shows(&rows, "Not inside a git repository"));
        assert!(
            !shows(&rows, "Tab switch table"),
            "no second table to switch to"
        );
    }

    #[test]
    fn details_and_a_small_terminal_have_their_own_screens() {
        let stats = Stats {
            languages: HashMap::from([(
                "Rust",
                Tally {
                    lines: 1_500,
                    files: 3,
                },
            )]),
            contributors: None,
        };
        let mut app = App::new(stats, Theme::Zinc.palette());
        app.showing_details = true;
        let rows = screen(&mut app, 80, 24);
        assert!(shows(&rows, "Language Details"));
        assert!(shows(&rows, "Language: Rust"));
        assert!(shows(&rows, "Total lines: 1,500"));
        assert!(shows(&rows, "Files: 3"));

        let rows = screen(&mut app, 60, 20);
        assert!(shows(&rows, "at least 80x24"));
    }

    #[test]
    fn q_esc_and_ctrl_c_quit_and_other_chords_do_nothing() {
        let stats = Stats {
            languages: HashMap::from([("Rust", tally(2)), ("Go", tally(1))]),
            contributors: None,
        };
        let mut app = App::new(stats, Theme::Zinc.palette());
        let key = |code, modifiers| KeyEvent::new(code, modifiers);

        assert_eq!(
            app.handle(key(KeyCode::Char('q'), KeyModifiers::NONE)),
            Handled::Quit
        );
        assert_eq!(
            app.handle(key(KeyCode::Esc, KeyModifiers::NONE)),
            Handled::Quit
        );
        assert_eq!(
            app.handle(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Handled::Quit
        );
        assert_eq!(
            app.handle(key(KeyCode::Char('c'), KeyModifiers::NONE)),
            Handled::Continue
        );

        assert_eq!(
            app.handle(key(KeyCode::Char('q'), KeyModifiers::ALT)),
            Handled::Continue
        );
        assert_eq!(
            app.handle(key(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            Handled::Continue
        );
        assert_eq!(
            app.language_state.selected(),
            Some(0),
            "a chord does not move"
        );
        assert_eq!(
            app.handle(key(KeyCode::Char('j'), KeyModifiers::NONE)),
            Handled::Continue
        );
        assert_eq!(app.language_state.selected(), Some(1));
    }

    #[test]
    fn thousands_are_separated_with_commas() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn moving_in_empty_tables_does_not_panic() {
        let mut app = App::new(Stats::default(), Theme::Zinc.palette());
        app.step(Step::Next);
        app.step(Step::Previous);
        app.switch_focus();
        assert_eq!(
            app.focus,
            Focus::Languages,
            "no contributors table to move to"
        );
        assert_eq!(app.language_state.selected(), None);
    }

    #[test]
    fn selection_wraps_around_and_rows_sort_by_lines() {
        let stats = Stats {
            languages: HashMap::from([("Rust", tally(10)), ("Go", tally(30)), ("C", tally(20))]),
            contributors: Some(HashMap::from([("Ada".to_string(), tally(5))])),
        };
        let mut app = App::new(stats, Theme::Rust.palette());
        let names: Vec<_> = app.languages.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["Go", "C", "Rust"]);

        assert_eq!(app.language_state.selected(), Some(0));
        app.step(Step::Previous);
        assert_eq!(app.language_state.selected(), Some(2));
        app.step(Step::Next);
        assert_eq!(app.language_state.selected(), Some(0));

        app.switch_focus();
        assert_eq!(app.focus, Focus::Contributors);
        app.step(Step::Next);
        assert_eq!(app.contributor_state.selected(), Some(0));
    }
}
