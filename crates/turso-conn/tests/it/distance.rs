// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! `edit_distance` in SQL, on each path a caller may use it.

use mentat_turso_conn::{distance, TursoConn};
use sql_traits::conn::{SqlConn, SqlConnExt, SqlValue};

fn ints(c: &TursoConn, sql: &str, args: &[SqlValue]) -> Vec<Option<i64>> {
    c.query_rows(sql, args, |r| r.get_opt_i64(0)).unwrap()
}

/// By the definition, without a table.
fn slow(a: &[char], b: &[char]) -> usize {
    let (Some((x, a1)), Some((y, b1))) = (a.split_last(), b.split_last()) else {
        return a.len() + b.len();
    };
    let mut n = (slow(a1, b1) + usize::from(x != y))
        .min(slow(a1, b) + 1)
        .min(slow(a, b1) + 1);
    if let (Some((x2, a2)), Some((y2, b2))) = (a1.split_last(), b1.split_last()) {
        if x == y2 && y == x2 {
            n = n.min(slow(a2, b2) + 1);
        }
    }
    n
}

#[test]
fn distances() {
    for (a, b, n) in [
        ("", "", 0),
        ("", "abc", 3),
        ("entei", "entei", 0),
        ("Entei", "entei", 1),
        ("enteii", "entei", 1),
        ("brun", "burn", 1),
        ("ca", "abc", 3),
        ("Pokémon", "Pokemon", 1),
        ("フシギダネ", "フシギソウ", 2),
    ] {
        assert_eq!((distance(a, b), distance(b, a)), (n, n), "{a} {b}");
    }
    // Every pair of texts of up to four letters out of three.
    let mut all = vec![String::new()];
    for i in 0..40 {
        for c in ['a', 'b', 'é'] {
            all.push(format!("{}{c}", all[i]));
        }
    }
    let chars: Vec<Vec<char>> = all.iter().map(|s| s.chars().collect()).collect();
    for (a, x) in all.iter().zip(&chars) {
        for (b, y) in all.iter().zip(&chars) {
            assert_eq!(distance(a, b), slow(x, y), "{a} {b}");
        }
    }
}

#[test]
fn in_sql() {
    let c = TursoConn::open(":memory:").unwrap();
    c.execute_batch(
        "CREATE TABLE t (name TEXT, n INTEGER);
         INSERT INTO t VALUES ('entei', 1), ('enteii', 2), ('mew', 3), (NULL, 4);
         CREATE TEMP TABLE near (d INTEGER)",
    )
    .unwrap();
    let some = |v: &[i64]| v.iter().copied().map(Some).collect::<Vec<_>>();
    let by_n = "SELECT edit_distance(name, 'entei') FROM t ORDER BY n";
    assert_eq!(ints(&c, by_n, &[]), [Some(0), Some(1), Some(4), None]);
    assert_eq!(
        ints(&c, "SELECT edit_distance(n, 'x') FROM t LIMIT 1", &[]),
        [None]
    );
    let within = "SELECT n FROM t WHERE edit_distance(name, ?) <= 1 ORDER BY n";
    assert_eq!(ints(&c, within, &["entei".into()]), some(&[1, 2]));
    assert_eq!(
        ints(&c.reconnect().unwrap(), within, &["mew".into()]),
        some(&[3])
    );
    let cte = "WITH w AS MATERIALIZED (SELECT DISTINCT n, edit_distance(name, 'mew') AS d FROM t)
               SELECT n FROM w WHERE NOT EXISTS (SELECT 1 FROM t WHERE t.n = w.n AND w.d > 0)
               ORDER BY n";
    assert_eq!(ints(&c, cte, &[]), some(&[3, 4]));
    c.execute_batch("INSERT INTO temp.near SELECT edit_distance(name, 'mew') FROM t WHERE n < 3")
        .unwrap();
    assert_eq!(
        ints(&c, "SELECT d FROM temp.near ORDER BY d", &[]),
        some(&[4, 5])
    );
}

/// The datalog engine writes its text conditions this way.
#[test]
fn text_functions() {
    let c = TursoConn::open(":memory:").unwrap();
    let texts = [
        "", "a", "ab", "abab", "ba", "AB", "%", "a%b", "_", "é", "éa", "aé", "日本", "本",
    ];
    for a in texts {
        for b in texts {
            let sql = "SELECT (substr(?1, 1, length(?2)) = ?2) \
                       + 2 * (substr(?1, length(?1) - length(?2) + 1) = ?2) \
                       + 4 * (instr(?1, ?2) > 0)";
            let want = i64::from(a.starts_with(b))
                + 2 * i64::from(a.ends_with(b))
                + 4 * i64::from(a.contains(b));
            assert_eq!(
                ints(&c, sql, &[a.into(), b.into()]),
                [Some(want)],
                "{a:?} {b:?}"
            );
        }
    }
}
