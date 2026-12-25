use super::*;
use Event::*;

fn engine(n: usize) -> Engine {
    Engine::new(vec!["T".into(); n], None, None).unwrap()
}

fn chain() -> Vec<Event> {
    vec![
        App("f".into(), vec![0], 2),
        App("f".into(), vec![1], 3),
        App("g".into(), vec![2], 4),
        App("g".into(), vec![3], 5),
    ]
}

#[test]
fn lost_grandparent_is_observable() {
    for faulty in [false, true] {
        let mut e = engine(6);
        e.batch(chain(), 4, || false).unwrap();
        if faulty {
            // Test-only mutation. Neither output of f can notify g.
            e.data[2].parents.clear();
            e.data[3].parents.clear();
        }
        let s = e.batch(vec![Link(0, 1)], 10, || false).unwrap();
        assert_eq!(s.roots[2], s.roots[3]);
        assert_eq!(s.roots[4] == s.roots[5], !faulty);
        assert_eq!(s.counts.revisited, if faulty { 1 } else { 2 });
    }
}

#[test]
fn stale_join_is_observable() {
    for faulty in [false, true] {
        let mut e = engine(4);
        e.batch(vec![P(0), Q(3), Link(0, 1), Link(2, 3)], 4, || false)
            .unwrap();
        e.insert(Link(1, 2)).unwrap();
        if faulty {
            e.queue.clear();
        }
        let s = e.batch(vec![], 1, || false).unwrap();
        assert_eq!(s.hits.len(), if faulty { 0 } else { 4 });
    }
}

#[test]
fn strict_values_report_source_ids() {
    for events in [
        vec![Strict(0, 7), Strict(1, 8), Link(0, 1)],
        vec![Strict(0, 7), Link(0, 1), Strict(1, 8)],
    ] {
        let mut e = engine(2);
        let Err(Stop::Conflict(a, b)) = e.batch(events, 10, || false) else {
            panic!()
        };
        assert!(matches!(e.events[a], Strict(0, 7)));
        assert!(matches!(e.events[b], Strict(1, 8)));
    }
    engine(2)
        .batch(vec![Strict(0, 7), Strict(1, 7), Link(1, 0)], 3, || false)
        .unwrap();
    let mut events = chain();
    events.extend([Strict(4, 7), Strict(5, 8), Link(0, 1)]);
    assert!(matches!(
        engine(6).batch(events, 20, || false),
        Err(Stop::Conflict(4, 5) | Stop::Conflict(5, 4))
    ));
}

#[test]
fn completion_requires_draining_every_task() {
    let mut events = chain();
    events.push(Link(0, 1));
    for limit in 0..9 {
        assert!(matches!(
            engine(6).batch(events.clone(), limit, || false),
            Err(Stop::Exhausted)
        ));
        let mut ticks = 0;
        assert!(matches!(
            engine(6).batch(events.clone(), 10, || {
                ticks += 1;
                ticks > limit
            }),
            Err(Stop::Cancelled)
        ));
    }
    engine(6).batch(events, 9, || false).unwrap();
}

#[test]
fn reject_invalid_types() {
    for events in [
        vec![Link(0, 1)],
        vec![P(0), Q(1)],
        vec![P(2)],
        vec![App("f".into(), vec![0], 1), App("f".into(), vec![1], 1)],
    ] {
        let mut e = Engine::new(vec!["A".into(), "B".into()], None, None).unwrap();
        assert!(matches!(e.batch(events, 5, || false), Err(Stop::Invalid)));
    }
}

#[test]
fn improvements_trigger_join_then_rebuild() {
    let mut e = Engine::new(vec!["T".into(); 6], Some(1), Some(5)).unwrap();
    let mut events = chain();
    events.extend([Q(0), Min(0, 8)]);
    let before = e.batch(events, 6, || false).unwrap();
    assert!(before.hits.is_empty());
    let after = e.batch(vec![Min(0, 4)], 6, || false).unwrap();
    assert_eq!(after.roots[4], after.roots[5]);
    let idle = e
        .batch(vec![Min(1, 4), Min(1, 7), Q(0)], 3, || false)
        .unwrap();
    assert_eq!(idle.counts.improvements, 2);
    assert_eq!(idle.counts.matches, 1);
    assert_eq!(idle.counts.revisited, 2);
    assert_eq!(idle.minima[1], Some(4));
}

#[test]
fn shared_binary_parent_is_coalesced_across_multiple_changes() {
    let mut e = engine(6);
    let facts = vec![
        App("pair".into(), vec![0, 2], 4),
        App("pair".into(), vec![1, 3], 5),
    ];
    e.batch(facts, 2, || false).unwrap();
    let s = e.batch(vec![Link(0, 1), Link(2, 3)], 4, || false).unwrap();
    assert_eq!(s.counts.revisited, 1);
    assert_eq!(s.roots[4], s.roots[5]);
}
