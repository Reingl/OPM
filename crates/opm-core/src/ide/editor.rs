//! Code editor buffer engine: UTF-8 safe editing, multi-tab workspace, split layouts,
//! undo/redo, search & replace, bracket matching, auto-indent, syntax highlighting,
//! and atomic unsaved-work recovery snapshots.

use crate::ide::Language;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum undo snapshots kept per open buffer (memory-conscious for Termux).
pub const MAX_UNDO_DEPTH: usize = 128;

/// Split pane arrangement for editing multiple buffers simultaneously.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitLayout {
    Single,
    Horizontal,
    Vertical,
}

impl SplitLayout {
    pub fn cycle(self) -> Self {
        match self {
            Self::Single => Self::Vertical,
            Self::Vertical => Self::Horizontal,
            Self::Horizontal => Self::Single,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Vertical => "split-v",
            Self::Horizontal => "split-h",
        }
    }
}

/// Semantic syntax token kinds for editor rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Plain,
    Keyword,
    TypeName,
    StringLit,
    Comment,
    Number,
    Attribute,
    Operator,
    Punctuation,
}

/// Token span covering a slice of a line (byte ranges are always valid UTF-8 boundaries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxToken {
    pub kind: TokenKind,
    pub text: String,
}

/// Position in a buffer (0-indexed line and UTF-8 char column).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    pub line: usize,
    pub col: usize,
}

/// Match location returned by search operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub line: usize,
    pub col: usize,
    pub len_chars: usize,
}

#[derive(Debug, Clone)]
struct UndoSnapshot {
    lines: Vec<String>,
    cursor: Cursor,
    dirty: bool,
}

/// An open file or scratch buffer in the IDE editor.
#[derive(Debug, Clone)]
pub struct EditorBuffer {
    pub id: usize,
    pub path: Option<PathBuf>,
    pub title: String,
    pub language: Language,
    pub lines: Vec<String>,
    pub cursor: Cursor,
    pub scroll_row: usize,
    pub scroll_col: usize,
    pub dirty: bool,
    pub read_only: bool,
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    last_search: Option<String>,
}

impl EditorBuffer {
    pub fn new_scratch(id: usize, title: impl Into<String>) -> Self {
        Self {
            id,
            path: None,
            title: title.into(),
            language: Language::PlainText,
            lines: vec![String::new()],
            cursor: Cursor::default(),
            scroll_row: 0,
            scroll_col: 0,
            dirty: false,
            read_only: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_search: None,
        }
    }

