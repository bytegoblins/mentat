// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The Datalog front end on Turso.

#![allow(clippy::unwrap_used, clippy::panic)]

mod calls;
mod change;
mod conditions;
mod connections;
mod counts;
mod declared;
mod hazards;
mod language;
mod page;
mod probes;
mod pull;
mod random;
mod search;
mod stop;
mod things;
mod types;
mod warnings;
mod writes;

use mentat_datalog::{Db, Value};
use mentat_turso_conn::TursoConn;

fn db() -> Db<TursoConn> {
    Db::open(TursoConn::open(":memory:").unwrap()).unwrap()
}

/// Rows as text, sorted: `ann|bob`.
fn show(rows: &[Vec<Value>]) -> Vec<String> {
    let mut out: Vec<String> = rows
        .iter()
        .map(|r| {
            let cells: Vec<String> = r.iter().map(Value::to_string).collect();
            cells.join("|")
        })
        .collect();
    out.sort();
    out
}
