//! `match`, against an evaluator that splits every text again for each query.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use ephyra::{classify, signature, Source, TestResult};
use mentat_datalog::{find_words, Db, Value};
use mentat_turso::TursoConn;

use crate::reference::distance;

type Rows = BTreeMap<i64, Option<String>>;

#[derive(Clone, Debug)]
pub enum Step {
    /// New rows, or new texts for those that are there.
    Put(Vec<(i64, Option<String>)>),
    /// Give the first text to every row that has the word.
    Replace(String, String),
    Delete(Vec<i64>),
    /// Delete the rows with the word.
    Without(String),
    /// Do the steps and undo them, asking in between.
    Undo(Vec<Step>),
    Reopen,
    /// Declare the relation again, without `search` and then with it.
    Again,
    /// Also: how many of the best, and the smallest id to look at for those.
    Ask(Vec<Vec<Word>>, i64, i64),
}

/// A word, `*` or the number of mistakes.
#[derive(Clone, Debug)]
pub struct Word {
    text: String,
    prefix: bool,
    typos: i64,
}

const WORDS: [&str; 12] = [
    "fire", "fir", "Fire", "fires", "frie", "ice", "é", "e", "x-ray", "ray", "a", "B4",
];

fn text(g: &mut Source) -> Option<String> {
    if g.bool_with(0.1) {
        return None;
    }
    let mut out = String::new();
    for _ in 0..g.int(0usize..=6) {
        out += g.pick(&WORDS);
        out += g.pick(&[" ", " ", " ", ", ", "\n", ". ", "'"]);
    }
    Some(out)
}

fn ask(g: &mut Source) -> Step {
    let mut groups = Vec::new();
    for _ in 0..g.int(1usize..=2) {
        let mut words = Vec::new();
        for _ in 0..*g.pick(&[1, 1, 1, 1, 2, 3]) {
            let typos = *g.pick(&[0, 0, 0, 1, 2]);
            words.push(Word {
                text: g
                    .pick(&["fire", "FIR", "ice", "é", "e", "x", "ray", "a", "b4", "no"])
                    .to_string(),
                prefix: typos == 0 && g.bool_with(0.3),
                typos,
            });
        }
        groups.push(words);
    }
    Step::Ask(groups, g.int(0i64..=5), *g.pick(&[0, 0, 3, 6]))
}

fn step(g: &mut Source, inside: bool) -> Step {
    match g.index(if inside { 10 } else { 14 }) {
        0..=2 => Step::Put(
            (0..g.int(1usize..=4))
                .map(|_| (g.int(0i64..=7), text(g)))
                .collect(),
        ),
        3 => Step::Replace(
            text(g).unwrap_or_default(),
            g.pick(&["fire", "ice"]).to_string(),
        ),
        4 => Step::Delete((0..g.int(1usize..=3)).map(|_| g.int(0i64..=7)).collect()),
        5 => Step::Without(g.pick(&["fire", "ray"]).to_string()),
        6..=9 => ask(g),
        10 | 11 => Step::Undo((0..g.int(1usize..=4)).map(|_| step(g, true)).collect()),
        12 => Step::Reopen,
        _ => Step::Again,
    }
}

/// Whether the key is a text, so that rowids are unlike it; the sizes for the
/// index; and what to do.
pub type Case = (bool, Limits, Vec<Step>);

/// Bytes in a block, bytes in memory, and texts to read at a time. Small, or the
/// index would have one block for each word.
type Limits = Option<(usize, usize, usize)>;

pub fn case(g: &mut Source) -> Case {
    let steps = (0..g.int(2usize..=12)).map(|_| step(g, false)).collect();
    let small = |g: &mut Source| {
        let block = *g.pick(&[1, 7, 12, 20]);
        (block, *g.pick(&[1, 500, 1 << 20]), g.int(1usize..=4))
    };
    let limits = g.bool_with(0.7).then(|| small(g));
    (g.bool(), limits, steps)
}

