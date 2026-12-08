//! Full-scrollback text search (Ctrl+Shift+F) and word selection helpers.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::Term;

/// A single search match in terminal grid coordinates (inclusive start and end points).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub start: Point,
    pub end: Point,
}

impl SearchMatch {
    /// True if `point` lies inside this match (inclusive).
    pub fn contains(&self, point: Point) -> bool {
        point >= self.start && point <= self.end
    }
}

/// Active search state across a terminal's scrollback and visible grid.
#[derive(Debug, Default, Clone)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub matches: Vec<SearchMatch>,
    pub current: usize,
}

impl SearchState {
    /// Recomputes matches across `term`'s entire history + screen.
    pub fn update<T: EventListener>(&mut self, term: &Term<T>, query: &str) {
        self.query = query.to_string();
        self.matches = find_all_in_term(term, query);
        if self.matches.is_empty() {
            self.current = 0;
        } else {
            // Prefer the last (most recent) match near the bottom of the buffer.
            self.current = self.matches.len() - 1;
        }
    }

    pub fn next(&mut self) -> Option<SearchMatch> {
        if self.matches.is_empty() {
            return None;
        }
        self.current = (self.current + 1) % self.matches.len();
        self.matches.get(self.current).copied()
    }

    pub fn prev(&mut self) -> Option<SearchMatch> {
        if self.matches.is_empty() {
            return None;
        }
        self.current = if self.current == 0 {
            self.matches.len() - 1
        } else {
            self.current - 1
        };
        self.matches.get(self.current).copied()
    }

    pub fn active(&self) -> Option<SearchMatch> {
        self.matches.get(self.current).copied()
    }

    /// Returns `(is_any_match, is_active_match)` for grid point `pt`.
    pub fn cell_highlight(&self, pt: Point) -> (bool, bool) {
        if !self.open || self.matches.is_empty() {
            return (false, false);
        }
        let active = self.matches.get(self.current).copied();
        if active.is_some_and(|m| m.contains(pt)) {
            return (true, true);
        }
        // Matches are sorted ascending by start point; binary search keeps rendering O(log M).
        let idx = self.matches.partition_point(|m| m.end < pt);
        if let Some(m) = self.matches.get(idx) {
            if m.contains(pt) {
                return (true, false);
            }
        }
        (false, false)
    }
}

/// Finds all case-insensitive occurrences of `query` across `term` (history + screen),
/// following wrapped lines seamlessly.
pub fn find_all_in_term<T: EventListener>(term: &Term<T>, query: &str) -> Vec<SearchMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    if needle.is_empty() {
        return Vec::new();
    }

    let grid = term.grid();
    let top = -(grid.history_size() as i32);
    let bottom = grid.screen_lines() as i32 - 1;
    let cols = grid.columns();

    let mut results = Vec::new();
    let mut logical_chars: Vec<char> = Vec::new();
    let mut logical_pts: Vec<Point> = Vec::new();

    for line_idx in top..=bottom {
        let line = Line(line_idx);
        let row = &grid[line];
        let mut wrapped = false;
        for col_idx in 0..cols {
            let cell = &row[Column(col_idx)];
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            for lc in cell.c.to_lowercase() {
                logical_chars.push(lc);
                logical_pts.push(Point::new(line, Column(col_idx)));
            }
            if col_idx + 1 == cols && cell.flags.contains(Flags::WRAPLINE) {
                wrapped = true;
            }
        }
        if !wrapped || line_idx == bottom {
            find_in_logical_line(&logical_chars, &logical_pts, &needle, &mut results);
            logical_chars.clear();
            logical_pts.clear();
        }
    }

    results
}

fn find_in_logical_line(
    chars: &[char],
    pts: &[Point],
    needle: &[char],
    out: &mut Vec<SearchMatch>,
) {
    if needle.len() > chars.len() {
        return;
    }
    let mut i = 0;
    while i + needle.len() <= chars.len() {
        if chars[i..i + needle.len()] == *needle {
            out.push(SearchMatch {
                start: pts[i],
                end: pts[i + needle.len() - 1],
            });
            i += needle.len();
        } else {
            i += 1;
        }
    }
}

/// Characters considered separators during double-click word selection.
#[allow(dead_code)]
pub const WORD_DELIMITERS: &str = " \t,│`|:\"'()[]{}<>";

/// Returns inclusive `(start_col, end_col)` of the word at `col` in `line`.
#[allow(dead_code)]
pub fn word_bounds_at(line: &[char], col: usize) -> (usize, usize) {
    if line.is_empty() {
        return (0, 0);
    }
    let col = col.min(line.len() - 1);
    let is_sep = |c: char| c.is_whitespace() || WORD_DELIMITERS.contains(c);
    let target_sep = is_sep(line[col]);

    let mut start = col;
    while start > 0 && is_sep(line[start - 1]) == target_sep {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < line.len() && is_sep(line[end + 1]) == target_sep {
        end += 1;
    }
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::Config as TermConfig;
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn word_selection_handles_latin_cyrillic_paths_and_delimiters() {
        let line: Vec<char> = "ls /home/user/проект_1 (test)".chars().collect();
        let (s, e) = word_bounds_at(&line, 16);
        let word: String = line[s..=e].iter().collect();
        assert_eq!(word, "/home/user/проект_1");

        let (s2, e2) = word_bounds_at(&line, 25);
        let word2: String = line[s2..=e2].iter().collect();
        assert_eq!(word2, "test");
    }

    #[test]
    fn search_finds_case_insensitive_matches_in_scrollback() {
        let cfg = TermConfig {
            scrolling_history: 100,
            ..Default::default()
        };
        let mut term = Term::new(cfg, &TermSize::new(40, 5), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(
            &mut term,
            b"Alpha line 1\r\nBeta line 2\r\nGamma alpha\r\nDelta\r\nEpsilon\r\nZeta ALPHA\r\n",
        );

        let mut search = SearchState {
            open: true,
            ..Default::default()
        };
        search.update(&term, "alpha");
        assert_eq!(search.matches.len(), 3);
        let (hit, active) = search.cell_highlight(search.matches[2].start);
        assert!(hit && active);
        let (hit0, active0) = search.cell_highlight(search.matches[0].start);
        assert!(hit0 && !active0);
    }
}
