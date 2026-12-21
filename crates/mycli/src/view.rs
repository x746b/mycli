//! `mycli --view`: read one markdown file, rendered, in the alternate screen.

use crate::ui::{BOLD, DIM, RESET};
use anyhow::{ensure, Context, Result};
use crossterm::{cursor, event::{self, Event, KeyCode, KeyEventKind, KeyModifiers}, execute, terminal};
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;

const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Prose wider than this is hard to read on an ultrawide terminal.
const MAX_WIDTH: usize = 120;

struct Screen;
impl Screen {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(io::stdout(), terminal::EnterAlternateScreen, terminal::DisableLineWrap, cursor::Hide)?;
        Ok(guard)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), cursor::Show, terminal::EnableLineWrap, terminal::LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

fn load(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    ensure!(file.metadata()?.is_file(), "{} is not a regular file", path.display());
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes)?;
    Ok(crate::output_view::safe_text(&String::from_utf8_lossy(&bytes).replace("\r\n", "\n")))
}

fn layout(text: &str, columns: usize) -> Vec<String> {
    let rendered = crate::markdown::render(text, columns.saturating_sub(1).clamp(20, MAX_WIDTH));
    crate::links::linkify(&rendered).lines().map(String::from).collect()
}

pub fn show(path: &Path) -> Result<()> {
    let text = load(path)?;
    if !io::stdout().is_terminal() {
        println!("{text}");
        return Ok(());
    }
    let name: String = path.display().to_string().chars().filter(|c| !c.is_control()).collect();
    let _screen = Screen::enter()?;
    let mut size = (0, 0);
    let mut lines = Vec::new();
    let mut top = 0usize;
    loop {
        let now = terminal::size().ok().filter(|&(c, r)| c > 0 && r > 0).unwrap_or((80, 24));
        if now != size {
            // Keep roughly the same place when the text is laid out again.
            let before = lines.len().max(1);
            size = now;
            lines = layout(&text, size.0 as usize);
            top = top * lines.len() / before;
        }
        let (width, height) = (size.0 as usize, (size.1 as usize).saturating_sub(1).max(1));
        let last = lines.len().saturating_sub(height);
        top = top.min(last);

        let mut frame = String::from("\x1b[H");
        for row in 0..height {
            frame.push_str(lines.get(top + row).map_or("", String::as_str));
            frame.push_str("\x1b[0m\x1b[K\r\n");
        }
        let percent = if last == 0 { 100 } else { top * 100 / last };
        let hint = format!(" {percent}% · ↑↓ PgUp/PgDn g/G · q close");
        let title = crate::ui::truncate(&name, width.saturating_sub(crate::ui::display_width(&hint) + 1).max(1));
        frame.push_str(&format!("{BOLD}{title}{RESET}{DIM}{hint}{RESET}\x1b[K"));
        let mut out = io::stdout();
        out.write_all(frame.as_bytes())?;
        out.flush()?;

        let Event::Key(key) = event::read()? else { continue };
        if key.kind == KeyEventKind::Release { continue; }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
            KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
            KeyCode::Up | KeyCode::Char('k') => top = top.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => top += 1,
            KeyCode::PageUp | KeyCode::Char('b') => top = top.saturating_sub(height),
            KeyCode::PageDown | KeyCode::Char(' ') => top += height,
            KeyCode::Home | KeyCode::Char('g') => top = 0,
            KeyCode::End | KeyCode::Char('G') => top = last,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_controls_are_removed_and_lines_fit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.md");
        std::fs::write(&path, format!("# Title\r\n\n\x1b]52;c;bad\x07{}\n\n| a | b |\n|---|---|\n| 1 | 2 |\n", "word ".repeat(60))).unwrap();
        let text = load(&path).unwrap();
        assert!(!text.contains('\x1b') && !text.contains("bad") && !text.contains('\r'));
        let lines = layout(&text, 60);
        assert!(lines.len() > 6);
        assert!(lines.iter().all(|l| crate::ui::display_width(l) <= 60));
        assert!(load(dir.path()).is_err());
    }
}
