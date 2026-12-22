//! A form in the alternate screen: sections on the left, settings on the right,
//! usable with the mouse or the keyboard. It knows nothing about mycli's
//! settings; see `settings.rs`.
//!
//! State changes and drawing are separate from the terminal, so both can be
//! tested. Drawing records where everything landed, and clicks look it up there.

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use crossterm::{execute, terminal};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Paragraph, Wrap};
use ratatui::{backend::CrosstermBackend, Frame, Terminal};
use std::io;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Toggle(bool),
    /// Value and label of each option.
    Choice { options: Vec<(String, String)>, at: usize },
    Number { value: u64, min: u64, max: u64, step: u64 },
    Text(String),
    /// Shown, not editable.
    Info(String),
}

impl Value {
    pub fn choice(options: Vec<(String, String)>, current: &str) -> Self {
        let at = options.iter().position(|(value, _)| value == current).unwrap_or(0);
        Self::Choice { options, at }
    }
    /// The plain value, as used in commands.
    pub fn text(&self) -> String {
        match self {
            Self::Toggle(on) => if *on { "on" } else { "off" }.into(),
            Self::Choice { options, at } => options.get(*at).map(|(value, _)| value.clone()).unwrap_or_default(),
            Self::Number { value, .. } => value.to_string(),
            Self::Text(text) | Self::Info(text) => text.trim().into(),
        }
    }
}

pub struct Item {
    pub id: String,
    pub label: String,
    pub help: String,
    pub value: Value,
    original: Value,
    /// Applying a change starts a new conversation.
    pub resets: bool,
}

impl Item {
    pub fn new(id: impl Into<String>, label: impl Into<String>, help: impl Into<String>, value: Value) -> Self {
        Self { id: id.into(), label: label.into(), help: help.into(), original: value.clone(), value, resets: false }
    }
    pub fn resets(mut self) -> Self { self.resets = true; self }
    pub fn changed(&self) -> bool { self.value != self.original }
}

pub struct Section { pub title: String, pub items: Vec<Item> }

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome { Cancel, Apply, Save }

#[derive(Debug, Clone, Copy, PartialEq)]
enum Target { Section(usize), Item(usize), Option(usize, usize), Step(usize, bool), Open(usize), PopupRow(usize), Popup, Button(Outcome) }

struct Popup { filter: String, at: usize }

pub struct Menu {
    pub sections: Vec<Section>,
    section: usize,
    row: usize,
    popup: Option<Popup>,
    /// Text being typed into the selected number or text field.
    edit: Option<String>,
    targets: Vec<(Rect, Target)>,
    /// Lines per row, as last drawn.
    spacing: u16,
}

const ACCENT: Style = Style::new().fg(Color::Cyan);
const DIM: Style = Style::new().fg(Color::Indexed(244));
const CHANGED: Style = Style::new().fg(Color::Yellow);
/// Foreground and background together, so it is readable on any theme.
const ROW: Style = Style::new().fg(Color::Indexed(255)).bg(Color::Indexed(237));
const BUTTON: Style = Style::new().fg(Color::Indexed(255)).bg(Color::Indexed(240));
/// More options than this, or wider than the row, open as a list.
const INLINE_OPTIONS: usize = 5;

fn fit(text: &str, width: usize) -> String { crate::ui::truncate(text, width) }

impl Menu {
    pub fn new(sections: Vec<Section>) -> Self {
        Self { sections, section: 0, row: 0, popup: None, edit: None, targets: Vec::new(), spacing: 1 }
    }

    pub fn item(&self, id: &str) -> Option<&Item> { self.sections.iter().flat_map(|s| &s.items).find(|i| i.id == id) }
    pub fn changed(&self) -> impl Iterator<Item = &Item> { self.sections.iter().flat_map(|s| &s.items).filter(|i| i.changed()) }

    fn items(&self) -> &[Item] { &self.sections[self.section].items }
    fn current(&mut self) -> &mut Item { &mut self.sections[self.section].items[self.row] }

    fn select(&mut self, section: usize, row: usize) {
        self.commit();
        self.section = section.min(self.sections.len() - 1);
        self.row = row.min(self.items().len().saturating_sub(1));
    }

    /// Take over typed text, if it is a valid value.
    fn commit(&mut self) {
        let Some(text) = self.edit.take() else { return };
        match &mut self.current().value {
            Value::Number { value, min, max, .. } => if let Ok(number) = text.trim().parse::<u64>() { *value = number.clamp(*min, *max); },
            Value::Text(value) => *value = text.trim().into(),
            _ => {}
        }
    }

