/// One displayed entry in a menu.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MenuItem {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
}

impl MenuItem {
    fn selectable(&self) -> bool {
        self.enabled && !self.separator
    }
}

/// Menu entries and keyboard selection.
#[derive(Clone, Debug, Default)]
pub struct MenuState {
    items: Vec<MenuItem>,
    selected: Option<usize>,
}

impl MenuState {
    /// Selects the first enabled entry, if there is one.
    pub fn new(items: Vec<MenuItem>) -> Self {
        let mut state = Self {
            items,
            selected: None,
        };
        state.move_first();
        state
    }

    pub fn items(&self) -> &[MenuItem] {
        &self.items
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Keeps the selected ID if it is still selectable, or selects the first enabled entry.
    pub fn set_items(&mut self, items: Vec<MenuItem>) {
        self.selected = self.active_item().and_then(|active| {
            items
                .iter()
                .position(|item| item.id == active.id && item.selectable())
        });
        self.items = items;
        if self.selected.is_none() {
            self.move_first();
        }
    }

    pub fn move_next(&mut self) {
        self.cycle(|_| true);
    }

    pub fn move_prev(&mut self) {
        let start = self.selected.unwrap_or(self.items.len());
        self.selected = (0..start)
            .rev()
            .chain((start..self.items.len()).rev())
            .find(|&index| self.items[index].selectable());
    }

    pub fn move_first(&mut self) {
        self.selected = self.items.iter().position(MenuItem::selectable);
    }

    pub fn move_last(&mut self) {
        self.selected = self.items.iter().rposition(MenuItem::selectable);
    }

    /// Chooses the next selectable label matching the prefix, wrapping after the last.
    ///
    /// Keeps the current selection if no label matches.
    pub fn select_by_prefix(&mut self, prefix: &str) {
        let prefix = prefix.to_lowercase();
        self.cycle(|item| item.label.to_lowercase().starts_with(&prefix));
    }

    pub fn active_item(&self) -> Option<&MenuItem> {
        self.selected.map(|index| &self.items[index])
    }

    fn cycle(&mut self, matches: impl Fn(&MenuItem) -> bool) {
        let start = self.selected.map_or(0, |index| index + 1);
        if let Some(index) = (start..self.items.len()).chain(0..start).find(|&index| {
            let item = &self.items[index];
            item.selectable() && matches(item)
        }) {
            self.selected = Some(index);
        }
    }
}
