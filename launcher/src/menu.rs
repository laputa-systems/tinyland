use crate::entries::Entry;

pub const ROWS: usize = 8;
const MAX_QUERY: usize = 64;

/// What the window shows: the typed text, the entries that match it and the selected one.
pub struct Menu {
    entries: Vec<Entry>,
    matches: Vec<usize>,
    selected: usize,
    first: usize,
    pub query: String,
    pub notice: Option<String>,
}

impl Menu {
    pub fn new(entries: Vec<Entry>) -> Self {
        let mut menu = Menu { entries, matches: Vec::new(), selected: 0, first: 0, query: String::new(), notice: None };
        menu.filter();
        menu
    }

    /// Keeps the entries whose name holds the typed text; names that begin with it come first.
    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        let rank = |index: &usize| self.entries[*index].name.to_lowercase().find(&query).map(|at| at > 0);
        let mut ranked: Vec<(bool, usize)> = (0..self.entries.len()).filter_map(|index| Some((rank(&index)?, index))).collect();
        ranked.sort_unstable();
        self.matches = ranked.into_iter().map(|(_, index)| index).collect();
        self.selected = 0;
        self.first = 0;
        self.notice = None;
    }

    pub fn insert(&mut self, character: char) {
        if !character.is_control() && self.query.chars().count() < MAX_QUERY {
            self.query.push(character);
            self.filter();
        }
    }

    pub fn erase(&mut self) {
        if self.query.pop().is_some() {
            self.filter();
        }
    }

    /// Moves the selection by a number of entries, down where it is positive, and as far as the list goes.
    pub fn step(&mut self, entries: isize) {
        self.selected = self.selected.saturating_add_signed(entries).min(self.matches.len().saturating_sub(1));
        self.first = self.first.clamp((self.selected + 1).saturating_sub(ROWS), self.selected);
    }

    /// Moves the list under the rows and keeps the selection in view.
    pub fn scroll(&mut self, rows: isize) {
        self.first = self.first.saturating_add_signed(rows).min(self.matches.len().saturating_sub(ROWS));
        self.selected = self.selected.clamp(self.first, (self.first + ROWS).min(self.matches.len().max(1)) - 1);
    }

    /// Selects the entry shown in a row. Returns whether there is one.
    pub fn point(&mut self, row: usize) -> bool {
        let exists = row < ROWS && self.first + row < self.matches.len();
        if exists {
            self.selected = self.first + row;
        }
        exists
    }

    pub fn selected(&self) -> Option<&Entry> {
        self.matches.get(self.selected).map(|index| &self.entries[*index])
    }

    /// The names in the visible rows, and whether each is the selected one.
    pub fn rows(&self) -> impl Iterator<Item = (&str, bool)> {
        let visible = self.matches.iter().enumerate().skip(self.first).take(ROWS);
        visible.map(|(place, index)| (self.entries[*index].name.as_str(), place == self.selected))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(names: &[&str]) -> Menu {
        Menu::new(names.iter().map(|name| Entry { name: name.to_string(), command: vec![name.to_string()] }).collect())
    }

    fn shown(menu: &Menu) -> Vec<&str> {
        menu.rows().map(|(name, _)| name).collect()
    }

    #[test]
    fn typing_narrows_the_list_and_erasing_widens_it() {
        let mut menu = menu(&["Browser", "Terminal", "Web Terminal"]);
        "teR".chars().for_each(|character| menu.insert(character));
        assert_eq!(shown(&menu), ["Terminal", "Web Terminal"]);
        menu.step(1);
        assert_eq!(menu.selected().unwrap().name, "Web Terminal");
        menu.insert('x');
        assert_eq!((shown(&menu).len(), menu.selected()), (0, None));
        (0..4).for_each(|_| menu.erase());
        assert_eq!(shown(&menu), ["Browser", "Terminal", "Web Terminal"]);
        menu.insert('\n');
        (0..100).for_each(|_| menu.insert('e'));
        assert_eq!(menu.query.len(), MAX_QUERY);
    }

    #[test]
    fn the_selection_stays_in_the_list_and_in_view() {
        let names: Vec<String> = (10..30).map(|number| number.to_string()).collect();
        let mut menu = menu(&names.iter().map(String::as_str).collect::<Vec<_>>());
        menu.step(-1);
        assert_eq!(menu.selected().unwrap().name, "10");
        (0..9).for_each(|_| menu.step(1));
        assert_eq!((shown(&menu)[0], menu.rows().position(|(_, selected)| selected)), ("12", Some(ROWS - 1)));
        assert!(menu.point(1));
        assert_eq!(menu.selected().unwrap().name, "13");
        assert!(!menu.point(ROWS));
        (0..50).for_each(|_| menu.step(1));
        assert_eq!((shown(&menu)[0], menu.selected().unwrap().name.as_str()), ("22", "29"));
        (0..50).for_each(|_| menu.step(-1));
        assert_eq!(shown(&menu)[0], "10");
        let mut empty = Menu::new(Vec::new());
        empty.step(1);
        empty.scroll(1);
        assert!(!empty.point(0) && empty.selected().is_none());
    }

    #[test]
    fn scrolling_moves_the_list_and_keeps_the_selection_in_view() {
        let names: Vec<String> = (10..30).map(|number| number.to_string()).collect();
        let mut menu = menu(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let place = |menu: &Menu| (shown(menu)[0].to_string(), menu.selected().unwrap().name.clone());
        menu.scroll(3);
        assert_eq!(place(&menu), ("13".into(), "13".into()));
        menu.step(4);
        menu.scroll(1);
        assert_eq!(place(&menu), ("14".into(), "17".into()));
        menu.scroll(100);
        assert_eq!(place(&menu), ("22".into(), "22".into()));
        menu.step(isize::MAX);
        assert_eq!(place(&menu), ("22".into(), "29".into()));
        menu.scroll(-2);
        assert_eq!(place(&menu), ("20".into(), "27".into()));
        menu.step(-isize::MAX);
        assert_eq!(place(&menu), ("10".into(), "10".into()));
        menu.step(3);
        menu.insert('2');
        menu.insert('1');
        menu.scroll(5);
        assert_eq!(place(&menu), ("21".into(), "21".into()));
    }
}
