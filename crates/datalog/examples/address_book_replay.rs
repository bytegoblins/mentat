//! Replay the state and edit representatives from tools/datalog-alloy/address_book.py.
//! A pair is encoded as 5 * source + target. Each line holds pairs, then |, then edits.
mod contact_book;
use mentat_datalog::{Answer, ConstraintState, Value};
use std::error::Error;
use std::io::{self, BufRead, Write};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn pairs(ids: &[Value], answer: &Answer) -> Result<Vec<usize>> {
    let id = |value: &Value| ids.iter().position(|v| v == value).ok_or("unknown target");
    let mut out = Vec::new();
    for row in &answer.rows {
        let [a, b] = row.as_slice() else {
            return Err("expected a pair".into());
        };
        out.push(id(a)? * ids.len() + id(b)?);
    }
    out.sort_unstable(); // Keep duplicates visible.
    Ok(out)
}

fn params(ids: &[Value], code: &str) -> Result<[(&'static str, Value); 2]> {
    let n = code.parse::<usize>()?;
    let src = ids.get(n / ids.len()).ok_or("bad pair")?;
    Ok([("a", src.clone()), ("b", ids[n % ids.len()].clone())])
}

const ADD: &str = "link($a,$b).";
const DELETE: &str = "delete link($a,$b).";

fn replay(line: &str) -> Result<Vec<Vec<usize>>> {
    let (links, edits) = line.split_once('|').ok_or("missing separator")?;
    let mut db = contact_book::empty()?;
    // Match the target numbering in contact_spec.py.
    let ids: Vec<_> = db
        .run(
            r#"?- target(I,"alias") order by I.
        ?- target(I,"group") order by I. ?- target(I,"address") order by I."#,
        )?
        .into_iter()
        .flat_map(|a| a.rows)
        .flatten()
        .collect();
    if ids.len() != 5 {
        return Err("expected five targets".into());
    }
    if !links.trim().is_empty() {
        let mut seed = db.begin()?;
        for pair in links.split_whitespace() {
            seed.run_with(ADD, &params(&ids, pair)?)?;
        }
        seed.commit()?;
    }
    let mut out = Vec::new();
    for answer in db.run("?- link(N,T). ?- lookup(N,T). ?- can_add(N,T). ?- can_delete(N,T).")? {
        out.push(pairs(&ids, &answer)?);
    }
    for edit in edits.split_whitespace() {
        let delete = edit.starts_with('-');
        let code = edit
            .strip_prefix(['+', '-'])
            .ok_or("expected signed edit")?;
        let mut tx = db.begin()?;
        let args = params(&ids, code)?;
        tx.run_with(if delete { DELETE } else { ADD }, &args)?;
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
        let actual = pairs(&ids, &answers[0])?;
        // Restore only real changes. A repeated addition must not lose an old edge.
        if actual != out[0] {
            db.run_with(if delete { ADD } else { DELETE }, &args)?;
            if pairs(&ids, &db.run("?- link(N,T).")?[0])? != out[0] {
                return Err("failed to restore book".into());
            }
        }
        out.push(actual);
        out.push(pairs(&ids, &answers[1])?);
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
