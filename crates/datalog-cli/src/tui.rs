// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! The terminal interface.

mod app;
mod block;
mod draw;
mod input;
mod worker;

use std::io::stdout;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event};
use ratatui::crossterm::execute;
use ratatui::DefaultTerminal;

use app::{Action, App};
use worker::Worker;

/// The terminal is as before, for the message. Don't draw on it any more.
static PANICKED: AtomicBool = AtomicBool::new(false);

const STOPPED: &str = "the engine stopped working; what wasn't finished isn't kept";

pub fn run(path: &str) -> Result<(), String> {
    let worker = Worker::start(path)?;
    let terminal = ratatui::try_init().map_err(|e| format!("the terminal: {e}"))?;
    let _ = execute!(stdout(), EnableBracketedPaste);
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICKED.store(true, Ordering::SeqCst);
        let _ = execute!(stdout(), DisableBracketedPaste);
        before(info);
    }));
    let mut app = App::new(path);
    let out = looped(terminal, &mut app, &worker);
    if !PANICKED.load(Ordering::SeqCst) {
        let _ = execute!(stdout(), DisableBracketedPaste);
        ratatui::restore();
    }
    // What still runs is undone. If it can't be stopped, it isn't kept either: the file has
    // only what was finished.
    let until = Instant::now() + Duration::from_secs(1);
    while app.busy.is_some() && Instant::now() < until {
        worker.stopper.stop();
        match worker.replies.recv_timeout(Duration::from_millis(20)) {
            Ok(r) => app.reply(r),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    if app.busy.is_none() {
        worker.finish();
    }
    out
}

fn looped(mut terminal: DefaultTerminal, app: &mut App, worker: &Worker) -> Result<(), String> {
    let broken = |e: std::io::Error| format!("the terminal: {e}");
    let mut changed = true;
    loop {
        match worker.replies.try_recv() {
            Ok(r) => {
                app.reply(r);
                changed = true;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return Err(STOPPED.into()),
        }
        if PANICKED.load(Ordering::SeqCst) {
            return Err(STOPPED.into());
        }
        if app.stopping() {
            worker.stopper.stop();
        }
        // While something runs, the time changes too.
        if changed || app.busy.is_some() {
            terminal.draw(|f| draw::draw(app, f)).map_err(broken)?;
            changed = false;
        }
        // An answer has to wait for this, so not for long.
        let wait = if app.busy.is_some() { 20 } else { 100 };
        if !event::poll(Duration::from_millis(wait)).map_err(broken)? {
            continue;
        }
        changed = true;
        let action = match event::read().map_err(broken)? {
            Event::Key(k) => app.key(k),
            Event::Paste(text) => {
                app.paste(&text);
                None
            }
            _ => None,
        };
        match action {
            None => {}
            Some(Action::Quit) => return Ok(()),
            Some(Action::Stop) => {
                if let Some(b) = &mut app.busy {
                    b.stopping = true;
                }
            }
            Some(Action::Do(task)) => {
                if !worker.send(task) {
                    return Err(STOPPED.into());
                }
            }
        }
    }
}
