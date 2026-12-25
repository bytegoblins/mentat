// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `match`: finding texts by their words.
//!
//! A column marked `search` gets four tables, filled when a query first needs
//! them and kept up to date from then on:
//!
//! - `_dl_words_…`: a number for each word, in sorted blocks of about 1 KB. Each
//!   word leaves out what it has in common with the one before;
//! - `_dl_docs_…`: a number for each row. A row gets a new, higher number each time its
//!   text changes. Where rowids and numbers both go up by one, a single entry has the
//!   first ones and how many there are (see [`Runs`]). Only a text that changes or goes
//!   is looked up here;
//! - `_dl_hits_…`: blocks of up to about 1 KB. Each is for one word and lists
//!   the texts that have it, with where it stands there. The key is the word's
//!   number and then the first text's, so the blocks of a word are next to each
//!   other. See [`Pack`] for what is in them;
//! - `_dl_sums_…`: the last numbers in use, and totals for the scores.
//!
//! A query looks its words up there, works out the scores here, and leaves rowids
//! and scores in a temporary table, which the rest of the query joins. For
//! `as of` there is no index: it splits all texts of that moment.
//!
//! Words that no text has any more stay in the first table. They have no hits.

#[cfg(any(test, fuzzing))]
pub mod fuzz;

use std::collections::hash_map::Entry as Place;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use sql_traits::conn::{SqlConn, SqlError, SqlRow, SqlValue};

use crate::ast::Value;
use crate::check::{Rel, T};
use crate::compile::quote;
use crate::db::Db;
use crate::error::{Error, Result};

/// Change this when texts are split differently, or the tables hold something
/// else. Indexes of another version are made again. If other rows would match,
/// change `store::VERSION` too.
const VERSION: i64 = 4;

/// `data`: a hash of an existing table's texts, which others may have changed.
pub(crate) const CATALOG: &str = "CREATE TABLE IF NOT EXISTS _dl_search (
    name TEXT PRIMARY KEY, version INTEGER NOT NULL, data INTEGER)";

/// Rows per statement, largest first. Few sizes, so that the database can keep
/// the statements.
const SIZES: [usize; 4] = [256, 32, 4, 1];

/// How large things may get, in bytes. Tests make them small.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// A block. Four of them fit in a page of the database.
    pub block: usize,
    /// The blocks to collect in memory before writing them.
    pub memory: usize,
    /// Not in bytes: how many texts to read at a time.
    pub texts: usize,
}

pub(crate) const LIMITS: Limits = Limits {
    block: 1000,
    memory: 32 << 20,
    texts: 8192,
};

/// What a word takes in memory, besides its blocks.
const WORD: usize = 200;

/// The rows of `_dl_sums_…`: the last number of a word and of a text, the number of
/// texts that have a word, and the number of words in all of them.
const LAST: i64 = 1;
const LAST_DOC: i64 = 2;
const TEXTS: i64 = 3;
const WORDS: i64 = 4;

/// How the atom that stands for a `match` is called.
const ATOM: &str = "match#";

/// What a search found: rowids and scores, and how many texts there are.
#[derive(Default)]
pub(crate) struct Hits {
    pub rows: Vec<(i64, f64)>,
    pub texts: f64,
}

/// A row that begins with the rowid, as one without it but with the score.
pub(crate) struct Scored<'a> {
    pub row: &'a dyn SqlRow,
    pub scores: &'a [bool],
    pub score: f64,
}

impl SqlRow for Scored<'_> {
    fn get_value(&self, i: usize) -> std::result::Result<SqlValue, SqlError> {
        match self.scores.get(i) {
            Some(true) => Ok(SqlValue::Real(self.score)),
            _ => self.row.get_value(i + 1),
        }
    }

    fn column_count(&self) -> usize {
        self.scores.len()
    }
}

/// Which column to search, and for what.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Search {
    pub rel: String,
    pub col: String,
    pub words: T,
}

impl Search {
    /// The name of a relation of rowids and scores. Everything is in it, so that
    /// the rest of the compiler needs to know nothing else.
    pub fn atom(&self) -> String {
        let words = match &self.words {
            T::Param(p) => format!("${p}"),
            T::Const(Value::Text(s)) => format!("={s}"),
            t => format!("={t:?}"),
        };
        format!("{ATOM}{}.{}{words}", self.rel, self.col)
    }

    pub fn of(atom: &str) -> Option<Search> {
        let s = atom.strip_prefix(ATOM)?;
        let (rel, s) = s.split_once('.')?;
        let at = s.find(['$', '='])?;
        let text = s[at + 1..].to_string();
        Some(Search {
            rel: rel.to_string(),
            col: s[..at].to_string(),
            words: match s.as_bytes()[at] {
                b'$' => T::Param(text),
                _ => T::Const(Value::Text(text)),
            },
        })
    }
}

/// The words of a text, in lower case: letters and digits, whatever the script.
/// Accents count.
struct Splitter<'a> {
    text: &'a str,
    at: usize,
}

fn splitter(text: &str) -> Splitter<'_> {
    Splitter { text, at: 0 }
}

/// Invisible: where a word may be broken at the end of a line.
const SOFT_HYPHEN: char = '\u{ad}';

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || ('\u{300}'..='\u{36f}').contains(&c) || c == SOFT_HYPHEN
}

impl Splitter<'_> {
    /// Put the next word in `word`, or return false.
    fn next_into(&mut self, word: &mut String) -> bool {
        word.clear();
        let rest = &self.text[self.at..];
        for (i, c) in rest.char_indices() {
            if c.is_ascii_alphanumeric() {
                word.push(c.to_ascii_lowercase());
            } else if in_word(c) {
                if c != SOFT_HYPHEN {
                    word.extend(c.to_lowercase());
                }
            } else if !word.is_empty() {
                self.at += i;
                return true;
            }
        }
        self.at = self.text.len();
        !word.is_empty()
    }
}

impl Iterator for Splitter<'_> {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        let mut word = String::new();
        self.next_into(&mut word).then_some(word)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Pattern {
    Exact(String),
    Prefix(String),
    /// With at most so many typing mistakes.
    Near(String, u32),
}

/// What to look for: phrases, most of them of one word. A text has to have all.
fn patterns(query: &str) -> Result<Vec<Vec<Pattern>>> {
    let mut out: Vec<Vec<Pattern>> = Vec::new();
    // Every second part is in quotes.
    for (i, part) in query.split('"').enumerate() {
        if i % 2 == 1 {
            out.push(phrase(part)?);
            continue;
        }
        for s in part.split_whitespace() {
            out.push(phrase(s)?);
        }
    }
    out.retain(|p| !p.is_empty());
    Ok(out)
}

/// Words that follow each other. `x-ray` is two of them.
fn phrase(s: &str) -> Result<Vec<Pattern>> {
    let mut out = Vec::new();
    let mut words = splitter(s);
    while let Some(w) = words.next() {
        let mut rest = s[words.at..].chars();
        out.push(match (rest.next(), rest.next()) {
            (Some('*'), _) => Pattern::Prefix(w),
            (Some('~'), Some(n)) if n.is_ascii_digit() => {
                let many = rest.next().is_some_and(|c| c.is_ascii_digit());
                let n = match n {
                    '1' if !many => 1,
                    '2' if !many => 2,
                    _ => {
                        return Err(Error::new(format!(
                            "`{w}~` in a `match` takes 1 or 2, the number of typing mistakes"
                        )))
                    }
                };
                words.at += 2;
                Pattern::Near(w, n)
            }
            _ => Pattern::Exact(w),
        });
    }
    Ok(out)
}

