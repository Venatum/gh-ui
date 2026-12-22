//! The label picker: a repo's labels in a list, ticked rather than typed.
//! Pure state: `app.rs` opens it and applies the ticks, `fetch.rs` loads the
//! labels, `ui.rs` draws it.

use ratatui::widgets::ListState;

/// Where the repo's labels are at.
#[derive(Debug, Clone, PartialEq)]
pub enum LabelLoad {
    Loading,
    Ready,
    /// `gh`'s message.
    Failed(String),
}

#[derive(Debug)]
pub struct LabelPicker {
    /// The repo the labels belong to.
    pub repo: String,
    /// What was typed to narrow the list.
    pub search: String,
    pub load: LabelLoad,
    /// The cursor and the scroll, over the rows `search` keeps.
    pub list: ListState,
    /// Every label, in display order: those ticked on opening, then the
    /// rest by name. Fixed while ticking, so no row moves under the cursor.
    names: Vec<String>,
    ticked: Vec<String>,
    /// The filter's labels on opening, to tell whether anything changed.
    before: Vec<String>,
}

impl LabelPicker {
    /// Opens on the labels already in the filter. `known`: the repo's labels
    /// if an earlier opening loaded them.
    pub fn new(repo: String, filter: &[String], known: Option<&[String]>) -> Self {
        // Typed by hand in an older version, a label may be there twice.
        let mut ticked: Vec<String> = Vec::new();
        for label in filter {
            if !ticked.iter().any(|t| same(t, label)) {
                ticked.push(label.clone());
            }
        }
        let mut picker = Self {
            repo,
            search: String::new(),
            load: LabelLoad::Loading,
            list: ListState::default().with_selected(Some(0)),
            names: ticked.clone(),
            before: ticked.clone(),
            ticked,
        };
        if let Some(labels) = known {
            picker.loaded(Ok(labels));
        }
        picker
    }

    /// Takes the repo's labels, or `gh`'s message. The user may already be
    /// ticking the first rows: these, the search and the cursor stay put.
    pub fn loaded(&mut self, labels: Result<&[String], &str>) {
        let labels = match labels {
            Ok(labels) => labels,
            Err(message) => {
                self.load = LabelLoad::Failed(message.to_string());
                return;
            }
        };
        self.load = LabelLoad::Ready;
        let mut rest = labels.to_vec();
        rest.sort_by_key(|name| name.to_lowercase());
        // GitHub ignores the case of a label: a `Bug` typed by hand in an
        // older version is the repo's `bug`, not a second row.
        for name in &mut self.names {
            if let Some(i) = rest.iter().position(|label| same(label, name)) {
                let label = rest.remove(i);
                for ticked in self.ticked.iter_mut().filter(|t| same(t, &label)) {
                    ticked.clone_from(&label);
                }
                *name = label;
            }
        }
        self.names.extend(rest);
    }

    /// The rows the search keeps, each with its tick.
    pub fn rows(&self) -> Vec<(&str, bool)> {
        let search = self.search.to_lowercase();
        self.names
            .iter()
            .filter(|name| name.to_lowercase().contains(&search))
            .map(|name| (name.as_str(), self.ticked.contains(name)))
            .collect()
    }

    /// Does the repo have any label, or the filter one it had?
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    fn cursor(&self) -> usize {
        self.list.selected().unwrap_or(0)
    }

    // --- keys ---

    pub fn push(&mut self, c: char) {
        self.search.push(c);
        self.back_to_top();
    }
    pub fn backspace(&mut self) {
        self.search.pop();
        self.back_to_top();
    }
    /// Another search shows other rows: the cursor goes to the first match.
    fn back_to_top(&mut self) {
        self.list = ListState::default().with_selected(Some(0));
    }

    /// Clamped, without wrapping, as in the other panels.
    pub fn down(&mut self) {
        let last = self.rows().len().saturating_sub(1);
        self.list.select(Some((self.cursor() + 1).min(last)));
    }
    pub fn up(&mut self) {
        self.list.select(Some(self.cursor().saturating_sub(1)));
    }

    /// Ticks or unticks the label under the cursor.
    pub fn toggle(&mut self) {
        // `to_string` ends the borrow `rows()` holds on `self`: the lines
        // below change it.
        let Some(name) = self.rows().get(self.cursor()).map(|row| row.0.to_string()) else {
            return;
        };
        match self.ticked.iter().position(|t| *t == name) {
            Some(i) => {
                self.ticked.remove(i);
            }
            None => self.ticked.push(name),
        }
    }

    /// The labels to filter on, or `None` if they are those of the opening:
    /// nothing to reload.
    pub fn chosen(self) -> Option<Vec<String>> {
        let unchanged = self.ticked.len() == self.before.len()
            && self
                .ticked
                .iter()
                .all(|t| self.before.iter().any(|b| same(b, t)));
        (!unchanged).then_some(self.ticked)
    }
}

