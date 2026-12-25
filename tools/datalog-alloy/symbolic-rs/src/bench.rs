//! Optional microbenchmark. Run one variant per process to measure peak RSS.
use super::*;
use std::collections::BTreeSet;
use std::time::Instant;

type Fact = (usize, u64);

fn normalized(edges: &[(usize, usize)], mut pending: Vec<Fact>) -> (Vec<Fact>, Stats) {
    let mut children = BTreeMap::<_, Vec<_>>::new();
    for &(child, parent) in edges {
        children.entry(parent).or_default().push(child);
    }
    let mut known = BTreeSet::new();
    let mut stats = Stats::default();
    while !pending.is_empty() {
        let mut changes = vec![];
        stats.candidates += pending.len();
        for (u, r) in std::mem::take(&mut pending) {
            if known.insert((u, r)) {
                changes.push((u, r));
                if let Some(users) = children.get(&u) {
                    pending.extend(users.iter().map(|&x| (x, r)));
                }
            } else {
                stats.unchanged += 1;
            }
        }
        stats.changes.push(changes);
    }
    (known.into_iter().collect(), stats)
}

#[test]
#[ignore = "run with SHAPE=star|cycle|sparse|spread and FORM=packed|normalized"]
fn measure() {
    let n = 32768;
    let shape = std::env::var("SHAPE").unwrap();
    let form = std::env::var("FORM").unwrap();
    let edges: Vec<_> = match shape.as_str() {
        "star" => (1..n).map(|i| (i, 0)).collect(),
        "cycle" | "sparse" | "spread" => (0..n).map(|i| (i, (i + 1) % n)).collect(),
        _ => panic!(),
    };
    let mut samples = vec![];
    for i in 0..7 {
        let grants = match shape.as_str() {
            "sparse" => vec![(0, 1)],
            "spread" => vec![(0, 1), (n / 3, 2), (2 * n / 3, 4)],
            _ => vec![(0, 1), (0, 2), (0, 4)],
        };
        let expected: &[u64] = if shape == "sparse" { &[1] } else { &[1, 2, 4] };
        let start = Instant::now();
        let (facts, stats) = match form.as_str() {
            "normalized" => normalized(&edges, grants),
            "packed" => {
                let direct = grants.into_iter().map(|(u, r)| (u, Bits(r))).collect();
                let (known, stats) = propagate(direct, &edges, 3 * n + 1, |v| v.0, false).unwrap();
                let mut decoded = vec![];
                for (u, mask) in known {
                    for r in [1, 2, 4] {
                        if mask.0 & r != 0 {
                            decoded.push((u, r));
                        }
                    }
                }
                (decoded, stats)
            }
            _ => panic!(),
        };
        samples.push(start.elapsed());
        assert!(facts
            .into_iter()
            .eq((0..n).flat_map(|u| expected.iter().map(move |&r| (u, r)))));
        if i == 0 {
            println!(
                "{shape} {form} candidates {} updates {} unchanged {} rounds {}",
                stats.candidates,
                stats.changes.iter().map(Vec::len).sum::<usize>(),
                stats.unchanged,
                stats.changes.len()
            );
        }
    }
    samples.sort();
    println!("median {:?}", samples[3]);
}
