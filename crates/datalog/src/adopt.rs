// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Relations over tables that were there before.

use std::collections::BTreeSet;

use sql_traits::conn::{SqlConn, SqlValue};

use crate::check::{Base, Rel, RESERVED};
use crate::compile::quote;
use crate::error::{Error, Result};
use crate::types::{self, Form};

struct TableCol {
    name: String,
    decl: String,
    not_null: bool,
    /// Place in the primary key, from 1.
    pk: i64,
}

struct Index {
    unique: bool,
    /// Column numbers, up to the first that is an expression.
    cols: Vec<usize>,
    /// Covers all rows, by plain columns only.
    whole: bool,
}

fn text(v: SqlValue) -> String {
    match v {
        SqlValue::Text(s) => s,
        _ => String::new(),
    }
}

fn int(v: &SqlValue) -> i64 {
    v.as_i64().unwrap_or(0)
}

fn rows<C: SqlConn>(conn: &C, sql: &str) -> Result<Vec<Vec<SqlValue>>> {
    let mut out = Vec::new();
    conn.query(sql, &[], &mut |r| {
        let row = (0..r.column_count()).map(|i| r.get_value(i));
        out.push(row.collect::<std::result::Result<Vec<_>, _>>()?);
        Ok(())
    })?;
    Ok(out)
}

fn pragma<C: SqlConn>(conn: &C, name: &str, of: &str) -> Result<Vec<Vec<SqlValue>>> {
    rows(conn, &format!("PRAGMA {name}({})", quote(of)))
}

/// We tell rows apart by the database's own `_rowid_`.
fn hides_rowid(c: &TableCol) -> bool {
    c.name.eq_ignore_ascii_case("_rowid_")
}

fn columns<C: SqlConn>(conn: &C, table: &str) -> Result<Vec<TableCol>> {
    let cols = pragma(conn, "table_info", table)?;
    Ok(cols
        .into_iter()
        .map(|mut r| TableCol {
            pk: int(&r[5]),
            not_null: int(&r[3]) != 0,
            decl: text(r.swap_remove(2)).to_ascii_uppercase(),
            name: text(r.swap_remove(1)),
        })
        .collect())
}

/// The table's indexes, without those we added for rules.
fn indexes<C: SqlConn>(conn: &C, table: &str, cols: &[TableCol]) -> Result<Vec<Index>> {
    let mut out = Vec::new();
    let mut pk: Vec<(i64, usize)> = Vec::new();
    for (i, c) in cols.iter().enumerate() {
        if c.pk > 0 {
            pk.push((c.pk, i));
        }
    }
    pk.sort_unstable();
    if !pk.is_empty() {
        out.push(Index {
            unique: true,
            cols: pk.into_iter().map(|p| p.1).collect(),
            whole: true,
        });
    }
    for r in pragma(conn, "index_list", table)? {
        let name = text(r[1].clone());
        let partial = int(&r[4]) != 0;
        if partial || name.starts_with("_dl_") {
            continue;
        }
        let cids: Vec<i64> = pragma(conn, "index_info", &name)?
            .iter()
            .map(|r| int(&r[1]))
            .collect();
        let cols: Vec<usize> = cids
            .iter()
            .map_while(|c| usize::try_from(*c).ok())
            .collect();
        out.push(Index {
            unique: int(&r[2]) != 0,
            whole: cols.len() == cids.len(),
            cols,
        });
    }
    Ok(out)
}