    pub fn from_file(id: usize, path: PathBuf) -> Result<Self, String> {
        let bytes = fs::read(&path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        // Reject obvious binary files safely to avoid corrupting terminal or RAM.
        if bytes.iter().take(4096).any(|b| *b == 0) {
            return Err(format!("Cannot open binary file: {}", path.display()));
        }
        let content = String::from_utf8(bytes)
            .map_err(|_| format!("File is not valid UTF-8: {}", path.display()))?;
        Ok(Self::from_content(id, Some(path), &content))
    }

    pub fn from_content(id: usize, path: Option<PathBuf>, content: &str) -> Self {
        let mut lines: Vec<String> = content
            .split('\n')
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let mut language = path
            .as_deref()
            .map(Language::from_path)
            .unwrap_or(Language::PlainText);
        if language == Language::PlainText {
            if let Some(first) = lines.first() {
                if let Some(detected) = Language::from_shebang(first) {
                    language = detected;
                }
            }
        }
        let title = path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("untitled")
            .to_string();
        Self {
            id,
            path,
            title,
            language,
            lines,
            cursor: Cursor::default(),
            scroll_row: 0,
            scroll_col: 0,
            dirty: false,
            read_only: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_search: None,
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn current_line_len(&self) -> usize {
        self.lines
            .get(self.cursor.line)
            .map(|l| l.chars().count())
            .unwrap_or(0)
    }

    fn snapshot(&mut self) {
        if self.undo_stack.len() >= MAX_UNDO_DEPTH {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(UndoSnapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
            dirty: self.dirty,
        });
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(UndoSnapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
            dirty: self.dirty,
        });
        self.lines = prev.lines;
        self.cursor = prev.cursor;
        self.dirty = prev.dirty;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(UndoSnapshot {
            lines: self.lines.clone(),
            cursor: self.cursor,
            dirty: self.dirty,
        });
        self.lines = next.lines;
        self.cursor = next.cursor;
        self.dirty = next.dirty;
        true
    }

    pub fn insert_char(&mut self, ch: char) {
        if self.read_only {
            return;
        }
        self.snapshot();
        let line = &mut self.lines[self.cursor.line];
        let byte_idx = char_to_byte(line, self.cursor.col);
        line.insert(byte_idx, ch);
        self.cursor.col += 1;
        self.dirty = true;
    }

    pub fn insert_str(&mut self, s: &str) {
        if self.read_only || s.is_empty() {
            return;
        }
        self.snapshot();
        let line = &mut self.lines[self.cursor.line];
        let byte_idx = char_to_byte(line, self.cursor.col);
        line.insert_str(byte_idx, s);
        self.cursor.col += s.chars().count();
        self.dirty = true;
    }

    pub fn insert_tab(&mut self, tab_width: usize, insert_spaces: bool) {
        if insert_spaces {
            let spaces = " ".repeat(tab_width.max(1));
            self.insert_str(&spaces);
        } else {
            self.insert_char('\t');
        }
    }

    pub fn insert_newline(&mut self, auto_indent: bool, tab_width: usize, insert_spaces: bool) {
        if self.read_only {
            return;
        }
        self.snapshot();
        let current = &self.lines[self.cursor.line];
        let byte_idx = char_to_byte(current, self.cursor.col);
        let right = current[byte_idx..].to_string();
        let left = current[..byte_idx].to_string();

        let indent = if auto_indent {
            let base: String = left
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            let trimmed = left.trim_end();
            let extra = if trimmed.ends_with('{')
                || trimmed.ends_with('[')
                || trimmed.ends_with('(')
                || (self.language == Language::Python && trimmed.ends_with(':'))
            {
                if insert_spaces {
                    " ".repeat(tab_width.max(1))
                } else {
                    "\t".to_string()
                }
            } else {
                String::new()
            };
            format!("{base}{extra}")
        } else {
            String::new()
        };

        let new_col = indent.chars().count();
        self.lines[self.cursor.line] = left;
        self.cursor.line += 1;
        self.lines
            .insert(self.cursor.line, format!("{indent}{right}"));
        self.cursor.col = new_col;
        self.dirty = true;
    }

    pub fn backspace(&mut self) {
        if self.read_only {
            return;
        }
        if self.cursor.col == 0 && self.cursor.line == 0 {
            return;
        }
        self.snapshot();
        if self.cursor.col > 0 {
            let line = &mut self.lines[self.cursor.line];
            let start = char_to_byte(line, self.cursor.col - 1);
            let end = char_to_byte(line, self.cursor.col);
            line.replace_range(start..end, "");
            self.cursor.col -= 1;
        } else {
            let cur = self.lines.remove(self.cursor.line);
            self.cursor.line -= 1;
            let prev = &mut self.lines[self.cursor.line];
            self.cursor.col = prev.chars().count();
            prev.push_str(&cur);
        }
        self.dirty = true;
    }

    pub fn delete_forward(&mut self) {
        if self.read_only {
            return;
        }
        let line_len = self.current_line_len();
        if self.cursor.col == line_len && self.cursor.line + 1 >= self.lines.len() {
            return;
        }
        self.snapshot();
        if self.cursor.col < line_len {
            let line = &mut self.lines[self.cursor.line];
            let start = char_to_byte(line, self.cursor.col);
            let end = char_to_byte(line, self.cursor.col + 1);
            line.replace_range(start..end, "");
        } else {
            let next = self.lines.remove(self.cursor.line + 1);
            self.lines[self.cursor.line].push_str(&next);
        }
        self.dirty = true;
    }

    pub fn move_left(&mut self) {
        if self.cursor.col > 0 {
            self.cursor.col -= 1;
        } else if self.cursor.line > 0 {
            self.cursor.line -= 1;
            self.cursor.col = self.current_line_len();
        }
    }

    pub fn move_right(&mut self) {
        let len = self.current_line_len();
        if self.cursor.col < len {
            self.cursor.col += 1;
        } else if self.cursor.line + 1 < self.lines.len() {
            self.cursor.line += 1;
            self.cursor.col = 0;
        }
    }

    pub fn move_up(&mut self) {
        if self.cursor.line > 0 {
            self.cursor.line -= 1;
            self.cursor.col = self.cursor.col.min(self.current_line_len());
        }
    }

    pub fn move_down(&mut self) {
        if self.cursor.line + 1 < self.lines.len() {
            self.cursor.line += 1;
            self.cursor.col = self.cursor.col.min(self.current_line_len());
        }
    }

    pub fn move_home(&mut self) {
        self.cursor.col = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor.col = self.current_line_len();
    }

    pub fn page_up(&mut self, height: usize) {
        let step = height.max(1);
        self.cursor.line = self.cursor.line.saturating_sub(step);
        self.cursor.col = self.cursor.col.min(self.current_line_len());
    }

    pub fn page_down(&mut self, height: usize) {
        let step = height.max(1);
        self.cursor.line = (self.cursor.line + step).min(self.lines.len().saturating_sub(1));
        self.cursor.col = self.cursor.col.min(self.current_line_len());
    }

    /// Jump to 1-indexed line & column.
    pub fn goto_location(&mut self, line_1idx: usize, col_1idx: usize) {
        let line = line_1idx
            .saturating_sub(1)
            .min(self.lines.len().saturating_sub(1));
        self.cursor.line = line;
        let len = self.current_line_len();
        self.cursor.col = col_1idx.saturating_sub(1).min(len);
    }

    pub fn ensure_cursor_visible(&mut self, viewport_rows: usize, viewport_cols: usize) {
        let vr = viewport_rows.max(1);
        let vc = viewport_cols.max(1);
        if self.cursor.line < self.scroll_row {
            self.scroll_row = self.cursor.line;
        } else if self.cursor.line >= self.scroll_row + vr {
            self.scroll_row = self.cursor.line + 1 - vr;
        }
        if self.cursor.col < self.scroll_col {
            self.scroll_col = self.cursor.col;
        } else if self.cursor.col >= self.scroll_col + vc {
            self.scroll_col = self.cursor.col + 1 - vc;
        }
    }

    /// Atomically save the buffer to its path (or `override_path`).
    pub fn save(&mut self, override_path: Option<&Path>) -> Result<PathBuf, String> {
        let target = override_path
            .map(Path::to_path_buf)
            .or_else(|| self.path.clone())
            .ok_or_else(|| {
                "Buffer has no associated file path (specify a filename).".to_string()
            })?;
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create directory {}: {e}", parent.display()))?;
            }
        }
        let tmp = target.with_file_name(format!(
            ".{}.{}.opm-tmp",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("buffer"),
            std::process::id()
        ));
        let data = self.text();
        fs::write(&tmp, data.as_bytes())
            .map_err(|e| format!("Cannot write temporary file {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &target).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Cannot finalize save to {}: {e}", target.display())
        })?;
        self.path = Some(target.clone());
        self.language = Language::from_path(&target);
        if let Some(name) = target.file_name().and_then(|n| n.to_str()) {
            self.title = name.to_string();
        }
        self.dirty = false;
        Ok(target)
    }

    /// Find all occurrences of `query` in this buffer.
    pub fn find_all(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let q = if case_sensitive {
            query.to_string()
        } else {
            query.to_ascii_lowercase()
        };
        let q_len = query.chars().count();
        let mut hits = Vec::new();
        for (line_idx, line) in self.lines.iter().enumerate() {
            let hay = if case_sensitive {
                line.clone()
            } else {
                line.to_ascii_lowercase()
            };
            let mut byte_pos = 0;
            while let Some(rel) = hay[byte_pos..].find(&q) {
                let start_byte = byte_pos + rel;
                let col = hay[..start_byte].chars().count();
                hits.push(SearchMatch {
                    line: line_idx,
                    col,
                    len_chars: q_len,
                });
                byte_pos = start_byte + q.len().max(1);
            }
        }
        hits
    }

    /// Jump to the next match after the current cursor position (wrapping around).
    pub fn find_next(&mut self, query: &str, case_sensitive: bool) -> Option<SearchMatch> {
        let hits = self.find_all(query, case_sensitive);
        if hits.is_empty() {
            return None;
        }
        self.last_search = Some(query.to_string());
        let chosen = hits
            .iter()
            .copied()
            .find(|m| (m.line, m.col) > (self.cursor.line, self.cursor.col))
            .unwrap_or(hits[0]);
        self.cursor.line = chosen.line;
        self.cursor.col = chosen.col;
        Some(chosen)
    }

    /// Replace all occurrences of `query` with `replacement`. Returns replacement count.
    pub fn replace_all(&mut self, query: &str, replacement: &str, case_sensitive: bool) -> usize {
        if self.read_only || query.is_empty() {
            return 0;
        }
        let hits = self.find_all(query, case_sensitive);
        if hits.is_empty() {
            return 0;
        }
        self.snapshot();
        let mut count = 0usize;
        if case_sensitive {
            for line in &mut self.lines {
                let n = line.matches(query).count();
                if n > 0 {
                    *line = line.replace(query, replacement);
                    count += n;
                }
            }
        } else {
            let q_lower = query.to_ascii_lowercase();
            let q_len_chars = query.chars().count();
            for line in &mut self.lines {
                let mut out = String::with_capacity(line.len());
                let chars: Vec<char> = line.chars().collect();
                let mut i = 0;
                while i < chars.len() {
                    if i + q_len_chars <= chars.len() {
                        let cand: String = chars[i..i + q_len_chars].iter().collect();
                        if cand.to_ascii_lowercase() == q_lower {
                            out.push_str(replacement);
                            i += q_len_chars;
                            count += 1;
                            continue;
                        }
                    }
                    out.push(chars[i]);
                    i += 1;
                }
                *line = out;
            }
        }
        if count > 0 {
            self.dirty = true;
            self.cursor.col = self.cursor.col.min(self.current_line_len());
        }
        count
    }

    /// Find the matching bracket (`()`, `[]`, `{}`) for the character at the cursor.
    pub fn find_matching_bracket(&self) -> Option<Cursor> {
        let line = self.lines.get(self.cursor.line)?;
        let chars: Vec<char> = line.chars().collect();
        let ch = *chars.get(self.cursor.col).or_else(|| {
            if self.cursor.col > 0 {
                chars.get(self.cursor.col - 1)
            } else {
                None
            }
        })?;
        let start_col = if chars.get(self.cursor.col) == Some(&ch) {
            self.cursor.col
        } else {
            self.cursor.col.saturating_sub(1)
        };
        let (target, forward) = match ch {
            '(' => (')', true),
            '[' => (']', true),
            '{' => ('}', true),
            ')' => ('(', false),
            ']' => ('[', false),
            '}' => ('{', false),
            _ => return None,
        };

        let mut depth = 0i32;
        if forward {
            for l_idx in self.cursor.line..self.lines.len() {
                let lc: Vec<char> = self.lines[l_idx].chars().collect();
                let start = if l_idx == self.cursor.line {
                    start_col
                } else {
                    0
                };
                for (c_idx, &c) in lc.iter().enumerate().skip(start) {
                    if c == ch {
                        depth += 1;
                    } else if c == target {
                        depth -= 1;
                        if depth == 0 {
                            return Some(Cursor {
                                line: l_idx,
                                col: c_idx,
                            });
                        }
                    }
                }
            }
        } else {
            for l_idx in (0..=self.cursor.line).rev() {
                let lc: Vec<char> = self.lines[l_idx].chars().collect();
                let end = if l_idx == self.cursor.line {
                    start_col
                } else {
                    lc.len().saturating_sub(1)
                };
                if lc.is_empty() {
                    continue;
                }
                for c_idx in (0..=end.min(lc.len() - 1)).rev() {
                    let c = lc[c_idx];
                    if c == ch {
                        depth += 1;
                    } else if c == target {
                        depth -= 1;
                        if depth == 0 {
                            return Some(Cursor {
                                line: l_idx,
                                col: c_idx,
                            });
                        }
                    }
                }
            }
        }
        None
    }
}

