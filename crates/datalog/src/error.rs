// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

use std::fmt;

use sql_traits::conn::SqlError;

use crate::stop::STOPPED;
use crate::violations::Violations;

/// A place in the source text, counted from 1.
///
/// Positions never make two syntax trees differ, so all of them are equal.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

impl PartialEq for Pos {
    fn eq(&self, _: &Pos) -> bool {
        true
    }
}

#[derive(Clone, Debug)]
pub struct Error {
    pub message: String,
    pub pos: Option<Pos>,
    /// Set if a constraint refused the transaction: some of what breaks it.
    pub violated: Option<Box<Violations>>,
    /// Set if a [`Stopper`](crate::Stopper) or the deadline ended it.
    pub stopped: bool,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn new(message: impl Into<String>) -> Error {
        Error {
            message: message.into(),
            pos: None,
            violated: None,
            stopped: false,
        }
    }

    /// The same, with a place if it has none.
    pub(crate) fn or_at(self, pos: Pos) -> Error {
        Error {
            pos: self.pos.or(Some(pos)),
            ..self
        }
    }

    pub(crate) fn at(pos: Pos, message: impl Into<String>) -> Error {
        Error {
            message: message.into(),
            pos: Some(pos),
            violated: None,
            stopped: false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if let Some(p) = self.pos {
            write!(f, "line {}, column {}: ", p.line, p.col)?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<SqlError> for Error {
    fn from(e: SqlError) -> Error {
        if e.sqlite_code == Some(STOPPED) {
            return Error {
                stopped: true,
                ..Error::new(e.message)
            };
        }
        Error::new(format!("database error: {e}"))
    }
}
