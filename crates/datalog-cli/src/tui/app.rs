// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The state of the terminal interface, and what each key does to it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::block::{Block, Kind};
use super::input::Input;
use super::worker::{Rel, Reply, Task};
use crate::session::COMMANDS;
use crate::text::{complete, is_command};

/// So many answers are kept, and rows in them. The last one always is.
const BLOCKS: usize = 500;
const ROWS: usize = 200_000;
/// How far to go sideways at once.
const ASIDE: usize = 12;

const KEYS: &str = "\
Enter            run, if the statement is complete, or else start a new line
Enter (again)    run it anyway, on an empty line
Ctrl+J, Alt+Enter   a new line in any case
Up, Down         in the first and last line: what was run before
PageUp, PageDown, Ctrl+Home, Ctrl+End   move through the answers
Alt+Left, Alt+Right   move wide tables sideways
Tab              go to the relations: Enter writes a query for one
Ctrl+C           stop what is running, or clear the input
Ctrl+D           leave, if the input is empty
Ctrl+Q           leave at once";

/// Which lines of the output to show.
pub enum Scroll {
    /// The first one that shows.
    Line(usize),
    /// From the start of a block, or the end if all of the rest fits.
    Block(usize),
    End,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Do(Task),
    /// What is running.
    Stop,
    Quit,
}

pub struct Busy {
    pub since: Instant,
    pub stopping: bool,
    /// To go back to if it fails.
    text: String,
}

pub struct App {
    pub name: String,
    pub input: Input,
    pub blocks: VecDeque<Block>,
    pub scroll: Scroll,
    pub left: usize,
    pub full: bool,
    pub rels: Vec<Rel>,
    /// The one chosen in the list, if the keys go there.
    pub chosen: Option<usize>,
    pub busy: Option<Busy>,
    /// Shown until the next key.
    pub message: Option<String>,
    /// How many lines of output there is room for.
    pub page: usize,
    history: Vec<String>,
    /// Which of them is in the input, and what was there before.
    back: Option<(usize, String)>,
}

