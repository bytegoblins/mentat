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
//! transactions: each [`Db::run`] outside [`Db::begin`] is one, if it changed
//! something. Today's rules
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
//! # Parts of a text, and typing mistakes
//!
//! ```prolog
//! ?- species(name: N), ends_with(N, "eon").
//! ?- species(name: N), not contains(N, "a"), starts_with(N, $start).
//! ?- species(name: N), D = distance(N, "enteii"), D <= 2.
//! ```
//!
//! `distance` counts the characters to add, remove, replace or swap with their
//! neighbour. All of these see upper and lower case as different, as `=` does.
//! They look at every row that the other conditions leave. The connection has
//! to supply `distance` as the SQL function `edit_distance`, and
//! `mentat_turso` does. A text with a zero character ends there for the others.
//!
//! # Searching texts
//!
//! ```prolog
//! .rel note(id: int, body: text) key id search body
//! ?- note(id: I, body: B), match(B, "purple volcano*").
//! ?- note(id: I, body: B), match(B, $words, Score), Score > 0.
//! ```
//!
//! `match` finds the texts that have all of the words, in any order, and doesn't
//! look at upper and lower case. A word is a run of letters and digits. `é` isn't
//! `e`, and in scripts without spaces, such as Japanese, a whole phrase is one word.
//!
//! | Write | to find |
//! |---|---|
//! | `fire` | that word |
//! | `volc*` | words that start so |
//! | `"purple fire"` | those words, one right after the other |
//! | `volcanoe~1`, `volcanoe~2` | words with one or two typing mistakes, as `distance` counts them |
//!
//! Inside a program, write a text with such quotes as `'"purple fire"'`.
//!
//! The score (BM25) is higher for texts that have the words more often, for
//! rarer words, and for shorter texts. Fewer typing mistakes always come first:
//! without any, the score is above 0. Answers have no order, so sort them by it.
//!
//! The words come from the program or a parameter, and the text from a `search`
//! column in the same body. The index is made when a query first needs it, which
//! takes some 9 µs for a text of 20 words. Then it follows every change: 26 µs
//! for each such text if many are added at once. `as of` reads all texts of that
//! moment each time, if the relation has changed since. Rows that others change,
//! also through [`Db::conn`], can go unnoticed: an existing table has to be
//! `frozen`, and is read once each time the database is opened to see if it is
//! still the same. Declare a relation again to add or remove `search`.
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
//! # Results that are kept
//!
//! ```prolog
//! .store road+
//! ```
//!
//! `.store` keeps the rows of a rule's relation or a path in a table with
//! indexes, so that queries only look them up. The table is filled when a query
//! first needs it. Then new facts are worked into it at the end of each
//! transaction, which takes time for what is new and not for all there is.
//!
//! Some changes could take rows away: facts that are deleted or updated, and
//! new ones where the result reads them under `not`, or in a count or sum. Then
//! the next query makes the whole result again. It also does so after very many
//! new facts, where the rules use another recursion that isn't stored, and if
//! the rules change.
//!
//! Each time the database is opened, we read all of the facts once before the
//! first use or change, to notice if another program has written to them. So
//! `.store` helps with rules that take much longer than that. While we have the
//! file open, other programs can't write to it; rows changed through
//! [`Db::conn`] go unnoticed.
//!
//! # Rows that never change
//!
//! ```prolog
//! .rel road(a: text, b: text, km: int) frozen
//! ```
//!
//! After its first load, a `frozen` relation refuses changes. Declaring it again
//! without `frozen` allows them.
//!
//! # From Rust
//!
//! ```no_run
//! # use mentat_datalog::{Db, Result};
//! # fn f<C: sql_traits::conn::SqlConn>(db: &mut Db<C>) -> Result<()> {
//! // Several calls that are kept together, or not at all.
//! let mut tx = db.begin()?;
//! tx.run("delete parent(bob, _).")?;
//! tx.run("parent(bob, dan).")?;
//! tx.commit()?;
//!
//! // Try a change, look, and undo it.
//! let then = db.what_if(|tx| tx.run("delete parent(ann, _). ?- grandparent(X, Y)."))?;
//!
//! // Hear which rows each transaction added and removed.
//! db.watch(&["parent"], |c| println!("{:?}", c.relations))?;
//!
//! // Read a program once, run it often.
//! let mut children = db.prepare("?- parent($who, X).")?;
//! let found = db.run_prepared(&mut children, &[("who", "ann".into())])?;
//! # Ok(()) }
//! ```
//!
//! A call that fails undoes only itself, also inside a transaction.

mod adopt;
pub mod ast;
mod check;
mod compile;
mod db;
mod demand;
mod error;
mod follow;
mod parse;
mod path;
mod prepare;
mod search;
mod store;
mod transaction;
mod watch;

pub use ast::Value;
pub use db::{Answer, Db};
pub use error::{Error, Pos, Result};
pub use parse::parse;
pub use prepare::Prepared;
pub use transaction::Transaction;
pub use watch::{Changes, RelationChanges, WatchId};