/// Manages multiple open editor tabs and optional split-pane editing.
#[derive(Debug, Clone)]
pub struct EditorTabs {
    pub buffers: Vec<EditorBuffer>,
    pub active: usize,
    pub split_secondary: Option<usize>,
    pub layout: SplitLayout,
    next_id: usize,
}

impl Default for EditorTabs {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorTabs {
    pub fn new() -> Self {
        Self {
            buffers: vec![EditorBuffer::new_scratch(1, "scratch")],
            active: 0,
            split_secondary: None,
            layout: SplitLayout::Single,
            next_id: 2,
        }
    }

    pub fn active_buf(&self) -> &EditorBuffer {
        &self.buffers[self.active]
    }

    pub fn active_buf_mut(&mut self) -> &mut EditorBuffer {
        &mut self.buffers[self.active]
    }

    pub fn open_file(&mut self, path: PathBuf, max_tabs: usize) -> Result<usize, String> {
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if let Some(idx) = self.buffers.iter().position(|b| {
            b.path.as_deref().is_some_and(|p| {
                fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()) == canonical
            })
        }) {
            self.active = idx;
            return Ok(idx);
        }
        if self.buffers.len() >= max_tabs.max(1) {
            return Err(format!("Maximum open tab limit ({max_tabs}) reached."));
        }
        let id = self.next_id;
        self.next_id += 1;
        let buf = EditorBuffer::from_file(id, path)?;
        // Replace untouched initial empty scratch buffer for a cleaner workspace.
        if self.buffers.len() == 1
            && self.buffers[0].path.is_none()
            && !self.buffers[0].dirty
            && self.buffers[0].lines.len() == 1
            && self.buffers[0].lines[0].is_empty()
        {
            self.buffers[0] = buf;
            self.active = 0;
            return Ok(0);
        }
        self.buffers.push(buf);
        self.active = self.buffers.len() - 1;
        Ok(self.active)
    }