impl App {
    pub fn new(name: &str) -> App {
        App {
            name: name.to_string(),
            input: Input::default(),
            blocks: VecDeque::new(),
            scroll: Scroll::End,
            left: 0,
            full: false,
            rels: Vec::new(),
            chosen: None,
            busy: None,
            message: None,
            page: 1,
            history: Vec::new(),
            back: None,
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.chosen = None;
        // Terminals send a return for each line.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.input.insert(&text);
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        self.message = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // AltGr is both of them on some systems, and types a character.
        if ctrl && !alt {
            return self.control(key.code);
        }
        match key.code {
            KeyCode::PageUp => self.scroll_by(-1),
            KeyCode::PageDown => self.scroll_by(1),
            KeyCode::Left if alt => self.left = self.left.saturating_sub(ASIDE),
            KeyCode::Right if alt => self.left += ASIDE,
            KeyCode::F(1) => self.help(),
            _ if self.chosen.is_some() => self.list_key(key.code),
            KeyCode::Tab if self.rels.is_empty() => {
                self.message = Some("there are no relations yet".into());
            }
            KeyCode::Tab => self.chosen = Some(0),
            KeyCode::Enter if alt => self.input.insert("\n"),
            KeyCode::Enter => return self.enter(),
            KeyCode::Up if !self.input.up() => self.earlier(),
            KeyCode::Down if !self.input.down() => self.later(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right => self.input.right(),
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Backspace if alt => self.input.delete_word(),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Char(c) if ctrl || !alt => self.input.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
        None
    }

    fn control(&mut self, code: KeyCode) -> Option<Action> {
        match code {
            KeyCode::Char('c') if self.busy.is_some() => return Some(Action::Stop),
            KeyCode::Char('c') => {
                self.chosen = None;
                self.back = None;
                self.input.set(String::new());
            }
            KeyCode::Char('q') => return Some(Action::Quit),
            KeyCode::Char('d') if self.input.text.is_empty() => {
                if self.busy.is_none() {
                    return Some(Action::Quit);
                }
                self.message = Some("still running: Ctrl+C stops it, Ctrl+Q leaves".into());
            }
            KeyCode::Char('d') => self.input.delete(),
            KeyCode::Char('j') => self.input.insert("\n"),
            KeyCode::Char('a') => self.input.home(),
            KeyCode::Char('e') => self.input.end(),
            KeyCode::Char('u') => self.input.delete_to_start(),
            KeyCode::Char('w') => self.input.delete_word(),
            KeyCode::Home => self.scroll = Scroll::Line(0),
            KeyCode::End => self.scroll = Scroll::End,
            _ => {}
        }
        None
    }

    fn scroll_by(&mut self, pages: isize) {
        // Drawing puts the place in there.
        if let Scroll::Line(n) = self.scroll {
            // Two lines stay in sight, one of them under the names of the columns.
            let step = self.page.saturating_sub(2).max(1) as isize;
            self.scroll = Scroll::Line(n.saturating_add_signed(pages * step));
        }
    }

    fn list_key(&mut self, code: KeyCode) {
        let Some(at) = self.chosen else { return };
        match code {
            KeyCode::Up => self.chosen = Some(at.saturating_sub(1)),
            KeyCode::Down => self.chosen = Some((at + 1).min(self.rels.len() - 1)),
            KeyCode::Home => self.chosen = Some(0),
            KeyCode::End => self.chosen = Some(self.rels.len() - 1),
            KeyCode::Tab | KeyCode::Esc => self.chosen = None,
            KeyCode::Enter => {
                self.chosen = None;
                if let Some((q, left_out)) = self.rels.get(at).map(query) {
                    if !left_out.is_empty() {
                        let names = left_out.join(", ");
                        self.message = Some(match q.contains(&format!("({}: ", left_out[0])) {
                            true => format!("rows with a null don't show: {names}"),
                            false => {
                                format!("left out, as rows with a null wouldn't show: {names}")
                            }
                        });
                    }
                    // Between other conditions, only the relation itself is of use.
                    match self.input.text.trim().is_empty() {
                        true => self.input.set(format!("?- {q} limit 100.")),
                        false => self.input.insert(&q),
                    }
                }
            }
            _ => {}
        }
    }

    fn enter(&mut self) -> Option<Action> {
        let text = self.input.text.trim().to_string();
        if text.is_empty() {
            return None;
        }
        let command = is_command(&text) && !text.contains('\n');
        if !command && !complete(&text) && !self.input.on_blank_last_line() {
            self.input.insert("\n");
            return None;
        }
        if self.busy.is_some() && text != ":quit" {
            self.message = Some("still running: Ctrl+C stops it".into());
            return None;
        }
        // Not trimmed at the start: an error's place counts from there.
        let src = self.input.text.clone();
        self.input.set(String::new());
        self.back = None;
        if self.history.last() != Some(&text) {
            self.history.push(text.clone());
        }
        let task = if command {
            match (text.as_str(), text.strip_prefix(":run ")) {
                (":quit", _) => return Some(Action::Quit),
                (":help", _) => {
                    self.help();
                    return None;
                }
                (":full", _) => {
                    self.full = !self.full;
                    let what = if self.full { "in full" } else { "cut" };
                    self.message = Some(format!("wide columns are now shown {what}"));
                    return None;
                }
                (":clear", _) => {
                    self.blocks.clear();
                    return None;
                }
                (":run", _) => {
                    self.message = Some("which file? `:run FILE`".into());
                    self.input.set(":run ".into());
                    return None;
                }
                (_, Some(path)) => Task::File(path.trim().to_string()),
                _ => Task::Command(text.clone()),
            }
        } else {
            Task::Run(src.clone())
        };
        self.add(vec![Block::asked(&text)]);
        self.busy = Some(Busy {
            since: Instant::now(),
            stopping: false,
            text: src,
        });
        Some(Action::Do(task))
    }

    fn help(&mut self) {
        let mut text = format!("{KEYS}\n\n");
        let own = [
            (":run FILE", "run a file"),
            (":full", "show wide columns in full, or cut them"),
            (":clear", "remove the answers from the screen"),
            (":quit", "leave"),
        ];
        for (name, what) in COMMANDS.iter().chain(&own) {
            text += &format!("{name:<16} {what}\n");
        }
        self.add(vec![Block::text(&text)]);
    }

    fn earlier(&mut self) {
        let at = match &self.back {
            Some((0, _)) => return,
            Some((i, _)) => i - 1,
            None if self.history.is_empty() => return,
            None => self.history.len() - 1,
        };
        let now = self.input.text.clone();
        let mine = self.back.take().map_or(now, |(_, mine)| mine);
        self.input.set(self.history[at].clone());
        self.back = Some((at, mine));
    }

    fn later(&mut self) {
        if let Some((i, mine)) = self.back.take() {
            match self.history.get(i + 1) {
                Some(text) => {
                    self.input.set(text.clone());
                    self.back = Some((i + 1, mine));
                }
                None => self.input.set(mine),
            }
        }
    }

    /// Show these, from the first one on.
    fn add(&mut self, blocks: Vec<Block>) {
        // With the question above, if that is what this answers.
        let asked = matches!(
            self.blocks.back(),
            Some(Block::Text {
                kind: Kind::Asked,
                ..
            })
        );
        let first = self.blocks.len() - usize::from(asked);
        self.blocks.extend(blocks);
        let mut rows: usize = self.blocks.iter().map(Block::rows).sum();
        let mut gone = 0;
        while self.blocks.len() > 1 && (rows > ROWS || self.blocks.len() > BLOCKS) {
            rows -= self.blocks.pop_front().map_or(0, |b| b.rows());
            gone += 1;
        }
        self.left = 0;
        self.scroll = Scroll::Block(first.saturating_sub(gone));
    }

    pub fn reply(&mut self, r: Reply) {
        let text = self.busy.take().map_or(String::new(), |b| b.text);
        if let Some(rels) = r.rels {
            self.rels = rels;
            self.chosen = match self.rels.len() {
                0 => None,
                n => self.chosen.map(|i| i.min(n - 1)),
            };
        }
        self.add(r.blocks);
        // Unless something else was typed since.
        if !self.input.text.is_empty() {
            return;
        }
        if let Some(p) = r.proposed {
            self.input.set(p);
            self.message = Some("change these if needed, then Enter runs them".into());
        } else if r.failed {
            self.input.set(text);
            if let Some((line, col)) = r.at {
                self.input.go(line, col);
            }
        }
    }

    /// Whether to tell it to stop again.
    pub fn stopping(&self) -> bool {
        self.busy.as_ref().is_some_and(|b| b.stopping)
    }

    pub fn status(&self) -> String {
        if let Some(m) = &self.message {
            return m.clone();
        }
        let Some(b) = &self.busy else {
            return match self.chosen {
                Some(_) => "Enter: query it   Tab: back".into(),
                None => "Enter: run   Tab: relations   F1: help   Ctrl+D: leave".into(),
            };
        };
        let took = b.since.elapsed();
        if took < Duration::from_millis(200) {
            return String::new();
        }
        let secs = took.as_secs_f64();
        match b.stopping {
            true => format!("stopping … {secs:.1} s   Ctrl+Q: leave without waiting"),
            false => format!("running … {secs:.1} s   Ctrl+C: stop"),
        }
    }
}

/// `p(id: Id, name: Name)`, or `p(X, Y)` for rules. And the columns that it leaves out,
/// since they may be null: a variable matches only rows with a value.
fn query(r: &Rel) -> (String, Vec<&str>) {
    let may_be_null = |ty: &str| ty.ends_with('?');
    // Then there is nothing to show without them.
    let all = r.columns.iter().all(|(_, ty)| may_be_null(ty));
    let mut left_out = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for (name, ty) in &r.columns {
        if may_be_null(ty) {
            left_out.push(name.as_str());
            if !all {
                continue;
            }
        }
        let mut var = name.clone();
        if let Some(c) = var.get_mut(..1) {
            c.make_ascii_uppercase();
        }
        // `_id` is a variable as it is. `X` twice would mean the same value.
        while names
            .iter()
            .any(|n| n.ends_with(&format!(" {var}")) || *n == var)
        {
            var.push('_');
        }
        names.push(match ty.is_empty() {
            true => var,
            false => format!("{name}: {var}"),
        });
    }
    (format!("{}({})", r.name, names.join(", ")), left_out)
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::super::draw::draw;
    use super::super::worker::Worker;
    use super::*;

    fn app() -> (App, Worker) {
        let w = Worker::start(":memory:").unwrap();
        let mut a = App::new(":memory:");
        a.reply(w.replies.recv().unwrap());
        (a, w)
    }

    fn press(a: &mut App, code: KeyCode) -> Option<Action> {
        a.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn ctrl(a: &mut App, c: char) -> Option<Action> {
        a.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    fn typed(a: &mut App, text: &str) {
        for c in text.chars() {
            assert_eq!(press(a, KeyCode::Char(c)), None);
        }
    }

    /// Press Enter and wait for the answer, if that ran something.
    fn enter(a: &mut App, w: &Worker) -> bool {
        match press(a, KeyCode::Enter) {
            Some(Action::Do(t)) => {
                assert!(w.send(t));
                a.reply(w.replies.recv().unwrap());
                true
            }
            other => {
                assert_eq!(other, None);
                false
            }
        }
    }

    fn run(a: &mut App, w: &Worker, text: &str) {
        a.input.set(String::new());
        a.paste(text);
        assert!(enter(a, w), "{text}");
    }

    fn screen(a: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(width, height)).unwrap();
        t.draw(|f| draw(a, f)).unwrap();
        let shown = t.backend().to_string();
        shown
            .lines()
            .map(|l| l.trim_matches('"').to_string())
            .collect()
    }

    fn sees(a: &mut App, text: &str) -> bool {
        let all = screen(a, 100, 30);
        all.iter().any(|l| l.contains(text))
    }

    #[test]
    fn enter_runs_what_is_complete() {
        let (mut a, w) = app();
        typed(&mut a, ".rel p(a: int, b: text) key a");
        assert!(enter(&mut a, &w));
        assert_eq!(a.input.text, "");
        assert_eq!(a.rels[0].name, "p");
        typed(&mut a, "p(1,");
        assert!(!enter(&mut a, &w));
        typed(&mut a, "ann).");
        ctrl(&mut a, 'j');
        typed(&mut a, "?- p(A, B).");
        assert!(enter(&mut a, &w));
        for text in [
            "p(1,",
            "(1 changed)",
            "A │ B",
            "1 │ ann",
            "(1 found)",
            "a: int",
        ] {
            assert!(
                sees(&mut a, text),
                "{text}\n{}",
                screen(&mut a, 100, 30).join("\n")
            );
        }
        // An empty line at the end shows what is wrong with it.
        typed(&mut a, "?- p(A B)");
        assert!(!enter(&mut a, &w));
        assert!(enter(&mut a, &w));
        assert!(sees(&mut a, "line 1, column 8"));
        assert_eq!(a.input.place(), (0, 7));
    }

    #[test]
    fn a_paste_never_runs_by_itself() {
        let (mut a, w) = app();
        a.paste(".rel p(a: int)\rp(1).\r\np(2).\n");
        assert_eq!(a.input.text, ".rel p(a: int)\np(1).\np(2).\n");
        assert!(a.busy.is_none());
        assert!(enter(&mut a, &w));
        assert!(sees(&mut a, "(2 changed)"));
        run(&mut a, &w, &"p(3).\n".repeat(1_000));
        assert!(sees(&mut a, "and 990 more lines"));
        press(&mut a, KeyCode::Up);
        assert_eq!(a.input.text.lines().count(), 1_000);
    }

    #[test]
    fn goes_back_to_earlier_input() {
        let (mut a, w) = app();
        run(&mut a, &w, ".rel p(a: int)\n\np(1).");
        run(&mut a, &w, "?- p(X).");
        typed(&mut a, "mine");
        press(&mut a, KeyCode::Up);
        assert_eq!(a.input.text, "?- p(X).");
        press(&mut a, KeyCode::Up);
        assert_eq!(a.input.place(), (2, 5));
        // Through its lines first.
        press(&mut a, KeyCode::Up);
        press(&mut a, KeyCode::Up);
        press(&mut a, KeyCode::Up);
        assert_eq!(a.input.place(), (0, 0));
        for _ in 0..4 {
            press(&mut a, KeyCode::Down);
        }
        assert_eq!(a.input.text, "mine");
    }

    #[test]
    fn keeps_what_failed_and_what_was_typed_since() {
        let (mut a, w) = app();
        run(&mut a, &w, "\n?- nothing(X).");
        assert_eq!(a.input.text, "\n?- nothing(X).");
        assert_eq!(a.input.place(), (1, 3));
        let Some(Action::Do(t)) = press(&mut a, KeyCode::Enter) else {
            panic!("nothing ran");
        };
        typed(&mut a, "?- new(X).");
        assert_eq!(press(&mut a, KeyCode::Enter), None);
        assert!(a.message.is_some());
        assert_eq!(ctrl(&mut a, 'c'), Some(Action::Stop));
        assert_eq!(ctrl(&mut a, 'q'), Some(Action::Quit));
        w.send(t);
        a.reply(w.replies.recv().unwrap());
        assert_eq!(a.input.text, "?- new(X).");
        // Now it clears the input, and then Ctrl+D leaves.
        assert_eq!(ctrl(&mut a, 'd'), None);
        assert_eq!(ctrl(&mut a, 'c'), None);
        assert_eq!(ctrl(&mut a, 'd'), Some(Action::Quit));
        w.finish();
    }

    #[test]
    fn the_list_writes_queries_that_run() {
        let (mut a, w) = app();
        press(&mut a, KeyCode::Tab);
        assert_eq!(a.chosen, None);
        let src = ".rel p(a: int, name: text?) key a .rel r(p: p, x: int) key p merge min(x)
            p(1, ann). p(2, null). r(P, 1) :- p(a: P). both(X, X, 3) :- p(X, _). n(count()) :- p(_, _).";
        run(&mut a, &w, src);
        let names: Vec<&str> = a.rels.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["p", "r", "both", "n"]);
        for (i, q) in [
            "?- p(a: A) limit 100.",
            "?- r(p: P, x: X) limit 100.",
            "?- both(X, X_, X3) limit 100.",
            "?- n(X1) limit 100.",
        ]
        .iter()
        .enumerate()
        {
            press(&mut a, KeyCode::Tab);
            for _ in 0..i {
                press(&mut a, KeyCode::Down);
            }
            assert!(sees(&mut a, "Enter: query it"));
            press(&mut a, KeyCode::Enter);
            assert_eq!(a.input.text, *q);
            assert_eq!(
                sees(&mut a, "left out, as rows with a null wouldn't show: name"),
                i == 0
            );
            assert!(enter(&mut a, &w));
            assert_eq!(a.input.text, "", "{q} failed");
            assert!(i > 0 || sees(&mut a, "(2 found)"));
        }
        typed(&mut a, "?- ");
        press(&mut a, KeyCode::Tab);
        press(&mut a, KeyCode::End);
        press(&mut a, KeyCode::Enter);
        assert_eq!(a.input.text, "?- n(X1)");
    }

    #[test]
    fn commands() {
        let (mut a, w) = app();
        run(&mut a, &w, ".rel p(a: int) p(1).");
        run(&mut a, &w, ":rels");
        assert!(sees(&mut a, ".rel p(a: int)"));
        run(&mut a, &w, ":propose");
        assert_eq!(a.input.text, "");
        run(&mut a, &w, ":nothing");
        assert!(sees(&mut a, "no command `:nothing`"));
        a.input.set(":help".into());
        assert!(!enter(&mut a, &w));
        assert!(sees(&mut a, ":explain"));
        a.input.set(":quit".into());
        assert_eq!(press(&mut a, KeyCode::Enter), Some(Action::Quit));
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("a.dl");
        std::fs::write(&file, "p(2).\n:log\np(ann).").unwrap();
        run(&mut a, &w, &format!(":run {}", file.display()));
        assert!(screen(&mut a, 200, 30)
            .iter()
            .any(|l| l.contains("a.dl:3:1: ")));
        run(&mut a, &w, "?- p(X).");
        assert!(sees(&mut a, "(2 found)"));
    }

    #[test]
    fn long_and_wide_answers() {
        let (mut a, w) = app();
        let facts: String = (0..500).map(|i| format!("p({i}, w{i}). ")).collect();
        run(&mut a, &w, &format!(".rel p(a: int, b: text) {facts}"));
        run(&mut a, &w, "?- p(A, B).");
        // From the start, and the names stay.
        assert!(sees(&mut a, "A   │ B") && sees(&mut a, "0   │ w0"));
        press(&mut a, KeyCode::PageDown);
        assert!(sees(&mut a, "A   │ B") && !sees(&mut a, "│ w0 "));
        a.key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
        assert!(sees(&mut a, "499 │ w499") && sees(&mut a, "(500 found)"));
        let long = "日本".repeat(60);
        run(
            &mut a,
            &w,
            &format!("p(1000, \"{long}\\n\u{1b}end\"). ?- p(1000, B)."),
        );
        assert!(sees(&mut a, "日… ") && !sees(&mut a, "u{1b}end"));
        a.input.set(":full".into());
        assert!(!enter(&mut a, &w));
        for _ in 0..16 {
            a.key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        }
        assert!(sees(&mut a, "\\n\\u{1b}end"));
        // Any size, with the cursor inside.
        press(&mut a, KeyCode::Tab);
        a.paste(&"é日\t\n".repeat(20));
        for (x, y) in [(1, 1), (2, 3), (10, 5), (71, 7), (300, 4), (20, 60)] {
            screen(&mut a, x, y);
            press(&mut a, KeyCode::Tab);
            screen(&mut a, x, y);
            press(&mut a, KeyCode::Tab);
        }
    }

    #[test]
    fn forgets_the_oldest_answers() {
        let mut a = App::new("x");
        for i in 0..5 {
            let rows = (0..ROWS / 3).map(|n| vec![format!("{i}.{n}")]);
            a.add(vec![Block::table(vec!["X".into()], rows)]);
        }
        assert!(a.blocks.len() <= 3);
        assert!(sees(&mut a, "4.0"));
        for _ in 0..2 * BLOCKS {
            a.add(vec![Block::note("n")]);
        }
        assert_eq!(a.blocks.len(), BLOCKS);
    }

    #[test]
    fn proposes_what_can_be_run() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("x.db");
        let conn = mentat_turso_conn::TursoConn::open(path.to_str().unwrap()).unwrap();
        use sql_traits::conn::SqlConn;
        conn.execute_batch("CREATE TABLE pet (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
            .unwrap();
        drop(conn);
        let w = Worker::start(path.to_str().unwrap()).unwrap();
        let mut a = App::new("x.db");
        a.reply(w.replies.recv().unwrap());
        assert!(sees(&mut a, ":propose"));
        run(&mut a, &w, ":propose");
        assert!(a.input.text.contains("pet("), "{}", a.input.text);
        assert!(enter(&mut a, &w));
        assert_eq!(a.rels[0].name, "pet");
    }
}
