//! Statements that a connection keeps, when the tables change under them.

use mentat_turso_conn::TursoConn;
use sql_traits::conn::{SqlConn, SqlValue};

fn all(c: &TursoConn, sql: &str) -> Vec<i64> {
    let mut out = Vec::new();
    c.query_cached(sql, &[], &mut |r| {
        out.push(r.get_i64(0)?);
        Ok(())
    })
    .unwrap();
    out
}

fn open() -> TursoConn {
    let c = TursoConn::open(":memory:").unwrap();
    c.execute_batch(
        "CREATE TABLE t (a INTEGER PRIMARY KEY, b); INSERT INTO t VALUES (1, 10), (2, 20)",
    )
    .unwrap();
    c
}

#[test]
fn counts_and_values_start_anew() {
    let c = open();
    let add = "INSERT INTO t VALUES (?, ?) ON CONFLICT DO NOTHING";
    for (a, n) in [(3i64, 1), (3, 0), (4, 1), (4, 0)] {
        assert_eq!(c.execute_cached(add, &[a.into(), a.into()]).unwrap(), n);
    }
    // A value that isn't given again is null, not the last one.
    let one = |v: &[SqlValue]| {
        let mut out = Vec::new();
        c.query_cached("SELECT ?", v, &mut |r| {
            out.push(r.get_value(0)?);
            Ok(())
        })
        .unwrap();
        out.remove(0)
    };
    assert_eq!(one(&[5i64.into()]), SqlValue::Integer(5));
    assert_eq!(one(&[]), SqlValue::Null);
    let mut out = Vec::new();
    for v in [1i64, 2] {
        c.query_named_cached(
            "SELECT b FROM t WHERE a = $a",
            &[("$a", v.into())],
            &mut |r| {
                out.push(r.get_i64(0)?);
                Ok(())
            },
        )
        .unwrap();
    }
    assert_eq!(out, [10, 20]);
}

#[test]
fn a_statement_inside_itself() {
    let c = open();
    let sql = "SELECT a FROM t ORDER BY a";
    let mut out = Vec::new();
    c.query_cached(sql, &[], &mut |r| {
        out.push((r.get_i64(0)?, all(&c, sql)));
        Ok(())
    })
    .unwrap();
    assert_eq!(out, [(1, vec![1, 2]), (2, vec![1, 2])]);
}

#[test]
fn after_an_error_or_an_early_end() {
    let c = open();
    let add = "INSERT INTO t VALUES (?, 1)";
    c.execute_cached(add, &[7i64.into()]).unwrap();
    assert!(c.execute_cached(add, &[7i64.into()]).is_err());
    assert_eq!(c.execute_cached(add, &[8i64.into()]).unwrap(), 1);
    let sql = "SELECT a FROM t ORDER BY a";
    let stop = c.query_cached(sql, &[], &mut |_| {
        Err(sql_traits::conn::SqlError::new("stop"))
    });
    assert!(stop.is_err());
    assert_eq!(all(&c, sql), [1, 2, 7, 8]);
}

#[test]
fn tables_that_change() {
    let c = open();
    let (b, star) = ("SELECT b FROM t ORDER BY a", "SELECT * FROM t WHERE a = 1");
    assert_eq!(all(&c, b), [10, 20]);
    assert_eq!(all(&c, star), [1]);
    for begin in ["SAVEPOINT s; RELEASE s", "BEGIN"] {
        c.execute_batch(begin).unwrap();
        // The same names, elsewhere in the file.
        c.execute_batch(
            "CREATE TABLE fill (x); DROP TABLE t; CREATE TABLE other (x); CREATE TABLE t (b, a)",
        )
        .unwrap();
        c.execute_batch("INSERT INTO t VALUES (7, 1), (8, 2)")
            .unwrap();
        assert_eq!(all(&c, b), [7, 8]);
        assert_eq!(all(&c, star), [7]);
        c.execute_batch("DROP TABLE fill; DROP TABLE other")
            .unwrap();
        // Without our clearing the list.
        let core = c.core();
        core.prepare_execute_batch(
            "DROP TABLE t; CREATE TABLE u (x); CREATE TABLE t (a, b); INSERT INTO t VALUES (1, 5)",
        )
        .unwrap();
        assert_eq!(all(&c, b), [5]);
        assert_eq!(all(&c, star), [1]);
        core.prepare_execute_batch("DROP TABLE u").unwrap();
    }
    c.execute_batch("COMMIT").unwrap();
    assert_eq!(all(&c, b), [5]);
}