/// The same label, as GitHub compares them.
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|n| n.to_string()).collect()
    }

    fn picker(ticked: &[&str], known: &[&str]) -> LabelPicker {
        LabelPicker::new("api".to_string(), &names(ticked), Some(&names(known)))
    }

    fn type_in(picker: &mut LabelPicker, text: &str) {
        for c in text.chars() {
            picker.push(c);
        }
    }

    #[test]
    fn the_ticked_labels_come_first_then_the_rest_by_name() {
        let p = picker(&["ui"], &["ui", "Docs", "bug", "api"]);
        assert_eq!(
            p.rows(),
            [
                ("ui", true),
                ("api", false),
                ("bug", false),
                ("Docs", false)
            ]
        );
    }

    #[test]
    fn typing_narrows_whatever_the_case_and_anywhere_in_the_name() {
        let mut p = picker(&[], &["bug", "Debug", "ui"]);
        type_in(&mut p, "BU");
        assert_eq!(p.rows(), [("bug", false), ("Debug", false)]);
        p.backspace();
        p.backspace();
        assert_eq!(p.rows().len(), 3);
    }

    #[test]
    fn a_label_with_spaces_is_ticked_whole() {
        let mut p = picker(&[], &["bug", "good first issue"]);
        type_in(&mut p, "first");
        p.toggle();
        assert_eq!(p.chosen(), Some(names(&["good first issue"])));
    }

    #[test]
    fn a_tick_hidden_by_the_search_is_kept_and_no_row_moves() {
        let mut p = picker(&[], &["api", "bug", "ui"]);
        p.down();
        p.toggle();
        assert_eq!(p.rows(), [("api", false), ("bug", true), ("ui", false)]);
        type_in(&mut p, "ui");
        p.toggle();
        assert_eq!(p.chosen(), Some(names(&["bug", "ui"])));
    }

    #[test]
    fn unchanged_ticks_choose_nothing() {
        let mut p = picker(&["bug"], &["bug", "ui"]);
        p.toggle();
        p.toggle();
        assert_eq!(p.chosen(), None);
    }

    #[test]
    fn unticking_the_last_label_chooses_an_empty_list() {
        let mut p = picker(&["bug"], &["bug"]);
        p.toggle();
        assert_eq!(p.chosen(), Some(Vec::new()));
    }

    #[test]
    fn a_ticked_label_the_repo_no_longer_has_can_be_unticked() {
        let mut p = picker(&["gone"], &["bug"]);
        assert_eq!(p.rows(), [("gone", true), ("bug", false)]);
        p.toggle();
        assert_eq!(p.chosen(), Some(Vec::new()));
    }

    #[test]
    fn a_label_typed_in_another_case_is_the_same_label() {
        let p = picker(&["Bug"], &["bug", "ui"]);
        assert_eq!(p.rows(), [("bug", true), ("ui", false)]);
        assert_eq!(p.chosen(), None, "no reload for a change of case");
    }

    #[test]
    fn a_label_filtered_twice_is_one_row() {
        let mut p = picker(&["Bug", "bug"], &["bug"]);
        assert_eq!(p.rows(), [("bug", true)]);
        p.toggle();
        assert_eq!(p.chosen(), Some(Vec::new()));
    }

    #[test]
    fn labels_landing_late_keep_the_ticks_the_search_and_the_cursor() {
        let mut p = LabelPicker::new("api".to_string(), &names(&["bug", "ui"]), None);
        assert_eq!(p.load, LabelLoad::Loading);
        p.down();
        p.toggle(); // unticks `ui`

        p.loaded(Ok(&names(&["api", "bug", "ui"])));

        assert_eq!(p.load, LabelLoad::Ready);
        assert_eq!(p.rows(), [("bug", true), ("ui", false), ("api", false)]);
        assert_eq!(p.list.selected(), Some(1));

        let mut p = LabelPicker::new("api".to_string(), &[], None);
        type_in(&mut p, "ap");
        p.loaded(Ok(&names(&["api", "bug"])));
        assert_eq!(p.rows(), [("api", false)]);
    }

    #[test]
    fn a_failure_keeps_the_ticked_labels_listed() {
        let mut p = LabelPicker::new("api".to_string(), &names(&["bug"]), None);
        p.loaded(Err("no network"));
        assert_eq!(p.load, LabelLoad::Failed("no network".to_string()));
        assert_eq!(p.rows(), [("bug", true)]);
    }

    #[test]
    fn the_keys_do_nothing_on_an_empty_list() {
        let mut p = picker(&[], &[]);
        p.down();
        p.up();
        p.toggle();
        p.backspace();
        assert!(p.is_empty());
        assert_eq!(p.chosen(), None);
    }

    #[test]
    fn the_cursor_stops_at_both_ends() {
        let mut p = picker(&[], &["a", "b"]);
        p.up();
        assert_eq!(p.list.selected(), Some(0));
        p.down();
        p.down();
        assert_eq!(p.list.selected(), Some(1));
    }
}