/// Where a `match` for `words` finds something in `text`, to mark it: ranges of
/// bytes, from first to last. Phrases are one range each. Ranges that overlap are
/// joined.
///
/// ```
/// let text = "Fire below, and a purple volcano.";
/// let mut out = String::new();
/// let mut last = 0;
/// for at in mentat_datalog::find_words(text, "fire volc*")? {
///     out += &format!("{}[{}]", &text[last..at.start], &text[at.clone()]);
///     last = at.end;
/// }
/// out += &text[last..];
/// assert_eq!(out, "[Fire] below, and a purple [volcano].");
/// # Ok::<(), mentat_datalog::Error>(())
/// ```
///
/// Use it on the texts that you show. It doesn't ask whether the text has all of
/// the words, as `match` does.
pub fn find_words(text: &str, words: &str) -> Result<Vec<Range<usize>>> {
    let wanted = patterns(words)?;
    let (mut found, mut near) = (Vec::new(), Near::default());
    let mut all: Vec<(String, Range<usize>)> = Vec::new();
    let (mut split, mut word, mut from) = (splitter(text), String::new(), 0);
    while split.next_into(&mut word) {
        let start = text[from..].find(|c| in_word(c) && c != SOFT_HYPHEN);
        all.push((word.clone(), from + start.unwrap_or(0)..split.at));
        from = split.at;
    }
    for phrase in &wanted {
        for some in all.windows(phrase.len()) {
            let mut pairs = phrase.iter().zip(some);
            if pairs.all(|(p, (w, _))| p.typos(w, &mut near).is_some()) {
                found.push(some[0].1.start..some[some.len() - 1].1.end);
            }
        }
    }
    found.sort_unstable_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in found {
        match out.last_mut() {
            Some(last) if r.start < last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    Ok(out)
}

pub(crate) fn check(query: &str) -> Result<()> {
    patterns(query).map(|_| ())
}

impl Pattern {
    /// The number of typing mistakes in `word`, if it matches.
    fn typos(&self, word: &str, near: &mut Near) -> Option<u32> {
        match self {
            Pattern::Exact(w) => (w == word).then_some(0),
            Pattern::Prefix(w) => word.starts_with(w.as_str()).then_some(0),
            Pattern::Near(w, n) => near.distance(w, word, *n),
        }
    }
}

/// Space for calculating distances.
#[derive(Default)]
struct Near {
    a: Vec<char>,
    b: Vec<char>,
    rows: [Vec<u32>; 3],
}

impl Near {
    /// As `edit_distance` in SQL, but only up to `most`.
    fn distance(&mut self, a: &str, b: &str, most: u32) -> Option<u32> {
        self.a.clear();
        self.a.extend(a.chars());
        self.b.clear();
        self.b.extend(b.chars());
        let (a, b) = (&self.a, &self.b);
        if a.len().abs_diff(b.len()) > most as usize {
            return None;
        }
        // The last two rows of the table, and the one being filled.
        let [before, last, row] = &mut self.rows;
        for r in [&mut *before, &mut *last, &mut *row] {
            r.clear();
            r.extend(0..=b.len() as u32);
        }
        let mut least = 0;
        for i in 1..=a.len() {
            row[0] = i as u32;
            let mut now = row[0];
            for j in 1..=b.len() {
                let replace = last[j - 1] + u32::from(a[i - 1] != b[j - 1]);
                let mut n = replace.min(last[j] + 1).min(row[j - 1] + 1);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    n = n.min(before[j - 2] + 1);
                }
                row[j] = n;
                now = now.min(n);
            }
            // A swap goes back two rows.
            if now.min(least) > most {
                return None;
            }
            least = now;
            std::mem::swap(before, last);
            std::mem::swap(last, row);
        }
        Some(last[b.len()]).filter(|n| *n <= most)
    }
}

/// A number, 7 bits a byte.
fn put(out: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        out.push((n & 127) as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

/// The next number. Bytes that make no sense give some number.
fn take(bytes: &mut &[u8]) -> u64 {
    let (mut n, mut shift) = (0, 0);
    while let Some((b, rest)) = bytes.split_first() {
        *bytes = rest;
        n |= u64::from(b & 127).checked_shl(shift).unwrap_or(0);
        shift += 7;
        if b & 128 == 0 {
            break;
        }
    }
    n
}

/// The sign goes last, so that small numbers stay short.
fn fold(n: i64) -> u64 {
    ((n << 1) ^ (n >> 63)) as u64
}

fn unfold(n: u64) -> i64 {
    (n >> 1) as i64 ^ -((n & 1) as i64)
}

/// One text in a block.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Entry<'a> {
    doc: i64,
    row: i64,
    /// How many words the text has.
    len: u32,
    /// How often it has this one.
    times: u32,
    /// Where: the first position, and then the steps to the next ones.
    at: &'a [u8],
}

const SHIFTED: u64 = 1;
const REPEATED: u64 = 2;

/// Blocks of one word, one after the other. For each text they have
///
/// - how much higher its number is than the last one, or than the block's;
/// - the difference between rowid and number, if it isn't that of the last one;
/// - how many words the text has;
/// - how often it has this one, if more than once;
/// - the positions.
///
/// Most of the time that is 3 or 4 bytes.
#[derive(Default)]
struct Pack {
    bytes: Vec<u8>,
    /// For each block, the number in its key and where it starts.
    blocks: Vec<(i64, usize)>,
    /// The last text, and rowid less number.
    doc: i64,
    shift: i64,
    /// The length that the first block has in the database.
    stored: Option<usize>,
}

impl Pack {
    /// Go on with a block of the database.
    fn load(key: i64, bytes: Vec<u8>) -> Pack {
        let (doc, shift) = match entries(key, &bytes).last() {
            Some(e) => (e.doc, e.row.wrapping_sub(e.doc)),
            None => (key, 0),
        };
        Pack {
            blocks: vec![(key, 0)],
            doc,
            shift,
            stored: Some(bytes.len()),
            bytes,
        }
    }

    /// An empty block with a key.
    fn new(key: i64) -> Pack {
        Pack {
            stored: Some(0),
            ..Pack::load(key, Vec::new())
        }
    }

    /// Add a text with a higher number than all others. Start another block if
    /// this one would get longer than `most`.
    fn push(&mut self, e: Entry<'_>, most: usize) {
        let from = self.bytes.len();
        let start = self.blocks.last().map(|b| b.1);
        if start.is_some() {
            self.write(e);
        }
        if start.map_or(true, |s| from > s && self.bytes.len() - s > most) {
            self.bytes.truncate(from);
            if self.blocks.is_empty() {
                // Most words have just one.
                self.blocks.reserve_exact(1);
            }
            self.blocks.push((e.doc, from));
            (self.doc, self.shift) = (e.doc, 0);
            self.write(e);
        }
        self.doc = e.doc;
        self.shift = e.row.wrapping_sub(e.doc);
    }

    fn write(&mut self, e: Entry<'_>) {
        let out = &mut self.bytes;
        let shift = e.row.wrapping_sub(e.doc);
        let by = shift.wrapping_sub(self.shift);
        let mut head = ((e.doc - self.doc) as u64) << 2;
        head |= if by != 0 { SHIFTED } else { 0 };
        head |= if e.times > 1 { REPEATED } else { 0 };
        put(out, head);
        if by != 0 {
            put(out, fold(by));
        }
        put(out, e.len.into());
        if e.times > 1 {
            put(out, e.times.into());
        }
        out.extend(e.at);
    }

    /// The numbers and contents of the blocks.
    fn parts(&self) -> impl Iterator<Item = (i64, &[u8])> {
        let ends = self.blocks.iter().skip(1).map(|b| b.1);
        let ends = ends.chain([self.bytes.len()]);
        self.blocks
            .iter()
            .zip(ends)
            .map(|((k, from), to)| (*k, &self.bytes[*from..to]))
    }
}

/// Rowids and numbers of texts: from where to where both go up by one.
#[derive(Default)]
struct Runs(Vec<Run>);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    row: i64,
    doc: i64,
    /// How many texts it has.
    n: i64,
}

impl Run {
    /// How far into the run `row` is.
    fn at(&self, row: i64) -> Option<i64> {
        let at = row.checked_sub(self.row)?;
        (0..self.n).contains(&at).then_some(at)
    }

    /// Whether `row` with `doc` would be the next one.
    fn ends_at(&self, row: i64, doc: i64) -> bool {
        self.row.checked_add(self.n) == Some(row) && self.doc + self.n == doc
    }

    /// Without the texts at `gone`, which are in order.
    fn without(&self, gone: &[i64]) -> Runs {
        let mut out = Vec::new();
        let mut from = 0;
        for to in gone.iter().copied().chain([self.n]) {
            if to > from {
                out.push(Run {
                    row: self.row + from,
                    doc: self.doc + from,
                    n: to - from,
                });
            }
            from = to + 1;
        }
        Runs(out)
    }
}

impl Runs {
    fn push(&mut self, row: i64, doc: i64) {
        match self.0.last_mut() {
            Some(r) if r.ends_at(row, doc) => r.n += 1,
            _ => self.0.push(Run { row, doc, n: 1 }),
        }
    }

    fn values(&self) -> Vec<SqlValue> {
        let all = self.0.iter();
        all.flat_map(|r| [r.row.into(), r.doc.into(), r.n.into()])
            .collect()
    }
}

/// The texts in a block, in order.
fn entries(key: i64, mut bytes: &[u8]) -> impl Iterator<Item = Entry<'_>> {
    let (mut doc, mut shift) = (key, 0i64);
    std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        let head = take(&mut bytes);
        doc = doc.wrapping_add((head >> 2) as i64);
        if head & SHIFTED != 0 {
            shift = shift.wrapping_add(unfold(take(&mut bytes)));
        }
        let len = take(&mut bytes) as u32;
        let times = match head & REPEATED {
            0 => 1,
            _ => take(&mut bytes) as u32,
        };
        let from = bytes;
        // Broken data could promise more than there is.
        let mut there = 0;
        while there < times && !bytes.is_empty() {
            // Only the last byte of a number is below 128.
            let n = bytes.iter().position(|b| b & 128 == 0);
            bytes = &bytes[n.map_or(bytes.len(), |n| n + 1)..];
            there += 1;
        }
        Some(Entry {
            doc,
            row: doc.wrapping_add(shift),
            len,
            times: there,
            at: &from[..from.len() - bytes.len()],
        })
    })
}

