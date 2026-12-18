// Recursive rules, compiled to a recursive table: `WITH RECURSIVE` in SQL.
//
// For
//
//     [[(ancestor ?a ?d) [?a :person/child ?d]]
//      [(ancestor ?a ?d) [?a :person/child ?x] (ancestor ?x ?d)]]
//
// an invocation `(ancestor ?p ?q)` becomes a computed table with one column
// per head position:
//
//     (WITH RECURSIVE __rec0(?ancestor__0, ?ancestor__1) AS (
//        SELECT d.e, d.v FROM datoms d WHERE d.a = :person/child          -- base arm
//        UNION
//        SELECT d.e, r.?ancestor__1 FROM datoms d, __rec0 r WHERE ...     -- step arm
//      ) SELECT * FROM __rec0) AS c00
//
// and `?p`, `?q` bind to its columns. Each clause is algebrized in its own
// closed CC: the invocation's bindings (`:in ?root`, joins) apply only to the
// finished closure, outside the CTE. Pushing them inside is magic sets: later.
//
// Limits, each a clear error: no mutual recursion, at most one self call per
// clause and only at its top level (SQLite allows the recursive table once per
// SELECT, and never inside a subquery), variable arguments only, and no column
// that can hold both longs and doubles.

use std::collections::BTreeSet;

use core_traits::{ValueType, ValueTypeSet};

use edn::query::{FnArg, PlainSymbol, RuleInvocation, Variable, WhereClause};

use query_algebrizer_traits::errors::{AlgebrizerError, Result};

use crate::clauses::{ConjoiningClauses, PushComputed};
use crate::types::{
    ComputedTable, EmptyBecause, QualifiedAlias, RecursiveArm, SourceAlias, VariableColumn,
};
use crate::Known;

/// Type sets only grow and there are few types, so this is never reached in
/// practice; it bounds the loop.
const MAX_TYPE_ROUNDS: usize = 16;

/// A clause of the rule, split for the CTE.
#[derive(Clone)]
struct Clause {
    head: Vec<Variable>,
    /// The clause's one call to the rule itself, if it is a step arm.
    self_call: Option<RuleInvocation>,
    body: Vec<WhereClause>,
}

/// What a step arm needs to read the rule's own table.
struct SelfTable<'a> {
    name: &'a str,
    columns: &'a [Variable],
    types: &'a [ValueTypeSet],
}

impl ConjoiningClauses {
    pub(crate) fn apply_recursive_rule(&mut self, known: Known, inv: RuleInvocation) -> Result<()> {
        let name = inv.name.clone();
        let unsupported = |why| AlgebrizerError::RecursiveRuleNotSupported(name.clone(), why);
        if self.rule_stack.contains(&name) {
            return Err(unsupported("mutual recursion between rules"));
        }
        let rule = self
            .rules
            .iter()
            .find(|r| r.name == name)
            .cloned()
            .ok_or_else(|| AlgebrizerError::UnknownRule(name.clone()))?;
        let args = variable_args(&inv)?;

        let mut base = vec![];
        let mut step = vec![];
        for clause in rule.clauses {
            let head = clause
                .head
                .args
                .iter()
                .map(|a| match a {
                    FnArg::Variable(v) => Ok(v.clone()),
                    _ => Err(unsupported("rule head arguments must be variables")),
                })
                .collect::<Result<Vec<_>>>()?;
            if head.len() != args.len() {
                return Err(AlgebrizerError::RuleArgumentMismatch(
                    name.clone(),
                    args.len(),
                    head.len(),
                ));
            }
            let (calls, body): (Vec<_>, Vec<_>) = clause
                .body
                .into_iter()
                .partition(|c| matches!(c, WhereClause::RuleExpr(i) if i.name == name));
            if body.iter().any(|c| crate::clause_references_rule(c, &name)) {
                return Err(unsupported(
                    "it calls itself inside `or` or `not`; call it at the top level of a clause",
                ));
            }
            let mut calls = calls.into_iter().map(|c| match c {
                WhereClause::RuleExpr(i) => i,
                _ => unreachable!("partitioned on RuleExpr"),
            });
            let self_call = calls.next();
            if calls.next().is_some() {
                return Err(unsupported(
                    "a clause calls it more than once (only linear recursion is supported)",
                ));
            }
            let clause = Clause {
                head,
                self_call,
                body,
            };
            if clause.self_call.is_some() {
                step.push(clause);
            } else {
                base.push(clause);
            }
        }

        let table_name = format!("__rec{}", self.alias_counter.next());
        let columns: Vec<Variable> = (0..args.len())
            .map(|i| Variable::from_valid_name(&format!("?{}__{}", name, i)))
            .collect();
        let mut stack = self.rule_stack.clone();
        stack.push(name.clone());

        let mut arms = vec![];
        for clause in base {
            arms.extend(self.rule_arm(known, &stack, &name, clause, None)?);
        }
        if arms.is_empty() {
            // No first row, so no rows at all.
            self.mark_known_empty(EmptyBecause::RuleHasNoBase(name.clone()));
            return Ok(());
        }

        // The step arms read the table with the types found so far; repeat
        // until reading it with those types adds no new ones.
        let mut types = column_types(&arms, args.len());
        let mut steps;
        let mut round = 0;
        loop {
            steps = vec![];
            for clause in &step {
                let clause = clause.clone();
                let own = SelfTable {
                    name: &table_name,
                    columns: &columns,
                    types: &types,
                };
                steps.extend(self.rule_arm(known, &stack, &name, clause, Some(own))?);
            }
            let wider: Vec<ValueTypeSet> = types
                .iter()
                .zip(column_types(&steps, args.len()))
                .map(|(t, s)| t.union(s))
                .collect();
            if wider == types {
                break;
            }
            types = wider;
            round += 1;
            if round == MAX_TYPE_ROUNDS {
                return Err(unsupported("its column types do not settle"));
            }
        }
        if types
            .iter()
            .any(|t| t.contains(ValueType::Long) && t.contains(ValueType::Double))
        {
            return Err(unsupported("a column can hold both longs and doubles"));
        }
        arms.extend(steps);

        let type_extraction: BTreeSet<Variable> = columns
            .iter()
            .zip(&types)
            .filter(|(_, t)| !t.is_unit())
            .map(|(c, _)| c.clone())
            .collect();
        let table = self
            .computed_tables
            .push_computed(ComputedTable::Recursive {
                name: table_name,
                columns: columns.clone(),
                type_extraction,
                arms,
            });
        let alias = self.next_alias_for_table(table);
        self.bind_to_table(known, &alias, &args, &columns, &types);
        self.from.push(SourceAlias(table, alias));
        Ok(())
    }

