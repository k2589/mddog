use super::*;
use crate::render::page::ReviewGroup;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Scope {
    Cell,
    Row,
    Column,
    Range(usize),
    Text,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Focus {
    pub group: usize,
    pub at: usize,
    pub scope: Scope,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    kind: String,
    scope: String,
    address: String,
    row: String,
    column: String,
    size: [usize; 2],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    headers: Vec<String>,
}

impl Target {
    pub(super) fn is_text(&self) -> bool {
        self.scope == "Text"
    }
    pub(super) fn label(&self) -> String {
        [&self.scope, &self.address, &self.row, &self.column].into_iter().filter(|s| !s.is_empty()).map(String::as_str).collect::<Vec<_>>().join(" · ")
    }
}

fn column(mut i: usize) -> String {
    let mut name = String::new();
    loop {
        name.insert(0, (b'A' + (i % 26) as u8) as char);
        if i < 26 {
            return name;
        }
        i = i / 26 - 1;
    }
}

impl Focus {
    fn bounds(self, g: &ReviewGroup) -> (usize, usize, usize, usize) {
        let n = g.cols;
        let (r, c) = (self.at / n, self.at % n);
        match self.scope {
            Scope::Row => (r, r, 0, n - 1),
            Scope::Column => (0, g.parts.len() / n - 1, c, c),
            Scope::Range(i) => (r.min(i / n), r.max(i / n), c.min(i % n), c.max(i % n)),
            _ => (r, r, c, c),
        }
    }

    pub(super) fn indices(self, g: &ReviewGroup) -> Vec<usize> {
        let (a, b, x, y) = self.bounds(g);
        (a..=b).flat_map(|r| (x..=y).map(move |c| r * g.cols + c)).collect()
    }

    fn step(&mut self, g: &ReviewGroup, c: char, count: usize) {
        let (mut row, mut col) = (self.at / g.cols, self.at % g.cols);
        match c {
            'j' => row = (row + count).min(g.parts.len() / g.cols - 1),
            'k' => row = row.saturating_sub(count),
            'h' | 'l' => {
                if (c == 'l') != g.rtl {
                    col = (col + count).min(g.cols - 1);
                } else {
                    col = col.saturating_sub(count);
                }
            }
            'r' if g.kind == "Table" => self.scope = if self.scope == Scope::Row { Scope::Cell } else { Scope::Row },
            'c' if g.kind == "Table" => self.scope = if self.scope == Scope::Column { Scope::Cell } else { Scope::Column },
            'v' => self.scope = if matches!(self.scope, Scope::Range(_)) { Scope::Cell } else { Scope::Range(self.at) },
            _ => {}
        }
        self.at = row * g.cols + col;
    }
}

impl Review {
    fn value(&self, g: &ReviewGroup, i: usize) -> String {
        let (a, b) = g.parts[i].tx;
        self.text[a..b].iter().collect()
    }

    fn target(&self, f: Focus) -> Target {
        let g = &self.groups[f.group];
        let (a, b, x, y) = f.bounds(g);
        let table = g.kind == "Table";
        let label = |r: usize, c: usize| {
            if !table {
                return format!("L{}", g.parts[r].line);
            }
            let name = column(c);
            if g.header && r == 0 { format!("{name} header") } else { format!("{name}{}", r + usize::from(!g.header)) }
        };
        let address = match f.scope {
            Scope::Row => {
                if a == 0 && g.header {
                    "header".into()
                } else {
                    (a + usize::from(!g.header)).to_string()
                }
            }
            Scope::Column => column(x),
            Scope::Range(_) => format!("{}–{}", label(a, x), label(b, y)),
            _ => label(a, x),
        };
        let scope = match f.scope {
            Scope::Row => "Row",
            Scope::Column => "Column",
            Scope::Range(_) => "Range",
            Scope::Text => "Text",
            Scope::Cell if table => "Cell",
            Scope::Cell => g.kind,
        };
        Target {
            kind: g.kind.into(),
            scope: scope.into(),
            address,
            row: if table && a == b && !(g.header && a == 0) { self.value(g, a * g.cols) } else { String::new() },
            column: if g.header && x == y { self.value(g, x) } else { String::new() },
            size: [b - a + 1, y - x + 1],
            headers: if g.header { (0..g.cols).map(|i| self.value(g, i)).collect() } else { vec![] },
        }
    }

    fn group_quote(&self, f: Focus) -> String {
        let g = &self.groups[f.group];
        let (a, b, x, y) = f.bounds(g);
        (a..=b)
            .map(|r| {
                let text = (x..=y).map(|c| self.value(g, r * g.cols + c)).collect::<Vec<_>>().join(" | ");
                if f.scope == Scope::Column && x > 0 && (!g.header || r > 0) { format!("{}: {text}", self.value(g, r * g.cols)) } else { text }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn part_lines(&self, f: Focus) -> Option<[u32; 2]> {
        let g = &self.groups[f.group];
        let (a, b, x, y) = f.bounds(g);
        let first = g.parts[a * g.cols + x];
        let last = g.parts[b * g.cols + y];
        if first.line > 0 && last.line > 0 { Some([first.line, last.line]) } else { self.lines(first.tx.0, last.tx.1) }
    }

    pub(super) fn resolve(&self, n: &Note) -> Option<Focus> {
        let target = n.target.as_ref()?;
        let mut found = None;
        let mut exact = None;
        let mut matches = 0;
        for (group, g) in self.groups.iter().enumerate().filter(|(_, g)| g.kind == target.kind) {
            let rows = g.parts.len() / g.cols;
            let [h, w] = target.size;
            if h == 0 || w == 0 || h > rows || w > g.cols {
                continue;
            }
            let headers: Vec<_> = if g.header { (0..g.cols).map(|i| self.value(g, i)).collect() } else { vec![] };
            let mut key = 0;
            if headers != target.headers {
                let mut old = target.headers.clone();
                let mut new = headers.clone();
                old.sort_unstable();
                new.sort_unstable();
                if old != new || old.windows(2).any(|p| p[0] == p[1]) {
                    continue;
                }
                key = headers.iter().position(|v| v == &target.headers[0])?;
            }
            for at in 0..g.parts.len() {
                let (r, c) = (at / g.cols, at % g.cols);
                let scope = match target.scope.as_str() {
                    "Row" if c != 0 => continue,
                    "Column" if r != 0 => continue,
                    "Row" => Scope::Row,
                    "Column" => Scope::Column,
                    "Range" if r + h <= rows && c + w <= g.cols => Scope::Range(at + (h - 1) * g.cols + w - 1),
                    "Range" => continue,
                    "Text" => Scope::Text,
                    _ => Scope::Cell,
                };
                let f = Focus { group, at, scope };
                if !target.row.is_empty() && self.value(g, r * g.cols + key) != target.row {
                    continue;
                }
                if !target.column.is_empty() && self.value(g, c) != target.column {
                    continue;
                }
                let quote = if scope == Scope::Row && headers != target.headers {
                    target.headers.iter().filter_map(|header| headers.iter().position(|v| v == header)).map(|col| self.value(g, r * g.cols + col)).collect::<Vec<_>>().join(" | ")
                } else {
                    self.group_quote(f)
                };
                let same = if scope == Scope::Text {
                    quote.matches(&n.quote).count() == 1
                } else if scope == Scope::Column {
                    let mut old: Vec<_> = n.quote.lines().collect();
                    let mut new: Vec<_> = quote.lines().collect();
                    old.sort_unstable();
                    new.sort_unstable();
                    old == new
                } else {
                    quote == n.quote
                };
                if !same {
                    continue;
                }
                matches += 1;
                found = Some(f);
                if self.part_lines(f) == Some(n.lines) && self.target(f).address == target.address {
                    if exact.is_some() {
                        return None;
                    }
                    exact = Some(f);
                }
            }
        }
        if matches == 1 { found } else { exact }
    }

    pub(super) fn refresh_note(&self, n: &mut Note) {
        let lines = if n.target.is_some() {
            self.resolve(n).and_then(|f| {
                n.target = Some(self.target(f));
                if f.scope != Scope::Text {
                    n.quote = self.group_quote(f);
                }
                self.part_lines(f)
            })
        } else {
            self.locate(n).and_then(|(a, b)| self.lines(a, b))
        };
        n.detached = lines.is_none();
        if let Some(lines) = lines {
            n.lines = lines;
        }
    }

    pub(super) fn selected_note(&self) -> Option<Note> {
        let f = self.focus?;
        let quote = if f.scope == Scope::Text {
            let (a, b) = self.range();
            self.text[a..b].iter().collect()
        } else {
            self.group_quote(f)
        };
        Some(Note { lines: self.part_lines(f)?, quote, comment: String::new(), detached: false, target: Some(self.target(f)) })
    }

    pub(super) fn group_at(&self, i: usize) -> Option<Focus> {
        self.groups.iter().enumerate().find_map(|(group, g)| g.parts.iter().position(|p| p.tx.0 == i || (p.tx.0 < i && i < p.tx.1)).map(|at| Focus { group, at, scope: Scope::Cell }))
    }

    pub(super) fn jump(&mut self, i: usize) {
        self.cursor = i;
        self.block = false;
        self.anchor = None;
        self.focus = self.group_at(i).filter(|f| self.groups[f.group].kind == "Table");
    }

    pub(super) fn group_status(&self) -> Option<String> {
        if let Some(f) = self.focus {
            let g = &self.groups[f.group];
            let label = self.target(f).label();
            if f.scope == Scope::Text {
                let (a, b) = self.range();
                return Some(format!(" {label} · {} chars · h/l extend · Esc back", b - a));
            }
            let keys = if g.kind == "Table" { "hjkl · r row · c column" } else { "j/k move" };
            return Some(format!(" {} · {keys} · v range · Tab text · ↵ comment", term::fit(&label, 36).0));
        }
        if self.block
            && let Some(f) = self.group_at(self.cursor)
        {
            let g = &self.groups[f.group];
            let size = if g.kind == "Table" { format!(" {}×{}", g.parts.len() / g.cols - usize::from(g.header), g.cols) } else { String::new() };
            return Some(format!(" {}{size} · Tab explore · j/k blocks · f jump · Enter comment", g.kind));
        }
        None
    }

    pub(super) fn group_key(&mut self, k: Key) -> bool {
        if k == Key::Ctrl('i') {
            if let Some(f) = &mut self.focus {
                let p = self.groups[f.group].parts[f.at];
                if p.tx.0 < p.tx.1 {
                    f.scope = Scope::Text;
                    self.cursor = p.tx.0;
                    self.block = false;
                    self.anchor = None;
                }
            } else if let Some(mut f) = self.group_at(self.cursor) {
                if self.block {
                    f.at = 0;
                }
                self.focus = Some(f);
            } else {
                self.block = false;
            }
            return true;
        }
        let Some(mut f) = self.focus else { return false };
        let g = &self.groups[f.group];
        if k == Key::Esc {
            self.anchor = None;
            if f.scope != Scope::Cell {
                f.scope = Scope::Cell;
                self.focus = Some(f);
            } else {
                self.focus = None;
                self.cursor = g.parts[0].tx.0;
                self.motion('V');
            }
            return true;
        }
        let Key::Char(c) = k else { return false };
        if c == 'm' || (c == 'f' && f.scope != Scope::Text) || c.is_ascii_digit() {
            return false;
        }
        let n = std::mem::take(&mut self.count).max(1);
        if f.scope == Scope::Text {
            let (a, b) = g.parts[f.at].tx;
            if matches!(c, 'h' | 'l' | 'w' | 'b' | 'e' | 'v') {
                for _ in 0..n {
                    self.motion(c);
                    self.cursor = self.cursor.clamp(a, b - 1);
                }
            }
        } else {
            f.step(g, c, n);
            self.focus = Some(f);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn review(src: &str) -> Review {
        let engine = Engine::new(360., 1., false);
        engine.load(src, Path::new("."), engine.frame(), crate::theme::builtin("github-light").unwrap(), crate::render::doc::Callouts::Github);
        let (text, blocks, targets, groups) = engine.review_text();
        Review { text, blocks, targets, groups, ..Default::default() }
    }

    #[test]
    fn reattach_after_reorder_and_detach_after_removal() {
        let src = "| Job | Store | State |\n|--|--|--|\n| A | Redis | Ready |\n| B | SQL | Ready |\n";
        let mut r = review(src);
        r.focus = Some(Focus { group: 0, at: 8, scope: Scope::Cell });
        let mut n = r.selected_note().unwrap();
        n.comment = "Which checks?".into();
        let mut n = read(&encode(src, &[n]).unwrap()).unwrap().remove(0);
        let changed = review("| Job | State | Store |\n|--|--|--|\n| B | Ready | SQL |\n| A | Ready | Redis |\n");
        changed.refresh_note(&mut n);
        assert_eq!(n.lines, [3, 3]);
        assert_eq!(n.target.as_ref().unwrap().address, "B1");
        assert!(!n.detached);
        review("| Job | State | Store |\n|--|--|--|\n| A | Ready | Redis |\n").refresh_note(&mut n);
        assert!(n.detached);
    }

    #[test]
    fn wide_table_reveals_focus_and_clears_the_overlay() {
        let engine = Engine::new(280., 1., false);
        let src = format!("| ID | Name | State |\n|--|--|--|\n| A | {} | Ready |\n", "X".repeat(90));
        engine.load(&src, Path::new("."), engine.frame(), crate::theme::builtin("github-light").unwrap(), crate::render::doc::Callouts::Github);
        let (_, _, _, groups) = engine.review_text();
        let g = &groups[0];
        assert_ne!(g.clip, 0);
        let before = || engine.snapshot(0., 180., 1., |n| Some(vec![0; n])).unwrap().rgba;
        let (_, rect) = engine.review_cells(g, &[2, 5], 5);
        assert!(rect[0] > 0. && rect[0] + rect[2] <= 280.);
        let selected = before();
        engine.select(Select::Clear);
        assert!(engine.review_focus().is_none());
        assert!(before() != selected);
    }

    #[test]
    fn empty_first_cell_and_escape_levels() {
        let mut r = review("| | B |\n|--|--|\n| One | Two |\n");
        r.block = true;
        for key in [Key::Ctrl('i'), Key::Char('l'), Key::Ctrl('i'), Key::Char('l')] {
            assert!(r.group_key(key));
        }
        assert_eq!(r.selected_note().unwrap().quote, "B");
        r.group_key(Key::Esc);
        assert_eq!(r.focus.unwrap().scope, Scope::Cell);
        r.group_key(Key::Esc);
        assert!(r.focus.is_none() && r.block);
    }
}
