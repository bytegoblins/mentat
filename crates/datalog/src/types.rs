// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Dates, times, UUIDs and bytes: how they are written, and how tables keep them.
//!
//! Our own tables keep a date as days and a time as microseconds, both since the
//! start of 1970 in UTC, and the other two as binary data. SQL then compares and
//! sorts them as they are. An existing table may do it in another way, a [`Form`]:
//! its columns are converted wherever a statement reads them.

use sql_traits::conn::SqlValue;

use crate::ast::Value;
use crate::check::Base;
use crate::error::{Error, Result};

const SECOND: i64 = 1_000_000;
/// The microseconds of a day.
pub(crate) const DAY: i64 = 86_400 * SECOND;

/// The years 1 to 9999, which SQL's functions can handle.
const DATES: (i64, i64) = (-719_162, 2_932_896);
const TIMES: (i64, i64) = (DATES.0 * DAY, (DATES.1 + 1) * DAY - 1);

/// The smallest and largest values that this type keeps as an int.
pub(crate) fn range(base: Base) -> Option<(i64, i64)> {
    match base {
        Base::Date => Some(DATES),
        Base::Time => Some(TIMES),
        _ => None,
    }
}

/// Days since 1970-01-01, counting years from March so that leap days come last.
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let in_era = y.rem_euclid(400);
    let in_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + in_era * 365 + in_era / 4 - in_era / 100 + in_year - 719_468
}

/// The year, month and day.
fn civil(days: i64) -> (i64, i64, i64) {
    // As an i128, any number of days is fine.
    let z = i128::from(days) + 719_468;
    let (era, day) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let in_year = day - (365 * year + year / 4 - year / 100);
    let m = (5 * in_year + 2) / 153;
    let d = in_year - (153 * m + 2) / 5 + 1;
    let m = if m < 10 { m + 3 } else { m - 9 };
    let y = year + era * 400 + i128::from(m <= 2);
    (y as i64, m as i64, d as i64)
}

/// The number in these digits, and nothing else.
fn digits(s: &[u8]) -> Option<i64> {
    let digit = |n: i64, c: &u8| c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0'));
    if s.is_empty() || s.len() > 9 {
        return None;
    }
    s.iter().try_fold(0, digit)
}

/// `2026-12-31`
fn parse_date(s: &[u8]) -> Option<i64> {
    let [y @ .., b'-', m1, m2, b'-', d1, d2] = s else {
        return None;
    };
    let (y, m, d) = (digits(y)?, digits(&[*m1, *m2])?, digits(&[*d1, *d2])?);
    let n = days(y, m, d);
    // A day that isn't there, such as February 30, comes out as another.
    (s.len() == 10 && y > 0 && civil(n) == (y, m, d)).then_some(n)
}

/// `2026-12-31`, and then `18:00`, `18:00:30` or `18:00:30.125` after a space or a
/// `T`, and then `Z` or an offset such as `+05:30`.
fn parse_time(s: &[u8]) -> Option<i64> {
    let (date, rest) = s.split_at_checked(10)?;
    let start = parse_date(date)? * DAY;
    if rest.is_empty() {
        return Some(start);
    }
    let [b' ' | b'T', rest @ ..] = rest else {
        return None;
    };
    let clock = |s: &[u8]| {
        let [_, _, b':', _, _] = s else { return None };
        let (h, m) = (digits(&s[..2])?, digits(&s[3..])?);
        (h < 24 && m < 60).then_some((h * 60 + m) * 60 * SECOND)
    };
    let (rest, offset) = match rest {
        [rest @ .., b'Z'] => (rest, 0),
        [rest @ .., sign @ (b'+' | b'-'), _, _, _, _, _] => {
            let by = clock(&s[s.len() - 5..])?;
            (rest, if *sign == b'+' { by } else { -by })
        }
        rest => (rest, 0),
    };
    let (minutes, rest) = rest.split_at_checked(5)?;
    let mut time = start + clock(minutes)? - offset;
    if let [b':', a, b, rest @ ..] = rest {
        time += digits(&[*a, *b]).filter(|s| *s < 60)? * SECOND;
        match rest {
            [] => {}
            [b'.', part @ ..] if part.len() <= 6 => {
                time += digits(part)? * 10i64.pow(6 - part.len() as u32);
            }
            _ => return None,
        }
    } else if !rest.is_empty() {
        return None;
    }
    (TIMES.0..=TIMES.1).contains(&time).then_some(time)
}

