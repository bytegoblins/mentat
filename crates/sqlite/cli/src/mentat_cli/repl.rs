// Copyright 2017-2018 Mozilla
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

// This REPL's display-only query timing uses the `time` crate's `Instant`/
// `Duration` (still shipped; the crate only nudges toward `std::time`).
#![allow(deprecated)]

use std::collections::HashMap;
use std::io::Write;
use std::sync::LazyLock;

use anyhow::Error;

use tabwriter::TabWriter;

use nu_ansi_term::Style;

use time::{Duration, Instant};

use core_traits::{Binding, StructuredMap, TypedValue};

use edn::query::Variable;
use mentat_core::{HasSchema, Keyword, TxReport};
use mentat_query_algebrizer::{QueryInputs, TemporalBound};
use mentat_query_projector::{QueryOutput, QueryResults};
use mentat_transaction::options::options_from_json;
use mentat_transaction::query::QueryExplanation;
use mentat_turso::{TursoConn, TursoStore};

use crate::command_parser::{AutoIndex, CacheDirection, Command};

use crate::command_parser::{
    split_query, COMMAND_CACHE, COMMAND_EVAL, COMMAND_EXIT_LONG, COMMAND_EXIT_SHORT, COMMAND_HELP,
    COMMAND_IMPORT_LONG, COMMAND_OPEN, COMMAND_PULL, COMMAND_QUERY_EXPLAIN_ANALYZE_LONG,
    COMMAND_QUERY_EXPLAIN_ANALYZE_SHORT, COMMAND_QUERY_EXPLAIN_LONG, COMMAND_QUERY_EXPLAIN_SHORT,
    COMMAND_QUERY_LONG, COMMAND_QUERY_PREPARED_LONG, COMMAND_QUERY_SHORT, COMMAND_SCHEMA,
    COMMAND_TIMER_LONG, COMMAND_TRANSACT_LONG, COMMAND_TRANSACT_SHORT, COMMAND_TUNE,
};

use crate::input::InputReader;
use crate::input::InputResult::{Empty, Eof, MetaCommand, More};

static HELP_COMMANDS: LazyLock<Vec<(&'static str, &'static str)>> = LazyLock::new(|| {
    vec![
        (COMMAND_HELP, "Show this message."),

        (COMMAND_EXIT_LONG, "Close the current database and exit the REPL."),
        (COMMAND_EXIT_SHORT, "Shortcut for `.exit`. Close the current database and exit the REPL."),

        (COMMAND_OPEN, "Open a database at path."),

        (COMMAND_SCHEMA, "Output the schema for the current open database."),

        (COMMAND_IMPORT_LONG, "Transact the contents of a file against the current open database."),

        (COMMAND_QUERY_LONG, "Execute a query against the current open database. An optional JSON options object may follow the query, as for SQL edn_q: {\"inputs\": [...], \"asOf\": T, \"since\": T}."),
        (COMMAND_QUERY_SHORT, "Shortcut for `.query`. Execute a query against the current open database."),

        (COMMAND_PULL, "Pull an entity. Usage: `.pull [*] 65536` or `.pull [:person/name] :some/ident`."),

        (COMMAND_EVAL, "Evaluate a mino script against the open database. Not yet available on the Turso store."),

        (COMMAND_TUNE, "Index tuning (`.tune`, `.tune!`, `.tune off|schema|adaptive`). Not yet available on the Turso store."),

        (COMMAND_QUERY_PREPARED_LONG, "Prepare a query, then run it, timed. Not yet available on the Turso store."),

        (COMMAND_TRANSACT_LONG, "Execute a transact against the current open database."),
        (COMMAND_TRANSACT_SHORT, "Shortcut for `.transact`. Execute a transact against the current open database."),

        (COMMAND_QUERY_EXPLAIN_LONG, "Show the SQL a query compiles to, its arguments, and the engine's query plan. Takes the same JSON options as `.query`."),
        (COMMAND_QUERY_EXPLAIN_SHORT, "Shortcut for `.explain_query`."),
        (COMMAND_QUERY_EXPLAIN_ANALYZE_LONG, "`.explain_query`, then run the SQL once: its time, row count and the engine's counters (rows read, b-tree seeks, full-scan steps, sorts)."),
        (COMMAND_QUERY_EXPLAIN_ANALYZE_SHORT, "Shortcut for `.explain_analyze`."),

        (COMMAND_TIMER_LONG, "Enable or disable timing of query and transact operations."),

        (COMMAND_CACHE, "Cache an attribute (`.cache :foo/bar reverse`). Not yet available on the Turso store."),
    ]
});

