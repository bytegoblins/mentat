// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Splitting what somebody wrote into programs and commands.

use std::ops::Range;

/// Reads along with the text, to know whether a place is inside of a string.
#[derive(Clone, Copy, Default)]
struct Scan {
    quote: Option<char>,
    /// The last character that counts was a `.`.
    ended: bool,
}

impl Scan {
    fn read(&mut self, text: &str) {
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            match (self.quote, c) {
                (Some(_), '\\') => {
                    chars.next();
                }
                (Some(q), c) if q == c => self.quote = None,
                (Some(_), _) => {}
                (None, '%') => {
                    chars.by_ref().find(|c| *c == '\n');
                }
                (None, '"' | '\'') => {
                    self.quote = Some(c);
                    self.ended = false;
                }
                (None, c) if c.is_whitespace() => {}
                (None, c) => self.ended = c == '.',
            }
        }
    }
}

/// Whether a line is one for us, such as `:log`. A constraint starts with `:-`.
pub fn is_command(line: &str) -> bool {
    line.starts_with(':') && !line.starts_with(":-")
}

/// Whether to run what was typed, rather than wait for more. A declaration has no `.` at
/// its end.
pub fn complete(text: &str) -> bool {
    let mut scan = Scan::default();
    scan.read(text);
    scan.quote.is_none() && (scan.ended || mentat_datalog::parse(text).is_ok_and(|p| !p.is_empty()))
}

#[derive(Debug, PartialEq)]
pub enum Part {
    Program,
    Command,
}

/// The programs in a file, and the commands between them. Each with its first line, counted
/// from 0, and where it is in the text.
///
/// What is between two commands is one program: declarations hold for all of it.
pub fn split(src: &str) -> Vec<(Part, u32, Range<usize>)> {
    let mut out = Vec::new();
    let mut scan = Scan::default();
    let (mut at, mut start, mut first) = (0, 0, 0);
    let mut add = |part, first, range: Range<usize>| {
        if !src[range.clone()].trim().is_empty() {
            out.push((part, first, range));
        }
    };
    for (n, line) in (0..).zip(src.split_inclusive('\n')) {
        let end = at + line.len();
        if scan.quote.is_none() && is_command(line) {
            add(Part::Program, first, start..at);
            add(Part::Command, n, at..end);
            (start, first) = (end, n + 1);
        } else {
            scan.read(line);
        }
        at = end;
    }
    add(Part::Program, first, start..at);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_stand_between_programs() {
        let src = "p(1).\np(2).\n:log\n\n:- p(3).\n  :time\nq(\"\n:log\n\").\n:time";
        let parts = split(src);
        let shown: Vec<_> = parts
            .iter()
            .map(|(p, n, r)| (*p == Part::Command, *n, &src[r.clone()]))
            .collect();
        let program = "\n:- p(3).\n  :time\nq(\"\n:log\n\").\n";
        let all = [
            (false, 0, "p(1).\np(2).\n"),
            (true, 2, ":log\n"),
            (false, 3, program),
            (true, 9, ":time"),
        ];
        assert_eq!(shown, all);
        assert_eq!(split("\n \n"), []);
    }

    #[test]
    fn knows_when_a_statement_ends() {
        for (text, done) in [
            ("?- p(X).", true),
            ("?- p(X). % all", true),
            ("?- p(X) % all.", false),
            ("p(\"50% off\").", true),
            ("p(\"a.", false),
            ("p(\"it's \\\". \", 'x').", true),
            (".rel p(a: int)", true),
            (".rel p(a: int", false),
            ("p(X) :-\n  q(X).", true),
            ("% only this.", false),
            ("", false),
        ] {
            assert_eq!(complete(text), done, "{text}");
        }
    }
}