/// Fill in a declared relation's column names and indexes from its table, and
/// check that its key is one.
pub(crate) fn describe<C: SqlConn>(conn: &C, rel: &mut Rel) -> Result<()> {
    let cols = columns(conn, &rel.table)?;
    if cols.is_empty() {
        let m = format!("`{}`: there is no table `{}`", rel.name, rel.table);
        return Err(Error::new(m));
    }
    if cols.iter().any(hides_rowid) {
        return Err(Error::new(format!(
            "`{}` can't use the table `{}`: we tell its rows apart by the database's own \
             `_rowid_`, and it has a column of that name",
            rel.name, rel.table
        )));
    }
    let sql = "SELECT count(*) FROM sqlite_schema
               WHERE type = 'table' AND lower(name) = lower(?) AND sql LIKE '%collate%'";
    let mut collates = false;
    conn.query(sql, &[rel.table.as_str().into()], &mut |r| {
        collates = r.get_i64(0)? > 0;
        Ok(())
    })?;
    // Declared column for each of the table's.
    let mut declared: Vec<Option<usize>> = vec![None; cols.len()];
    for (i, c) in rel.cols.iter_mut().enumerate() {
        let found = cols
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(&c.sql));
        let Some(n) = found else {
            let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
            return Err(Error::new(format!(
                "`{}`: the table `{}` has no column `{}`; it has {}",
                rel.name,
                rel.table,
                c.sql,
                names.join(", ")
            )));
        };
        if declared[n].replace(i).is_some() {
            let m = format!("`{}` uses the column `{}` twice", rel.name, c.sql);
            return Err(Error::new(m));
        }
        c.sql = cols[n].name.clone();
        c.loose = collates && c.ty.base == Base::Text;
        c.numeric = c.ty.base == Base::Text
            && !matches!(affinity(&cols[n].decl), Affinity::Text | Affinity::Blob);
    }
    let mut keyed = rel.key.is_empty();
    for ix in indexes(conn, &rel.table, &cols)? {
        let mut own: Vec<usize> = ix.cols.iter().map_while(|c| declared[*c]).collect();
        let all = ix.whole && own.len() == ix.cols.len();
        let same = own.len() == rel.key.len() && own.iter().all(|c| rel.key.contains(c));
        keyed |= ix.unique && all && same;
        // It has the values as the table writes them, which isn't what we look for.
        let ours = own.iter().take_while(|c| rel.cols[**c].form == Form::Own);
        own.truncate(ours.count());
        if !own.is_empty() {
            rel.indexes.push(own);
        }
    }
    // So `Db::create` makes these.
    let other = |c: &usize| rel.cols[*c].form != Form::Own;
    if rel.key.iter().any(other) {
        rel.indexes.push(rel.key.clone());
    }
    for c in (0..rel.cols.len()).filter(other) {
        if rel.cols[c].target.is_some() && rel.key.first() != Some(&c) {
            rel.indexes.push(vec![c]);
        }
    }
    if !keyed {
        return Err(Error::new(format!(
            "`{}`: the table `{}` doesn't keep that key unique: use the columns of its primary \
             key or of a unique index, or leave the key out",
            rel.name, rel.table
        )));
    }
    Ok(())
}

