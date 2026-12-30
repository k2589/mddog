use super::*;

#[derive(Default)]
pub(super) struct Jump {
    query: Vec<char>,
    hits: Vec<(usize, Rect)>,
    next: Vec<char>,
    labels: Labels,
}

impl Jump {
    pub(super) fn status(&self) -> String {
        let q: String = self.query.iter().collect();
        let info = match self.hits.len() {
            _ if self.query.len() < 2 => "Type at least two characters".into(),
            0 => "No matches · Backspace edit".into(),
            1 => "1 match · Tab accept · Enter comment".into(),
            n if self.labels.all.is_empty() => format!("{n} matches · Keep typing · Tab first"),
            n => format!("{n} matches · Type more or pick a label · Tab first"),
        };
        format!(" Jump: {q}{} · {info} · Esc cancel", self.labels.typed)
    }

    fn search(&mut self, review: &Review, engine: &Engine, (top, height): (f64, f64)) {
        self.hits.clear();
        self.next.clear();
        self.labels = Labels::default();
        let len = self.query.len();
        if len < 2 {
            return;
        }

        for (&(a, b), block) in review.blocks.iter().zip(&review.targets) {
            if block.top >= top + height || block.top + block.height <= top {
                continue;
            }
            for (i, w) in review.text[a..b].windows(len).enumerate() {
                if w.contains(&'\t') || !w.iter().zip(&self.query).all(|(c, q)| c.eq_ignore_ascii_case(q) || (!c.is_ascii() && c.to_lowercase().eq(q.to_lowercase()))) {
                    continue;
                }
                let at = a + i;
                let end = at + len;
                if let Some(rect) = engine.jump_rect(at, end, top, height) {
                    self.hits.push((at, rect));
                    if end < b {
                        self.next.push(review.text[end].to_ascii_lowercase());
                    }
                }
            }
        }
        if self.hits.len() > 1 {
            self.labels = Labels::avoiding(self.hits.len(), &self.next);
        }
    }
}

impl Viewer {
    pub(super) fn jump_key(&mut self, key: Key) -> bool {
        let mut jump = self.review.find.take().expect("active jump");
        let mut pick = None;
        let mut follow = false;
        let mut update = false;
        match key {
            Key::Esc | Key::Ctrl('c') => {}
            Key::Backspace => {
                if !jump.labels.typed.is_empty() {
                    jump.labels.pop();
                } else {
                    jump.query.pop();
                    update = true;
                }
            }
            Key::Enter if jump.hits.len() == 1 => pick = Some(0),
            Key::Ctrl('i') if !jump.hits.is_empty() => pick = Some(0),
            Key::Char(c) if jump.hits.len() > 1 && (!jump.labels.typed.is_empty() || !jump.next.contains(&c.to_ascii_lowercase())) => match jump.labels.push(c.to_ascii_lowercase()) {
                Step::Pick(i) => pick = Some(i),
                Step::Wait => {}
                Step::Miss => {
                    jump.query.extend(jump.labels.typed.chars());
                    jump.query.push(c);
                    update = true;
                }
            },
            _ if jump.hits.len() == 1 && self.jump_motion(key, &jump) => {
                pick = Some(0);
                follow = true;
            }
            Key::Char(c) => {
                jump.query.push(c);
                update = true;
            }
            _ => {}
        }
        if pick.is_some() || matches!(key, Key::Esc | Key::Ctrl('c')) {
            self.markers();
            if let Some(index) = pick {
                let at = jump.hits[index].0;
                let r = &mut self.review;
                r.jump(at);
                if !follow && r.focus.is_none() {
                    r.anchor = Some(at);
                    r.cursor = at + jump.query.len() - 1;
                }
                if follow || key == Key::Enter || (key == Key::Ctrl('i') && r.focus.is_some()) {
                    self.highlight();
                    return self.review_key(key);
                }
                self.highlight();
            } else if let Some(f) = self.review.focus
                && f.scope != Scope::Text
            {
                self.show_focus(f);
            } else {
                let (a, b) = self.review.range();
                self.select(Select::Text(a, b));
            }
            return true;
        }
        let (top, height) = self.view_css();
        if update {
            jump.search(&self.review, &self.engine, (top, height));
            self.select(Select::Clear);
            let dirty = self.engine.preview_jump(&jump.hits, jump.query.len());
            self.invalidate(&dirty);
        }
        let labels = &jump.labels;
        let items: Vec<_> =
            jump.hits.iter().zip(&labels.all).filter(|(_, l)| l.starts_with(&labels.typed)).map(|((_, [x, y, w, h]), l)| ([x + w, *y, *w, *h], l.clone(), labels.typed.len())).collect();
        let dirty = self.engine.set_labels(&items, top, height);
        self.invalidate(&dirty);
        self.review.find = Some(jump);
        true
    }

    fn jump_motion(&self, key: Key, jump: &Jump) -> bool {
        let Key::Char(c) = key else { return matches!(key, Key::Left | Key::Right | Key::Up | Key::Down) };
        if jump.next.contains(&c.to_ascii_lowercase()) {
            return false;
        }
        let table = self.review.group_at(jump.hits[0].0).is_some_and(|f| self.review.groups[f.group].kind == "Table");
        c.is_ascii_digit() || if table { "hjklvrc".contains(c) } else { EXTEND.contains(c) || "jkvV".contains(c) }
    }
}
