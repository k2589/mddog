mod groups;
use super::*;
use crate::render::page::ReviewGroup;
use crate::viewer::labels::{Labels, Step};
use groups::{Focus, Scope, Target};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Note {
    lines: [u32; 2],
    quote: String,
    comment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<Target>,
    #[serde(skip)]
    detached: bool,
}

const START: &str = "<!-- mddog-review:";
const BAD: &str = "Invalid or unsafe review section. Copy with y instead.";

fn standalone(src: &str, at: usize) -> bool {
    use pulldown_cmark::{Event as Md, Parser, Tag};
    Parser::new(src).into_offset_iter().any(|(e, r)| matches!(e, Md::Start(Tag::HtmlBlock)) && r.start == at && r.end == src.len())
}

fn split(src: &str) -> Result<(&str, &str), &'static str> {
    let Some((body, rest)) = src.split_once(START) else { return Ok((src, "")) };
    let json = rest.strip_prefix("v1").and_then(|s| s.trim_end().strip_suffix("-->")).ok_or(BAD)?;
    if !standalone(src, body.len()) || json.contains("--") || json.contains('<') {
        return Err(BAD);
    }
    Ok((body, json))
}

fn read(src: &str) -> Result<Vec<Note>, &'static str> {
    let (_, json) = split(src)?;
    if !src.contains(START) {
        return Ok(vec![]);
    }
    let notes: Vec<Note> = serde_json::from_str(json).map_err(|_| BAD)?;
    if notes.iter().any(|n| {
        n.lines[0] == 0
            || n.lines[1] < n.lines[0]
            || (n.target.is_none() && n.quote.trim().is_empty())
            || (n.quote.is_empty() && n.target.as_ref().is_some_and(Target::is_text))
            || n.comment.trim().is_empty()
    }) {
        return Err(BAD);
    }
    Ok(notes)
}

fn encode(src: &str, notes: &[Note]) -> Result<String, &'static str> {
    read(src)?;
    let (body, _) = split(src)?;
    let mut out = body.to_owned();
    if !notes.is_empty() {
        let nl = if body.contains("\r\n") { "\r\n" } else { "\n" };
        if !body.ends_with('\n') {
            out.push_str(nl);
        }
        if !out.ends_with(&nl.repeat(2)) {
            out.push_str(nl);
        }
        let json = serde_json::to_string_pretty(notes).map_err(|_| BAD)?.replace('<', "\\u003c").replace("--", "\\u002d\\u002d").replace('\n', nl);
        out.push_str(&format!("{START}v1{nl}{json}{nl}-->{nl}"));
        read(&out)?;
    }
    Ok(out)
}

#[derive(Default)]
struct Document {
    notes: Vec<Note>,
    dirty: bool,
    exported: bool,
    conflict: bool,
    original: String,
}
impl Document {
    fn load(&mut self, src: &str, editing: bool) {
        let before = split(&self.original).ok();
        let after = split(src).ok();
        if self.dirty || editing {
            self.conflict |= before.map(|x| x.1) != after.map(|x| x.1);
        } else {
            let loaded = read(src);
            self.conflict = loaded.is_err();
            self.notes = loaded.unwrap_or_default();
        }
        if !self.original.is_empty() && before.map(|x| x.1) == after.map(|x| x.1) && self.original != src {
            let map = position::line_map(&self.original, src);
            for n in &mut self.notes {
                n.lines = n.lines.map(&map);
            }
        }
        self.original = src.into();
    }
    fn changed(&mut self) {
        self.dirty = true;
        self.exported = false;
    }
    fn markdown(&self, name: &str) -> String {
        let mut s = format!("# Review of {name}\n");
        for (i, n) in self.notes.iter().enumerate() {
            let context = n.target.as_ref().map_or_else(String::new, |t| format!("\n\n{}", t.label()));
            s.push_str(&format!(
                "\n## {}. Lines {}–{}{}{context}\n\n> {}\n\n{}\n",
                i + 1,
                n.lines[0],
                n.lines[1],
                if n.detached { " (detached)" } else { "" },
                n.quote.replace('\n', "\n> "),
                n.comment
            ));
        }
        s
    }
}

