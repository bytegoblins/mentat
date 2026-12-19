// `:offset` end to end (TODO.md H2): results are a set, ordered, then paged.

use mentat::{QueryInputs, QueryResults, Queryable, Store, TypedValue, Variable};

/// Five people; two share the age 28, so the distinct ages are 14 22 28 42.
fn store() -> Store {
    let mut store = Store::open("").expect("opened");
    store
        .transact(
            r#"[{:db/ident :p/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one}
                {:db/ident :p/age :db/valueType :db.type/long :db/cardinality :db.cardinality/one}]"#,
        )
        .expect("schema");
    store
        .transact(
            r#"[{:p/name "Alice" :p/age 14} {:p/name "Bob" :p/age 22}
                {:p/name "Carol" :p/age 28} {:p/name "Dan" :p/age 28}
                {:p/name "Eve" :p/age 42}]"#,
        )
        .expect("data");
    store
}

fn longs(store: &Store, query: &str, inputs: Option<QueryInputs>) -> Vec<i64> {
    match store.q_once(query, inputs).expect("query").into() {
        QueryResults::Coll(vals) => vals
            .into_iter()
            .map(|b| match b.into_scalar() {
                Some(TypedValue::Long(n)) => n,
                other => panic!("expected a long, got {:?}", other),
            })
            .collect(),
        r => panic!("expected coll, got {:?}", r),
    }
}

fn skip(n: i64) -> Option<QueryInputs> {
    Some(QueryInputs::with_value_sequence(vec![(
        Variable::from_valid_name("?skip"),
        TypedValue::Long(n),
    )]))
}

#[test]
fn offset_pages_distinct_ordered_results() {
    let s = store();
    let ages = |q: &str| longs(&s, q, None);

    assert_eq!(
        ages("[:find [?a ...] :order ?a :where [_ :p/age ?a]]"),
        [14, 22, 28, 42]
    );
    assert_eq!(
        ages("[:find [?a ...] :order ?a :offset 1 :where [_ :p/age ?a]]"),
        [22, 28, 42]
    );
    assert_eq!(
        ages("[:find [?a ...] :order ?a :limit 2 :offset 1 :where [_ :p/age ?a]]"),
        [22, 28]
    );
    assert_eq!(
        ages("[:find [?a ...] :order ?a :offset 0 :where [_ :p/age ?a]]"),
        [14, 22, 28, 42]
    );
    assert!(ages("[:find [?a ...] :order ?a :offset 9 :where [_ :p/age ?a]]").is_empty());

    // Skipping counts distinct values: without DISTINCT, the duplicate 28
    // would make the fourth row 28, not 42.
    assert_eq!(
        ages("[:find [?a ...] :order ?a :limit 1 :offset 3 :where [_ :p/age ?a]]"),
        [42]
    );
}

#[test]
fn offset_on_scalar_and_aggregate_finds() {
    let s = store();

    let r = s
        .q_once(
            "[:find ?a . :order ?a :offset 3 :where [_ :p/age ?a]]",
            None,
        )
        .expect("query");
    assert_eq!(
        r.into_scalar().expect("scalar"),
        Some(TypedValue::Long(42).into())
    );

    let r = s
        .q_once(
            "[:find ?a . :order ?a :offset 4 :where [_ :p/age ?a]]",
            None,
        )
        .expect("query");
    assert_eq!(r.into_scalar().expect("scalar"), None);

    // Pages over the grouped rows: (14 1) (22 1) (28 2) (42 1).
    match s
        .q_once(
            "[:find ?a (count ?p) :order ?a :offset 2 :where [?p :p/age ?a]]",
            None,
        )
        .expect("query")
        .into()
    {
        QueryResults::Rel(rows) => assert_eq!(
            rows,
            vec![
                vec![TypedValue::Long(28), TypedValue::Long(2)],
                vec![TypedValue::Long(42), TypedValue::Long(1)],
            ]
            .into()
        ),
        r => panic!("expected rel, got {:?}", r),
    }
}

#[test]
fn offset_on_nullable_aggregates() {
    let s = store();
    // `max` over no rows is nil: these go through the `IS NOT NULL` wrapper,
    // where the order must stay with the offset in the inner query.
    match s
        .q_once(
            "[:find ?n (max ?a) :order ?n :offset 3 :where [?p :p/name ?n] [?p :p/age ?a]]",
            None,
        )
        .expect("query")
        .into()
    {
        QueryResults::Rel(rows) => assert_eq!(
            rows,
            vec![
                vec![TypedValue::from("Dan"), TypedValue::Long(28)],
                vec![TypedValue::from("Eve"), TypedValue::Long(42)],
            ]
            .into()
        ),
        r => panic!("expected rel, got {:?}", r),
    }

    // One aggregate row; an offset of 1 skips it.
    let r = s
        .q_once("[:find (max ?a) . :offset 1 :where [_ :p/age ?a]]", None)
        .expect("query");
    assert_eq!(r.into_scalar().expect("scalar"), None);
}

#[test]
fn offset_from_input() {
    let s = store();
    let q = "[:find [?a ...] :in ?skip :order ?a :offset ?skip :where [_ :p/age ?a]]";
    assert_eq!(longs(&s, q, skip(2)), [28, 42]);
    assert_eq!(longs(&s, q, skip(0)), [14, 22, 28, 42]);
    assert!(s.q_once(q, skip(-1)).is_err(), "negative offset");
}

#[test]
fn offset_on_a_fully_bound_query() {
    let s = store();
    // `ground` binds ?x without touching the store: answered without SQL.
    let q = |offset: u32| {
        let q = format!("[:find [?x ...] :offset {} :where [(ground 7) ?x]]", offset);
        longs(&s, &q, None)
    };
    assert_eq!(q(0), [7]);
    assert!(q(1).is_empty());
}
