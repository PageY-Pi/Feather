//! Multiline prompt input buffer with cursor, word motion and undo.
//!
//! Mirrors the opencode textarea behaviour the TUI needs: cursor offset,
//! insert/delete, word-forward/backward, line/home/end, kill to line end/start,
//! delete-line, undo/redo snapshots, and soft-wrap display into rows of
//! (line, column) with a reverse-video cursor cell.

#[derive(Clone, Debug, Default)]
pub struct Editor {
    pub text: String,
    /// Cursor position in bytes (always on a char boundary).
    pub cursor: usize,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    Home,
    End,
    BufferStart,
    BufferEnd,
}

impl Editor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.len();
        self.undo.clear();
        self.redo.clear();
    }

    pub fn clear(&mut self) {
        if !self.text.is_empty() {
            self.push_undo();
        }
        self.text.clear();
        self.cursor = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn push_undo(&mut self) {
        self.undo.push((self.text.clone(), self.cursor));
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn snapshot(&mut self) {
        self.push_undo();
    }

    pub fn undo(&mut self) -> bool {
        if let Some((text, cursor)) = self.undo.pop() {
            let cur = (std::mem::replace(&mut self.text, text), self.cursor);
            self.redo.push(cur);
            self.cursor = cursor.min(self.text.len());
            self.snap_cursor();
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some((text, cursor)) = self.redo.pop() {
            let cur = (std::mem::replace(&mut self.text, text), self.cursor);
            self.undo.push(cur);
            self.cursor = cursor.min(self.text.len());
            self.snap_cursor();
            true
        } else {
            false
        }
    }

    pub fn insert_char(&mut self, ch: char) {
        self.push_undo();
        self.text.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
    }

    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.push_undo();
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.cursor, &normalized);
        self.cursor += normalized.len();
    }

    fn prev_char(&self) -> Option<usize> {
        if self.cursor == 0 {
            None
        } else {
            self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
        }
    }

    fn next_char(&self) -> Option<usize> {
        self.text[self.cursor..]
            .chars()
            .next()
            .map(|c| self.cursor + c.len_utf8())
    }

    pub fn backspace(&mut self) -> bool {
        let Some(prev) = self.prev_char() else {
            return false;
        };
        self.push_undo();
        self.text.drain(prev..self.cursor);
        self.cursor = prev;
        true
    }

    pub fn delete(&mut self) -> bool {
        let Some(next) = self.next_char() else {
            return false;
        };
        self.push_undo();
        self.text.drain(self.cursor..next);
        true
    }

    pub fn delete_line(&mut self) {
        let start = self.line_start(self.cursor);
        let end = self.line_end(self.cursor);
        let mut end = end;
        if self.text[end..].starts_with('\n') {
            end += 1;
        }
        if start == end {
            return;
        }
        self.push_undo();
        self.text.drain(start..end);
        self.cursor = start;
    }

    pub fn kill_to_line_end(&mut self) {
        let end = self.line_end(self.cursor);
        if end == self.cursor {
            return;
        }
        self.push_undo();
        self.text.drain(self.cursor..end);
    }

    pub fn kill_to_line_start(&mut self) {
        let start = self.line_start(self.cursor);
        if start == self.cursor {
            return;
        }
        self.push_undo();
        self.text.drain(start..self.cursor);
        self.cursor = start;
    }

    fn line_start(&self, pos: usize) -> usize {
        self.text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0)
    }

    fn line_end(&self, pos: usize) -> usize {
        self.text[pos..]
            .find('\n')
            .map(|i| pos + i)
            .unwrap_or(self.text.len())
    }

    fn snap_cursor(&mut self) {
        if self.cursor > self.text.len() {
            self.cursor = self.text.len();
        }
        while self.cursor > 0 && !self.text.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
    }

    /// Move the cursor per key direction.
    pub fn move_cursor(&mut self, dir: Dir) {
        match dir {
            Dir::Left => {
                if let Some(p) = self.prev_char() {
                    self.cursor = p;
                }
            }
            Dir::Right => {
                if let Some(n) = self.next_char() {
                    self.cursor = n;
                }
            }
            Dir::Up => self.move_vertical(-1),
            Dir::Down => self.move_vertical(1),
            Dir::WordLeft => self.cursor = self.word_left(self.cursor),
            Dir::WordRight => self.cursor = self.word_right(self.cursor),
            Dir::Home => self.cursor = self.line_start(self.cursor),
            Dir::End => self.cursor = self.line_end(self.cursor),
            Dir::BufferStart => self.cursor = 0,
            Dir::BufferEnd => self.cursor = self.text.len(),
        }
    }

    fn move_vertical(&mut self, delta: i32) {
        let start = self.line_start(self.cursor);
        let col = self.text[start..self.cursor].chars().count();
        if delta < 0 {
            if start == 0 {
                self.cursor = 0;
                return;
            }
            let prev_end = start - 1;
            let prev_start = self.line_start(prev_end);
            self.cursor = self.offset_at_col(prev_start, prev_end, col);
        } else {
            let end = self.line_end(self.cursor);
            if end >= self.text.len() {
                self.cursor = self.text.len();
                return;
            }
            let next_start = end + 1;
            let next_end = self.line_end(next_start);
            self.cursor = self.offset_at_col(next_start, next_end, col);
        }
    }

    fn offset_at_col(&self, start: usize, end: usize, col: usize) -> usize {
        self.text[start..end]
            .char_indices()
            .nth(col)
            .map(|(i, _)| start + i)
            .unwrap_or(end)
    }

    fn word_left(&self, pos: usize) -> usize {
        let mut p = pos;
        // skip whitespace
        while let Some(prev) = self.text[..p].char_indices().next_back() {
            if prev.1.is_whitespace() {
                p = prev.0;
            } else {
                break;
            }
        }
        while let Some(prev) = self.text[..p].char_indices().next_back() {
            if prev.1.is_whitespace() {
                break;
            }
            p = prev.0;
        }
        p
    }

    fn word_right(&self, pos: usize) -> usize {
        let mut p = pos;
        let mut iter = self.text[p..].char_indices().peekable();
        while let Some(&(i, c)) = iter.peek() {
            if c.is_whitespace() {
                p = pos + i + c.len_utf8();
                iter.next();
            } else {
                break;
            }
        }
        while let Some(&(i, c)) = iter.peek() {
            if c.is_whitespace() {
                break;
            }
            p = pos + i + c.len_utf8();
            iter.next();
        }
        p
    }

    /// The text before the cursor on its current line, for the `!shell`
    /// prefix and `exit` checks.
    pub fn current_line_before_cursor(&self) -> &str {
        let start = self.line_start(self.cursor);
        &self.text[start..self.cursor]
    }

    pub fn cursor_at_buffer_start(&self) -> bool {
        self.cursor == 0
    }

    pub fn cursor_at_line_start(&self) -> bool {
        self.cursor == self.line_start(self.cursor)
    }
}

