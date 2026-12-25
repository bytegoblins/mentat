//! A trial: what a solver can say about the rules and constraints of a program. It needs Z3, an
//! external program, which nothing else here does. See `docs/research_notes/smt-trial.md`.
//!
//! ```text
//! Z3=/path/to/z3 cargo run --example smt -- FILE.dl…
//! ```
//!
//! With `SCRIPTS=1`, it shows what it would ask.

#![allow(clippy::print_stdout)]

use std::error::Error;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Instant;

use mentat_datalog::smt::{Question, What};
use mentat_datalog::Db;
use mentat_turso_conn::TursoConn;

fn main() -> Result<(), Box<dyn Error>> {
    let z3 = std::env::var("Z3").map_err(|_| "set Z3 to the path of the program")?;
    for file in std::env::args().skip(1) {
        let mut db = Db::open(TursoConn::open(":memory:")?)?;
        db.run(&std::fs::read_to_string(&file)?)?;
        let start = Instant::now();
        let all = db.smt();
        if std::env::var("SCRIPTS").is_ok() {
            for q in &all {
                println!(
                    "; {:?} {}\n{}",
                    q.what,
                    q.about.replace('\n', " "),
                    q.script
                );
            }
            continue;
        }
        let says = ask(&z3, &all)?;
        let (mut never, mut unknown) = (Vec::new(), 0);
        for (q, says) in all.iter().zip(&says) {
            unknown += usize::from(says == "unknown");
            // It has said so already.
            if says != "unsat" || never.contains(&&q.about) {
                continue;
            }
            println!(
                "{} {}",
                q.about,
                match q.what {
                    What::Match => "can never have a match",
                    What::New => "has no match that another constraint doesn't forbid",
                    What::Row => "can't have any rows",
                }
            );
            never.push(&q.about);
        }
        let ms = start.elapsed().as_millis();
        println!(
            "{file}: {} questions, {unknown} unknown, {ms} ms",
            all.len()
        );
    }
    Ok(())
}

/// "unsat" if there is no way to match it, else "sat", or "unknown" if that may be so.
fn ask(z3: &str, all: &[Question]) -> Result<Vec<String>, Box<dyn Error>> {
    let mut run = Command::new(z3)
        .args(["-in", "-t:2000", "-memory:2000"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut to = run.stdin.take().ok_or("no input")?;
    let text: String = all.iter().map(|q| q.script.as_str()).collect();
    let writer = std::thread::spawn(move || to.write_all(text.as_bytes()));
    let out = run.wait_with_output()?;
    writer.join().map_err(|_| "can't write")??;
    let text = String::from_utf8(out.stdout)?;
    let ways: Vec<usize> = all.iter().map(|q| q.ways).collect();
    let says = answers(&text, &ways).map_err(|(i, e)| match all.get(i) {
        Some(q) => format!("{}: {e}\n{}", q.about, q.script),
        None => e,
    })?;
    if !out.status.success() {
        return Err(format!("the solver failed: {}", out.status).into());
    }
    Ok(says.into_iter().map(str::to_string).collect())
}

/// One answer for each question, from one line for each of its ways. Nothing may be missing, or
/// "it didn't say" would become "it can't be". An error comes with the question it is about.
fn answers(text: &str, ways: &[usize]) -> Result<Vec<&'static str>, (usize, String)> {
    let mut lines = text.lines();
    let mut says = Vec::new();
    for (i, n) in ways.iter().enumerate() {
        // Without a way there is nothing that it could have ruled out.
        let mut one = if *n == 0 { "unknown" } else { "unsat" };
        for _ in 0..*n {
            match lines.next() {
                Some("unsat") => {}
                Some("sat") => one = "sat",
                Some("unknown") if one == "sat" => {}
                Some("unknown") => one = "unknown",
                Some(e) => return Err((i, format!("the solver says {e:?}"))),
                None => return Err((i, "the solver didn't answer".into())),
            }
        }
        says.push(one);
    }
    match lines.next() {
        Some(e) => Err((
            ways.len(),
            format!("the solver says more than was asked: {e:?}"),
        )),
        None => Ok(says),
    }
}

#[test]
fn only_whole_answers_count() {
    assert_eq!(
        answers(
            "unsat\nsat\nunknown\nunsat\nunsat\nunknown\n",
            &[1, 2, 2, 0, 1]
        ),
        Ok(vec!["unsat", "sat", "unsat", "unknown", "unknown"])
    );
    for (text, at) in [
        ("", 0),
        ("unsat\n", 1),
        ("unsat\nunsat\n", 1),
        ("unsat\nunsat\nuns", 1),
        ("unsat\nnotsat\nunsat\n", 1),
        ("(error \"line 3\")\nunsat\nunsat\n", 0),
        ("unsat\n\nunsat\n", 1),
        ("unsat\nunsat\nunsat\nunsat\n", 2),
    ] {
        assert_eq!(answers(text, &[1, 2]).unwrap_err().0, at, "{text:?}");
    }
}
