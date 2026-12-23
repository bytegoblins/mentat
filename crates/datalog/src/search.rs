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
//! A column marked `search` gets three tables, filled when a query first needs
//! them and kept up to date from then on:
//!
//! - `_dl_words_…`: a number for each word;
//! - `_dl_docs_…`: a number for each row, and how many words its text has;
//! - `_dl_hits_…`: for each word in each text, where it stands there. The key
//!   is the word's number and then the row's, so the hits of a word are next to
//!   each other.
//!
//! A query looks its words up there, works out the scores here, and leaves rowids
//! and scores in a temporary table, which the rest of the query joins.
//!
//! Words that no text has any more stay in the first table. They have no hits.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};

use sql_traits::conn::{SqlConn, SqlValue};

use crate::ast::Value;
use crate::check::{Rel, T};
use crate::compile::quote;
use crate::db::Db;
use crate::error::{Error, Result};

/// Change this when texts are split differently, or the tables hold something
/// else. Indexes of another version are made again. If other rows would match,
/// change `store::VERSION` too.
const VERSION: i64 = 1;

/// `data`: a hash of an existing table's texts, which others may have changed.
pub(crate) const CATALOG: &str = "CREATE TABLE IF NOT EXISTS _dl_search (
    name TEXT PRIMARY KEY, version INTEGER NOT NULL, data INTEGER)";

/// Rows per `INSERT`.
const BATCH: usize = 256;

/// Texts to split before writing their hits, when there are many.
const CHUNK: usize = 8192;

/// Two rows of `_dl_docs_…` hold totals: the number of texts that have a word,
/// and the number of words in all of them.
const TEXTS: i64 = -1;
const WORDS: i64 = 0;

/// How the atom that stands for a `match` is called.
const ATOM: &str = "match#";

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