/// One visual row of the editor. `text` is the row's characters with the
/// cursor rendered as a highlighted span at column `cursor_col` if present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualRow {
    pub line_index: usize,
    pub text: String,
    /// Cursor column (in chars) on this row, if the cursor is here.
    pub cursor_col: Option<usize>,
    /// True when this row is the last wrapped row of its source line.
    pub line_end: bool,
}

/// Wrap the editor contents to `width` display columns and locate the cursor.
/// The returned list has at least one row. `cursor_row` indexes it.
pub fn visual_rows(ed: &Editor, width: usize) -> (Vec<VisualRow>, usize) {
    let width = width.max(1);
    let mut rows: Vec<VisualRow> = Vec::new();
    let mut cursor_row = 0usize;
    let mut offset = 0usize;
    let cursor = ed.cursor.min(ed.text.len());

    for (line_index, line) in ed.text.split('\n').enumerate() {
        let line_start = offset;
        let line_end = offset + line.len();
        let cursor_in_line = cursor >= line_start && cursor <= line_end;

        // Break the line into visual chunks by display width (char-based, tabs = 4).
        let mut chars: Vec<(usize, char, usize)> = Vec::new(); // (offset, ch, width)
        let mut col = 0usize;
        for (i, ch) in line.char_indices() {
            let w = if ch == '\t' {
                4 - (col % 4)
            } else {
                unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0)
            };
            chars.push((line_start + i, ch, w.max(if ch == '\t' { 1 } else { 0 })));
            col += w;
        }
        // Split into rows when display width exceeds `width`.
        let mut row_start_idx = 0usize;
        let mut row_width = 0usize;
        let mut idx = 0usize;
        let mut chunk_rows: Vec<(usize, usize)> = Vec::new(); // char index ranges
        while idx < chars.len() {
            let w = if chars[idx].1 == '\t' {
                4 - (row_width % 4)
            } else {
                chars[idx].2
            };
            if row_width + w > width && idx > row_start_idx {
                chunk_rows.push((row_start_idx, idx));
                row_start_idx = idx;
                row_width = 0;
                continue;
            }
            row_width += w;
            idx += 1;
        }
        chunk_rows.push((row_start_idx, chars.len()));
        if chars.is_empty() {
            chunk_rows.clear();
            chunk_rows.push((0, 0));
        }

        for (ri, (a, b)) in chunk_rows.iter().enumerate() {
            let mut text = String::new();
            let mut cursor_col = None;
            for ci in *a..*b {
                let (off, ch, _) = chars[ci];
                if cursor_in_line && off == cursor && cursor_col.is_none() {
                    cursor_col = Some(text.chars().count());
                }
                if ch == '\t' {
                    text.push_str("    ");
                } else {
                    text.push(ch);
                }
            }
            if cursor_in_line && cursor == line_end && cursor_col.is_none() {
                cursor_col = Some(text.chars().count());
            }
            let is_last = ri + 1 == chunk_rows.len();
            rows.push(VisualRow {
                line_index,
                text,
                cursor_col,
                line_end: is_last,
            });
            if cursor_col.is_some() && cursor >= line_start && cursor <= line_end {
                cursor_row = rows.len() - 1;
            }
        }
        offset = line_end + 1; // skip the split newline
    }
    if rows.is_empty() {
        rows.push(VisualRow {
            line_index: 0,
            text: String::new(),
            cursor_col: Some(0),
            line_end: true,
        });
    }
    (rows, cursor_row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_backspace() {
        let mut ed = Editor::new();
        ed.insert_str("hello");
        assert_eq!(ed.text, "hello");
        ed.insert_char('!');
        assert_eq!(ed.text, "hello!");
        ed.backspace();
        assert_eq!(ed.text, "hello");
        ed.move_cursor(Dir::Home);
        ed.insert_str("> ");
        assert_eq!(ed.text, "> hello");
    }

    #[test]
    fn word_motion_and_kills() {
        let mut ed = Editor::new();
        ed.insert_str("fix the bug now");
        ed.move_cursor(Dir::WordLeft);
        assert_eq!(ed.cursor, 12); // before "now"
        ed.move_cursor(Dir::WordLeft);
        assert_eq!(ed.cursor, 8); // before "bug"
        ed.move_cursor(Dir::WordRight);
        assert_eq!(ed.cursor, 11);
        let mut ed = Editor::new();
        ed.insert_str("one\ntwo\nthree");
        ed.move_cursor(Dir::Up);
        ed.move_cursor(Dir::Home);
        ed.kill_to_line_end();
        assert_eq!(ed.text, "one\ntwo\nthree".replace("two", ""));
    }

    #[test]
    fn undo_redo_roundtrip() {
        let mut ed = Editor::new();
        ed.insert_str("a");
        ed.insert_str("b");
        assert_eq!(ed.text, "ab");
        assert!(ed.undo());
        assert_eq!(ed.text, "a");
        assert!(ed.redo());
        assert_eq!(ed.text, "ab");
    }

    #[test]
    fn visual_rows_wrap_and_track_cursor() {
        let mut ed = Editor::new();
        ed.insert_str("abcdefghij");
        let (rows, cursor_row) = visual_rows(&ed, 4);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].text, "abcd");
        assert_eq!(rows[1].text, "efgh");
        assert_eq!(rows[2].text, "ij");
        assert_eq!(cursor_row, 2);
        assert_eq!(rows[2].cursor_col, Some(2));
    }

    #[test]
    fn empty_editor_has_one_row() {
        let ed = Editor::new();
        let (rows, cursor_row) = visual_rows(&ed, 10);
        assert_eq!(rows.len(), 1);
        assert_eq!(cursor_row, 0);
        assert_eq!(rows[0].cursor_col, Some(0));
    }
}