/// Check that a table's values fit its relation's column types.
pub(crate) fn verify<C: SqlConn>(conn: &C, rel: &Rel) -> Result<()> {
    let sql = "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND lower(name) = lower(?)
               AND sql NOT LIKE 'CREATE VIRTUAL%'";
    let mut plain = false;
    conn.query(sql, &[rel.table.as_str().into()], &mut |r| {
        plain = r.get_i64(0)? > 0;
        Ok(())
    })?;
    if !plain {
        let m = format!("`{}`: `{}` isn't an ordinary table", rel.name, rel.table);
        return Err(Error::new(m));
    }
    let decls = columns(conn, &rel.table)?;
    let mut bad = Vec::new();
    for c in &rel.cols {
        let col = quote(&c.sql);
        let mut test = unfit(&col, c.ty.base, c.form);
        if c.nullable {
            test = format!("({col} IS NOT NULL AND {test})");
        }
        let decl = decls.iter().find(|d| d.name == c.sql);
        if c.form.kind(c.ty.base) != "text"
            && decl.is_some_and(|d| affinity(&d.decl) == Affinity::Text)
        {
            return Err(Error::new(format!(
                "{}.{} can't be {}: its table stores everything in that column as text",
                rel.name,
                c.name,
                c.ty.base.name()
            )));
        }
        bad.push((c, test));
    }
    let any: Vec<&str> = bad.iter().map(|b| b.1.as_str()).collect();
    let find = |test: &str| {
        let sql = format!("SELECT 1 FROM {} WHERE {test} LIMIT 1", quote(&rel.table));
        rows(conn, &sql).map(|r| !r.is_empty())
    };
    if !find(&any.join(" OR "))? {
        return Ok(());
    }
    for (c, test) in bad {
        if find(&test)? {
            let sql = format!(
                "SELECT {} FROM {} WHERE {test} LIMIT 1",
                quote(&c.sql),
                quote(&rel.table)
            );
            let (value, hint) = match rows(conn, &sql)?.pop().and_then(|mut r| r.pop()) {
                None | Some(SqlValue::Null)
                    if rel.key.iter().any(|k| rel.cols[*k].name == c.name) =>
                {
                    ("null".into(), "; a key can't be null")
                }
                None | Some(SqlValue::Null) => ("null".into(), "; add `?` to its type"),
                Some(SqlValue::Integer(i)) => (i.to_string(), ""),
                Some(SqlValue::Real(r)) => (format!("{r:?}"), ""),
                Some(SqlValue::Text(s)) => (format!("\"{s}\""), ""),
                Some(SqlValue::Blob(_)) => ("binary data".into(), ""),
            };
            let mut m = format!(
                "{}.{} is declared {}, but its table has a row with {value}{hint}",
                rel.name,
                c.name,
                c.ty.base.name()
            );
            if hint.is_empty() && !Form::all(c.ty.base).is_empty() {
                let col = quote(&c.sql);
                m += &match form(conn, &rel.table, &col, c.ty.base)? {
                    Some(f) => format!("; write `as {}` after its type", written(f)),
                    None => format!(", which isn't of the form {}", c.form.name()),
                };
            }
            return Err(Error::new(m));
        }
    }
    Ok(())
}

/// A condition on `col` for values that aren't of this type and form, or null.
fn unfit(col: &str, base: Base, form: Form) -> String {
    let kind = form.kind(base);
    match base {
        Base::Real => return format!("typeof({col}) NOT IN ('integer', 'real')"),
        Base::Bool => return format!("(typeof({col}) <> 'integer' OR {col} NOT IN (0, 1))"),
        Base::Uuid if form == Form::Own => {
            return format!("(typeof({col}) <> 'blob' OR length({col}) <> 16)");
        }
        _ => {}
    }
    let mut test = format!("typeof({col}) <> '{kind}'");
    let v = form.read(col);
    if let Some((from, to)) = types::range(base) {
        test += &format!(" OR {v} IS NULL OR {v} NOT BETWEEN {from} AND {to}");
    }
    if form != Form::Own {
        // This also finds February 30, and other ways to write the same.
        test += &format!(" OR {} IS NOT {col}", form.write(&v));
    }
    format!("({test})")
}

/// The form in which all values of a column are of this type, if it has any.
fn form<C: SqlConn>(conn: &C, table: &str, col: &str, base: Base) -> Result<Option<Form>> {
    let table = quote(table);
    let sql = format!("SELECT {col} FROM {table} WHERE {col} IS NOT NULL LIMIT 1");
    let Some(SqlValue::Text(_)) = rows(conn, &sql)?.pop().and_then(|mut r| r.pop()) else {
        return Ok(None);
    };
    for f in Form::all(base) {
        if f.kind(base) != "text" {
            continue;
        }
        // Most forms are ruled out by the first row.
        let test = unfit(col, base, f);
        let sql = format!("SELECT 1 FROM {table} WHERE {col} IS NOT NULL AND {test} LIMIT 1");
        if rows(conn, &sql)?.is_empty() {
            return Ok(Some(f));
        }
    }
    Ok(None)
}

/// A form as in a program.
fn written(f: Form) -> String {
    let name = f.name();
    let word = name.bytes().all(|c| c.is_ascii_lowercase() || c == b'_');
    if word {
        name
    } else {
        string(&name)
    }
}