    pub fn new_scratch_tab(&mut self, max_tabs: usize) -> Result<usize, String> {
        if self.buffers.len() >= max_tabs.max(1) {
            return Err(format!("Maximum open tab limit ({max_tabs}) reached."));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.buffers
            .push(EditorBuffer::new_scratch(id, format!("scratch-{id}")));
        self.active = self.buffers.len() - 1;
        Ok(self.active)
    }

    pub fn next_tab(&mut self) {
        if !self.buffers.is_empty() {
            self.active = (self.active + 1) % self.buffers.len();
        }
    }

    pub fn prev_tab(&mut self) {
        if !self.buffers.is_empty() {
            self.active = (self.active + self.buffers.len() - 1) % self.buffers.len();
        }
    }

    pub fn toggle_split(&mut self) {
        self.layout = self.layout.cycle();
        if self.layout == SplitLayout::Single {
            self.split_secondary = None;
        } else if self.buffers.len() > 1 {
            self.split_secondary = Some((self.active + 1) % self.buffers.len());
        } else {
            self.split_secondary = Some(self.active);
        }
    }

    pub fn has_unsaved(&self) -> bool {
        self.buffers.iter().any(|b| b.dirty)
    }

    pub fn unsaved_titles(&self) -> Vec<String> {
        self.buffers
            .iter()
            .filter(|b| b.dirty)
            .map(|b| b.title.clone())
            .collect()
    }

    /// Close active tab. Refuses if dirty unless `force` is true (unsaved-change protection).
    pub fn close_active(&mut self, force: bool) -> Result<(), String> {
        if self.buffers[self.active].dirty && !force {
            return Err(format!(
                "Buffer '{}' has unsaved changes. Save first or confirm discard.",
                self.buffers[self.active].title
            ));
        }
        if self.buffers.len() == 1 {
            self.buffers[0] = EditorBuffer::new_scratch(self.next_id, "scratch");
            self.next_id += 1;
            self.active = 0;
            self.split_secondary = None;
            return Ok(());
        }
        self.buffers.remove(self.active);
        if self.active >= self.buffers.len() {
            self.active = self.buffers.len() - 1;
        }
        if let Some(sec) = self.split_secondary {
            if sec >= self.buffers.len() {
                self.split_secondary = Some(self.buffers.len() - 1);
            }
        }
        Ok(())
    }
}

/// Snapshot metadata persisted for unsaved-work crash recovery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoverySnapshot {
    pub original_path: Option<PathBuf>,
    pub title: String,
    pub saved_at_unix: u64,
    pub content: String,
}

