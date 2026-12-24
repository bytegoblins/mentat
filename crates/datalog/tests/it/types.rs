// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Dates, times, UUIDs and bytes, in our tables and in those of others.

use mentat_datalog::{Db, Value};
use mentat_turso::TursoConn;
use sql_traits::conn::SqlConn;

use crate::{db, show};

const EVENTS: &str = r#"
.rel event(id: uuid, on: date, at: time, data: bytes?) key id
event("00000000-0000-0000-0000-000000000001", "2026-02-28", "2026-02-28 23:30", bytes("00ff")).
event("00000000-0000-0000-0000-000000000002", date("2024-02-28"), "2024-02-28T01:00:00.25+02:00", null).
event("00000000-0000-0000-0000-00000000000A", "1969-12-31", time("1969-12-31 23:59:59.999999"), bytes("")).
"#;

#[test]
fn dates_and_times() {
    let mut db = db();
    db.run(EVENTS).unwrap();
    for (query, want) in [
        ("?- event(on: D), D > \"2024-02-28\".", &["2026-02-28"][..]),
        ("?- event(on: \"2024-02-28\", at: T).", &["2024-02-27 23:00:00.25"]),
        ("?- event(on: D), D < date(\"1970-01-01\"), X = D + 1.", &["1969-12-31|1970-01-01"]),
        // 2024 has a February 29.
        ("?- event(on: D), X = D + 1, D > \"2000-01-01\".", &["2024-02-28|2024-02-29", "2026-02-28|2026-03-01"]),
        ("?- event(on: D), event(on: E), N = E - D, N > 0.", &[
            "1969-12-31|2024-02-28|19782", "1969-12-31|2026-02-28|20513", "2024-02-28|2026-02-28|731",
        ]),
        ("?- event(at: T), X = T + 3600, year(T) = 2026.", &["2026-02-28 23:30:00|2026-03-01 00:30:00"]),
        ("?- event(at: T), X = 60 + T - 30, T < \"1970-01-01\".", &["1969-12-31 23:59:59.999999|1970-01-01 00:00:29.999999"]),
        ("?- event(at: T), N = T - time(\"1970-01-01\"), M = micros(T), T < \"2000-01-01\".", &["1969-12-31 23:59:59.999999|0|-1"]),
        ("?- event(at: T), D = date(T), M = month(D), N = day(T), Y = year(T).", &[
            "1969-12-31 23:59:59.999999|1969-12-31|12|31|1969", "2024-02-27 23:00:00.25|2024-02-27|2|27|2024",
            "2026-02-28 23:30:00|2026-02-28|2|28|2026",
        ]),
        ("?- event(at: T, on: D), date(T) = D.", &["1969-12-31 23:59:59.999999|1969-12-31", "2026-02-28 23:30:00|2026-02-28"]),
        ("?- event(data: B), B > bytes(\"00\").", &["00ff"]),
        ("?- event(data: bytes(\"\"), id: I).", &["00000000-0000-0000-0000-00000000000a"]),
        ("?- event(id: I), I != \"00000000-0000-0000-0000-000000000002\", event(id: I, data: null).", &[]),
    ] {
        assert_eq!(show(&db.run(query).unwrap()[0].rows), want, "{query}");
    }
    let q = "?- event(on: D, id: I) order by D desc limit 1.";
    assert_eq!(
        db.run(q).unwrap()[0].rows[0][0],
        Value::date("2026-02-28").unwrap()
    );
    let given = [
        ("from", "2025-01-01".into()),
        ("n", Value::Int(-1)),
        ("t", Value::time("2026-03-01").unwrap()),
    ];
    let q = "?- event(on: D, at: T), D >= $from, X = D + $n, S = $t - T.";
    assert_eq!(
        show(&db.run_with(q, &given).unwrap()[0].rows),
        ["2026-02-28|2026-02-28 23:30:00|2026-02-27|1800"]
    );
    // Rows from Rust may have either.
    let row = |on: Value| {
        vec![
            Value::Uuid([7; 16]),
            on,
            Value::Time(-1),
            vec![1u8, 2].into(),
        ]
    };
    assert_eq!(db.insert("event", [row("2000-02-29".into())]).unwrap(), 1);
    assert_eq!(
        db.insert("event", [row(Value::date("2000-02-29").unwrap())])
            .unwrap(),
        0
    );
}