pub fn less(c: &Case, f: &mut dyn FnMut(Case) -> ControlFlow<()>) -> ControlFlow<()> {
    if c.0 {
        f((false, c.1, c.2.clone()))?;
    }
    if c.1.is_some() {
        f((c.0, None, c.2.clone()))?;
    }
    less_steps(&c.2, &mut |s| f((c.0, c.1, s)))
}

fn less_steps(s: &[Step], f: &mut dyn FnMut(Vec<Step>) -> ControlFlow<()>) -> ControlFlow<()> {
    for i in 0..s.len() {
        let mut t = s.to_vec();
        t.remove(i);
        f(t)?;
        if let Step::Undo(inner) = &s[i] {
            for j in 0..inner.len() {
                let mut t = s.to_vec();
                let mut inner = inner.clone();
                inner.remove(j);
                t[i] = Step::Undo(inner);
                f(t)?;
            }
        }
        if let Step::Put(rows) = &s[i] {
            for j in 0..rows.len() {
                let mut t = s.to_vec();
                let mut rows = rows.clone();
                rows.remove(j);
                t[i] = Step::Put(rows);
                f(t)?;
            }
        }
    }
    ControlFlow::Continue(())
}

fn split(s: &str) -> Vec<String> {
    let s = s.to_lowercase();
    let words = s.split(|c: char| !c.is_alphanumeric());
    words.filter(|w| !w.is_empty()).map(String::from).collect()
}

/// Rowids and scores, by the formula, for texts that have all of `groups`.
fn expected(rows: &Rows, groups: &[Vec<Word>]) -> BTreeMap<i64, f64> {
    let texts: BTreeMap<i64, Vec<String>> = rows
        .iter()
        .map(|(i, t)| (*i, split(t.as_deref().unwrap_or(""))))
        .collect();
    let many = texts.values().filter(|t| !t.is_empty()).count() as f64;
    let average = texts.values().map(Vec::len).sum::<usize>() as f64 / many;
    let mut out: BTreeMap<i64, f64> = texts.keys().map(|i| (*i, 0.0)).collect();
    let mut typos: BTreeMap<i64, i64> = texts.keys().map(|i| (*i, 0)).collect();
    let mut worst = 0.0;
    for g in groups {
        // Mistakes at each place where the phrase stands.
        let places = |t: &Vec<String>| -> Vec<i64> {
            t.windows(g.len())
                .filter_map(|w| {
                    let mut sum = 0;
                    for (have, want) in w.iter().zip(g) {
                        let text = want.text.to_lowercase();
                        let d = distance(have, &text);
                        let ok = if want.prefix {
                            have.starts_with(&text)
                        } else {
                            d <= want.typos
                        };
                        if !ok {
                            return None;
                        }
                        sum += if want.prefix { 0 } else { d };
                    }
                    Some(sum)
                })
                .collect()
        };
        let found: BTreeMap<i64, Vec<i64>> = texts
            .iter()
            .map(|(i, t)| (*i, places(t)))
            .filter(|f| !f.1.is_empty())
            .collect();
        let df = found.len() as f64;
        let idf = (1.0 + (many - df + 0.5) / (df + 0.5)).ln();
        worst += 2.2 * idf;
        out.retain(|i, _| found.contains_key(i));
        for (i, s) in &mut out {
            let tf = found[i].len() as f64;
            let len = texts[i].len() as f64;
            *s += idf * tf * 2.2 / (tf + 1.2 * (0.25 + 0.75 * len / average));
            *typos.get_mut(i).unwrap() += found[i].iter().min().unwrap();
        }
    }
    out.iter()
        .map(|(i, s)| (*i, s - typos[i] as f64 * worst))
        .collect()
}

