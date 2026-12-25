//! Tab-separated, single-line integer programs from transactions.py. Keep the
//! normal write free of queries that might create indexes or change the check.
use super::{memory, Result};
use mentat_datalog::{Answer, ConstraintState, Value};

type Rows = Vec<Vec<Vec<i64>>>;

fn rows(answers: Vec<Answer>) -> Result<Rows> {
    let mut result = Vec::new();
    for answer in answers {
        let mut relation = Vec::new();
        for row in answer.rows {
            let mut values = Vec::new();
            for value in row {
                let Value::Int(n) = value else {
                    return Err("non-integer result".into());
                };
                values.push(n);
            }
            relation.push(values);
        }
        relation.sort_unstable();
        result.push(relation);
    }
    Ok(result)
}

pub fn run(line: &str) -> Result<String> {
    let fields: Vec<_> = line.split('\t').collect();
    let [id, mode, program, seed, edit, queries, probe, options @ ..] = fields.as_slice() else {
        return Err("invalid transaction request".into());
    };
    let id = id.parse::<usize>()?;
    let mut db = memory()?;
    db.run(&format!("{program} {seed}"))?;
    if *mode == "fresh" {
        let visible = rows(db.run(queries)?)?;
        return Ok(format!(r#"{{"id":{id},"visible":{visible:?}}}"#));
    }
    let diagnostic = match *mode {
        "normal" => false,
        "diagnostic" => true,
        _ => return Err("unknown transaction mode".into()),
    };
    // Only limit the measured transaction. Seed and fresh evaluation must
    // keep their normal settings. Old requests omit the optional eighth field.
    match options {
        [] => (),
        [limit] => db.set_most_news(limit.parse()?),
        _ => return Err("unexpected transaction options".into()),
    }
    db.set_twice(diagnostic);
    let before = db.log()?;
    let counts = db.check_counts();
    let mut tx = db.begin()?;
    tx.run(edit)?;
    let mut detail = String::new();
    if diagnostic {
        let checks = tx.violations(1)?;
        let [check] = checks.as_slice() else {
            return Err("expected one denial".into());
        };
        let broken = match &check.state {
            ConstraintState::Holds => false,
            ConstraintState::Violated(report) => !report.found.is_empty(),
            ConstraintState::Unknown(error) => return Err(error.to_string().into()),
        };
        let candidate = rows(tx.run(queries)?)?;
        detail = format!(r#","broken":{broken},"candidate":{candidate:?}"#);
    }
    let accepted = match tx.commit() {
        Ok(_) => true,
        Err(e) if e.violated.is_some() => false,
        Err(e) => return Err(e.into()),
    };
    let mut checks = db.check_counts();
    for (n, old) in checks.iter_mut().zip(counts) {
        *n -= old;
    }
    let after = db.log()?;
    let prefix = after.starts_with(&before);
    let ids = |log: &[(i64, String)]| log.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    let (old, new) = (ids(&before), ids(&after));
    let visible = rows(db.run(queries)?)?;
    if !probe.is_empty() {
        db.run(probe)?;
        let follow = rows(db.run(queries)?)?;
        detail.push_str(&format!(r#","follow":{follow:?}"#));
    }
    Ok(format!(
        r#"{{"id":{id},"accepted":{accepted},"checks":{checks:?},"prefix":{prefix},"before":{old:?},"after":{new:?},"visible":{visible:?}{detail}}}"#
    ))
}
