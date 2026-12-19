// Multi-clause and recursive rules (TODO.md M3): recursive ones compile to
// `WITH RECURSIVE`.

use mentat::query::QueryExplanation;
use mentat::{Binding, QueryInputs, QueryResults, Queryable, Store, TypedValue, Variable};

/// A → B → C → D, and a cycle X → Y → X.
fn store() -> Store {
    let mut store = Store::open("").expect("opened");
    store
        .transact(
            r#"[{:db/ident :p/name :db/valueType :db.type/string :db/cardinality :db.cardinality/one
                 :db/unique :db.unique/identity :db/index true}
                {:db/ident :p/age :db/valueType :db.type/long :db/cardinality :db.cardinality/one}
                {:db/ident :p/child :db/valueType :db.type/ref :db/cardinality :db.cardinality/many}]"#,
        )
        .expect("schema");
    store
        .transact(
            r#"[{:db/id "a" :p/name "A" :p/age 80 :p/child "b"}
                {:db/id "b" :p/name "B" :p/age 50 :p/child "c"}
                {:db/id "c" :p/name "C" :p/child "d"}
                {:db/id "d" :p/name "D" :p/age 5}
                {:db/id "x" :p/name "X" :p/child "y"}
                {:db/id "y" :p/name "Y" :p/child "x"}]"#,
        )
        .expect("data");
    store
}

const ANCESTOR: &str = "[[(anc ?a ?d) [?a :p/child ?d]]
                         [(anc ?a ?d) [?a :p/child ?x] (anc ?x ?d)]]";

fn query(rules: &str, rest: &str) -> String {
    format!("[{} :rules {}]", rest, rules)
}

fn strings(row: Vec<Binding>) -> Vec<String> {
    row.into_iter()
        .map(|b| match b.into_scalar() {
            Some(TypedValue::String(s)) => s.to_string(),
            Some(other) => format!("{:?}", other),
            None => panic!("not a scalar"),
        })
        .collect()
}

/// Rows of a rel query as sorted strings.
fn rows(store: &Store, q: &str, inputs: Option<QueryInputs>) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = match store.q_once(q, inputs).expect("query").into() {
        QueryResults::Rel(rel) => rel.into_iter().map(strings).collect(),
        QueryResults::Coll(coll) => coll.into_iter().map(|b| strings(vec![b])).collect(),
        r => panic!("unexpected results {:?}", r),
    };
    out.sort();
    out
}

fn pairs(list: &[(&str, &str)]) -> Vec<Vec<String>> {
    list.iter()
        .map(|(a, b)| vec![a.to_string(), b.to_string()])
        .collect()
}

fn names(list: &[&str]) -> Vec<Vec<String>> {
    list.iter().map(|a| vec![a.to_string()]).collect()
}

fn sql(store: &Store, q: &str) -> String {
    match store.q_explain(q, None).expect("explain") {
        QueryExplanation::ExecutionPlan { query, .. } => query.sql,
        _ => panic!("expected an execution plan"),
    }
}

fn error(store: &Store, q: &str) -> String {
    store.q_once(q, None).expect_err("should fail").to_string()
}

#[test]
fn transitive_closure() {
    let s = store();
    let q = query(
        ANCESTOR,
        ":find ?an ?dn :where (anc ?a ?d) [?a :p/name ?an] [?d :p/name ?dn]",
    );
    assert_eq!(
        rows(&s, &q, None),
        pairs(&[
            ("A", "B"),
            ("A", "C"),
            ("A", "D"),
            ("B", "C"),
            ("B", "D"),
            ("C", "D"),
            // The cycle ends: every pair once.
            ("X", "X"),
            ("X", "Y"),
            ("Y", "X"),
            ("Y", "Y"),
        ])
    );
    assert!(sql(&s, &q).contains("WITH RECURSIVE"));
    // The same query gives the same SQL (statement caches key on it).
    assert_eq!(sql(&s, &q), sql(&s, &q));
}

