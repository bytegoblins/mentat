// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! A small Datalog over typed SQL tables. Each declared relation is one table;
//! rules and queries compile to SQL, and recursion to a loop of statements.
//!
//! ```prolog
//! .rel parent(parent: text, child: text)
//!
//! parent(ann, bob).
//! parent(bob, cat).
//!
//! grandparent(A, C) :- parent(A, B), parent(B, C).
//!
//! ?- grandparent(ann, X).
//! ```
//!
//! - Names that start with a capital are variables; `_` means "any value".
//!   Lower-case words are text, the same as `"ann"`.
//! - Columns go by position, or by name to use only some of them:
//!   `parent(child: X)`.
//! - `not`, `=`, `!=`, `<`, `<=`, `>` and `>=` work in rule bodies.
//! - `$name` in a query, a fact or a change is a value supplied by the caller.
//! - A relation is a set: a repeated row is stored once. With `key`, a second
//!   row with the same key and different values is an error.
//! - A variable never holds null. On a column declared `type?`, a variable
//!   matches only rows with a value, and `null` matches only rows without one.
//!
//! Declarations and rules hold for the whole program, wherever they stand.
//! Facts and changes run in the order written, and queries see the result.
//!
//! # Changes and history
//!
//! ```prolog
//! delete parent(bob, _).
//! update item(id: 7, price: 3).
//! update item(id: I, price: Q) :- item(id: I, price: P), Q = P * 1.1.
//! ```
//!
//! `delete` removes every row that matches. `update` needs the whole key and
//! sets the other columns given. Nothing checks that a reference still leads
//! to a row.
//!
//! ```prolog
//! ?- parent(ann, X) as of 3.
//! ?- parent(ann, X) as of "2026-12-23 18:00".
//! ```
//!
//! This asks after transaction 3, or at a time in UTC. [`Db::log`] lists the
//! transactions, one for each [`Db::run`] that changed something. Today's rules
//! apply. A relation's first load is where its history starts, and looking
//! further back is an error. `.rel seen(url: text) no history` keeps none.
//!
//! # Arithmetic, sums and counts
//!
//! `+`, `-`, `*` and `/` work in conditions and in a rule's head. Between two
//! ints, `/` drops the fraction. Dividing by zero gives no value, so nothing
//! matches there.
//!
//! ```prolog
//! total(S, sum(N), count()) :- sale(shop: S, n: N).
//! ```
//!
//! `sum(X)`, `min(X)`, `max(X)`, `count(X)` and `count()` go in a rule's head,
//! and the other columns are the group. `sum` and `count()` take every way the
//! body matches, so two sales of 2 add up to 4; `count(X)` is the number of
//! different values. A group with no matches has no row. Such a relation has one
//! rule and can't depend on itself.
//!
//! # Tables that already exist
//!
//! ```prolog
//! .rel album(id "AlbumId": int, title "Title": text) key id table "Album"
//! ```
//!
//! [`Db::propose`] writes these declarations for every table. The values are
//! checked when the relation is declared, not later. We add a catalog to the
//! database, and indexes for recursive rules, but leave its rows alone until a
//! program changes them. There is no history, because others can write there too.
//!
//! # Recursion
//!
//! A rule may read its own relation, or relations may read each other:
//!
//! ```prolog
//! ancestor(A, B) :- parent(A, B).
//! ancestor(A, C) :- ancestor(A, B), parent(B, C).
//! ```
//!
//! This always ends, on cyclic data too, because a repeated row adds nothing.
//! `?- ancestor(ann, X).` and `?- ancestor(X, ann).` both start from `ann` and
//! find only what it leads to, however the rule is written: with the recursive
//! call first, last or twice. That covers a chain of steps, and distances in
//! ints. Other shapes start from what the caller knows as far as the atoms
//! outside the recursion lead, and may do more work than needed.
//!
//! `ancestor` needs no rules at all, since `parent+` is one or more steps, and
//! `parent*` any number:
//!
//! ```prolog
//! ?- parent+(ann, X).
//! ?- employee*(id: X, boss: Y), not friend(X, Y).
//! ```
//!
//! They follow a relation from its first column to its second, or between the
//! two columns named, which have to hold the same kind of value. With no steps,
//! `parent*(X, X)` holds for every value in either column, and if both refer to
//! the same relation, for all of its rows.
//!
//! `merge` keeps one row for each key, the one with the smallest or largest
//! value. Rules compute such a relation, so it holds no facts:
//!
//! ```prolog
//! .rel dist(from: text, to: text, km: real) key from, to merge min(km)
//! dist(A, A, 0) :- road(a: A).
//! dist(A, C, D) :- dist(A, B, E), road(B, C, F), D = E + F.
//! ```
//!
//! A recursive rule that calculates could go on for ever, so it stops with an
//! error after [`Db::set_max_rounds`] rounds.
//! So can one where a cycle keeps lowering a `min` or raising a `max`. Starting
//! from the caller's value can run into such a cycle even if no row of the
//! whole relation comes from it.
//!
//! # Rows that never change
//!
//! ```prolog
//! .rel road(a: text, b: text, km: int) frozen
//! .store road+
//! ```
//!
//! After its first load, a `frozen` relation refuses changes. `.store` keeps
//! the rows of a rule's relation or a path in a table with indexes, so that
//! queries only look them up. Everything it reads must be frozen. The table is
//! filled when a query first needs it, and again if the rules change or
//! another program has written to the facts. To notice that, we read all of
//! the facts once each time the database is opened, so `.store` helps with
//! rules that take much longer than that. While we have the file open, other
//! programs can't write to it; rows changed through [`Db::conn`] go unnoticed.
//!
//! Declaring the relation again without `frozen` allows changes, and drops the
//! results stored from it.

mod adopt;
pub mod ast;
mod check;
mod compile;
mod db;
mod demand;
mod error;
mod parse;
mod path;
mod store;

pub use ast::Value;
pub use db::{Answer, Db};
pub use error::{Error, Pos, Result};
pub use parse::parse;