    /// Bind `vars` to the recursive table's `columns`, with its column types.
    fn bind_to_table(
        &mut self,
        known: Known,
        alias: &str,
        vars: &[Variable],
        columns: &[Variable],
        types: &[ValueTypeSet],
    ) {
        for ((var, column), t) in vars.iter().zip(columns).zip(types) {
            self.bind_column_to_var(
                known.schema,
                alias.to_string(),
                VariableColumn::Variable(column.clone()),
                var.clone(),
            );
            if !t.is_unit() {
                self.extracted_types.entry(var.clone()).or_insert_with(|| {
                    QualifiedAlias::new(
                        alias.to_string(),
                        VariableColumn::VariableTypeTag(column.clone()),
                    )
                });
            }
            self.narrow_types_for_var(var.clone(), *t);
        }
    }

    /// Algebrize one clause as a closed CC. `None` if it can't match.
    fn rule_arm(
        &self,
        known: Known,
        stack: &[PlainSymbol],
        name: &PlainSymbol,
        clause: Clause,
        own: Option<SelfTable>,
    ) -> Result<Option<RecursiveArm>> {
        // Not a template of `self`: nothing from the invocation's scope gets in.
        let mut cc = ConjoiningClauses {
            alias_counter: self.alias_counter.clone(),
            temporal: self.temporal,
            rules: self.rules.clone(),
            rule_stack: stack.to_vec(),
            ..Default::default()
        };
        if let (Some(call), Some(own)) = (&clause.self_call, own) {
            let vars = variable_args(call)?;
            let table = cc
                .computed_tables
                .push_computed(ComputedTable::RecursiveRef {
                    name: own.name.to_string(),
                });
            let alias = cc.next_alias_for_table(table);
            cc.bind_to_table(known, &alias, &vars, own.columns, own.types);
            cc.from.push(SourceAlias(table, alias));
        }
        // The pre-passes the top-level clauses had.
        let body = crate::expand_rules(clause.body, &self.rules)?;
        let body = crate::where_fn_desugar::desugar(body, known, &BTreeSet::new())?;
        cc.apply_clauses(known, body)?;
        if cc.is_known_empty() {
            return Ok(None);
        }
        for var in &clause.head {
            if !cc.column_bindings.contains_key(var) && cc.bound_value(var).is_none() {
                return Err(AlgebrizerError::RuleHeadVariableUnbound(
                    name.clone(),
                    var.name(),
                ));
            }
        }
        cc.expand_column_bindings();
        cc.prune_extracted_types();
        cc.process_required_types()?;
        Ok(Some(RecursiveArm {
            cc,
            head: clause.head,
        }))
    }
}

/// The types each arm can put in each column.
fn column_types(arms: &[RecursiveArm], n: usize) -> Vec<ValueTypeSet> {
    (0..n)
        .map(|i| {
            arms.iter().fold(ValueTypeSet::none(), |t, arm| {
                let var = &arm.head[i];
                let types = match arm.cc.bound_value(var) {
                    Some(v) => ValueTypeSet::of_one(v.value_type()),
                    None => arm.cc.known_type_set(var),
                };
                t.union(types)
            })
        })
        .collect()
}

fn variable_args(inv: &RuleInvocation) -> Result<Vec<Variable>> {
    inv.args
        .iter()
        .map(|a| match a {
            FnArg::Variable(v) => Ok(v.clone()),
            _ => Err(AlgebrizerError::RecursiveRuleNotSupported(
                inv.name.clone(),
                "arguments must be variables; bind a constant with `:in`",
            )),
        })
        .collect()
}
