//! Replay the small integer fixtures from tools/datalog-alloy/check.py on Turso.
//! One request and one JSON reply per line. Transactions use tab-separated fields.
#[path = "alloy_replay/recursion.rs"]
mod recursion;
#[path = "alloy_replay/transactions.rs"]
mod transactions;
use mentat_datalog::{Db, Value};
use mentat_turso::TursoConn;
use std::error::Error;
use std::io::{self, BufRead, Write};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn memory() -> Result<Db<TursoConn>> {
    Ok(Db::open(TursoConn::open(":memory:")?)?)
}

fn query(db: &mut Db<TursoConn>, q: &str) -> Result<Vec<Vec<i64>>> {
    let mut rows = Vec::new();
    for row in db.run(q)?.remove(0).rows {
        let mut cells = Vec::new();
        for v in row {
            let Value::Int(n) = v else {
                return Err("expected integer".into());
            };
            cells.push(n);
        }
        rows.push(cells);
    }
    rows.sort_unstable();
    Ok(rows)
}

fn graph(op: &str, args: &[i64]) -> Result<Vec<Vec<i64>>> {
    let [src, dst, edges @ ..] = args else {
        return Err("missing endpoints".into());
    };
    let mut program = String::from(
        ".rel edge(a: int, b: int)
         path(A,B) :- edge(A,B).
         path(A,C) :- path(A,B), edge(B,C).",
    );
    for pair in edges.chunks(2) {
        let [a, b] = pair else {
            return Err("incomplete edge".into());
        };
        program.push_str(&format!(" edge({a},{b})."));
    }
    let mut db = memory()?;
    db.run(&program)?;
    if op == "nonlinear" {
        db.run("both(A,B) :- edge(A,B). both(A,C) :- both(A,B), both(B,C).")?;
        let both = query(&mut db, "?- both(A,B).")?;
        assert_eq!(both, query(&mut db, "?- path(A,B).")?, "{program}");
        return Ok(both);
    }
    if op == "bound" {
        let q = format!("?- path(A,{dst}).");
        let optimized = query(&mut db, &q)?;
        db.set_pushdown(false);
        assert_eq!(optimized, query(&mut db, &q)?, "{program} {q}");
        return Ok(optimized);
    }

    let prefix = match op {
        "insert" => "",
        "delete" => "delete ",
        _ => return Err("unknown graph operation".into()),
    };
    let edit = format!("{prefix}edge({src},{dst}).");
    let q = "?- path(A,B).";
    db.run(".store path ?- path(A,B).")?;
    let before = db.store_counts();
    db.run(&edit)?;
    let maintained = query(&mut db, q)?;
    // A rebuild can mask a missing incremental path.
    assert_eq!(
        db.store_counts(),
        (before.0 + 1, before.1),
        "{program} {edit}"
    );

    let mut fresh = memory()?;
    fresh.run(&program)?;
    fresh.run(&edit)?;
    assert_eq!(maintained, query(&mut fresh, q)?, "{program} {edit}");
    Ok(maintained)
}

fn history(args: &[i64]) -> Result<Vec<Vec<i64>>> {
    let mut db = memory()?;
    let mut facts =
        String::from(".rel person(id: int) key id .rel pet(id: int, owner: person) key id");
    let mut deletes = String::new();
    let mut keys = Vec::new();
    for row in args.chunks(3) {
        let [id, owner, gone] = row else {
            return Err("incomplete pet".into());
        };
        facts.push_str(&format!(" person({owner}). pet({id},{owner})."));
        keys.push(*owner);
        if *gone == 1 {
            deletes.push_str(&format!(" delete pet({id},_)."));
        }
    }
    db.run(&facts)?;
    db.run(&deletes)?;
    db.run(".change pet(owner: person) drop id")?;
    keys.sort_unstable();
    keys.dedup();
    let owners = keys.iter().copied().map(Value::Int).collect::<Vec<_>>();
    let people = db.pull("person(pet.owner(*)) as of 1", &owners)?;
    assert_eq!(people.len(), owners.len());
    for (person, owner) in people.iter().zip(&owners) {
        let pets = person.as_ref().ok_or("missing person")?.rows("pet.owner");
        assert_eq!(pets.len(), 1, "{facts} {deletes}");
        assert_eq!(pets[0].value("owner"), Some(owner));
    }
    let rows = query(&mut db, "?- pet(X) as of 1.")?;
    assert_eq!(
        rows,
        keys.into_iter().map(|id| vec![id]).collect::<Vec<_>>()
    );
    Ok(rows)
}

// Per snapshot emit the ordinary answer and one child list per requested parent.
// Keep duplicates in every list so a repeated child cannot disappear in a set.
fn snapshots(args: &[i64]) -> Result<Vec<Vec<i64>>> {
    if args.len() != 6 {
        return Err("expected three (owner, end) pairs".into());
    }
    let mut db = memory()?;
    let mut program = String::from(
        ".rel person(id: int) key id .rel pet(id: int, owner: person) key id person(0). person(1).",
    );
    let mut deletes = [String::new(), String::new()];
    for (id, pair) in args.as_chunks::<2>().0.iter().enumerate() {
        program.push_str(&format!(" pet({id},{}).", pair[0]));
        match pair[1] {
            2 | 3 => deletes[(pair[1] - 2) as usize].push_str(&format!(" delete pet({id},_).")),
            4 => (),
            _ => return Err("invalid deletion time".into()),
        }
    }
    db.run(&program)?;
    for delete in deletes {
        if delete.is_empty() {
            return Err("missing deletion".into());
        }
        db.run(&delete)?;
    }
    db.run(".change pet(owner: person) drop id")?;

    let keys = [0, 1, 0].map(Value::Int);
    let mut result = Vec::new();
    for at in 1..=3 {
        let rows = query(&mut db, &format!("?- pet(X) as of {at}."))?;
        result.push(rows.into_iter().flatten().collect());
        let people = db.pull(&format!("person(id, pet.owner(*)) as of {at}"), &keys)?;
        assert_eq!(people.len(), keys.len());
        for (person, key) in people.iter().zip(&keys) {
            let parent = person.as_ref().ok_or("missing person")?;
            assert_eq!(parent.value("id"), Some(key));
            let mut children = Vec::new();
            for pet in parent.rows("pet.owner") {
                let Some(Value::Int(owner)) = pet.value("owner") else {
                    return Err("missing pet owner".into());
                };
                children.push(*owner);
            }
            result.push(children);
        }
    }
    Ok(result)
}

fn main() -> Result<()> {
    for line in io::stdin().lock().lines() {
        let line = line?;
        if let Some(request) = line.strip_prefix("recursion\t") {
            let reply = recursion::run(request).map_err(|e| format!("recursion {request}: {e}"))?;
            writeln!(io::stdout().lock(), "{reply}")?;
            continue;
        }
        if let Some(request) = line.strip_prefix("transaction\t") {
            match transactions::run(request) {
                Ok(reply) => writeln!(io::stdout().lock(), "{reply}")?,
                Err(e) => return Err(format!("transaction {request}: {e}").into()),
            }
            continue;
        }
        let mut words = line.split_whitespace();
        let op = words.next().ok_or("empty request")?;
        let args = words
            .map(str::parse)
            .collect::<std::result::Result<Vec<i64>, _>>()?;
        let rows = if op == "snapshots" {
            snapshots(&args)?
        } else if op == "history" {
            history(&args)?
        } else {
            graph(op, &args)?
        };
        writeln!(io::stdout().lock(), "{rows:?}")?;
    }
    Ok(())
}
