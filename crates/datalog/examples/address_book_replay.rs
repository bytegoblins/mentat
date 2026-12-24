//! Replay the state and edit representatives from tools/datalog-alloy/address_book.py.
//! A pair is encoded as 5 * source + target. Each line holds pairs, then |, then edits.
use mentat_datalog::{Answer, ConstraintState, Db, Value};
use mentat_turso::TursoConn;
use std::error::Error;
use std::io::{self, BufRead, Write};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const IDS: [&str; 5] = ["desk", "spare", "team", "ada@example.org", "jo@example.org"];

fn id(v: &Value) -> Result<usize> {
    let Value::Text(name) = v else {
        return Err("expected a text id".into());
    };
    IDS.iter()
        .position(|s| s == name)
        .ok_or_else(|| format!("unknown id {name}").into())
}

fn pairs(answer: &Answer) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    for row in &answer.rows {
        let [a, b] = row.as_slice() else {
            return Err("expected a pair".into());
        };
        out.push(id(a)? * IDS.len() + id(b)?);
    }
    out.sort_unstable(); // Keep duplicates visible.
    Ok(out)
}

fn link(code: &str, delete: bool) -> Result<String> {
    let n = code.parse::<usize>()?;
    let src = IDS.get(n / IDS.len()).ok_or("bad pair")?;
    let dst = IDS[n % IDS.len()];
    let prefix = if delete { "delete " } else { "" };
    Ok(format!("{prefix}link(\"{src}\",\"{dst}\"). "))
}

fn replay(line: &str) -> Result<Vec<Vec<usize>>> {
    let (links, edits) = line.split_once('|').ok_or("missing separator")?;
    let mut db = Db::open(TursoConn::open(":memory:")?)?;
    db.run(include_str!("address_book.dl"))?;
    let mut seed = String::new();
    for pair in links.split_whitespace() {
        seed.push_str(&link(pair, false)?);
    }
    if !seed.is_empty() {
        db.run(&seed)?;
    }
    let mut out = Vec::new();
    for answer in db.run("?- link(N,T). ?- lookup(N,T). ?- can_add(N,T). ?- can_delete(N,T).")? {
        out.push(pairs(&answer)?);
    }
    for edit in edits.split_whitespace() {
        let delete = edit.starts_with('-');
        let code = edit
            .strip_prefix(['+', '-'])
            .ok_or("expected signed edit")?;
        let mut tx = db.begin()?;
        tx.run(&link(code, delete)?)?;
        // A full check and the incremental commit path must agree.
        let mut broken = Vec::new();
        for (i, constraint) in tx.violations(1)?.into_iter().enumerate() {
            match constraint.state {
                ConstraintState::Holds => (),
                ConstraintState::Violated(_) => broken.push(i),
                ConstraintState::Unknown(e) => return Err(e.into()),
            }
        }
        let accepted = match tx.commit() {
            Ok(_) => true,
            Err(e) if e.violated.is_some() => false,
            Err(e) => return Err(e.into()),
        };
        out.push(broken);
        out.push(vec![usize::from(accepted)]);
        let answers = db.run("?- link(N,T). ?- lookup(N,T).")?;
        let actual = pairs(&answers[0])?;
        // Restore only real changes. A repeated addition must not lose an old edge.
        if actual != out[0] {
            db.run(&link(code, !delete)?)?;
            if pairs(&db.run("?- link(N,T).")?[0])? != out[0] {
                return Err("failed to restore book".into());
            }
        }
        out.push(actual);
        out.push(pairs(&answers[1])?);
    }
    Ok(out)
}

fn main() -> Result<()> {
    for line in io::stdin().lock().lines() {
        let line = line?;
        let result = replay(&line).map_err(|e| format!("{line}: {e}"))?;
        writeln!(io::stdout().lock(), "{result:?}")?;
    }
    Ok(())
}