fn recovery_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("ide-recovery")
}

fn recovery_key(path: Option<&Path>, title: &str) -> String {
    let mut h = Sha256::new();
    if let Some(p) = path {
        h.update(p.to_string_lossy().as_bytes());
    } else {
        h.update(b"scratch:");
        h.update(title.as_bytes());
    }
    let hex = format!("{:x}", h.finalize());
    hex[..16].to_string()
}

/// Atomically persist an unsaved buffer snapshot into `<data_dir>/ide-recovery/`.
pub fn save_recovery_snapshot(data_dir: &Path, buf: &EditorBuffer) -> Result<PathBuf, String> {
    if !buf.dirty {
        return Ok(recovery_dir(data_dir));
    }
    let dir = recovery_dir(data_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("Cannot create recovery dir: {e}"))?;
    let snap = RecoverySnapshot {
        original_path: buf.path.clone(),
        title: buf.title.clone(),
        saved_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        content: buf.text(),
    };
    let json = serde_json::to_string(&snap).map_err(|e| e.to_string())?;
    let key = recovery_key(buf.path.as_deref(), &buf.title);
    let dest = dir.join(format!("{key}.json"));
    let tmp = dir.join(format!(".{key}.{}.tmp", std::process::id()));
    fs::write(&tmp, json).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })?;
    Ok(dest)
}

