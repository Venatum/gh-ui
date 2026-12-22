//! Each repo's own filters: coming back to a repo finds them as they were
//! left, in the same session or after a restart.
//!
//! The PRs and the Issues tabs each have a memory, saved in its own file.
//! `Filters` and `IssueFilters` stay the ACTIVE filters, those on screen;
//! the memory only holds the other repos' and swaps them in (`switch`).

use crate::filters::missing_repo;
use crate::{config, gh};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a set of filters must offer to be remembered per repo.
pub trait RepoFilters: Clone + Default + PartialEq + Serialize + DeserializeOwned {
    /// The selected repo, `None` for all of them.
    fn repo(&self) -> Option<&str>;
    fn set_repo(&mut self, repo: Option<String>);
    fn clear_labels(&mut self);
}

#[derive(Debug)]
pub struct FilterMemory<F> {
    /// `None`: nowhere to save (see `config::path`), so memory only.
    path: Option<PathBuf>,
    /// The scanned folder, absolute: gh-ui is often started on `.`.
    root: PathBuf,
    /// The filters of each repo, by folder path (see `key`). A repo without
    /// any filter has no entry.
    sets: BTreeMap<String, F>,
    /// The last write failed: the file misses what `sets` holds.
    unsaved: bool,
}

/// The file's shape. Borrows, as it only lives the time of a write.
#[derive(Serialize)]
struct File<'a, F> {
    repo: Option<&'a str>,
    sets: &'a BTreeMap<String, F>,
}

impl<F: RepoFilters> FilterMemory<F> {
    /// Opens the settings file `name` for the folder `root`. Returns the
    /// memory, and the filters to start with: those of the repo selected
    /// last time.
    pub fn load(name: &str, root: &Path) -> (Self, F) {
        Self::open(config::path(name), root)
    }

    /// `load`, from an explicit path so the tests can use a real file.
    fn open(path: Option<PathBuf>, root: &Path) -> (Self, F) {
        let mut memory = Self {
            path,
            root: root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
            sets: BTreeMap::new(),
            unsaved: false,
        };
        let Some(file) = memory.read() else {
            return (memory, F::default());
        };
        let repo = match parse_sets(&file) {
            Some(sets) => {
                memory.sets = sets;
                file["repo"].as_str().map(str::to_string)
            }
            None => memory.adopt_single_set(file),
        };
        let active = memory.recall(repo);
        (memory, active)
    }

    /// Makes `repo` the selected one: puts the active filters away under the
    /// repo they were for, and brings back those of `repo` — none at all on
    /// a first visit.
    pub fn switch(&mut self, active: &mut F, repo: Option<String>) {
        self.catch_up();
        self.keep(active);
        *active = self.recall(repo);
    }

    /// Remembers the active filters and writes the file (silent on failure,
    /// like every settings file).
    pub fn save(&mut self, active: &F) {
        self.catch_up();
        self.keep(active);
        self.unsaved = !self.write(active.repo());
    }

    /// Takes in what another gh-ui saved since: starting from the file, we
    /// only ever change the entry of our own repo. Every change of ours is in
    /// the file already, unless it could not be written.
    fn catch_up(&mut self) {
        if !self.unsaved
            && let Some(sets) = self.read().as_ref().and_then(parse_sets)
        {
            self.sets = sets;
        }
    }

    /// The file from before the filters were kept per repo held a single set
    /// of them: it goes to the repo it names, or to "all" if this folder
    /// does not hold that repo. Returns the repo to select: the one named,
    /// even if missing, so the first load falls back to "all" and says so.
    fn adopt_single_set(&mut self, file: Value) -> Option<String> {
        let mut filters: F = serde_json::from_value(file).unwrap_or_default();
        let here = gh::discover_repos(&self.root).unwrap_or_default();
        let named = filters.repo().map(str::to_string);
        if missing_repo(named.as_deref(), &here).is_some() {
            filters.set_repo(None);
        }
        self.keep(&filters);
        named
    }

    /// Where `repo`'s filters are filed. The whole path, not the folder's
    /// name: two `api` in different places are different repos. "All" is
    /// `<root>/*`, since `root` may itself be a repo of its parent folder.
    fn key(&self, repo: Option<&str>) -> String {
        let path = self.root.join(repo.unwrap_or("*"));
        path.to_string_lossy().into_owned()
    }

    fn keep(&mut self, filters: &F) {
        let key = self.key(filters.repo());
        // The key already says which repo: no need to store it twice.
        let mut set = filters.clone();
        set.set_repo(None);
        if set == F::default() {
            self.sets.remove(&key);
        } else {
            self.sets.insert(key, set);
        }
    }