#[derive(Default)]
pub(super) struct Review {
    doc: Document,
    others: HashMap<PathBuf, Document>,
    text: Vec<char>,
    blocks: Vec<(usize, usize)>,
    targets: Vec<crate::render::engine::Block>,
    groups: Vec<ReviewGroup>,
    focus: Option<Focus>,
    visual: bool,
    block: bool,
    cursor: usize,
    anchor: Option<usize>,
    count: usize,
    find: Option<String>,
    labels: Option<Labels>,
    hits: Vec<(usize, Rect)>,
    panel: bool,
    index: usize,
    delete: bool,
    draft: Option<Note>,
    caret: usize,
    message: String,
    pub(super) quit: bool,
}

impl Review {
    pub(super) fn count(&self) -> usize {
        self.doc.notes.len()
    }
    pub(super) fn switch(&mut self, old: &Path, new: &Path) {
        let mut others = std::mem::take(&mut self.others);
        if self.doc.dirty {
            others.insert(old.into(), std::mem::take(&mut self.doc));
        }
        *self = Self { doc: others.remove(new).unwrap_or_default(), others, ..Self::default() };
    }
    pub(super) fn warn(&self) -> bool {
        !self.quit && std::iter::once(&self.doc).chain(self.others.values()).any(|d| d.dirty && !d.exported)
    }
    pub(super) fn active(&self) -> bool {
        self.visual || self.panel || self.draft.is_some() || self.quit
    }
    fn lines(&self, a: usize, b: usize) -> Option<[u32; 2]> {
        let mut bs = self.targets.iter().zip(&self.blocks).filter(|(_, r)| r.0 < b && r.1 > a).map(|(block, _)| block);
        let first = bs.next()?;
        Some([first.start, bs.next_back().unwrap_or(first).end])
    }
    fn locate(&self, n: &Note) -> Option<(usize, usize)> {
        let q: Vec<_> = n.quote.chars().collect();
        let mut hits = self.text.windows(q.len()).enumerate().filter(|(_, w)| *w == q).map(|(i, _)| (i, i + q.len()));
        let first = hits.next()?;
        let second = hits.next();
        if second.is_none() {
            return Some(first);
        }
        let mut exact = std::iter::once(first).chain(second).chain(hits).filter(|&(a, b)| self.lines(a, b) == Some(n.lines));
        let at = exact.next()?;
        exact.next().is_none().then_some(at)
    }
    fn range(&self) -> (usize, usize) {
        if self.block
            && let Some(&r) = self.blocks.iter().find(|&&(a, b)| a <= self.cursor && self.cursor < b)
        {
            return r;
        }
        let a = self.anchor.unwrap_or(self.cursor);
        (a.min(self.cursor), a.max(self.cursor) + 1)
    }
    fn motion(&mut self, c: char) {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let t = &self.text;
        let mut i = self.cursor;
        if matches!(c, 'h' | 'l' | 'w' | 'b' | 'e') {
            self.anchor.get_or_insert(i);
        }
        match c {
            'j' | 'k' | 'V' => {
                let dest = match c {
                    'j' => self.blocks.iter().find(|&&(a, b)| a < b && a > i),
                    'k' => self.blocks.iter().rev().find(|&&(a, b)| a < b && b <= i),
                    _ => self.blocks.iter().find(|&&(a, b)| a <= i && i < b),
                };
                if let Some(&(a, _)) = dest {
                    i = a;
                }
                if c == 'V' {
                    self.anchor = None;
                }
                self.block = self.anchor.is_none();
                self.cursor = i;
                return;
            }
            'h' => i = i.saturating_sub(1),
            'l' => i = (i + 1).min(t.len() - 1),
            'b' => {
                i = i.saturating_sub(1);
                while i > 0 && !word(t[i]) {
                    i -= 1;
                }
                while i > 0 && word(t[i - 1]) {
                    i -= 1;
                }
            }
            'w' => {
                while i + 1 < t.len() && word(t[i]) {
                    i += 1;
                }
                while i + 1 < t.len() && !word(t[i]) {
                    i += 1;
                }
            }
            'e' => {
                if i + 1 < t.len() {
                    i += 1;
                }
                while i + 1 < t.len() && !word(t[i]) {
                    i += 1;
                }
                while i + 1 < t.len() && word(t[i + 1]) {
                    i += 1;
                }
            }
            'v' => {
                if self.anchor.take().is_none() {
                    self.anchor = Some(i);
                    while i + 1 < t.len() && word(t[i]) && word(t[i + 1]) {
                        i += 1;
                    }
                }
            }
            _ => return,
        }
        self.cursor = i;
        self.block = false;
    }
}