/// How ints in a column whose type speaks of time count it, going by their size:
/// seconds up to the year 5138, and then smaller units.
fn unit<C: SqlConn>(conn: &C, table: &str, col: &str) -> Result<Option<Form>> {
    let sql = format!("SELECT max({col}), min({col}) FROM {}", quote(table));
    let row = rows(conn, &sql)?.pop().unwrap_or_default();
    let far = row.iter().map(|v| int(v).unsigned_abs()).max().unwrap_or(0);
    let form = match far {
        0..100_000_000_000 => Form::Seconds,
        100_000_000_000..100_000_000_000_000 => Form::Millis,
        _ => Form::Own,
    };
    let sql = format!(
        "SELECT 1 FROM {} WHERE {col} IS NOT NULL AND {} LIMIT 1",
        quote(table),
        unfit(col, Base::Time, form)
    );
    Ok(rows(conn, &sql)?.is_empty().then_some(form))
}

#[derive(PartialEq)]
enum Affinity {
    Int,
    Text,
    Real,
    Blob,
    Bool,
}

/// SQLite's rules for a declared type, with NUMERIC as `Real` and booleans
/// apart.
fn affinity(decl: &str) -> Affinity {
    let has = |words: &[&str]| words.iter().any(|w| decl.contains(w));
    if has(&["INT"]) {
        Affinity::Int
    } else if has(&["CHAR", "CLOB", "TEXT"]) {
        Affinity::Text
    } else if decl.is_empty() || has(&["BLOB"]) {
        Affinity::Blob
    } else if has(&["BOOL"]) {
        Affinity::Bool
    } else {
        Affinity::Real
    }
}

/// `ArtistId` and `Order Details` to `artist_id` and `order_details`.
fn snake(name: &str, relation: bool, taken: &mut BTreeSet<String>) -> String {
    let mut out = String::new();
    let mut lower = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && lower {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
        lower = c.is_ascii_lowercase() || c.is_ascii_digit();
    }
    let mut out = out.trim_matches('_').to_string();
    let reserved = |name: &str| {
        relation && RESERVED.contains(&name) || ["true", "false", "null"].contains(&name)
    };
    if !out.starts_with(|c: char| c.is_ascii_lowercase()) || out.starts_with("sqlite_") {
        out.insert_str(0, "t_");
    } else if reserved(&out) {
        out.push('_');
    }
    let base = out.clone();
    let mut n = 2;
    while !taken.insert(out.clone()) {
        out = format!("{base}_{n}");
        n += 1;
    }
    out
}

struct NewCol {
    name: String,
    /// Its name in the table.
    sql: String,
    base: Base,
    form: Form,
    optional: bool,
}

struct Proposal {
    table: String,
    name: String,
    cols: Vec<NewCol>,
    key: Vec<String>,
    /// The columns of other indexes that let nothing in twice.
    unique: Vec<Vec<String>>,
    skipped: Vec<String>,
}

pub(crate) fn propose<C: SqlConn>(conn: &C, used: &[&str]) -> Result<String> {
    let sql = "SELECT name FROM sqlite_schema WHERE type = 'table'
               AND sql NOT LIKE 'CREATE VIRTUAL%' ORDER BY name";
    let mut all: Vec<Proposal> = Vec::new();
    let mut taken: BTreeSet<String> = used.iter().map(|s| s.to_string()).collect();
    for row in rows(conn, sql)? {
        let table = text(row[0].clone());
        let ours = table.starts_with("_dl_") || table.starts_with("sqlite_");
        if ours || used.iter().any(|u| u.eq_ignore_ascii_case(&table)) {
            continue;
        }
        all.push(propose_table(conn, table, &mut taken)?);
    }
    let (mut out, mut out_refs) = (String::new(), String::new());
    for p in &all {
        for s in &p.skipped {
            out += &format!("% {}: left out {s}\n", p.table);
        }
        if p.cols.is_empty() {
            continue;
        }
        let refs = references(conn, p, &all)?;
        if out_refs.is_empty() && refs.iter().any(Option::is_some) {
            out_refs = "% Add `checked` to a declaration to have its references checked.\n".into();
        }
        for (c, to) in p.cols.iter().zip(&refs) {
            if let Some(to) = to
                .as_ref()
                .and_then(|to| all.iter().find(|t| t.name == *to))
            {
                out += &missing(conn, p, c, to)?;
            }
        }
        let cols: Vec<String> = p
            .cols
            .iter()
            .zip(refs)
            .map(|(c, of)| {
                let alias = if c.name == c.sql {
                    String::new()
                } else {
                    format!(" {}", string(&c.sql))
                };
                let ty = of.unwrap_or_else(|| c.base.name().to_string());
                let mut s = format!("{}{alias}: {ty}", c.name);
                if c.optional {
                    s.push('?');
                }
                if c.form != Form::Own || c.base == Base::Time {
                    s += &format!(" as {}", written(c.form));
                }
                s
            })
            .collect();
        let mut end = String::new();
        if !p.key.is_empty() {
            end += &format!(" key {}", p.key.join(", "));
        }
        for u in &p.unique {
            end += &format!(" unique {}", u.join(", "));
        }
        end += &format!(" table {}", string(&p.table));
        let line = format!(".rel {}({}){end}", p.name, cols.join(", "));
        out += &if line.len() <= 100 {
            line
        } else {
            format!(".rel {}(\n    {}\n){end}", p.name, cols.join(",\n    "))
        };
        out.push('\n');
    }
    Ok(out_refs + &out)
}

