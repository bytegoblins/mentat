//! Reachability replay. Only inputs cross the wire. Answers and maintenance
//! counters are checked independently by tools/datalog-alloy/recursion.py.
use super::{memory, query, Result};
use mentat_datalog::Db;
use mentat_turso::TursoConn;
use std::collections::BTreeSet;

fn observe(db: &mut Db<TursoConn>, rel: &str, nodes: usize) -> Result<Vec<Vec<Vec<i64>>>> {
    let mut results = vec![
        query(db, "?- edge(X,Y).")?,
        query(db, &format!("?- {rel}(X,Y)."))?,
    ];
    for n in 0..nodes {
        results.push(query(db, &format!("?- {rel}({n},Y)."))?);
        results.push(query(db, &format!("?- {rel}(X,{n})."))?);
    }
    Ok(results)
}

fn facts(edges: &BTreeSet<(usize, usize)>) -> String {
    edges
        .iter()
        .map(|(a, b)| format!(" edge({a},{b})."))
        .collect()
}

pub fn run(line: &str) -> Result<String> {
    let mut words = line.split_whitespace();
    let id: usize = words.next().ok_or("missing id")?.parse()?;
    let step = match words.next() {
        Some("linear") => "edge",
        Some("nonlinear") => "path",
        _ => return Err("invalid recursive rule".into()),
    };
    let mode = words.next().ok_or("missing storage mode")?;
    let remove = match words.next() {
        Some("add") => false,
        Some("delete") => true,
        _ => return Err("invalid edit".into()),
    };
    let args = words
        .map(str::parse)
        .collect::<std::result::Result<Vec<usize>, _>>()?;
    let &[nodes, src, dst, ref pairs @ ..] = args.as_slice() else {
        return Err("missing graph".into());
    };
    if !(2..=4).contains(&nodes) || args[1..].iter().any(|&v| v >= nodes) || pairs.len() % 2 != 0 {
        return Err("invalid graph".into());
    }
    let mut edges: BTreeSet<_> = pairs
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| (p[0], p[1]))
        .collect();
    let rules = format!(
        ".rel edge(a: int,b: int) path(X,Y) :- edge(X,Y). path(X,Z) :- path(X,Y), {step}(Y,Z)."
    );
    let mut db = memory()?;
    let rel = if mode == "wrapper" { "answer" } else { "path" };
    let (initial, counts) = match mode {
        "stored" | "wrapper" => {
            let wrapper = if mode == "wrapper" {
                "answer(X,Y) :- path(X,Y)."
            } else {
                ""
            };
            db.run(&format!("{rules} {} {wrapper} .store {rel}", facts(&edges)))?;
            let initial = query(&mut db, &format!("?- {rel}(X,Y)."))?;
            let before = db.store_counts();
            let op = if remove { "delete " } else { "" };
            db.run(&format!("{op}edge({src},{dst})."))?;
            (initial, before)
        }
        "fresh" => {
            if remove {
                edges.remove(&(src, dst));
            } else {
                edges.insert((src, dst));
            }
            db.run(&format!("{rules} {}", facts(&edges)))?;
            (vec![], db.store_counts())
        }
        _ => return Err("unknown storage mode".into()),
    };
    let enabled = observe(&mut db, rel, nodes)?;
    db.set_pushdown(false);
    let disabled = observe(&mut db, rel, nodes)?;
    let after = db.store_counts();
    let delta = [after.0 - counts.0, after.1 - counts.1];
    // Compare plans only after both reads. EXPLAIN can create indexes.
    let mut changed = Vec::new();
    if mode == "fresh" {
        for q in ["?- path(0,Y).", "?- path(X,0)."] {
            db.set_pushdown(false);
            let plain = db.explain(q)?;
            db.set_pushdown(true);
            changed.push(db.explain(q)? != plain);
        }
    }
    Ok(format!(
        r#"{{"id":{id},"initial":{initial:?},"counts":{delta:?},"on":{enabled:?},"off":{disabled:?},"plans":{changed:?}}}"#
    ))
}
