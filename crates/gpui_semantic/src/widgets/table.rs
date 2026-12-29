use std::collections::BTreeSet;

/// The active sort direction for a column.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortDir {
    Ascending,
    Descending,
}

/// Row-index navigation, selection, scrolling, and sort intent for a table.
#[derive(Clone, Debug, Default)]
pub struct TableState {
    row_count: usize,
    viewport_rows: usize,
    cursor: Option<usize>,
    anchor: Option<usize>,
    scroll_top: usize,
    selected: BTreeSet<usize>,
    sort: Option<(usize, SortDir)>,
}

impl TableState {
    /// Places the cursor on row zero in a nonempty table with no selected rows.
    pub fn new(row_count: usize, viewport_rows: usize) -> Self {
        let mut state = Self {
            viewport_rows,
            ..Self::default()
        };
        state.set_row_count(row_count);
        state
    }

    pub fn row_count(&self) -> usize {
        self.row_count
    }

    pub fn viewport_rows(&self) -> usize {
        self.viewport_rows
    }

    /// Resizes the viewport and keeps the cursor in view.
    pub fn set_viewport_rows(&mut self, viewport_rows: usize) {
        self.viewport_rows = viewport_rows;
        self.ensure_cursor_visible();
    }

    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    pub fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    pub fn scroll_top(&self) -> usize {
        self.scroll_top
    }

    pub fn selected(&self) -> &BTreeSet<usize> {
        &self.selected
    }

    pub fn sort(&self) -> Option<(usize, SortDir)> {
        self.sort
    }

    /// Clamps navigation to the new bounds and retains selected rows that still exist.
    pub fn set_row_count(&mut self, row_count: usize) {
        self.row_count = row_count;
        if let Some(last_row) = row_count.checked_sub(1) {
            self.cursor = Some(self.cursor.unwrap_or(0).min(last_row));
            self.anchor = self.anchor.map(|row| row.min(last_row));
            self.selected.retain(|&row| row < row_count);
        } else {
            self.cursor = None;
            self.clear_selection();
        }
        self.ensure_cursor_visible();
    }

    /// Moves the cursor within the table without changing selection.
    pub fn move_cursor(&mut self, delta: isize) {
        if let Some(cursor) = self.cursor {
            self.cursor = Some(cursor.saturating_add_signed(delta).min(self.row_count - 1));
            self.ensure_cursor_visible();
        }
    }

    /// Replaces the selection with one row and moves the cursor and anchor to it.
    pub fn select_only(&mut self, row: usize) {
        if row < self.row_count {
            self.selected.clear();
            self.selected.insert(row);
            self.focus_selection(row);
        }
    }

    /// Toggles one row and moves the cursor and anchor to it.
    pub fn toggle(&mut self, row: usize) {
        if row < self.row_count {
            if !self.selected.remove(&row) {
                self.selected.insert(row);
            }
            self.focus_selection(row);
        }
    }

    /// Replaces the selection with the inclusive anchor-to-target range.
    ///
    /// The current cursor is the anchor when a range starts without one.
    pub fn select_range(&mut self, to: usize) {
        if to < self.row_count {
            let anchor = *self.anchor.get_or_insert(self.cursor.unwrap_or(to));
            self.selected.clear();
            self.selected.extend(anchor.min(to)..=anchor.max(to));
            self.cursor = Some(to);
            self.ensure_cursor_visible();
        }
    }

    /// Selects all rows and leaves the cursor and anchor in place.
    pub fn select_all(&mut self) {
        self.selected.extend(0..self.row_count);
    }

    /// Clears selection and its range anchor while retaining the cursor.
    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    /// Scrolls the shortest distance that reveals the cursor.
    ///
    /// A zero-row viewport tracks the cursor as its logical top row.
    pub fn ensure_cursor_visible(&mut self) {
        let viewport = self.viewport_rows.max(1);
        self.scroll_top = self.scroll_top.min(self.row_count.saturating_sub(viewport));
        if let Some(cursor) = self.cursor {
            let first_visible_top = cursor.saturating_sub(viewport - 1);
            self.scroll_top = self.scroll_top.clamp(first_visible_top, cursor);
        }
    }

    /// Starts a different column in ascending order or flips the current direction.
    pub fn toggle_sort(&mut self, column: usize) {
        let direction = if self.sort == Some((column, SortDir::Ascending)) {
            SortDir::Descending
        } else {
            SortDir::Ascending
        };
        self.sort = Some((column, direction));
    }

    fn focus_selection(&mut self, row: usize) {
        self.cursor = Some(row);
        self.anchor = Some(row);
        self.ensure_cursor_visible();
    }
}