    /// Indexes of the options the open list shows.
    fn matches(&self) -> Vec<usize> {
        let (Some(popup), Some(Item { value: Value::Choice { options, .. }, .. })) = (&self.popup, self.items().get(self.row)) else { return vec![] };
        let filter = popup.filter.to_lowercase();
        options.iter().enumerate().filter(|(_, (_, label))| label.to_lowercase().contains(&filter)).map(|(i, _)| i).collect()
    }

    fn open(&mut self) {
        if let Value::Choice { at, .. } = self.current().value { self.popup = Some(Popup { filter: String::new(), at }); }
    }

    fn choose(&mut self, index: Option<usize>) {
        if let (Some(index), Value::Choice { at, .. }) = (index, &mut self.current().value) { *at = index; }
        self.popup = None;
    }

    /// Enter or a click on the value.
    fn activate(&mut self) {
        let text = self.current().value.text();
        match &mut self.current().value {
            Value::Toggle(on) => *on = !*on,
            Value::Choice { .. } => self.open(),
            Value::Number { .. } | Value::Text(_) => self.edit = Some(text),
            Value::Info(_) => {}
        }
    }

    fn step(&mut self, up: bool) {
        match &mut self.current().value {
            Value::Toggle(on) => *on = !*on,
            Value::Choice { options, at } if !options.is_empty() => *at = if up { (*at + 1) % options.len() } else { (*at + options.len() - 1) % options.len() },
            Value::Number { value, min, max, step } => *value = if up { value.saturating_add(*step) } else { value.saturating_sub(*step) }.clamp(*min, *max),
            _ => {}
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Outcome> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return matches!(key.code, KeyCode::Char('c' | 'd')).then_some(Outcome::Cancel);
        }
        if self.popup.is_some() { self.popup_key(key.code); return None; }
        if let Some(text) = &mut self.edit {
            match key.code {
                KeyCode::Enter | KeyCode::Tab => self.commit(),
                KeyCode::Esc => self.edit = None,
                KeyCode::Backspace => { text.pop(); }
                KeyCode::Char(c) => text.push(c),
                _ => {}
            }
            return None;
        }
        let rows = self.items().len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Some(Outcome::Cancel),
            KeyCode::Char('a') => return Some(Outcome::Apply),
            KeyCode::Char('s') => return Some(Outcome::Save),
            KeyCode::Up | KeyCode::Char('k') => {
                if self.row > 0 { self.row -= 1 }
                else if self.section > 0 { self.select(self.section - 1, usize::MAX) }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.row + 1 < rows { self.row += 1 }
                else if self.section + 1 < self.sections.len() { self.select(self.section + 1, 0) }
            }
            KeyCode::Tab => self.select((self.section + 1) % self.sections.len(), 0),
            KeyCode::BackTab => self.select((self.section + self.sections.len() - 1) % self.sections.len(), 0),
            KeyCode::Right | KeyCode::Char('l') => self.step(true),
            KeyCode::Left | KeyCode::Char('h') => self.step(false),
            KeyCode::Enter | KeyCode::Char(' ') => self.activate(),
            _ => {}
        }
        None
    }

    fn popup_key(&mut self, code: KeyCode) {
        let matches = self.matches();
        let Some(popup) = &mut self.popup else { return };
        let position = matches.iter().position(|i| *i == popup.at);
        let mut go = |to: usize| if let Some(index) = matches.get(to.min(matches.len().saturating_sub(1))) { popup.at = *index; };
        match code {
            KeyCode::Up => go(position.unwrap_or(0).saturating_sub(1)),
            KeyCode::Down => go(position.map_or(0, |p| p + 1)),
            KeyCode::PageUp => go(position.unwrap_or(0).saturating_sub(10)),
            KeyCode::PageDown => go(position.map_or(0, |p| p + 10)),
            KeyCode::Home => go(0),
            KeyCode::End => go(usize::MAX),
            KeyCode::Enter => { let index = position.map(|p| matches[p]); self.choose(index) }
            KeyCode::Esc => self.popup = None,
            KeyCode::Backspace | KeyCode::Char(_) => {
                match code { KeyCode::Char(c) => popup.filter.push(c), _ => { popup.filter.pop(); } }
                let matches = self.matches();
                if let Some(popup) = &mut self.popup {
                    if !matches.contains(&popup.at) { if let Some(first) = matches.first() { popup.at = *first; } }
                }
            }
            _ => {}
        }
    }

    pub fn click(&mut self, x: u16, y: u16) -> Option<Outcome> {
        // The list is drawn last and covers what is below it.
        let hit = self.targets.iter().rev().find(|(area, _)| area.contains((x, y).into())).map(|(_, target)| *target);
        if self.popup.is_some() {
            match hit {
                Some(Target::PopupRow(index)) => self.choose(Some(index)),
                Some(Target::Popup) => {}
                _ => self.popup = None,
            }
            return None;
        }
        match hit? {
            Target::Section(index) => self.select(index, 0),
            Target::Item(row) => self.select(self.section, row),
            Target::Open(row) => { self.select(self.section, row); self.activate(); }
            Target::Option(row, index) => { self.select(self.section, row); self.choose(Some(index)); }
            Target::Step(row, up) => { self.select(self.section, row); self.step(up); }
            Target::Button(outcome) => { self.commit(); return Some(outcome); }
            Target::PopupRow(_) | Target::Popup => {}
        }
        None
    }

    fn scroll(&mut self, down: bool) {
        let code = if down { KeyCode::Down } else { KeyCode::Up };
        if self.popup.is_some() { self.popup_key(code) }
        else if self.edit.is_none() {
            self.row = if down { (self.row + 1).min(self.items().len().saturating_sub(1)) } else { self.row.saturating_sub(1) };
        }
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        self.targets.clear();
        let area = frame.area();
        // Centred, and as tall as the largest section, so it does not jump
        // between them. A blank line between rows when there is room.
        let rows = self.sections.iter().map(|s| s.items.len()).max().unwrap_or(0).max(self.sections.len()) as u16;
        let chrome = 11;
        self.spacing = if rows * 2 + chrome <= area.height { 2 } else { 1 };
        let width = (area.width * 3 / 5).clamp(96, 130).min(area.width);
        let height = (rows * self.spacing + chrome).max(16).min(area.height);
        let area = Rect { x: area.x + (area.width - width) / 2, y: area.y + (area.height - height) / 2, width, height };
        let roomy = height >= 16;
        let block = Block::bordered().border_type(BorderType::Rounded).border_style(DIM)
            .title(Line::styled(" Settings ", ACCENT.add_modifier(Modifier::BOLD)).centered())
            .padding(if roomy { Padding::new(3, 3, 1, 1) } else { Padding::ZERO });
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let gap = u16::from(roomy);
        let [body, _, help, _, buttons] = Layout::vertical([Constraint::Min(1), Constraint::Length(gap), Constraint::Length(3), Constraint::Length(gap), Constraint::Length(1)]).areas(inner);
        let side = self.sections.iter().map(|s| s.title.width()).max().unwrap_or(0) as u16 + 8;
        let [left, right] = Layout::horizontal([Constraint::Length(side), Constraint::Min(20)]).areas(body);

        for (index, section) in self.sections.iter().enumerate().take(left.height.div_ceil(self.spacing) as usize) {
            let row = Rect { y: left.y + index as u16 * self.spacing, height: 1, width: left.width.saturating_sub(1), ..left };
            let mark = if section.items.iter().any(Item::changed) { " •" } else { " " };
            let style = if index == self.section { ACCENT.add_modifier(Modifier::BOLD) } else { DIM };
            frame.render_widget(Line::from(vec![Span::styled(section.title.clone(), style), Span::styled(mark, CHANGED)]), row);
            self.targets.push((row, Target::Section(index)));
        }
        self.draw_items(frame, right);
        self.draw_help(frame, help);
        self.draw_buttons(frame, buttons);
        if self.popup.is_some() { self.draw_popup(frame, inner); }
    }

    fn draw_items(&mut self, frame: &mut Frame, area: Rect) {
        let items = &self.sections[self.section].items;
        let label_width = items.iter().map(|i| i.label.width()).max().unwrap_or(0).min(area.width as usize / 2) + 6;
        let height = area.height.div_ceil(self.spacing) as usize;
        let first = (self.row + 1).saturating_sub(height);
        let frame_area = frame.area();
        for (line, (row, item)) in items.iter().enumerate().skip(first).take(height).enumerate() {
            let y = area.y + line as u16 * self.spacing;
            let whole = Rect { x: area.x, y, width: area.width, height: 1 };
            self.targets.push((whole, Target::Item(row)));
            let selected = row == self.row;
            let mark = if item.changed() { "• " } else { "  " };
            if selected { frame.buffer_mut().set_style(whole.intersection(frame_area), ROW); }
            frame.render_widget(Line::from(vec![Span::styled(mark, CHANGED), Span::raw(fit(&item.label, label_width - 4))]), whole);

            // Pieces of the value, each with what a click on it does.
            let active = ACCENT;
            let mut pieces: Vec<(String, Style, Option<Target>)> = Vec::new();
            let room = (area.width as usize).saturating_sub(label_width);
            match &item.value {
                _ if selected && self.edit.is_some() => pieces.push((format!("{}▏", self.edit.as_deref().unwrap_or("")), ACCENT, None)),
                Value::Toggle(on) => pieces.push((if *on { "● on" } else { "○ off" }.into(), if *on { active } else { DIM }, Some(Target::Open(row)))),
                Value::Choice { options, at } => {
                    let width: usize = options.iter().map(|(_, label)| label.width() + 5).sum();
                    if options.len() <= INLINE_OPTIONS && width <= room {
                        for (index, (_, label)) in options.iter().enumerate() {
                            let on = index == *at;
                            pieces.push((format!("{} {label}", if on { "●" } else { "○" }), if on { active } else { DIM }, Some(Target::Option(row, index))));
                            pieces.push(("   ".into(), Style::new(), None));
                        }
                    } else {
                        let label = options.get(*at).map_or("", |(_, label)| label);
                        pieces.push((format!("{} ▾", fit(label, room.saturating_sub(3))), active, Some(Target::Open(row))));
                    }
                }
                Value::Number { value, .. } => {
                    pieces.push((" − ".into(), DIM, Some(Target::Step(row, false))));
                    pieces.push((format!(" {value} "), active, Some(Target::Open(row))));
                    pieces.push((" + ".into(), DIM, Some(Target::Step(row, true))));
                }
                Value::Text(text) => pieces.push((if text.is_empty() { "add…".into() } else { fit(text, room) }, if text.is_empty() { DIM } else { active }, Some(Target::Open(row)))),
                Value::Info(text) => pieces.push((fit(text, room), DIM, None)),
            }
            let mut x = area.x + label_width as u16;
            for (text, style, target) in pieces {
                let width = (text.width() as u16).min(area.right().saturating_sub(x));
                let place = Rect { x, y, width, height: 1 };
                frame.render_widget(Span::styled(text, style), place);
                if let Some(target) = target { self.targets.push((place, target)); }
                x += width;
            }
        }
    }

    fn draw_help(&self, frame: &mut Frame, area: Rect) {
        let mut lines = Vec::new();
        let item = self.items().get(self.row);
        if self.changed().any(|item| item.resets) {
            lines.push(Line::styled("Applying this starts a new conversation.", CHANGED));
        } else if item.is_some_and(|item| item.resets) {
            lines.push(Line::styled("Changing this starts a new conversation.", DIM));
        }
        if let Some(item) = item { lines.push(Line::styled(item.help.clone(), DIM)); }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
    }

    fn draw_buttons(&mut self, frame: &mut Frame, area: Rect) {
        let mut x = area.x;
        for (label, outcome) in [("  Apply  a  ", Outcome::Apply), ("  Apply and save  s  ", Outcome::Save), ("  Cancel  Esc  ", Outcome::Cancel)] {
            let place = Rect { x, width: (label.width() as u16).min(area.right().saturating_sub(x)), ..area };
            frame.render_widget(Span::styled(label, BUTTON), place);
            self.targets.push((place, Target::Button(outcome)));
            x = (place.right() + 2).min(area.right());
        }
        let hint = "←→ change   Enter edit";
        // Only when it fits whole, at the right edge.
        if (area.right().saturating_sub(x)) as usize >= hint.width() {
            frame.render_widget(Line::styled(hint, DIM).right_aligned(), Rect { x, width: area.right() - x, ..area });
        }
    }

    fn draw_popup(&mut self, frame: &mut Frame, area: Rect) {
        let matches = self.matches();
        let (Some(popup), Some(Item { label, value: Value::Choice { options, .. }, .. })) = (&self.popup, self.items().get(self.row)) else { return };
        let widest = matches.iter().map(|i| options[*i].1.width()).max().unwrap_or(0).max(label.width() + popup.filter.width() + 24);
        let width = (widest as u16 + 6).min(area.width);
        let height = (matches.len().max(1) as u16 + 2).min(area.height);
        let place = Rect { x: area.x + (area.width - width) / 2, y: area.y + (area.height - height) / 2, width, height };
        let title = if popup.filter.is_empty() { format!(" {label} · type to filter ") } else { format!(" {label} · {} ", popup.filter) };
        let block = Block::bordered().border_type(BorderType::Rounded).border_style(ACCENT).title(fit(&title, width.saturating_sub(2) as usize));
        let inner = block.inner(place);
        frame.render_widget(Clear, place);
        frame.render_widget(block, place);
        let mut targets = vec![(place, Target::Popup)];
        let at = matches.iter().position(|i| *i == popup.at).unwrap_or(0);
        let first = (at + 1).saturating_sub(inner.height as usize);
        for (line, index) in matches.iter().skip(first).take(inner.height as usize).enumerate() {
            let row = Rect { y: inner.y + line as u16, height: 1, ..inner };
            let style = if *index == popup.at { ROW } else { Style::new() };
            frame.render_widget(Paragraph::new(format!("  {}", fit(&options[*index].1, inner.width.saturating_sub(3) as usize))).style(style), row);
            targets.push((row, Target::PopupRow(*index)));
        }
        if matches.is_empty() { frame.render_widget(Span::styled(" nothing matches ", DIM), inner); }
        self.targets.extend(targets);
    }
}