pub(crate) fn show_date(n: i64) -> String {
    let (y, m, d) = civil(n);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `2026-12-31 18:00:30`, with as many decimals as it needs.
pub(crate) fn show_time(n: i64) -> String {
    let second = n.rem_euclid(DAY) / SECOND;
    let (h, m, s) = (second / 3600, second / 60 % 60, second % 60);
    let mut out = format!("{} {h:02}:{m:02}:{s:02}", show_date(n.div_euclid(DAY)));
    let part = n.rem_euclid(SECOND);
    if part != 0 {
        out += format!(".{part:06}").trim_end_matches('0');
    }
    out
}

fn parse_hex(s: &[u8]) -> Option<Vec<u8>> {
    let digit = |c: u8| char::from(c).to_digit(16).map(|d| d as u8);
    let pair = |p: &[u8]| match p {
        [a, b] => Some(digit(*a)? * 16 + digit(*b)?),
        _ => None,
    };
    s.chunks(2).map(pair).collect()
}

pub(crate) fn show_hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where the hyphens of a UUID are.
const HYPHENS: [usize; 4] = [8, 13, 18, 23];

fn parse_uuid(s: &[u8]) -> Option<[u8; 16]> {
    if s.len() != 36 || HYPHENS.iter().any(|i| s[*i] != b'-') {
        return None;
    }
    let hex: Vec<u8> = s.iter().copied().filter(|c| *c != b'-').collect();
    parse_hex(&hex)?.try_into().ok()
}

pub(crate) fn show_uuid(b: &[u8; 16]) -> String {
    let mut out = show_hex(b);
    for i in HYPHENS {
        out.insert(i, '-');
    }
    out
}

/// What `text` says as a value of this type.
pub(crate) fn parse(base: Base, text: &str) -> Option<Value> {
    let s = text.as_bytes();
    match base {
        Base::Date => parse_date(s).map(Value::Date),
        Base::Time => parse_time(s).map(Value::Time),
        Base::Uuid => parse_uuid(s).map(Value::Uuid),
        Base::Bytes => parse_hex(s).map(Value::Bytes),
        _ => None,
    }
}

/// How to write a value of this type, for errors.
pub(crate) fn hint(base: Base) -> &'static str {
    match base {
        Base::Date => ": write it as \"2026-12-31\"",
        Base::Time => ": write it as \"2026-12-31 18:00:00\", in UTC",
        Base::Uuid => ": write it as \"00112233-4455-6677-8899-aabbccddeeff\"",
        Base::Bytes => ": write it as bytes(\"00ff\")",
        _ => "",
    }
}

pub(crate) fn read(base: Base, text: &str) -> Result<Value> {
    parse(base, text).ok_or_else(|| {
        let m = format!("`{text}` isn't {}{}", base.name(), hint(base));
        Error::new(m)
    })
}

impl Value {
    /// A date written as `2026-12-31`.
    pub fn date(text: &str) -> Result<Value> {
        read(Base::Date, text)
    }

    /// A time written as `2026-12-31 18:00:00`, in UTC. A `T` in between, a
    /// fraction of a second, and at the end `Z` or an offset such as `+05:30`
    /// are fine too.
    pub fn time(text: &str) -> Result<Value> {
        read(Base::Time, text)
    }

    /// A UUID written with its hyphens.
    pub fn uuid(text: &str) -> Result<Value> {
        read(Base::Uuid, text)
    }
}

/// How a column of an existing table keeps its values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Form {
    /// As our own tables do.
    #[default]
    Own,
    Seconds,
    Millis,
    /// Such as `2026-12-31T18:00:30.125Z`.
    Clock {
        t: bool,
        seconds: bool,
        /// Of a second: 0, 3 or 6.
        decimals: usize,
        z: bool,
    },
    Date,
    Uuid,
}

