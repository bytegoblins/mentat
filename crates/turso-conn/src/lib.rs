// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The connection to Turso (`turso_core`), the Rust rewrite of SQLite.
//!
//! [`TursoConn`] is a `SqlConn`. Two engines run on it, and this crate knows neither:
//! `mentat_datalog`, and Mentat's old store in `mentat_turso`.
//!
//! [`vdbe`] is an experiment: programs in Turso's bytecode, without SQL (`TODO.md` §3.8a).

mod conn;
mod distance;
pub mod vdbe;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod wasm_io;

pub use conn::{TursoConn, TursoOptions};
pub use distance::distance;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use wasm_io::set_clock;