/// One block of words, or several if one would get longer than `most`. Each comes
/// with a text that is at most its first word and above the last word before it.
fn pack_words(words: &[(&str, i64)], most: usize) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = vec![Default::default()];
    let (mut last, mut number) = ("", 0);
    for (word, id) in words {
        let one = |last: &str, number: i64| {
            let mut out = Vec::new();
            let same = last.bytes().zip(word.bytes());
            let same = same.take_while(|(a, b)| a == b).count();
            put(&mut out, same as u64);
            put(&mut out, (word.len() - same) as u64);
            out.extend(&word.as_bytes()[same..]);
            put(&mut out, fold(id - number));
            out
        };
        let next = one(last, number);
        match out.last_mut() {
            Some((_, b)) if b.is_empty() || b.len() + next.len() <= most => b.extend(next),
            _ => out.push((word.to_string(), one("", 0))),
        }
        (last, number) = (word, *id);
    }
    out
}

/// As `pack_words`, with the words shared out evenly. Otherwise a full block
/// would lose just one word, and again with the next new one.
fn share_words(words: &[(&str, i64)], most: usize) -> Vec<(String, Vec<u8>)> {
    let blocks = pack_words(words, most);
    if blocks.len() == 1 {
        return blocks;
    }
    let total: usize = blocks.iter().map(|b| b.1.len()).sum();
    pack_words(words, total / blocks.len() + 1)
}

/// Pass on the words of a block and their numbers.
fn each_word(mut bytes: &[u8], mut f: impl FnMut(&str, i64)) {
    let (mut word, mut id) = (Vec::new(), 0i64);
    while !bytes.is_empty() {
        word.truncate(take(&mut bytes) as usize);
        let n = (take(&mut bytes) as usize).min(bytes.len());
        word.extend(&bytes[..n]);
        bytes = &bytes[n..];
        id = id.wrapping_add(unfold(take(&mut bytes)));
        if let Ok(w) = std::str::from_utf8(&word) {
            f(w, id);
        }
    }
}

/// Words of texts, by the order in which they first came.
#[derive(Default)]
struct Words {
    index: HashMap<String, u32>,
    /// The words of the texts, and their positions there.
    tokens: Vec<(u32, u32)>,
    word: String,
    at: Vec<u8>,
}

impl Words {
    /// Add a text's words to `tokens`. Returns how many there are.
    fn split(&mut self, text: &str) -> u32 {
        let (mut words, mut len) = (splitter(text), 0);
        while words.next_into(&mut self.word) {
            let new = self.index.len() as u32;
            let id = match self.index.get(&self.word) {
                Some(id) => *id,
                None => {
                    self.index.insert(self.word.clone(), new);
                    new
                }
            };
            self.tokens.push((id, len));
            len += 1;
        }
        len
    }

    /// Pass on, for each word of a text, how often it has it and where. The
    /// text's tokens are those in `from..to`.
    fn hits(&mut self, from: usize, to: usize, mut f: impl FnMut(u32, u32, &[u8])) {
        let tokens = &mut self.tokens[from..to];
        tokens.sort_unstable();
        for same in tokens.chunk_by(|a, b| a.0 == b.0) {
            self.at.clear();
            let mut last = 0;
            for (_, p) in same {
                put(&mut self.at, (p - last).into());
                last = *p;
            }
            f(same[0].0, same.len() as u32, &self.at);
        }
    }
}

/// A text that has a word or a phrase.
#[derive(Clone, Copy, Debug)]
struct Found {
    doc: i64,
    row: i64,
    len: u32,
    times: u32,
    /// The fewest typing mistakes, of all the places.
    typos: u32,
    /// Where its places start in `Texts::at`.
    at: usize,
}

/// Texts by number, in order.
#[derive(Default)]
struct Texts {
    found: Vec<Found>,
    /// Where the word or phrase ends, each time, and with how many typing
    /// mistakes. Empty if nobody asked: only phrases need it.
    at: Vec<(u32, u32)>,
}

impl Texts {
    fn push(&mut self, e: Entry<'_>, typos: u32, places: bool) {
        self.found.push(Found {
            doc: e.doc,
            row: e.row,
            len: e.len,
            times: e.times,
            typos,
            at: self.at.len(),
        });
        if places {
            let (mut bytes, mut p) = (e.at, 0u32);
            for _ in 0..e.times {
                p = p.wrapping_add(take(&mut bytes) as u32);
                self.at.push((p, typos));
            }
        }
    }

    fn places(&self, f: &Found) -> &[(u32, u32)] {
        self.at.get(f.at..f.at + f.times as usize).unwrap_or(&[])
    }

    /// Put texts that have several of the words together.
    fn merge(mut self) -> Texts {
        self.found.sort_unstable_by_key(|f| f.doc);
        let mut out = Texts::default();
        out.at.reserve(self.at.len());
        for same in self.found.chunk_by(|a, b| a.doc == b.doc) {
            let at = out.at.len();
            for f in same {
                out.at.extend(self.places(f));
            }
            if same.len() > 1 {
                out.at[at..].sort_unstable();
            }
            out.found.push(Found {
                times: same.iter().map(|f| f.times).sum(),
                typos: same.iter().map(|f| f.typos).min().unwrap_or(0),
                at,
                ..same[0]
            });
        }
        out
    }
}