fn eprint_out(s: &str) {
    eprint!("{}", crate::GREEN.paint(s));
}

fn parse_namespaced_keyword(input: &str) -> Option<Keyword> {
    let splits = [':', '/'];
    let mut i = input.split(&splits[..]);
    match (i.next(), i.next(), i.next(), i.next()) {
        (Some(""), Some(namespace), Some(name), None) => Some(Keyword::namespaced(namespace, name)),
        _ => None,
    }
}

fn format_time(duration: Duration) {
    let m_nanos = duration.whole_nanoseconds();
    if let Some(nanos) = Some(m_nanos) {
        if nanos < 1_000 {
            eprintln!("{}ns", Style::new().bold().paint(nanos.to_string()));
            return;
        }
    }

    let m_micros = duration.whole_microseconds();
    if let Some(micros) = Some(m_micros) {
        if micros < 1_000 {
            eprintln!("{}µs", Style::new().bold().paint(micros.to_string()));
            return;
        }

        if micros < 1_000_000 {
            // Print as millis.
            let millis = (micros as f64) / 1000f64;
            eprintln!("{}ms", Style::new().bold().paint(millis.to_string()));
            return;
        }
    }

    let millis = duration.whole_milliseconds();
    let seconds = (millis as f64) / 1000f64;
    eprintln!("{}s", Style::new().bold().paint(seconds.to_string()));
}

/// Executes input and maintains state of persistent items.
pub struct Repl {
    input_reader: InputReader,
    path: String,
    store: TursoStore,
    timer_on: bool,
    /// Commands that failed (batch mode exits non-zero if any did).
    pub errors: usize,
}

/// Print an error and count it.
macro_rules! fail {
    ($self:ident, $($arg:tt)*) => {{
        eprintln!($($arg)*);
        $self.errors += 1;
    }};
}

/// A command the Turso store can't run yet (see TODO.md §3.5).
macro_rules! unavailable {
    ($self:ident, $cmd:expr) => {
        fail!($self, ".{} is not available on the Turso store yet", $cmd)
    };
}

impl Repl {
    pub fn db_name(&self) -> String {
        if self.path.is_empty() {
            "in-memory db".to_string()
        } else {
            self.path.clone()
        }
    }

    /// Constructs a new `Repl`.
    pub fn new(tty: bool) -> Result<Repl, String> {
        Self::with_reader(tty, None)
    }

    /// A `Repl` that reads `input` (batch mode: no prompts, no TTY) instead
    /// of stdin, if given.
    pub fn with_reader(
        tty: bool,
        input: Option<Box<dyn std::io::BufRead>>,
    ) -> Result<Repl, String> {
        let batch = input.is_some();
        let mut input_reader = InputReader::new(tty && !batch)?;
        if let Some(input) = input {
            input_reader.set_source(input);
        }

        let store = TursoStore::open_in_memory().map_err(|e| e.to_string())?;
        Ok(Repl {
            input_reader,
            path: "".to_string(),
            store,
            timer_on: false,
            errors: 0,
        })
    }

    /// Runs the REPL: the startup commands (echoed if `echo`), then input
    /// until EOF.
    pub fn run(&mut self, startup_commands: Option<Vec<Command>>, echo: bool) {
        if let Some(cmds) = startup_commands {
            for command in cmds.iter() {
                if echo {
                    println!("{}", command.output());
                }
                self.handle_command(command.clone());
            }
        }

        loop {
            let res = self.input_reader.read_input();

            match res {
                Ok(MetaCommand(cmd)) => {
                    debug!("read command: {:?}", cmd);
                    if !self.handle_command(cmd) {
                        break;
                    }
                }
                Ok(Empty) | Ok(More) => (),
                Ok(Eof) => {
                    if self.input_reader.is_tty() {
                        println!();
                    }
                    if self.input_reader.has_pending() {
                        fail!(self, "Incomplete command at end of input");
                    }
                    break;
                }
                Err(e) => fail!(self, "{}", e),
            }
        }

        self.input_reader.save_history();
    }

