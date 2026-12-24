// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! How long `match` takes on made-up texts of 20 words each, in which word `n`
//! is about `1/n` as frequent as the first, as in real ones.
//!
//!     cargo run --release -p mentat_datalog --example search_speed -- [TEXTS] [DB]

#![allow(clippy::print_stdout)]

use std::error::Error;
use std::time::Instant;

use mentat_datalog::{Db, Value};
use mentat_turso::TursoConn;

/// Letters of its own for each word: `w1` would make every prefix rare.
fn word(mut n: u64) -> String {
    let mut s = String::new();
    loop {
        s.push(char::from(b"etaoinshrdlucmfw"[(n % 16) as usize]));
        s.push(char::from(b"aeiou"[(n % 5) as usize]));
        n /= 16;
        if n == 0 {
            return s;
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let texts: i64 = args.next().map_or(Ok(100_000), |n| n.parse())?;
    let path = args.next().unwrap_or(":memory:".into());
    let mut db = Db::open(TursoConn::open(&path)?)?;
    let mut seed = 1u64;
    let mut random = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as f64 / (1u64 << 31) as f64
    };
    let mut text = || {
        let words = (0..20).map(|_| word((100_000f64.powf(random()) - 1.0) as u64));
        words.collect::<Vec<_>>().join(" ")
    };
    db.run(".rel note(id: int, body: text) key id search body")?;
    let rows: Vec<Vec<Value>> = (0..texts)
        .map(|i| vec![i.into(), text().as_str().into()])
        .collect();
    let t = Instant::now();
    db.insert("note", rows)?;
    println!("{texts} texts loaded in {:.1?}", t.elapsed());

    let mut ask = db.prepare("?- note(id: I, body: _b), match(_b, $q, S).")?;
    let (first, tenth, rare) = (word(0), word(10), word(20_000));
    let near = format!("{rare}~1");
    let both = format!("{first} {rare}");
    let phrase = format!("\"{first} {}\"", word(1));
    for (what, q) in [
        ("first search", &rare),
        ("rare word", &rare),
        ("tenth word", &tenth),
        ("most common word", &first),
        ("common and rare", &both),
        ("phrase of common words", &phrase),
        ("prefix", &format!("{tenth}*")),
        ("one mistake", &near),
        ("two mistakes", &format!("{rare}~2")),
    ] {
        // The best of several, but for the one that makes the index.
        let times = if what == "first search" { 1 } else { 5 };
        let (mut best, mut found) = (f64::MAX, 0);
        for _ in 0..times {
            let t = Instant::now();
            found = db.run_prepared(&mut ask, &[("q", q.as_str().into())])?[0]
                .rows
                .len();
            best = best.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        println!("{what:24} {best:9.2} ms  {found:6} found");
    }
    let ten = "order by S desc limit 10";
    for (what, src) in [
        ("best 10", "note(id: I, body: B), match(B, $q, S)"),
        (
            "and a condition",
            "note(id: I, body: B), match(B, $q, S), I < 50",
        ),
    ] {
        let mut ask = db.prepare(&format!("?- {src} {ten}."))?;
        for (which, q) in [("most common", &first), ("tenth", &tenth)] {
            let mut best = f64::MAX;
            for _ in 0..5 {
                let t = Instant::now();
                db.run_prepared(&mut ask, &[("q", q.as_str().into())])?;
                best = best.min(t.elapsed().as_secs_f64() * 1000.0);
            }
            println!("{:24} {best:9.2} ms", format!("{what}, {which}"));
        }
    }
    // Small steps, each a transaction of its own.
    db.run(".rel plain(id: int, body: text) key id")?;
    for (what, src) in [
        ("update", "update note(id: $i, body: $t)."),
        ("insert", "note($i, $t)."),
        ("insert, no search", "plain($i, $t)."),
        ("update, no search", "update plain(id: $i, body: $t)."),
        ("lookup by key", "?- plain(id: $i, body: B)."),
    ] {
        let mut p = db.prepare(src)?;
        let first = if what == "insert" { texts } else { 0 };
        let new = text();
        let args = |i: i64| [("i", Value::Int(first + i)), ("t", new.as_str().into())];
        let n = if what == "lookup by key" { 1 } else { 2 };
        let t = Instant::now();
        for i in 0..200.min(texts) {
            db.run_prepared(&mut p, &args(i)[..n])?;
        }
        println!("{what:24} {:9.3} ms", t.elapsed().as_secs_f64() * 5.0);
    }
    // All in one transaction, with the index there already.
    let more = (0..20_000).map(|i| vec![(texts + 1000 + i).into(), text().as_str().into()]);
    let more: Vec<Vec<Value>> = more.collect();
    let t = Instant::now();
    db.insert("note", more)?;
    println!(
        "{:24} {:9.2} ms",
        "20,000 more texts",
        t.elapsed().as_secs_f64() * 1000.0
    );
    Ok(())
}
