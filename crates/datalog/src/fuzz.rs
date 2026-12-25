//! What the fuzz targets in `fuzz/` check: `make fuzz`. Only there in tests and when fuzzing.

pub use crate::search::fuzz::*;
use crate::{parse::parse_pattern, Value};

/// Programs and patterns. No text may lead to a panic, and a statement that is accepted can be
/// read again by itself: a database keeps rules as text.
pub fn program(src: &str) {
    for (_, text) in crate::parse(src).unwrap_or_default() {
        let again: Vec<String> = crate::parse(&text)
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.1)
            .collect();
        assert_eq!(again, [text]);
    }
    let _ = parse_pattern(src);
}

/// Dates, times and UUIDs. What is accepted can be written and read again.
pub fn value(text: &str) {
    for read in [Value::date, Value::time, Value::uuid] {
        if let Ok(v) = read(text) {
            let shown = v.to_string();
            assert_eq!(read(&shown).ok(), Some(v), "{shown}");
        }
    }
}

/// A query for `match` on the first line, and a text on each of the others.
pub fn query_and_texts(all: &str) {
    let (query, text) = all.split_once('\n').unwrap_or((all, all));
    words_of(text, query);
    let texts: Vec<&str> = text.split('\n').collect();
    // Small blocks, so that a word soon has several.
    index(&texts, query, text.len() % 32);
}

/// Inputs that once failed, so that they are tried without a fuzzer too. Not those of `blocks`,
/// which are read with a crate that only the fuzz targets have.
#[test]
// Shown if the test fails: which file it was.
#[allow(clippy::print_stdout)]
fn what_once_failed() {
    let targets: [(&str, fn(&str)); 3] = [
        ("parse", program),
        ("values", value),
        ("find", query_and_texts),
    ];
    let mut n = 0;
    for (name, check) in targets {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/fuzz/regressions/").to_string() + name;
        for file in std::fs::read_dir(dir).into_iter().flatten() {
            let path = file.unwrap().path();
            println!("{}", path.display());
            // The targets skip what isn't UTF-8.
            if let Ok(text) = String::from_utf8(std::fs::read(path).unwrap()) {
                check(&text);
                n += 1;
            }
        }
    }
    assert!(n > 0);
}