    fn cache(&mut self, attr: String, _direction: CacheDirection) {
        if parse_namespaced_keyword(attr.as_str()).is_none() {
            return fail!(self, "Invalid attribute {}", attr);
        }
        unavailable!(self, COMMAND_CACHE);
    }

    /// Runs a single command input.
    fn handle_command(&mut self, cmd: Command) -> bool {
        let should_print_times = self.timer_on && cmd.is_timed();

        let start = Instant::now();
        let mut end: Option<Instant> = None;

        match cmd {
            Command::Cache(attr, direction) => {
                self.cache(attr, direction);
            }
            Command::Close => {
                self.close();
            }
            Command::Exit => {
                eprintln!("Exiting…");
                return false;
            }
            Command::Help(args) => {
                self.help_command(args);
            }
            Command::Import(path) => {
                self.execute_import(path);
            }
            Command::Open(db) => {
                match self.open(db) {
                    Ok(_) => println!("Database {:?} opened", self.db_name()),
                    Err(e) => fail!(self, "{}", e),
                };
            }
            Command::Eval(src) => self.eval(&src),
            Command::Pull(pattern, entity) => self.pull(&pattern, &entity),
            Command::Tune(mode, apply) => self.tune(mode, apply),
            Command::OpenEncrypted(_, _) => {
                fail!(
                    self,
                    "encrypted databases are not supported on the Turso store yet"
                );
            }
            Command::Query(query) => {
                let r = self.query(&query).and_then(|o| {
                    end = Some(Instant::now());
                    self.print_results(o)
                });
                if let Err(err) = r {
                    fail!(self, "{}.", err);
                }
            }
            Command::QueryExplain(args, analyze) => {
                if let Err(err) = self.explain(&args, analyze) {
                    fail!(self, "{}.", err);
                }
            }
            Command::QueryPrepared(_) => unavailable!(self, COMMAND_QUERY_PREPARED_LONG),
            Command::Schema => {
                match self.store.schema().to_edn_value().to_pretty(120) {
                    Ok(s) => println!("{}", s),
                    Err(e) => fail!(self, "{}", e),
                };
            }

            Command::Timer(on) => {
                self.toggle_timer(on);
            }
            Command::Transact(transaction) => {
                self.execute_transact(transaction);
            }
        }

        let end = end.unwrap_or_else(Instant::now);
        if should_print_times {
            eprint_out("Run time");
            eprint!(": ");
            format_time(end - start);
        }

        true
    }

    /// `.q QUERY [OPTIONS]`: the options are edn_q's JSON, via the shared
    /// `options_from_json`.
    fn query(&mut self, args: &str) -> Result<QueryOutput, Error> {
        let (query, inputs, temporal) = self.query_and_options(args)?;
        Ok(self.store.q_temporal(query, inputs, temporal)?)
    }

