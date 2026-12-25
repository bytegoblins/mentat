// Copyright 2026 the Mentat authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software distributed
// under the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR
// CONDITIONS OF ANY KIND, either express or implied. See the License for the
// specific language governing permissions and limitations under the License.

//! Puts the state on the screen.

use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block as Frames, Paragraph};
use ratatui::Frame;

use super::app::{App, Scroll};
use super::block::{part, View};
use super::input::shown;

const DIM: Style = Style::new().add_modifier(Modifier::DIM);

/// Too narrow for a list next to the answers.
const NARROW: u16 = 70;

pub fn draw(app: &mut App, f: &mut Frame) {
    let most = (f.area().height / 2).max(3);
    let lines = app.input.text.split('\n').take(most as usize).count() as u16;
    let [top, input, status] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(lines.saturating_add(2).min(most)),
        Constraint::Length(1),
    ])
    .areas(f.area());
    let list = match f.area().width >= NARROW && !app.rels.is_empty() || app.chosen.is_some() {
        true => (f.area().width / 4).clamp(16, 40),
        false => 0,
    };
    let [side, out] = Layout::horizontal([Constraint::Length(list), Constraint::Min(0)]).areas(top);
    rels(app, f, side);
    output(app, f, out);
    typing(app, f, input);
    let name = Span::styled(format!(" {} ", app.name), DIM);
    f.render_widget(Line::from(vec![name, app.status().into()]), status);
}

fn rels(app: &App, f: &mut Frame, area: Rect) {
    if area.is_empty() {
        return;
    }
    let mut lines = Vec::new();
    let mut first = 0;
    for (i, r) in app.rels.iter().enumerate() {
        let on = app.chosen == Some(i);
        let start = lines.len();
        let mut style = Style::new().add_modifier(Modifier::BOLD);
        if on {
            style = style.add_modifier(Modifier::REVERSED);
        }
        let rules = if r.derived { " (rules)" } else { "" };
        lines.push(Line::from(vec![
            Span::styled(r.name.clone(), style),
            Span::styled(rules, DIM),
        ]));
        let columns = r.columns.iter().filter(|_| !r.derived);
        lines.extend(columns.map(|(name, ty)| Line::styled(format!("  {name}: {ty}"), DIM)));
        if on {
            // All of the chosen one, or its start if it is longer than that.
            let room = area.height.saturating_sub(2) as usize;
            first = lines.len().saturating_sub(room).min(start);
        }
    }
    let lines: Vec<Line> = lines.into_iter().skip(first).collect();
    let border = border(app.chosen.is_some());
    let frame = Frames::bordered().title("Relations").border_style(border);
    f.render_widget(Paragraph::new(lines).block(frame), area);
}

fn border(active: bool) -> Style {
    match active {
        true => Style::new().fg(Color::Cyan),
        false => DIM,
    }
}

fn output(app: &mut App, f: &mut Frame, area: Rect) {
    let frame = Frames::bordered().border_style(DIM);
    let inside = frame.inner(area);
    let (width, room) = (inside.width as usize, inside.height as usize);
    app.page = room;
    let heights: Vec<usize> = app.blocks.iter().map(|b| b.height(width)).collect();
    let total: usize = heights.iter().sum();
    let last = total.saturating_sub(room);
    let from = match app.scroll {
        Scroll::Line(n) => n.min(last),
        Scroll::Block(i) => heights.iter().take(i).sum::<usize>().min(last),
        Scroll::End => last,
    };
    app.scroll = Scroll::Line(from);
    let view = View {
        width,
        left: app.left,
        full: app.full,
    };
    let mut lines: Vec<Line> = Vec::new();
    let mut start = 0;
    for (b, h) in app.blocks.iter().zip(heights) {
        let missing = room - lines.len();
        if missing == 0 {
            break;
        }
        if start + h > from {
            let skip = from.saturating_sub(start);
            let mut new = b.lines(skip, missing, &view);
            if let (Some(l), Some(names)) = (new.first_mut(), b.header(skip, &view)) {
                *l = names;
            }
            lines.extend(new);
        }
        start += h;
    }
    let mut frame = frame;
    if total > room {
        let title = format!(" {}-{} of {total} ", from + 1, (from + room).min(total));
        frame = frame.title_bottom(Line::from(title).right_aligned());
    }
    f.render_widget(Paragraph::new(lines).block(frame), area);
}

fn typing(app: &App, f: &mut Frame, area: Rect) {
    let active = app.chosen.is_none();
    let frame = Frames::bordered().border_style(border(active));
    let inside = frame.inner(area);
    let (line, col) = app.input.place();
    let now = app.input.text.split('\n').nth(line).unwrap_or("");
    let x: usize = now.chars().take(col).map(|c| shown(c).1).sum();
    let left = x.saturating_sub(inside.width.saturating_sub(1) as usize);
    let above = line.saturating_sub(inside.height.saturating_sub(1) as usize);
    let lines = app.input.text.split('\n').skip(above);
    let lines: Vec<Line> = lines
        .take(inside.height as usize)
        .map(|l| Line::raw(part(l, left, inside.width as usize)))
        .collect();
    let text = Paragraph::new(lines).block(frame);
    f.render_widget(text, area);
    if active && !inside.is_empty() {
        f.set_cursor_position(Position {
            x: inside.x + (x - left) as u16,
            y: inside.y + (line - above) as u16,
        });
    }
}