impl Iterator for Splitter<'_> {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        loop {
            let rest = &self.text[self.at..];
            let start = rest.find(in_word)?;
            let len = rest[start..].find(|c| !in_word(c));
            let end = len.map_or(rest.len(), |n| start + n);
            self.at += end;
            let word: String = rest[start..end]
                .chars()
                .filter(|c| *c != SOFT_HYPHEN)
                .flat_map(char::to_lowercase)
                .collect();
            if !word.is_empty() {
                return Some(word);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Pattern {
    Exact(String),
    Prefix(String),
    /// With at most so many characters different.
    Near(String, i64),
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

pub(crate) fn check(query: &str) -> Result<()> {
    patterns(query).map(|_| ())
}

/// Increasing positions, as steps of 7 bits a byte.
fn pack(at: &[u32]) -> Vec<u8> {
    let (mut out, mut last) = (Vec::with_capacity(at.len()), 0);
    for p in at {
        let mut step = p - last;
        last = *p;
        while step >= 128 {
            out.push((step & 127) as u8 | 128);
            step >>= 7;
        }
        out.push(step as u8);
    }
    out
}

fn unpack(bytes: &[u8]) -> Vec<u32> {
    let (mut out, mut last, mut step, mut shift) = (Vec::new(), 0u32, 0u32, 0);
    for b in bytes {
        step |= u32::from(b & 127) << shift;
        shift += 7;
        if b & 128 == 0 {
            last += step;
            out.push(last);
            (step, shift) = (0, 0);
        }
    }
    out
}

/// A text that has a word or a phrase.
struct Found {
    row: i64,
    /// How many words the text has.
    len: i64,
    /// Where it ends, each time, and with how many typing mistakes. In order.
    at: Vec<(u32, i64)>,
}

/// Texts by number, in order.
type Texts = BTreeMap<i64, Found>;

/// Those in which `b` comes right after `a`.
fn follow(a: Texts, mut b: Texts) -> Texts {
    let mut out = Texts::new();
    for (doc, mut f) in a {
        let Some(next) = b.remove(&doc) else { continue };
        let next: HashMap<u32, i64> = next.at.into_iter().collect();
        f.at =
            f.at.iter()
                .filter_map(|(p, n)| Some((p + 1, n + next.get(&(p + 1))?)))
                .collect();
        if !f.at.is_empty() {
            out.insert(doc, f);
        }
    }
    out
}

/// The usual constants of BM25: how soon repeating a word stops helping, and how
/// much a long text loses.
const REPEAT: f64 = 1.2;
const LENGTH: f64 = 0.75;

/// Rowids and scores of the texts that have all of `parts`.
fn score(parts: Vec<Texts>, texts: f64, words: f64) -> Vec<(i64, f64)> {
    // By text: the row, the score, and the typing mistakes.
    let mut all: Option<BTreeMap<i64, (i64, f64, i64)>> = None;
    // More than any text can score.
    let mut most = 0.0;
    for part in parts {
        // Rare words count for more.
        let n = part.len() as f64;
        let rare = (1.0 + (texts - n + 0.5) / (n + 0.5)).ln();
        most += rare * (REPEAT + 1.0);
        let one = |f: &Found| {
            let times = f.at.len() as f64;
            let long = 1.0 - LENGTH + LENGTH * f.len as f64 * texts / words;
            let typos = f.at.iter().map(|a| a.1).min().unwrap_or(0);
            let score = rare * times * (REPEAT + 1.0) / (times + REPEAT * long);
            (f.row, score, typos)
        };
        all = Some(match all {
            None => part.iter().map(|(d, f)| (*d, one(f))).collect(),
            Some(mut all) => {
                all.retain(|d, s| match part.get(d) {
                    None => false,
                    Some(f) => {
                        let (_, score, typos) = one(f);
                        s.1 += score;
                        s.2 += typos;
                        true
                    }
                });
                all
            }
        });
    }
    let all = all.unwrap_or_default().into_values();
    let mut out: Vec<(i64, f64)> = all.map(|(r, s, n)| (r, s - n as f64 * most)).collect();
    out.sort_by_key(|s| s.0);
    out
}

/// The tables of one index.
struct Tables {
    name: String,
    words: String,
    docs: String,
    hits: String,
}

fn tables(rel: &str, col: &str) -> Tables {
    let name = format!("{rel}.{col}");
    let table = |what: &str| quote(&format!("_dl_{what}_{name}"));
    Tables {
        words: table("words"),
        docs: table("docs"),
        hits: table("hits"),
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

impl<C: SqlConn> Db<C> {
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
            if version != VERSION || data != self.search_data(rel, col)? {
                self.drop_search(&t.name)?;
                return Ok(false);
            }
            self.known.fresh.borrow_mut().insert(t.name.clone());
        }
        // `VACUUM` gives rows new rowids, without gaps. So if the last one is
        // still the same, all are.
        let last = |of: &str, from: &str| -> Result<Option<i64>> {
            let mut last = None;
            let sql = format!("SELECT {of} FROM {from} ORDER BY {of} DESC LIMIT 1");
            self.conn.query(&sql, &[], &mut |r| {
                last = r.get_opt_i64(0)?;
                Ok(())
            })?;
            Ok(last)
        };
        if last("rowid", &quote(&rel.table))? != last("row", &t.docs)? {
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
            "SELECT rowid, {} FROM {} ORDER BY rowid",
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
        for what in ["words", "docs", "hits"] {
            let table = quote(&format!("_dl_{what}_{name}"));
            self.conn
                .execute_batch(&format!("DROP TABLE IF EXISTS {table}"))?;
        }
        let sql = "DELETE FROM _dl_search WHERE name = ?";
        self.conn.execute(sql, &[name.into()])?;
        Ok(())
    }

    /// Index all rows. `temp`: those of the temporary table that stands in front
    /// of the relation, in temporary tables that stand in front of the index.
    fn build(&self, rel: &Rel, col: usize, temp: bool) -> Result<()> {
        let t = tables(&rel.name, &rel.cols[col].name);
        let kind = if temp { "TEMP TABLE" } else { "TABLE" };
        self.conn.execute_batch(&format!(
            "CREATE {kind} {} (id INTEGER PRIMARY KEY, word TEXT NOT NULL UNIQUE);
             CREATE {kind} {docs} (doc INTEGER PRIMARY KEY, row INTEGER UNIQUE, len INTEGER NOT NULL);
             CREATE {kind} {} (id INTEGER PRIMARY KEY, at BLOB NOT NULL);
             INSERT INTO {docs} VALUES ({TEXTS}, NULL, 0), ({WORDS}, NULL, 0)",
            t.words,
            t.hits,
            docs = t.docs
        ))?;
        let sql = format!(
            "SELECT rowid, {} FROM {} WHERE rowid > ? ORDER BY rowid LIMIT {CHUNK}",
            quote(&rel.cols[col].sql),
            quote(&rel.table)
        );
        let (mut last, mut known) = (None, HashMap::new());
        loop {
            // No rowid is above the largest int, but the smallest one is one.
            let sql = match last {
                None => sql.replace("rowid > ?", "? IS NULL"),
                Some(_) => sql.clone(),
            };
            let mut rows: Vec<(i64, String)> = Vec::new();
            let from = last.map_or(SqlValue::Null, SqlValue::Integer);
            self.conn.query(&sql, &[from], &mut |r| {
                rows.push((
                    r.get_i64(0)?,
                    match r.get_value(1)? {
                        SqlValue::Text(s) => s,
                        _ => String::new(),
                    },
                ));
                Ok(())
            })?;
            let Some(l) = rows.last() else { break };
            last = Some(l.0);
            let rows: Vec<(i64, &str)> = rows.iter().map(|r| (r.0, r.1.as_str())).collect();
            self.add_texts(&t, &rows, &mut known, true)?;
        }
        if !temp {
            let data = self.search_data(rel, col)?;
            let sql = "INSERT INTO _dl_search VALUES (?, ?, ?)";
            let data = data.map_or(SqlValue::Null, SqlValue::Integer);
            self.conn
                .execute(sql, &[t.name.as_str().into(), VERSION.into(), data])?;
            self.known.fresh.borrow_mut().insert(t.name);
        }
        Ok(())
    }

    /// Take rows that were just written into the indexes of `cols`.
    pub(crate) fn add_rows(&self, rel: &Rel, cols: &[usize], rows: &[Row]) -> Result<()> {
        for c in cols {
            let t = tables(&rel.name, &rel.cols[*c].name);
            let rows: Vec<(i64, &str)> = rows.iter().map(|r| (r.0, text(&r.1[*c]))).collect();
            self.add_texts(&t, &rows, &mut HashMap::new(), false)?;
        }
        Ok(())
    }

    /// `known`: words and their numbers. `all`: every word that is there.
    fn add_texts(
        &self,
        t: &Tables,
        rows: &[(i64, &str)],
        known: &mut HashMap<String, i64>,
        all: bool,
    ) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let max = |of: &str, from: &str| -> Result<i64> {
            let sql = format!("SELECT {of} FROM {from} ORDER BY {of} DESC LIMIT 1");
            Ok(self.number(&sql, &[])?.unwrap_or(0))
        };
        let first = max("doc", &t.docs)? + 1;
        let mut found: HashMap<String, Vec<(i64, Vec<u32>)>> = HashMap::new();
        let mut docs: Vec<SqlValue> = Vec::with_capacity(rows.len() * 3);
        let (mut texts, mut total) = (0, 0);
        for (doc, (row, text)) in (first..).zip(rows) {
            let mut len = 0;
            for w in splitter(text) {
                let hits = found.entry(w).or_default();
                match hits.last_mut() {
                    Some((d, at)) if *d == doc => at.push(len),
                    _ => hits.push((doc, vec![len])),
                }
                len += 1;
            }
            texts += i64::from(len > 0);
            total += i64::from(len);
            docs.extend([doc.into(), (*row).into(), i64::from(len).into()]);
        }
        if (first + rows.len() as i64) >> 32 != 0 {
            return Err(Error::new(format!("`{}` has too many rows", t.name)));
        }
        self.insert_rows(&t.docs, 3, &docs)?;
        self.count(t, texts, total)?;

        let new: Vec<&String> = found.keys().filter(|w| !known.contains_key(*w)).collect();
        if !all {
            known.extend(self.numbers(t, &new)?);
        }
        let mut words: Vec<SqlValue> = Vec::new();
        // In order, which is faster to write.
        let mut new: Vec<&String> = found.keys().filter(|w| !known.contains_key(*w)).collect();
        new.sort_unstable();
        for (id, w) in (max("id", &t.words)? + 1..).zip(new) {
            words.extend([id.into(), w.as_str().into()]);
            known.insert(w.clone(), id);
        }
        self.insert_rows(&t.words, 2, &words)?;

        let mut hits: Vec<(i64, Vec<u8>)> = Vec::new();
        for (w, at) in found {
            let word = known[&w];
            hits.extend(at.iter().map(|(d, at)| ((word << 32) | d, pack(at))));
        }
        hits.sort_unstable_by_key(|h| h.0);
        let hits: Vec<SqlValue> = hits
            .into_iter()
            .flat_map(|(id, at)| [id.into(), SqlValue::Blob(at)])
            .collect();
        self.insert_rows(&t.hits, 2, &hits)
    }

    fn insert_rows(&self, table: &str, width: usize, values: &[SqlValue]) -> Result<()> {
        let row = format!("({})", marks("?", width));
        for part in values.chunks(BATCH * width) {
            let rows = marks(&row, part.len() / width);
            self.conn
                .execute(&format!("INSERT INTO {table} VALUES {rows}"), part)?;
        }
        Ok(())
    }

    /// Add to the totals.
    fn count(&self, t: &Tables, texts: i64, words: i64) -> Result<()> {
        for (doc, n) in [(TEXTS, texts), (WORDS, words)] {
            let sql = format!("UPDATE {} SET len = len + ? WHERE doc = ?", t.docs);
            self.conn.execute(&sql, &[n.into(), doc.into()])?;
        }
        Ok(())
    }

    /// The numbers of those words that have one.
    fn numbers(&self, t: &Tables, words: &[&String]) -> Result<Vec<(String, i64)>> {
        let mut out = Vec::new();
        for part in words.chunks(BATCH) {
            let args: Vec<SqlValue> = part.iter().map(|w| w.as_str().into()).collect();
            let sql = format!(
                "SELECT word, id FROM {} WHERE word IN ({})",
                t.words,
                marks("?", args.len())
            );
            self.conn.query(&sql, &args, &mut |r| {
                out.push((r.get_text(0)?, r.get_i64(1)?));
                Ok(())
            })?;
        }
        Ok(out)
    }

    /// Take rows out of the indexes of `cols`, given as they were.
    pub(crate) fn remove_rows(&self, rel: &Rel, cols: &[usize], rows: &[Row]) -> Result<()> {
        for c in cols {
            let t = tables(&rel.name, &rel.cols[*c].name);
            for part in rows.chunks(BATCH) {
                self.remove_texts(&t, *c, part)?;
            }
        }
        Ok(())
    }

    fn remove_texts(&self, t: &Tables, col: usize, rows: &[Row]) -> Result<()> {
        let mut docs: HashMap<i64, i64> = HashMap::new();
        let args: Vec<SqlValue> = rows.iter().map(|r| r.0.into()).collect();
        let sql = format!(
            "SELECT row, doc FROM {} WHERE row IN ({})",
            t.docs,
            marks("?", args.len())
        );
        self.conn.query(&sql, &args, &mut |r| {
            docs.insert(r.get_i64(0)?, r.get_i64(1)?);
            Ok(())
        })?;
        let (mut found, mut texts, mut total) = (BTreeSet::new(), 0, 0);
        for (row, vals) in rows {
            let Some(doc) = docs.get(row) else { continue };
            let mut len = 0;
            for w in splitter(text(&vals[col])) {
                found.insert((w, *doc));
                len += 1;
            }
            texts += i64::from(len > 0);
            total += len;
        }
        let words: BTreeSet<&String> = found.iter().map(|f| &f.0).collect();
        let words: Vec<&String> = words.into_iter().collect();
        let known: HashMap<String, i64> = self.numbers(t, &words)?.into_iter().collect();
        let hits = found
            .iter()
            .filter_map(|(w, d)| Some((known.get(w)? << 32) | d));
        let hits: Vec<SqlValue> = hits.map(SqlValue::Integer).collect();
        let docs: Vec<SqlValue> = docs.into_values().map(SqlValue::Integer).collect();
        for (table, key, ids) in [(&t.hits, "id", hits), (&t.docs, "doc", docs)] {
            for ids in ids.chunks(BATCH) {
                let ids_at = marks("?", ids.len());
                let sql = format!("DELETE FROM {table} WHERE {key} IN ({ids_at})");
                self.conn.execute(&sql, ids)?;
            }
        }
        self.count(t, -texts, -total)
    }

    /// Fill the temporary table `to` with the rows that match `query`, and their
    /// scores. `temp`: a temporary table stands in front of the relation.
    pub(crate) fn search(&self, s: &Search, query: &str, to: &str, temp: bool) -> Result<()> {
        let Some(rel) = self.state.schema.rels.get(&s.rel) else {
            return Ok(());
        };
        let Some(col) = rel.cols.iter().position(|c| c.name == s.col) else {
            return Ok(());
        };
        let t = tables(&s.rel, &s.col);
        let wanted = patterns(query)?;
        if wanted.is_empty() {
            return Ok(());
        }
        if temp || !self.is_live(rel, col, &t)? {
            self.build(rel, col, temp)?;
        }
        let rows = self.find(&t, wanted)?;
        if temp {
            for table in [&t.words, &t.docs, &t.hits] {
                self.conn
                    .execute_batch(&format!("DROP TABLE temp.{table}"))?;
            }
        }
        let rows: Vec<SqlValue> = rows
            .into_iter()
            .flat_map(|(row, score)| [row.into(), SqlValue::Real(score)])
            .collect();
        self.insert_rows(&format!("temp.{}", quote(to)), 2, &rows)
    }

    fn find(&self, t: &Tables, wanted: Vec<Vec<Pattern>>) -> Result<Vec<(i64, f64)>> {
        let mut parts = Vec::new();
        for phrase in wanted {
            let mut found: Option<Texts> = None;
            for p in phrase {
                let next = self.having(t, &p)?;
                found = Some(match found {
                    None => next,
                    Some(before) => follow(before, next),
                });
                if found.as_ref().is_some_and(Texts::is_empty) {
                    return Ok(Vec::new());
                }
            }
            parts.extend(found);
        }
        let mut totals = [0.0; 2];
        for (n, doc) in totals.iter_mut().zip([TEXTS, WORDS]) {
            let sql = format!("SELECT len FROM {} WHERE doc = ?", t.docs);
            *n = self.number(&sql, &[doc.into()])?.unwrap_or(0) as f64;
        }
        Ok(score(parts, totals[0], totals[1]))
    }

    /// The texts that have a word like `p`.
    fn having(&self, t: &Tables, p: &Pattern) -> Result<Texts> {
        let distance = "edit_distance(w.word, ?1)";
        let (word, typos, cond) = match p {
            Pattern::Exact(w) => (w, "0", "w.word = ?1".to_string()),
            // No word has the last character of all.
            Pattern::Prefix(w) => (
                w,
                "0",
                "w.word >= ?1 AND w.word < ?1 || char(1114111)".to_string(),
            ),
            Pattern::Near(w, n) => (
                w,
                distance,
                format!(
                    "length(w.word) BETWEEN length(?1) - {n} AND length(?1) + {n} \
                     AND {distance} <= {n}"
                ),
            ),
        };
        // The database would start from the largest table.
        let sql = format!(
            "SELECT d.doc, d.row, d.len, h.at, {typos} \
             FROM {} AS w CROSS JOIN {} AS h CROSS JOIN {} AS d \
             WHERE {cond} AND h.id BETWEEN w.id << 32 AND (w.id << 32) + 4294967295 \
             AND d.doc = h.id & 4294967295",
            t.words, t.hits, t.docs
        );
        let mut out = Texts::new();
        self.conn.query(&sql, &[word.as_str().into()], &mut |r| {
            let SqlValue::Blob(at) = r.get_value(3)? else {
                return Ok(());
            };
            let typos = r.get_i64(4)?;
            let f = out.entry(r.get_i64(0)?).or_insert(Found {
                row: r.get_i64(1)?,
                len: r.get_i64(2)?,
                at: Vec::new(),
            });
            f.at.extend(unpack(&at).into_iter().map(|p| (p, typos)));
            Ok(())
        })?;
        Ok(out)
    }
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

    #[test]
    fn positions() {
        for at in [vec![], vec![0], vec![0, 1, 127, 255, 20_000, 3_000_000]] {
            assert_eq!(unpack(&pack(&at)), at);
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