impl Form {
    /// The forms that a column of this type can have, apart from `Own`.
    pub fn all(base: Base) -> Vec<Form> {
        let mut out = Vec::new();
        match base {
            Base::Date => out.push(Form::Date),
            Base::Uuid => out.push(Form::Uuid),
            Base::Time => {
                out.extend([Form::Seconds, Form::Millis]);
                for t in [false, true] {
                    for z in [false, true] {
                        for (seconds, decimals) in [(true, 0), (true, 3), (true, 6), (false, 0)] {
                            out.push(Form::Clock {
                                t,
                                seconds,
                                decimals,
                                z,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
        out
    }

    /// As it is written after `as`.
    pub fn name(self) -> String {
        match self {
            Form::Own => "unix_us".into(),
            Form::Seconds => "unix".into(),
            Form::Millis => "unix_ms".into(),
            Form::Uuid => "text".into(),
            Form::Date => "YYYY-MM-DD".into(),
            Form::Clock {
                t,
                seconds,
                decimals,
                z,
            } => {
                let mut s = format!("YYYY-MM-DD{}HH:MM", if t { "T" } else { " " });
                if seconds {
                    s += ":SS";
                }
                if decimals > 0 {
                    s = s + "." + &"S".repeat(decimals);
                }
                s + if z { "Z" } else { "" }
            }
        }
    }

    /// The form that `name` stands for.
    pub fn named(base: Base, name: &str) -> Option<Form> {
        if base == Base::Time && name == Form::Own.name() {
            return Some(Form::Own);
        }
        Form::all(base).into_iter().find(|f| f.name() == name)
    }

    /// What `typeof` says of its values.
    pub fn kind(self, base: Base) -> &'static str {
        match (self, base) {
            (Form::Clock { .. } | Form::Date | Form::Uuid, _) | (_, Base::Text) => "text",
            (_, Base::Uuid | Base::Bytes) => "blob",
            (_, Base::Real) => "real",
            _ => "integer",
        }
    }

    /// The value in `col`, the way our own tables keep it.
    pub fn read(self, col: &str) -> String {
        match self {
            Form::Own => col.to_string(),
            Form::Seconds => format!("({col} * {SECOND})"),
            Form::Millis => format!("({col} * 1000)"),
            Form::Date => format!("(unixepoch({col}) / 86400)"),
            Form::Uuid => format!("unhex(replace({col}, '-', ''))"),
            Form::Clock {
                seconds, decimals, ..
            } => {
                let end = if seconds { 19 } else { 16 };
                let mut s = format!("unixepoch(substr({col}, 1, {end})) * {SECOND}");
                if decimals > 0 {
                    let unit = 10i64.pow(6 - decimals as u32);
                    s += &format!(" + CAST(substr({col}, 21, {decimals}) AS INTEGER) * {unit}");
                }
                format!("({s})")
            }
        }
    }

    /// `v` the way this column keeps it. What doesn't fit comes out as another
    /// value.
    pub fn write(self, v: &str) -> String {
        let part = |of: i64| format!("(({v} % {of} + {of}) % {of})");
        match self {
            Form::Own => v.to_string(),
            Form::Seconds => format!("(({v} - {}) / {SECOND})", part(SECOND)),
            Form::Millis => format!("(({v} - {}) / 1000)", part(1000)),
            Form::Date => format!("strftime('%Y-%m-%d', {v} * 86400, 'unixepoch')"),
            Form::Uuid => {
                let part = |at, len| format!("substr(hex({v}), {at}, {len})");
                let parts = [(1, 8), (9, 4), (13, 4), (17, 4), (21, 12)];
                let parts = parts.map(|(at, len)| part(at, len));
                let parts = parts.join(" || '-' || ");
                // `hex` makes an empty text of null.
                format!("CASE WHEN {v} IS NOT NULL THEN lower({parts}) END")
            }
            Form::Clock {
                t,
                seconds,
                decimals,
                z,
            } => {
                let sep = if t { "T" } else { " " };
                let end = if seconds { ":%S" } else { "" };
                let mut s = format!(
                    "strftime('%Y-%m-%d{sep}%H:%M{end}', {}, 'unixepoch')",
                    Form::Seconds.write(v)
                );
                if decimals > 0 {
                    let unit = 10i64.pow(6 - decimals as u32);
                    let part = part(SECOND);
                    s += &format!(" || '.' || printf('%0{decimals}d', {part} / {unit})");
                }
                if z {
                    s += " || 'Z'";
                }
                format!("({s})")
            }
        }
    }

    /// `v` to put in this column, or nothing if it would come out as another
    /// value: the column may keep whole seconds only.
    pub fn store(self, v: &Value) -> Option<SqlValue> {
        let whole = |n: &i64, unit| (n % unit == 0).then(|| SqlValue::Integer(n / unit));
        match (self, v) {
            (Form::Seconds, Value::Time(n)) => whole(n, SECOND),
            (Form::Millis, Value::Time(n)) => whole(n, 1000),
            (Form::Date, Value::Date(n)) => Some(SqlValue::Text(show_date(*n))),
            (Form::Uuid, Value::Uuid(b)) => Some(SqlValue::Text(show_uuid(b))),
            (
                Form::Clock {
                    t,
                    seconds,
                    decimals,
                    z,
                },
                Value::Time(n),
            ) => {
                let unit = match seconds {
                    true => 10i64.pow(6 - decimals as u32),
                    false => 60 * SECOND,
                };
                if n % unit != 0 {
                    return None;
                }
                let mut s = show_time(n - n.rem_euclid(SECOND));
                s.truncate(if seconds { 19 } else { 16 });
                if t {
                    s = s.replace(' ', "T");
                }
                if decimals > 0 {
                    s += &format!(".{:0decimals$}", n.rem_euclid(SECOND) / unit);
                }
                if z {
                    s.push('Z');
                }
                Some(SqlValue::Text(s))
            }
            (_, v) => Some(v.to_sql()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (text, n) in [
            ("1970-01-01", 0),
            ("1969-12-31", -1),
            ("2000-02-29", 11_016),
            ("2026-12-23", 20_810),
            ("0001-01-01", DATES.0),
            ("9999-12-31", DATES.1),
        ] {
            assert_eq!(parse_date(text.as_bytes()), Some(n), "{text}");
            assert_eq!(show_date(n), text);
        }
        let step = 37;
        for n in (DATES.0..=DATES.1).step_by(step) {
            assert_eq!(parse_date(show_date(n).as_bytes()), Some(n));
        }
        for bad in [
            "",
            "2026-2-3",
            // Found by `make fuzz`.
            "1-01-01",
            "-01-01",
            "12026-1-01",
            "2026-02-30",
            "1900-02-29",
            "2026-13-01",
            "2026-00-01",
            "0000-01-01",
            "2026-01-01 ",
            "12026-01-01",
            "2026-01-1é",
            "+026-01-01",
            "é026-01-01",
        ] {
            assert_eq!(parse_date(bad.as_bytes()), None, "{bad}");
        }
        for n in [i64::MIN, i64::MAX] {
            show_date(n);
            show_time(n);
        }
    }

    #[test]
    fn times() {
        for (text, shown) in [
            ("2026-12-23", "2026-12-23 00:00:00"),
            ("2026-12-23 18:05", "2026-12-23 18:05:00"),
            ("2026-12-23T18:05:09Z", "2026-12-23 18:05:09"),
            ("2026-12-23T18:05:09.5+05:30", "2026-12-23 12:35:09.5"),
            ("2026-12-31 23:00-02:00", "2027-01-01 01:00:00"),
            ("1969-12-31 23:59:59.999999", "1969-12-31 23:59:59.999999"),
        ] {
            let n = parse_time(text.as_bytes());
            assert_eq!(n.map(show_time).as_deref(), Some(shown), "{text}");
            assert_eq!(parse_time(shown.as_bytes()), n);
        }
        for bad in [
            "2026-12-23 ",
            "2026-12-23 24:00",
            "2026-12-23 18",
            "2026-12-23 18:00:60",
            "2026-12-23 18:00:00.",
            "2026-12-23 18:00:00.1234567",
            "2026-12-23 18:00 Z",
            "2026-12-23x18:00",
            "0001-01-01 00:00+01:00",
            "9999-12-31 23:59-00:01",
            "2026-12-2é",
            "2026-12-23 1é:00",
            "2026-12-23 18:00+5é:0",
        ] {
            assert_eq!(parse_time(bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn uuids_and_bytes() {
        let text = "00112233-4455-6677-8899-aabbccddeeff";
        let id = parse_uuid(text.to_uppercase().as_bytes()).unwrap();
        assert_eq!(show_uuid(&id), text);
        for bad in ["", &text[1..], "00112233-4455-6677-8899-aabbccddeefg", "é"] {
            assert_eq!(parse_uuid(bad.as_bytes()), None);
        }
        assert_eq!(parse_hex(b"00fF"), Some(vec![0, 255]));
        assert_eq!(parse_hex(b""), Some(vec![]));
        assert_eq!((parse_hex(b"0"), parse_hex(b"0x")), (None, None));
    }

    #[test]
    fn forms_have_names() {
        for base in [Base::Date, Base::Time, Base::Uuid] {
            for f in Form::all(base) {
                assert_eq!(Form::named(base, &f.name()), Some(f));
            }
        }
    }
}
