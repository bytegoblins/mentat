//! Finite copy rules over a fixed snapshot. Missing map entries denote bottom.
use crate::engine::Stop;
use serde::Serialize;
use std::collections::{btree_map::Entry, BTreeMap};

trait Join: Copy + Eq {
    fn join(self, rhs: Self) -> Self;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
struct Bits(u64);

impl Join for Bits {
    fn join(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
struct Minimum(i64);

impl Join for Minimum {
    fn join(self, rhs: Self) -> Self {
        Self(self.0.min(rhs.0))
    }
}

// Componentwise join. A missing level-up observation carries no minimum.
impl<T: Join> Join for Option<T> {
    fn join(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Some(a), Some(b)) => Some(a.join(b)),
            _ => self.or(rhs),
        }
    }
}

impl<A: Join, B: Join> Join for (A, B) {
    fn join(self, rhs: Self) -> Self {
        (self.0.join(rhs.0), self.1.join(rhs.1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Range {
    Empty,
    Bounds(i32, i32),
}

impl Range {
    fn new(lo: i32, hi: i32) -> Self {
        if lo > hi {
            Self::Empty
        } else {
            Self::Bounds(lo, hi)
        }
    }
}

impl Join for Range {
    fn join(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::Bounds(a, b), Self::Bounds(c, d)) => Self::new(a.max(c), b.min(d)),
            _ => Self::Empty,
        }
    }
}

pub fn interval(a: i32, b: i32, c: i32, d: i32) -> (Vec<i32>, bool) {
    match Range::new(a, b).join(Range::new(c, d)) {
        Range::Empty => (vec![], false),
        Range::Bounds(l, h) => ((l..=h).collect(), l > 0 || h < 0),
    }
}

fn offer<K: Ord, V: Join>(map: &mut BTreeMap<K, V>, key: K, value: V) -> bool {
    match map.entry(key) {
        Entry::Vacant(e) => {
            e.insert(value);
            true
        }
        Entry::Occupied(mut e) => {
            let old = *e.get();
            let next = old.join(value);
            if next == old {
                return false;
            }
            e.insert(next);
            true
        }
    }
}

#[derive(Default, Serialize, Debug)]
pub struct Stats {
    candidates: usize,
    unchanged: usize,
    changes: Vec<Vec<(usize, u64)>>,
}

// Round-local coalescing prevents two incoming masks from overwriting each other.
// The only recursive transfer is copying the improved value to dependents.
fn propagate<V: Join>(
    direct: Vec<(usize, V)>,
    edges: &[(usize, usize)],
    limit: usize,
    encode: impl Fn(V) -> u64,
    #[cfg(test)] repeat_unchanged: bool,
) -> Result<(BTreeMap<usize, V>, Stats), Stop> {
    let mut children = BTreeMap::<_, Vec<_>>::new();
    for &(child, parent) in edges {
        children.entry(parent).or_default().push(child);
    }
    let mut known = BTreeMap::new();
    let mut stats = Stats::default();
    let mut pending = direct;
    while !pending.is_empty() {
        if stats.changes.len() >= limit {
            return Err(Stop::Exhausted);
        }
        stats.candidates += pending.len();
        let mut batch = BTreeMap::new();
        for (k, v) in pending.drain(..) {
            if !offer(&mut batch, k, v) {
                stats.unchanged += 1;
            }
        }
        let mut changes = vec![];
        for (k, v) in batch {
            let improved = offer(&mut known, k, v);
            if !improved {
                stats.unchanged += 1;
                #[cfg(test)]
                if !repeat_unchanged {
                    continue;
                }
                #[cfg(not(test))]
                continue;
            }
            let current = known[&k];
            if improved {
                changes.push((k, encode(current)));
            }
            if let Some(users) = children.get(&k) {
                pending.extend(users.iter().map(|&u| (u, current)));
            }
        }
        stats.changes.push(changes);
    }
    Ok((known, stats))
}

pub type Grants = Vec<(usize, Option<i64>)>;
pub fn rights(
    n: usize,
    grants: Grants,
    edges: Vec<(usize, usize)>,
) -> Result<serde_json::Value, Stop> {
    if edges.iter().any(|&(a, b)| a >= n || b >= n) {
        return Err(Stop::Invalid);
    }
    let mut direct = vec![];
    for (u, mask) in grants {
        match mask {
            Some(m @ 1..=7) if u < n => direct.push((u, Bits(m as u64))),
            _ => return Err(Stop::Invalid),
        }
    }
    // At most three strict increases per key and a final unchanged round.
    let (known, stats) = propagate(
        direct,
        &edges,
        n.saturating_mul(3).saturating_add(1),
        |v| v.0,
        #[cfg(test)]
        false,
    )?;
    Ok(serde_json::json!({"rights":known,"stats":stats}))
}

pub type Move = (i64, i64, i64, u32, i64);
pub fn routes(rows: Vec<Move>, natural: u32) -> Result<serde_json::Value, Stop> {
    if !(1..=64).contains(&natural) {
        return Err(Stop::Invalid);
    }
    let mut map = BTreeMap::new();
    for (p, m, v, method, level) in rows {
        if !(1..=64).contains(&method) || level < 0 {
            return Err(Stop::Invalid);
        }
        let value = (
            Bits(1 << (method - 1)),
            (method == natural).then_some(Minimum(level)),
        );
        offer(&mut map, (p, m, v), value);
    }
    Ok(serde_json::json!(map.into_iter().collect::<Vec<_>>()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn decode(mask: u64) -> std::collections::BTreeSet<&'static str> {
        [(1, "read"), (2, "write"), (4, "execute")]
            .into_iter()
            .filter_map(|(b, name)| (mask & b != 0).then_some(name))
            .collect()
    }

    #[test]
    fn all_masks() {
        let mut bad_max = 0;
        for x in 0..8 {
            for y in 0..8 {
                let (a, b) = (Bits(x), Bits(y));
                let expected = &decode(x) | &decode(y);
                assert_eq!(decode(a.join(b).0), expected);
                assert_eq!(a.join(b), b.join(a));
                assert_eq!(a.join(a), a);
                bad_max += usize::from(decode(x.max(y)) != expected);
                for z in 0..8 {
                    let c = Bits(z);
                    let result = a.join(b).join(c);
                    assert_eq!(result, a.join(b.join(c)));
                    assert_eq!(result, c.join(b).join(a).join(b));
                    assert_eq!(decode(result.0), &expected | &decode(z));
                }
            }
        }
        assert_eq!(bad_max, 18);
    }

    #[test]
    fn boundary() {
        for mask in [None, Some(0), Some(-1), Some(8), Some(9)] {
            assert_eq!(rights(1, vec![(0, mask)], vec![]), Err(Stop::Invalid));
        }
        assert_eq!(
            rights(1, vec![], vec![]).unwrap()["rights"],
            serde_json::json!({})
        );
    }

    #[test]
    fn cycle_mutant_exhausts() {
        let edges = [(0, 1), (1, 0)];
        for repeat in [false, true] {
            let run = propagate(vec![(0, Bits(1))], &edges, 7, |v| v.0, repeat);
            assert_eq!(matches!(run, Err(Stop::Exhausted)), repeat);
        }
    }

    #[test]
    fn intervals() {
        for a in -2..=2 {
            for b in -2..=2 {
                for c in -2..=2 {
                    for d in -2..=2 {
                        let expected: Vec<_> = (a..=b).filter(|x| (c..=d).contains(x)).collect();
                        let guard = !expected.is_empty() && !expected.contains(&0);
                        assert_eq!(interval(a, b, c, d), (expected, guard));
                    }
                }
            }
        }
        let unknown: Option<Range> = None;
        let evidence = Some(Range::new(-1, 1));
        assert_eq!(unknown.join(evidence), evidence);
        assert_eq!(Some(Range::Empty).join(evidence), Some(Range::Empty));
    }

    #[test]
    fn product_keeps_method_and_level_separate() {
        let rows = vec![
            (1, 2, 3, 1, 12),
            (1, 2, 3, 1, 5),
            (1, 2, 3, 4, 0),
            (1, 2, 4, 4, 0),
        ];
        let expected = serde_json::json!([[[1, 2, 3], [9, 5]], [[1, 2, 4], [8, null]]]);
        assert_eq!(routes(rows.clone(), 1).unwrap(), expected);
        assert_eq!(
            routes(rows.into_iter().rev().cycle().take(8).collect(), 1).unwrap(),
            expected
        );
        for method in [0, 65] {
            assert_eq!(routes(vec![(1, 2, 3, method, 0)], 1), Err(Stop::Invalid));
        }
    }
}

#[cfg(test)]
#[path = "bench.rs"]
mod bench;