/// A comment, if rows of `p` have a value in `c` that isn't in `to`.
fn missing<C: SqlConn>(conn: &C, p: &Proposal, c: &NewCol, to: &Proposal) -> Result<String> {
    let [key] = to.key.as_slice() else {
        return Ok(String::new());
    };
    let Some(key) = to.cols.iter().find(|c| c.name == *key) else {
        return Ok(String::new());
    };
    let (from, key) = (quote(&c.sql), quote(&key.sql));
    let sql = format!(
        "SELECT count(*) FROM {} AS a WHERE a.{from} IS NOT NULL \
         AND NOT EXISTS (SELECT 1 FROM {} AS b WHERE b.{key} = a.{from})",
        quote(&p.table),
        quote(&to.table)
    );
    let n = rows(conn, &sql)?.first().map_or(0, |r| int(&r[0]));
    if n == 0 {
        return Ok(String::new());
    }
    let (row, a) = (
        if n == 1 { "row has" } else { "rows have" },
        article(&c.name),
    );
    Ok(format!(
        "% {}: {n} {row} {a} `{}` that isn't in `{}`\n",
        p.table, c.name, to.name
    ))
}

fn article(name: &str) -> &'static str {
    match name.starts_with(['a', 'e', 'i', 'o', 'u']) {
        true => "an",
        false => "a",
    }
}

