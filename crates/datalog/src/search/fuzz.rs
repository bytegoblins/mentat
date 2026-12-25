//! What the fuzz targets in `fuzz/` check of the index: `make fuzz`. A module here because
//! blocks are private. Only there in tests and when fuzzing.

use super::*;

/// Broken blocks may give nonsense, but no panic, and not more than they hold.
pub fn broken(key: i64, bytes: &[u8]) {
    let (mut held, mut texts) = (0, Texts::default());
    for e in entries(key, bytes) {
        held += 2 + e.at.len();
        assert!(e.times as usize <= e.at.len());
        texts.push(e, 1, true);
    }
    let texts = texts.merge();
    follow(&texts, &texts);
    // The last one may lack its length.
    assert!(held <= bytes.len() + 1);
    each_word(bytes, |_, _| ());
}

/// A text with a word: how much higher its number is than the last one, less one, its rowid,
/// its length, and the steps between the word's positions.
pub type Text = (u32, i64, u32, Vec<u32>);

/// What goes into blocks of up to `most` bytes comes out again. With `again`, each text goes
/// on with the last block, as read from the database.
pub fn blocks(texts: &[Text], most: usize, again: bool) {
    let mut at: Vec<Vec<u8>> = Vec::new();
    for (.., steps) in texts {
        let mut out = Vec::new();
        // A word that is listed is there.
        for p in if steps.is_empty() { &[0][..] } else { steps } {
            put(&mut out, (*p).into());
        }
        at.push(out);
    }
    let mut doc = 0;
    let mut all = Vec::new();
    for ((step, row, len, steps), at) in texts.iter().zip(&at) {
        doc += i64::from(*step) + 1;
        if doc > DOCS {
            break;
        }
        all.push(Entry {
            doc,
            row: *row,
            len: *len,
            times: steps.len().max(1) as u32,
            at,
        });
    }
    let mut done: BTreeMap<i64, Vec<u8>> = BTreeMap::new();
    let mut p = Pack::default();
    for e in &all {
        p.push(*e, most);
        if again {
            done.extend(p.parts().map(|(k, b)| (k, b.to_vec())));
            if let Some((k, b)) = done.last_key_value() {
                p = Pack::load(*k, b.clone());
            }
        }
    }
    done.extend(p.parts().map(|(k, b)| (k, b.to_vec())));
    let got: Vec<_> = done.iter().flat_map(|(k, b)| entries(*k, b)).collect();
    assert_eq!(got, all);
    for (k, b) in &done {
        assert_eq!(entries(*k, b).next().map(|e| e.doc), Some(*k));
        assert!(b.len() <= most || entries(*k, b).count() == 1);
    }
}

/// The same for blocks of words and their numbers, which aren't negative.
pub fn words(words: &BTreeMap<String, u32>, most: usize) {
    let all: Vec<(&str, i64)> = words
        .iter()
        .map(|(w, id)| (w.as_str(), i64::from(*id)))
        .collect();
    let packed = pack_words(&all, most);
    for (_, b) in &packed {
        let mut n = 0;
        each_word(b, |_, _| n += 1);
        assert!(b.len() <= most || n == 1);
    }
    for blocks in [packed, share_words(&all, most)] {
        let mut got: Vec<(String, i64)> = Vec::new();
        for (i, (first, b)) in blocks.iter().enumerate() {
            let from = got.len();
            each_word(b, |w, id| got.push((w.to_string(), id)));
            // A word is looked up in the last block that doesn't start after it.
            assert!(got[from..].iter().all(|w| w.0 >= *first));
            assert!(i == 0 || got[..from].iter().all(|w| w.0 < *first));
        }
        let got: Vec<_> = got.iter().map(|w| (w.0.as_str(), w.1)).collect();
        assert_eq!(got, all);
    }
}

/// Texts of any kind can be split and searched.
pub fn words_of(text: &str, query: &str) {
    for w in splitter(text).take(50) {
        assert_eq!(splitter(&w).collect::<Vec<_>>(), [w.as_str()]);
        // Looking for a word of the text finds it.
        assert!(found(text, &w) > 0, "{w:?}");
    }
    found(text, query);
}

/// How many places there are. Each starts with a word, after the one before.
fn found(text: &str, query: &str) -> usize {
    let all = find_words(text, query).unwrap_or_default();
    let mut last = 0;
    for r in &all {
        assert!(last <= r.start && r.start < r.end, "{r:?}");
        let first = text.get(r.clone()).and_then(|t| t.chars().next());
        assert!(
            first.is_some_and(|c| in_word(c) && c != SOFT_HYPHEN),
            "{r:?}"
        );
        last = r.end;
    }
    all.len()
}

/// Rows of texts are kept as runs. Each step says how much higher the rowid is than the last
/// one, less one, whether a number is left out, and whether the row goes again.
pub fn runs(first: i64, steps: &[(u8, bool, bool)]) {
    let (mut row, mut doc) = (first, 1);
    let mut all = Vec::new();
    let mut runs = Runs::default();
    for (up, out, gone) in steps {
        all.push((row, doc, *gone));
        runs.push(row, doc);
        let Some(next) = row.checked_add(i64::from(*up) + 1) else {
            break;
        };
        (row, doc) = (next, doc + 1 + i64::from(*out));
    }
    let each = |r: &Run| {
        let r = *r;
        (0..r.n).map(move |i| (r.row + i, r.doc + i))
    };
    let had: Vec<_> = all.iter().map(|r| (r.0, r.1)).collect();
    assert_eq!(runs.0.iter().flat_map(each).collect::<Vec<_>>(), had);
    // As few as there can be.
    let split = |r: &[Run]| !r[0].ends_at(r[1].row, r[1].doc);
    assert!(runs.0.windows(2).all(split));

    let mut left = Vec::new();
    for run in &runs.0 {
        let gone = all.iter().filter(|r| r.2).filter_map(|r| run.at(r.0));
        left.extend(run.without(&gone.collect::<Vec<_>>()).0);
    }
    let stay: Vec<_> = all.iter().filter(|r| !r.2).map(|r| (r.0, r.1)).collect();
    assert_eq!(left.iter().flat_map(each).collect::<Vec<_>>(), stay);
}