/// Clear recovery snapshot after a clean save or confirmed discard.
pub fn clear_recovery_snapshot(data_dir: &Path, path: Option<&Path>, title: &str) {
    let key = recovery_key(path, title);
    let _ = fs::remove_file(recovery_dir(data_dir).join(format!("{key}.json")));
}

/// List all available unsaved-work recovery snapshots.
pub fn list_recovery_snapshots(data_dir: &Path) -> Vec<RecoverySnapshot> {
    let dir = recovery_dir(data_dir);
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.filter_map(Result::ok) {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&p) {
            if let Ok(snap) = serde_json::from_str::<RecoverySnapshot>(&raw) {
                out.push(snap);
            }
        }
    }
    out.sort_by(|a, b| b.saved_at_unix.cmp(&a.saved_at_unix));
    out
}

/// Lightweight single-line syntax tokenizer supporting all OPM IDE languages.
pub fn tokenize_line(lang: Language, line: &str) -> Vec<SyntaxToken> {
    if lang == Language::PlainText || lang == Language::Markdown {
        if lang == Language::Markdown && line.trim_start().starts_with('#') {
            return vec![SyntaxToken {
                kind: TokenKind::Keyword,
                text: line.to_string(),
            }];
        }
        return vec![SyntaxToken {
            kind: TokenKind::Plain,
            text: line.to_string(),
        }];
    }

    let mut tokens = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let comment_prefix = lang.comment_prefix();

    while i < chars.len() {
        // Line comment
        if let Some(cp) = comment_prefix {
            let cp_chars: Vec<char> = cp.chars().collect();
            if i + cp_chars.len() <= chars.len() && chars[i..i + cp_chars.len()] == cp_chars[..] {
                tokens.push(SyntaxToken {
                    kind: TokenKind::Comment,
                    text: chars[i..].iter().collect(),
                });
                break;
            }
        }

        let c = chars[i];

        // Attribute / decorator
        if (lang == Language::Rust && c == '#' && chars.get(i + 1) == Some(&'['))
            || (lang == Language::Python && c == '@')
        {
            let start = i;
            while i < chars.len() && (lang != Language::Python || !chars[i].is_whitespace()) {
                i += 1;
                if lang == Language::Rust && chars[i - 1] == ']' {
                    break;
                }
            }
            tokens.push(SyntaxToken {
                kind: TokenKind::Attribute,
                text: chars[start..i].iter().collect(),
            });
            continue;
        }

        // TOML section header
        if lang == Language::Toml && i == 0 && c == '[' {
            tokens.push(SyntaxToken {
                kind: TokenKind::TypeName,
                text: line.to_string(),
            });
            break;
        }

        // Strings
        if c == '"'
            || c == '\''
            || (matches!(
                lang,
                Language::JavaScript | Language::TypeScript | Language::Go
            ) && c == '`')
        {
            let quote = c;
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                i += 1;
                if chars[i - 1] == quote {
                    break;
                }
            }
            tokens.push(SyntaxToken {
                kind: TokenKind::StringLit,
                text: chars[start..i].iter().collect(),
            });
            continue;
        }

        // Numbers
        if c.is_ascii_digit() {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            tokens.push(SyntaxToken {
                kind: TokenKind::Number,
                text: chars[start..i].iter().collect(),
            });
            continue;
        }

        // Identifiers & keywords
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let kind = if is_keyword(lang, &word) {
                TokenKind::Keyword
            } else if is_type_name(&word) {
                TokenKind::TypeName
            } else {
                TokenKind::Plain
            };
            tokens.push(SyntaxToken { kind, text: word });
            continue;
        }

        // Punctuation & operators
        if matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '.') {
            tokens.push(SyntaxToken {
                kind: TokenKind::Punctuation,
                text: c.to_string(),
            });
            i += 1;
            continue;
        }
        if matches!(
            c,
            '=' | '+' | '-' | '*' | '/' | '%' | '!' | '<' | '>' | '&' | '|' | '^' | '?'
        ) {
            tokens.push(SyntaxToken {
                kind: TokenKind::Operator,
                text: c.to_string(),
            });
            i += 1;
            continue;
        }

        // Whitespace / other grouped together
        let start = i;
        i += 1;
        while i < chars.len()
            && !chars[i].is_ascii_alphanumeric()
            && chars[i] != '_'
            && chars[i] != '"'
            && chars[i] != '\''
            && chars[i] != '#'
            && chars[i] != '/'
            && !matches!(
                chars[i],
                '(' | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | ','
                    | ';'
                    | ':'
                    | '.'
                    | '='
                    | '+'
                    | '-'
                    | '*'
                    | '%'
                    | '!'
                    | '<'
                    | '>'
                    | '&'
                    | '|'
                    | '^'
                    | '?'
            )
        {
            i += 1;
        }
        tokens.push(SyntaxToken {
            kind: TokenKind::Plain,
            text: chars[start..i].iter().collect(),
        });
    }

    tokens
}

