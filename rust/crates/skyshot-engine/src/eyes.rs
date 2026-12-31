//! Reads the UI as a numbered list of controls through the system's accessibility service:
//! UI Automation on Windows, AXUIElement on macOS, AT-SPI on Linux.
//!
//! The live elements are kept so a click re-checks where its target is
//! *now*, not where it was when the model looked.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Duration;


use crate::sys::eyes::Backend;
use crate::win::Rect;

pub const MAX_ELEMENTS: usize = 140;
/// Controls found by name are numbered from here, clear of the list the model has.
const FOUND_FROM: u32 = 10_000;
const MAX_TEXT: usize = 100;
/// What's on the page but scrolled out of view: this many controls, and this much text.
const MAX_AWAY: usize = 50;
const MAX_AWAY_TEXT: usize = 3000;
/// Tables have room of their own: a spreadsheet's toolbar would leave none for them.
const MAX_CELLS: usize = 1500;
/// The rows out of view: this many letters.
const MAX_AWAY_CELLS: usize = 9000;

#[derive(Debug, Clone, Default)]
pub struct El {
    pub id: u32,
    pub kind: String,
    pub name: String,
    pub value: String,
    pub rect: Rect,
    pub focused: bool,
    pub enabled: bool,
    pub password: bool,
    /// On the page but not in view: -1 is further up, 1 is further down.
    pub away: i8,
    /// There is more next to this one than the list has room for.
    pub more: bool,
}

/// Whether `b` comes right after `a` in the same row of a table.
fn beside(a: &El, b: &El) -> bool {
    let text = |e: &El| matches!(e.kind.as_str(), "DataItem" | "Text");
    text(a) && text(b) && a.away == b.away && b.rect.x > a.rect.x && (a.rect.center().1 - b.rect.center().1).abs() <= 4
}

