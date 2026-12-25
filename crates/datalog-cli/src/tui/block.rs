// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! What stands above the input: tables, texts and errors, one below the other.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::input::shown;

/// Columns are cut at this width, unless `:full` is on.
const WIDE: usize = 60;
const BETWEEN: &str = " │ ";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// What was run.
    Asked,
    Plain,
    Note,
    Warning,
    Error,
}

pub enum Block {
    Text {
        kind: Kind,
        text: String,
    },
    Table {
        columns: Vec<String>,
        /// Of the widest cell in each column.
        widths: Vec<usize>,
        rows: Vec<Vec<String>>,
    },
}

/// Line breaks and control characters as in a string of the language.
fn clean(s: String) -> String {
    if !s.contains(char::is_control) {
        return s;
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c.is_control() {
            true => out.extend(c.escape_default()),
            false => out.push(c),
        }
    }
    out
}

/// The part of a line from column `from` on, at most `width` wide. It may start or end with
/// half of a wide character: then there is a space.
pub fn part(line: &str, from: usize, width: usize) -> String {
    let (mut out, mut at) = (String::new(), 0);
    for c in line.chars() {
        let (c, w) = shown(c);
        if at + w > from + width {
            break;
        }
        if at >= from {
            out.push(c);
        } else if at + w > from {
            out.push(' ');
        }
        at += w;
    }
    out
}

/// Cut or fill up to exactly `width`.
fn cell(s: &str, width: usize) -> String {
    let mut out = match s.width() > width {
        true => part(s, 0, width.saturating_sub(1)) + "…",
        false => s.to_string(),
    };
    let missing = width.saturating_sub(out.width());
    out.extend(std::iter::repeat_n(' ', missing));
    out
}

fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let (mut now, mut at) = (String::new(), 0);
        for c in line.chars() {
            let (c, w) = shown(c);
            if at + w > width && at > 0 {
                out.push(std::mem::take(&mut now));
                at = 0;
            }
            now.push(c);
            at += w;
        }
        out.push(now);
    }
    out
}

impl Block {
    fn new(kind: Kind, text: &str) -> Block {
        Block::Text {
            kind,
            text: text.trim_end().to_string(),
        }
    }

    /// Only the start of a long program.
    pub fn asked(text: &str) -> Block {
        const LINES: usize = 12;
        let text = text.trim_end();
        let count = text.lines().count();
        if count <= LINES {
            return Block::new(Kind::Asked, text);
        }
        let lines: Vec<&str> = text.lines().take(LINES - 2).collect();
        let more = count - lines.len();
        Block::new(
            Kind::Asked,
            &format!("{}\n… and {more} more lines", lines.join("\n")),
        )
    }

    pub fn text(text: &str) -> Block {
        Block::new(Kind::Plain, text)
    }

    pub fn note(text: &str) -> Block {
        Block::new(Kind::Note, text)
    }

    pub fn warning(text: &str) -> Block {
        Block::new(Kind::Warning, text)
    }

    pub fn error(text: &str) -> Block {
        Block::new(Kind::Error, text)
    }

    pub fn table(columns: Vec<String>, rows: impl Iterator<Item = Vec<String>>) -> Block {
        let mut widths: Vec<usize> = columns.iter().map(|c| c.width()).collect();
        let rows = rows.map(|r| {
            let r: Vec<String> = r.into_iter().map(clean).collect();
            for (w, c) in widths.iter_mut().zip(&r) {
                *w = c.width().max(*w);
            }
            r
        });
        let rows = rows.collect();
        Block::Table {
            columns,
            widths,
            rows,
        }
    }

    /// How many rows it holds in memory.
    pub fn rows(&self) -> usize {
        match self {
            Block::Text { .. } => 0,
            Block::Table { rows, .. } => rows.len(),
        }
    }

    pub fn height(&self, width: usize) -> usize {
        match self {
            Block::Text { text, .. } => wrapped(text, width).len(),
            // With the names above and the number below.
            Block::Table { rows, .. } => rows.len() + 2,
        }
    }

    /// The columns' names, if line `from` is one of the rows below them.
    pub fn header(&self, from: usize, view: &View) -> Option<Line<'static>> {
        match self {
            Block::Table { rows, .. } if (1..=rows.len()).contains(&from) => {
                self.lines(0, 1, view).pop()
            }
            _ => None,
        }
    }

    /// Up to `count` lines, from line `from` on.
    pub fn lines(&self, from: usize, count: usize, view: &View) -> Vec<Line<'static>> {
        match self {
            Block::Text { kind, text } => {
                let style = match kind {
                    Kind::Asked => Style::new().fg(Color::Cyan),
                    Kind::Plain => Style::new(),
                    Kind::Note => Style::new().add_modifier(Modifier::DIM),
                    Kind::Warning => Style::new().fg(Color::Yellow),
                    Kind::Error => Style::new().fg(Color::Red),
                };
                let lines = wrapped(text, view.width).into_iter();
                let lines = lines.skip(from).take(count);
                lines.map(|l| Line::styled(l, style)).collect()
            }
            Block::Table {
                columns,
                widths,
                rows,
            } => {
                let show = |cells: &[String]| {
                    let cells = cells.iter().zip(widths).map(|(c, w)| {
                        let most = if view.full { usize::MAX } else { WIDE };
                        cell(c, (*w).min(most))
                    });
                    let all: Vec<String> = cells.collect();
                    part(&all.join(BETWEEN), view.left, view.width)
                };
                (from..rows.len() + 2)
                    .take(count)
                    .map(|i| match i {
                        0 => Line::styled(
                            show(columns),
                            Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                        ),
                        i => match rows.get(i - 1) {
                            Some(r) => Line::raw(show(r)),
                            None => Line::styled(
                                format!("({} found)", rows.len()),
                                Style::new().add_modifier(Modifier::DIM),
                            ),
                        },
                    })
                    .collect()
            }
        }
    }
}

/// How to show blocks.
pub struct View {
    pub width: usize,
    /// How many columns of a table are out of sight on the left.
    pub left: usize,
    /// Don't cut wide columns.
    pub full: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_by_width() {
        assert_eq!(part("日本語", 0, 3), "日");
        assert_eq!(part("日本語", 1, 3), " 本");
        assert_eq!(part("abc", 5, 3), "");
        assert_eq!(cell("日本語", 4), "日… ");
        assert_eq!(cell("ab", 4), "ab  ");
        assert_eq!(wrapped("日本語\n\nab", 5), ["日本", "語", "", "ab"]);
        // Not even one fits.
        assert_eq!(wrapped("日本", 1), ["日", "本"]);
    }

    #[test]
    fn nothing_controls_the_terminal() {
        assert_eq!(clean("a\nb\u{1b}[2J".into()), "a\\nb\\u{1b}[2J");
        assert_eq!(wrapped("a\tb\u{1b}", 9), ["a·b·"]);
    }
}