fn written(groups: &[Vec<Word>]) -> String {
    let word = |w: &Word| match (w.prefix, w.typos) {
        (true, _) => format!("{}*", w.text),
        (_, 0) => w.text.clone(),
        (_, n) => format!("{}~{n}", w.text),
    };
    let group = |g: &Vec<Word>| {
        let words: Vec<String> = g.iter().map(word).collect();
        match words.len() {
            1 => words[0].clone(),
            _ => format!("\"{}\"", words.join(" ")),
        }
    };
    groups.iter().map(group).collect::<Vec<_>>().join(" ")
}

fn has(t: &Option<String>, w: &str) -> bool {
    split(t.as_deref().unwrap_or("")).iter().any(|x| x == w)
}

fn decl(text: bool) -> String {
    let ty = if text { "text" } else { "int" };
    format!(".rel note(id: {ty}, body: text?) key id")
}

fn key(i: i64, text: bool) -> Value {
    match text {
        true => Value::Text(i.to_string()),
        false => Value::Int(i),
    }
}

fn put(rows: &[(i64, Option<String>)], there: &Rows) -> Vec<(String, Value)> {
    let one = |(i, t): &(i64, Option<String>)| {
        let v = t.clone().map_or(Value::Null, Value::Text);
        let verb = if there.contains_key(i) {
            "update note"
        } else {
            "note"
        };
        // An update takes no null from a parameter.
        let t = if t.is_some() { "$t" } else { "null" };
        (format!("{verb}(id: $i, body: {t})."), v)
    };
    rows.iter().map(one).collect()
}

/// The `most` best of `all`, with an id from `from`.
fn best(
    run: &mut dyn FnMut(&str, &[(&str, Value)]) -> mentat_datalog::Result<Vec<Vec<Value>>>,
    rows: &Rows,
    all: &BTreeMap<i64, f64>,
    words: &str,
    text: bool,
    most: i64,
    from: i64,
) -> Result<(), String> {
    let q = "?- note(id: I, body: _b), match(_b, $w, S), I >= $from order by S desc limit $most.";
    let args = [
        ("w", words.into()),
        ("from", key(from, text)),
        ("most", most.into()),
    ];
    let got = run(q, &args).map_err(|e| e.to_string())?;
    // In two parts.
    let first = most / 2;
    let q = "?- note(id: I, body: _b), match(_b, $w, S), I >= $from \
             order by S desc limit $most offset $skip.";
    let mut parts = Vec::new();
    for (most, skip) in [(first, 0), (most - first, first)] {
        let args = [&args[..2], &[("most", most.into()), ("skip", skip.into())]].concat();
        parts.extend(run(q, &args).map_err(|e| e.to_string())?);
    }
    if parts != got {
        return Err(format!(
            "the {most} best for {words}: {got:?}, but in parts {parts:?}"
        ));
    }
    let got: Vec<(i64, f64)> = got
        .iter()
        .map(|r| match r[1] {
            Value::Real(s) => (r[0].to_string().parse().unwrap(), s),
            _ => panic!("{r:?}"),
        })
        .collect();
    let mut left: BTreeMap<i64, f64> = all.range(from..).map(|(i, s)| (*i, *s)).collect();
    classify(left.len() > got.len(), "leaves out some");
    let mut ok = got.len() == left.len().min(most as usize);
    ok &= got
        .windows(2)
        .all(|w| w[0].1 > w[1].1 || w[0].1 == w[1].1 && w[0].0 < w[1].0);
    for (i, s) in &got {
        ok &= left.remove(i).is_some_and(|want| (want - s).abs() < 1e-9);
    }
    if let Some((_, s)) = got.last() {
        ok &= left.values().all(|o| o - s < 1e-9);
    }
    match ok {
        true => Ok(()),
        false => Err(format!(
            "the {most} best for {words} from {from}: {got:?}, of {all:?}, in {rows:?}"
        )),
    }
}