#[test]
fn other_connections_change_tables() {
    let c = open();
    let sql = "SELECT * FROM t ORDER BY 1";
    assert_eq!(all(&c, sql), [1, 2]);
    c.reconnect()
        .unwrap()
        .execute_batch("DROP TABLE t; CREATE TABLE t (z, a); INSERT INTO t VALUES (9, 9)")
        .unwrap();
    assert_eq!(all(&c, sql), [9]);
}

/// After a rollback, other changes give the schema the number it had before.
#[test]
fn tables_that_were_undone() {
    let c = open();
    let sql = "SELECT * FROM n";
    for (undo, begin) in [
        ("ROLLBACK", "BEGIN"),
        ("ROLLBACK TO s; RELEASE s", "SAVEPOINT s"),
    ] {
        c.execute_batch(begin).unwrap();
        c.execute_batch("CREATE TABLE n (x)").unwrap();
        c.execute_cached("INSERT INTO n VALUES (1)", &[]).unwrap();
        assert_eq!(all(&c, sql), [1]);
        c.execute_batch(undo).unwrap();
        c.execute_batch(begin).unwrap();
        c.execute_batch("CREATE TABLE m (y); CREATE TABLE n (y, x)")
            .unwrap();
        c.execute_batch("INSERT INTO m VALUES (3); INSERT INTO n VALUES (2, 1)")
            .unwrap();
        assert_eq!(all(&c, sql), [2]);
        c.execute_batch(undo).unwrap();
    }
}

#[test]
fn temporary_tables() {
    let c = open();
    for turn in 0..3i64 {
        // Other tables before it, so that it isn't at the same place each time.
        for i in 0..turn {
            c.execute_batch(&format!("CREATE TEMP TABLE f{turn}{i} (x)"))
                .unwrap();
        }
        c.execute_batch("CREATE TEMP TABLE w (x INTEGER PRIMARY KEY)")
            .unwrap();
        c.execute_cached("INSERT INTO temp.w VALUES (?)", &[turn.into()])
            .unwrap();
        assert_eq!(all(&c, "SELECT x FROM temp.w"), [turn]);
        let joined = "SELECT t.a FROM temp.w AS w CROSS JOIN t WHERE t.a = w.x";
        let want = if turn == 0 { vec![] } else { vec![turn] };
        assert_eq!(all(&c, joined), want);
        c.execute_batch("DROP TABLE temp.w").unwrap();
    }
}

#[test]
fn semi_naive_loops() {
    let c = open();
    c.execute_batch("CREATE TABLE p (a TEXT NOT NULL, b TEXT NOT NULL, PRIMARY KEY (a, b)); INSERT INTO p VALUES ('a','b'),('b','c'),('c','d'),('d','e')").unwrap();
    for _ in 0..3 {
        c.execute_batch("CREATE TEMP TABLE w (c0 TEXT, c1 TEXT, UNIQUE (c0, c1))")
            .unwrap();
        c.execute_cached(
            "INSERT INTO temp.w SELECT a, b FROM p WHERE true ON CONFLICT DO NOTHING",
            &[],
        )
        .unwrap();
        let mut lo = 0i64;
        let mut seen = Vec::new();
        loop {
            let hi = all(&c, "SELECT max(rowid) FROM temp.w")[0];
            let n = all(&c, "SELECT count(*) FROM temp.w")[0];
            seen.push((hi, n));
            if hi <= lo {
                break;
            }
            c.query_named_cached("INSERT INTO temp.w SELECT w.c0, p.b FROM temp.w AS w CROSS JOIN p WHERE w.rowid > $lo AND w.rowid <= $hi AND p.a = w.c1 ON CONFLICT DO NOTHING", &[("$lo", lo.into()), ("$hi", hi.into())], &mut |_| Ok(())).unwrap();
            lo = hi;
        }
        assert_eq!(seen, [(4, 4), (7, 7), (9, 9), (10, 10), (10, 10)]);
        c.execute_batch("DROP TABLE temp.w").unwrap();
    }
}