/// Whether this is a cell of a spreadsheet, which has its place as its name, such as B12.
pub fn has_place(e: &El) -> bool {
    let digits = e.name.trim_start_matches(|c: char| c.is_ascii_uppercase());
    e.kind == "DataItem" && (1..=3).contains(&(e.name.len() - digits.len())) && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// Where each part of a block ends up when it's typed from the cell `start` on.
pub fn cells_from(start: &str, text: &str) -> Vec<(String, String)> {
    let letters = start.trim_end_matches(|c: char| c.is_ascii_digit());
    let Ok(row) = start[letters.len()..].parse::<usize>() else { return Vec::new() };
    let col = letters.bytes().fold(0, |n, b| n * 26 + (b.saturating_sub(b'A') as usize + 1));
    let name = |mut n: usize| {
        let mut s = String::new();
        while n > 0 {
            s.insert(0, (b'A' + ((n - 1) % 26) as u8) as char);
            n = (n - 1) / 26;
        }
        s
    };
    let cells = text.lines().enumerate().flat_map(|(r, l)| l.split('\t').enumerate().map(move |(c, t)| (r, c, t)));
    cells.filter(|(.., t)| !t.is_empty()).map(|(r, c, t)| (format!("{}{}", name(col + c), row + r), t.to_string())).collect()
}

/// The cells in view that don't hold what was typed into them.
pub fn astray_cells(want: &[(String, String)], els: &[El]) -> Vec<String> {
    let number = |s: &str| s.replace([',', ' ', '$', '€', '£', '₹'], "").parse::<f64>().ok();
    let words = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let seen: std::collections::HashMap<&str, &El> = els.iter().filter(|e| has_place(e)).map(|e| (e.name.as_str(), e)).collect();
    want.iter()
        .filter_map(|(at, typed)| {
            let (typed, now) = (words(typed.trim_start_matches('\'')), words(&seen.get(at.as_str())?.value));
            let fine = match (number(&typed), number(&now)) {
                (Some(a), Some(b)) => a == b,
                // The sheet works out a formula, and writes a date or a percentage its own way.
                _ if typed.starts_with(['=', '+', '-']) || typed.starts_with(|c: char| c.is_ascii_digit()) => !now.is_empty(),
                _ => now == typed || typed.chars().count() > 250,
            };
            (!fine && !typed.is_empty()).then(|| format!("{at} has \"{}\", not \"{}\"", clip(&now, 60), clip(&typed, 60)))
        })
        .collect()
}

/// The cells of a spreadsheet, a row at a time, as far as anything is written in it. `None` if
/// this isn't one.
pub fn sheet(els: &[El]) -> Option<Vec<&[El]>> {
    // Q1 and Q2 next to each other are quarters or questions. A1 has B1 beside it.
    let row = |e: &El| e.name.trim_start_matches(|c: char| c.is_ascii_uppercase()).to_string();
    let starts = |r: &[El]| r.windows(2).position(|p| p.iter().all(has_place) && row(&p[0]) == row(&p[1]));
    let all: Vec<&[El]> = rows(els).into_iter().filter_map(|r| starts(r).map(|i| &r[i..])).filter(|r| r.len() > 1).collect();
    let wide = all.iter().filter_map(|r| r.iter().rposition(|e| !e.value.is_empty())).max().map_or(0, |i| i + 1);
    (!all.is_empty()).then(|| all.iter().map(|r| &r[..wide.min(r.len())]).filter(|r| r.iter().any(|e| !e.value.is_empty())).collect())
}

/// The list in pieces: the rows of tables, whole, and everything else by itself.
pub fn rows(els: &[El]) -> Vec<&[El]> {
    let mut out: Vec<&[El]> = Vec::new();
    let mut from = 0;
    while from < els.len() {
        let mut to = from + 1;
        while to < els.len() && beside(&els[to - 1], &els[to]) {
            to += 1;
        }
        // Tiles in a row can be a game. The headings of a table have its cells right below, and a
        // row that is cut off by the edge of the window has them right above.
        let cells = |e: &[El]| e.iter().filter(|e| e.kind == "DataItem").count() >= 2;
        let run = &els[from..to];
        let heads = || els.get(to..).is_some_and(|e| e.len() >= 2 && cells(&e[..2]) && beside(&e[0], &e[1]) && e[0].away == run[0].away && (0..90).contains(&(e[0].rect.y - run[0].rect.y)));
        let follows = || out.last().is_some_and(|r| r.len() == run.len() && (r[0].rect.x - run[0].rect.x).abs() < 30 && (0..90).contains(&(run[0].rect.y - r[0].rect.y)));
        if run.len() >= 3 && (cells(run) || heads() || follows()) {
            out.push(run);
        } else {
            out.extend(run.chunks(1));
        }
        from = to;
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct Located {
    pub el: El,
    pub offscreen: bool,
}

enum Req {
    Snap { roots: Vec<isize>, area: Rect, text: bool, tx: Sender<Vec<El>> },
    Find { roots: Vec<isize>, area: Rect, want: Want, tx: Sender<Vec<El>> },
    Reveal { id: u32, tx: Sender<bool> },
    Press { id: u32, tx: Sender<Option<&'static str>> },
    HitTest { id: u32, x: i32, y: i32, tx: Sender<bool> },
    Locate { id: u32, tx: Sender<Option<Located>> },
    At { x: i32, y: i32, tx: Sender<Option<El>> },
    Holds { text: String, tx: Sender<Option<bool>> },
    Typed { tx: Sender<Option<String>> },
    Focused { tx: Sender<Option<El>> },
    Forget,
    Wake(crate::win::Win),
}

pub struct Eyes {
    tx: parking_lot::Mutex<Sender<Req>>,
    busy: Arc<AtomicBool>,
}

impl Default for Eyes {
    fn default() -> Self {
        Self::new()
    }
}

impl Eyes {
    pub fn new() -> Self {
        let (tx, rx) = channel::<Req>();
        let busy = Arc::new(AtomicBool::new(false));
        let flag = busy.clone();
        std::thread::Builder::new()
            .name("skyshot-eyes".into())
            .spawn(move || {
                let Some(eyes) = Backend::new() else { return };
                let mut live = Vec::new();
                let mut numbers = Numbers::default();
                for req in rx {
                    match req {
                        Req::Snap { roots, area, text, tx } => {
                            let mut found = Found::default();
                            eyes.snap(&roots, area, text, &mut found);
                            live = found.list;
                            numbers.give(live.iter_mut().map(|(e, _)| e));
                            // Free before replying, or an immediate second look would be turned away.
                            flag.store(false, SeqCst);
                            let _ = tx.send(live.iter().map(|(e, _)| e.clone()).collect());
                        }
                        Req::Find { roots, area, want, tx } => {
                            let mut found = Found { want: Some(want.clone()), ..Default::default() };
                            eyes.snap(&roots, area, matches!(want, Want::Text(_) | Want::Reading), &mut found);
                            // Next to the list, not instead of it: later lines may still use its numbers.
                            let from = live.last().map_or(0, |(e, _): &(El, _)| e.id).max(FOUND_FROM);
                            let first = live.len();
                            for (i, (mut e, node)) in found.list.into_iter().enumerate() {
                                e.id = from + i as u32 + 1;
                                live.push((e, node));
                            }
                            let _ = tx.send(live[first..].iter().map(|(e, _)| e.clone()).collect());
                        }
                        Req::Forget => numbers = Numbers::default(),
                        #[cfg(any(windows, target_os = "macos"))]
                        Req::Wake(w) => eyes.wake(&w),
                        #[cfg(not(any(windows, target_os = "macos")))]
                        Req::Wake(w) => drop(w),
                        Req::Reveal { id, tx } => {
                            let _ = tx.send(live.iter().find(|(e, _)| e.id == id).is_some_and(|(_, node)| eyes.reveal(node)));
                        }
                        Req::Press { id, tx } => {
                            let _ = tx.send(live.iter().find(|(e, _)| e.id == id).and_then(|(_, node)| eyes.press(node)));
                        }
                        Req::HitTest { id, x, y, tx } => {
                            let _ = tx.send(live.iter().find(|(e, _)| e.id == id).is_none_or(|(_, node)| eyes.hit_test(node, x, y)));
                        }
                        Req::Locate { id, tx } => {
                            let _ = tx.send(live.iter().find(|(e, _)| e.id == id).and_then(|(e, node)| {
                                let (rect, offscreen) = eyes.place(node)?;
                                (rect.w > 0 && rect.h > 0).then(|| Located { el: El { rect, ..e.clone() }, offscreen })
                            }));
                        }
                        Req::At { x, y, tx } => {
                            let _ = tx.send(eyes.at(x, y).map(El::short));
                        }
                        Req::Holds { text, tx } => {
                            let _ = tx.send(eyes.typed().and_then(|v| says(&v, &text)));
                        }
                        Req::Typed { tx } => {
                            let _ = tx.send(eyes.typed());
                        }
                        Req::Focused { tx } => {
                            let _ = tx.send(eyes.focused().map(El::short));
                        }
                    }
                }
            })
            .expect("spawn eyes thread");
        Self { tx: parking_lot::Mutex::new(tx), busy }
    }

    fn ask<T>(&self, timeout: u64, make: impl FnOnce(Sender<T>) -> Req) -> Option<T> {
        let (tx, rx) = channel();
        self.tx.lock().send(make(tx)).ok()?;
        rx.recv_timeout(Duration::from_millis(timeout)).ok()
    }

    /// `None` means the app was too slow to answer; the caller carries on with pixels.
    pub fn snap(&self, roots: Vec<isize>, area: Rect, text: bool) -> Option<Vec<El>> {
        if self.busy.swap(true, SeqCst) {
            return None;
        }
        self.ask(1200, |tx| Req::Snap { roots, area, text, tx })
    }

    /// Starts the numbers over, for a new task.
    pub fn forget(&self) {
        let _ = self.tx.lock().send(Req::Forget);
    }

    /// Has the app get ready to be read, so that it's done by the time there's something to do.
    pub fn wake(&self, w: crate::win::Win) {
        let _ = self.tx.lock().send(Req::Wake(w));
    }

    /// Everything on screen right now that fits `want`. Each can be used with `locate`.
    pub fn find(&self, roots: Vec<isize>, area: Rect, want: Want) -> Vec<El> {
        self.ask(1200, |tx| Req::Find { roots, area, want, tx }).unwrap_or_default()
    }

    pub fn locate(&self, id: u32) -> Option<Located> {
        self.ask(600, |tx| Req::Locate { id, tx }).flatten()
    }

    /// Has the app scroll until this control is in view. `false` if it can't.
    pub fn reveal(&self, id: u32) -> bool {
        self.ask(600, |tx| Req::Reveal { id, tx }).unwrap_or(false)
    }

    /// Programmatically triggers a live element via accessibility action (`Invoke`/`Toggle`/`Select`/`AXPress`).
    pub fn press(&self, id: u32) -> Option<&'static str> {
        self.ask(1200, |tx| Req::Press { id, tx }).flatten()
    }

    /// Checks whether `(x, y)` reaches this live element rather than an occluding popup/window.
    pub fn hit_test(&self, id: u32, x: i32, y: i32) -> bool {
        self.ask(350, |tx| Req::HitTest { id, x, y, tx }).unwrap_or(true)
    }

    pub fn at(&self, x: i32, y: i32) -> Option<El> {
        self.ask(250, |tx| Req::At { x, y, tx }).flatten()
    }

    /// Whether the focused field contains `text`, going by letters and digits only, because
    /// apps add their own spacing and punctuation. `None` if it can't be read.
    pub fn holds(&self, text: &str) -> Option<bool> {
        self.ask(300, |tx| Req::Holds { text: text.into(), tx }).flatten()
    }

    /// What the focused field says now. `None` if it isn't a field, or can't be read.
    pub fn typed(&self) -> Option<String> {
        self.ask(300, |tx| Req::Typed { tx }).flatten()
    }

    pub fn focused(&self) -> Option<El> {
        self.ask(250, |tx| Req::Focused { tx }).flatten()
    }
}

/// Keeps a control's number the same for as long as a task runs, and never gives it to another.
/// Models remember "18 is Archive", and with numbers that start over on every screen they press
/// whatever has that number now.
#[derive(Default)]
struct Numbers {
    given: std::collections::HashMap<(String, String, u32), u32>,
}

impl Numbers {
    fn give<'a>(&mut self, els: impl Iterator<Item = &'a mut El>) {
        // Below the numbers of things found by name.
        if self.given.len() as u32 > FOUND_FROM - 1000 {
            self.given.clear();
        }
        let mut met = std::collections::HashMap::new();
        for e in els {
            let nth = met.entry((e.kind.clone(), e.name.clone())).or_insert(0u32);
            *nth += 1;
            let next = self.given.len() as u32 + 1;
            e.id = *self.given.entry((e.kind.clone(), e.name.clone(), *nth)).or_insert(next);
        }
    }
}

/// Whether a field with this `value` has `text` in it. An empty one may just not be readable.
pub fn says(value: &str, text: &str) -> Option<bool> {
    (!value.is_empty()).then(|| letters(value).contains(&letters(text)))
}

fn letters(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

impl El {
    fn short(mut self) -> Self {
        self.name = clip(&self.name, 80);
        self
    }
}

/// What to look for when only one thing on screen matters.
#[derive(Debug, Clone)]
pub enum Want {
    /// A control with this name, or one that has it in its name.
    Named { name: String, field: bool },
    /// This text, anywhere.
    Text(String),
    /// Everything there is to read, without giving the list new numbers.
    Reading,
}

fn is_field(kind: &str) -> bool {
    matches!(kind, "Edit" | "Document" | "ComboBox" | "Spinner")
}

/// Lower case, single spaces, without the "..." and shortcut that menus add.
fn plain(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    s.split('\t').next().unwrap_or("").trim_end_matches(['…', '.', ':', '*', ' ']).to_string()
}

/// "Save (Ctrl+S)" is still "Save", and "Inbox (3)" is still "Inbox".
fn bare(s: &str) -> &str {
    s.split_once(" (").map_or(s, |(a, _)| a)
}

fn has_words(text: &str, words: &str) -> bool {
    !words.is_empty()
        && text.match_indices(words).any(|(i, _)| {
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() || c >= '\u{1100}');
            edge(text[..i].chars().next_back()) && edge(text[i + words.len()..].chars().next())
        })
}

impl Want {
    fn fits(&self, el: &El) -> bool {
        match self {
            Want::Named { name, field } => (!field || is_field(&el.kind)) && has_words(&plain(&el.name), bare(&plain(name))),
            Want::Text(t) => {
                let t = plain(t);
                !el.password && !t.is_empty() && (plain(&el.name).contains(&t) || plain(&el.value).contains(&t))
            }
            Want::Reading => el.kind == "Text",
        }
    }
}

/// The controls that `name` means, and whether that's certain. A button that only has the
/// name among other words is a guess, since the real one may still be on its way.
pub fn named(els: &[El], name: &str) -> (Vec<El>, bool) {
    let want = plain(name);
    let same = |f: &dyn Fn(&str) -> bool| els.iter().filter(|e| f(&plain(&e.name))).cloned().collect::<Vec<_>>();
    let mut hits = same(&|n| n == want);
    if hits.is_empty() {
        hits = same(&|n| bare(n) == bare(&want));
    }
    let sure = !hits.is_empty();
    if !sure {
        hits = els.to_vec();
    }
    if hits.iter().any(|e| e.enabled) {
        hits.retain(|e| e.enabled);
    }
    // A button and the wrapper around it are one thing: keep the inner one.
    let all = hits.clone();
    hits.retain(|e| !all.iter().any(|o| o.id != e.id && e.rect != o.rect && e.rect.intersect(&o.rect) == Some(o.rect)));
    hits.dedup_by(|a, b| a.rect == b.rect);
    (hits, sure)
}

/// The numbered list being built, with each system's own handle to the live control.
pub struct Found<N> {
    pub list: Vec<(El, N)>,
    want: Option<Want>,
    texts: usize,
    /// Cells that are in a row with others.
    cells: usize,
}

impl<N> Default for Found<N> {
    fn default() -> Self {
        Self { list: Vec::new(), want: None, texts: 0, cells: 0 }
    }
}

impl<N> Found<N> {
    pub fn full(&self) -> bool {
        self.list.len() - self.texts - self.cells >= MAX_ELEMENTS || self.cells >= MAX_CELLS
    }

    /// Whether everything that can be seen is wanted, and not just one thing by name.
    pub fn everything(&self) -> bool {
        matches!(self.want, None | Some(Want::Reading))
    }

    /// Adds what's on the page above and below `view`, nearest first until there's enough of it,
    /// listed in the order it came in.
    pub fn add_away(&mut self, page: Vec<(El, N)>, view: Rect) {
        let end = |r: &Rect| r.y + r.h;
        let mut near: Vec<(i32, usize, El, N)> = page
            .into_iter()
            .enumerate()
            .filter_map(|(i, (mut el, node))| {
                let r = el.rect;
                el.away = if r.y >= end(&view) { 1 } else if end(&r) <= view.y { -1 } else { return None };
                // Sideways out of view is a closed drawer or the next slide, not more of the page.
                let beside = r.x >= view.x + view.w || r.x + r.w <= view.x;
                (!beside).then(|| (if el.away > 0 { r.y - end(&view) } else { view.y - end(&r) }, i, el, node))
            })
            .collect();
        near.sort_by_key(|(far, i, ..)| (*far, *i));
        let (mut controls, mut text, mut cells) = (0, 0, 0);
        let mut before: Option<(El, bool)> = None;
        // Whether some of what's further up, or further down, had no room.
        let mut cut = [false; 2];
        near.retain(|(_, _, el, _)| {
            let keep = 'keep: {
            if el.kind == "DataItem" {
                cells += el.name.len() + el.value.len() + 3;
                // A row is there whole or not at all.
                break 'keep match &before {
                    Some((b, kept)) if beside(b, el) => *kept,
                    _ => cells <= MAX_AWAY_CELLS,
                };
            }
            let part = matches!(el.kind.as_str(), "Text" | "Spinner");
            controls += !part as usize;
            text += if el.kind == "Text" { el.name.len().min(300) } else { 0 };
            if el.kind == "Text" { text <= MAX_AWAY_TEXT } else { controls <= MAX_AWAY }
            };
            cut[(el.away > 0) as usize] |= !keep;
            before = Some((el.clone(), keep));
            keep
        });
        near.sort_by_key(|(_, i, ..)| *i);
        // What's nearest is kept, so what's missing lies beyond the far end.
        if let Some(e) = near.iter_mut().find(|(_, _, e, _)| e.away < 0).filter(|_| cut[0]) {
            e.2.more = true;
        }
        if let Some(e) = near.iter_mut().rev().find(|(_, _, e, _)| e.away > 0).filter(|_| cut[1]) {
            e.2.more = true;
        }
        // Their own allowance, so a long page never costs anything that's in view.
        let mut more = Found::default();
        near.into_iter().for_each(|(_, _, el, node)| more.add(el, node));
        let from = self.list.len() as u32;
        self.list.extend(more.list.into_iter().map(|(el, node)| (El { id: el.id + from, ..el }, node)));
    }

    /// Adds a control if it's worth showing to the model, and numbers it.
    pub fn add(&mut self, mut el: El, node: N) {
        if el.rect.w <= 3 || el.rect.h <= 3 {
            return;
        }
        let cell = el.kind == "DataItem" && self.list.last().is_some_and(|(e, _)| beside(e, &el));
        // The row that was begun is finished.
        if self.full() && !(cell && self.cells < MAX_CELLS + 100) {
            if let Some((e, _)) = self.list.last_mut() {
                e.more = true;
            }
            return;
        }
        if self.want.as_ref().is_some_and(|w| !w.fits(&el)) {
            return;
        }
        // A label is short. Text is there to be read, so it gets more room.
        el.name = clip(&el.name, if el.kind == "Text" { 300 } else { 80 });
        el.value = if el.password || crate::safety::sensitive(&el.name) && !el.value.is_empty() { "(hidden)".into() } else { clip_lines(&el.value, 300) };
        // One digit or letter can be a tile of a game. One dot or bar is decoration.
        if el.kind == "Text" && (!el.name.chars().any(char::is_alphanumeric) && el.name.chars().count() < 2 || self.texts >= MAX_TEXT) {
            return;
        }
        let typed = matches!(el.kind.as_str(), "Edit" | "Document" | "ComboBox");
        if el.name.is_empty() && el.value.is_empty() && !typed {
            return;
        }
        // A link and the text inside it are one target, not two.
        let (x, y) = el.rect.center();
        // In a wide cell the link is only at one end, so that's where to click.
        if el.kind == "Hyperlink" {
            if let Some((cell, at)) = self.list.iter_mut().rev().take(6).find(|(e, _)| e.kind == "DataItem" && e.name == el.name && e.rect.contains(x, y)) {
                (cell.rect, *at) = (el.rect, node);
                return;
            }
        }
        if !typed && self.list.iter().rev().take(6).any(|(e, _)| e.name == el.name && e.rect.contains(x, y)) {
            return;
        }
        if el.value == el.name {
            el.value.clear();
        }
        el.id = self.list.len() as u32 + 1;
        self.texts += (el.kind == "Text") as usize;
        if cell {
            let begins = self.list.len() < 2 || !beside(&self.list[self.list.len() - 2].0, &self.list[self.list.len() - 1].0);
            // The first one of a row was taken for a control until now. A heading may be text.
            self.cells += 1 + (begins && self.list.last().is_some_and(|(e, _)| e.kind == "DataItem")) as usize;
        }
        self.list.push((el, node));
    }
}