/// Those in which `b` comes right after `a`.
fn follow(a: &Texts, b: &Texts) -> Texts {
    let mut out = Texts::default();
    let mut rest = b.found.iter().peekable();
    for f in &a.found {
        while rest.next_if(|g| g.doc < f.doc).is_some() {}
        let Some(g) = rest.next_if(|g| g.doc == f.doc) else {
            continue;
        };
        let at = out.at.len();
        let mut next = b.places(g).iter().peekable();
        for (p, n) in a.places(f) {
            while next.next_if(|q| q.0 <= *p).is_some() {}
            if let Some(q) = next.next_if(|q| q.0 == p + 1) {
                out.at.push((p + 1, n + q.1));
            }
        }
        if let Some(typos) = out.at[at..].iter().map(|p| p.1).min() {
            let times = (out.at.len() - at) as u32;
            out.found.push(Found {
                times,
                typos,
                at,
                ..*f
            });
        }
    }
    out
}

/// The usual constants of BM25: how soon repeating a word stops helping, and how
/// much a long text loses.
const REPEAT: f64 = 1.2;
const LENGTH: f64 = 0.75;

/// Rowids and scores of the texts that have all of `parts`.
fn score(parts: &[Texts], texts: f64, words: f64) -> Vec<(i64, f64)> {
    struct Sum {
        doc: i64,
        row: i64,
        score: f64,
        typos: u32,
    }
    let mut all: Vec<Sum> = Vec::new();
    // More than any text can score.
    let mut most = 0.0;
    for (i, part) in parts.iter().enumerate() {
        // Rare words count for more.
        let n = part.found.len() as f64;
        let rare = (1.0 + (texts - n + 0.5) / (n + 0.5)).ln();
        most += rare * (REPEAT + 1.0);
        let one = |f: &Found| {
            let times = f64::from(f.times);
            let long = 1.0 - LENGTH + LENGTH * f64::from(f.len) * texts / words;
            rare * times * (REPEAT + 1.0) / (times + REPEAT * long)
        };
        if i == 0 {
            all.extend(part.found.iter().map(|f| Sum {
                doc: f.doc,
                row: f.row,
                score: one(f),
                typos: f.typos,
            }));
            continue;
        }
        let mut rest = part.found.iter().peekable();
        all.retain_mut(|s| {
            while rest.next_if(|f| f.doc < s.doc).is_some() {}
            let same = rest.next_if(|f| f.doc == s.doc);
            if let Some(f) = same {
                s.score += one(f);
                s.typos += f.typos;
            }
            same.is_some()
        });
    }
    let row = |s: Sum| (s.row, s.score - f64::from(s.typos) * most);
    let mut out: Vec<(i64, f64)> = all.into_iter().map(row).collect();
    out.sort_unstable_by_key(|s| s.0);
    out
}

/// The tables of one index.
struct Tables {
    name: String,
    words: String,
    docs: String,
    hits: String,
    sums: String,
}

fn tables(rel: &str, col: &str) -> Tables {
    let name = format!("{rel}.{col}");
    let table = |what: &str| quote(&format!("_dl_{what}_{name}"));
    Tables {
        words: table("words"),
        docs: table("docs"),
        hits: table("hits"),
        sums: table("sums"),
        name,
    }
}

fn marks(row: &str, n: usize) -> String {
    vec![row; n].join(", ")
}

/// A row that is written or was there: its rowid and all of its columns.
pub(crate) type Row = (i64, Vec<Value>);

fn text(v: &Value) -> &str {
    match v {
        Value::Text(s) => s,
        _ => "",
    }
}

/// Words to look up one by one.
const FEW: usize = 64;

/// The numbers of the texts that a word's key can have.
const DOCS: i64 = (1 << 32) - 1;

impl<C: SqlConn> Db<C> {
    /// Tests use this to get many blocks from few texts.
    #[doc(hidden)]
    pub fn set_search_limits(&mut self, block: usize, memory: usize, texts: usize) {
        self.limits = Limits {
            block,
            memory,
            texts,
        };
    }

    /// The columns of `rel` whose index is there and right, by position. Ask
    /// before a change and pass it on, since the index has to follow. One that is
    /// out of date goes, and the next search makes it again.
    pub(crate) fn live(&self, rel: &Rel) -> Result<Vec<usize>> {
        let mut out = Vec::new();
        for i in &rel.search {
            let t = tables(&rel.name, &rel.cols[*i].name);
            if self.is_live(rel, *i, &t)? {
                out.push(*i);
            }
        }
        Ok(out)
    }

    fn is_live(&self, rel: &Rel, col: usize, t: &Tables) -> Result<bool> {
        if !self.known.fresh.borrow().contains(&t.name) {
            let mut made = None;
            let sql = "SELECT version, data FROM _dl_search WHERE name = ?";
            self.conn.query(sql, &[t.name.as_str().into()], &mut |r| {
                made = Some((r.get_i64(0)?, r.get_opt_i64(1)?));
                Ok(())
            })?;
            let Some((version, data)) = made else {
                return Ok(false);
            };
            let right = self.is_sealed(rel)? || {
                // Of our own tables we don't keep a hash of the texts.
                self.tx.scanned.borrow_mut().insert(t.name.clone());
                rel.adopted && data == self.search_data(rel, col)?
            };
            if version != VERSION || !right {
                self.drop_search(&t.name)?;
                return Ok(false);
            }
            self.known.fresh.borrow_mut().insert(t.name.clone());
        }
        // `VACUUM` gives rows new rowids, without gaps. So if the last one is
        // still the same, all are.
        let last = |of: &str, from: &str| -> Result<Option<i64>> {
            let mut last = None;
            let sql = format!("SELECT {of} FROM {from} ORDER BY _rowid_ DESC LIMIT 1");
            self.conn.query_cached(&sql, &[], &mut |r| {
                last = r.get_opt_i64(0)?;
                Ok(())
            })?;
            Ok(last)
        };
        if last("_rowid_", &quote(&rel.table))? != last("row + (n - 1)", &t.docs)? {
            self.drop_search(&t.name)?;
            return Ok(false);
        }
        Ok(true)
    }

    /// Others can write to an existing table while we don't have it open. The
    /// index goes by rowid, so those count too.
    fn search_data(&self, rel: &Rel, col: usize) -> Result<Option<i64>> {
        if !rel.adopted {
            return Ok(None);
        }
        let mut hash = DefaultHasher::new();
        let sql = format!(
            "SELECT _rowid_, {} FROM {} ORDER BY _rowid_",
            quote(&rel.cols[col].sql),
            quote(&rel.table)
        );
        self.conn.query(&sql, &[], &mut |r| {
            r.get_i64(0)?.hash(&mut hash);
            match r.get_value(1)? {
                SqlValue::Text(s) => s.hash(&mut hash),
                _ => 0u8.hash(&mut hash),
            }
            Ok(())
        })?;
        Ok(Some(hash.finish() as i64))
    }

    pub(crate) fn drop_search(&self, name: &str) -> Result<()> {
        self.known.fresh.borrow_mut().remove(name);
        for what in ["words", "docs", "hits", "sums"] {
            let table = quote(&format!("_dl_{what}_{name}"));
            self.conn
                .execute_batch(&format!("DROP TABLE IF EXISTS {table}"))?;
        }
        self.wrote();
        let sql = "DELETE FROM _dl_search WHERE name = ?";
        self.conn.execute(sql, &[name.into()])?;
        Ok(())
    }