    fn query_and_options<'a>(
        &self,
        args: &'a str,
    ) -> Result<(&'a str, QueryInputs, Option<TemporalBound>), Error> {
        let (query, opts) = split_query(args).unwrap_or((args, ""));
        let opts: serde_json::Value = if opts.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(opts).map_err(|e| anyhow::anyhow!("options are not JSON: {e}"))?
        };
        let (inputs, temporal) = options_from_json(self.store.schema(), query, &opts)?;
        Ok((query, inputs, temporal))
    }

    /// `.explain_query` / `.explain_analyze`: the generated SQL and its
    /// arguments, the engine's plan as a tree (as the sqlite3 shell draws
    /// `EXPLAIN QUERY PLAN`), and with `analyze` one run's time and counters.
    fn explain(&mut self, args: &str, analyze: bool) -> Result<(), Error> {
        let (query, inputs, temporal) = self.query_and_options(args)?;
        match self.store.q_explain(query, inputs, temporal, analyze)? {
            QueryExplanation::KnownConstant => println!("Query is known constant: no SQL to run."),
            QueryExplanation::KnownEmpty(why) => {
                println!("Query is known empty, no SQL to run: {why:?}")
            }
            QueryExplanation::ExecutionPlan {
                query,
                steps,
                analysis,
            } => {
                println!("SQL: {}", query.sql);
                for (name, value) in &query.args {
                    println!("  {name} = {:?}", **value);
                }
                println!("Plan:");
                // `order` is EXPLAIN QUERY PLAN's `parent` column.
                let mut depth: HashMap<i32, usize> = HashMap::new();
                for step in &steps {
                    let d = depth.get(&step.order).map_or(0, |d| d + 1);
                    depth.insert(step.select_id, d);
                    println!("  {}{}", "  ".repeat(d), step.detail);
                }
                if let Some(a) = analysis {
                    println!(
                        "Run: {} rows in {:.3} ms (SQL only, no projection)",
                        a.stats.rows,
                        a.elapsed.as_secs_f64() * 1e3
                    );
                    if !a.stats.counters.is_empty() {
                        let counters: Vec<String> = a
                            .stats
                            .counters
                            .iter()
                            .map(|(name, n)| format!("{name}={n}"))
                            .collect();
                        println!("  {}", counters.join(" "));
                    }
                }
            }
        }
        Ok(())
    }

    fn pull(&mut self, pattern: &str, entity: &str) {
        let eid = match entity.parse::<i64>() {
            Ok(e) => Some(e),
            Err(_) => parse_namespaced_keyword(entity)
                .and_then(|k| self.store.schema().get_entid(&k))
                .map(|e| e.0),
        };
        let Some(eid) = eid else {
            return fail!(self, "Unknown entity {}", entity);
        };
        let query = format!("[:find (pull ?e {pattern}) . :in ?e :where [?e _ _]]");
        let inputs = QueryInputs::with_value_sequence(vec![(
            Variable::from_valid_name("?e"),
            TypedValue::Ref(eid),
        )]);
        match self.store.q_once(&query, inputs) {
            Ok(o) => match o.results {
                QueryResults::Scalar(Some(b)) => println!("{}", self.binding_as_string(&b)),
                _ => println!("{{}}"),
            },
            Err(e) => fail!(self, "{}", e),
        }
    }

    // The mino interpreter runs on the rusqlite store only.
    fn eval(&mut self, _src: &str) {
        unavailable!(self, COMMAND_EVAL);
    }

    fn tune(&mut self, _mode: Option<AutoIndex>, _apply: bool) {
        unavailable!(self, COMMAND_TUNE);
    }

    fn execute_import<T>(&mut self, path: T)
    where
        T: Into<String>,
    {
        use std::io::Read;
        let path = path.into();
        let mut content: String = "".to_string();
        match ::std::fs::File::open(path.clone()).and_then(|mut f| f.read_to_string(&mut content)) {
            Ok(_) => self.execute_transact(content),
            Err(e) => fail!(self, "Error reading file {}: {}", path, e),
        }
    }

    /// Open the store at `path` (`""`: a new in-memory store), creating it
    /// if the file is empty.
    fn open<T>(&mut self, path: T) -> Result<(), Error>
    where
        T: Into<String>,
    {
        let path = path.into();
        if self.path.is_empty() || path != self.path {
            // A store written by the old SQLite (rusqlite) backend fails
            // here: Turso can't load its FTS4 table.
            let next = TursoConn::open(&path)
                .map_err(Error::from)
                .and_then(|c| Ok(TursoStore::open(c)?))
                .map_err(|e| {
                    let hint = if e.to_string().contains("FTS4") {
                        "; stores made by the SQLite backend aren't readable by Turso"
                    } else {
                        ""
                    };
                    anyhow::anyhow!("can't open {path:?}: {e}{hint}")
                })?;
            self.path = path;
            self.store = next;
        }
        Ok(())
    }

    // Close the current store by opening a new in-memory store in its place.
    fn close(&mut self) {
        let old_db_name = self.db_name();
        match self.open("") {
            Ok(_) => println!("Database {:?} closed.", old_db_name),
            Err(e) => eprintln!("{}", e),
        };
    }

    fn toggle_timer(&mut self, on: bool) {
        self.timer_on = on;
    }

    fn help_command(&self, args: Vec<String>) {
        let stdout = ::std::io::stdout();
        let mut output = TabWriter::new(stdout.lock());
        if args.is_empty() {
            for &(cmd, msg) in HELP_COMMANDS.iter() {
                write!(output, ".{}\t", cmd).unwrap();
                writeln!(output, "{}", msg).unwrap();
            }
        } else {
            for mut arg in args {
                if arg.starts_with('.') {
                    arg.remove(0);
                }
                if let Some(&(cmd, msg)) = HELP_COMMANDS.iter().find(|&&(c, _)| c == arg.as_str()) {
                    write!(output, ".{}\t", cmd).unwrap();
                    writeln!(output, "{}", msg).unwrap();
                } else {
                    eprintln!("Unrecognised command {}", arg);
                    return;
                }
            }
        }
        writeln!(output).unwrap();
        output.flush().unwrap();
    }

    fn print_results(&self, query_output: QueryOutput) -> Result<(), Error> {
        let stdout = ::std::io::stdout();
        let mut output = TabWriter::new(stdout.lock());

        // Print the column headers.
        for e in query_output.spec.columns() {
            write!(output, "| {}\t", e)?;
        }
        writeln!(output, "|")?;
        for _ in 0..query_output.spec.expected_column_count() {
            write!(output, "---\t")?;
        }
        writeln!(output)?;

        match query_output.results {
            QueryResults::Scalar(v) => {
                if let Some(val) = v {
                    writeln!(output, "| {}\t |", &self.binding_as_string(&val))?;
                }
            }

            QueryResults::Tuple(vv) => {
                if let Some(vals) = vv {
                    for val in vals {
                        write!(output, "| {}\t", self.binding_as_string(&val))?;
                    }
                    writeln!(output, "|")?;
                }
            }

            QueryResults::Coll(vv) => {
                for val in vv {
                    writeln!(output, "| {}\t|", self.binding_as_string(&val))?;
                }
            }

            QueryResults::Rel(vvv) => {
                for vv in vvv {
                    for v in vv {
                        write!(output, "| {}\t", self.binding_as_string(&v))?;
                    }
                    writeln!(output, "|")?;
                }
            }
        }
        for _ in 0..query_output.spec.expected_column_count() {
            write!(output, "---\t")?;
        }
        writeln!(output)?;
        output.flush()?;
        Ok(())
    }

    pub fn execute_transact(&mut self, transaction: String) {
        match self.transact(transaction) {
            Result::Ok(report) => println!("{:?}", report),
            Result::Err(err) => fail!(self, "Error: {}.", err),
        }
    }

    // No transaction functions (`:db/fn`): they run in mino, which needs the
    // rusqlite store.
    fn transact(&mut self, transaction: String) -> Result<TxReport, Error> {
        Ok(self.store.transact(&transaction)?)
    }

    fn binding_as_string(&self, value: &Binding) -> String {
        use self::Binding::*;
        match value {
            Scalar(ref v) => self.value_as_string(v),
            Map(ref v) => self.map_as_string(v),
            Vec(ref v) => self.vec_as_string(v),
        }
    }

    fn vec_as_string(&self, value: &[Binding]) -> String {
        let mut out: String = "[".to_string();
        let vals: Vec<String> = value.iter().map(|v| self.binding_as_string(v)).collect();

        out.push_str(vals.join(", ").as_str());
        out.push(']');
        out
    }

    fn map_as_string(&self, value: &StructuredMap) -> String {
        let mut out: String = "{".to_string();
        let mut first = true;
        for (k, v) in value.0.iter() {
            if !first {
                out.push(' ');
            }
            first = false;
            out.push_str(&k.to_string());
            out.push(' ');
            out.push_str(self.binding_as_string(v).as_str());
        }
        out.push('}');
        out
    }

    fn value_as_string(&self, value: &TypedValue) -> String {
        use self::TypedValue::*;
        match value {
            Boolean(b) => {
                if *b {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            }
            Double(d) => format!("{}", d),
            Instant(ref i) => format!("{}", i),
            Keyword(ref k) => format!("{}", k),
            Long(l) => format!("{}", l),
            Ref(r) => format!("{}", r),
            String(ref s) => format!("{:?}", s.to_string()),
            Uuid(ref u) => format!("{}", u),
            Bytes(b) => format!("#bytes {:?}", b.to_vec()),
        }
    }
}