struct Screen { _hold: crate::transcript::Hold }
impl Screen {
    fn enter() -> io::Result<Self> {
        // Full raw mode, unlike the key watcher: Ctrl+C must reach the menu as
        // a key, because the signal handler would exit without restoring.
        terminal::enable_raw_mode()?;
        let guard = Self { _hold: crate::transcript::hold() };
        execute!(io::stderr(), terminal::EnterAlternateScreen, event::EnableMouseCapture)?;
        // The status line restricts scrolling to a region.
        io::Write::write_all(&mut io::stderr(), b"\x1b[r")?;
        Ok(guard)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stderr(), event::DisableMouseCapture, terminal::LeaveAlternateScreen, crossterm::cursor::Show);
        let _ = terminal::disable_raw_mode();
        crate::status::restore_after_viewer();
    }
}

pub fn run(menu: &mut Menu) -> io::Result<Outcome> {
    let _screen = Screen::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stderr()))?;
    terminal.clear()?;
    loop {
        terminal.draw(|frame| menu.draw(frame))?;
        let outcome = match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => menu.key(key),
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => menu.click(mouse.column, mouse.row),
                MouseEventKind::ScrollDown => { menu.scroll(true); None }
                MouseEventKind::ScrollUp => { menu.scroll(false); None }
                _ => None,
            },
            _ => None,
        };
        if let Some(outcome) = outcome { return Ok(outcome); }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn options(names: &[&str]) -> Vec<(String, String)> { names.iter().map(|n| (n.to_string(), n.to_string())).collect() }
    fn menu() -> Menu {
        let models: Vec<String> = (0..40).map(|i| format!("model-{i}")).collect();
        let models: Vec<&str> = models.iter().map(String::as_str).collect();
        Menu::new(vec![
            Section { title: "Model".into(), items: vec![
                Item::new("model", "Model", "Which model answers.", Value::choice(options(&models), "model-3")).resets(),
                Item::new("turns", "Max turns", "", Value::Number { value: 30, min: 1, max: 100, step: 5 }),
            ] },
            Section { title: "Sandbox".into(), items: vec![
                Item::new("on", "Sandbox", "", Value::Toggle(true)),
                Item::new("net", "Network", "", Value::choice(options(&["auto", "on", "off"]), "auto")),
                Item::new("dir", "Allow", "", Value::Text(String::new())),
            ] },
        ])
    }
    /// The screen as text, one string per row.
    pub fn screen(menu: &mut Menu, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| menu.draw(f)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height).map(|y| (0..width).map(|x| buffer[(x, y)].symbol().to_string()).collect()).collect()
    }
    /// Click where `text` is drawn, as a person would.
    pub fn click(menu: &mut Menu, text: &str) -> Option<Outcome> {
        let rows = screen(menu, 100, 24);
        let (y, row) = rows.iter().enumerate().find(|(_, r)| r.contains(text)).unwrap_or_else(|| panic!("{text} not in\n{}", rows.join("\n")));
        let x = row[..row.find(text).unwrap()].chars().count() + text.chars().count() / 2;
        menu.click(x as u16, y as u16)
    }
    fn press(menu: &mut Menu, keys: &[KeyCode]) -> Option<Outcome> {
        keys.iter().filter_map(|k| menu.key(KeyEvent::new(*k, KeyModifiers::NONE))).last()
    }
    fn typed(menu: &mut Menu, text: &str) { for c in text.chars() { press(menu, &[KeyCode::Char(c)]); } }
    fn value(menu: &Menu, id: &str) -> String { menu.item(id).unwrap().value.text() }

    #[test]
    fn everything_works_with_the_mouse() {
        let mut m = menu();
        assert_eq!(click(&mut m, "model-3 ▾"), None);
        click(&mut m, " model-7 ");
        assert_eq!(value(&m, "model"), "model-7");
        click(&mut m, " + ");
        assert_eq!(value(&m, "turns"), "35");
        assert!(screen(&mut m, 100, 24).iter().any(|r| r.contains("starts a new conversation")));
        click(&mut m, "Sandbox");
        click(&mut m, "● on");
        click(&mut m, "○ on");
        assert_eq!((value(&m, "on"), value(&m, "net")), ("off".into(), "on".into()));
        click(&mut m, "add…");
        typed(&mut m, "~/htb");
        // Leaving a field by clicking keeps what was typed.
        assert_eq!(click(&mut m, "Apply and save"), Some(Outcome::Save));
        assert_eq!(value(&m, "dir"), "~/htb");
        assert_eq!(m.changed().count(), 5);
        assert_eq!(click(&mut m, "Cancel  Esc"), Some(Outcome::Cancel));
    }

    #[test]
    fn everything_works_with_the_keyboard() {
        let mut m = menu();
        press(&mut m, &[KeyCode::Enter]);
        typed(&mut m, "l-39");
        press(&mut m, &[KeyCode::Enter, KeyCode::Down, KeyCode::Enter, KeyCode::Backspace, KeyCode::Backspace]);
        typed(&mut m, "500");
        press(&mut m, &[KeyCode::Enter]);
        assert_eq!((value(&m, "model"), value(&m, "turns")), ("model-39".into(), "100".into()));
        press(&mut m, &[KeyCode::Down, KeyCode::Char(' '), KeyCode::Down, KeyCode::Left]);
        assert_eq!((value(&m, "on"), value(&m, "net")), ("off".into(), "off".into()));
        // Letters are text while typing, commands otherwise.
        assert_eq!(press(&mut m, &[KeyCode::Down, KeyCode::Enter, KeyCode::Char('a'), KeyCode::Char('s'), KeyCode::Char('q'), KeyCode::Enter]), None);
        assert_eq!(value(&m, "dir"), "asq");
        assert_eq!(press(&mut m, &[KeyCode::Char('a')]), Some(Outcome::Apply));
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        press(&mut m, &[KeyCode::Tab, KeyCode::Enter]);
        assert_eq!(m.key(ctrl_c), Some(Outcome::Cancel));
    }

    #[test]
    fn abandoned_edits_change_nothing() {
        let mut m = menu();
        press(&mut m, &[KeyCode::Enter, KeyCode::Down, KeyCode::Esc]);
        press(&mut m, &[KeyCode::Down, KeyCode::Enter, KeyCode::Char('9'), KeyCode::Esc]);
        press(&mut m, &[KeyCode::Enter, KeyCode::Char('x'), KeyCode::Enter]);
        // A filter without matches has nothing to choose.
        press(&mut m, &[KeyCode::Up, KeyCode::Enter]);
        typed(&mut m, "zzz");
        press(&mut m, &[KeyCode::Down, KeyCode::Enter]);
        assert_eq!(m.changed().count(), 0);
        // Clicking beside an open list closes it and does nothing else.
        press(&mut m, &[KeyCode::Enter]);
        screen(&mut m, 100, 24);
        assert_eq!(m.click(99, 0), None);
        assert!(m.popup.is_none());
    }

    #[test]
    fn small_terminals_do_not_panic_and_keep_the_selection_visible() {
        for (width, height) in [(1, 1), (10, 4), (30, 8), (60, 9), (300, 100)] {
            let mut m = menu();
            screen(&mut m, width, height);
            press(&mut m, &[KeyCode::Enter]);
            screen(&mut m, width, height);
            m.click(width / 2, height / 2);
        }
        let mut m = Menu::new(vec![Section { title: "S".into(), items: (0..30).map(|i| Item::new(format!("{i}"), format!("item {i}"), "", Value::Toggle(false))).collect() }]);
        press(&mut m, &[KeyCode::Down; 25]);
        assert!(screen(&mut m, 80, 16).iter().any(|r| r.contains("item 25")));
    }
}