/// An index of `texts`, in memory, finds the same as looking through them one by one.
pub fn index(texts: &[&str], query: &str, most: usize) {
    let Ok(wanted) = patterns(query) else { return };
    if wanted.is_empty() {
        return;
    }
    // Texts come in the order of their numbers, but not of their rowids.
    let row = |i: usize| -(i as i64);
    let mut words = Words::default();
    let mut packs: Vec<Pack> = Vec::new();
    for (i, text) in texts.iter().enumerate() {
        words.tokens.clear();
        let len = words.split(text);
        packs.resize_with(words.index.len(), Pack::default);
        words.hits(0, words.tokens.len(), |w, times, at| {
            let e = Entry {
                doc: i as i64 + 1,
                row: row(i),
                len,
                times,
                at,
            };
            packs[w as usize].push(e, most);
        });
    }
    // A map has another order in each run, but a failure should come again.
    let mut known: Vec<(&String, &u32)> = words.index.iter().collect();
    known.sort_unstable();
    let having = |p: &Pattern, places: bool| {
        let (mut out, mut near) = (Texts::default(), Near::default());
        for (w, id) in &known {
            let Some(typos) = p.typos(w, &mut near) else {
                continue;
            };
            for (key, bytes) in packs[**id as usize].parts() {
                entries(key, bytes).for_each(|e| out.push(e, typos, places));
            }
        }
        Ok(out.merge())
    };

    let split: Vec<Vec<String>> = texts.iter().map(|t| splitter(t).collect()).collect();
    let count = split.iter().filter(|t| !t.is_empty()).count() as f64;
    let total = split.iter().map(Vec::len).sum::<usize>() as f64;
    // For each phrase and text: how often, and the fewest mistakes.
    let mut near = Near::default();
    let mut look = |phrase: &[Pattern], text: &[String]| {
        let mut typos = Vec::new();
        for some in text.windows(phrase.len()) {
            let each = phrase.iter().zip(some).map(|(p, w)| p.typos(w, &mut near));
            typos.extend(each.sum::<Option<u32>>());
        }
        Some((typos.len() as f64, f64::from(*typos.iter().min()?)))
    };
    let there: Vec<Vec<_>> = wanted
        .iter()
        .map(|phrase| split.iter().map(|text| look(phrase, text)).collect())
        .collect();
    let rare = |phrase: &Vec<Option<_>>| {
        let n = phrase.iter().flatten().count() as f64;
        (1.0 + (count - n + 0.5) / (n + 0.5)).ln()
    };
    let highest: f64 = there.iter().map(|p| rare(p) * 2.2).sum();
    let mut want = Vec::new();
    for (i, text) in texts.iter().enumerate() {
        let marks = find_words(text, query).unwrap_or_default();
        assert_eq!(marks.is_empty(), there.iter().all(|p| p[i].is_none()));
        let long = 0.25 + 0.75 * split[i].len() as f64 * count / total;
        let one = |p: &Vec<Option<(f64, f64)>>| {
            let (times, typos) = p[i]?;
            Some(rare(p) * times * 2.2 / (times + 1.2 * long) - typos * highest)
        };
        if let Some(score) = there.iter().map(one).sum::<Option<f64>>() {
            want.push((row(i), score));
        }
    }
    want.reverse();

    let got = match find(&wanted, having) {
        Ok(Some(parts)) => score(&parts, count, total),
        _ => Vec::new(),
    };
    let same = |(a, b): (&(i64, f64), &(i64, f64))| a.0 == b.0 && (a.1 - b.1).abs() < 1e-6;
    assert!(
        got.len() == want.len() && got.iter().zip(&want).all(same),
        "{got:?} and not {want:?}"
    );
}

/// So that a plain `cargo test` builds and runs them too.
#[test]
fn checks_of_the_fuzz_targets() {
    broken(5, &[255, 3, 1, 200, 200, 9]);
    let texts = [
        (0, 1, 3, vec![2]),
        (0, i64::MIN, 0, vec![]),
        (900, 5, u32::MAX, vec![0, 300, u32::MAX]),
        (u32::MAX, 6, 1, vec![]),
    ];
    for most in [0, 9, 1000] {
        for again in [false, true] {
            blocks(&texts, most, again);
        }
        let some = [("a", 7), ("ab", 0), ("é", u32::MAX), ("êa", 3)];
        words(&some.map(|(w, id)| (w.to_string(), id)).into(), most);
    }
    runs(
        5,
        &[
            (0, false, true),
            (0, false, false),
            (0, true, true),
            (9, false, true),
        ],
    );
    runs(i64::MAX - 1, &[(0, false, false); 4]);
    let texts = [
        "a purple volcano, a purple vulcano",
        "",
        "Purple. Fire! purple fir",
        "x",
    ];
    for query in [
        "\"purple volc*\"",
        "purple~1 fir*",
        "\"a purple~2 vulcano~2\" a",
        "y",
        "-",
    ] {
        for most in [0, 9, 1000] {
            index(&texts, query, most);
        }
    }
    words_of("Fire İ e\u{301}\u{ad}t, frie", "fire~1 \"é t\" i*");
}