/// Like `clip`, but keeps the lines apart, so a list doesn't look like one long line.
fn clip_lines(s: &str, n: usize) -> String {
    let lines: Vec<String> = s.trim().lines().map(|l| clip(l, n)).collect();
    let all = lines.join("\n");
    if all.chars().count() <= n {
        all
    } else {
        all.chars().take(n - 1).chain(['…']).collect()
    }
}

pub fn clip(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= n {
        s
    } else {
        s.chars().take(n - 1).chain(['…']).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_letters_that_got_lost() {
        assert_eq!(says("lena.marsh@e.com", "lena.marsh@example.com"), Some(false));
        assert_eq!((says("+91 555-0177", "91 5550177"), says("", "x")), (Some(true), None));
    }

    #[test]
    fn knows_what_went_into_which_cell() {
        let want = cells_from("Z9", "Ana\t10\n\t=A1\nBen\t1/2");
        let at = |l: &[(&str, &str)]| l.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        assert_eq!(want, at(&[("Z9", "Ana"), ("AA9", "10"), ("AA10", "=A1"), ("Z11", "Ben"), ("AA11", "1/2")]));
        let cell = |name: &str, value: &str| El { kind: "DataItem".into(), name: name.into(), value: value.into(), ..Default::default() };
        let els = [cell("Z9", "Ana Torres"), cell("AA9", "10.0"), cell("AA10", "7"), cell("AA11", "01-Feb")];
        assert_eq!(astray_cells(&want, &els), ["Z9 has \"Ana Torres\", not \"Ana\""]);
        assert_eq!(astray_cells(&at(&[("Z9", "007"), ("AA9", "x")]), &[cell("Z9", "7"), cell("AA9", "")]), ["AA9 has \"\", not \"x\""]);
    }

    #[test]
    fn quarters_are_not_a_spreadsheet() {
        let row = |y: i32, names: &[&str]| names.iter().enumerate().map(|(x, n)| El { kind: "DataItem".into(), name: n.to_string(), rect: Rect { x: x as i32 * 90, y, w: 80, h: 30 }, ..Default::default() }).collect::<Vec<_>>();
        assert!(sheet(&[row(0, &["Student", "Q1", "Q2", "Q3"]), row(40, &["Ana", "B", "D", "A"])].concat()).is_none());
        assert!(sheet(&row(0, &["1", "A1", "B1", "C1"])).is_some());
    }

    #[test]
    fn clicks_the_link_in_a_wide_cell() {
        let mut f = Found::default();
        let at = |kind: &str, w: i32| El { kind: kind.into(), name: "Printer".into(), rect: Rect { x: 0, y: 0, w, h: 30 }, ..Default::default() };
        f.add(at("DataItem", 900), 1);
        f.add(at("Hyperlink", 60), 2);
        assert_eq!((f.list.len(), f.list[0].0.kind.as_str(), f.list[0].0.rect.w, f.list[0].1), (1, "DataItem", 60, 2));
    }

    #[test]
    fn keeps_lines_and_tiles() {
        assert_eq!(clip_lines("A-102  185\nTotal 5\n", 300), "A-102 185\nTotal 5");
        assert_eq!(clip_lines("ab\ncd", 4), "ab\n…");
        let mut f = Found::default();
        for t in ["2", "X", "•", "|", "16"] {
            f.add(el(0, "Text", t, 0, 9), ());
        }
        assert_eq!(f.list.iter().map(|(e, _)| e.name.as_str()).collect::<Vec<_>>(), ["2", "X", "16"]);
    }

    #[test]
    fn a_number_stays_with_its_control() {
        let mut n = Numbers::default();
        let mut give = |names: &[&str]| {
            let mut els: Vec<El> = names.iter().map(|name| el(0, "Button", name, 0, 9)).collect();
            n.give(els.iter_mut());
            els.iter().map(|e| e.id).collect::<Vec<_>>()
        };
        assert_eq!(give(&["Dana", "Priya", "Tab search"]), [1, 2, 3]);
        assert_eq!(give(&["Back", "Archive", "Tab search"]), [4, 5, 3], "a new control never gets an old number");
        assert_eq!(give(&["Priya", "Edit", "Edit"]), [2, 6, 7]);
    }

    fn el(id: u32, kind: &str, name: &str, x: i32, w: i32) -> El {
        El { id, kind: kind.into(), name: name.into(), rect: Rect { x, y: 0, w, h: 20 }, enabled: true, ..Default::default() }
    }

    #[test]
    fn finds_what_a_name_means() {
        let ids = |els: &[El], name: &str| {
            let (hits, sure) = named(els, name);
            (hits.iter().map(|e| e.id).collect::<Vec<_>>(), sure)
        };
        let els = [el(1, "Button", "Save As…", 0, 50), el(2, "Button", "Save", 100, 50)];
        assert_eq!(ids(&els, "save"), (vec![2], true));
        assert_eq!(ids(&els[..1], "Save"), (vec![1], false), "only a guess while the real one may still come");
        assert_eq!(ids(&[el(1, "Button", "Save (Ctrl+S)", 0, 50)], "Save"), (vec![1], true));
        assert_eq!(ids(&[el(1, "Button", "Add", 0, 50), el(2, "Button", "Add", 100, 50)], "Add"), (vec![1, 2], true));
        // A row and the button filling part of it.
        assert_eq!(ids(&[el(1, "ListItem", "Add", 0, 200), el(2, "Button", "Add", 10, 50)], "Add"), (vec![2], true));
        let mut off = el(1, "Button", "Next", 0, 50);
        off.enabled = false;
        assert_eq!(ids(&[off, el(2, "Button", "Next", 100, 50)], "Next"), (vec![2], true));
    }

    #[test]
    fn fits_whole_words_and_the_right_kind() {
        let named = |name: &str, field| Want::Named { name: name.into(), field };
        assert!(!named("Send", false).fits(&el(1, "Button", "Sender details", 0, 9)));
        assert!(named("Send", false).fits(&el(1, "Button", "Send now", 0, 9)));
        assert!(!named("Search", true).fits(&el(1, "Button", "Search", 0, 9)));
        assert!(named("Search", true).fits(&el(1, "Edit", "Search mail", 0, 9)));
        let mut secret = el(1, "Edit", "Password", 0, 9);
        (secret.value, secret.password) = ("hunter2".into(), true);
        assert!(!Want::Text("hunter2".into()).fits(&secret));
    }

    #[test]
    fn text_does_not_crowd_out_controls() {
        let mut f = Found::default();
        (0..300).for_each(|i| f.add(el(0, "Text", &format!("line {i}"), i * 10, 9), ()));
        assert!(!f.full());
        (0..300).for_each(|i| f.add(el(0, "Button", &format!("button {i}"), i * 10, 9), ()));
        assert_eq!((f.list.len(), f.texts, f.full()), (240, 100, true));
    }

    #[test]
    fn keeps_every_row_of_a_table() {
        let view = Rect { x: 0, y: 100, w: 800, h: 500 };
        let mut f = Found::default();
        let mut below = Vec::new();
        for i in 0..40 {
            let y = 110 + i * 40;
            for (x, t) in [format!("Student {i}"), "B".into(), "D".into(), "B".into(), "A".into(), "C".into()].iter().enumerate() {
                let e = El { rect: Rect { x: x as i32 * 90, y, w: 80, h: 30 }, ..el(0, if i == 0 { "Text" } else { "DataItem" }, t, 0, 9) };
                if y < 600 { f.add(e, ()) } else { below.push((e, ())) }
            }
        }
        f.add_away(below, view);
        let els: Vec<El> = f.list.into_iter().map(|(e, _)| e).collect();
        let rows = rows(&els);
        assert_eq!((rows.len(), rows.iter().all(|r| r.len() == 6)), (40, true), "headings too");
        assert!(rows[39][0].name == "Student 39" && !els.iter().any(|e| e.more));
        // The tiles of a game keep a place each.
        let tiles: Vec<El> = (0..4).map(|i| el(i, "Text", "2", i as i32 * 90, 80)).collect();
        assert_eq!(super::rows(&tiles).len(), 4);
        // Too long to have it all: whole rows, and it says that there's more.
        let mut f = Found::default();
        f.add_away((0..4000).map(|i| (El { rect: Rect { x: i % 4 * 90, y: 700 + i / 4 * 40, w: 80, h: 30 }, ..el(0, "DataItem", "some words", 0, 9) }, ())).collect(), view);
        assert!(f.list.len() % 4 == 0 && f.list.len() > 400 && f.list.last().unwrap().0.more);
    }

    #[test]
    fn lists_the_rest_of_the_page() {
        let at = |kind: &str, name: &str, x: i32, y: i32| El { rect: Rect { x, y, w: 50, h: 20 }, ..el(0, kind, name, x, 50) };
        let view = Rect { x: 0, y: 100, w: 800, h: 500 };
        let mut f = Found::default();
        f.add(at("Edit", "City", 10, 200), ());
        let page = vec![at("Edit", "Name", 10, 20), at("Button", "Partly in view", 10, 590), at("Button", "Next slide", 900, 700), at("Text", "Pets welcome", 10, 650), at("Button", "Book", 10, 700)];
        f.add_away(page.into_iter().map(|e| (e, ())).collect(), view);
        let got: Vec<_> = f.list.iter().map(|(e, _)| (e.id, e.name.as_str(), e.away)).collect();
        assert_eq!(got, [(1, "City", 0), (2, "Name", -1), (3, "Pets welcome", 1), (4, "Book", 1)]);
        // A long page gives what's nearest, and keeps its order.
        let mut f = Found::default();
        f.add_away((0..400).map(|i| (at("Button", &format!("b{i}"), 10, 700 + i * 30), ())).collect(), view);
        assert_eq!((f.list.len(), f.list[0].0.name.as_str(), f.list[49].0.name.as_str()), (50, "b0", "b49"));
        let mut f = Found::default();
        f.add_away((0..400).map(|i| (at("Text", &format!("{i} {}", "word ".repeat(20)), 10, 700 + i * 30), ())).collect(), view);
        assert!(f.list.len() < 32 && f.list.iter().map(|(e, _)| e.name.len()).sum::<usize>() <= 3000);
    }
}
