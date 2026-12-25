//! [`mentat_datalog`] in the browser: a database in memory, with programs in and JSON out. Build it
//! with `scripts/build-wasm.sh`; the pages are in `web/`.
#![cfg(all(target_arch = "wasm32", target_os = "unknown"))]

use mentat_datalog::ast::{Statement, Value};
use mentat_datalog::{parse, Answer, Db, Error, Pos, Result, Violations};
use mentat_turso_conn::{set_clock, TursoConn};
use serde_json::{json, Map, Value as Json};
use wasm_bindgen::prelude::*;

/// JavaScript has no exact integers above this.
const EXACT: u64 = 1 << 53;

/// A database in memory. It is gone when the page is closed, unless the page keeps the programs and
/// runs them again.
#[wasm_bindgen]
pub struct Datalog {
    db: Db<TursoConn>,
}

#[wasm_bindgen]
impl Datalog {
    #[wasm_bindgen(constructor)]
    pub fn new() -> std::result::Result<Datalog, JsError> {
        let conn = TursoConn::open(":memory:").map_err(|e| JsError::new(&e.to_string()))?;
        let db = Db::open(conn).map_err(|e| JsError::new(&e.to_string()))?;
        Ok(Datalog { db })
    }

    /// Run a program. `params` is empty, or JSON such as `{"type": "ghost"}` for `$type`. `at` is
    /// the time of its transaction, in milliseconds since 1970: `Date.now()`, or the time from
    /// before if this is a program that was kept.
    ///
    /// The answer is JSON: `{"error": {message, line, column, violated}}`, or
    /// - `answers`: `{columns, types, rows}` for each question. Integers that JavaScript can't
    ///   hold are texts, and so is every value but numbers, bools and null.
    /// - `changed`: how many rows it added, changed or removed.
    /// - `tx`: the number of its transaction, or null if it made none.
    /// - `keep`: whether it did anything that later programs can see.
    /// - `warnings`: `{message, line, column}`.
    pub fn run(&mut self, src: &str, params: &str, at: f64) -> String {
        set_clock(Some(at));
        let done = self.go(src, params);
        set_clock(None);
        done.unwrap_or_else(|e| json!({ "error": error(&e) }))
            .to_string()
    }

    /// What the database holds, oldest first: `{kind, text}`, with `kind` one of `relation`,
    /// `constraint`, `rule` and `other`, and for a relation also `name` and its `columns`,
    /// `{name, type}`.
    pub fn source(&self) -> std::result::Result<String, JsError> {
        let all = || -> Result<Json> {
            let mut out = Vec::new();
            for src in self.db.source()? {
                for (statement, _) in parse(&src)? {
                    out.push(described(&statement, src.trim()));
                }
            }
            Ok(out.into())
        };
        Ok(all().map_err(|e| JsError::new(&e.to_string()))?.to_string())
    }
}

impl Datalog {
    fn go(&mut self, src: &str, params: &str) -> Result<Json> {
        let params = values(params)?;
        let params: Vec<(&str, Value)> = params
            .iter()
            .map(|(name, v)| (name.as_str(), v.clone()))
            .collect();
        let last = |db: &Db<TursoConn>| Ok::<_, Error>(db.log()?.last().map(|tx| tx.0));
        let (tx, source) = (last(&self.db)?, self.db.source()?);
        let answers = self.db.run_with(src, &params)?;
        let changed = self.db.changed();
        let new = last(&self.db)?.filter(|now| Some(*now) != tx);
        let keep = changed > 0 || new.is_some() || self.db.source()? != source;
        let warnings: Vec<Json> = (self.db.warnings().iter())
            .map(|w| placed(&w.message, w.pos))
            .collect();
        Ok(json!({
            "answers": answers.iter().map(answer).collect::<Vec<Json>>(),
            "changed": changed,
            "tx": new,
            "keep": keep,
            "warnings": warnings,
        }))
    }
}

fn values(params: &str) -> Result<Vec<(String, Value)>> {
    let wrong = |message: String| Error {
        message,
        pos: None,
        violated: None,
        stopped: false,
    };
    if params.trim().is_empty() {
        return Ok(Vec::new());
    }
    let all: Map<String, Json> =
        serde_json::from_str(params).map_err(|e| wrong(format!("the values: {e}")))?;
    let one = |(name, v): (String, Json)| {
        let v = match &v {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(*b),
            Json::String(s) => Value::Text(s.clone()),
            Json::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(i), _) => Value::Int(i),
                (_, Some(r)) if n.is_f64() => Value::Real(r),
                _ => return Err(wrong(format!("{name}: {n} is too large"))),
            },
            _ => {
                return Err(wrong(format!(
                    "{name}: a value can't be a list or an object"
                )))
            }
        };
        Ok((name, v))
    };
    all.into_iter().map(one).collect()
}

fn answer(a: &Answer) -> Json {
    let types: Vec<Json> = (0..a.columns.len())
        .map(|i| a.rows.iter().find_map(|r| kind(&r[i])).into())
        .collect();
    let rows: Vec<Vec<Json>> = (a.rows.iter())
        .map(|r| r.iter().map(value).collect())
        .collect();
    json!({ "columns": a.columns, "types": types, "rows": rows })
}

fn kind(v: &Value) -> Option<&'static str> {
    Some(match v {
        Value::Null => return None,
        Value::Int(_) => "int",
        Value::Real(_) => "real",
        Value::Text(_) => "text",
        Value::Bool(_) => "bool",
        Value::Date(_) => "date",
        Value::Time(_) => "time",
        Value::Uuid(_) => "uuid",
        Value::Bytes(_) => "bytes",
    })
}

fn value(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) if i.unsigned_abs() <= EXACT => json!(i),
        // JSON has no infinity.
        Value::Real(r) if r.is_finite() => json!(r),
        _ => json!(v.to_string()),
    }
}

fn placed(message: &str, pos: Option<Pos>) -> Json {
    json!({ "message": message, "line": pos.map(|p| p.line), "column": pos.map(|p| p.col) })
}

fn error(e: &Error) -> Json {
    let mut out = placed(&e.message, e.pos);
    out["violated"] = e.violated.as_deref().map_or(Json::Null, violated);
    out
}

/// Each way to break it, as `{name: value}`.
fn violated(v: &Violations) -> Json {
    let found = v.found.iter().map(|found| {
        let values = found
            .values
            .iter()
            .map(|(name, v)| (name.clone(), value(v)));
        values.collect::<Map<String, Json>>()
    });
    json!({
        "constraint": v.constraint.trim(),
        "found": found.collect::<Vec<_>>(),
        "more": v.more,
    })
}

fn described(s: &Statement, text: &str) -> Json {
    match s {
        Statement::Relation(r) => {
            let columns = r.columns.iter().map(|c| {
                let null = if c.nullable { "?" } else { "" };
                json!({ "name": c.name, "type": format!("{}{null}", c.ty) })
            });
            json!({
                "kind": "relation",
                "text": text,
                "name": r.name,
                "columns": columns.collect::<Vec<Json>>(),
            })
        }
        Statement::Deny(..) => json!({ "kind": "constraint", "text": text }),
        Statement::Rule(_) => json!({ "kind": "rule", "text": text }),
        _ => json!({ "kind": "other", "text": text }),
    }
}
