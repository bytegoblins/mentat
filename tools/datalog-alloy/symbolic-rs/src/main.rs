mod engine;
mod lattice;
use engine::{Engine, Event, Stop};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, BufRead};

#[derive(Deserialize)]
enum Request {
    Run {
        sorts: Vec<String>,
        batches: Vec<Vec<Event>>,
        target: Option<usize>,
        threshold: Option<i64>,
        #[serde(default)]
        first: bool,
    },
    Rights {
        n: usize,
        grants: lattice::Grants,
        edges: Vec<(usize, usize)>,
    },
    Routes {
        rows: Vec<lattice::Move>,
        natural: u32,
    },
    Interval(i32, i32, i32, i32),
    Costs {
        n: usize,
        leaves: Vec<usize>,
        nodes: Vec<(usize, usize, usize)>,
    },
}

fn run(request: Request) -> Result<Value, Stop> {
    match request {
        Request::Run {
            sorts,
            batches,
            target,
            threshold,
            first,
        } => {
            let mut engine = Engine::new(sorts.clone(), target, threshold)?;
            let round = if first {
                Some(
                    Engine::new(sorts, None, None)?
                        .first_round(batches.first().ok_or(Stop::Invalid)?)?,
                )
            } else {
                None
            };
            let mut snapshots = vec![];
            for batch in batches {
                snapshots.push(engine.batch(batch, 100_000, || false)?);
            }
            Ok(json!({"snapshots": snapshots, "first": round}))
        }
        Request::Rights { n, grants, edges } => lattice::rights(n, grants, edges),
        Request::Routes { rows, natural } => lattice::routes(rows, natural),
        Request::Interval(a, b, c, d) => {
            let (domain, guard) = lattice::interval(a, b, c, d);
            Ok(json!({"domain":domain,"guard":guard}))
        }
        Request::Costs { n, leaves, nodes } => {
            let mut costs = vec![None; n];
            for x in leaves {
                costs[x] = Some(1u64);
            }
            loop {
                let mut changed = false;
                for &(x, l, r) in &nodes {
                    if let (Some(a), Some(b)) = (costs[l], costs[r]) {
                        let cost = a
                            .checked_add(b)
                            .and_then(|v| v.checked_add(1))
                            .ok_or(Stop::Invalid)?;
                        if costs[x].is_none_or(|old| old > cost) {
                            costs[x] = Some(cost);
                            changed = true;
                        }
                    }
                }
                if !changed {
                    return Ok(json!(costs));
                }
            }
        }
    }
}

// Private JSON-lines protocol for the repository's trusted finite fixtures.
fn main() {
    for line in io::stdin().lock().lines() {
        let request = serde_json::from_str(&line.unwrap()).unwrap();
        println!("{}", run(request).unwrap_or_else(|e| json!({"stop":e})));
    }
}