    fn recall(&self, repo: Option<String>) -> F {
        let key = self.key(repo.as_deref());
        let mut filters = self.sets.get(&key).cloned().unwrap_or_default();
        // Labels belong to a repo: "all" has none, whatever the file says.
        if repo.is_none() {
            filters.clear_labels();
        }
        filters.set_repo(repo);
        filters
    }

    /// The file as JSON, or `None` if missing or unreadable.
    fn read(&self) -> Option<Value> {
        let content = std::fs::read_to_string(self.path.as_ref()?).ok()?;
        serde_json::from_str(&content).ok()
    }

    /// Did the write go through?
    fn write(&self, repo: Option<&str>) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File {
            repo,
            sets: &self.sets,
        };
        serde_json::to_string_pretty(&file).is_ok_and(|json| std::fs::write(path, json).is_ok())
    }
}

/// The filters per repo a file holds, or `None` if it is not that kind of
/// file. A malformed set loses only itself.
fn parse_sets<F: RepoFilters>(file: &Value) -> Option<BTreeMap<String, F>> {
    let sets = file.get("sets")?.as_object()?;
    Some(
        sets.iter()
            .filter_map(|(key, set)| {
                let set = serde_json::from_value(set.clone()).ok()?;
                Some((key.clone(), set))
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filters::{AuthorFilter, Filters, Since};
    use crate::issues::{AssigneeFilter, IssueFilters};

    /// A folder holding the git repos `api` and `web`, and a settings file
    /// beside them. Removed when the test ends.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("gh-ui-memory-{name}-{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            for repo in ["api", "web"] {
                std::fs::create_dir_all(dir.join(repo).join(".git")).unwrap();
            }
            Self(dir.canonicalize().unwrap())
        }
        fn file(&self) -> PathBuf {
            self.0.join("filters.json")
        }
        fn write(&self, json: &str) {
            std::fs::write(self.file(), json).unwrap();
        }
        fn open<F: RepoFilters>(&self) -> (FilterMemory<F>, F) {
            FilterMemory::open(Some(self.file()), &self.0)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn repo(name: &str) -> Option<String> {
        Some(name.to_string())
    }

    fn labels(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    /// The table of the design, restart included.
    #[test]
    fn each_repo_finds_its_own_filters_again() {
        let folder = Folder::new("round-trip");
        let (mut memory, mut f) = folder.open::<Filters>();
        assert_eq!(f, Filters::default());

        memory.switch(&mut f, repo("api"));
        f.author = AuthorFilter::me();
        f.labels = labels(&["bug", "good first issue"]);
        memory.save(&f);
        let api = f.clone();

        memory.switch(&mut f, repo("web"));
        let untouched = Filters {
            repo: repo("web"),
            ..Default::default()
        };
        assert_eq!(f, untouched, "a first visit starts without any filter");
        f.since = Since::W1;
        memory.save(&f);
        let web = f.clone();

        memory.switch(&mut f, repo("api"));
        assert_eq!(f, api);
        memory.save(&f);

        // Quit, then start again.
        let (mut memory, mut f) = folder.open::<Filters>();
        assert_eq!(f, api, "it reopens on the last repo, with its filters");
        memory.switch(&mut f, repo("web"));
        assert_eq!(f, web);
    }

    #[test]
    fn the_issue_filters_are_remembered_the_same_way() {
        let folder = Folder::new("issues");
        let (mut memory, mut f) = folder.open::<IssueFilters>();
        memory.switch(&mut f, repo("api"));
        f.assignee = AssigneeFilter::Me;
        f.labels = labels(&["bug"]);
        memory.save(&f);

        let (mut memory, mut f) = folder.open::<IssueFilters>();
        assert_eq!(f.assignee, AssigneeFilter::Me);
        assert_eq!(f.labels, ["bug"]);
        memory.switch(&mut f, None);
        assert_eq!(f, IssueFilters::default());
    }

    #[test]
    fn all_keeps_its_filters_but_never_labels() {
        let folder = Folder::new("all");
        let key = folder.0.join("*");
        folder.write(&format!(
            r#"{{"repo":null,"sets":{{{key:?}:{{"since":"W1","labels":["bug"]}}}}}}"#
        ));
        let (_, f) = folder.open::<Filters>();
        assert_eq!(f.since, Since::W1);
        assert!(f.labels.is_empty());
    }

    #[test]
    fn the_same_name_in_another_folder_is_another_repo() {
        let (here, there) = (Folder::new("here"), Folder::new("there"));
        let (mut memory, mut f) = here.open::<Filters>();
        memory.switch(&mut f, repo("api"));
        f.no_draft = true;
        memory.save(&f);

        // The same settings file, from the other folder.
        let (_, f) = FilterMemory::<Filters>::open(Some(here.file()), &there.0);
        assert_eq!(f.repo.as_deref(), Some("api"));
        assert!(!f.no_draft);
    }

    /// Two gh-ui at once: each save only touches the repo it is about.
    #[test]
    fn a_save_keeps_what_another_gh_ui_saved_meanwhile() {
        let folder = Folder::new("two-instances");
        let (mut mine, mut f) = folder.open::<Filters>();
        let (mut other, mut g) = folder.open::<Filters>();

        other.switch(&mut g, repo("web"));
        g.since = Since::M1;
        other.save(&g);

        mine.switch(&mut f, repo("api"));
        f.no_draft = true;
        mine.save(&f);

        mine.switch(&mut f, repo("web"));
        assert_eq!(f.since, Since::M1);
    }

    /// Same, without any save of ours before moving to that repo.
    #[test]
    fn moving_to_a_repo_finds_what_another_gh_ui_just_saved_there() {
        let folder = Folder::new("two-instances-switch");
        let (mut mine, mut f) = folder.open::<Filters>();
        let (mut other, mut g) = folder.open::<Filters>();
        other.switch(&mut g, repo("web"));
        g.since = Since::M1;
        other.save(&g);

        mine.switch(&mut f, repo("web"));
        mine.save(&f);

        assert_eq!(f.since, Since::M1);
        assert_eq!(folder.open::<Filters>().1.since, Since::M1);
    }

    #[test]
    fn without_a_file_the_session_still_remembers() {
        let folder = Folder::new("no-file");
        let (mut memory, mut f) = FilterMemory::<Filters>::open(None, &folder.0);
        memory.switch(&mut f, repo("api"));
        f.no_draft = true;
        memory.save(&f);
        memory.switch(&mut f, None);
        memory.save(&f);
        assert!(!f.no_draft);
        memory.switch(&mut f, repo("api"));
        assert!(f.no_draft);
    }

    // --- files written before the filters were kept per repo ---

    const SINGLE_SET: &str = r#"{"author":{"Is":"@me"},"review_requested":false,"no_draft":true,
        "unreviewed":false,"review":"Any","since":"W1","repo":"api","labels":["bug"]}"#;

    #[test]
    fn a_single_set_goes_to_the_repo_it_names() {
        let folder = Folder::new("single");
        folder.write(SINGLE_SET);
        let (mut memory, mut f) = folder.open::<Filters>();
        assert_eq!(f.repo.as_deref(), Some("api"));
        assert_eq!(f.author, AuthorFilter::me());
        assert_eq!(f.labels, ["bug"]);

        memory.switch(&mut f, repo("web"));
        assert_eq!(f.author, AuthorFilter::Any);
        memory.save(&f);

        let (mut memory, mut f) = folder.open::<Filters>();
        assert_eq!(f.repo.as_deref(), Some("web"));
        memory.switch(&mut f, repo("api"));
        assert!(f.no_draft, "saving another repo kept the adopted filters");
    }

    #[test]
    fn a_single_set_for_a_repo_not_here_goes_to_all_without_its_labels() {
        let folder = Folder::new("single-ghost");
        folder.write(&SINGLE_SET.replace("api", "ghost"));
        let (mut memory, mut f) = folder.open::<Filters>();
        // Still selected: the app names it, then falls back to "all".
        assert_eq!(f.repo.as_deref(), Some("ghost"));
        memory.switch(&mut f, None);
        assert_eq!(f.since, Since::W1);
        assert!(f.labels.is_empty());
    }

    #[test]
    fn the_oldest_format_is_adopted_too() {
        let folder = Folder::new("oldest");
        folder.write(
            r#"{"filter":"Me","no_draft":true,"unreviewed":true,"not_mine":false,
                "since":"W1","repo":"api","author":null,"labels":[]}"#,
        );
        let (_, f) = folder.open::<Filters>();
        assert_eq!(f.repo.as_deref(), Some("api"));
        assert_eq!(f.author, AuthorFilter::me());
        assert!(f.unreviewed);
    }

    #[test]
    fn a_malformed_set_loses_only_itself() {
        let folder = Folder::new("malformed");
        let (api, web) = (folder.0.join("api"), folder.0.join("web"));
        folder.write(&format!(
            r#"{{"repo":"api","sets":{{{api:?}:{{"since":"Never"}},{web:?}:{{"since":"W1"}}}}}}"#
        ));
        let (mut memory, mut f) = folder.open::<Filters>();
        assert_eq!(f.repo.as_deref(), Some("api"));
        assert_eq!(f.since, Since::Off);
        memory.switch(&mut f, repo("web"));
        assert_eq!(f.since, Since::W1);
    }

    #[test]
    fn an_unreadable_file_gives_the_defaults() {
        let folder = Folder::new("garbage");
        folder.write("{ nope");
        assert_eq!(folder.open::<Filters>().1, Filters::default());
    }
}