#[test]
fn bound_arguments_filter_the_closure() {
    let s = store();
    // A bound name, joined outside the rule.
    let q = query(
        ANCESTOR,
        ":find [?dn ...] :in ?root :where [?r :p/name ?root] (anc ?r ?d) [?d :p/name ?dn]",
    );
    let root = |name: &str| {
        Some(QueryInputs::with_value_sequence(vec![(
            Variable::from_valid_name("?root"),
            TypedValue::typed_string(name),
        )]))
    };
    assert_eq!(rows(&s, &q, root("B")), names(&["C", "D"]));
    assert_eq!(rows(&s, &q, root("D")), names(&[]));

    // A bound entity passed straight to the rule.
    let b = match s
        .q_once("[:find ?e . :where [?e :p/name \"B\"]]", None)
        .expect("query")
        .into_scalar()
        .expect("scalar")
    {
        Some(Binding::Scalar(v)) => v,
        r => panic!("{:?}", r),
    };
    let q = query(
        ANCESTOR,
        ":find [?an ...] :in ?d :where (anc ?a ?d) [?a :p/name ?an]",
    );
    let inputs = QueryInputs::with_value_sequence(vec![(Variable::from_valid_name("?d"), b)]);
    // Ancestors of B: only A. The closure is computed in full, then filtered.
    assert_eq!(rows(&s, &q, Some(inputs)), names(&["A"]));
}

#[test]
fn multi_clause_rule_without_recursion() {
    let s = store();
    let rules = "[[(kin ?a ?b) [?a :p/child ?b]] [(kin ?a ?b) [?b :p/child ?a]]]";
    let q = query(
        rules,
        ":find [?bn ...] :where [?a :p/name \"B\"] (kin ?a ?b) [?b :p/name ?bn]",
    );
    assert_eq!(rows(&s, &q, None), names(&["A", "C"]));
    assert!(!sql(&s, &q).contains("RECURSIVE"));
}

#[test]
fn recursive_rule_calling_other_rules() {
    let s = store();
    let rules = "[[(parent ?a ?b) [?a :p/child ?b]]
                  [(anc ?a ?d) (parent ?a ?d)]
                  [(anc ?a ?d) (parent ?a ?x) (anc ?x ?d)]]";
    let q = query(
        rules,
        ":find [?dn ...] :where [?a :p/name \"A\"] (anc ?a ?d) [?d :p/name ?dn]",
    );
    assert_eq!(rows(&s, &q, None), names(&["B", "C", "D"]));

    // `missing?` inside a rule body is desugared too: descendants without an age.
    let rules = "[[(anc ?a ?d) [?a :p/child ?d] [(missing? $ ?d :p/age)]]
                  [(anc ?a ?d) [?a :p/child ?x] (anc ?x ?d)]]";
    let q = query(
        rules,
        ":find [?dn ...] :where [?a :p/name \"B\"] (anc ?a ?d) [?d :p/name ?dn]",
    );
    assert_eq!(rows(&s, &q, None), names(&["C"]));
}

#[test]
fn recursive_rule_inside_or_and_not() {
    let s = store();
    // Nobody is their ancestor: the roots of the chain (the cycle has some).
    let q = query(
        ANCESTOR,
        ":find [?n ...] :where [?p :p/name ?n] (not-join [?p] (anc ?x ?p))",
    );
    assert_eq!(rows(&s, &q, None), names(&["A"]));

    let q = query(
        ANCESTOR,
        ":find [?dn ...] :where [?a :p/name \"C\"]
                (or-join [?a ?d] (anc ?a ?d) (anc ?d ?a))
                [?d :p/name ?dn]",
    );
    assert_eq!(rows(&s, &q, None), names(&["A", "B", "D"]));
}

#[test]
fn rule_invoked_twice() {
    let s = store();
    let q = query(
        ANCESTOR,
        ":find ?bn ?cn :where [?a :p/name \"A\"] (anc ?a ?b) (anc ?b ?c)
                [?b :p/name ?bn] [?c :p/name ?cn]",
    );
    assert_eq!(
        rows(&s, &q, None),
        pairs(&[("B", "C"), ("B", "D"), ("C", "D")])
    );
}

#[test]
fn columns_of_several_types() {
    let s = store();
    // ?v is a string or a long: the CTE carries a type tag column.
    let rules = "[[(about ?e ?v) [?e :p/name ?v]]
                  [(about ?e ?v) [?e :p/age ?v]]
                  [(about ?e ?v) [?e :p/child ?x] (about ?x ?v)]]";
    let q = query(
        rules,
        ":find [?v ...] :where [?e :p/name \"B\"] (about ?e ?v)",
    );
    let got: Vec<TypedValue> = match s.q_once(&q, None).expect("query").into() {
        QueryResults::Coll(c) => c.into_iter().filter_map(|b| b.into_scalar()).collect(),
        r => panic!("{:?}", r),
    };
    let mut got: Vec<String> = got.iter().map(|v| format!("{:?}", v)).collect();
    got.sort();
    assert_eq!(
        got,
        [
            "Long(5)",
            "Long(50)",
            "String(\"B\")",
            "String(\"C\")",
            "String(\"D\")"
        ]
    );
}

