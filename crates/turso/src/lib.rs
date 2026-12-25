// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Mentat's store (transact and query) on Turso, with no rusqlite.
//!
//! The connection is `mentat_turso_conn`. See `docs/turso-backend.md`.

pub mod store;

pub use mentat_turso_conn::TursoConn;
pub use store::TursoStore;