impl Viewer {
    pub(super) fn sidebar_width(&self) -> u16 {
        if self.review.panel { (self.size.cols / 3).min(42) } else { self.app.toc_cols(self.size.cols) }
    }
    pub(super) fn composer_rows(&self) -> u16 {
        if self.review.draft.is_some() { self.size.rows.saturating_sub(2).min(4) } else { 0 }
    }
    pub(super) fn review_load(&mut self, src: &str) {
        if !self.code && !self.stdin && (self.review.doc.conflict || self.review.draft.is_some() || self.review.doc.dirty || src.contains(START) || !self.review.doc.notes.is_empty()) {
            self.review.doc.load(src, self.review.draft.is_some());
        }
    }
    pub(super) fn review_measure(&mut self) {
        let r = &mut self.review;
        r.labels = None;
        r.find = None;
        r.delete = false;
        r.message.clear();
        if !r.active() && r.doc.notes.is_empty() {
            r.text.clear();
            r.blocks.clear();
            r.targets.clear();
            r.groups.clear();
            return;
        }
        (r.text, r.blocks, r.targets, r.groups) = self.engine.review_text();
        r.visual = false;
        r.index = r.index.min(r.doc.notes.len().saturating_sub(1));
        r.focus = None;
        let mut notes = std::mem::take(&mut r.doc.notes);
        for n in &mut notes {
            r.refresh_note(n);
        }
        r.doc.notes = notes;
        self.markers();
    }
    pub(super) fn markers(&mut self) {
        let r = &self.review;
        let mut shown: Vec<(Rect, String, usize)> = vec![];
        for (i, n) in r.doc.notes.iter().enumerate() {
            if !n.detached
                && let Some(b) = r.targets.iter().find(|b| b.start <= n.lines[0] && n.lines[0] <= b.end)
            {
                let part = n.target.as_ref().and_then(|_| r.groups.iter().flat_map(|g| &g.parts).find(|p| p.line == n.lines[0]));
                let (top, height) = part.map_or((b.top, b.height), |p| (f64::from(p.rect[1]) / self.scale, f64::from(p.rect[3]) / self.scale));
                if let Some((_, label, _)) = shown.iter_mut().find(|(rect, _, _)| rect[1] == top) {
                    if !label.ends_with('+') {
                        label.push('+');
                    }
                } else {
                    shown.push(([0., top, 1., height], (i + 1).to_string(), 0));
                }
            }
        }
        let rects = self.engine.set_labels(&shown, 0., self.layout.height.max(1.));
        self.invalidate(&rects);
    }
    pub(super) fn review_start(&mut self, cmd: Cmd) -> bool {
        self.glide = None;
        let (top, _) = self.view_css();
        let r = &mut self.review;
        if r.text.is_empty() {
            (r.text, r.blocks, r.targets, r.groups) = self.engine.review_text();
        }
        r.message.clear();
        match cmd {
            Cmd::Review => {
                r.panel = true;
                self.rerender_keep();
                self.focus_note();
            }
            Cmd::Comment if self.engine.has_selection() => self.compose(),
            Cmd::NextComment | Cmd::PrevComment => {
                let len = r.doc.notes.len();
                if len == 0 {
                    self.notify("No comments");
                    return false;
                }
                let forward = cmd == Cmd::NextComment;
                let mut order: Vec<_> = r.doc.notes.iter().enumerate().filter(|(_, n)| !n.detached).map(|(i, n)| (n.lines[0], i)).collect();
                order.sort_unstable();
                if !forward {
                    order.reverse();
                }
                let line = position::capture(&r.targets, top).map_or(0, |a| a.line);
                let current = r
                    .doc
                    .notes
                    .get(r.index)
                    .filter(|n| !n.detached && ((self.engine.has_selection() && self.engine.selection_text() == n.quote) || (n.target.is_some() && self.engine.review_focus().is_some())));
                let next = current.and_then(|_| order.iter().position(|&(_, i)| i == r.index)).and_then(|i| order.get(i + 1).or(order.first()));
                if let Some(&(_, i)) = next.or_else(|| order.iter().find(|(l, _)| if forward { *l > line } else { *l < line })).or(order.first()) {
                    r.index = i;
                    self.focus_note();
                    self.notify(&self.review.doc.notes[i].comment.clone());
                } else {
                    self.notify("All comments detached");
                }
            }
            _ => {
                let Some((a, _)) = r.blocks.iter().zip(&r.targets).filter(|((a, b), _)| a < b).find(|(_, b)| b.top + b.height > top).map(|(&x, _)| x) else {
                    self.notify("No selectable text");
                    return false;
                };
                r.visual = true;
                r.focus = None;
                r.cursor = a;
                r.block = true;
                r.anchor = None;
                r.count = 0;
                self.highlight();
            }
        }
        true
    }
    fn show_focus(&mut self, f: Focus) -> Option<Rect> {
        self.select(Select::Clear);
        let g = &self.review.groups[f.group];
        let parts = f.indices(g);
        if matches!(g.kind, "Table" | "Code") {
            let (dirty, focus) = self.engine.review_cells(g, &parts, f.at);
            self.invalidate(&dirty);
            Some(focus)
        } else {
            let a = g.parts[parts[0]].tx.0;
            let b = g.parts[parts[parts.len() - 1]].tx.1;
            let (start, end) = g.parts[f.at].tx;
            self.select(Select::Text(a, b));
            self.engine.text_rect(start, end)
        }
    }
    fn highlight(&mut self) {
        let rect = if let Some(f) = self.review.focus
            && f.scope != Scope::Text
        {
            self.show_focus(f)
        } else {
            let (a, b) = self.review.range();
            let i = self.review.cursor;
            if let Some(region) = self.engine.reveal_character(i) {
                self.invalidate(&[region]);
            }
            self.select(Select::Text(a, b));
            self.engine.text_rect(i, i + 1)
        };
        if let Some(rect) = rect {
            let row = self.row_of(rect[1]);
            if row < self.app.scroll || row + 2 >= self.app.scroll + self.viewport_rows() {
                self.app.scroll = row.saturating_sub(self.viewport_rows() / 2).min(self.app.max_scroll());
            }
        }
    }
    fn focus_note(&mut self) {
        let r = &self.review;
        let Some(n) = r.doc.notes.get(r.index).filter(|n| !n.detached) else {
            self.select(Select::Clear);
            return;
        };
        let range = if n.target.is_some() {
            let Some(f) = r.resolve(n) else {
                self.select(Select::Clear);
                return;
            };
            if f.scope != Scope::Text {
                if let Some(rect) = self.show_focus(f) {
                    self.app.scroll = self.row_of(rect[1]).min(self.app.max_scroll());
                }
                return;
            }
            let (a, b) = r.groups[f.group].parts[f.at].tx;
            let q: Vec<_> = n.quote.chars().collect();
            r.text[a..b].windows(q.len()).position(|w| w == q).map(|i| (a + i, a + i + q.len()))
        } else {
            r.locate(n)
        };
        if let Some((a, b)) = range {
            if let Some(region) = self.engine.reveal_character(a) {
                self.invalidate(&[region]);
            }
            if let Some(rect) = self.engine.text_rect(a, b) {
                self.app.scroll = self.row_of(rect[1]).min(self.app.max_scroll());
            }
            self.select(Select::Text(a, b));
        } else {
            self.select(Select::Clear);
        }
    }
    fn compose(&mut self) {
        let r = &mut self.review;
        let note = if let Some(n) = r.selected_note() {
            n
        } else {
            let Some((a, b)) = self.engine.selection_range() else { return };
            let Some(lines) = r.lines(a, b) else { return };
            let quote = self.engine.selection_text();
            if quote.trim().is_empty() {
                return;
            }
            Note { lines, quote, comment: String::new(), detached: false, target: None }
        };
        r.doc.original = self.src.clone();
        r.draft = Some(note);
        r.caret = 0;
        r.visual = false;
        self.composer(true);
    }
    fn composer(&mut self, on: bool) {
        self.tty.write(if on { b"\x1b[?2004h" } else { b"\x1b[?2004l" });
        self.needs_clear = true;
        self.app.viewport = self.viewport_rows();
        self.app.scroll = self.app.scroll.min(self.app.max_scroll());
        if on && let Some(rect) = self.engine.review_focus().or_else(|| self.engine.selection_range().and_then(|(a, b)| self.engine.text_rect(a, b))) {
            let row = self.row_of(rect[1]);
            if row + 2 >= self.app.scroll + self.app.viewport {
                self.app.scroll = row.saturating_sub(self.app.viewport / 2).min(self.app.max_scroll());
            }
        }
    }
    pub(super) fn review_key(&mut self, k: Key) -> bool {
        if matches!(k, Key::Mouse(..) | Key::WheelDown(..) | Key::WheelUp(..)) {
            return false;
        }
        let r = &mut self.review;
        if !r.panel {
            r.message.clear();
        }
        if r.quit {
            if k == Key::Char('q') {
                self.user_quit();
            } else {
                r.quit = false;
            }
            return true;
        }
        if r.draft.is_some() {
            return self.edit_note(k);
        }
        if r.panel {
            return self.panel_key(k);
        }
        if let Some(labels) = &mut r.labels {
            if let Key::Char(c) = k {
                match labels.push(c) {
                    Step::Wait => return self.jump_labels(),
                    Step::Pick(i) => {
                        r.jump(r.hits[i].0);
                    }
                    Step::Miss => {}
                }
            }
            r.labels = None;
            self.markers();
            self.highlight();
            return true;
        }
        if let Some(q) = &mut r.find {
            if let Key::Char(c) = k {
                q.push(c);
                if q.chars().count() == 2 {
                    return self.quick_jump();
                }
            } else {
                r.find = None;
            }
            return true;
        }
        let k = match k {
            Key::Up => Key::Char('k'),
            Key::Down => Key::Char('j'),
            Key::Left => Key::Char('h'),
            Key::Right => Key::Char('l'),
            _ => k,
        };
        if r.group_key(k) {
            self.highlight();
            return true;
        }
        match k {
            Key::Esc | Key::Ctrl('c') => {
                r.focus = None;
                r.visual = false;
                self.select(Select::Clear);
            }
            Key::Enter | Key::Char('m') => self.compose(),
            Key::Char('f') => r.find = Some(String::new()),
            Key::Char(c) if c.is_ascii_digit() => r.count = (r.count * 10 + c as usize - '0' as usize).min(9999),
            Key::Char(c) => {
                for _ in 0..std::mem::take(&mut r.count).max(1) {
                    r.motion(c);
                }
                self.highlight();
            }
            _ => {}
        }
        true
    }
    fn quick_jump(&mut self) -> bool {
        let (top, h) = self.view_css();
        let r = &mut self.review;
        let q: Vec<_> = r.find.take().expect("two jump characters").chars().collect();
        r.hits.clear();
        for (&(a, b), block) in r.blocks.iter().zip(&r.targets) {
            if block.top >= top + h || block.top + block.height <= top {
                continue;
            }
            for (i, w) in r.text[a..b].windows(2).enumerate() {
                if w.iter().zip(&q).all(|(a, b)| a.eq_ignore_ascii_case(b))
                    && let Some(rect) = self.engine.text_rect(a + i, a + i + 2)
                    && rect[1] >= top
                    && rect[1] < top + h
                {
                    r.hits.push((a + i, rect));
                }
            }
        }
        match r.hits.as_slice() {
            [] => {
                r.message = "No match".into();
                true
            }
            [(i, _)] => {
                r.jump(*i);
                self.highlight();
                true
            }
            _ => {
                r.labels = Some(Labels::new(r.hits.len()));
                self.jump_labels()
            }
        }
    }
    fn jump_labels(&mut self) -> bool {
        let (top, h) = self.view_css();
        let r = &self.review;
        let labels = r.labels.as_ref().expect("jump labels active");
        let items: Vec<_> = r.hits.iter().zip(&labels.all).filter(|(_, s)| s.starts_with(&labels.typed)).map(|((_, rect), s)| (*rect, s.clone(), labels.typed.len())).collect();
        let rects = self.engine.set_labels(&items, top, h);
        self.invalidate(&rects);
        true
    }
    fn edit_note(&mut self, k: Key) -> bool {
        let r = &mut self.review;
        let text = &mut r.draft.as_mut().expect("composer open").comment;
        let pos = r.caret;
        let prev = text[..pos].grapheme_indices(true).next_back().map_or(0, |(i, _)| i);
        match k {
            Key::Esc | Key::Ctrl('c') => {
                r.draft = None;
            }
            Key::Enter if !text.trim().is_empty() => {
                let mut n = r.draft.take().expect("composer open");
                r.refresh_note(&mut n);
                if r.panel {
                    r.doc.notes[r.index] = n;
                } else {
                    r.index = r.doc.notes.len();
                    r.doc.notes.push(n);
                }

                r.doc.changed();
            }
            Key::Left => {
                r.caret = prev;
                return true;
            }
            Key::Right => {
                r.caret += text[pos..].graphemes(true).next().map_or(0, str::len);
                return true;
            }
            Key::Home => {
                r.caret = 0;
                return true;
            }
            Key::End => {
                r.caret = text.len();
                return true;
            }
            Key::Backspace => {
                text.drain(prev..pos);
                r.caret = prev;
                return true;
            }
            Key::Char(_) | Key::Ctrl('o') => {
                let c = if let Key::Char(c) = k { c } else { '\n' };
                text.insert(pos, c);
                r.caret += c.len_utf8();
                return true;
            }
            _ => return false,
        }
        self.review.focus = None;
        self.composer(false);
        self.markers();
        if !self.review.panel {
            self.select(Select::Clear);
        }
        true
    }
    fn panel_key(&mut self, k: Key) -> bool {
        let r = &mut self.review;
        r.message.clear();
        let del = std::mem::take(&mut r.delete);
        let len = r.doc.notes.len();
        match k {
            Key::Esc | Key::Enter | Key::Char('M' | 'q') | Key::Ctrl('c') => {
                r.panel = false;
                self.rerender_keep();
                if k == Key::Enter {
                    self.focus_note();
                }
            }
            Key::Char('y') if len > 0 => {
                let msg = r.doc.markdown(&self.file.display().to_string());
                r.doc.exported = true;
                r.message = "Review copied".into();
                self.copy_text(&msg);
            }
            Key::Char('s') => {
                self.review.message = match self.save_review() {
                    Ok(()) => "Review saved".into(),
                    Err(e) => e,
                };
            }
            _ if len == 0 => {}
            Key::Char('j') | Key::Down => {
                r.index = (r.index + 1) % len;
                self.focus_note();
            }
            Key::Char('k') | Key::Up => {
                r.index = (r.index + len - 1) % len;
                self.focus_note();
            }
            Key::Char('e') => {
                let n = r.doc.notes[r.index].clone();
                r.caret = n.comment.len();
                r.draft = Some(n);
                self.composer(true);
            }
            Key::Char('d') if del => {
                r.doc.notes.remove(r.index);
                r.doc.changed();
                r.index = r.index.min(len.saturating_sub(2));
                self.markers();
                self.focus_note();
            }
            Key::Char('d') => r.delete = true,
            _ => {}
        }
        true
    }
    fn save_review(&mut self) -> Result<(), String> {
        let doc = &mut self.review.doc;
        use std::os::unix::fs::MetadataExt;
        if self.stdin || self.code || self.src.as_bytes() != self.stamp || !self.file.symlink_metadata().is_ok_and(|m| m.is_file() && m.nlink() == 1 && !m.permissions().readonly()) {
            return Err("Cannot write this file. Copy with y.".into());
        }
        if doc.conflict {
            return Err("Review changed or invalid. Copy with y.".into());
        }
        let out = encode(&self.src, &doc.notes)?;
        if out != self.src {
            config::replace(&self.file, &self.src, &out).map_err(|e| e.to_string())?;
            self.src = out;
            self.stamp = self.src.as_bytes().to_vec();
        }
        doc.original = self.src.clone();
        doc.dirty = false;
        Ok(())
    }
}