    /// Index all rows. Everything goes to the database in the order in which it
    /// stays there, so it only ever appends.
    fn build(&self, rel: &Rel, col: usize) -> Result<()> {
        let t = tables(&rel.name, &rel.cols[col].name);
        self.conn.execute_batch(&format!(
            "CREATE TABLE {words} (id INTEGER PRIMARY KEY, first TEXT NOT NULL UNIQUE,
                 words BLOB NOT NULL);
             CREATE TABLE {} (row INTEGER PRIMARY KEY, doc INTEGER NOT NULL, n INTEGER NOT NULL);
             CREATE TABLE {} (id INTEGER PRIMARY KEY, at BLOB NOT NULL);
             CREATE TABLE {sums} (id INTEGER PRIMARY KEY, n INTEGER NOT NULL);
             INSERT INTO {sums} VALUES ({LAST}, 0), ({LAST_DOC}, 0), ({TEXTS}, 0), ({WORDS}, 0);
             INSERT INTO {words} VALUES (1, '', x'')",
            t.docs,
            t.hits,
            words = t.words,
            sums = t.sums
        ))?;
        let (mut words, mut packs) = (Words::default(), Vec::<Pack>::new());
        // The numbers of the words that are written, by their order in `words`.
        let mut ids: Vec<i64> = Vec::new();
        let (mut doc, mut size, mut texts, mut total) = (0, 0, 0, 0);
        let mut runs = Runs::default();
        let mut last = None;
        while self.next_texts(rel, col, &mut last, &mut |row, text| {
            doc += 1;
            words.tokens.clear();
            let len = words.split(text);
            texts += i64::from(len > 0);
            total += i64::from(len);
            runs.push(row, doc);
            packs.resize_with(words.index.len(), Pack::default);
            words.hits(0, words.tokens.len(), |w, times, at| {
                let p = &mut packs[w as usize];
                let before = p.bytes.len();
                size += if before == 0 { WORD } else { 0 };
                let e = Entry {
                    doc,
                    row,
                    len,
                    times,
                    at,
                };
                p.push(e, self.limits.block);
                size += p.bytes.len() - before;
            });
        })? {
            // The last one may get longer.
            if let Some(open) = runs.0.pop() {
                self.insert_rows(&t.docs, 3, &runs.values())?;
                runs = Runs(vec![open]);
            }
            if size > self.limits.memory {
                self.write_words(&t, &words.index, &mut ids)?;
                self.write_blocks(&t, &mut packs, &ids)?;
                size = 0;
            }
        }
        self.insert_rows(&t.docs, 3, &runs.values())?;
        self.write_words(&t, &words.index, &mut ids)?;
        self.write_blocks(&t, &mut packs, &ids)?;
        if doc > DOCS {
            return Err(too_many(&t));
        }
        self.add_sums(&t, &[(LAST_DOC, doc), (TEXTS, texts), (WORDS, total)])?;
        let data = self.search_data(rel, col)?;
        self.wrote();
        let sql = "INSERT INTO _dl_search VALUES (?, ?, ?)";
        let data = data.map_or(SqlValue::Null, SqlValue::Integer);
        self.conn
            .execute(sql, &[t.name.as_str().into(), VERSION.into(), data])?;
        self.tx.scanned.borrow_mut().insert(t.name.clone());
        self.known.fresh.borrow_mut().insert(t.name);
        Ok(())
    }

    /// Pass on rowids and texts of a column, by rowid, from after `last`. False
    /// if there are none left.
    fn next_texts(
        &self,
        rel: &Rel,
        col: usize,
        last: &mut Option<i64>,
        f: &mut dyn FnMut(i64, &str),
    ) -> Result<bool> {
        // No rowid is above the largest int, but the smallest one is one.
        let sql = format!(
            "SELECT _rowid_, {} FROM {} WHERE {} ORDER BY _rowid_ LIMIT {}",
            quote(&rel.cols[col].sql),
            rel.from(),
            if last.is_some() {
                "_rowid_ > ?"
            } else {
                "? IS NULL"
            },
            self.limits.texts
        );
        let from = last.map_or(SqlValue::Null, SqlValue::Integer);
        let mut any = false;
        self.conn.query(&sql, &[from], &mut |r| {
            let row = r.get_i64(0)?;
            (any, *last) = (true, Some(row));
            match r.get_value(1)? {
                SqlValue::Text(s) => f(row, &s),
                _ => f(row, ""),
            }
            Ok(())
        })?;
        Ok(any)
    }

    /// Give numbers to the words that have none yet.
    fn write_words(
        &self,
        t: &Tables,
        words: &HashMap<String, u32>,
        ids: &mut Vec<i64>,
    ) -> Result<()> {
        ids.resize(words.len(), 0);
        let mut new: Vec<(&str, u32)> = words
            .iter()
            .filter(|w| ids[*w.1 as usize] == 0)
            .map(|(w, i)| (w.as_str(), *i))
            .collect();
        new.sort_unstable();
        let names: Vec<&str> = new.iter().map(|w| w.0).collect();
        for (id, (_, i)) in self.numbers(t, &names, true)?.into_iter().zip(&new) {
            ids[*i as usize] = id;
        }
        Ok(())
    }

    /// The numbers of words, which have to be in order. Those that have none
    /// get one with `add`, and are 0 without.
    fn numbers(&self, t: &Tables, words: &[&str], add: bool) -> Result<Vec<i64>> {
        let before = self.sum(t, LAST)?;
        let mut last = before;
        let mut out: Vec<i64> = Vec::with_capacity(words.len());
        while let Some(word) = words.get(out.len()) {
            let Some((id, bytes)) = self.word_block(t, word)? else {
                return Err(Error::new(format!("the index `{}` is broken", t.name)));
            };
            // The words of this block, up to where the next block starts. For
            // a few words, it takes longer to ask where that is than to find a
            // block twice.
            let rest = &words[out.len()..];
            let mut until = None;
            if rest.len() > FEW {
                let sql = format!(
                    "SELECT first FROM {} WHERE first > ? ORDER BY first LIMIT 1",
                    t.words
                );
                self.conn.query_cached(&sql, &[(*word).into()], &mut |r| {
                    until = Some(r.get_text(0)?);
                    Ok(())
                })?;
            }
            // Which of them are there. Both lists are in order.
            let (from, mut missing) = (out.len(), false);
            each_word(&bytes, |w, id| {
                while let Some(next) = words.get(out.len()).filter(|n| **n <= w) {
                    missing |= *next != w;
                    out.push(if *next == w { id } else { 0 });
                }
            });
            let here = match &until {
                Some(u) => rest.partition_point(|w| *w < u.as_str()),
                None if rest.len() > FEW => rest.len(),
                None => 1,
            };
            let here = here.max(out.len() - from);
            missing |= from + here > out.len();
            out.resize(from + here, 0);
            if !missing || !add {
                continue;
            }
            let mut have: Vec<(String, i64)> = Vec::new();
            each_word(&bytes, |w, id| have.push((w.to_string(), id)));
            let mut all: Vec<(&str, i64)> = have.iter().map(|h| (h.0.as_str(), h.1)).collect();
            for (w, id) in rest.iter().zip(&mut out[from..]).filter(|w| *w.1 == 0) {
                last += 1;
                *id = last;
                all.push((w, last));
            }
            all.sort_unstable();
            let mut blocks = share_words(&all, self.limits.block).into_iter();
            if let Some((_, bytes)) = blocks.next() {
                let sql = format!("UPDATE {} SET words = ? WHERE id = ?", t.words);
                let args = [SqlValue::Blob(bytes), id.into()];
                self.conn.execute_cached(&sql, &args)?;
            }
            let new: Vec<SqlValue> = blocks
                .flat_map(|(first, b)| [SqlValue::Null, first.into(), SqlValue::Blob(b)])
                .collect();
            self.insert_rows(&t.words, 3, &new)?;
        }
        if last > before {
            self.add_sums(t, &[(LAST, last - before)])?;
        }
        Ok(out)
    }

    /// The block for a word: its key and contents. There is always one.
    fn word_block(&self, t: &Tables, word: &str) -> Result<Option<(i64, Vec<u8>)>> {
        let mut out = None;
        let sql = format!(
            "SELECT id, words FROM {} WHERE first <= ? ORDER BY first DESC LIMIT 1",
            t.words
        );
        self.conn.query_cached(&sql, &[word.into()], &mut |r| {
            if let SqlValue::Blob(b) = r.get_value(1)? {
                out = Some((r.get_i64(0)?, b));
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// Write blocks in the order of their keys, and empty `packs`, which are in
    /// the order of `ids`.
    fn write_blocks(&self, t: &Tables, packs: &mut [Pack], ids: &[i64]) -> Result<()> {
        let mut order: Vec<usize> = (0..packs.len()).collect();
        order.sort_unstable_by_key(|i| ids[*i]);
        let mut rows: Vec<SqlValue> = Vec::new();
        for i in order {
            let p = std::mem::take(&mut packs[i]);
            for (n, (doc, bytes)) in p.parts().enumerate() {
                let key = (ids[i] << 32 | doc).into();
                match p.stored.filter(|_| n == 0) {
                    None => rows.extend([key, SqlValue::Blob(bytes.to_vec())]),
                    Some(len) if len == bytes.len() => {}
                    Some(_) => {
                        let sql = format!("UPDATE {} SET at = ? WHERE id = ?", t.hits);
                        let args = [SqlValue::Blob(bytes.to_vec()), key];
                        self.conn.execute_cached(&sql, &args)?;
                    }
                }
            }
            if rows.len() >= 2 * SIZES[0] {
                self.insert_rows(&t.hits, 2, &rows)?;
                rows.clear();
            }
        }
        self.insert_rows(&t.hits, 2, &rows)
    }

    /// Take rows that were just written into the indexes of `cols`.
    pub(crate) fn add_rows(&self, rel: &Rel, cols: &[usize], rows: &[Row]) -> Result<()> {
        for c in cols {
            let t = tables(&rel.name, &rel.cols[*c].name);
            self.add_texts(&t, *c, rows)?;
        }
        Ok(())
    }

    fn add_texts(&self, t: &Tables, col: usize, rows: &[Row]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let first = self.sum(t, LAST_DOC)? + 1;
        if first + rows.len() as i64 > DOCS {
            return Err(too_many(t));
        }
        // Words with higher numbers have no blocks yet.
        let known = self.sum(t, LAST)?;
        let mut words = Words::default();
        let mut runs = Runs::default();
        // The number of words, and where the tokens end.
        let mut ends: Vec<(u32, usize)> = Vec::with_capacity(rows.len());
        for (doc, (row, vals)) in (first..).zip(rows) {
            let len = words.split(text(&vals[col]));
            ends.push((len, words.tokens.len()));
            runs.push(*row, doc);
        }
        // The first may go on where the ones before it end.
        if let Some(r) = runs.0.first().copied() {
            if let Some(b) = self
                .run_before(t, r.row)?
                .filter(|b| b.ends_at(r.row, r.doc))
            {
                let sql = format!("UPDATE {} SET n = ? WHERE row = ?", t.docs);
                self.conn
                    .execute_cached(&sql, &[(b.n + r.n).into(), b.row.into()])?;
                runs.0.remove(0);
            }
        }
        self.insert_rows(&t.docs, 3, &runs.values())?;
        let texts = ends.iter().filter(|e| e.0 > 0).count() as i64;
        let total = words.tokens.len() as i64;
        let sums = [
            (LAST_DOC, rows.len() as i64),
            (TEXTS, texts),
            (WORDS, total),
        ];
        self.add_sums(t, &sums)?;

        let mut ids = Vec::new();
        self.write_words(t, &words.index, &mut ids)?;
        let mut packs: Vec<Pack> = Vec::new();
        packs.resize_with(ids.len(), Pack::default);
        let mut order: Vec<usize> = (0..ids.len()).filter(|i| ids[*i] <= known).collect();
        order.sort_unstable_by_key(|i| ids[*i]);
        for i in order {
            if let Some((key, bytes)) = self.block(t, ids[i] << 32 | DOCS)? {
                packs[i] = Pack::load(key & DOCS, bytes);
            }
        }
        let mut from = 0;
        for ((doc, (row, _)), (len, to)) in (first..).zip(rows).zip(ends) {
            words.hits(from, to, |w, times, at| {
                let e = Entry {
                    doc,
                    row: *row,
                    len,
                    times,
                    at,
                };
                packs[w as usize].push(e, self.limits.block);
            });
            from = to;
        }
        self.write_blocks(t, &mut packs, &ids)
    }

    /// The last block of a word that starts at `key` or before it.
    fn block(&self, t: &Tables, key: i64) -> Result<Option<(i64, Vec<u8>)>> {
        let mut out = None;
        let sql = format!(
            "SELECT id, at FROM {} WHERE id BETWEEN ? AND ? ORDER BY id DESC LIMIT 1",
            t.hits
        );
        let args = [(key & !DOCS).into(), key.into()];
        self.conn.query_cached(&sql, &args, &mut |r| {
            if let SqlValue::Blob(at) = r.get_value(1)? {
                out = Some((r.get_i64(0)?, at));
            }
            Ok(())
        })?;
        Ok(out)
    }

    pub(crate) fn insert_rows(&self, table: &str, width: usize, values: &[SqlValue]) -> Result<()> {
        let row = format!("({})", marks("?", width));
        let mut rest = values;
        for n in SIZES {
            if rest.len() < n * width {
                continue;
            }
            let sql = format!("INSERT INTO {table} VALUES {}", marks(&row, n));
            while rest.len() >= n * width {
                let (part, more) = rest.split_at(n * width);
                self.conn.execute_cached(&sql, part)?;
                rest = more;
            }
        }
        Ok(())
    }

    fn sum(&self, t: &Tables, which: i64) -> Result<i64> {
        let sql = format!("SELECT n FROM {} WHERE id = ?", t.sums);
        Ok(self.number(&sql, &[which.into()])?.unwrap_or(0))
    }

    fn add_sums(&self, t: &Tables, sums: &[(i64, i64)]) -> Result<()> {
        let sql = format!("UPDATE {} SET n = n + ? WHERE id = ?", t.sums);
        for (which, n) in sums {
            self.conn
                .execute_cached(&sql, &[(*n).into(), (*which).into()])?;
        }
        Ok(())
    }

    /// The last run that starts at `row` or before it.
    fn run_before(&self, t: &Tables, row: i64) -> Result<Option<Run>> {
        let sql = format!(
            "SELECT row, doc, n FROM {} WHERE row <= ? ORDER BY row DESC LIMIT 1",
            t.docs
        );
        let mut out = None;
        self.conn.query_cached(&sql, &[row.into()], &mut |r| {
            out = Some(Run {
                row: r.get_i64(0)?,
                doc: r.get_i64(1)?,
                n: r.get_i64(2)?,
            });
            Ok(())
        })?;
        Ok(out)
    }

    /// Take rows out of the indexes of `cols`, given as they were.
    pub(crate) fn remove_rows(&self, rel: &Rel, cols: &[usize], rows: &[Row]) -> Result<()> {
        for c in cols {
            let t = tables(&rel.name, &rel.cols[*c].name);
            for part in rows.chunks(SIZES[0]) {
                self.remove_texts(&t, *c, part)?;
            }
        }
        Ok(())
    }

    fn remove_texts(&self, t: &Tables, col: usize, rows: &[Row]) -> Result<()> {
        let mut ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
        ids.sort_unstable();
        ids.dedup();
        let mut docs: HashMap<i64, i64> = HashMap::new();
        let mut rest = &ids[..];
        while let Some(row) = rest.first() {
            let run = self.run_before(t, *row)?;
            let Some(run) = run.filter(|r| r.at(*row).is_some()) else {
                rest = &rest[1..];
                continue;
            };
            // All that are in this run, which then falls into parts.
            let gone: Vec<i64> = rest.iter().map_while(|r| run.at(*r)).collect();
            docs.extend(gone.iter().map(|at| (run.row + at, run.doc + at)));
            rest = &rest[gone.len()..];
            let sql = format!("DELETE FROM {} WHERE row = ?", t.docs);
            self.conn.execute_cached(&sql, &[run.row.into()])?;
            self.insert_rows(&t.docs, 3, &run.without(&gone).values())?;
        }
        let mut found: BTreeMap<String, BTreeSet<i64>> = BTreeMap::new();
        let (mut texts, mut total) = (0, 0);
        for (row, vals) in rows {
            let Some(doc) = docs.get(row) else { continue };
            let mut len = 0;
            for w in splitter(text(&vals[col])) {
                found.entry(w).or_default().insert(*doc);
                len += 1;
            }
            texts += i64::from(len > 0);
            total += len;
        }
        let words: Vec<&str> = found.keys().map(String::as_str).collect();
        let ids = self.numbers(t, &words, false)?;
        let mut found: Vec<(i64, BTreeSet<i64>)> =
            ids.into_iter().zip(found.into_values()).collect();
        // In the order in which they are in the table.
        found.sort_unstable_by_key(|w| w.0);
        for (id, mut gone) in found {
            while let Some(first) = gone.pop_first() {
                let Some((key, bytes)) = self.block(t, id << 32 | first)? else {
                    continue;
                };
                let mut left = Pack::new(key & DOCS);
                for e in entries(key & DOCS, &bytes) {
                    if e.doc != first && !gone.remove(&e.doc) {
                        left.push(e, usize::MAX);
                    }
                }
                if left.bytes.is_empty() {
                    let sql = format!("DELETE FROM {} WHERE id = ?", t.hits);
                    self.conn.execute_cached(&sql, &[key.into()])?;
                } else {
                    let sql = format!("UPDATE {} SET at = ? WHERE id = ?", t.hits);
                    let args = [SqlValue::Blob(left.bytes), key.into()];
                    self.conn.execute_cached(&sql, &args)?;
                }
            }
        }
        self.add_sums(t, &[(TEXTS, -texts), (WORDS, -total)])
    }

    /// The rowids of rows that match `query`, in order, with their scores, and of how
    /// many texts. `temp`: a temporary table stands in front of the relation.
    pub(crate) fn search(&self, s: &Search, query: &str, temp: bool) -> Result<Hits> {
        let nothing = Hits::default();
        let Some(rel) = self.state.schema.rels.get(&s.rel) else {
            return Ok(nothing);
        };
        let Some(col) = rel.cols.iter().position(|c| c.name == s.col) else {
            return Ok(nothing);
        };
        let t = tables(&s.rel, &s.col);
        let wanted = patterns(query)?;
        if wanted.is_empty() {
            return Ok(nothing);
        }
        let (mut rows, texts) = if temp {
            let all: Vec<&Pattern> = wanted.iter().flatten().collect();
            let copy = Rel {
                copied: true,
                ..rel.clone()
            };
            let (lists, totals) = self.scan(&copy, col, &all)?;
            let mut lists = lists.into_iter();
            match find(&wanted, |_, _| Ok(lists.next().unwrap_or_default()))? {
                None => return Ok(nothing),
                Some(parts) => (score(&parts, totals[0], totals[1]), totals[0]),
            }
        } else {
            if !self.is_live(rel, col, &t)? {
                self.build(rel, col)?;
            }
            let Some(parts) = find(&wanted, |p, places| self.having(&t, p, places))? else {
                return Ok(nothing);
            };
            let mut totals = [0.0; 2];
            for (n, which) in totals.iter_mut().zip([TEXTS, WORDS]) {
                *n = self.sum(&t, which)? as f64;
            }
            (score(&parts, totals[0], totals[1]), totals[0])
        };
        let best = self.best.get();
        if best == 0 {
            rows.clear();
        } else if rows.len() > best {
            // With all that are as good as the last one.
            let mut scores: Vec<f64> = rows.iter().map(|r| r.1).collect();
            let last = *scores
                .select_nth_unstable_by(best - 1, |a, b| b.total_cmp(a))
                .1;
            let before = rows.len();
            rows.retain(|r| r.1 >= last);
            self.cut.set(rows.len() < before);
        }
        Ok(Hits { rows, texts })
    }

    /// Put rowids and scores in the temporary table `to`.
    pub(crate) fn put_hits(&self, rows: &[(i64, f64)], to: &str) -> Result<()> {
        let to = format!("temp.{}", quote(to));
        let mut values: Vec<SqlValue> = Vec::with_capacity(2 * SIZES[0]);
        for part in rows.chunks(SIZES[0]) {
            values.clear();
            let part = part.iter();
            values.extend(part.flat_map(|(row, score)| [(*row).into(), SqlValue::Real(*score)]));
            self.insert_rows(&to, 2, &values)?;
        }
        Ok(())
    }

    /// The texts that have a word like `p`. `places`: also where.
    fn having(&self, t: &Tables, p: &Pattern, places: bool) -> Result<Texts> {
        // The numbers of the words, and the mistakes in them.
        let mut words: Vec<(i64, u32)> = Vec::new();
        let mut near = Near::default();
        let mut look = |bytes: &[u8]| {
            each_word(bytes, |w, id| {
                words.extend(p.typos(w, &mut near).map(|n| (id, n)));
            });
        };
        if let Pattern::Exact(w) | Pattern::Prefix(w) = p {
            if let Some((_, bytes)) = self.word_block(t, w)? {
                look(&bytes);
            }
        }
        let (cond, args): (_, Vec<SqlValue>) = match p {
            Pattern::Exact(_) => ("0", vec![]),
            // The blocks after that one. No word has the last character of all.
            Pattern::Prefix(w) => (
                "first > ? AND first < ?",
                vec![w.as_str().into(), format!("{w}{}", char::MAX).into()],
            ),
            Pattern::Near(..) => ("1", vec![]),
        };
        if cond != "0" {
            let sql = format!("SELECT words FROM {} WHERE {cond}", t.words);
            self.conn.query_cached(&sql, &args, &mut |r| {
                if let SqlValue::Blob(b) = r.get_value(0)? {
                    look(&b);
                }
                Ok(())
            })?;
        }
        words.sort_unstable();
        let mut out = Texts::default();
        let sql = format!("SELECT id, at FROM {} WHERE id BETWEEN ? AND ?", t.hits);
        // Neighbours at once.
        for run in words.chunk_by(|a, b| a.0 + 1 == b.0) {
            let (first, last) = (run[0].0, run[run.len() - 1].0);
            let args = [(first << 32).into(), (last << 32 | DOCS).into()];
            self.conn.query_cached(&sql, &args, &mut |r| {
                let key = r.get_i64(0)?;
                let SqlValue::Blob(at) = r.get_value(1)? else {
                    return Ok(());
                };
                let typos = run[((key >> 32) - first) as usize].1;
                for e in entries(key & DOCS, &at) {
                    out.push(e, typos, places);
                }
                Ok(())
            })?;
        }
        Ok(if words.len() > 1 { out.merge() } else { out })
    }

    /// What `having` finds for each pattern, without an index, and the totals.
    fn scan(&self, rel: &Rel, col: usize, all: &[&Pattern]) -> Result<(Vec<Texts>, [f64; 2])> {
        let mut out: Vec<Texts> = Vec::new();
        out.resize_with(all.len(), Texts::default);
        // Which patterns a word matches, and with how many mistakes.
        let mut known: HashMap<String, Vec<(usize, u32)>> = HashMap::new();
        let (mut near, mut word, mut at) = (Near::default(), String::new(), Vec::new());
        let (mut doc, mut texts, mut total) = (0, 0.0, 0.0);
        let mut last = None;
        while self.next_texts(rel, col, &mut last, &mut |row, text| {
            doc += 1;
            let (mut words, mut len) = (splitter(text), 0);
            let from: Vec<usize> = out.iter().map(|t| t.found.len()).collect();
            while words.next_into(&mut word) {
                let like = match known.entry(std::mem::take(&mut word)) {
                    Place::Occupied(o) => o.into_mut(),
                    Place::Vacant(v) => {
                        let one =
                            |(i, p): (usize, &&Pattern)| Some((i, p.typos(v.key(), &mut near)?));
                        let like = all.iter().enumerate().filter_map(one).collect();
                        v.insert(like)
                    }
                };
                for (i, typos) in like {
                    at.clear();
                    put(&mut at, len.into());
                    let e = Entry {
                        doc,
                        row,
                        len: 0,
                        times: 1,
                        at: &at,
                    };
                    out[*i].push(e, *typos, true);
                }
                len += 1;
            }
            for (t, from) in out.iter_mut().zip(from) {
                t.found[from..].iter_mut().for_each(|f| f.len = len);
            }
            texts += f64::from(u8::from(len > 0));
            total += f64::from(len);
        })? {}
        let out = out.into_iter().map(Texts::merge).collect();
        Ok((out, [texts, total]))
    }
}

fn too_many(t: &Tables) -> Error {
    Error::new(format!("`{}` has too many rows", t.name))
}

/// The texts for each phrase, or `None` if one of them is nowhere. `get` finds
/// those for one word, with the places if asked.
fn find(
    wanted: &[Vec<Pattern>],
    mut get: impl FnMut(&Pattern, bool) -> Result<Texts>,
) -> Result<Option<Vec<Texts>>> {
    let mut parts = Vec::new();
    for phrase in wanted {
        let mut found: Option<Texts> = None;
        for p in phrase {
            let next = get(p, phrase.len() > 1)?;
            let now = match found {
                None => next,
                Some(before) => follow(&before, &next),
            };
            if now.found.is_empty() {
                return Ok(None);
            }
            found = Some(now);
        }
        parts.extend(found);
    }
    Ok(Some(parts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        let split = |s: &str| splitter(s).collect::<Vec<_>>().join("|");
        assert_eq!(split("It's  a X-Ray, 42!"), "it|s|a|x|ray|42");
        assert_eq!(
            split("É ΣΑΣ vol\u{ad}cano \u{ad} e\u{301}t"),
            "é|σασ|volcano|e\u{301}t"
        );
        assert_eq!(split(" ,. "), "");
        let one = |p: Pattern| vec![p];
        let exact = |s: &str| Pattern::Exact(s.into());
        assert_eq!(
            patterns("Fire volc* \"purple fir* x\" entie~2 x-ray - a~ \"b").unwrap(),
            [
                one(exact("fire")),
                one(Pattern::Prefix("volc".into())),
                vec![exact("purple"), Pattern::Prefix("fir".into()), exact("x")],
                one(Pattern::Near("entie".into(), 2)),
                vec![exact("x"), exact("ray")],
                one(exact("a")),
                one(exact("b")),
            ]
        );
        for bad in ["a~3", "a~0", "a~12"] {
            assert!(patterns(bad).is_err(), "{bad}");
        }
    }

    /// What comes out of blocks of any size is what went in.
    #[test]
    fn blocks() {
        let mut at = Vec::new();
        put(&mut at, 3);
        put(&mut at, 300);
        let rows = [
            (1, 1),
            (2, 2),
            (3, -9),
            (200, 188),
            (201, i64::MAX),
            (90_000, i64::MIN),
        ];
        let all: Vec<Entry<'_>> = rows
            .iter()
            .enumerate()
            .map(|(i, (doc, row))| Entry {
                doc: *doc,
                row: *row,
                len: 1 << i,
                times: 1 + (i as u32 & 1),
                at: if i & 1 == 0 { &at[..1] } else { &at },
            })
            .collect();
        for most in [1, 12, 20, 1000] {
            // All at once, or going on with the last block each time.
            for again in [false, true] {
                let mut done: BTreeMap<i64, Vec<u8>> = BTreeMap::new();
                let mut p = Pack::default();
                for e in &all {
                    p.push(*e, most);
                    done.extend(p.parts().map(|(k, b)| (k, b.to_vec())));
                    if again {
                        let (k, b) = done.last_key_value().unwrap();
                        p = Pack::load(*k, b.clone());
                    }
                }
                let got: Vec<_> = done.iter().flat_map(|(k, b)| entries(*k, b)).collect();
                assert_eq!(got, all);
                assert_eq!(done.len() == 1, most == 1000);
            }
        }
        // Broken data gives no panic.
        for n in 0..=255u8 {
            let _ = entries(
                5,
                &[n, 255, n, 255, 255, 255, 255, 255, 255, 255, 255, 255, 3, n],
            )
            .count();
        }
    }

    #[test]
    fn runs_of_texts() {
        let mut runs = Runs::default();
        for (row, doc) in [(i64::MIN, 1), (5, 2), (6, 3), (7, 4), (9, 5), (i64::MAX, 6)] {
            runs.push(row, doc);
        }
        let run = |row, doc, n| Run { row, doc, n };
        let all = [
            run(i64::MIN, 1, 1),
            run(5, 2, 3),
            run(9, 5, 1),
            run(i64::MAX, 6, 1),
        ];
        assert_eq!(runs.0, all);
        assert_eq!(all[3].at(i64::MAX), Some(0));
        assert_eq!((all[1].at(8), all[1].at(i64::MIN)), (None, None));
        assert!(!all[3].ends_at(i64::MIN, 7));
        let long = run(10, 100, 5);
        assert_eq!(long.without(&[0, 1, 2, 3, 4]).0, []);
        assert_eq!(long.without(&[0, 4]).0, [run(11, 101, 3)]);
        assert_eq!(long.without(&[2]).0, [run(10, 100, 2), run(13, 103, 2)]);
    }

    #[test]
    fn blocks_of_words() {
        let words = ["", "a", "ab", "abc", "b", "é", "ê", "êa"];
        let ids = [7, 1, 2, 3, i64::MAX, 4, 5, 6];
        let all: Vec<(&str, i64)> = words.into_iter().zip(ids).collect();
        for most in [1, 9, 1000] {
            let blocks = pack_words(&all, most);
            let mut got = Vec::new();
            for (i, (first, b)) in blocks.iter().enumerate() {
                let from = got.len();
                each_word(b, |w, id| got.push((w.to_string(), id)));
                assert!(got[from..].iter().all(|w| w.0 >= *first));
                assert!(i == 0 || got[..from].iter().all(|w| w.0 < *first));
            }
            let got: Vec<_> = got.iter().map(|w| (w.0.as_str(), w.1)).collect();
            assert_eq!(got, all);
            assert_eq!(blocks.len() == 1, most == 1000);
        }
        assert_eq!(pack_words(&[], 9), [(String::new(), vec![])]);
        for n in 0..=255u8 {
            each_word(&[n, n, 97, n, 200, n], |_, _| ());
        }
    }

    #[test]
    fn mistakes() {
        let mut near = Near::default();
        for (a, b, n) in [
            ("", "", 0),
            ("", "ab", 2),
            ("fire", "fire", 0),
            ("fire", "frie", 1),
            ("ca", "abc", 3),
            ("volcano", "vulcaon", 2),
            ("éa", "ea", 1),
            ("abcd", "wxyz", 4),
        ] {
            for most in 0..5 {
                let want = (n <= most).then_some(n);
                assert_eq!(near.distance(a, b, most), want, "{a} {b} {most}");
                assert_eq!(near.distance(b, a, most), want, "{b} {a} {most}");
            }
        }
    }

    #[test]
    fn names() {
        for words in [
            T::Param("q".into()),
            T::Const(Value::Text("a.b $c = \"d\"".into())),
        ] {
            let s = Search {
                rel: "note".into(),
                col: "body".into(),
                words,
            };
            assert_eq!(Search::of(&s.atom()), Some(s));
        }
    }
}