#[test]
fn rules_over_dates() {
    let mut db = db();
    db.run(EVENTS).unwrap();
    db.run(
        "per_year(Y, count(), min(D), max(D)) :- event(on: D), Y = year(D).
         .rel link(a: text, b: text, days: int)
         .rel due(what: text, on: date) key what merge min(on)
         due(a, \"2026-12-30\") :- event(on: _).
         due(B, T) :- due(A, S), link(a: A, b: B, days: N), T = S + N.
         link(a, b, 1). link(b, c, 1). link(a, c, 5). link(c, a, 2).",
    )
    .unwrap();
    assert_eq!(
        show(&db.run("?- per_year(Y, N, A, B), Y > 2000.").unwrap()[0].rows),
        [
            "2024|1|2024-02-28|2024-02-28",
            "2026|1|2026-02-28|2026-02-28"
        ]
    );
    let due = ["a|2026-12-30", "b|2026-12-31", "c|2027-01-01"];
    assert_eq!(show(&db.run("?- due(X, D).").unwrap()[0].rows), due);
    // The same when kept, and after a change.
    db.run(".store due link(c, d, 366).").unwrap();
    assert_eq!(db.run("?- due(X, D).").unwrap()[0].rows.len(), 4);
    db.run("delete link(b, c, _).").unwrap();
    let due = [
        "a|2026-12-30",
        "b|2026-12-31",
        "c|2027-01-04",
        "d|2028-01-05",
    ];
    assert_eq!(show(&db.run("?- due(X, D).").unwrap()[0].rows), due);
    assert_eq!(
        show(&db.run("?- due(c, D).").unwrap()[0].rows),
        ["2027-01-04"]
    );
    db.run(
        "update event(id: I, on: E, at: S) :- event(id: I, on: D, at: T), E = D + 1, S = T - 1.",
    )
    .unwrap();
    assert_eq!(
        show(
            &db.run("?- event(on: D, at: T), D > \"2025-01-01\".")
                .unwrap()[0]
                .rows
        ),
        ["2026-03-01|2026-02-28 23:29:59"]
    );
    assert_eq!(
        db.run("?- event(on: D), D < \"2024-02-29\" as of 1.")
            .unwrap()[0]
            .rows
            .len(),
        2
    );
    let e = db
        .run("update event(id: I, on: E) :- event(id: I, on: D), E = D + 9999999.")
        .unwrap_err();
    assert!(e.message.contains("outside the years 1 to 9999"), "{e}");
}

#[test]
fn errors_about_types() {
    for (program, want) in [
        (
            "?- event(on: \"2026-02-30\").",
            "`2026-02-30` doesn't fit event.on, which is date: write it as",
        ),
        (
            "?- event(on: D), D > \"soon\".",
            "`soon` isn't date: write it as \"2026-12-31\"",
        ),
        ("?- X = time(\"noon\").", "`noon` isn't time: write it as"),
        ("?- X = uuid(abc).", "expected a text in quotes"),
        ("?- X = bytes(\"0\").", "`0` isn't bytes"),
        (
            "?- event(data: \"00\").",
            "`00` doesn't fit event.data, which is bytes: write it as bytes(",
        ),
        (
            "?- event(on: D, at: T), T > D.",
            "can't compare time with date",
        ),
        (
            "?- event(on: X, at: X).",
            "is date elsewhere, but event.at is time",
        ),
        (
            "?- event(on: D), X = D * 2.",
            "`*` doesn't work on date and int",
        ),
        (
            "?- event(at: D), X = D + 0.5.",
            "a time can take a whole number of seconds",
        ),
        (
            "?- event(on: D), X = 3 - D.",
            "`-` doesn't work on int and date",
        ),
        (
            "?- event(on: D), X = D - $n.",
            "`$n` may be a date or a number here",
        ),
        (
            "?- event(on: D), X = micros(D).",
            "`micros` needs time, not date",
        ),
        (
            "?- event(data: D), X = day(D).",
            "`day` needs date or time, not bytes",
        ),
        ("?- event(on: D), day(D).", "`day` is a value: compare it"),
        (
            "?- event(on: D), X = D + 9999999.",
            "outside the years 1 to 9999",
        ),
        (
            "?- event(on: D), D + 9999999 > D.",
            "outside the years 1 to 9999",
        ),
        ("?- event(at: D), X = year(D + 1).", "expected `)`"),
        (
            "t(sum(D)) :- event(on: D).",
            "`sum` needs numbers, not date",
        ),
        (".rel time(a: int)", "`time` is a reserved word"),
        (
            ".rel t(a: time as unix)",
            "only for a column of an existing table",
        ),
        (
            ".rel t(a: time) table \"x\"",
            "say how the table writes `a`",
        ),
        (
            ".rel t(a: time as \"HH:MM\") table \"x\"",
            "unknown form `HH:MM` of time: use unix, unix_ms, YYYY-MM-DD HH:MM:SS",
        ),
        (
            ".rel t(a: int as unix) table \"x\"",
            "`a` is int, so it needs no `as`",
        ),
    ] {
        let mut db = db();
        db.run(EVENTS).unwrap();
        let e = db.run(program).unwrap_err().to_string();
        assert!(e.contains(want), "{program}: {e}");
    }
}

/// Each form, with a value in SQL and what it means.
#[test]
fn forms_of_existing_tables() {
    for (decl, value, form, means) in [
        (
            "DATETIME",
            "'2026-12-23 18:00:05'",
            "time as \"YYYY-MM-DD HH:MM:SS\"",
            "2026-12-23 18:00:05",
        ),
        (
            "TEXT",
            "'2026-12-23T18:00:05Z'",
            "time as \"YYYY-MM-DDTHH:MM:SSZ\"",
            "2026-12-23 18:00:05",
        ),
        (
            "TEXT",
            "'1959-12-23 18:00:05.007'",
            "time as \"YYYY-MM-DD HH:MM:SS.SSS\"",
            "1959-12-23 18:00:05.007",
        ),
        (
            "TEXT",
            "'0001-01-01T00:00:00.000009Z'",
            "time as \"YYYY-MM-DDTHH:MM:SS.SSSSSSZ\"",
            "0001-01-01 00:00:00.000009",
        ),
        (
            "TEXT",
            "'9999-12-31 23:59'",
            "time as \"YYYY-MM-DD HH:MM\"",
            "9999-12-31 23:59:00",
        ),
        ("TIMESTAMP", "-5", "time as unix", "1969-12-31 23:59:55"),
        (
            "DATETIME",
            "1798048800125",
            "time as unix_ms",
            "2026-12-23 18:00:00.125",
        ),
        (
            "DATETIME",
            "1798048800000125",
            "time as unix_us",
            "2026-12-23 18:00:00.000125",
        ),
        (
            "DATE",
            "'2024-02-29'",
            "date as \"YYYY-MM-DD\"",
            "2024-02-29",
        ),
        (
            "TEXT",
            "'00112233-4455-6677-8899-aabbccddeeff'",
            "uuid as text",
            "00112233-4455-6677-8899-aabbccddeeff",
        ),
        (
            "UUID",
            "x'00112233445566778899aabbccddeeff'",
            "uuid",
            "00112233-4455-6677-8899-aabbccddeeff",
        ),
        ("BLOB", "x'0011'", "bytes", "0011"),
        ("TEXT", "'2026-02-30'", "text", "2026-02-30"),
        ("TEXT", "'2026-12-23 1:00'", "text", "2026-12-23 1:00"),
    ] {
        let conn = TursoConn::open(":memory:").unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE t (k {decl} NOT NULL UNIQUE, v {decl}, n INTEGER);
             INSERT INTO t VALUES ({value}, {value}, 1);
             CREATE TABLE u (r {decl} REFERENCES t (k)); INSERT INTO u VALUES ({value})"
        ))
        .unwrap();
        let mut db = Db::open(conn).unwrap();
        // Long ones take several lines.
        let text = db.propose().unwrap();
        let text = text.replace("(\n    ", "(").replace(",\n    ", ", ");
        let (ty, rest) = form.split_once(' ').unwrap_or((form, ""));
        let may = text.replace(&format!(", v: {form}"), &format!(", v: {ty}? {rest}"));
        assert!(text.contains(&format!("k: {form}, v: {form}")), "{text}");
        db.run(&may).unwrap();
        db.run("update t(k: K, v: null) :- t(k: K).").unwrap();
        db.run(".rel own(k: t, m: int)").unwrap();
        let k = db.run("?- t(k: K).").unwrap()[0].rows[0][0].clone();
        assert_eq!(k.to_string(), means);
        assert_eq!(
            db.insert("own", [vec![k.clone(), Value::Int(1)]]).unwrap(),
            1
        );
        for q in [
            "?- t(k: $k, n: N).",
            "?- own($k, N), t(k: $k).",
            "?- t(k: K, n: N), own(K, _), K = $k.",
        ] {
            let found = db.run_with(q, &[("k", k.clone())]).unwrap();
            assert_eq!(found[0].rows.len(), 1, "{q}");
        }
        assert_eq!(
            db.run("?- u(K), t(k: K, n: N), own(K, N).").unwrap()[0]
                .rows
                .len(),
            1
        );
        // The table has the value as before, after both kinds of update.
        db.run("update t(k: K, v: V) :- t(k: K), own(V, _).")
            .unwrap();
        db.run_with("update t(k: $k, n: 2).", &[("k", k.clone())])
            .unwrap();
        db.run_with(
            "update t(k: $k, v: null). update t(k: $k, v: $k).",
            &[("k", k.clone())],
        )
        .unwrap();
        let mut same = 0;
        let sql = "SELECT count(*) FROM t WHERE k = v AND typeof(k) = typeof(v) AND n = 2";
        let mut one = |r: &dyn sql_traits::conn::SqlRow| {
            same = r.get_i64(0)?;
            Ok(())
        };
        db.conn().query(sql, &[], &mut one).unwrap();
        assert_eq!(same, 1, "{form}");
        assert_eq!(
            db.insert("t", [vec![k.clone(), k.clone(), Value::Int(2)]])
                .unwrap(),
            0
        );
        db.run_with("delete t(k: $k).", &[("k", k.clone())])
            .unwrap();
        assert_eq!(
            db.insert("t", [vec![k.clone(), k, Value::Int(2)]]).unwrap(),
            1
        );
        db.conn()
            .query(sql, &[], &mut |r| {
                assert_eq!(r.get_i64(0)?, 1);
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn tables_that_write_less() {
    let conn = TursoConn::open(":memory:").unwrap();
    conn.execute_batch(
        "CREATE TABLE log (at TEXT, n INTEGER);
         INSERT INTO log VALUES ('2026-12-23 18:00:00', 1), ('2026-12-23 18:00:00', 1), ('2026-12-24 07:00:00', 2);
         CREATE TABLE mixed (at TEXT); INSERT INTO mixed VALUES ('2026-12-23 18:00:00'), ('2026-12-23')",
    )
    .unwrap();
    let mut db = Db::open(conn).unwrap();
    let e = db
        .run(".rel log(at: time as unix, n: int) table \"log\"")
        .unwrap_err()
        .message;
    assert!(
        e.contains("can't be time: its table stores everything in that column as text"),
        "{e}"
    );
    let e = db
        .run(".rel log(at: time as \"YYYY-MM-DDTHH:MM\", n: int) table \"log\"")
        .unwrap_err()
        .message;
    assert!(
        e.ends_with("; write `as \"YYYY-MM-DD HH:MM:SS\"` after its type"),
        "{e}"
    );
    let e = db
        .run(".rel mixed(at: time as \"YYYY-MM-DD HH:MM:SS\") table \"mixed\"")
        .unwrap_err()
        .message;
    assert!(
        e.contains("has a row with \"2026-12-23\", which isn't of the form"),
        "{e}"
    );
    db.run(".rel log(at: time as \"YYYY-MM-DD HH:MM:SS\", n: int) table \"log\"")
        .unwrap();
    // The row that is there twice is one fact, also in a count.
    let q = "per(D, count()) :- log(at: T), D = date(T). ?- per(D, N).";
    assert_eq!(
        show(&db.run(q).unwrap()[0].rows),
        ["2026-12-23|1", "2026-12-24|1"]
    );
    let e = db
        .run("log(\"2026-12-23 18:00:00.5\", 1).")
        .unwrap_err()
        .message;
    assert!(e.contains("log.at can't hold 2026-12-23 18:00:00.5: its table writes a time as YYYY-MM-DD HH:MM:SS"), "{e}");
}