impl Viewer {
    pub(super) fn review_draw(&self, out: &mut String) {
        use crate::theme::{bg, fg};
        let r = &self.review;
        if !r.active() {
            return;
        }
        let p = &self.theme.palette;
        let rows = self.size.rows;
        let cols = self.size.cols as usize;
        let mut line = |row: u16, width: usize, text: &str, active: bool| {
            let (s, w) = term::fit(&term::printable(text), width);
            out.push_str(&format!("\x1b[{row};1H{}{}{s}{}{}", bg(if active { p.selection_bg } else { p.bar_bg }), fg(p.fg_bright), " ".repeat(width - w), p.reset()));
        };
        if r.panel {
            let width = self.img_col as usize;
            let first = r.index.saturating_sub(rows.saturating_sub(4) as usize / 4);
            for row in 1..rows {
                let i = first + row.saturating_sub(2) as usize / 2;
                let s = if row == 1 {
                    format!(" Review · {}", r.doc.notes.len())
                } else if let Some(n) = r.doc.notes.get(i) {
                    if row % 2 == 0 {
                        format!(
                            " {}. {} {}",
                            i + 1,
                            if n.detached { "Detached".into() } else { format!("L{}", n.lines[0]) },
                            n.target.as_ref().map_or_else(|| n.quote.trim().to_owned(), Target::label)
                        )
                    } else {
                        format!("    {}", n.comment)
                    }
                } else {
                    String::new()
                };
                line(row, width, &s, row > 1 && i == r.index);
            }
        }
        let status = if r.quit {
            "Unexported comments. q discard and quit · any other key cancel".into()
        } else if let Some(n) = &r.draft {
            let start = rows - self.composer_rows();
            let label = n.target.as_ref().map_or_else(String::new, Target::label);
            line(start, cols, &format!(" L{}–{} {label} > {}", n.lines[0], n.lines[1], n.quote.trim()), false);
            let (before, after) = n.comment.split_at(r.caret);
            let display = format!("{before}▌{after}");
            let mut lines = vec![String::new()];
            let mut current = 0;
            for (i, c) in display.char_indices() {
                if c == '\n' || term::width(lines.last().expect("initial line")) >= cols.saturating_sub(2) {
                    lines.push(String::new());
                }
                if c != '\n' {
                    lines.last_mut().expect("initial line").push(c);
                }
                if i == r.caret {
                    current = lines.len() - 1;
                }
            }
            let offset = current.saturating_sub(self.composer_rows().saturating_sub(2) as usize);
            for row in start + 1..rows {
                let s = lines.get(offset + (row - start - 1) as usize).map_or("", String::as_str);
                line(row, cols, s, false);
            }
            " Enter add · Ctrl-o newline · Esc cancel".into()
        } else if r.delete {
            " d again to delete · any other key cancel".into()
        } else if !r.message.is_empty() {
            r.message.clone()
        } else if r.panel && r.doc.conflict {
            " Review changed or invalid · y copy · Esc close".into()
        } else if r.panel {
            " j/k move · Enter jump · y copy · s save · e edit · d delete · Esc close".into()
        } else if let Some(q) = &r.find {
            format!(" Jump: {q}")
        } else if r.labels.is_some() {
            " Choose label · Esc cancel".into()
        } else if let Some(status) = r.group_status() {
            status
        } else {
            let (a, b) = r.range();
            let mode = if r.block {
                "BLOCK".into()
            } else if b - a == 1 {
                "VISUAL · 1 char".into()
            } else {
                format!("VISUAL · {} chars", b - a)
            };
            let count = if r.count == 0 { String::new() } else { format!(" {}", r.count) };
            format!(" {mode}{count} · h/l extend · j/k items · f jump · V block · Enter comment")
        };
        line(rows, cols, &status, false);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn note() -> Note {
        Note { target: None, lines: [1, 1], quote: "retry failed requests".into(), comment: "test --> <!-- 🚀".into(), detached: false }
    }
    #[test]
    fn saved_review_does_not_change_pixels() {
        let src = format!("# Example\n\n{}\n\n| Foo | Bar |\n| --- | --- |\n| hi | yes |\n\n```\ncode\n```\n", "文 retry failed requests ".repeat(6));
        let shot = |s: &str| {
            let e = Engine::new(360., 1., false);
            e.load(s, Path::new("."), e.frame(), crate::theme::builtin("github-light").unwrap(), crate::render::doc::Callouts::Github);
            let height = e.layout().height;
            (height, e.snapshot(0., height, 1., |n| Some(vec![0; n])).unwrap().rgba)
        };
        assert!(shot(&src) == shot(&encode(&src, &[note()]).unwrap()));
    }
    #[test]
    fn persist() {
        let src = "retry failed requests\r\n\r\n";
        let saved = encode(src, &[note()]).unwrap();
        assert_eq!(read(&saved).unwrap(), [note()]);
        assert_eq!(encode(&saved, &[note()]).unwrap(), saved);
        assert_eq!(encode(&saved, &[]).unwrap(), src);
        assert!(!saved.replace("\r\n", "").contains('\n'));
        assert!(encode("```rust\nopen", &[note()]).is_err());
        assert!(encode("<!-- mddog-review:v1\nbad\n-->\n", &[]).is_err());
    }
    #[test]
    fn ambiguous_and_removed_quotes_detach() {
        let mut r = Review { text: "retry failed requests retry failed requests".chars().collect(), blocks: vec![(0, 43)], ..Default::default() };
        r.targets.push(crate::render::engine::Block { start: 1, end: 1, top: 0., height: 10. });
        assert!(r.locate(&note()).is_none());
        r.text.clear();
        assert!(r.locate(&note()).is_none());
    }
    #[test]
    fn extend_backwards_and_shrink() {
        let mut r = Review { text: "abcdef".chars().collect(), cursor: 4, ..Default::default() };
        r.motion('h');
        r.motion('h');
        assert_eq!(r.range(), (2, 5));
        r.motion('l');
        assert_eq!(r.range(), (3, 5));
    }
    #[test]
    fn select_phrase() {
        let mut r = Review { text: "retry failed requests now".chars().collect(), ..Default::default() };
        for c in "vee".chars() {
            r.motion(c);
        }
        let (a, b) = r.range();
        assert_eq!(r.text[a..b].iter().collect::<String>(), note().quote);
    }
    #[test]
    fn reload_and_export() {
        let mut d = Document { original: "retry failed requests".into(), notes: vec![note()], dirty: true, ..Default::default() };
        d.load("new\nretry failed requests", false);
        assert!(d.markdown("plan.md").contains("Lines 2–2\n\n> retry failed requests"));
        d.load(&encode("new\nretry failed requests", &[note()]).unwrap(), false);
        assert!(d.conflict);
    }
}