#[test]
fn recursive_rule_as_of() {
    let mut s = store();
    let before = s
        .transact(r#"[{:db/id [:p/name "D"] :p/child "e"} {:db/id "e" :p/name "E"}]"#)
        .expect("tx")
        .tx_id
        - 1;
    let q = query(
        ANCESTOR,
        ":find [?dn ...] :where [?a :p/name \"C\"] (anc ?a ?d) [?d :p/name ?dn]",
    );
    assert_eq!(rows(&s, &q, None), names(&["D", "E"]));
    let as_of: Vec<String> = match s.q_once_as_of(&q, None, before).expect("query").into() {
        QueryResults::Coll(c) => c.into_iter().flat_map(|b| strings(vec![b])).collect(),
        r => panic!("{:?}", r),
    };
    assert_eq!(as_of, ["D"]);
}

#[test]
fn rule_without_a_base_clause_is_empty() {
    let s = store();
    let q = query(
        "[[(loop ?a ?b) [?a :p/child ?x] (loop ?x ?b)]]",
        ":find ?a ?b :where (loop ?a ?b)",
    );
    assert!(rows(&s, &q, None).is_empty());
}

#[test]
fn unsupported_shapes_are_errors() {
    let s = store();
    let cases = [
        (
            "[[(even ?a ?b) [?a :p/child ?b]] [(even ?a ?b) [?a :p/child ?x] (odd ?x ?b)]
              [(odd ?a ?b) [?a :p/child ?x] (even ?x ?b)]]",
            ":find ?a ?b :where (even ?a ?b)",
            "mutually recursive",
        ),
        (
            "[[(anc ?a ?d) [?a :p/child ?d]] [(anc ?a ?d) (anc ?a ?x) (anc ?x ?d)]]",
            ":find ?a ?b :where (anc ?a ?b)",
            "more than once",
        ),
        (
            "[[(anc ?a ?d) [?a :p/child ?d]]
              [(anc ?a ?d) [?a :p/child ?x] (or-join [?x ?d] (anc ?x ?d))]]",
            ":find ?a ?b :where (anc ?a ?b)",
            "inside `or` or `not`",
        ),
        (
            "[[(anc ?a ?d) [?a :p/child ?d]] [(anc ?a ?d) [?a :p/child ?x] (anc ?x ?d) (via ?x)]
              [(via ?x) (anc ?x ?w)]]",
            ":find ?a ?b :where (anc ?a ?b)",
            "mutual recursion",
        ),
        (ANCESTOR, ":find ?b :where (anc 1 ?b)", "bind a constant"),
        (
            "[[(anc ?a ?d) [?a :p/child ?x]] [(anc ?a ?d) [?a :p/child ?x] (anc ?x ?d)]]",
            ":find ?a ?b :where (anc ?a ?b)",
            "head variable",
        ),
    ];
    for (rules, rest, expected) in cases {
        let message = error(&s, &query(rules, rest));
        assert!(
            message.contains(expected),
            "{rest}: expected {expected:?} in {message:?}"
        );
    }
}

#[test]
fn negation_in_a_step_arm() {
    let s = store();
    // The `not` reads ?d, which only the self-call binds: a NOT EXISTS
    // correlated with the recursive table.
    let rules = "[[(anc ?a ?d) [?a :p/child ?d]]
                  [(anc ?a ?d) [?a :p/child ?x] (anc ?x ?d) (not [?d :p/age 5])]]";
    let q = query(
        rules,
        ":find [?dn ...] :where [?a :p/name \"A\"] (anc ?a ?d) [?d :p/name ?dn]",
    );
    // B (direct), C (no age); D has age 5 and is reached only through steps.
    assert_eq!(rows(&s, &q, None), names(&["B", "C"]));
}

#[test]
fn odd_rule_names_and_aggregates() {
    let s = store();
    let rules = "[[(reach-from? ?a ?d) [?a :p/child ?d]]
                  [(reach-from? ?a ?d) [?a :p/child ?x] (reach-from? ?x ?d)]]";
    let q = query(
        rules,
        ":find ?an (count ?d) :where (reach-from? ?a ?d) [?a :p/name ?an] :order ?an :limit 2",
    );
    let got: Vec<Vec<TypedValue>> = match s.q_once(&q, None).expect("query").into() {
        QueryResults::Rel(rel) => rel
            .into_iter()
            .map(|r| r.into_iter().filter_map(|b| b.into_scalar()).collect())
            .collect(),
        r => panic!("{:?}", r),
    };
    assert_eq!(
        got,
        vec![
            vec![TypedValue::typed_string("A"), TypedValue::Long(3)],
            vec![TypedValue::typed_string("B"), TypedValue::Long(2)],
        ]
    );
}
