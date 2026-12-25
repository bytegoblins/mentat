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
//! ```prolog
//! ?- item(id: I, price: P) order by P desc, I limit 10.
//! ```
//!
//! `order by` sorts the answer by its columns, and `desc` puts the largest first.
//! The columns not named decide between equal rows, so that `limit` always gives
//! the same ones. Texts are in the order of their characters' codes: `B` comes
//! before `a`. `limit` takes a number or a `$parameter`. Without `order by`, it
//! gives any rows.
//!
//! ```prolog
//! ?- item(id: I, price: P) order by P desc, I limit 10 offset 20.
//! ```
//!
//! `offset` leaves out the first rows, here those of the first two pages. It needs an
//! `order by`, or each page could come from another order. It still has to find and sort
//! the rows it leaves out. If others write in between, a row may be on two pages or on
//! none: ask for all pages `as of` the same transaction, or for the rows after the last
//! one, such as `I > $last`.
//!
//! # Types
//!
//! | Type | Holds | Written |
//! |---|---|---|
//! | `int`, `real` | 64-bit numbers | `7`, `-2.5` |
//! | `text`, `bool` | | `"ann"`, `true` |
//! | `date` | a day in the years 1 to 9999 | `date("2026-12-23")` |
//! | `time` | a moment in UTC, to the microsecond | `time("2026-12-23 18:00")` |
//! | `uuid` | 16 bytes | `uuid("6f9619ff-8b86-d011-b42d-00c04fc964ff")` |
//! | `bytes` | any bytes | `bytes("00ff")`, in hex |
//! | another relation's name | the key of one of its rows | as that key |
//!
//! ```prolog
//! .rel visit(id: uuid, on: date, at: time?) key id
//! ?- visit(on: D, at: T), D >= "2026-12-01", D < $day + 7, year(T) = 2026.
//! ```
//!
//! Where the type is known, as in a fact or next to a column, the plain text will do,
//! except for bytes. A time may have seconds, a fraction, a `T`, and at the end `Z` or
//! an offset such as `+05:30`, which is worked in and not kept. From Rust there are
//! [`Value::date`], [`Value::time`] and [`Value::uuid`], also for parameters.
//!
//! | Write | to get |
//! |---|---|
//! | `D + 7`, `D - 7` | the date so many days on or back |
//! | `D - E` | the days between two dates, an int |
//! | `T + 3600`, `T - 3600` | the time so many seconds on or back |
//! | `T - U` | the whole seconds between two times, an int |
//! | `date(T)` | the day of a time |
//! | `year(X)`, `month(X)`, `day(X)` | parts of a date or a time |
//! | `micros(T)` | the microseconds since 1970 |
//!
//! There is no `now()`, since an answer that is kept would be wrong a moment later: pass
//! the time as a parameter.
//!
//! Declarations and rules hold for the whole program, wherever they stand.
//! Facts and changes run in the order written, and queries see the result.
//!
//! # Integrity constraints
//!
//! A headless rule forbids any match of its body. In Prolog the same spelling
//! introduces a directive. Here it declares a persistent denial constraint.
//!
//! ```prolog
//! .rel edge(a: int, b: int)
//! :- edge+(N, N).
//! edge(1, 2).
//! ```
//!
//! Adding `edge(2, 1).` would complete a cycle. The error shows the constraint and up to
//! three matches with their rows, also as data in [`Error::violated`]. The entire
//! transaction rolls back. In a [`Db::begin`]
//! transaction you can repair an intermediate violation before [`Transaction::commit`].
//! Declaring a constraint checks existing facts at that same boundary.
//!
//! A write transaction checks the constraints that it can have broken, also through rules,
//! and mostly looks only at the rows that changed. That relies on the constraint having
//! held before. It checks everything after a change to rules or columns, after your own
//! SQL through [`Db::conn`], and after very many changes, or if something changes that a
//! constraint reads through a sum, a `match`, or a recursion that isn't a path.
//!
//! If a check can't finish, because a number gets too large or a rule never ends, the
//! transaction rolls back too, and the error names the constraint.
//! SQL of other programs bypasses these checks, and a later write may not find what it broke.
//! [`Db::violations`] does: it checks everything, and lists what breaks each constraint.
//!
//! A constraint cannot take parameters. To remove one, repeat it after `delete`, with any
//! names for its variables. That comes first in a program, so one program can rename a
//! column and replace the constraints that use it:
//!
//! ```prolog
//! delete :- person(age: A), A < 0.
//! .change person(id: int, years was age: int) key id
//! :- person(years: A), A < 0.
//! ```
//!
//! If there is no such constraint, nothing happens, so the program can run again.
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
//! something. Today's rules apply. A relation's first load is where its history starts, and looking
//! further back is an error. `.rel seen(url: text) no history` keeps none.
//!
//! Change such relations only through a program. If SQL of your own overwrites or deletes
//! a row, its old values aren't kept, and `as of` shows the new ones for earlier times too.
//!
//! # Other columns for a relation
//!
//! ```prolog
//! .change person(id: int, full_name was name: text, email: text = "none", age: real) key id
//!     drop phone
//! ```
//!
//! `.change` says what the relation looks like from now on, and keeps its rows:
//!
//! - `was` gives a column another name.
//! - `= …` is for the rows that are there, where a column is new or stops being
//!   optional. Later facts still have to give a value.
//! - `drop` names the columns to lose. One that is missing and not named is an error.
//! - Another type is fine if every value can be written in it, such as the text `"41"`
//!   as an int, where `"041"` becomes the same. If one can't, the error shows it, and
//!   nothing changes. For
//!   ints that become times, say what they count: `time as unix`, `unix_ms` or `unix_us`.
//! - The key, references, `search`, `frozen` and `no history` can change as well.
//!   Relations that refer to a changed key follow it.
//!
//! Rows that become equal are one row. Different ones with the same new key are an error.
//! `as of` shows earlier rows with today's columns, so what is dropped is gone from the
//! past too. `no history` would delete the past, so it is refused once there is one, unless
//! you write `no history drop history`.
//!
//! If a rule doesn't fit any more, the change is refused. Give the new rules for that
//! relation in the same program: they replace all of its old ones. This goes for every
//! relation whose rules read the changed one, also through others.
//!
//! Running the same `.change` again does nothing, so it can stay in a program. So can
//! the plain `.rel` with the new columns. The tables are written anew, and all different
//! values of a column that changes its type are in memory meanwhile.
//!
//! # Arithmetic, sums and counts
//!
//! `+`, `-`, `*` and `/` work in conditions and in a rule's head. Between two
//! ints, `/` drops the fraction. Dividing by zero gives no value, so nothing
//! matches there.
//!
//! ```prolog
//! total(S, sum(N), avg(N), count()) :- sale(shop: S, n: N).
//! ```
//!
//! `sum(X)`, `avg(X)`, `min(X)`, `max(X)`, `count(X)` and `count()` go in a rule's
//! head, and the other columns are the group. `sum`, `avg` and `count()` take every way
//! the body matches, so two sales of 2 add up to 4; `count(X)` is the number of
//! different values. `avg` gives a real, also for ints. A group with no matches has no row. Such a relation has one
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
//! without any, the score is above 0. This gives the ten best texts:
//!
//! ```prolog
//! ?- note(id: I, body: B), match(B, $words, S) order by S desc limit 10.
//! ```
//!
//! It is quicker than asking for all of them. [`find_words`] tells where in a text
//! the words are, to mark them.
//!
//! The words come from the program or a parameter, and the text from a `search`
//! column in the same body. The index is made when a query first needs it, which
//! takes some 6 µs for a text of 20 words. Then it follows every change: 26 µs
//! for each such text if many are added at once. `as of` reads all texts of that
//! moment each time, if the relation has changed since. An existing table has to be
//! `frozen`. If others change its texts, or those of any relation, the index is made
//! again. Declare a relation again to add or remove `search`.
//!
//! # Tables that already exist
//!
//! ```prolog
//! .rel album(id "AlbumId": int, title "Title": text) key id table "Album"
//! ```
//!
//! [`Db::propose`] writes these declarations for every table. SQLite has no dates, times
//! or UUIDs of its own, so say how the table writes them:
//!
//! | Type | In the table |
//! |---|---|
//! | `time as unix`, `as unix_ms`, `as unix_us` | seconds, milliseconds or microseconds since 1970 |
//! | `time as "YYYY-MM-DD HH:MM:SS"` | text, also with a `T`, without seconds, with `.SSS` or `.SSSSSS`, or with `Z` at the end |
//! | `date`, or `date as "YYYY-MM-DD"` | text |
//! | `uuid as text`, `uuid` | text in lower case with hyphens, or 16 bytes |
//!
//! All rows have to be written in that one way, and so are ours: a time that doesn't fit,
//! such as half a second in `unix`, is an error. If a key or a reference is such a column,
//! we add an index for it. A column for numbers turns some texts into numbers, such as
//! `"001"` into 1, so writing such a `text` to it is an error too.
//!
//! `.change` declares such a table again, for instance after someone else has added a
//! column, but doesn't alter it.
//!
//! The values are checked when the relation is declared, not later. We add a catalog to the
//! database, indexes, and triggers (see below), but leave its rows alone until a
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
//! A rule can also add to a relation that holds facts. Whatever reads it sees both:
//!
//! ```prolog
//! .rel friend(a: text, b: text)
//! friend(ann, bob).
//! friend(A, B) :- friend(B, A).
//! ```
//!
//! Only facts can be deleted, so what a rule still gives stays. `as of` takes the facts
//! of then, and a watcher hears of facts only. The relation can't have a key or a column
//! that can be null.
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
//! Rules that pass a `min` on, and at most add something to it that isn't below zero,
//! settle the smallest values first once more than 5,000 rows have turned up. So long
//! ways and large graphs don't take a round for each step. The same goes for `max` and
//! what isn't above zero. It works for shortest paths, also with a limit such as
//! `D + W < 100`, and for the parts of a graph that hang together. It keeps the links in
//! memory meanwhile, about 20 bytes for each, and the keys:
//!
//! ```prolog
//! .rel part(n: text, first: text) key n merge min(first)
//! part(A, A) :- road(a: A).
//! part(B, B) :- road(b: B).
//! part(B, F) :- part(A, F), road(A, B, _).
//! part(A, F) :- part(B, F), road(A, B, _).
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
//! first needs it. Then changes to the facts are worked into it at the end of each
//! transaction, which takes time for what they change and not for all there is.
//!
//! Sometimes the next query makes the whole result again instead:
//!
//! - after a change to facts that are read through another recursion or sum that
//!   isn't stored;
//! - after a change to what a sum, count, `min(…)` or `max(…)` reads, if its groups
//!   hold a large part of the rows. Otherwise only the groups that the change touches
//!   are worked out again;
//! - the same without groups, if it adds up reals, counts different values, reads
//!   what changed in several atoms, or if the smallest or largest value goes.
//!   Otherwise the change is added to the old total, or taken from it;
//! - after very many changes, or one that could take a large part of the rows
//!   away, such as deleting an edge where every node leads to every other;
//! - after a deletion or update, for a `min` of sums of reals of which some are
//!   below zero, or a `max` with some above zero, where rounding could matter;
//! - if the rules change.
//!
//! A stored sum may give an answer where the same rule without `.store` is refused with
//! "too large": the database adds ints one by one, and gives up if a part of the sum
//! doesn't fit, even if all of it would.
//!
//! In the same way, whether a sum along a path gets too large can depend on where the
//! search starts, and that on what else a query asks for. So the same rules may give an
//! answer to one query and refuse another. An answer that is given is right.
//!
//! # What others write
//!
//! Stored results and indexes for `match` have to notice when somebody else changes the
//! rows they were made from. So each table that one of them reads gets three triggers,
//! `_dl_seal_insert_…`, `_dl_seal_update_…` and `_dl_seal_delete_…`, also if the table
//! was there before. They are part of the file and run in SQLite too. We look at the
//! start of each transaction whether they noted anything, and then read that table again.
//! If a trigger isn't there as we made it, we do the same. This covers:
//!
//! - other programs, while we don't have the file open. When we do, they can't open it:
//!   Turso locks it;
//! - SQL through [`Db::conn`], and through other connections of this program;
//! - another [`Db`] in this program. Each notices what the others change, also rules
//!   and declarations, at the start of its next transaction;
//! - what our own writes set off: triggers of others, foreign keys if they are switched
//!   on, `ON CONFLICT REPLACE`, and a second relation for the same table. We can't tell
//!   which rows such a write changed, so all stored results are compared with the rows, or
//!   made again, after each one.
//!
//! It doesn't cover a program that switches triggers off, or that takes one away and puts
//! the same one back. Who deletes our `_dl_` tables has to drop the triggers as well, or
//! writing to those tables fails. The triggers go when nothing needs them any more and
//! we next write to the table. Watchers only hear of rows that their own `Db` wrote
//! itself, and history has only those too, not what a trigger did.
//!
//! # Fast joins
//!
//! The database puts the joins of a query in order, by how many rows each table
//! has and how many share a value. We count that before a query for tables that
//! are new or have changed much. When a second query has to look up a column that
//! no index starts with, we also make one, in tables of 500 rows or more. Both are
//! kept in the file, also for tables that were there before. An index that we made goes
//! again when half as many rows as the table has were changed since a query could last
//! use it. Indexes for keys and references stay, and so do any that you make with SQL.
//!
//! Neither can happen inside of [`Db::begin`], but it does just before. If another
//! program writes many rows while this one has the file open, call
//! [`Db::analyze`].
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
//! # use mentat_datalog::{Db, Result, Value};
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
//! // Look up rows by their keys, with the rows that refer to them.
//! let found = db.pull("person(name, boss(name), pet.owner(*))", &[Value::Int(7), Value::Int(9)])?;
//!
//! // The boss, their boss and so on, and how that was in an earlier state.
//! let found = db.pull("person(name, boss+(name)) as of 5", &[Value::Int(7)])?;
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
mod change;
mod check;
mod compile;
mod db;
mod demand;
mod error;
mod follow;
mod guard;
mod idle;
mod parse;
mod past;
mod path;
mod prepare;
mod pull;
mod seal;
mod search;
mod spread;
mod stats;
mod store;
mod transaction;
mod types;
mod violations;
mod watch;

pub use ast::Value;
pub use db::{Answer, Db};
pub use error::{Error, Pos, Result};
pub use parse::parse;
pub use prepare::Prepared;
pub use pull::{Key, Node, Row};
pub use search::find_words;
pub use transaction::Transaction;
pub use violations::{Constraint, ConstraintState, Match, Violation, Violations};
pub use watch::{Changes, RelationChanges, WatchId};

/// For the targets in `fuzz/`, which `make fuzz` builds with this option.
#[cfg(any(test, fuzzing))]
#[doc(hidden)]
pub mod fuzz;
