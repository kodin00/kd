//! The prompt editor: a small multi-line text field with history.

use super::text::{clean, graphemes, width};

/// Prompts kept for the up arrow.
const MAX_HISTORY: usize = 200;

/// Text being written, and where the cursor is. `cursor` is always on a character boundary.
#[derive(Debug, Default, Clone)]
pub struct Composer {
    text: String,
    cursor: usize,
    history: Vec<String>,
    /// Which history entry is shown, if any.
    browsing: Option<usize>,
    /// What was being written before browsing started.
    draft: String,
}

impl Composer {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replaces everything and puts the cursor at the end.
    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
        self.browsing = None;
    }

    /// Empties the field and returns what was in it.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        self.browsing = None;
        std::mem::take(&mut self.text)
    }

    /// Adds a sent prompt to the history.
    pub fn remember(&mut self, text: &str) {
        if self.history.last().is_none_or(|last| last != text) {
            self.history.push(text.to_string());
        }
        if self.history.len() > MAX_HISTORY {
            self.history.remove(0);
        }
    }

    /// Types or pastes. Escape sequences in pasted text are dropped.
    pub fn insert(&mut self, text: &str) {
        let text = clean(&text.replace("\r\n", "\n").replace('\r', "\n"));
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.browsing = None;
    }

    pub fn left(&mut self) {
        self.cursor = self.before();
    }

    pub fn right(&mut self) {
        self.cursor = self.after();
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start();
    }

    pub fn word_right(&mut self) {
        let rest = &self.text[self.cursor..];
        let word = rest.trim_start();
        let end = word.find(char::is_whitespace).unwrap_or(word.len());
        self.cursor += rest.len() - word.len() + end;
    }

    /// Start of the line.
    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    /// End of the line. Returns false when already there.
    pub fn end(&mut self) -> bool {
        let end = self.line_end();
        let moved = end != self.cursor;
        self.cursor = end;
        moved
    }

    pub fn backspace(&mut self) {
        self.cut(self.before(), self.cursor);
    }

    pub fn delete(&mut self) {
        self.cut(self.cursor, self.after());
    }

    pub fn delete_word(&mut self) {
        self.cut(self.word_start(), self.cursor);
    }

    pub fn delete_to_start(&mut self) {
        self.cut(self.line_start(), self.cursor);
    }

    pub fn delete_to_end(&mut self) {
        self.cut(self.cursor, self.line_end());
    }

    /// One line up, or one prompt back in history from the first line.
    pub fn up(&mut self) {
        let start = self.line_start();
        if start > 0 {
            let column = width(&self.text[start..self.cursor]);
            self.cursor = start - 1;
            self.cursor = self.at_column(column);
            return;
        }
        let next = match self.browsing {
            None => self.history.len().checked_sub(1),
            Some(at) => at.checked_sub(1),
        };
        if let Some(at) = next {
            if self.browsing.is_none() {
                self.draft.clone_from(&self.text);
            }
            self.show(at);
        }
    }

    /// One line down, or one prompt forward in history from the last line.
    pub fn down(&mut self) {
        let end = self.line_end();
        if end < self.text.len() {
            let column = width(&self.text[self.line_start()..self.cursor]);
            self.cursor = end + 1;
            self.cursor = self.at_column(column);
        } else if let Some(at) = self.browsing {
            if at + 1 < self.history.len() {
                self.show(at + 1);
            } else {
                let draft = std::mem::take(&mut self.draft);
                self.set(&draft);
            }
        }
    }

    /// Visual rows at `room` cells wide, and the cursor's `(row, column)` among them.
    #[must_use]
    pub fn layout(&self, room: usize) -> (Vec<String>, (usize, usize)) {
        let room = room.max(1);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        let mut at = 0;
        for line in self.text.split('\n') {
            let mut row = String::new();
            let mut used = 0;
            for symbol in graphemes(line) {
                let size = width(&symbol);
                if used + size > room && used > 0 {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                if at == self.cursor {
                    cursor = (rows.len(), used);
                }
                at += symbol.len();
                used += size;
                row.push_str(&symbol);
            }
            if at == self.cursor {
                // A full row leaves no cell for the cursor, so it waits on the next one.
                if used >= room {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                }
                cursor = (rows.len(), used);
            }
            rows.push(row);
            at += 1;
        }
        (rows, cursor)
    }

    fn show(&mut self, at: usize) {
        if let Some(text) = self.history.get(at).cloned() {
            self.set(&text);
            self.browsing = Some(at);
        }
    }

    fn cut(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.cursor = from;
        self.browsing = None;
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |at| self.cursor + at)
    }

    fn word_start(&self) -> usize {
        let before = self.text[..self.cursor].trim_end();
        before
            .char_indices()
            .rfind(|(_, c)| c.is_whitespace())
            .map_or(0, |(at, c)| at + c.len_utf8())
    }

    fn before(&self) -> usize {
        let start = self.line_start();
        let last = graphemes(&self.text[start..self.cursor])
            .last()
            .map_or(1, String::len);
        self.cursor.saturating_sub(last)
    }

    fn after(&self) -> usize {
        let first = graphemes(&self.text[self.cursor..self.line_end()])
            .first()
            .map_or(1, String::len);
        (self.cursor + first).min(self.text.len())
    }

    /// The position in the cursor's line closest to a column.
    fn at_column(&self, column: usize) -> usize {
        let mut at = self.line_start();
        let mut used = 0;
        for symbol in graphemes(&self.text[at..self.line_end()]) {
            used += width(&symbol);
            if used > column {
                break;
            }
            at += symbol.len();
        }
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A composer written with `|` as the cursor.
    fn at(text: &str) -> Composer {
        let cursor = text.find('|').unwrap();
        Composer {
            text: text.replacen('|', "", 1),
            cursor,
            ..Composer::default()
        }
    }

    fn shown(composer: &Composer) -> String {
        let mut text = composer.text.clone();
        text.insert(composer.cursor, '|');
        text
    }

    fn after(text: &str, edit: impl Fn(&mut Composer)) -> String {
        let mut composer = at(text);
        edit(&mut composer);
        shown(&composer)
    }

    #[test]
    fn typing_and_pasting() {
        assert_eq!(after("a|c", |c| c.insert("b")), "ab|c");
        assert_eq!(
            after("|", |c| c.insert("x\r\ny\rz\x1b[31m\t!")),
            "x\ny\nz   !|"
        );
    }

    #[test]
    fn moving_and_deleting_by_character() {
        assert_eq!(after("ab|", Composer::left), "a|b");
        assert_eq!(after("|ab", Composer::left), "|ab");
        assert_eq!(after("ab|", Composer::right), "ab|");
        assert_eq!(after("a\n|b", Composer::left), "a|\nb");
        assert_eq!(after("a|\nb", Composer::right), "a\n|b");
        assert_eq!(after("👩‍🔧|x", Composer::backspace), "|x");
        assert_eq!(after("|éx", Composer::delete), "|x");
        assert_eq!(after("|", Composer::backspace), "|");
        assert_eq!(after("|", Composer::delete), "|");
    }

    #[test]
    fn moving_and_deleting_by_word_and_line() {
        assert_eq!(after("one two  |", Composer::word_left), "one |two  ");
        assert_eq!(
            after("one| two three", Composer::word_right),
            "one two| three"
        );
        assert_eq!(after("one two|", Composer::word_right), "one two|");
        assert_eq!(after("one two|", Composer::delete_word), "one |");
        assert_eq!(after("a\nbc|d", Composer::delete_to_start), "a\n|d");
        assert_eq!(after("b|cd\ne", Composer::delete_to_end), "b|\ne");
        assert_eq!(after("a\nbc|d\ne", Composer::home), "a\n|bcd\ne");
        assert_eq!(after("a\n|bcd\ne", |c| assert!(c.end())), "a\nbcd|\ne");
        assert_eq!(after("ab|", |c| assert!(!c.end())), "ab|");
    }

    #[test]
    fn arrows_move_between_lines_first() {
        assert_eq!(after("abc\nde|", Composer::up), "ab|c\nde");
        assert_eq!(after("日本\nde|", Composer::up), "日|本\nde");
        assert_eq!(after("abc|\nd", Composer::down), "abc\nd|");
        assert_eq!(after("abc|", Composer::down), "abc|");
    }

    #[test]
    fn history_keeps_the_draft() {
        let mut c = Composer::default();
        for text in ["one", "two", "two"] {
            c.remember(text);
        }
        c.set("draft");
        c.up();
        assert_eq!(c.text(), "two");
        c.up();
        c.up();
        assert_eq!(c.text(), "one");
        c.down();
        c.down();
        assert_eq!(c.text(), "draft");
        c.down();
        assert_eq!(c.take(), "draft");
        assert!(c.is_empty());
        for n in 0..MAX_HISTORY + 5 {
            c.remember(&n.to_string());
        }
        assert_eq!(c.history.len(), MAX_HISTORY);
    }

    #[test]
    fn layout_folds_and_tracks_the_cursor() {
        assert_eq!(at("|").layout(5), (vec![String::new()], (0, 0)));
        assert_eq!(
            at("abcde|f").layout(3),
            (vec!["abc".into(), "def".into()], (1, 2))
        );
        assert_eq!(
            at("abc|").layout(3),
            (vec!["abc".into(), String::new()], (1, 0))
        );
        assert_eq!(
            at("a\n|b").layout(3),
            (vec!["a".into(), "b".into()], (1, 0))
        );
        assert_eq!(at("日|本").layout(0).1, (1, 0));
    }
}
