// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Emitting Turso VDBE bytecode directly (TODO.md §3.8a, spike stage).
//!
//! `turso_core`'s `vdbe` module is public only with its `bench` feature,
//! which changes nothing but visibility. The opcode set is not a stable
//! API: `turso_core` is pinned exactly, and every bump must pass the
//! differential tests that compare this path with the SQL path.
//!
//! [`ChainPlan`] is a placeholder for the planner IR: a chain of `datoms`
//! lookups through `idx_datoms_aevt`, each optionally joined on the entity
//! of an earlier step. It is enough to prove the mechanics (cursors, seeks,
//! labels, the transaction prologue, running the program) and is what the
//! spike tests compare against SQL.

use std::sync::Arc;

use sql_traits::conn::SqlError;
use turso_core::vdbe::builder::{CursorType, ProgramBuilder, ProgramBuilderOpts, QueryMode};
use turso_core::vdbe::insn::{HashDistinctData, Insn};
use turso_core::vdbe::Program;
use turso_core::{CollationSeq, Connection, Statement};

use crate::conn::err;

/// The `datoms` index every lookup goes through.
const AEVT: &str = "idx_datoms_aevt";

/// A column of `idx_datoms_aevt` (a, e, value_type_tag, v).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatomCol {
    E = 1,
    Tag = 2,
    V = 3,
}

/// One `[?e attr ?v]` clause with a constant attribute.
#[derive(Clone, Debug)]
pub struct Lookup {
    pub attr: i64,
    /// Join this step's entity to the entity of an earlier step.
    pub same_entity_as: Option<usize>,
}

/// Nested-loop join over a chain of lookups, projecting `(step, column)`.
#[derive(Clone, Debug)]
pub struct ChainPlan {
    pub steps: Vec<Lookup>,
    pub output: Vec<(usize, DatomCol)>,
    pub distinct: bool,
}

impl ChainPlan {
    fn check(&self) -> Result<(), SqlError> {
        if self.steps.is_empty() || self.output.is_empty() {
            return Err(SqlError::new("a chain plan needs steps and output"));
        }
        for (i, s) in self.steps.iter().enumerate() {
            if s.same_entity_as.is_some_and(|j| j >= i) {
                return Err(SqlError::new(format!(
                    "step {i} joins on a step that is not earlier"
                )));
            }
        }
        if self.output.iter().any(|&(s, _)| s >= self.steps.len()) {
            return Err(SqlError::new("output names a step that does not exist"));
        }
        Ok(())
    }

    /// Compile to a Turso program against the connection's current schema.
    ///
    /// `equivalent_sql` must return the same rows: it is the program's SQL
    /// text as far as Turso knows. The program embeds the schema cookie; if
    /// the schema changes before it runs, Turso re-prepares the statement by
    /// parsing `equivalent_sql`, so a stale program falls back to the SQL
    /// path instead of failing. Callers still recompile on a schema change
    /// to stay on the bytecode path.
    pub fn compile(
        &self,
        conn: &Arc<Connection>,
        equivalent_sql: &str,
    ) -> Result<Program, SqlError> {
        self.check()?;
        let n = self.steps.len();
        let opts = ProgramBuilderOpts::new(n, 16 + 8 * n, 2 + 2 * n);
        let mut b = ProgramBuilder::new(QueryMode::Normal, None, opts);
        conn.with_schema(turso_core::MAIN_DB_ID, |schema| {
            let index = schema
                .get_index(turso_core::namespace::NamespaceId::ROOT, "datoms", AEVT)
                .cloned()
                .ok_or_else(|| SqlError::new(format!("no index {AEVT}")))?;

            b.prologue();
            b.begin_read_operation()
                .map_err(|e| SqlError::new(format!("{e}")))?;

            let distinct = self.distinct.then(|| b.alloc_hash_table_id());
            if let Some(id) = distinct {
                b.emit_insn(Insn::HashClear { hash_table_id: id });
            }
            let cursors: Vec<usize> = (0..n)
                .map(|_| b.alloc_cursor_id(CursorType::BTreeIndex(index.clone())))
                .collect();
            for &c in &cursors {
                b.emit_insn(Insn::OpenRead {
                    cursor_id: c,
                    root_page: index.root_page,
                    db: turso_core::MAIN_DB_ID,
                });
            }

            // Open the loops, outermost first.
            let mut tops = Vec::with_capacity(n);
            let mut ends = Vec::with_capacity(n);
            for (i, step) in self.steps.iter().enumerate() {
                let keys = 1 + usize::from(step.same_entity_as.is_some());
                let key = b.alloc_registers(keys);
                b.emit_insn(Insn::Integer {
                    value: step.attr,
                    dest: key,
                });
                if let Some(j) = step.same_entity_as {
                    b.emit_insn(Insn::Column {
                        cursor_id: cursors[j],
                        column: DatomCol::E as usize,
                        dest: key + 1,
                        default: None,
                    });
                }
                let (top, end) = (b.allocate_label(), b.allocate_label());
                b.emit_insn(Insn::SeekGE {
                    is_index: true,
                    cursor_id: cursors[i],
                    start_reg: key,
                    num_regs: keys,
                    target_pc: end,
                    eq_only: false,
                    null_matching_mask: Default::default(),
                });
                b.preassign_label_to_next_insn(top);
                b.emit_insn(Insn::IdxGT {
                    cursor_id: cursors[i],
                    start_reg: key,
                    num_regs: keys,
                    target_pc: end,
                });
                tops.push(top);
                ends.push(end);
            }

            // The innermost body: read the outputs, dedupe, emit the row.
            let out = b.alloc_registers(self.output.len());
            for (k, &(s, col)) in self.output.iter().enumerate() {
                b.emit_insn(Insn::Column {
                    cursor_id: cursors[s],
                    column: col as usize,
                    dest: out + k,
                    default: None,
                });
            }
            let next_row = b.allocate_label();
            if let Some(id) = distinct {
                b.emit_insn(Insn::HashDistinct {
                    data: Box::new(HashDistinctData {
                        hash_table_id: id,
                        key_start_reg: out,
                        num_keys: self.output.len(),
                        collations: vec![CollationSeq::BINARY; self.output.len()],
                        target_pc: next_row,
                    }),
                });
            }
            b.emit_result_row(out, self.output.len());

            // Close the loops, innermost first. A finished inner loop falls
            // through to the next row of the loop around it.
            b.preassign_label_to_next_insn(next_row);
            for i in (0..n).rev() {
                b.emit_insn(Insn::Next {
                    cursor_id: cursors[i],
                    pc_if_next: tops[i],
                    fullscan: false,
                    is_index: true,
                });
                b.preassign_label_to_next_insn(ends[i]);
            }
            b.epilogue(schema);
            Ok::<_, SqlError>(())
        })?;
        b.build(conn, false, equivalent_sql).map_err(err)
    }
}

/// A runnable statement for a program built by this module.
pub(crate) fn statement(conn: &Arc<Connection>, program: Program) -> Result<Statement, SqlError> {
    Statement::new(
        program,
        conn.clone(),
        conn.get_pager(),
        QueryMode::Normal,
        0,
    )
    .map_err(err)
}