/// Run one step on both. `run` is the database, or a transaction on it.
fn change(
    run: &mut dyn FnMut(&str, &[(&str, Value)]) -> mentat_datalog::Result<Vec<Vec<Value>>>,
    rows: &mut Rows,
    text: bool,
    s: &Step,
) -> Result<(), String> {
    let e = |e: mentat_datalog::Error| e.to_string();
    match s {
        // New rows in one program, which goes to the index as a whole.
        Step::Put(new)
            if new.len() > 1
                && new.iter().enumerate().all(|(n, r)| {
                    !rows.contains_key(&r.0) && new[..n].iter().all(|o| o.0 != r.0)
                }) =>
        {
            let one = |n: usize| format!("note(id: $i{n}, body: $t{n}). ");
            let names: Vec<[String; 2]> = (0..new.len())
                .map(|n| [format!("i{n}"), format!("t{n}")])
                .collect();
            let mut args = Vec::new();
            for ([i, t], r) in names.iter().zip(new) {
                args.push((i.as_str(), key(r.0, text)));
                args.push((t.as_str(), r.1.clone().map_or(Value::Null, Value::Text)));
            }
            run(&(0..new.len()).map(one).collect::<String>(), &args).map_err(e)?;
            rows.extend(new.iter().cloned());
        }
        Step::Put(new) => {
            for r in new {
                let (sql, v) = put(std::slice::from_ref(r), rows).remove(0);
                let args = [("i", key(r.0, text)), ("t", v)];
                let args = if r.1.is_some() { &args[..] } else { &args[..1] };
                run(&sql, args).map_err(e)?;
                rows.insert(r.0, r.1.clone());
            }
        }
        Step::Replace(new, word) => {
            let q = "update note(id: I, body: $t) :- note(id: I, body: B), match(B, $w).";
            run(
                q,
                &[("t", new.as_str().into()), ("w", word.as_str().into())],
            )
            .map_err(e)?;
            for t in rows.values_mut().filter(|t| has(t, word)) {
                *t = Some(new.clone());
            }
        }
        Step::Delete(ids) => {
            for i in ids {
                run("delete note(id: $i).", &[("i", key(*i, text))]).map_err(e)?;
                rows.remove(i);
            }
        }
        Step::Without(word) => {
            let q = "delete note(id: I) :- note(id: I, body: B), match(B, $w).";
            run(q, &[("w", word.as_str().into())]).map_err(e)?;
            rows.retain(|_, t| !has(t, word));
        }
        Step::Ask(groups, most, from) => {
            let words = written(groups);
            let q = "?- note(id: I, body: _b), match(_b, $w, S).";
            let got = run(q, &[("w", words.as_str().into())]).map_err(e)?;
            let got: BTreeMap<i64, f64> = got
                .iter()
                .map(|r| match r[1] {
                    Value::Real(s) => (r[0].to_string().parse().unwrap(), s),
                    _ => panic!("{r:?}"),
                })
                .collect();
            let want = expected(rows, groups);
            classify(want.is_empty(), "finds none");
            classify(!want.is_empty(), "finds rows");
            let same =
                got.keys().eq(want.keys()) && got.iter().all(|(i, s)| (s - want[i]).abs() < 1e-9);
            if !same {
                return Err(format!("{words}: {got:?}, not {want:?}, in {rows:?}"));
            }
            // Without the key, equal texts are one.
            let q = "?- note(id: _, body: B), match(B, $w).";
            let got = run(q, &[("w", words.as_str().into())]).map_err(e)?;
            let mut got: Vec<String> = got.iter().map(|r| r[0].to_string()).collect();
            got.sort();
            let texts: BTreeSet<&String> = want.keys().filter_map(|i| rows[i].as_ref()).collect();
            if !got.iter().eq(texts) {
                return Err(format!("texts with {words}: {got:?}, in {rows:?}"));
            }
            best(run, rows, &want, &words, text, *most, *from)?;
            for (i, t) in rows.iter() {
                let found = find_words(t.as_deref().unwrap_or(""), &words).map_err(e)?;
                if want.contains_key(i) && found.is_empty()
                    || groups.len() == 1 && !want.contains_key(i) && !found.is_empty()
                {
                    return Err(format!("{words}: marks {found:?} in {t:?}"));
                }
            }
            let q = "?- note(id: I, body: _b), not match(_b, $w).";
            let got = run(q, &[("w", words.as_str().into())]).map_err(e)?;
            let got: BTreeSet<String> = got.iter().map(|r| r[0].to_string()).collect();
            let rest = rows
                .iter()
                .filter(|(i, t)| t.is_some() && !want.contains_key(i));
            if got != rest.map(|(i, _)| i.to_string()).collect() {
                return Err(format!("not {words}: {got:?}, in {rows:?}"));
            }
        }
        Step::Undo(_) | Step::Reopen | Step::Again => {}
    }
    Ok(())
}