fn is_keyword(lang: Language, word: &str) -> bool {
    match lang {
        Language::Rust => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "const"
                | "static"
                | "pub"
                | "mod"
                | "use"
                | "struct"
                | "enum"
                | "trait"
                | "impl"
                | "type"
                | "where"
                | "for"
                | "in"
                | "loop"
                | "while"
                | "if"
                | "else"
                | "match"
                | "return"
                | "break"
                | "continue"
                | "async"
                | "await"
                | "move"
                | "ref"
                | "self"
                | "Self"
                | "super"
                | "crate"
                | "unsafe"
                | "extern"
                | "as"
                | "dyn"
                | "true"
                | "false"
        ),
        Language::Python => matches!(
            word,
            "def"
                | "class"
                | "import"
                | "from"
                | "as"
                | "return"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "while"
                | "in"
                | "try"
                | "except"
                | "finally"
                | "with"
                | "yield"
                | "lambda"
                | "pass"
                | "break"
                | "continue"
                | "and"
                | "or"
                | "not"
                | "is"
                | "True"
                | "False"
                | "None"
                | "async"
                | "await"
        ),
        Language::JavaScript | Language::TypeScript => matches!(
            word,
            "function"
                | "const"
                | "let"
                | "var"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "class"
                | "extends"
                | "import"
                | "export"
                | "from"
                | "default"
                | "async"
                | "await"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "new"
                | "this"
                | "true"
                | "false"
                | "null"
                | "undefined"
                | "interface"
                | "type"
                | "enum"
                | "implements"
        ),
        Language::C | Language::Cpp => matches!(
            word,
            "int"
                | "char"
                | "long"
                | "short"
                | "float"
                | "double"
                | "void"
                | "bool"
                | "const"
                | "static"
                | "struct"
                | "enum"
                | "union"
                | "typedef"
                | "sizeof"
                | "if"
                | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "return"
                | "class"
                | "namespace"
                | "template"
                | "auto"
                | "public"
                | "private"
                | "true"
                | "false"
                | "nullptr"
                | "NULL"
        ),
        Language::Go => matches!(
            word,
            "package"
                | "import"
                | "func"
                | "var"
                | "const"
                | "type"
                | "struct"
                | "interface"
                | "map"
                | "chan"
                | "go"
                | "defer"
                | "select"
                | "case"
                | "default"
                | "switch"
                | "if"
                | "else"
                | "for"
                | "range"
                | "return"
                | "break"
                | "continue"
                | "true"
                | "false"
                | "nil"
        ),
        Language::Shell => matches!(
            word,
            "if" | "then"
                | "elif"
                | "else"
                | "fi"
                | "for"
                | "in"
                | "do"
                | "done"
                | "while"
                | "case"
                | "esac"
                | "function"
                | "local"
                | "export"
                | "return"
                | "exit"
                | "echo"
                | "set"
                | "true"
                | "false"
        ),
        Language::Toml | Language::Json | Language::Yaml => {
            matches!(word, "true" | "false" | "null" | "nil")
        }
        _ => false,
    }
}