fn string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn propose_table<C: SqlConn>(
    conn: &C,
    table: String,
    taken: &mut BTreeSet<String>,
) -> Result<Proposal> {
    let cols = columns(conn, &table)?;
    let mut p = Proposal {
        name: snake(&table, true, taken),
        cols: Vec::new(),
        key: Vec::new(),
        unique: Vec::new(),
        skipped: Vec::new(),
        table,
    };
    if let Some(c) = cols.iter().find(|c| hides_rowid(c)) {
        p.skipped
            .push(format!("all of it, because of its column {}", c.name));
        return Ok(p);
    }
    let mut names = BTreeSet::new();
    // The proposal's column for each of the table's.
    let mut place: Vec<Option<usize>> = Vec::new();
    for c in &cols {
        let sql = format!(
            "SELECT DISTINCT typeof({}) FROM {}",
            quote(&c.name),
            quote(&p.table)
        );
        let mut kinds: BTreeSet<String> = BTreeSet::new();
        for mut r in rows(conn, &sql)? {
            kinds.extend(r.pop().map(text));
        }
        let empty = kinds.is_empty();
        let nulls = kinds.remove("null");
        let kinds: Vec<&str> = kinds.iter().map(String::as_str).collect();
        let base = match (kinds.as_slice(), affinity(&c.decl)) {
            (["integer"], Affinity::Real) => Some(Base::Real),
            (["integer"], Affinity::Bool) => Some(Base::Bool),
            (["integer"], _) => Some(Base::Int),
            (["real"] | ["integer", "real"], _) => Some(Base::Real),
            (["text"], _) => Some(Base::Text),
            ([], Affinity::Int) => Some(Base::Int),
            ([], Affinity::Text) => Some(Base::Text),
            ([], Affinity::Real) => Some(Base::Real),
            ([], Affinity::Bool) => Some(Base::Bool),
            _ => None,
        };
        let col = quote(&c.name);
        let dated = ["DATE", "TIME"].iter().any(|w| c.decl.contains(w));
        let (mut base, mut own) = (base, Form::Own);
        match kinds.as_slice() {
            ["text"] => {
                for b in [Base::Date, Base::Time, Base::Uuid] {
                    if let Some(f) = form(conn, &p.table, &col, b)? {
                        (base, own) = (Some(b), f);
                        break;
                    }
                }
            }
            ["integer"] if dated => {
                if let Some(f) = unit(conn, &p.table, &col)? {
                    (base, own) = (Some(Base::Time), f);
                }
            }
            ["blob"] => {
                let id = ["UUID", "GUID"].iter().any(|w| c.decl.contains(w));
                let sql = format!(
                    "SELECT 1 FROM {} WHERE {col} IS NOT NULL AND length({col}) <> 16 LIMIT 1",
                    quote(&p.table)
                );
                let id = id && rows(conn, &sql)?.is_empty();
                base = Some(if id { Base::Uuid } else { Base::Bytes });
            }
            _ => {}
        }
        let Some(base) = base else {
            let kinds = if kinds.is_empty() {
                "nothing in it, and has no type".to_string()
            } else {
                kinds.join(" and ").replace("blob", "binary data")
            };
            p.skipped.push(format!("`{}`, which has {kinds}", c.name));
            place.push(None);
            continue;
        };
        place.push(Some(p.cols.len()));
        let optional = nulls || (empty && !c.not_null && c.pk == 0);
        p.cols.push(NewCol {
            name: snake(&c.name, false, &mut names),
            sql: c.name.clone(),
            base,
            form: own,
            optional,
        });
    }
    for ix in indexes(conn, &p.table, &cols)? {
        let key: Option<Vec<usize>> = ix.cols.iter().map(|c| place[*c]).collect();
        let Some(key) = key else { continue };
        if !ix.unique || !ix.whole || key.is_empty() {
            continue;
        }
        let names: Vec<String> = key.iter().map(|k| p.cols[*k].name.clone()).collect();
        if p.key.is_empty() && !key.iter().any(|k| p.cols[*k].optional) {
            p.key = names;
        } else if !p.unique.contains(&names) {
            p.unique.push(names);
        }
    }
    let all: Vec<String> = match p.key.is_empty() {
        true => p.cols.iter().map(|c| c.name.clone()).collect(),
        false => p.key.clone(),
    };
    // That goes without saying.
    p.unique.retain(|u| !all.iter().all(|k| u.contains(k)));
    Ok(p)
}

/// For each column, the relation that a foreign key of one column leads to.
fn references<C: SqlConn>(conn: &C, p: &Proposal, all: &[Proposal]) -> Result<Vec<Option<String>>> {
    let mut out = vec![None; p.cols.len()];
    let keys = pragma(conn, "foreign_key_list", &p.table)?;
    for k in &keys {
        if keys.iter().filter(|o| int(&o[0]) == int(&k[0])).count() > 1 {
            continue;
        }
        let (table, from, to) = (text(k[2].clone()), text(k[3].clone()), text(k[4].clone()));
        let from = p
            .cols
            .iter()
            .position(|c| c.sql.eq_ignore_ascii_case(&from));
        let target = all.iter().find(|t| t.table.eq_ignore_ascii_case(&table));
        let (Some(from), Some(t)) = (from, target) else {
            continue;
        };
        let [key] = t.key.as_slice() else { continue };
        let Some(col) = t.cols.iter().find(|c| c.name == *key) else {
            continue;
        };
        let own = &p.cols[from];
        // There is no way to write that a reference has our own form.
        let fits = col.base == own.base && (own.form == col.form || own.form != Form::Own);
        if fits && (to.is_empty() || to.eq_ignore_ascii_case(&col.sql)) {
            out[from] = Some(t.name.clone());
        }
    }
    Ok(out)
}