fn follow((text, limits, steps): &Case) -> Result<(), String> {
    let e = |e: mentat_datalog::Error| e.to_string();
    let conn = TursoConn::open(":memory:").map_err(|e| e.message)?;
    let open = |conn| -> Result<Db<TursoConn>, String> {
        let mut db = Db::open(conn).map_err(e)?;
        if let Some((block, memory, texts)) = limits {
            db.set_search_limits(*block, *memory, *texts);
            db.set_many_best(*texts);
            db.set_broad_from(texts % 2 * 1000);
        }
        Ok(db)
    };
    let mut db = open(conn)?;
    db.run(&format!("{} search body", decl(*text))).map_err(e)?;
    let mut rows = Rows::new();
    let mut past: BTreeMap<i64, Rows> = BTreeMap::new();
    for s in steps {
        match s {
            Step::Reopen => {
                let again = db.conn().reconnect().map_err(|e| e.message)?;
                db = open(again)?;
            }
            Step::Again => {
                db.run(&decl(*text)).map_err(e)?;
                db.run(&format!("{} search body", decl(*text))).map_err(e)?;
            }
            Step::Undo(inner) => {
                let mut now = rows.clone();
                let mut failed = None;
                db.what_if(|tx| {
                    let mut run = |q: &str, p: &[(&str, Value)]| {
                        Ok(tx.run_with(q, p)?.pop().map(|a| a.rows).unwrap_or_default())
                    };
                    for s in inner {
                        if let Err(m) = change(&mut run, &mut now, *text, s) {
                            failed = Some(m);
                            break;
                        }
                    }
                    Ok(())
                })
                .map_err(e)?;
                failed.map_or(Ok(()), Err)?;
            }
            s => {
                let mut run = |q: &str, p: &[(&str, Value)]| {
                    Ok(db.run_with(q, p)?.pop().map(|a| a.rows).unwrap_or_default())
                };
                change(&mut run, &mut rows, *text, s)?;
            }
        }
        // A step can be several transactions: this is after the last one.
        if let Some((tx, _)) = db.log().map_err(e)?.last() {
            past.insert(*tx, rows.clone());
        }
    }
    // The last word of the queries, at every moment there was.
    let Some(Step::Ask(groups, ..)) = steps.iter().rev().find(|s| matches!(s, Step::Ask(..)))
    else {
        return Ok(());
    };
    let words = written(groups);
    for (t, rows) in &past {
        let q = "?- note(id: I, body: _b), match(_b, $w) as of $t.";
        let args = [("w", words.as_str().into()), ("t", (*t).into())];
        let got = db.run_with(q, &args).map_err(e)?;
        let got: BTreeSet<String> = got[0].rows.iter().map(|r| r[0].to_string()).collect();
        let want: BTreeSet<String> = expected(rows, groups).keys().map(i64::to_string).collect();
        if got != want {
            return Err(format!("{words} as of {t}: {got:?}, not {want:?}"));
        }
    }
    Ok(())
}

pub fn agrees(case: Case) -> TestResult {
    match follow(&case) {
        Ok(()) => TestResult::Pass,
        Err(m) => {
            signature("search");
            TestResult::fail(m)
        }
    }
}