fn is_type_name(word: &str) -> bool {
    matches!(
        word,
        "String"
            | "Vec"
            | "Option"
            | "Result"
            | "Ok"
            | "Err"
            | "Some"
            | "None"
            | "Path"
            | "PathBuf"
            | "HashMap"
            | "BTreeMap"
            | "BTreeSet"
            | "usize"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "f32"
            | "f64"
            | "bool"
            | "str"
            | "char"
            | "Box"
            | "Arc"
            | "Rc"
    ) || word.chars().next().is_some_and(|c| c.is_ascii_uppercase())
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(i, _)| i)
        .unwrap_or(s.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_auto_indent_undo_redo_and_bracket_matching() {
        let mut buf = EditorBuffer::from_content(1, Some(PathBuf::from("main.rs")), "fn main() {}");
        buf.goto_location(1, 12);
        buf.insert_newline(true, 4, true);
        assert_eq!(buf.lines.len(), 2);
        assert_eq!(buf.lines[0], "fn main() {");
        assert_eq!(buf.lines[1], "    }");
        assert!(buf.dirty);

        // Undo restores original single line
        assert!(buf.undo());
        assert_eq!(buf.text(), "fn main() {}");
        assert!(!buf.dirty);

        // Redo reapplies edit
        assert!(buf.redo());
        assert_eq!(buf.lines.len(), 2);

        // Bracket matching locates closing brace across lines
        buf.cursor = Cursor { line: 0, col: 10 };
        assert_eq!(
            buf.find_matching_bracket(),
            Some(Cursor { line: 1, col: 4 })
        );
    }

    #[test]
    fn search_replace_and_syntax_highlighting_work() {
        let mut buf = EditorBuffer::from_content(
            1,
            Some(PathBuf::from("lib.rs")),
            "fn foo() { let x = \"foo\"; }\n// FOO comment",
        );
        let hits = buf.find_all("foo", false);
        assert_eq!(hits.len(), 3);
        let replaced = buf.replace_all("foo", "bar", true);
        assert_eq!(replaced, 2);
        assert!(buf.text().contains("fn bar()"));
        assert!(buf.text().contains("FOO comment"));

        let tokens = tokenize_line(Language::Rust, "pub fn hello() { let s = \"hi\"; } // note");
        assert!(
            tokens
                .iter()
                .any(|t| t.kind == TokenKind::Keyword && t.text == "pub")
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.kind == TokenKind::StringLit && t.text == "\"hi\"")
        );
        assert!(tokens.iter().any(|t| t.kind == TokenKind::Comment));
    }

    #[test]
    fn tabs_protect_unsaved_changes_and_recovery_snapshots_roundtrip() {
        let mut tabs = EditorTabs::new();
        tabs.active_buf_mut().insert_str("important unsaved work");
        assert!(tabs.has_unsaved());
        assert!(tabs.close_active(false).is_err());

        let data = std::env::temp_dir().join(format!(
            "opm-ide-rec-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        save_recovery_snapshot(&data, tabs.active_buf()).unwrap();
        let snaps = list_recovery_snapshots(&data);
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].content, "important unsaved work");

        clear_recovery_snapshot(
            &data,
            tabs.active_buf().path.as_deref(),
            &tabs.active_buf().title,
        );
        assert!(list_recovery_snapshots(&data).is_empty());

        tabs.toggle_split();
        assert_eq!(tabs.layout, SplitLayout::Vertical);
        let _ = fs::remove_dir_all(data);
    }
}
