// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The text that is being typed.

use unicode_width::UnicodeWidthChar;

/// What to show for a character, and how wide it is. A tab or an escape sequence must not
/// reach the terminal.
pub fn shown(c: char) -> (char, usize) {
    match c.width() {
        Some(w) if !c.is_control() => (c, w),
        _ => ('·', 1),
    }
}

#[derive(Default)]
pub struct Input {
    pub text: String,
    /// In bytes.
    at: usize,
}

impl Input {
    pub fn set(&mut self, text: String) {
        self.at = text.len();
        self.text = text;
    }

    pub fn insert(&mut self, s: &str) {
        self.text.insert_str(self.at, s);
        self.at += s.len();
    }

    fn line_start(&self) -> usize {
        self.text[..self.at].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        let rest = &self.text[self.at..];
        self.at + rest.find('\n').unwrap_or(rest.len())
    }

    /// The line that the cursor is in, and the characters before it there.
    pub fn place(&self) -> (usize, usize) {
        let before = &self.text[..self.line_start()];
        let line = before.matches('\n').count();
        let col = self.text[self.line_start()..self.at].chars().count();
        (line, col)
    }

    /// Both counted from 0. The nearest place, if there is none like that.
    pub fn go(&mut self, line: usize, col: usize) {
        let mut start = 0;
        for _ in 0..line {
            match self.text[start..].find('\n') {
                Some(i) => start += i + 1,
                None => break,
            }
        }
        self.at = start;
        let end = self.line_end();
        let mut chars = self.text[start..end].char_indices();
        self.at = chars.nth(col).map_or(end, |(i, _)| start + i);
    }

    pub fn left(&mut self) {
        if let Some(c) = self.text[..self.at].chars().next_back() {
            self.at -= c.len_utf8();
        }
    }

    pub fn right(&mut self) {
        if let Some(c) = self.text[self.at..].chars().next() {
            self.at += c.len_utf8();
        }
    }

    pub fn home(&mut self) {
        self.at = self.line_start();
    }

    pub fn end(&mut self) {
        self.at = self.line_end();
    }

    /// Returns false in the first line.
    pub fn up(&mut self) -> bool {
        let (line, col) = self.place();
        if line > 0 {
            self.go(line - 1, col);
        }
        line > 0
    }

    /// Returns false in the last line.
    pub fn down(&mut self) -> bool {
        let (line, col) = self.place();
        let more = self.line_end() < self.text.len();
        if more {
            self.go(line + 1, col);
        }
        more
    }

    fn remove_from(&mut self, start: usize) {
        self.text.replace_range(start..self.at, "");
        self.at = start;
    }

    pub fn backspace(&mut self) {
        let end = self.at;
        self.left();
        self.text.replace_range(self.at..end, "");
    }

    pub fn delete(&mut self) {
        if self.at < self.text.len() {
            self.right();
            self.backspace();
        }
    }

    pub fn delete_word(&mut self) {
        let before = self.text[..self.at].trim_end();
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let kept = before.trim_end_matches(word);
        // Of `p(ann`, only `ann`. Of `p(`, the bracket.
        let start = match kept.len() == before.len() {
            true => before.char_indices().next_back().map_or(0, |(i, _)| i),
            false => kept.len(),
        };
        self.remove_from(start);
    }

    pub fn delete_to_start(&mut self) {
        self.remove_from(self.line_start());
    }

    /// Whether only empty space follows the cursor, in a line of its own.
    pub fn on_blank_last_line(&self) -> bool {
        self.text.contains('\n') && self.text[self.line_start()..].trim().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(s: &str) -> Input {
        let mut i = Input::default();
        i.insert(s);
        i
    }

    #[test]
    fn moves_by_characters_and_lines() {
        let mut i = typed("añb\nx\nlöng");
        assert_eq!(i.place(), (2, 4));
        assert!(i.up());
        assert_eq!(i.place(), (1, 1));
        assert!(i.up());
        assert!(!i.up());
        i.end();
        i.left();
        i.left();
        i.insert("_");
        assert_eq!(i.text, "a_ñb\nx\nlöng");
        assert!(i.down() && i.down() && !i.down());
        i.go(0, 99);
        assert_eq!(i.place(), (0, 4));
        i.go(9, 0);
        assert_eq!(i.place(), (2, 0));
    }

    #[test]
    fn deletes() {
        let mut i = typed("?- p(ann, größe");
        i.delete_word();
        assert_eq!(i.text, "?- p(ann, ");
        i.delete_word();
        assert_eq!(i.text, "?- p(ann");
        i.delete_word();
        i.delete_word();
        assert_eq!(i.text, "?- p");
        i.delete_to_start();
        i.delete_word();
        i.backspace();
        i.delete();
        assert_eq!(i.text, "");
        let mut i = typed("ab\ncd");
        i.delete_to_start();
        i.backspace();
        assert_eq!((i.text.as_str(), i.place()), ("ab", (0, 2)));
        i.home();
        i.delete();
        assert_eq!(i.text, "b");
    }
}
