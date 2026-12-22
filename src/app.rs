//! The application state and its logic (independent of rendering).

use crate::columns::Columns;
use crate::detail::{DetailKey, DetailView};
use crate::fetch::{
    self, ChecksResult, DetailResult, FetchResult, IssuesResult, Job, LabelsResult, Loaded,
    MorePrsResult, ReleasesResult, ReposResult, RunsResult,
};
use crate::filters::{self, Filters};
use crate::gh::{self, RUN_DISPLAY_LIMIT};
use crate::issues::{Issue, IssueFilters, IssuesTab};
use crate::labels::LabelPicker;
use crate::memory::FilterMemory;
use crate::model::{ChecksState, Pr, Run};
use crate::pages::{self, PrPages, PrRow};
use crate::refresh::{AutoRefresh, RefreshSettings};
use crate::releases::{ReleasesTab, RepoRelease};
use crate::repos::{self, CloneEvent, Repo, RepoSettings, ReposTab};
use crate::runfilters::{self, RunFilters};
use crate::search;
use crate::update::Update;
use ratatui::widgets::TableState;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

/// The GitHub account shown in the header. Three states rather than an
/// `Option`: while the call is in flight the corner must stay empty, not flash
/// `@?` at every launch before settling on the real login.
#[derive(Debug, Clone, PartialEq)]
pub enum Login {
    Loading,
    Known(String),
    Unknown,
}

impl Login {
    /// What the header should print, or `None` while we are still asking.
    pub fn label(&self) -> Option<String> {
        match self {
            Login::Loading => None,
            Login::Known(name) => Some(format!("@{name}")),
            Login::Unknown => Some("@?".to_string()),
        }
    }
}

/// Which text field we are currently entering (prompt mode).
#[derive(Clone, Copy, PartialEq)]
pub enum InputKind {
    Author,
    /// The `/` search. Unlike the author it applies live, on every
    /// keystroke, and is never sent to `gh`.
    Search,
}

/// A yes/no question in the footer. Holds the keyboard until answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Confirm {
    /// Clone the ticked repos: how many, and into which folder.
    Clone { count: usize, into: String },
    /// Install the release the header announces.
    Upgrade { version: String },
    /// Quit while a clone batch runs.
    Quit,
}

/// The rows of the filter panel, in display order.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FilterField {
    Since,
    NoDraft,
    /// PRs tab: `-reviewed-by:@me`, hides the PRs I already reviewed.
    NotReviewedByMe,
    /// PRs tab: the `review:` qualifier.
    Review,
    Repo,
    Author,
    /// PRs tab: `review-requested:@me`.
    ReviewAsked,
    Label,
    /// Actions tab only: show the runs of my PRs' branches only.
    OnlyPrRuns,
    /// Actions tab only: keep the runs that failed / are running / succeeded.
    RunStatus,
    /// Actions tab only: keep the runs triggered by one event.
    RunEvent,
    /// Actions tab only: keep the runs of one workflow.
    RunWorkflow,
    /// Repos tab only: whose repos to list (account or org).
    Owner,
    /// Repos tab only: show archived repos too.
    Archived,
    /// Repos tab only: show forks too.
    Forks,
    /// Repos tab only: hide the repos already cloned (in memory).
    HideCloned,
    /// Issues tab only: any / @me / nobody.
    Assignee,
}

/// How long the filter arrows wait for another press before reloading:
/// cycling through five repos then loads the fifth only.
const FILTER_SETTLE: Duration = Duration::from_millis(500);

/// Panel rows on the PRs tab. `Repo` comes first: it is the shared filter.
const PR_FIELDS: [FilterField; 8] = [
    FilterField::Repo,
    FilterField::Author,
    FilterField::ReviewAsked,
    FilterField::Since,
    FilterField::NoDraft,
    FilterField::NotReviewedByMe,
    FilterField::Review,
    FilterField::Label,
];

/// Panel rows on the Actions tab: the shared filter, plus its own four.
const RUN_FIELDS: [FilterField; 5] = [
    FilterField::Repo,
    FilterField::OnlyPrRuns,
    FilterField::RunStatus,
    FilterField::RunEvent,
    FilterField::RunWorkflow,
];

/// Panel rows on the Repos tab. No `Repo` row: the folder filter means
/// nothing for a list of repos that are, mostly, not in the folder yet.
const REPO_FIELDS: [FilterField; 4] = [
    FilterField::Owner,
    FilterField::Archived,
    FilterField::Forks,
    FilterField::HideCloned,
];

/// Panel rows on the Issues tab. `Repo`, `Author`, `Since` and `Label` are
/// the PRs tab's rows, but here they edit the issue filters.
const ISSUE_FIELDS: [FilterField; 5] = [
    FilterField::Repo,
    FilterField::Author,
    FilterField::Assignee,
    FilterField::Since,
    FilterField::Label,
];

/// The panel rows for `tab`. The cursor is an index into THIS slice, so its
/// length changes with the tab (hence the clamping in `set_tab`).
pub fn fields_for(tab: Tab) -> &'static [FilterField] {
    match tab {
        Tab::Prs => &PR_FIELDS,
        Tab::Runs => &RUN_FIELDS,
        Tab::Repos => &REPO_FIELDS,
        Tab::Issues => &ISSUE_FIELDS,
        // One row per repo needs no narrowing: the panel says so.
        Tab::Releases => &[],
    }
}

/// Does this filter feed BOTH flows? Today only the repo filter does: it
/// restricts the repos scanned by `gh pr list` AND by `gh run list`.
pub fn is_common(field: FilterField) -> bool {
    matches!(field, FilterField::Repo)
}

/// The section a field is displayed under, in the panel. The Issues tab
/// shares no filter with the others: one section.
pub fn section_of(tab: Tab, field: FilterField) -> &'static str {
    if tab == Tab::Issues {
        return "Issues";
    }
    if is_common(field) {
        return "Common";
    }
    match field {
        FilterField::OnlyPrRuns
        | FilterField::RunStatus
        | FilterField::RunEvent
        | FilterField::RunWorkflow => "Actions",
        FilterField::Owner
        | FilterField::Archived
        | FilterField::Forks
        | FilterField::HideCloned => "Repos",
        _ => "PRs",
    }
}

/// The application's tabs.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tab {
    Prs,
    Runs,
    Issues,
    Repos,
    Releases,
}

impl Tab {
    /// The next tab (cycle Prs -> Runs -> Issues -> Repos -> Releases -> Prs).
    pub fn next(self) -> Tab {
        match self {
            Tab::Prs => Tab::Runs,
            Tab::Runs => Tab::Issues,
            Tab::Issues => Tab::Repos,
            Tab::Repos => Tab::Releases,
            Tab::Releases => Tab::Prs,
        }
    }
}

/// One status line per tab, for the tabs off screen (`App::status` holds
/// the one on screen).
#[derive(Debug, Default)]
struct TabLines {
    prs: String,
    runs: String,
    issues: String,
    repos: String,
    releases: String,
}

impl TabLines {
    fn slot(&mut self, tab: Tab) -> &mut String {
        match tab {
            Tab::Prs => &mut self.prs,
            Tab::Runs => &mut self.runs,
            Tab::Issues => &mut self.issues,
            Tab::Repos => &mut self.repos,
            Tab::Releases => &mut self.releases,
        }
    }
}

/// The tabs a job's result is shown on.
fn tabs_of(job: Job) -> &'static [Tab] {
    match job {
        Job::Prs => &[Tab::Prs],
        Job::Runs => &[Tab::Runs],
        Job::Both => &[Tab::Prs, Tab::Runs],
    }
}

/// The tab to open on: Repos when the folder holds no git repo — there is
/// nothing to show elsewhere, and cloning is what comes next.
pub fn initial_tab(root: &Path) -> Tab {
    if gh::discover_repos(root).unwrap_or_default().is_empty() {
        Tab::Repos
    } else {
        Tab::Prs
    }
}

pub struct App {
    pub root: PathBuf,
    pub prs: Vec<Pr>,
    /// How many PRs each repo is asked for, and which have more: the PRs
    /// tab's infinite scroll.
    pub pr_pages: PrPages,
    pub table_state: TableState,
    pub status: String,
    pub loading: bool,
    pub spinner_frame: usize,
    pub should_quit: bool,

    pub filters: Filters,
    /// The other repos' PR filters: each repo has its own.
    filter_memory: FilterMemory<Filters>,
    /// The same, for the Issues tab.
    issue_filter_memory: FilterMemory<IssueFilters>,
    /// The label picker, while open.
    pub label_picker: Option<LabelPicker>,
    /// The labels of the repos whose picker was opened, until gh-ui quits.
    labels: HashMap<String, Vec<String>>,
    /// The repos whose labels are on their way.
    labels_loading: HashSet<String>,
    /// Column order and visibility, per tab (key `c`).
    pub columns: Columns,
    pub repos: Vec<String>,
    /// A refresh asked for while another one was still running (widened with
    /// `Job::merge` if several pile up).
    pending_job: Option<Job>,
    /// A reload asked for by the filter arrows, and when it goes: each press
    /// pushes that moment back by `FILTER_SETTLE` (see `settle_filter_change`).
    filter_reload: Option<(Job, Instant)>,
    /// The same, for the Issues tab's filter arrows.
    issue_filter_reload: Option<Instant>,
    /// Numbers the PR loads, in the order they start: their checks arrive
    /// after the list, maybe after those of a later load. Lists never
    /// overlap (`loading`), so the one landing is always number `checks_seq`.
    checks_seq: u64,
    /// The load each repo's rows on screen come from: checks of an older
    /// load are about rows since replaced, and are dropped.
    rows_seq: HashMap<String, u64>,
    /// The loads whose checks are still on their way: while any is, the
    /// spinner keeps turning and the auto-refresh waits rather than pile
    /// slow `gh` calls on top of those still running.
    checks_running: HashSet<u64>,

    /// The authenticated GitHub account, resolved once at startup.
    pub login: Login,
    /// The self-upgrade (`U`): what the header's chip says, if anything.
    pub update: Update,
    /// Auto-refresh pace, cycled with key `a`. `Off` = disabled.
    pub auto_refresh: AutoRefresh,
    /// Time of the last load start (to pace the auto-refresh).
    last_refresh: Instant,
    /// Seconds the countdown showed on the previous tick, so we redraw once a
    /// second instead of at every one of the loop's ten ticks.
    last_countdown: Option<u64>,
    /// A one-shot note appended to the next status line — today, the repo
    /// filter we had to drop. Kept out of `status` so the message survives the
    /// "Loading…" that the reload writes over it.
    notice: Option<String>,

    /// Input in progress (author/search): `None` = not in input mode.
    pub input_kind: Option<InputKind>,
    pub input_buffer: String,
    /// A yes/no prompt waiting for its answer (clone, quit).
    pub confirm: Option<Confirm>,
    /// Free-text search (key `/`), applied client-side to the fetched rows.
    /// Empty = no search. Transient on purpose: never saved, never restored.
    pub search: String,

    /// Filter panel open (key `f`).
    pub filter_panel_open: bool,
    /// Currently focused panel row (index into `FILTER_FIELDS`).
    pub filter_cursor: usize,

    /// Column panel open (key `c`).
    pub column_panel_open: bool,
    /// Currently focused panel row (index into the active tab's entries).
    pub column_cursor: usize,
    /// Whether the column under the cursor is "grabbed" (key `space`): while
    /// true, `↑`/`↓` move that column instead of the cursor. There is no
    /// separate "which column" state — the grabbed column is always the one
    /// under `column_cursor`.
    pub column_grabbed: bool,

    /// Whether the help screen is shown (key `?`).
    pub show_help: bool,

    /// The currently displayed tab.
    pub active_tab: Tab,
    pub runs: Vec<Run>,
    pub run_table_state: TableState,
    /// The Actions tab's own filters (branch toggle, status, event, workflow).
    /// Local to the view: never sent to `gh`, never saved to disk.
    pub run_filters: RunFilters,
    /// Have we already loaded the runs at least once?
    runs_loaded: bool,
    /// Have we already loaded the PRs at least once? False only when the app
    /// opened on the Repos tab: the PRs tab then loads on its first visit.
    prs_loaded: bool,

    /// The Repos tab: its list, filters, ticks and clone batch.
    pub repo_tab: ReposTab,
    pub repo_table_state: TableState,
    /// The Issues tab: its issues, filters and loading flag.
    pub issue_tab: IssuesTab,
    pub issue_table_state: TableState,
    /// The Releases tab: the latest release of each repo, and its loading
    /// flags.
    pub release_tab: ReleasesTab,
    pub release_table_state: TableState,
    /// The PR detail view (`enter` on a PR), drawn in place of the table while
    /// open.
    pub detail: Option<DetailView>,
    /// How many rows the table showed at the last draw: the jump of
    /// `PgUp`/`PgDn`. Written by `ui::render`, which alone knows the height.
    pub page_rows: usize,
    /// A repo-list load is in flight. Separate from `loading`: the list is
    /// not a `Job`, it never merges with the PR and run flows.
    repos_loading: bool,
    /// A repo-list reload asked for while one was in flight.
    repos_pending: bool,
    /// The status line of every tab off screen. A load writes its own
    /// tab's line (`set_line`); switching tabs puts the leaving tab's line
    /// away and brings the new one's back — so no tab shows another's news.
    lines: TabLines,

    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
}

/// What `enter` does on the list (see `App::enter_action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterAction {
    /// The Repos tab's clone button: ask to clone the ticked repos.
    Clone,
    /// A PR: open it in the detail view.
    Detail,
    /// A repo's `More` row: load its next page (again, if it failed).
    More,
    /// Anything else: open the selected row on GitHub.
    Browser,
}

impl App {
    pub fn new(root: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        let (filter_memory, filters) = FilterMemory::load("filters.json", &root);
        let (issue_filter_memory, issue_filters) = FilterMemory::load("issuefilters.json", &root);
        Self {
            root,
            prs: Vec::new(),
            pr_pages: PrPages::default(),
            table_state: TableState::default(),
            status: String::from("Starting…"),
            loading: false,
            spinner_frame: 0,
            should_quit: false,
            filters,
            filter_memory,
            issue_filter_memory,
            label_picker: None,
            labels: HashMap::new(),
            labels_loading: HashSet::new(),
            columns: Columns::load(),
            repos: Vec::new(),
            pending_job: None,
            filter_reload: None,
            issue_filter_reload: None,
            checks_seq: 0,
            rows_seq: HashMap::new(),
            checks_running: HashSet::new(),
            login: Login::Loading,
            update: Update::None,
            auto_refresh: RefreshSettings::load().auto_refresh,
            last_refresh: Instant::now(),
            last_countdown: None,
            notice: None,
            input_kind: None,
            input_buffer: String::new(),
            confirm: None,
            search: String::new(),
            filter_panel_open: false,
            filter_cursor: 0,
            column_panel_open: false,
            column_cursor: 0,
            column_grabbed: false,
            show_help: false,
            active_tab: Tab::Prs,
            runs: Vec::new(),
            run_table_state: TableState::default(),
            run_filters: RunFilters::default(),
            runs_loaded: false,
            prs_loaded: false,
            repo_tab: ReposTab::with_owner(RepoSettings::load().owner),
            repo_table_state: TableState::default(),
            issue_tab: IssuesTab {
                filters: issue_filters,
                ..Default::default()
            },
            issue_table_state: TableState::default(),
            release_tab: ReleasesTab::default(),
            release_table_state: TableState::default(),
            detail: None,
            page_rows: 1,
            repos_loading: false,
            repos_pending: false,
            lines: TabLines::default(),
            tx,
            rx,
        }
    }

    /// Reloads what the active tab shows.
    pub fn refresh(&mut self) {
        match self.active_tab {
            Tab::Repos => self.refresh_repos(),
            // The auto-refresh reloads the issues too, so this reload counts
            // as a tick: the countdown restarts, as `refresh_job` does it.
            Tab::Issues => {
                self.last_refresh = Instant::now();
                self.refresh_issues();
            }
            // Same for the releases.
            Tab::Releases => {
                self.last_refresh = Instant::now();
                self.refresh_releases();
            }
            _ => self.refresh_job(self.active_job()),
        }
    }

    /// The flow the active tab displays — and, on the other tabs,
    /// the one the auto-refresh keeps fresh in the background: the repo list
    /// itself rarely changes and is never auto-reloaded.
    fn active_job(&self) -> Job {
        match self.active_tab {
            Tab::Prs => Job::Prs,
            Tab::Runs => Job::Runs,
            Tab::Repos | Tab::Issues | Tab::Releases => {
                if self.runs_loaded {
                    Job::Both
                } else {
                    Job::Prs
                }
            }
        }
    }

    /// Starts `job` in the background — or remembers it if a load is already in
    /// flight. Two jobs waiting are merged, never replaced: asking for the PRs
    /// then the runs must not lose the PRs.
    fn refresh_job(&mut self, job: Job) {
        // A reload the filter arrows still hold is taken in: this one reads
        // the same filters, so letting the held one fire would repeat it.
        let job = match self.filter_reload.take() {
            Some((held, _)) => held.merge(job),
            None => job,
        };
        if self.loading {
            self.pending_job = Some(match self.pending_job {
                Some(pending) => pending.merge(job),
                None => job,
            });
            return;
        }
        self.loading = true;
        self.pending_job = None;
        self.last_refresh = Instant::now();
        self.reconcile_with_the_folder();
        // Only the tabs this job reloads say so.
        for &tab in tabs_of(job) {
            self.set_line(tab, String::from("Loading…"));
        }
        self.pr_pages.sync(&self.filters);
        self.checks_seq += 1;
        // A runs-only load asks for no checks: nothing to wait for.
        if job != Job::Runs {
            self.checks_running.insert(self.checks_seq);
        }
        fetch::spawn(
            job,
            self.root.clone(),
            self.filters.clone(),
            self.pr_pages.limits(),
            self.checks_seq,
            self.tx.clone(),
        );
    }

    /// Asks for `repo`'s next page of PRs — or remembers it if a load is
    /// already in flight: a reload landing meanwhile would bring back the
    /// rows the page is about to replace, or the other way round.
    fn load_more(&mut self, repo: &str) {
        // A held filter reload too: the page would come under the new filters
        // and land in a list loaded under the old ones.
        if self.loading || self.filter_reload.is_some() {
            self.pr_pages.pending = Some(repo.to_string());
            return;
        }
        self.loading = true;
        self.pr_pages.pending = None;
        self.pr_pages.loading = Some(repo.to_string());
        self.pr_pages.sync(&self.filters);
        let limit = self.pr_pages.next_page(repo);
        self.set_line(Tab::Prs, format!("Loading more PRs of {repo}…"));
        self.checks_seq += 1;
        self.checks_running.insert(self.checks_seq);
        fetch::spawn_more_prs(
            self.root.clone(),
            repo.to_string(),
            self.filters.clone(),
            limit,
            self.checks_seq,
            self.tx.clone(),
        );
    }

    /// Stores a repo's next page in place of its rows, and returns the
    /// status line describing it. The cursor stays where it was: on the
    /// `More` row it now points at the first new PR, elsewhere it follows
    /// its own PR, which new rows above may have pushed down.
    fn apply_more_prs(&mut self, result: MorePrsResult) -> String {
        self.pr_pages.loading = None;
        // Asked with filters since changed: the reload they started brings
        // the right rows.
        if result.filters != self.filters {
            return String::from("Loading…");
        }
        let mut prs = match result.prs {
            Ok(prs) => prs,
            Err(message) => {
                self.pr_pages.drop_page(&result.repo);
                return format!("{}: {message}", result.repo);
            }
        };
        carry_checks(&self.prs, &mut prs);
        self.rows_seq.insert(result.repo.clone(), self.checks_seq);
        let selected = self.table_state.selected();
        let on_pr = selected.and_then(|i| match self.pr_rows().get(i) {
            Some(PrRow::Pr(pr)) => Some((pr.repo.clone(), pr.number)),
            _ => None,
        });

        let before = self.prs.iter().filter(|pr| pr.repo == result.repo).count();
        let after = prs.len();
        self.pr_pages.record(&result.repo, after, result.limit);
        // The repo's rows are contiguous (`fan_out` keeps them grouped):
        // the new ones take their place.
        let at = self
            .prs
            .iter()
            .position(|pr| pr.repo == result.repo)
            .unwrap_or(self.prs.len());
        self.prs.retain(|pr| pr.repo != result.repo);
        self.prs.splice(at..at, prs);

        match on_pr {
            Some((repo, number)) => self.select_pr(&repo, number),
            None => {
                let rows = self.pr_rows().len();
                self.table_state
                    .select(selected.map(|i| i.min(rows.saturating_sub(1))));
            }
        }
        format!(
            "{} PR(s) — {} more from {}",
            self.prs.len(),
            after.saturating_sub(before),
            result.repo
        )
    }

    /// How long before the next automatic reload, or `None` when the
    /// auto-refresh is off. Saturating: a reload that is overdue — held back
    /// because a prompt is open, or still in flight — reads zero rather than
    /// wrapping around.
    pub fn time_to_refresh(&self) -> Option<Duration> {
        let interval = self.auto_refresh.interval()?;
        Some(interval.saturating_sub(self.last_refresh.elapsed()))
    }

    /// Re-reads which repos this root holds, and drops a repo filter that is
    /// not among them. Runs at the start of every load, BEFORE `gh` does: the
    /// filter names a FOLDER while the config is global, so a selection made
    /// in `~/dev/perso` would send every query to a repo that is not in
    /// `~/dev/client` and bring back an empty screen explaining nothing.
    ///
    /// `read_dir` is cheap enough to run on this thread, and the fetch redoes
    /// it anyway to build the list it returns.
    fn reconcile_with_the_folder(&mut self) {
        self.repos = gh::discover_repos(&self.root).unwrap_or_default();
        if let Some(dropped) = filters::missing_repo(self.filters.repo.as_deref(), &self.repos) {
            self.filter_memory.switch(&mut self.filters, None);
            self.notice = Some(format!("repo \"{dropped}\" is not here, showing all"));
        }
    }

    /// Asks for the authenticated account. Called once, at startup.
    pub fn load_login(&mut self) {
        fetch::spawn_login(self.tx.clone());
    }

    /// Everything the first frame needs: the account, the orgs, and the
    /// first load of the tab we open on.
    pub fn start(&mut self) {
        self.load_login();
        fetch::spawn_orgs(self.tx.clone());
        fetch::spawn_update_check(self.tx.clone());
        match initial_tab(&self.root) {
            Tab::Repos => self.set_tab(Tab::Repos),
            _ => self.refresh(),
        }
    }

    /// Is anything loading? Drives the header's spinner.
    pub fn is_busy(&self) -> bool {
        // A reload held by the filter arrows counts: the spinner says at once
        // that the rows on screen are about to change.
        self.loading
            || !self.checks_running.is_empty()
            || self.filter_reload.is_some()
            || self.issue_filter_reload.is_some()
            || self.repos_loading
            || self.issue_tab.loading
            || self.release_tab.loading
            || self.repo_tab.cloning
            || !self.labels_loading.is_empty()
            || self.detail.as_ref().is_some_and(|view| view.loading)
    }

    /// Reloads the Repos tab's list — or queues it behind the one in flight,
    /// or explains why it cannot run when no owner is known yet.
    pub fn refresh_repos(&mut self) {
        let Some(owner) = self.repo_tab.filters.owner.clone() else {
            self.set_line(
                Tab::Repos,
                match self.login {
                    Login::Unknown => "No GitHub account: cannot list repos".to_string(),
                    _ => "Waiting for the GitHub account…".to_string(),
                },
            );
            return;
        };
        if self.repos_loading {
            self.repos_pending = true;
            return;
        }
        self.repos_loading = true;
        self.repos_pending = false;
        self.set_line(Tab::Repos, format!("Loading {owner}'s repos…"));
        fetch::spawn_repos(
            self.root.clone(),
            owner,
            self.repo_tab.filters.clone(),
            self.tx.clone(),
        );
    }

    /// Reloads the Issues tab — or queues it behind the load in flight. The
    /// repo filter is checked against the folder first, as for the PRs.
    pub fn refresh_issues(&mut self) {
        // Same as `refresh_job`: a held arrow reload would only repeat this one.
        self.issue_filter_reload = None;
        if self.issue_tab.loading {
            self.issue_tab.pending = true;
            return;
        }
        self.issue_tab.loading = true;
        self.issue_tab.pending = false;
        self.reconcile_issue_repo();
        self.set_line(Tab::Issues, String::from("Loading issues…"));
        fetch::spawn_issues(
            self.root.clone(),
            self.issue_tab.filters.clone(),
            self.tx.clone(),
        );
    }

    /// `reconcile_with_the_folder` for the issue filters: re-reads the
    /// folder and drops an issue repo filter it does not hold. The note goes
    /// into the Issues tab's next line, not the PRs'.
    fn reconcile_issue_repo(&mut self) {
        self.repos = gh::discover_repos(&self.root).unwrap_or_default();
        let selected = self.issue_tab.filters.repo.as_deref();
        if let Some(dropped) = filters::missing_repo(selected, &self.repos) {
            self.issue_filter_memory
                .switch(&mut self.issue_tab.filters, None);
            self.issue_tab.notice = Some(format!("repo \"{dropped}\" is not here, showing all"));
        }
    }

    /// Reloads the Releases tab — or queues it behind the load in flight.
    /// No repo filter to reconcile: the tab always shows the whole folder.
    pub fn refresh_releases(&mut self) {
        if self.release_tab.loading {
            self.release_tab.pending = true;
            return;
        }
        self.release_tab.loading = true;
        self.release_tab.pending = false;
        self.set_line(Tab::Releases, String::from("Loading releases…"));
        fetch::spawn_releases(self.root.clone(), self.tx.clone());
    }

    /// What the auto-refresh reloads: the flow the active tab shows (the
    /// PRs behind the Repos, Issues and Releases tabs), plus the issues and
    /// the releases once they have been loaded — whichever tab is on screen,
    /// as the runs are — and the PR detail while it is open.
    fn background_reload(&mut self) {
        self.refresh_job(self.active_job());
        if self.issue_tab.loaded {
            self.refresh_issues();
        }
        if self.release_tab.loaded {
            self.refresh_releases();
        }
        // An open detail too: its Checks section is how one waits for CI.
        self.reload_detail();
    }

    /// The owner picker's values, from what is known so far.
    pub fn owners(&self) -> Vec<String> {
        let login = match &self.login {
            Login::Known(name) => Some(name.as_str()),
            _ => None,
        };
        repos::owners(login, self.repo_tab.orgs.as_deref().unwrap_or(&[]))
    }

    /// Settles the owner as the account and the orgs come in: none picked
    /// yet → the account; a saved one the account no longer reaches (org
    /// left) → the account too, but only once the orgs are known. The
    /// fallback is not saved: a `gh org list` that failed for a moment must
    /// not erase the choice. Reloads the list when the tab is on screen.
    fn reconcile_owner(&mut self) {
        if !matches!(self.login, Login::Known(_)) {
            if self.active_tab == Tab::Repos && self.repo_tab.filters.owner.is_none() {
                self.refresh_repos(); // says why the tab stays empty
            }
            return;
        }
        let current = self.repo_tab.filters.owner.clone();
        if current.is_some() && self.repo_tab.orgs.is_none() {
            return;
        }
        let target = repos::valid_owner(current.as_deref(), &self.owners());
        if target != current
            && let Some(owner) = target
        {
            self.repo_tab.set_owner(owner);
            self.reset_repo_selection();
            if self.active_tab == Tab::Repos {
                self.refresh_repos();
            }
        }
    }

    /// Keeps the state alive on every loop iteration. Returns `true` if the
    /// display must be refreshed (a result arrived, or a load is animating the
    /// spinner) — to avoid redrawing a frozen screen 10×/s for nothing.
    pub fn on_tick(&mut self) -> bool {
        let mut changed = false;

        while let Ok(msg) = self.rx.try_recv() {
            // The PR/run lines this message brings, one per tab. Empty = not
            // a PR/run load, so `loading` must stay as it is: the login, the
            // orgs, the repo list and the issues share the channel, and
            // clearing `loading` here would cut short a fetch still in flight.
            let lines: Vec<(Tab, String)> = match msg {
                Loaded::Prs(result) => vec![(Tab::Prs, self.apply_prs(result))],
                Loaded::MorePrs(result) => vec![(Tab::Prs, self.apply_more_prs(result))],
                Loaded::Checks(result) => {
                    self.apply_checks(result);
                    Vec::new()
                }
                Loaded::ChecksDone(seq) => {
                    self.checks_running.remove(&seq);
                    Vec::new()
                }
                Loaded::Runs(result) => vec![(Tab::Runs, self.apply_runs(result))],
                // PRs FIRST: `apply_runs` counts the visible runs, which are
                // cross-referenced against `self.prs`.
                Loaded::Both(prs, runs) => {
                    let prs = self.apply_prs(prs);
                    let runs = self.apply_runs(runs);
                    vec![(Tab::Prs, prs), (Tab::Runs, runs)]
                }
                Loaded::User(login) => {
                    self.login = match login {
                        Some(name) => Login::Known(name),
                        None => Login::Unknown,
                    };
                    self.reconcile_owner();
                    Vec::new()
                }
                Loaded::Orgs(orgs) => {
                    self.repo_tab.orgs = Some(orgs);
                    self.reconcile_owner();
                    Vec::new()
                }
                Loaded::Repos(result) => {
                    self.apply_repos(result);
                    Vec::new()
                }
                Loaded::Clone(event) => {
                    self.apply_clone(event);
                    Vec::new()
                }
                Loaded::Issues(result) => {
                    self.apply_issues(result);
                    Vec::new()
                }
                Loaded::Labels(result) => {
                    self.apply_labels(result);
                    Vec::new()
                }
                Loaded::Releases(result) => {
                    self.apply_releases(result);
                    Vec::new()
                }
                Loaded::Detail(result) => {
                    self.apply_detail(result);
                    Vec::new()
                }
                Loaded::UpdateCheck(version) => {
                    if let Some(version) = version {
                        self.update = Update::Available(version);
                    }
                    Vec::new()
                }
            };
            if !lines.is_empty() {
                // The dropped-repo note concerns every flow of this load.
                let notice = self.notice.take();
                for (tab, line) in lines {
                    let line = match &notice {
                        Some(notice) => format!("{line} · {notice}"),
                        None => line,
                    };
                    self.set_line(tab, line);
                }
                self.loading = false;
            }
            changed = true;
        }

        // The filter arrows' reload, once no press has come for a while. Its
        // own queue still applies: `refresh_job` holds it while a load runs.
        // Held too while a prompt is open, like the auto-refresh: rows must
        // not move under the user's typing, and submitting reloads anyway.
        let now = Instant::now();
        let prompt_open = self.is_prompt_open();
        if let Some((job, at)) = self.filter_reload
            && now >= at
            && !prompt_open
        {
            self.filter_reload = None;
            self.refresh_job(job);
        }
        if let Some(at) = self.issue_filter_reload
            && now >= at
            && !prompt_open
        {
            self.issue_filter_reload = None;
            self.refresh_issues();
        }

        if !self.loading
            && let Some(job) = self.pending_job
        {
            self.refresh_job(job);
        }
        // A queued page goes only if the cursor still waits on its row:
        // elsewhere, or under filters that changed meanwhile, it would load
        // rows nobody is looking at. Reaching the row again asks again.
        if !self.loading
            && let Some(repo) = self.pr_pages.pending.take()
            && self.selected_more().as_deref() == Some(repo.as_str())
        {
            self.load_more(&repo);
        }
        if !self.repos_loading && self.repos_pending {
            self.refresh_repos();
        }
        if !self.issue_tab.loading && self.issue_tab.pending {
            self.refresh_issues();
        }
        if !self.release_tab.loading && self.release_tab.pending {
            self.refresh_releases();
        }

        // Auto-refresh: if a pace is set, no load is in progress, no prompt
        // (text or yes/no) is open and the interval has elapsed, we relaunch.
        // Holding it while the user types keeps a reload from resetting the
        // selection under their fingers — and `last_refresh` is deliberately
        // NOT touched here, so the reload fires on the first tick after the
        // prompt closes rather than skipping a beat.
        if let Some(interval) = self.auto_refresh.interval()
            && !self.loading
            && self.checks_running.is_empty()
            && !self.is_prompt_open()
            && self.last_refresh.elapsed() >= interval
        {
            self.background_reload();
        }

        // The countdown runs down in the header: ask for a redraw when the
        // second it shows changes, and only then. Off means `None` on both
        // sides, so a disabled auto-refresh never wakes the screen up.
        let countdown = self.time_to_refresh().map(|left| left.as_secs());
        if countdown != self.last_countdown {
            self.last_countdown = countdown;
            changed = true;
        }

        if self.is_busy() {
            self.spinner_frame = self.spinner_frame.wrapping_add(1);
            changed = true; // the spinner is spinning → we must redraw
        }

        changed
    }

    /// Stores a PR load and returns the status line describing it.
    fn apply_prs(&mut self, result: FetchResult) -> String {
        let mut prs = result.prs;
        carry_checks(&self.prs, &mut prs);
        for pr in &prs {
            self.rows_seq.insert(pr.repo.clone(), self.checks_seq);
        }
        self.prs = prs;
        self.pr_pages.set_full(result.full);
        self.prs_loaded = true;
        self.repos = result.all_repos;
        // The search survives a reload: the new rows go through it before the
        // selection is placed, so a refresh can never select a hidden row.
        // The runs are cross-referenced against the PRs: their view moves too.
        self.reset_pr_selection();
        self.reset_run_selection();
        format!(
            "{} PR(s) — {} repo(s){}",
            self.prs.len(),
            result.scanned,
            errors_suffix(result.errors)
        )
    }

    /// Fills in a repo's PR checks, the second request of a load. Only the
    /// checks of the load the repo's rows come from (see `rows_seq`): an
    /// older load's describe rows since replaced, a discarded page's rows
    /// never shown. These checks are the last word on the rows: a PR they
    /// leave out (opened or closed between the two requests shifted the
    /// window), or every PR when the request failed, reads
    /// `ChecksState::Unknown` — neither `…` nor checks carried over, which
    /// were only meant to last until now.
    fn apply_checks(&mut self, result: ChecksResult) {
        if self.rows_seq.get(&result.repo) != Some(&result.seq) {
            return;
        }
        let states: HashMap<u64, ChecksState> = match result.checks {
            Ok(checks) => checks.into_iter().collect(),
            Err(message) => {
                let line = if self.active_tab == Tab::Prs {
                    self.status.clone()
                } else {
                    self.lines.slot(Tab::Prs).clone()
                };
                // `gh`'s message may span lines: the status bar has one.
                let first = message.lines().next().unwrap_or_default();
                let note = format!("{line} · {}: checks failed: {first}", result.repo);
                self.set_line(Tab::Prs, note);
                HashMap::new()
            }
        };
        for pr in self.prs.iter_mut().filter(|pr| pr.repo == result.repo) {
            let state = states.get(&pr.number).copied();
            pr.checks = Some(state.unwrap_or(ChecksState::Unknown));
        }
    }

    /// Same for a run load. Call it AFTER `apply_prs` when both arrive together.
    fn apply_runs(&mut self, result: RunsResult) -> String {
        self.runs = result.runs;
        self.repos = result.all_repos;
        self.runs_loaded = true;
        let n = self.visible_runs().len();
        self.reset_run_selection();
        format!(
            "{n} run(s) — {} repo(s){}",
            result.scanned,
            errors_suffix(result.errors)
        )
    }

    /// Stores a repo-list load. An answer for an owner we already left is
    /// dropped: the reload queued by that change is on its way.
    fn apply_repos(&mut self, result: ReposResult) {
        self.repos_loading = false;
        if !self.repo_tab.filters.asks_the_same(&result.filters) {
            return;
        }
        match result.repos {
            Ok(list) => {
                self.repo_tab.apply_load(list, result.locals);
                self.sync_clone_prompt();
                let failed = self.repo_tab.failed_count();
                self.set_line(
                    Tab::Repos,
                    format!(
                        "{} repo(s) — {} cloned{}",
                        self.repo_tab.repos.len(),
                        self.repo_tab.cloned_count(),
                        if failed > 0 {
                            format!(" — {failed} clone(s) failed")
                        } else {
                            String::new()
                        }
                    ),
                );
            }
            Err(message) => {
                self.repo_tab.apply_load(Vec::new(), result.locals);
                // It already names the command (`gh repo list` failed: …).
                self.set_line(Tab::Repos, message);
            }
        }
        self.reset_repo_selection();
    }

    /// A reload drops the ticks the folder no longer allows (a repo cloned
    /// by hand meanwhile): an open clone prompt counts what is left, and
    /// closes when nothing is.
    fn sync_clone_prompt(&mut self) {
        let left = self.repo_tab.ticked.len();
        if let Some(Confirm::Clone { count, .. }) = &mut self.confirm {
            *count = left;
        }
        if left == 0 && matches!(self.confirm, Some(Confirm::Clone { .. })) {
            self.confirm = None;
        }
    }

    /// Writes `tab`'s status line: on screen now if `tab` is, put away for
    /// it otherwise. A load landing after the user left its tab must not
    /// paint over the line of the tab they went to.
    fn set_line(&mut self, tab: Tab, line: String) {
        if self.active_tab == tab {
            self.status = line;
        } else {
            *self.lines.slot(tab) = line;
        }
    }

    /// Stores an issue load; its line goes to the Issues tab.
    fn apply_issues(&mut self, result: IssuesResult) {
        self.repos = result.all_repos;
        self.issue_tab.apply_load(result.issues);
        let mut status = format!(
            "{} issue(s) — {} repo(s){}",
            self.issue_tab.issues.len(),
            result.scanned,
            errors_suffix(result.errors)
        );
        if let Some(notice) = self.issue_tab.notice.take() {
            status = format!("{status} · {notice}");
        }
        self.set_line(Tab::Issues, status);
        self.reset_issue_selection();
    }

    /// Stores a release load; its line goes to the Releases tab. It counts
    /// the repos that have a release against those asked: `2 release(s) —
    /// 4 repo(s)` says two of the four never released.
    fn apply_releases(&mut self, result: ReleasesResult) {
        self.repos = result.all_repos;
        self.release_tab.apply_load(result.releases);
        self.set_line(
            Tab::Releases,
            format!(
                "{} release(s) — {} repo(s){}",
                self.release_tab.released_count(),
                result.scanned,
                errors_suffix(result.errors)
            ),
        );
        self.reset_release_selection();
    }

    /// Applies one step of the clone batch. Its end brings new folders: the
    /// PRs (and runs, and issues, once loaded) pick them up, and the list
    /// recomputes its states from the folder.
    fn apply_clone(&mut self, event: CloneEvent) {
        let finished = event == CloneEvent::Finished;
        let line = self.repo_tab.apply_event(event);
        self.set_line(Tab::Repos, line);
        if finished {
            // "Clones in progress, quit anyway?" is no longer true.
            if self.confirm == Some(Confirm::Quit) {
                self.confirm = None;
            }
            self.refresh_job(if self.runs_loaded {
                Job::Both
            } else {
                Job::Prs
            });
            self.refresh_repos();
            // The new repos have issues and releases too.
            if self.issue_tab.loaded {
                self.refresh_issues();
            }
            if self.release_tab.loaded {
                self.refresh_releases();
            }
        }
        self.clamp_repo_selection();
    }

    // --- auto-refresh ---

    /// Advances to the next pace (`off → 1mn → … → 1h → off`) and remembers it.
    pub fn cycle_auto_refresh(&mut self) {
        let was_off = self.auto_refresh == AutoRefresh::Off;
        self.auto_refresh = self.auto_refresh.next();
        RefreshSettings {
            auto_refresh: self.auto_refresh,
        }
        .save();
        // Leaving `Off` refreshes right away, to start clean — what the ticks
        // will keep fresh, so not the Repos list even from its tab. Moving
        // from one pace to another only changes the tempo: `last_refresh` is
        // untouched, so shortening the interval can make the next tick fire
        // immediately.
        if was_off && self.auto_refresh != AutoRefresh::Off {
            self.background_reload();
        }
    }

    /// Turns the auto-refresh off in one keystroke (key `A`), whatever the
    /// current pace — cycling all the way round with `a` would take up to five
    /// presses. A no-op when it is already off, so we skip the pointless save.
    pub fn disable_auto_refresh(&mut self) {
        if self.auto_refresh == AutoRefresh::Off {
            return;
        }
        self.auto_refresh = AutoRefresh::Off;
        RefreshSettings {
            auto_refresh: self.auto_refresh,
        }
        .save();
    }

    // --- filter panel ---

    pub fn toggle_filter_panel(&mut self) {
        self.filter_panel_open = !self.filter_panel_open;
    }
    pub fn close_filter_panel(&mut self) {
        self.filter_panel_open = false;
    }

    /// The panel rows of the active tab.
    pub fn active_fields(&self) -> &'static [FilterField] {
        fields_for(self.active_tab)
    }

    /// Moves the panel cursor (clamped, without wrapping). Saturating: the
    /// Releases panel has no row at all.
    pub fn filter_cursor_next(&mut self) {
        let last = self.active_fields().len().saturating_sub(1);
        self.filter_cursor = (self.filter_cursor + 1).min(last);
    }
    pub fn filter_cursor_prev(&mut self) {
        self.filter_cursor = self.filter_cursor.saturating_sub(1);
    }

    /// Changes the value of the focused field. `forward` = cycle direction (←/→).
    pub fn filter_change(&mut self, forward: bool) {
        // `get`, not `[]`: an empty panel (Releases) has no focused field.
        let Some(&field) = self.active_fields().get(self.filter_cursor) else {
            return;
        };
        if self.active_tab == Tab::Issues {
            self.issue_filter_change(field, forward);
            return;
        }
        match field {
            FilterField::Since => {
                if forward {
                    self.filters.cycle_since();
                } else {
                    self.filters.cycle_since_back();
                }
            }
            FilterField::Review => {
                if forward {
                    self.filters.cycle_review();
                } else {
                    self.filters.cycle_review_back();
                }
            }
            FilterField::NoDraft => self.filters.toggle_no_draft(),
            FilterField::NotReviewedByMe => self.filters.toggle_unreviewed(),
            FilterField::ReviewAsked => self.filters.toggle_review_requested(),
            FilterField::Repo => {
                let current = self.filters.repo.as_deref();
                let repo = filters::step_repo(current, &self.repos, forward);
                self.filter_memory.switch(&mut self.filters, repo);
            }
            // View filters: local, so no re-fetch and nothing saved to disk.
            FilterField::OnlyPrRuns => {
                self.run_filters.toggle_only_pr_runs();
                self.reset_selection();
                return;
            }
            FilterField::RunStatus => {
                self.run_filters.cycle_status(forward);
                self.reset_selection();
                return;
            }
            FilterField::RunEvent => {
                let values = runfilters::events_of(&self.runs);
                self.run_filters.cycle_event(&values, forward);
                self.reset_selection();
                return;
            }
            FilterField::RunWorkflow => {
                let values = runfilters::workflows_of(&self.runs);
                self.run_filters.cycle_workflow(&values, forward);
                self.reset_selection();
                return;
            }
            FilterField::Owner => {
                // The batch's rows belong to this owner: switching would
                // wipe them while the clones still run.
                if self.repo_tab.cloning {
                    self.set_line(
                        Tab::Repos,
                        "Wait for the clone batch to finish to switch owner".to_string(),
                    );
                    return;
                }
                let current = self.repo_tab.filters.owner.clone();
                if let Some(owner) = repos::cycle_owner(&self.owners(), current.as_deref(), forward)
                    && current.as_deref() != Some(owner.as_str())
                {
                    RepoSettings {
                        owner: Some(owner.clone()),
                    }
                    .save();
                    self.repo_tab.set_owner(owner);
                    self.reset_repo_selection();
                    self.refresh_repos();
                }
                return;
            }
            FilterField::Archived => {
                self.repo_tab.filters.archived = !self.repo_tab.filters.archived;
                self.refresh_repos();
                return;
            }
            FilterField::Forks => {
                self.repo_tab.filters.forks = !self.repo_tab.filters.forks;
                self.refresh_repos();
                return;
            }
            // In memory, like the Actions tab's filters: no reload.
            FilterField::HideCloned => {
                self.repo_tab.filters.hide_cloned = !self.repo_tab.filters.hide_cloned;
                self.reset_repo_selection();
                return;
            }
            FilterField::Author => {
                if forward {
                    self.filters.cycle_author();
                } else {
                    self.filters.cycle_author_back();
                }
            }
            // picked in a list opened with Enter, not with ←/→
            FilterField::Label => return,
            // Issues tab only: handled by `issue_filter_change`.
            FilterField::Assignee => return,
        }
        self.settle_filter_change(field);
    }

    /// Enter on the focused field: opens the input (author) or the list
    /// (labels), or advances (others).
    pub fn filter_activate(&mut self) {
        match self.active_fields().get(self.filter_cursor) {
            Some(FilterField::Author) => self.start_input(InputKind::Author),
            Some(FilterField::Label) => self.open_label_picker(),
            _ => {
                self.filter_change(true);
                // Enter means the choice is made: no other press to wait for.
                if let Some((job, _)) = self.filter_reload.take() {
                    self.refresh_job(job);
                }
                if self.issue_filter_reload.take().is_some() {
                    self.refresh_issues();
                }
            }
        }
    }

    fn apply_filter_change(&mut self, field: FilterField) {
        self.filter_memory.save(&self.filters);
        self.refresh_job(self.job_after_change(field));
    }

    /// `apply_filter_change` for the arrows: the reload waits until they
    /// stop, so cycling through values does not load each one on the way.
    /// `on_tick` starts it once the moment set here has passed.
    fn settle_filter_change(&mut self, field: FilterField) {
        self.filter_memory.save(&self.filters);
        let job = self.job_after_change(field);
        // Merged like `pending_job`: Repo then Since must still reload both.
        let job = match self.filter_reload {
            Some((held, _)) => held.merge(job),
            None => job,
        };
        self.filter_reload = Some((job, Instant::now() + FILTER_SETTLE));
    }

    /// What to reload after `field` changed. A common filter narrows both
    /// flows, so both must be reloaded: otherwise the tab we are not looking at
    /// keeps the previous scope — and on the Actions tab `visible_runs` would
    /// cross-reference PR branches that no longer match the filter.
    /// Exception: as long as the runs have never been loaded we stay lazy, the
    /// first visit to the Actions tab will fetch them with the current filters.
    fn job_after_change(&self, field: FilterField) -> Job {
        if is_common(field) && self.runs_loaded {
            Job::Both
        } else {
            self.active_job()
        }
    }

    /// `filter_change` on the Issues tab: the same rows as on the PRs tab,
    /// but they edit the issue filters, and reload the issues only.
    fn issue_filter_change(&mut self, field: FilterField, forward: bool) {
        // Two disjoint fields of `self`: borrowing one mutably and the
        // other immutably is allowed, as long as it is done field by field.
        let f = &mut self.issue_tab.filters;
        match field {
            FilterField::Repo => {
                let repo = filters::step_repo(f.repo.as_deref(), &self.repos, forward);
                self.issue_filter_memory.switch(f, repo);
            }
            FilterField::Author => f.cycle_author(forward),
            FilterField::Assignee => f.cycle_assignee(forward),
            FilterField::Since => f.cycle_since(forward),
            // picked in a list opened with Enter, not with ←/→
            _ => return,
        }
        self.issue_filter_memory.save(&self.issue_tab.filters);
        self.issue_filter_reload = Some(Instant::now() + FILTER_SETTLE);
    }

    fn apply_issue_filter_change(&mut self) {
        self.issue_filter_memory.save(&self.issue_tab.filters);
        self.refresh_issues();
    }

    // --- label picker ---

    /// Opens the list of the selected repo's labels, on the PRs or the Issues
    /// tab. Labels belong to a repo: nothing to open on "all".
    fn open_label_picker(&mut self) {
        let (repo, ticked) = if self.active_tab == Tab::Issues {
            (&self.issue_tab.filters.repo, &self.issue_tab.filters.labels)
        } else {
            (&self.filters.repo, &self.filters.labels)
        };
        let Some(repo) = repo.clone() else {
            return;
        };
        let known = self.labels.get(&repo).map(Vec::as_slice);
        // Loaded on the first opening only — or still on their way, if the
        // list was closed before they came. `insert`: false if already there.
        let ask = known.is_none() && self.labels_loading.insert(repo.clone());
        self.label_picker = Some(LabelPicker::new(repo.clone(), ticked, known));
        if ask {
            fetch::spawn_labels(self.root.clone(), repo, self.tx.clone());
        }
    }

    /// Stores a repo's labels, for the open picker if it is about that repo,
    /// and for the next openings. A failure is not kept: reopening asks again.
    fn apply_labels(&mut self, result: LabelsResult) {
        self.labels_loading.remove(&result.repo);
        if let Some(picker) = &mut self.label_picker
            && picker.repo == result.repo
        {
            picker.loaded(result.labels.as_deref().map_err(String::as_str));
        }
        if let Ok(labels) = result.labels {
            self.labels.insert(result.repo, labels);
        }
    }

    /// Esc: closes the picker, the filter untouched.
    pub fn close_label_picker(&mut self) {
        self.label_picker = None;
    }

    /// Enter: filters on the ticked labels. Nothing reloads if they are the
    /// same as before.
    pub fn commit_label_picker(&mut self) {
        let Some(picker) = self.label_picker.take() else {
            return;
        };
        let issues = self.active_tab == Tab::Issues;
        let selected = if issues {
            &self.issue_tab.filters.repo
        } else {
            &self.filters.repo
        };
        // A load may have found the repo's folder gone, and fallen back to
        // "all": these labels are not for it.
        if selected.as_ref() != Some(&picker.repo) {
            return;
        }
        let Some(labels) = picker.chosen() else {
            return;
        };
        if issues {
            self.issue_tab.filters.labels = labels;
            self.apply_issue_filter_change();
        } else {
            self.filters.labels = labels;
            self.apply_filter_change(FilterField::Label);
        }
    }

    // --- column panel ---

    pub fn toggle_column_panel(&mut self) {
        self.column_panel_open = !self.column_panel_open;
        // Always reopen at the top: the cursor means nothing while closed.
        self.column_cursor = 0;
        // A stale grab would let the next opening move columns when the user
        // expects to move the cursor.
        self.column_grabbed = false;
    }
    pub fn close_column_panel(&mut self) {
        self.column_panel_open = false;
        self.column_grabbed = false;
    }

    /// Number of rows in the panel = number of columns of the ACTIVE tab.
    fn column_count(&self) -> usize {
        match self.active_tab {
            Tab::Prs => self.columns.prs.entries.len(),
            Tab::Runs => self.columns.runs.entries.len(),
            Tab::Repos => self.columns.repos.entries.len(),
            Tab::Issues => self.columns.issues.entries.len(),
            Tab::Releases => self.columns.releases.entries.len(),
        }
    }

    /// Moves the panel cursor (clamped, without wrapping), like
    /// `filter_cursor_next` / `filter_cursor_prev` do.
    pub fn column_cursor_next(&mut self) {
        self.column_cursor = (self.column_cursor + 1).min(self.column_count() - 1);
    }
    pub fn column_cursor_prev(&mut self) {
        self.column_cursor = self.column_cursor.saturating_sub(1);
    }

    /// Shows/hides the focused column, then saves.
    pub fn column_toggle(&mut self) {
        let i = self.column_cursor;
        match self.active_tab {
            Tab::Prs => self.columns.prs.toggle(i),
            Tab::Runs => self.columns.runs.toggle(i),
            Tab::Repos => self.columns.repos.toggle(i),
            Tab::Issues => self.columns.issues.toggle(i),
            Tab::Releases => self.columns.releases.toggle(i),
        }
        self.columns.save();
    }

    /// Moves the focused column (`up` = towards the left of the table). The
    /// cursor follows the entry, so moves can be chained.
    pub fn column_move(&mut self, up: bool) {
        let i = self.column_cursor;
        self.column_cursor = match (self.active_tab, up) {
            (Tab::Prs, true) => self.columns.prs.move_up(i),
            (Tab::Prs, false) => self.columns.prs.move_down(i),
            (Tab::Runs, true) => self.columns.runs.move_up(i),
            (Tab::Runs, false) => self.columns.runs.move_down(i),
            (Tab::Repos, true) => self.columns.repos.move_up(i),
            (Tab::Repos, false) => self.columns.repos.move_down(i),
            (Tab::Issues, true) => self.columns.issues.move_up(i),
            (Tab::Issues, false) => self.columns.issues.move_down(i),
            (Tab::Releases, true) => self.columns.releases.move_up(i),
            (Tab::Releases, false) => self.columns.releases.move_down(i),
        };
        self.columns.save();
    }

    /// Grabs the column under the cursor, or drops it if it is already
    /// grabbed (key `space`). Grabbing/dropping changes no layout — unlike
    /// `column_toggle` / `column_move` it must NOT call `self.columns.save()`.
    pub fn column_grab_toggle(&mut self) {
        self.column_grabbed = !self.column_grabbed;
    }

    /// Drops a grabbed column without moving it (`enter` or `esc` while
    /// grabbed). Same "no save" rule as `column_grab_toggle`.
    pub fn column_drop(&mut self) {
        self.column_grabbed = false;
    }

    // --- search ---

    /// The PRs the table shows: the fetched list, narrowed by the search.
    /// The PRs tab's counterpart of `visible_runs`.
    pub fn visible_prs(&self) -> Vec<&Pr> {
        search::keep_prs(&self.prs, &self.search)
    }

    /// The rows the PRs table shows: the visible PRs, and a `More` row at
    /// the end of every repo that has more.
    pub fn pr_rows(&self) -> Vec<PrRow<'_>> {
        pages::pr_rows(&self.prs, &self.search, &self.pr_pages)
    }

    /// The PR under the cursor, `None` on a `More` row.
    fn selected_pr(&self) -> Option<&Pr> {
        match self.pr_rows().get(self.table_state.selected()?)? {
            PrRow::Pr(pr) => Some(pr),
            PrRow::More(_) => None,
        }
    }

    /// The repo of the `More` row under the cursor, if it is on one.
    fn selected_more(&self) -> Option<String> {
        match self.pr_rows().get(self.table_state.selected()?)? {
            PrRow::More(repo) => Some(repo.to_string()),
            PrRow::Pr(_) => None,
        }
    }

    /// Puts the PRs cursor on `repo`'s PR `number`, if it is still visible.
    fn select_pr(&mut self, repo: &str, number: u64) {
        let found = self
            .pr_rows()
            .iter()
            .position(|row| matches!(row, PrRow::Pr(pr) if pr.repo == repo && pr.number == number));
        if let Some(i) = found {
            self.table_state.select(Some(i));
        }
    }

    /// The repos the Repos table shows: its list (minus the cloned ones if
    /// `hide cloned`), narrowed by the search.
    pub fn visible_repos(&self) -> Vec<&Repo> {
        search::keep_repos(self.repo_tab.listed(), &self.search)
    }

    /// The issues the Issues table shows: every loaded issue, narrowed by the
    /// search.
    pub fn visible_issues(&self) -> Vec<&Issue> {
        search::keep_issues(&self.issue_tab.issues, &self.search)
    }

    /// The rows the Releases table shows: one per repo, narrowed by the
    /// search.
    pub fn visible_releases(&self) -> Vec<&RepoRelease> {
        search::keep_releases(&self.release_tab.rows, &self.search)
    }

    /// Opens the search prompt, pre-filled with the active query so it can be
    /// refined rather than retyped.
    pub fn start_search(&mut self) {
        self.start_input(InputKind::Search);
    }

    /// Drops the search (esc). A no-op when there is nothing to drop, so esc
    /// in normal mode costs nothing when no search is active.
    pub fn clear_search(&mut self) {
        if self.search.is_empty() {
            return;
        }
        self.search.clear();
        self.reset_selection();
    }

    /// Mirrors the prompt into the live query — k9s-style, the list narrows at
    /// every keystroke and there is nothing to confirm.
    fn sync_search(&mut self) {
        if self.input_kind != Some(InputKind::Search) {
            return;
        }
        self.search = self.input_buffer.trim().to_string();
        self.reset_selection();
    }

    /// Puts both selections back on the first VISIBLE row (or on nothing when
    /// the view is empty). Every path that changes what is visible goes
    /// through here — a load, a search edit, the Actions toggle — so the
    /// selection can never point at a row the filter just hid.
    fn reset_selection(&mut self) {
        self.reset_pr_selection();
        self.reset_run_selection();
        self.reset_repo_selection();
        self.reset_issue_selection();
        self.reset_release_selection();
    }

    /// The per-tab halves of `reset_selection`, for the paths that change
    /// one tab only: a PR load landing behind the Repos tab must not move
    /// the cursor the user is working with there.
    fn reset_pr_selection(&mut self) {
        let prs = self.pr_rows().len();
        self.table_state
            .select(if prs == 0 { None } else { Some(0) });
    }
    fn reset_run_selection(&mut self) {
        let runs = self.visible_runs().len();
        self.run_table_state
            .select(if runs == 0 { None } else { Some(0) });
    }
    fn reset_repo_selection(&mut self) {
        let repos = self.visible_repos().len();
        self.repo_table_state
            .select(if repos == 0 { None } else { Some(0) });
    }
    fn reset_issue_selection(&mut self) {
        let issues = self.visible_issues().len();
        self.issue_table_state
            .select(if issues == 0 { None } else { Some(0) });
    }
    fn reset_release_selection(&mut self) {
        let rows = self.visible_releases().len();
        self.release_table_state
            .select(if rows == 0 { None } else { Some(0) });
    }

    // --- input mode (author / search) ---

    pub fn is_input_mode(&self) -> bool {
        self.input_kind.is_some()
    }

    /// Is any prompt open: text, yes/no, or the label picker? Holds the
    /// auto-refresh.
    pub fn is_prompt_open(&self) -> bool {
        self.input_kind.is_some() || self.confirm.is_some() || self.label_picker.is_some()
    }

    /// Opens the prompt, pre-filled with the filter's current value.
    pub fn start_input(&mut self, kind: InputKind) {
        let issues = self.active_tab == Tab::Issues;
        self.input_buffer = match kind {
            InputKind::Author if issues => self.issue_tab.filters.author.to_input(),
            InputKind::Author => self.filters.author.to_input(),
            InputKind::Search => self.search.clone(),
        };
        self.input_kind = Some(kind);
    }

    pub fn input_push(&mut self, c: char) {
        self.input_buffer.push(c);
        self.sync_search();
    }
    pub fn input_backspace(&mut self) {
        self.input_buffer.pop();
        self.sync_search();
    }
    pub fn input_cancel(&mut self) {
        // Esc on the search prompt clears the search itself (k9s semantics): a
        // live filter that survived "cancel" would be a trap.
        if self.input_kind == Some(InputKind::Search) {
            self.search.clear();
            self.input_kind = None;
            self.input_buffer.clear();
            self.reset_selection();
            return;
        }
        self.input_kind = None;
        self.input_buffer.clear();
    }

    /// Commits the input: applies it to the matching filter, then reloads.
    pub fn input_commit(&mut self) {
        let issues = self.active_tab == Tab::Issues;
        match self.input_kind {
            // The search is applied keystroke by keystroke: enter only hands
            // the keyboard back to the list — no save, no refetch.
            Some(InputKind::Search) => {
                self.input_kind = None;
                self.input_buffer.clear();
                return;
            }
            // The prompt opened from the Issues panel edits the issue filters.
            Some(InputKind::Author) if issues => {
                self.issue_tab.filters.set_author(&self.input_buffer)
            }
            Some(InputKind::Author) => self.filters.set_author(&self.input_buffer),
            None => return,
        }
        self.input_cancel();
        if issues {
            self.apply_issue_filter_change();
        } else {
            self.apply_filter_change(FilterField::Author);
        }
    }

    // --- help ---

    pub fn toggle_help(&mut self) {
        self.show_help = !self.show_help;
    }

    // --- navigation ---

    /// Moves the selection of the ACTIVE tab's list to the row `target`
    /// picks from the current one (`None` while nothing is selected), kept
    /// on the list: past the last row means the last row.
    fn move_selection(&mut self, target: impl FnOnce(Option<usize>) -> usize) {
        // Two steps on purpose: `visible_runs()` borrows the whole `self`, so we
        // must be done with it BEFORE taking `&mut self.run_table_state`.
        let len = self.active_len();
        if len == 0 {
            return;
        }
        let state = self.active_table_state();
        let i = target(state.selected()).min(len - 1);
        state.select(Some(i));
        // The infinite scroll: reaching the end of a repo that has more
        // loads its next page.
        if self.active_tab == Tab::Prs
            && let Some(repo) = self.selected_more()
            && self.pr_pages.loading.as_deref() != Some(repo.as_str())
        {
            self.load_more(&repo);
        }
    }

    /// Moves the selection down, in the ACTIVE tab's list.
    pub fn next(&mut self) {
        self.move_selection(|i| i.map_or(0, |i| i + 1));
    }

    /// Moves the selection up, in the ACTIVE tab's list.
    pub fn previous(&mut self) {
        self.move_selection(|i| i.map_or(0, |i| i.saturating_sub(1)));
    }

    /// Moves the selection down by a screenful (`PgDn`).
    pub fn page_down(&mut self) {
        let page = self.page_rows;
        self.move_selection(|i| i.map_or(0, |i| i + page));
    }

    /// Moves the selection up by a screenful (`PgUp`).
    pub fn page_up(&mut self) {
        let page = self.page_rows;
        self.move_selection(|i| i.map_or(0, |i| i.saturating_sub(page)));
    }

    /// Selects the first row (`Home`).
    pub fn first(&mut self) {
        self.move_selection(|_| 0);
    }

    /// Selects the last row (`End`): `move_selection` brings any index past
    /// the end back onto the list.
    pub fn last(&mut self) {
        self.move_selection(|_| usize::MAX);
    }

    /// Number of rows displayed in the active tab.
    fn active_len(&self) -> usize {
        match self.active_tab {
            Tab::Prs => self.pr_rows().len(),
            Tab::Runs => self.visible_runs().len(),
            Tab::Repos => self.repo_rows(),
            Tab::Issues => self.visible_issues().len(),
            Tab::Releases => self.visible_releases().len(),
        }
    }

    /// Rows of the Repos table: the visible repos, plus the clone button
    /// while it shows.
    fn repo_rows(&self) -> usize {
        self.visible_repos().len() + usize::from(self.repo_tab.show_button())
    }

    /// Keeps the Repos selection on a row that exists: the button can vanish
    /// under the cursor (batch started, last tick removed).
    fn clamp_repo_selection(&mut self) {
        let rows = self.repo_rows();
        if let Some(i) = self.repo_table_state.selected()
            && i >= rows
        {
            self.repo_table_state.select(rows.checked_sub(1));
        }
    }

    /// The active tab's selection state (ratatui keeps the selected row there).
    fn active_table_state(&mut self) -> &mut TableState {
        match self.active_tab {
            Tab::Prs => &mut self.table_state,
            Tab::Runs => &mut self.run_table_state,
            Tab::Repos => &mut self.repo_table_state,
            Tab::Issues => &mut self.issue_table_state,
            Tab::Releases => &mut self.release_table_state,
        }
    }

    /// The URL of the selected item in the active tab (PR, run, issue,
    /// repo or release).
    pub fn selected_url(&self) -> Option<String> {
        match self.active_tab {
            Tab::Prs => self.selected_pr().map(|pr| pr.url.clone()),
            Tab::Runs => self
                .run_table_state
                .selected()
                .and_then(|i| self.visible_runs().get(i).map(|r| r.url.clone())),
            Tab::Repos => self
                .repo_table_state
                .selected()
                .and_then(|i| self.visible_repos().get(i).map(|r| r.url.clone())),
            Tab::Issues => self
                .issue_table_state
                .selected()
                .and_then(|i| self.visible_issues().get(i).map(|issue| issue.url.clone())),
            Tab::Releases => self
                .release_table_state
                .selected()
                .and_then(|i| self.visible_releases().get(i).and_then(|row| row.url())),
        }
    }

    /// What `enter` does on the list: one level deeper. The clone button
    /// clones; a PR, an issue, a run or a release opens in gh-ui's detail
    /// view; a row gh-ui has nothing deeper for (a repo, a `no release`
    /// row) opens on GitHub. `o` opens GitHub from anywhere.
    pub fn enter_action(&self) -> EnterAction {
        if self.on_clone_button() {
            EnterAction::Clone
        } else if self.active_tab == Tab::Prs && self.selected_more().is_some() {
            EnterAction::More
        } else if self.selected_detail().is_some() {
            EnterAction::Detail
        } else {
            EnterAction::Browser
        }
    }

    // --- the detail view ---

    /// `enter` on a row with a detail view: opens it and starts its load.
    /// Elsewhere (Repos, an empty list) it does nothing.
    pub fn open_detail(&mut self) {
        let Some((key, title)) = self.selected_detail() else {
            return;
        };
        self.detail = Some(DetailView::new(key.clone(), title));
        fetch::spawn_detail(self.root.clone(), key, self.tx.clone());
    }

    /// `enter` on a `More` row: loads the repo's next page, which the
    /// cursor landing there already does; enter is the retry after a failure.
    pub fn load_selected_more(&mut self) {
        if let Some(repo) = self.selected_more() {
            self.load_more(&repo);
        }
    }

    /// Which detail the selected row opens, and the title to show while it
    /// loads. Owned copies: the `visible_*` lists borrow the whole `self`.
    fn selected_detail(&self) -> Option<(DetailKey, String)> {
        match self.active_tab {
            Tab::Prs => {
                let pr = self.selected_pr()?;
                let key = DetailKey::Pr {
                    repo: pr.repo.clone(),
                    number: pr.number,
                };
                Some((key, pr.title.clone()))
            }
            Tab::Issues => {
                let issue = *self
                    .visible_issues()
                    .get(self.issue_table_state.selected()?)?;
                let key = DetailKey::Issue {
                    repo: issue.repo.clone(),
                    number: issue.number,
                };
                Some((key, issue.title.clone()))
            }
            Tab::Runs => {
                let run = *self.visible_runs().get(self.run_table_state.selected()?)?;
                // Without its id, `gh run view` has nothing to go on.
                (run.database_id != 0).then(|| {
                    let key = DetailKey::Run {
                        repo: run.repo.clone(),
                        id: run.database_id,
                        number: run.number,
                    };
                    (key, run.display_title.clone())
                })
            }
            Tab::Releases => {
                let row = *self
                    .visible_releases()
                    .get(self.release_table_state.selected()?)?;
                // A `no release` row has nothing to show but GitHub's page.
                let release = row.release.as_ref()?;
                let key = DetailKey::Release {
                    repo: row.repo.clone(),
                    tag: release.tag_name.clone(),
                };
                let title = if release.name.is_empty() {
                    &release.tag_name
                } else {
                    &release.name
                };
                Some((key, title.clone()))
            }
            Tab::Repos => None,
        }
    }

    /// `esc`: back to the list, the cursor on the row that was open.
    pub fn close_detail(&mut self) {
        if let Some(view) = self.detail.take() {
            self.select_row(&view.key);
        }
    }

    /// Puts the cursor of `key`'s tab on its row, if it is still visible. A
    /// reload moved it to row 0 meanwhile; a row that left the list leaves
    /// it there.
    fn select_row(&mut self, key: &DetailKey) {
        match key {
            DetailKey::Pr { repo, number } => self.select_pr(repo, *number),
            DetailKey::Issue { repo, number } => {
                let found = self
                    .visible_issues()
                    .iter()
                    .position(|issue| &issue.repo == repo && issue.number == *number);
                if let Some(i) = found {
                    self.issue_table_state.select(Some(i));
                }
            }
            DetailKey::Run { repo, id, .. } => {
                let found = self
                    .visible_runs()
                    .iter()
                    .position(|run| &run.repo == repo && run.database_id == *id);
                if let Some(i) = found {
                    self.run_table_state.select(Some(i));
                }
            }
            // One row per folder on the Releases tab.
            DetailKey::Release { repo, .. } => {
                let found = self
                    .visible_releases()
                    .iter()
                    .position(|row| &row.repo == repo);
                if let Some(i) = found {
                    self.release_table_state.select(Some(i));
                }
            }
        }
    }

    /// Stores a detail answer, unless it is for a PR the view no longer
    /// shows (or the view was closed meanwhile).
    fn apply_detail(&mut self, result: DetailResult) {
        if let Some(view) = &mut self.detail
            && view.key == result.key
        {
            view.apply(result.detail);
        }
    }

    /// What `enter` opens from the detail view: the page of the section on
    /// screen, nothing until the first answer.
    pub fn detail_url(&self) -> Option<String> {
        self.detail.as_ref()?.url()
    }

    /// `r` in the detail view, and every auto-refresh while it is open:
    /// loads the PR again. The text stays on screen until the answer lands.
    /// A no-op while a load is already on its way: its answer will do.
    pub fn reload_detail(&mut self) {
        let Some(view) = self.detail.as_mut() else {
            return;
        };
        if view.loading {
            return;
        }
        view.loading = true;
        fetch::spawn_detail(self.root.clone(), view.key.clone(), self.tx.clone());
    }

    // --- tabs ---

    pub fn set_tab(&mut self, tab: Tab) {
        // Put the leaving tab's line away and bring the new tab's back.
        if tab != self.active_tab {
            let leaving = std::mem::take(&mut self.status);
            *self.lines.slot(self.active_tab) = leaving;
            self.status = std::mem::take(self.lines.slot(tab));
            // Another tab, another panel: the row the cursor was on means
            // nothing there (and may not exist), so it starts at the top.
            self.filter_cursor = 0;
        }
        self.active_tab = tab;
        // The tabs hold different column counts: back to the top.
        self.column_cursor = 0;
        // A stale grab from the previous tab would move the new tab's
        // columns as soon as the user presses ↑/↓ again.
        self.column_grabbed = false;
        // First visit to a tab -> load what it shows.
        match tab {
            Tab::Prs if !self.prs_loaded => self.refresh(),
            Tab::Runs if !self.runs_loaded => self.refresh(),
            Tab::Repos if !self.repo_tab.loaded && !self.repos_loading => self.refresh(),
            Tab::Issues if !self.issue_tab.loaded && !self.issue_tab.loading => self.refresh(),
            Tab::Releases if !self.release_tab.loaded && !self.release_tab.loading => {
                self.refresh()
            }
            _ => {}
        }
    }

    pub fn next_tab(&mut self) {
        self.set_tab(self.active_tab.next());
    }

    // --- repos: ticks, clone, quit ---

    /// `space` on the Repos tab: ticks or unticks the repo under the cursor.
    /// A row that cannot be ticked says why in the status line.
    pub fn toggle_tick(&mut self) {
        if self.active_tab != Tab::Repos {
            return;
        }
        let Some(name) = self.repo_table_state.selected().and_then(|i| {
            self.visible_repos()
                .get(i)
                .map(|r| r.name_with_owner.clone())
        }) else {
            return;
        };
        if let Err(why) = self.repo_tab.toggle_tick(&name) {
            self.set_line(Tab::Repos, why);
        }
        self.clamp_repo_selection();
    }

    /// Is the cursor on the clone button (the row below the list)?
    pub fn on_clone_button(&self) -> bool {
        self.active_tab == Tab::Repos
            && self.repo_tab.show_button()
            && self.repo_table_state.selected() == Some(self.visible_repos().len())
    }

    /// `enter` on the clone button: asks before touching the disk.
    pub fn ask_clone(&mut self) {
        if !self.on_clone_button() {
            return;
        }
        let root = std::fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let into = tilde(&root, dirs::home_dir().as_deref());
        self.confirm = Some(Confirm::Clone {
            count: self.repo_tab.ticked.len(),
            into,
        });
    }

    /// `y` on a prompt.
    pub fn confirm_yes(&mut self) {
        match self.confirm.take() {
            Some(Confirm::Clone { .. }) => self.start_clones(),
            Some(Confirm::Upgrade { version }) => self.update = Update::Scheduled(version),
            Some(Confirm::Quit) => self.should_quit = true,
            None => {}
        }
    }

    /// `n` or `esc` on a prompt: nothing changes.
    pub fn confirm_no(&mut self) {
        self.confirm = None;
    }

    fn start_clones(&mut self) {
        let batch = self.repo_tab.start_batch();
        self.clamp_repo_selection();
        if batch.is_empty() {
            return;
        }
        self.set_line(Tab::Repos, format!("Cloning {} repo(s)…", batch.len()));
        fetch::spawn_clones(self.root.clone(), batch, self.tx.clone());
    }

    /// `U`: offers to install the release the header announces. Does
    /// nothing unless one is announced.
    pub fn ask_upgrade(&mut self) {
        if let Update::Available(version) = &self.update {
            self.confirm = Some(Confirm::Upgrade {
                version: version.clone(),
            });
        }
    }

    /// The version to install once gh-ui quits, if `U` scheduled one.
    pub fn upgrade_on_quit(&self) -> Option<&str> {
        match &self.update {
            Update::Scheduled(version) => Some(version),
            _ => None,
        }
    }

    /// `q`: quits, unless a clone batch runs — quitting then leaves a
    /// half-cloned folder behind, so it asks first.
    pub fn request_quit(&mut self) {
        if self.repo_tab.cloning {
            self.confirm = Some(Confirm::Quit);
        } else {
            self.should_quit = true;
        }
    }

    // --- runs view ---

    /// The runs the Actions tab holds before the search: the fetched runs,
    /// narrowed by the "only my PRs' branches" toggle.
    pub fn branch_runs(&self) -> Vec<&Run> {
        let branches: HashSet<&str> = self.prs.iter().map(|p| p.head_ref_name.as_str()).collect();
        runfilters::keep(&self.runs, &branches, &self.run_filters, RUN_DISPLAY_LIMIT)
    }

    /// What the Actions table shows: `branch_runs`, narrowed by the search.
    /// The two filters compose — branch first, then text.
    pub fn visible_runs(&self) -> Vec<&Run> {
        search::keep_runs(self.branch_runs(), &self.search)
    }

    /// The `m` shortcut, "mine" on either tab, which is why it lives here as
    /// well as in the panel. On Actions: the runs of my PRs' branches (no
    /// re-fetch, local filtering). On PRs: the `me` mode, which does go
    /// through `gh` again, exactly like changing it from the panel. On
    /// Issues: the issues assigned to me.
    pub fn toggle_mine(&mut self) {
        match self.active_tab {
            Tab::Runs => {
                self.run_filters.toggle_only_pr_runs();
                // The selection may fall outside the view -> put it back at the start.
                self.reset_selection();
            }
            Tab::Prs => {
                self.filters.toggle_mine();
                self.apply_filter_change(FilterField::Author);
            }
            // Nothing is "mine" in a list of repos to clone, nor in the
            // folder's releases.
            Tab::Repos | Tab::Releases => {}
            // My issues: `assignee:@me`, through `gh` again like the panel.
            Tab::Issues => {
                self.issue_tab.filters.toggle_mine();
                self.apply_issue_filter_change();
            }
        }
    }
}

/// `path` with the home folder written `~`: the absolute form of a folder
/// under `$HOME` is long enough to push the prompt's `(y/n)` off screen.
fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The " — N failed" tail of a status line, empty when nothing failed.
fn errors_suffix(errors: usize) -> String {
    if errors > 0 {
        format!(" — {errors} failed")
    } else {
        String::new()
    }
}

/// Gives each PR of `fresh` the checks it showed in `shown`, until its own
/// arrive: a reload would otherwise blank the whole `State` column for the
/// seconds its checks take. Only a PR that has not changed since: after a
/// push, its old `✓` would be a confident lie. Anything else stays `None`.
fn carry_checks(shown: &[Pr], fresh: &mut [Pr]) {
    let known: HashMap<(&str, u64), (&str, ChecksState)> = shown
        .iter()
        .filter_map(|pr| {
            let key = (pr.repo.as_str(), pr.number);
            Some((key, (pr.updated_at.as_str(), pr.checks?)))
        })
        .collect();
    for pr in fresh {
        pr.checks = match known.get(&(pr.repo.as_str(), pr.number)) {
            Some(&(updated_at, state)) if updated_at == pr.updated_at => Some(state),
            _ => None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detail::{Detail, DetailKey, Section};
    use crate::fetch::DetailResult;
    use crate::filters::{AuthorFilter, ReviewFilter};
    use crate::issues::{AssigneeFilter, sample_issue};
    use crate::labels::LabelLoad;
    use crate::model::sample_pr;
    use crate::releases::{RepoRelease, sample_row};
    use crate::repos::{CloneEvent, LocalRepo, RepoFilters, sample_repo};

    #[test]
    fn the_header_stays_empty_until_the_login_answers() {
        // The whole point of the third state: no `@?` flash at startup.
        assert_eq!(Login::Loading.label(), None);
        assert_eq!(
            Login::Known("vincent".to_string()).label(),
            Some("@vincent".to_string())
        );
        assert_eq!(Login::Unknown.label(), Some("@?".to_string()));
    }

    #[test]
    fn fields_are_scoped_to_the_active_tab() {
        let prs = fields_for(Tab::Prs);
        let runs = fields_for(Tab::Runs);

        // Repo is the shared filter: first in both, under the "Common" section.
        assert_eq!(prs[0], FilterField::Repo);
        assert_eq!(runs[0], FilterField::Repo);

        // The Actions tab exposes Repo + its own four view filters.
        assert_eq!(
            runs,
            [
                FilterField::Repo,
                FilterField::OnlyPrRuns,
                FilterField::RunStatus,
                FilterField::RunEvent,
                FilterField::RunWorkflow,
            ]
        );

        // The PR-only filters never show up on the Actions tab.
        assert!(prs.contains(&FilterField::Author));
        assert!(!prs.contains(&FilterField::OnlyPrRuns));
    }

    #[test]
    fn section_groups_the_fields() {
        assert_eq!(section_of(Tab::Prs, FilterField::Repo), "Common");
        assert_eq!(section_of(Tab::Prs, FilterField::Author), "PRs");
        assert_eq!(section_of(Tab::Runs, FilterField::OnlyPrRuns), "Actions");
        assert_eq!(section_of(Tab::Runs, FilterField::RunStatus), "Actions");
        assert_eq!(section_of(Tab::Runs, FilterField::RunWorkflow), "Actions");
    }

    /// The panels hold different rows: the one the cursor was on means
    /// nothing on another tab, so it starts over at the top. That also keeps
    /// it inside the new panel, which may be shorter.
    #[test]
    fn switching_tab_puts_the_filter_cursor_on_the_first_row() {
        let mut app = App::new(PathBuf::from("."));
        app.prs_loaded = true;
        app.filter_cursor = fields_for(Tab::Prs).len() - 1;

        app.set_tab(Tab::Prs); // `1` on the PRs tab: no switch
        assert_eq!(app.filter_cursor, fields_for(Tab::Prs).len() - 1);

        app.set_tab(Tab::Runs);
        assert_eq!(app.filter_cursor, 0);
    }

    #[test]
    fn repo_is_the_only_common_filter() {
        assert!(is_common(FilterField::Repo));
        assert!(!is_common(FilterField::Author));
        assert!(!is_common(FilterField::OnlyPrRuns));
        assert!(!is_common(FilterField::RunStatus));
    }

    #[test]
    fn merging_two_jobs_covers_both_flows() {
        assert_eq!(Job::Prs.merge(Job::Prs), Job::Prs);
        assert_eq!(Job::Runs.merge(Job::Runs), Job::Runs);
        // Asking for one then the other means "reload everything".
        assert_eq!(Job::Prs.merge(Job::Runs), Job::Both);
        assert_eq!(Job::Both.merge(Job::Prs), Job::Both);
    }

    #[test]
    fn a_common_filter_reloads_both_flows() {
        let mut app = App::new(PathBuf::from("."));
        app.runs_loaded = true;

        // A PR-only filter never touches the runs.
        assert_eq!(app.job_after_change(FilterField::Author), Job::Prs);
        // The shared filter narrows BOTH flows: reload both, or the tab we are
        // not looking at keeps data from the previous scope.
        assert_eq!(app.job_after_change(FilterField::Repo), Job::Both);

        // Same from the Actions tab: `visible_runs` cross-references `prs`, so
        // stale PRs would show the wrong branches there too.
        app.active_tab = Tab::Runs;
        assert_eq!(app.job_after_change(FilterField::Repo), Job::Both);
    }

    #[test]
    fn a_common_filter_stays_lazy_until_the_runs_are_loaded() {
        let mut app = App::new(PathBuf::from("."));
        // Never visited the Actions tab: there is nothing to keep in sync yet,
        // the first visit will load the runs with the current filters.
        app.runs_loaded = false;
        assert_eq!(app.job_after_change(FilterField::Repo), Job::Prs);
    }

    #[test]
    fn m_on_the_prs_tab_toggles_my_prs_and_reloads_them() {
        let mut app = App::new(PathBuf::from("."));
        // A load "in flight" makes `refresh_job` queue the job instead of
        // spawning `gh`: we can see what would be reloaded without running it.
        app.loading = true;

        app.toggle_mine();

        assert_eq!(app.filters.author, AuthorFilter::me());
        assert_eq!(app.pending_job, Some(Job::Prs));
    }

    #[test]
    fn m_on_the_actions_tab_toggles_the_run_filter() {
        let mut app = App::new(PathBuf::from("."));
        app.active_tab = Tab::Runs;
        let prs_filters = app.filters.clone();
        let before = app.run_filters.only_pr_runs;

        app.toggle_mine();

        assert_eq!(app.run_filters.only_pr_runs, !before);
        assert_eq!(app.filters, prs_filters, "the PR filters must not move");
    }

    #[test]
    fn m_on_the_issues_tab_toggles_my_issues_and_reloads_them() {
        let mut app = issues_app();
        app.toggle_mine();
        assert_eq!(app.issue_tab.filters.assignee, AssigneeFilter::Me);
        assert!(app.issue_tab.pending);
        assert_eq!(app.filters.author, AuthorFilter::Any, "the PR filters stay");

        app.toggle_mine();
        assert_eq!(app.issue_tab.filters.assignee, AssigneeFilter::Any);
    }

    #[test]
    fn tab_cycle() {
        assert_eq!(Tab::Prs.next(), Tab::Runs);
        assert_eq!(Tab::Runs.next(), Tab::Issues);
        assert_eq!(Tab::Issues.next(), Tab::Repos);
        assert_eq!(Tab::Repos.next(), Tab::Releases);
        assert_eq!(Tab::Releases.next(), Tab::Prs);
    }

    #[test]
    fn there_is_no_countdown_without_a_pace() {
        let mut app = App::new(PathBuf::from("."));
        app.auto_refresh = AutoRefresh::Off;
        assert_eq!(app.time_to_refresh(), None);
    }

    #[test]
    fn the_countdown_starts_at_a_full_interval() {
        let mut app = App::new(PathBuf::from("."));
        app.auto_refresh = AutoRefresh::M1;
        app.last_refresh = Instant::now();

        let left = app.time_to_refresh().expect("a pace is set");
        assert!(
            left > Duration::from_secs(59) && left <= Duration::from_secs(60),
            "expected about a minute left, got {left:?}"
        );
    }

    /// An empty temp folder of this test's own. Unique per run (the PID) and
    /// cleared first: a fixed name is shared by two `cargo test` running at
    /// once, and by the leftovers of a failed one.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gh-ui-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The tick itself, not `refresh`: once the interval is over, the PRs
    /// reload, and so do the issues once they have been loaded.
    #[test]
    fn an_overdue_tick_reloads_the_prs_and_the_loaded_issues() {
        let root = scratch_dir("overdue-tick"); // no repo: nothing reaches `gh`
        let mut app = App::new(root.clone());
        app.issue_tab.loaded = true;
        app.issue_tab.loading = true; // queue the issues reload
        app.auto_refresh = AutoRefresh::M1;
        app.last_refresh = Instant::now() - Duration::from_secs(90);

        app.on_tick();

        assert!(app.loading, "the PRs reload");
        assert!(app.issue_tab.pending, "the issues reload too");
        assert!(app.time_to_refresh().unwrap() > Duration::from_secs(59));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn coming_back_from_repos_gives_the_prs_their_own_line() {
        let mut app = App::new(PathBuf::from("."));
        app.prs_loaded = true; // no reload on the way back
        app.status = "14 PR(s) — 4 repo(s)".to_string();

        app.set_tab(Tab::Repos);
        assert_ne!(app.status, "14 PR(s) — 4 repo(s)");
        app.set_tab(Tab::Prs);

        assert_eq!(app.status, "14 PR(s) — 4 repo(s)");
    }

    /// The auto-refresh reloads the issues too: `r` there is a reload, so
    /// the next one is a full interval away, as after `r` on the PRs.
    #[test]
    fn r_on_the_issues_tab_restarts_the_countdown() {
        let mut app = App::new(PathBuf::from("."));
        app.active_tab = Tab::Issues;
        app.issue_tab.loading = true; // queue the reload instead of running `gh`
        app.auto_refresh = AutoRefresh::M1;
        app.last_refresh = Instant::now() - Duration::from_secs(50);

        app.refresh();

        assert!(app.issue_tab.pending);
        assert!(app.time_to_refresh().unwrap() > Duration::from_secs(59));
    }

    /// A reload held back (input mode) or still in flight leaves the interval
    /// behind: the countdown must sit at zero, not wrap around.
    #[test]
    fn an_overdue_countdown_saturates_at_zero() {
        let mut app = App::new(PathBuf::from("."));
        app.auto_refresh = AutoRefresh::M1;
        app.last_refresh = Instant::now() - Duration::from_secs(90);

        assert_eq!(app.time_to_refresh(), Some(Duration::ZERO));
    }

    /// The plumbing, on a real folder: a selection saved somewhere else must
    /// not survive the start of a load. The folder holds `web` and nothing
    /// named `ghost`, so the filter has to go — and say so.
    #[test]
    fn reconciling_drops_a_repo_the_folder_does_not_hold() {
        let root = scratch_dir("reconcile-drops");
        std::fs::create_dir_all(root.join("web").join(".git")).unwrap();

        let mut app = App::new(root.clone());
        app.filters.repo = Some("ghost".to_string());

        app.reconcile_with_the_folder();

        assert_eq!(app.repos, vec!["web".to_string()]);
        assert_eq!(
            app.filters.repo, None,
            "the stale selection must be dropped"
        );
        assert!(
            app.notice.as_deref().is_some_and(|n| n.contains("ghost")),
            "the status line must name the filter it dropped, got {:?}",
            app.notice
        );

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn reconciling_keeps_a_repo_the_folder_holds() {
        let root = scratch_dir("reconcile-keeps");
        std::fs::create_dir_all(root.join("web").join(".git")).unwrap();

        let mut app = App::new(root.clone());
        app.filters.repo = Some("web".to_string());

        app.reconcile_with_the_folder();

        assert_eq!(app.filters.repo, Some("web".to_string()));
        assert_eq!(app.notice, None, "nothing was dropped, nothing to report");

        std::fs::remove_dir_all(&root).ok();
    }

    /// Ends the filter arrows' wait as if `FILTER_SETTLE` had passed, then
    /// ticks once so the held reload goes. `now` already counts as passed;
    /// subtracting from it could fall before the clock's origin and panic.
    fn settle(app: &mut App) {
        let now = Instant::now();
        if let Some((_, at)) = &mut app.filter_reload {
            *at = now;
        }
        if let Some(at) = &mut app.issue_filter_reload {
            *at = now;
        }
        app.on_tick();
    }

    #[test]
    fn the_filter_arrows_reload_once_the_user_stops_pressing_them() {
        let mut app = app_on(FilterField::Repo);
        app.repos = vec!["api".to_string(), "cli".to_string(), "web".to_string()];

        app.filter_change(true);
        app.filter_change(true);
        app.filter_change(true);
        app.on_tick();
        assert_eq!(
            app.filters.repo.as_deref(),
            Some("web"),
            "the filter moves at once"
        );
        assert_eq!(
            app.pending_job, None,
            "nothing reloads while the arrows move"
        );

        settle(&mut app);
        assert_eq!(
            app.pending_job,
            Some(Job::Prs),
            "one reload, for the last repo"
        );
        assert_eq!(app.filter_reload, None);
    }

    fn checks(repo: &str, seq: u64, checks: Vec<(u64, ChecksState)>) -> Loaded {
        Loaded::Checks(ChecksResult {
            repo: repo.to_string(),
            seq,
            checks: Ok(checks),
        })
    }

    #[test]
    fn failed_checks_say_so_on_the_status_line() {
        let mut app = App::new(PathBuf::from("."));
        app.prs = vec![sample_pr("api", 1)];
        app.rows_seq.insert("api".to_string(), 1);
        app.status = "1 PR(s) — 1 repo(s)".to_string();

        app.tx
            .send(Loaded::Checks(ChecksResult {
                repo: "api".to_string(),
                seq: 1,
                checks: Err("HTTP 502\nretry later".to_string()),
            }))
            .unwrap();
        app.on_tick();

        assert_eq!(
            app.status,
            "1 PR(s) — 1 repo(s) · api: checks failed: HTTP 502"
        );
        assert_eq!(
            app.prs[0].checks,
            Some(ChecksState::Unknown),
            "`…` would promise checks that are not coming"
        );
    }

    #[test]
    fn a_replaced_load_s_failed_checks_stay_quiet() {
        let mut app = App::new(PathBuf::from("."));
        app.rows_seq.insert("api".to_string(), 2);
        app.status = "1 PR(s) — 1 repo(s)".to_string();

        app.tx
            .send(Loaded::Checks(ChecksResult {
                repo: "api".to_string(),
                seq: 1,
                checks: Err("HTTP 502".to_string()),
            }))
            .unwrap();
        app.on_tick();

        assert_eq!(app.status, "1 PR(s) — 1 repo(s)");
    }

    /// A page dropped because the filters changed never put its rows on
    /// screen: its checks describe nothing shown.
    #[test]
    fn a_discarded_page_s_checks_are_dropped() {
        let mut app = App::new(PathBuf::from("."));
        let mut pr = sample_pr("api", 1);
        pr.checks = Some(ChecksState::Failing);
        app.prs = vec![pr];
        app.rows_seq.insert("api".to_string(), 2);

        app.tx
            .send(checks("api", 3, vec![(1, ChecksState::Passing)]))
            .unwrap();
        app.on_tick();

        assert_eq!(app.prs[0].checks, Some(ChecksState::Failing));
    }

    /// Carried checks only last until the load's own: a PR its answer
    /// leaves out must not keep an old ● that may be long over.
    #[test]
    fn carried_checks_give_way_to_unknown_when_the_answer_leaves_the_pr_out() {
        let mut app = App::new(PathBuf::from("."));
        let mut pr = sample_pr("api", 1);
        pr.checks = Some(ChecksState::Running);
        app.prs = vec![pr];
        app.rows_seq.insert("api".to_string(), 1);

        app.tx.send(checks("api", 1, Vec::new())).unwrap();
        app.on_tick();

        assert_eq!(app.prs[0].checks, Some(ChecksState::Unknown));
    }

    /// The spinner and the auto-refresh wait until every load's checks are
    /// in: a page's (2) ending first must not hide those of the load still
    /// running (1).
    #[test]
    fn the_checks_keep_the_app_busy_until_every_load_is_done() {
        let mut app = App::new(PathBuf::from("."));
        app.checks_running = HashSet::from([1, 2]);

        app.tx.send(Loaded::ChecksDone(2)).unwrap();
        app.on_tick();
        assert!(app.is_busy(), "load 1 still runs");

        app.tx.send(Loaded::ChecksDone(1)).unwrap();
        app.on_tick();
        assert!(!app.is_busy());
    }

    #[test]
    fn a_pr_pushed_to_since_does_not_keep_its_old_checks() {
        let mut shown = sample_pr("api", 1);
        shown.checks = Some(ChecksState::Passing);
        let mut pushed = sample_pr("api", 1);
        pushed.updated_at = "2026-10-05T09:00:00Z".to_string();
        let mut fresh = vec![pushed];

        carry_checks(&[shown], &mut fresh);

        assert_eq!(fresh[0].checks, None);
    }

    #[test]
    fn checks_fill_in_their_repo_s_prs_only() {
        let mut app = App::new(PathBuf::from("."));
        app.prs = vec![
            sample_pr("api", 1),
            sample_pr("api", 2),
            sample_pr("web", 1),
        ];
        app.rows_seq.insert("api".to_string(), 1);
        app.rows_seq.insert("web".to_string(), 1);

        app.tx
            .send(checks("api", 1, vec![(1, ChecksState::Failing)]))
            .unwrap();
        app.on_tick();

        assert_eq!(app.prs[0].checks, Some(ChecksState::Failing));
        assert_eq!(
            app.prs[1].checks,
            Some(ChecksState::Unknown),
            "left out of the answer: `…` must not stay"
        );
        assert_eq!(app.prs[2].checks, None, "another repo's PR #1");
    }

    /// The checks of an older load can land after the rows of a newer one
    /// (or its checks): they describe rows since replaced, and are dropped.
    #[test]
    fn late_checks_of_an_older_load_are_dropped() {
        let mut app = App::new(PathBuf::from("."));
        app.prs = vec![sample_pr("api", 1)];
        app.rows_seq.insert("api".to_string(), 2);

        app.tx
            .send(checks("api", 2, vec![(1, ChecksState::Passing)]))
            .unwrap();
        app.tx
            .send(checks("api", 1, vec![(1, ChecksState::Running)]))
            .unwrap();
        app.on_tick();

        assert_eq!(app.prs[0].checks, Some(ChecksState::Passing));
    }

    /// A reload keeps what each PR showed until its own checks arrive,
    /// instead of blanking the whole column for seconds.
    #[test]
    fn a_reload_keeps_the_checks_shown_until_new_ones_arrive() {
        let mut app = App::new(PathBuf::from("."));
        let mut shown = sample_pr("api", 1);
        shown.checks = Some(ChecksState::Failing);
        app.prs = vec![shown];

        app.tx
            .send(Loaded::Prs(FetchResult {
                prs: vec![sample_pr("api", 1), sample_pr("api", 2)],
                all_repos: vec!["api".to_string()],
                scanned: 1,
                errors: 0,
                full: Vec::new(),
            }))
            .unwrap();
        app.on_tick();

        assert_eq!(app.prs[0].checks, Some(ChecksState::Failing));
        assert_eq!(app.prs[1].checks, None, "new to the list: nothing to keep");
        assert_eq!(
            app.rows_seq.get("api"),
            Some(&app.checks_seq),
            "the rows are this load's: older checks no longer apply"
        );
    }

    #[test]
    fn a_reload_started_meanwhile_takes_in_the_held_one() {
        let mut app = app_on(FilterField::Since);
        app.filter_change(true);

        // `m` reloads at once, with the Since the arrow just set.
        app.toggle_mine();

        assert_eq!(app.pending_job, Some(Job::Prs));
        assert_eq!(app.filter_reload, None, "no second load once the wait ends");
    }

    #[test]
    fn enter_on_a_cycling_field_reloads_at_once() {
        let mut app = app_on(FilterField::Review);
        app.filter_activate();
        assert_eq!(app.pending_job, Some(Job::Prs));
        assert_eq!(app.filter_reload, None);
    }

    #[test]
    fn a_held_reload_waits_for_an_open_prompt() {
        let mut app = app_on(FilterField::Review);
        app.filter_change(true);
        app.start_input(InputKind::Author);

        settle(&mut app);

        assert_eq!(app.pending_job, None, "no reload under the user's typing");
        assert!(app.filter_reload.is_some());
    }

    #[test]
    fn the_spinner_turns_while_the_arrows_hold_a_reload() {
        let mut app = app_on(FilterField::Review);
        app.loading = false;
        app.filter_change(true);
        assert!(app.is_busy());
    }

    #[test]
    fn a_page_waits_while_the_arrows_hold_a_reload() {
        let mut app = app_on(FilterField::Review);
        app.loading = false;
        app.filter_change(true);

        app.load_more("api");

        assert!(
            !app.loading,
            "no page under filters the list was not loaded with"
        );
        assert_eq!(app.pr_pages.pending.as_deref(), Some("api"));
    }

    #[test]
    fn the_issue_filter_arrows_wait_too() {
        let mut app = issues_app();
        app.repos = vec!["api".to_string(), "web".to_string()];
        app.filter_cursor = 0; // Repo

        app.filter_change(true);
        app.on_tick();
        assert!(
            !app.issue_tab.pending,
            "nothing reloads while the arrows move"
        );

        settle(&mut app);
        assert!(app.issue_tab.pending);
    }

    /// An `App` with the PRs panel cursor on `field`, and a load "in flight"
    /// so a filter change queues its reload instead of spawning `gh`.
    fn app_on(field: FilterField) -> App {
        let mut app = App::new(PathBuf::from("."));
        app.loading = true;
        app.filter_cursor = fields_for(Tab::Prs)
            .iter()
            .position(|f| *f == field)
            .expect("a PRs panel row");
        app
    }

    #[test]
    fn the_prs_panel_rows_in_order() {
        assert_eq!(
            fields_for(Tab::Prs),
            [
                FilterField::Repo,
                FilterField::Author,
                FilterField::ReviewAsked,
                FilterField::Since,
                FilterField::NoDraft,
                FilterField::NotReviewedByMe,
                FilterField::Review,
                FilterField::Label,
            ]
        );
    }

    #[test]
    fn review_cycles_and_reloads_the_prs() {
        let mut app = app_on(FilterField::Review);
        app.filter_change(true);
        assert_eq!(app.filters.review, ReviewFilter::Approved);
        settle(&mut app);
        assert_eq!(app.pending_job, Some(Job::Prs));
        app.filter_change(false);
        app.filter_change(false);
        assert_eq!(app.filters.review, ReviewFilter::NoReview);
    }

    #[test]
    fn review_asked_toggles_and_reloads_the_prs() {
        let mut app = app_on(FilterField::ReviewAsked);
        app.filter_change(true);
        assert!(app.filters.review_requested);
        settle(&mut app);
        assert_eq!(app.pending_job, Some(Job::Prs));
    }

    #[test]
    fn enter_on_author_prefills_then_parses_the_prompt() {
        let mut app = app_on(FilterField::Author);
        app.filters.author = AuthorFilter::not_me();

        app.filter_activate();
        assert_eq!(app.input_buffer, "-@me");

        app.input_buffer = "-octocat".to_string();
        app.input_commit();
        assert_eq!(
            app.filters.author,
            AuthorFilter::IsNot("octocat".to_string())
        );
        assert_eq!(app.pending_job, Some(Job::Prs));
    }

    #[test]
    fn arrows_on_author_cycle_it_and_reload_the_prs() {
        let mut app = app_on(FilterField::Author);

        app.filter_change(true);
        assert_eq!(app.filters.author, AuthorFilter::me());
        settle(&mut app);
        assert_eq!(app.pending_job, Some(Job::Prs));

        app.filter_change(false);
        assert_eq!(app.filters.author, AuthorFilter::Any);
    }

    /// An `App` on the Repos tab, owner `acme`, with a list load "in
    /// flight" so any reload queues (`repos_pending`) instead of running `gh`.
    fn repos_app() -> App {
        let mut app = App::new(PathBuf::from("."));
        app.active_tab = Tab::Repos;
        app.repo_tab.filters.owner = Some("acme".to_string());
        app.repos_loading = true;
        app
    }

    /// The filters `repos_app` asks with, for `owner`.
    fn asked_for(owner: &str) -> RepoFilters {
        RepoFilters {
            owner: Some(owner.to_string()),
            ..Default::default()
        }
    }

    fn repos_answer(owner: &str, repos: &[&str]) -> Loaded {
        Loaded::Repos(ReposResult {
            filters: asked_for(owner),
            repos: Ok(repos.iter().map(|r| sample_repo(r)).collect()),
            locals: Vec::new(),
        })
    }

    #[test]
    fn the_repos_panel_rows_in_order() {
        assert_eq!(
            fields_for(Tab::Repos),
            [
                FilterField::Owner,
                FilterField::Archived,
                FilterField::Forks,
                FilterField::HideCloned,
            ]
        );
        assert_eq!(section_of(Tab::Repos, FilterField::Owner), "Repos");
        assert_eq!(section_of(Tab::Repos, FilterField::HideCloned), "Repos");
    }

    #[test]
    fn switching_to_repos_clamps_the_filter_cursor() {
        let mut app = App::new(PathBuf::from("."));
        app.repos_loading = true;
        app.filter_cursor = fields_for(Tab::Prs).len() - 1;
        app.set_tab(Tab::Repos);
        assert!(app.filter_cursor < fields_for(Tab::Repos).len());
    }

    #[test]
    fn a_list_answer_fills_the_tab() {
        let mut app = repos_app();
        app.tx
            .send(repos_answer("acme", &["acme/api", "acme/web"]))
            .unwrap();
        app.on_tick();

        assert!(!app.repos_loading);
        assert_eq!(app.visible_repos().len(), 2);
        assert!(app.status.contains("2 repo(s)"), "got {:?}", app.status);
        assert_eq!(app.repo_table_state.selected(), Some(0));
    }

    /// Review focus 2: the answer for an owner we already left must not be
    /// painted under the new one.
    #[test]
    fn a_late_answer_for_another_owner_is_dropped() {
        let mut app = repos_app();
        app.tx
            .send(repos_answer("old-owner", &["old-owner/x"]))
            .unwrap();
        app.on_tick();

        assert!(app.repo_tab.repos.is_empty());
        assert!(
            !app.repos_loading,
            "the flag clears so the queued reload runs"
        );
    }

    /// The same owner, but asked before `archived` was ticked: the reload
    /// the box queued is the one to show, not this one.
    #[test]
    fn a_late_answer_for_other_boxes_is_dropped() {
        let mut app = repos_app();
        app.repo_tab.filters.archived = true;
        app.tx.send(repos_answer("acme", &["acme/api"])).unwrap();
        app.on_tick();

        assert!(app.repo_tab.repos.is_empty());
        assert!(!app.repos_loading);
    }

    #[test]
    fn hide_cloned_does_not_outdate_an_answer() {
        let mut app = repos_app();
        app.repo_tab.filters.hide_cloned = true;
        app.tx.send(repos_answer("acme", &["acme/api"])).unwrap();
        app.on_tick();

        assert_eq!(app.repo_tab.repos.len(), 1, "it narrows in memory");
    }

    #[test]
    fn a_failed_list_says_so() {
        let mut app = repos_app();
        app.tx
            .send(Loaded::Repos(ReposResult {
                filters: asked_for("acme"),
                repos: Err("HTTP 404".to_string()),
                locals: Vec::new(),
            }))
            .unwrap();
        app.on_tick();
        assert!(app.status.contains("HTTP 404"), "got {:?}", app.status);
    }

    #[test]
    fn the_account_becomes_the_owner_once_known() {
        let mut app = App::new(PathBuf::from("."));
        app.set_tab(Tab::Repos); // no owner yet: nothing to load
        assert!(app.status.contains("Waiting"), "got {:?}", app.status);

        app.repos_loading = true; // queue instead of running `gh`
        app.tx
            .send(Loaded::User(Some("vincent".to_string())))
            .unwrap();
        app.on_tick();

        assert_eq!(app.repo_tab.filters.owner.as_deref(), Some("vincent"));
        assert!(app.repos_pending, "the tab is on screen: it reloads");
    }

    #[test]
    fn a_newer_release_is_offered_once_gh_answers() {
        let mut app = App::new(PathBuf::from("."));
        assert_eq!(app.update, Update::None);

        app.tx.send(Loaded::UpdateCheck(None)).unwrap();
        app.on_tick();
        assert_eq!(app.update, Update::None, "nothing to offer, no chip");

        app.tx
            .send(Loaded::UpdateCheck(Some("v0.5.2".to_string())))
            .unwrap();
        app.on_tick();
        assert_eq!(app.update, Update::Available("v0.5.2".to_string()));
    }

    #[test]
    fn without_an_account_the_tab_says_why_it_stays_empty() {
        let mut app = App::new(PathBuf::from("."));
        app.active_tab = Tab::Repos;
        app.tx.send(Loaded::User(None)).unwrap();
        app.on_tick();
        assert!(
            app.status.contains("No GitHub account"),
            "got {:?}",
            app.status
        );
    }

    #[test]
    fn a_saved_owner_waits_for_the_orgs_before_being_judged() {
        let mut app = repos_app();
        app.tx
            .send(Loaded::User(Some("vincent".to_string())))
            .unwrap();
        app.on_tick();
        assert_eq!(app.repo_tab.filters.owner.as_deref(), Some("acme"));

        // The orgs arrive and `acme` is not among them: back to the account.
        app.tx.send(Loaded::Orgs(vec!["corp".to_string()])).unwrap();
        app.on_tick();
        assert_eq!(app.repo_tab.filters.owner.as_deref(), Some("vincent"));
        assert!(app.repos_pending);
    }

    fn repos_app_on(field: FilterField) -> App {
        let mut app = repos_app();
        app.login = Login::Known("vincent".to_string());
        app.repo_tab.orgs = Some(vec!["acme".to_string()]);
        app.filter_cursor = fields_for(Tab::Repos)
            .iter()
            .position(|f| *f == field)
            .expect("a Repos panel row");
        app
    }

    #[test]
    fn arrows_on_owner_switch_it_and_reload_the_list() {
        let mut app = repos_app_on(FilterField::Owner);
        app.filter_change(true);
        assert_eq!(app.repo_tab.filters.owner.as_deref(), Some("vincent"));
        assert!(app.repos_pending);
    }

    #[test]
    fn the_archived_box_reloads_but_hide_cloned_does_not() {
        let mut app = repos_app_on(FilterField::Archived);
        app.filter_change(true);
        assert!(app.repo_tab.filters.archived);
        assert!(app.repos_pending);

        let mut app = repos_app_on(FilterField::HideCloned);
        app.filter_change(true);
        assert!(app.repo_tab.filters.hide_cloned);
        assert!(!app.repos_pending, "hide cloned narrows in memory");
    }

    #[test]
    fn the_auto_refresh_never_reloads_the_repo_list() {
        let mut app = App::new(PathBuf::from("."));
        app.active_tab = Tab::Repos;
        assert_eq!(app.active_job(), Job::Prs);
        app.runs_loaded = true;
        assert_eq!(app.active_job(), Job::Both);
    }

    #[test]
    fn the_prs_tab_loads_on_its_first_visit() {
        let mut app = App::new(PathBuf::from("."));
        app.active_tab = Tab::Repos;
        app.loading = true; // queue instead of running `gh`
        app.set_tab(Tab::Prs);
        assert_eq!(app.pending_job, Some(Job::Prs));
    }

    #[test]
    fn an_empty_folder_opens_on_the_repos_tab() {
        let root = scratch_dir("initial-tab");
        assert_eq!(initial_tab(&root), Tab::Repos);

        std::fs::create_dir_all(root.join("web").join(".git")).unwrap();
        assert_eq!(initial_tab(&root), Tab::Prs);

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn enter_on_a_repo_opens_its_page() {
        let mut app = repos_app();
        app.repo_tab
            .apply_load(vec![sample_repo("acme/api")], Vec::<LocalRepo>::new());
        app.reset_selection();
        assert_eq!(
            app.selected_url().as_deref(),
            Some("https://github.com/acme/api")
        );
    }

    /// A Repos tab holding `acme/api` (clonable) and `acme/web` (cloned),
    /// cursor on the first row.
    fn tick_app() -> App {
        let mut app = repos_app();
        app.repo_tab.apply_load(
            vec![sample_repo("acme/api"), sample_repo("acme/web")],
            vec![LocalRepo {
                folder: "web".to_string(),
                is_git: true,
                origin: Some("acme/web".to_string()),
            }],
        );
        app.reset_selection();
        app
    }

    /// A Repos tab of 30 rows, 10 of them on screen, cursor on the first.
    fn long_list_app() -> App {
        let mut app = repos_app();
        let names: Vec<String> = (0..30).map(|i| format!("acme/r{i}")).collect();
        app.repo_tab
            .apply_load(names.iter().map(|n| sample_repo(n)).collect(), Vec::new());
        app.page_rows = 10;
        app.reset_selection();
        app
    }

    #[test]
    fn page_down_and_up_move_by_a_screen_and_stop_at_the_ends() {
        let mut app = long_list_app();
        app.page_down();
        assert_eq!(app.repo_table_state.selected(), Some(10));
        app.page_down();
        app.page_down();
        assert_eq!(
            app.repo_table_state.selected(),
            Some(29),
            "not past the end"
        );

        app.page_up();
        assert_eq!(app.repo_table_state.selected(), Some(19));
        app.page_up();
        app.page_up();
        assert_eq!(app.repo_table_state.selected(), Some(0), "not past the top");
    }

    #[test]
    fn home_and_end_jump_to_the_first_and_last_row() {
        let mut app = long_list_app();
        app.last();
        assert_eq!(app.repo_table_state.selected(), Some(29));
        app.first();
        assert_eq!(app.repo_table_state.selected(), Some(0));
    }

    /// `enter` goes one level deeper: a PR, an issue, a run or a release
    /// opens in gh-ui; a repo, or a row with nothing to show, opens on
    /// GitHub; the clone button clones.
    #[test]
    fn enter_goes_one_level_deeper() {
        let mut app = detail_app();
        assert_eq!(app.enter_action(), EnterAction::Detail);

        app.active_tab = Tab::Issues;
        assert_eq!(app.enter_action(), EnterAction::Browser, "no issue loaded");
        app.issue_tab.issues = vec![sample_issue("api", 57, "2026-09-02T00:00:00Z")];
        app.issue_table_state.select(Some(0));
        assert_eq!(app.enter_action(), EnterAction::Detail);

        app.active_tab = Tab::Releases;
        app.release_tab.rows = vec![
            sample_row("api", Some("2026-09-01T00:00:00Z")),
            sample_row("docs", None),
        ];
        app.release_table_state.select(Some(0));
        assert_eq!(app.enter_action(), EnterAction::Detail);
        app.release_table_state.select(Some(1));
        assert_eq!(app.enter_action(), EnterAction::Browser, "no release");

        let mut app = tick_app();
        assert_eq!(app.enter_action(), EnterAction::Browser);
        app.toggle_tick();
        app.last();
        assert_eq!(app.enter_action(), EnterAction::Clone);
    }

    /// A run on the PRs' branch, as `gh run list` returns it; `id` 0 for a
    /// run listed without its id.
    fn branch_run(app: &App, number: u64, id: u64) -> Run {
        let mut run: Run = serde_json::from_value(serde_json::json!({
            "databaseId": id, "workflowName": "CI", "displayTitle": format!("run {number}"),
            "headBranch": app.prs[0].head_ref_name, "status": "completed",
            "conclusion": "failure", "event": "pull_request",
            "createdAt": "2026-10-04T10:00:00Z", "number": number,
            "url": format!("https://github.com/acme/api/actions/runs/{id}")
        }))
        .unwrap();
        run.repo = "api".to_string();
        run
    }

    /// A run opens by its id, which `gh run view` takes; without one, `enter`
    /// falls back to its GitHub page.
    #[test]
    fn a_run_opens_by_its_id_and_one_without_stays_on_github() {
        let mut app = detail_app();
        app.runs = vec![branch_run(&app, 812, 99)];
        app.active_tab = Tab::Runs;
        app.run_table_state.select(Some(0));

        open_quietly(&mut app);
        let view = app.detail.as_ref().expect("a view is open");
        assert_eq!(
            view.key,
            DetailKey::Run {
                repo: "api".into(),
                id: 99,
                number: 812
            }
        );
        assert_eq!(view.section, Section::Overview);

        app.close_detail();
        app.runs = vec![branch_run(&app, 812, 0)];
        assert_eq!(app.enter_action(), EnterAction::Browser);
    }

    /// A release opens by its tag, named by its title; `esc` comes back to
    /// its folder's row.
    #[test]
    fn a_release_opens_by_its_tag_and_esc_finds_its_row() {
        let mut app = detail_app();
        app.active_tab = Tab::Releases;
        app.release_tab.rows = vec![
            sample_row("docs", None),
            sample_row("api", Some("2026-09-01T00:00:00Z")),
        ];
        app.release_table_state.select(Some(1));

        open_quietly(&mut app);
        let view = app.detail.as_ref().expect("a view is open");
        assert_eq!(
            view.key,
            DetailKey::Release {
                repo: "api".into(),
                tag: "v1.0.0".into()
            }
        );
        assert_eq!(view.title, "Release v1.0.0");
        assert_eq!(view.section, Section::Notes);

        app.release_table_state.select(Some(0));
        app.close_detail();
        assert_eq!(app.release_table_state.selected(), Some(1));
    }

    /// `enter` on an issue opens its view; `esc` brings the cursor back to
    /// it, even after a reload moved it.
    #[test]
    fn an_issue_opens_in_the_detail_view_and_esc_finds_it_again() {
        let mut app = issues_app();
        app.issue_tab.issues = vec![
            sample_issue("api", 57, "2026-09-02T00:00:00Z"),
            sample_issue("web", 12, "2026-09-01T00:00:00Z"),
        ];
        app.issue_table_state.select(Some(1));

        app.open_detail();
        let view = app.detail.as_ref().expect("a view is open");
        assert_eq!(
            view.key,
            DetailKey::Issue {
                repo: "web".into(),
                number: 12
            }
        );
        assert_eq!(view.title, "issue 12");
        assert_eq!(view.section, Section::Overview);

        app.issue_table_state.select(Some(0)); // a reload put it back on top
        app.close_detail();
        assert_eq!(app.issue_table_state.selected(), Some(1));
    }

    #[test]
    fn end_reaches_the_clone_button() {
        let mut app = tick_app();
        app.toggle_tick();
        app.last();
        assert!(app.on_clone_button());
    }

    #[test]
    fn space_ticks_the_repo_under_the_cursor() {
        let mut app = tick_app();
        app.toggle_tick();
        assert!(app.repo_tab.ticked.contains("acme/api"));
        app.toggle_tick();
        assert!(app.repo_tab.ticked.is_empty());
    }

    #[test]
    fn space_on_a_cloned_repo_says_why_nothing_happens() {
        let mut app = tick_app();
        app.next();
        app.toggle_tick();
        assert!(app.repo_tab.ticked.is_empty());
        assert_eq!(app.status, "acme/web is already cloned");
    }

    #[test]
    fn space_does_nothing_outside_the_repos_tab() {
        let mut app = tick_app();
        app.active_tab = Tab::Prs;
        app.toggle_tick();
        assert!(app.repo_tab.ticked.is_empty());
    }

    #[test]
    fn the_clone_button_is_the_row_below_the_list() {
        let mut app = tick_app();
        app.toggle_tick();
        assert!(!app.on_clone_button());

        app.next();
        app.next(); // past `acme/web`: the button
        assert!(app.on_clone_button());
        assert_eq!(app.selected_url(), None, "enter here clones, not opens");

        app.ask_clone();
        assert!(matches!(app.confirm, Some(Confirm::Clone { count: 1, .. })));
        assert!(app.is_prompt_open(), "the prompt holds the auto-refresh");

        app.confirm_no();
        assert_eq!(app.confirm, None);
        assert!(
            app.repo_tab.ticked.contains("acme/api"),
            "no keeps the ticks"
        );
    }

    #[test]
    fn enter_on_a_row_never_asks_to_clone() {
        let mut app = tick_app();
        app.toggle_tick();
        app.ask_clone(); // cursor on `acme/api`, not on the button
        assert_eq!(app.confirm, None);
    }

    /// Review focus 5: the button vanishes under the cursor.
    #[test]
    fn the_cursor_leaves_the_button_when_it_vanishes() {
        let mut app = tick_app();
        app.toggle_tick();
        app.next();
        app.next();
        assert!(app.on_clone_button());

        app.repo_tab.start_batch();
        app.clamp_repo_selection();

        assert_eq!(app.repo_table_state.selected(), Some(1));
        assert!(!app.on_clone_button());
    }

    #[test]
    fn quitting_during_a_batch_asks_first() {
        let mut app = tick_app();
        app.repo_tab.cloning = true;

        app.request_quit();
        assert!(!app.should_quit);
        assert_eq!(app.confirm, Some(Confirm::Quit));

        app.confirm_yes();
        assert!(app.should_quit);
    }

    #[test]
    fn u_does_nothing_unless_an_upgrade_is_offered() {
        let mut app = App::new(PathBuf::from("."));
        let v = || "v0.5.2".to_string();
        for state in [Update::None, Update::Scheduled(v())] {
            app.update = state;
            app.ask_upgrade();
            assert_eq!(app.confirm, None, "with {:?}", app.update);
        }

        app.update = Update::Available(v());
        app.ask_upgrade();
        assert_eq!(app.confirm, Some(Confirm::Upgrade { version: v() }));
    }

    #[test]
    fn yes_schedules_the_upgrade_for_quit() {
        let mut app = App::new(PathBuf::from("."));
        app.update = Update::Available("v0.5.2".to_string());
        assert_eq!(app.upgrade_on_quit(), None, "offered is not scheduled");

        app.ask_upgrade();
        app.confirm_yes();

        assert_eq!(app.confirm, None);
        assert_eq!(app.update, Update::Scheduled("v0.5.2".to_string()));
        assert_eq!(app.upgrade_on_quit(), Some("v0.5.2"));
        assert!(!app.should_quit, "it waits for the user to quit");
    }

    #[test]
    fn saying_no_keeps_the_upgrade_on_offer() {
        let mut app = App::new(PathBuf::from("."));
        app.update = Update::Available("v0.5.2".to_string());
        app.ask_upgrade();

        app.confirm_no();

        assert_eq!(app.confirm, None);
        assert_eq!(app.update, Update::Available("v0.5.2".to_string()));
    }

    #[test]
    fn the_update_check_leaves_the_pr_loading_flag_alone() {
        let mut app = App::new(PathBuf::from("."));
        app.loading = true;

        app.tx
            .send(Loaded::UpdateCheck(Some("v0.5.2".to_string())))
            .unwrap();
        app.on_tick();

        assert!(app.loading, "the PR load still in flight is not cut short");
    }

    #[test]
    fn quitting_without_a_batch_is_immediate() {
        let mut app = tick_app();
        app.request_quit();
        assert!(app.should_quit);
    }

    #[test]
    fn a_clone_step_leaves_the_pr_loading_flag_alone() {
        let mut app = tick_app();
        app.loading = true;
        app.tx
            .send(Loaded::Clone(CloneEvent::Started("acme/api".to_string())))
            .unwrap();
        app.on_tick();

        assert!(app.loading, "a clone step is not the end of a PR load");
        assert_eq!(app.status, "Cloning acme/api…");
    }

    #[test]
    fn the_end_of_a_batch_reloads_the_prs_and_the_list() {
        let mut app = tick_app();
        app.loading = true; // queue the PR reload instead of running `gh`
        app.repo_tab.cloning = true;
        app.tx.send(Loaded::Clone(CloneEvent::Finished)).unwrap();
        app.on_tick();

        assert!(!app.repo_tab.cloning);
        assert_eq!(app.pending_job, Some(Job::Prs));
        assert!(app.repos_pending);
    }

    /// What the auto-refresh keeps fresh is the PRs (and runs, issues), not
    /// the repo list: turning it on from the Repos tab starts with those.
    #[test]
    fn leaving_off_on_the_repos_tab_reloads_the_prs_not_the_list() {
        let mut app = repos_app();
        app.repos_loading = false;
        app.loading = true; // queue the PR reload instead of running `gh`
        app.auto_refresh = AutoRefresh::Off;

        app.cycle_auto_refresh();

        assert_eq!(app.pending_job, Some(Job::Prs));
        assert!(!app.repos_loading && !app.repos_pending);
    }

    #[test]
    fn the_owner_stays_put_during_a_clone_batch() {
        let mut app = repos_app_on(FilterField::Owner);
        app.repo_tab.cloning = true;

        app.filter_change(true);

        assert_eq!(app.repo_tab.filters.owner.as_deref(), Some("acme"));
        assert!(!app.repos_pending);
        assert!(app.status.contains("clone batch"), "got {:?}", app.status);
    }

    #[test]
    fn a_clone_batch_keeps_the_spinner_on() {
        let mut app = App::new(PathBuf::from("."));
        assert!(!app.is_busy());

        app.repo_tab.cloning = true;

        assert!(app.is_busy());
    }

    /// The list, reloaded while the clone prompt is open, with `api` now in
    /// the folder: its tick drops.
    fn api_cloned_answer(repos: &[&str]) -> Loaded {
        Loaded::Repos(ReposResult {
            filters: asked_for("acme"),
            repos: Ok(repos.iter().map(|r| sample_repo(r)).collect()),
            locals: vec![LocalRepo {
                folder: "api".to_string(),
                is_git: true,
                origin: Some("acme/api".to_string()),
            }],
        })
    }

    #[test]
    fn the_clone_prompt_counts_the_ticks_a_reload_leaves() {
        let mut app = tick_app();
        app.repo_tab
            .ticked
            .extend(["acme/api".to_string(), "acme/new".to_string()]);
        app.confirm = Some(Confirm::Clone {
            count: 2,
            into: "/ws".to_string(),
        });

        app.tx
            .send(api_cloned_answer(&["acme/api", "acme/new"]))
            .unwrap();
        app.on_tick();
        assert!(matches!(app.confirm, Some(Confirm::Clone { count: 1, .. })));

        app.repos_loading = true;
        app.repo_tab.ticked.remove("acme/new");
        app.tx.send(api_cloned_answer(&["acme/api"])).unwrap();
        app.on_tick();
        assert_eq!(app.confirm, None, "nothing left to clone");
    }

    #[test]
    fn the_quit_prompt_closes_when_the_batch_ends() {
        let mut app = tick_app();
        app.loading = true; // queue the PR reload instead of running `gh`
        app.repo_tab.cloning = true;
        app.request_quit();
        assert_eq!(app.confirm, Some(Confirm::Quit));

        app.tx.send(Loaded::Clone(CloneEvent::Finished)).unwrap();
        app.on_tick();

        assert_eq!(app.confirm, None);
        assert!(!app.should_quit, "closing the question is not quitting");
    }

    #[test]
    fn the_clone_prompt_abbreviates_the_home_folder() {
        let home = Path::new("/Users/vincent");
        assert_eq!(
            tilde(Path::new("/Users/vincent/dev/workspace"), Some(home)),
            "~/dev/workspace"
        );
        assert_eq!(tilde(Path::new("/tmp/ws"), Some(home)), "/tmp/ws");
        assert_eq!(tilde(Path::new("/tmp/ws"), None), "/tmp/ws");
    }

    fn empty_pr_load() -> Loaded {
        Loaded::Prs(FetchResult {
            prs: Vec::new(),
            all_repos: Vec::new(),
            scanned: 0,
            errors: 0,
            full: Vec::new(),
        })
    }

    fn empty_run_load() -> Loaded {
        Loaded::Runs(RunsResult {
            runs: Vec::new(),
            all_repos: Vec::new(),
            scanned: 0,
            errors: 0,
        })
    }

    /// The Actions tab visited, then left before its first load ended: the
    /// runs landing behind the PRs tab must not paint "74 run(s)" over the
    /// PRs line. Each tab gets its own line back.
    #[test]
    fn a_run_load_behind_the_prs_tab_keeps_the_prs_line() {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.prs_loaded = true;
        app.runs_loaded = true; // no load on the way back to Actions
        app.status = "3 PR(s) — 2 repo(s)".to_string();
        app.loading = true;
        app.tx.send(empty_run_load()).unwrap();
        app.on_tick();
        assert_eq!(app.status, "3 PR(s) — 2 repo(s)");

        app.set_tab(Tab::Runs);
        assert!(app.status.starts_with("0 run(s)"), "got {:?}", app.status);
        app.set_tab(Tab::Prs);
        assert_eq!(app.status, "3 PR(s) — 2 repo(s)");
    }

    /// A load of both flows gives each tab its own line, not one line
    /// describing both.
    #[test]
    fn a_load_of_both_flows_gives_each_tab_its_line() {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.prs_loaded = true;
        app.runs_loaded = true;
        app.loading = true;
        let (Loaded::Prs(prs), Loaded::Runs(runs)) = (empty_pr_load(), empty_run_load()) else {
            unreachable!()
        };
        app.tx.send(Loaded::Both(prs, runs)).unwrap();
        app.on_tick();
        assert!(app.status.starts_with("0 PR(s)"), "got {:?}", app.status);
        assert!(!app.status.contains("run(s)"), "got {:?}", app.status);

        app.set_tab(Tab::Runs);
        assert!(app.status.starts_with("0 run(s)"), "got {:?}", app.status);
    }

    /// Final review I1: the auto-refresh reloads the PRs behind the Repos
    /// tab; that must not move the Repos cursor.
    #[test]
    fn a_background_pr_load_keeps_the_repos_cursor() {
        let mut app = tick_app();
        app.next();
        app.loading = true;
        app.tx.send(empty_pr_load()).unwrap();
        app.on_tick();
        assert_eq!(app.repo_table_state.selected(), Some(1));
    }

    /// Final review I2: nor may it overwrite the Repos tab's status line —
    /// which the PRs tab gets back when the user returns to it.
    #[test]
    fn a_background_pr_load_leaves_the_repos_status_alone() {
        let mut app = tick_app();
        app.status = "2 repo(s) — 1 cloned — 1 clone(s) failed".to_string();
        app.loading = true;
        app.tx.send(empty_pr_load()).unwrap();
        app.on_tick();

        assert_eq!(app.status, "2 repo(s) — 1 cloned — 1 clone(s) failed");
        assert!(!app.loading, "the load itself is over");

        app.set_tab(Tab::Prs);
        assert!(app.status.starts_with("0 PR(s)"), "got {:?}", app.status);
    }

    /// The other way round: a repo list landing after the user left the
    /// Repos tab must not paint "81 repo(s) — 5 cloned" over the PRs line;
    /// the Repos tab shows it when it comes back.
    #[test]
    fn a_repo_list_landing_behind_the_prs_tab_keeps_the_prs_line() {
        let mut app = repos_app();
        app.active_tab = Tab::Prs;
        app.prs_loaded = true;
        app.status = "3 PR(s) — 2 repo(s)".to_string();
        app.tx
            .send(repos_answer("acme", &["acme/api", "acme/web"]))
            .unwrap();
        app.on_tick();
        assert_eq!(app.status, "3 PR(s) — 2 repo(s)");

        app.set_tab(Tab::Repos);
        assert!(app.status.starts_with("2 repo(s)"), "got {:?}", app.status);
    }

    /// Nor does the Repos tab show the line of the tab it was reached from.
    #[test]
    fn the_repos_tab_shows_its_own_line_after_the_issues_tab() {
        let mut app = repos_app();
        app.tx
            .send(repos_answer("acme", &["acme/api", "acme/web"]))
            .unwrap();
        app.on_tick();
        app.issue_tab.loaded = true; // no load on the way through
        app.set_tab(Tab::Issues);
        app.status = "4 issue(s) — 2 repo(s)".to_string();
        app.set_tab(Tab::Repos);
        assert!(app.status.starts_with("2 repo(s)"), "got {:?}", app.status);
    }

    /// A clone step reported while another tab is on screen waits for the
    /// Repos tab.
    #[test]
    fn a_clone_step_behind_the_prs_tab_keeps_the_prs_line() {
        let mut app = tick_app();
        app.active_tab = Tab::Prs;
        app.prs_loaded = true;
        app.status = "3 PR(s) — 2 repo(s)".to_string();
        app.tx
            .send(Loaded::Clone(CloneEvent::Started("acme/api".to_string())))
            .unwrap();
        app.on_tick();
        assert_eq!(app.status, "3 PR(s) — 2 repo(s)");

        app.set_tab(Tab::Repos);
        assert_eq!(app.status, "Cloning acme/api…");
    }

    /// An `App` on the Issues tab with an issue load "in flight", so any
    /// reload queues (`issue_tab.pending`) instead of running `gh`. The root
    /// does not exist: a load that does start discovers no repo, runs no `gh`.
    fn issues_app() -> App {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.active_tab = Tab::Issues;
        app.issue_tab.loading = true;
        app
    }

    fn issues_answer(issues: Vec<Issue>) -> Loaded {
        Loaded::Issues(IssuesResult {
            issues,
            all_repos: vec!["api".to_string(), "web".to_string()],
            scanned: 2,
            errors: 1,
        })
    }

    #[test]
    fn an_issue_load_is_sorted_newest_first_and_says_what_failed() {
        let mut app = issues_app();
        app.tx
            .send(issues_answer(vec![
                sample_issue("api", 1, "2026-09-01T00:00:00Z"),
                sample_issue("web", 2, "2026-09-20T00:00:00Z"),
            ]))
            .unwrap();
        app.on_tick();

        let numbers: Vec<u64> = app.visible_issues().iter().map(|i| i.number).collect();
        assert_eq!(numbers, [2, 1]);
        assert_eq!(app.status, "2 issue(s) — 2 repo(s) — 1 failed");
        assert!(!app.issue_tab.loading);
        assert_eq!(app.issue_table_state.selected(), Some(0));
        assert_eq!(
            app.selected_url().as_deref(),
            Some("https://github.com/acme/web/issues/2")
        );
    }

    /// Review focus 1: the auto-refresh reloads the issues behind the PRs
    /// tab; their line must wait for the Issues tab.
    #[test]
    fn an_issue_load_behind_another_tab_keeps_that_tab_line() {
        let mut app = issues_app();
        app.active_tab = Tab::Prs;
        app.prs_loaded = true;
        app.status = "3 PR(s) — 2 repo(s)".to_string();
        app.tx.send(issues_answer(Vec::new())).unwrap();
        app.on_tick();
        assert_eq!(app.status, "3 PR(s) — 2 repo(s)");

        app.set_tab(Tab::Issues);
        assert!(app.status.starts_with("0 issue(s)"), "got {:?}", app.status);
    }

    /// Review focus 2: leaving PRs for Issues and back shows the PRs line.
    #[test]
    fn the_prs_line_comes_back_after_a_visit_to_the_issues_tab() {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.prs_loaded = true;
        app.issue_tab.loaded = true;
        *app.lines.slot(Tab::Issues) = "4 issue(s) — 2 repo(s)".to_string();
        app.status = "3 PR(s) — 2 repo(s)".to_string();

        app.set_tab(Tab::Issues);
        assert_eq!(app.status, "4 issue(s) — 2 repo(s)");
        app.set_tab(Tab::Prs);
        assert_eq!(app.status, "3 PR(s) — 2 repo(s)");
    }

    #[test]
    fn a_pr_load_behind_the_issues_tab_waits_for_the_prs_tab() {
        let mut app = issues_app();
        app.status = "4 issue(s)".to_string();
        app.loading = true;
        app.tx.send(empty_pr_load()).unwrap();
        app.on_tick();
        assert_eq!(app.status, "4 issue(s)");

        app.set_tab(Tab::Prs);
        assert!(app.status.starts_with("0 PR(s)"), "got {:?}", app.status);
    }

    #[test]
    fn the_issues_tab_loads_on_its_first_visit_only() {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.prs_loaded = true;
        app.set_tab(Tab::Issues);
        assert!(app.issue_tab.loading, "first visit: a load starts");
        assert_eq!(app.status, "Loading issues…");

        app.issue_tab.loading = false;
        app.issue_tab.loaded = true;
        app.set_tab(Tab::Prs);
        app.set_tab(Tab::Issues);
        assert!(!app.issue_tab.loading, "second visit: no reload");
    }

    /// Review focus 4: a reload asked for during a load queues, once.
    #[test]
    fn a_reload_asked_during_an_issue_load_queues() {
        let mut app = issues_app();
        app.refresh();
        assert!(app.issue_tab.pending);
        assert!(app.issue_tab.loading, "still the first load");
    }

    #[test]
    fn the_auto_refresh_reloads_the_issues_once_they_are_loaded() {
        let mut app = issues_app();
        app.loading = true; // the PR job queues instead of running `gh`
        app.background_reload();
        assert!(!app.issue_tab.pending, "never loaded: the first visit will");

        app.issue_tab.loaded = true;
        app.background_reload();
        assert!(app.issue_tab.pending);
        assert!(app.pending_job.is_some(), "the PRs reload too");
    }

    #[test]
    fn the_end_of_a_clone_batch_reloads_loaded_issues() {
        let mut app = issues_app();
        app.loading = true;
        app.issue_tab.loaded = true;
        app.tx.send(Loaded::Clone(CloneEvent::Finished)).unwrap();
        app.on_tick();
        assert!(app.issue_tab.pending);
    }

    /// Review focus 3, on a real folder: an issue repo filter saved
    /// elsewhere is dropped before the load, and the Issues line says so.
    #[test]
    fn reconciling_drops_an_issue_repo_the_folder_does_not_hold() {
        let root = scratch_dir("reconcile-issues");
        std::fs::create_dir_all(root.join("web").join(".git")).unwrap();

        let mut app = App::new(root.clone());
        app.issue_tab.filters.repo = Some("ghost".to_string());
        app.reconcile_issue_repo();

        assert_eq!(app.issue_tab.filters.repo, None);
        assert!(
            app.issue_tab
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("ghost")),
            "got {:?}",
            app.issue_tab.notice
        );
        assert_eq!(app.notice, None, "the PRs line is not concerned");

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_issues_panel_has_its_own_section() {
        assert_eq!(section_of(Tab::Issues, FilterField::Repo), "Issues");
        assert_eq!(section_of(Tab::Issues, FilterField::Assignee), "Issues");
        assert_eq!(section_of(Tab::Prs, FilterField::Repo), "Common");
    }

    #[test]
    fn the_issues_panel_edits_the_issue_filters_and_reloads_the_issues_only() {
        let mut app = issues_app();
        app.filter_cursor = fields_for(Tab::Issues)
            .iter()
            .position(|f| *f == FilterField::Assignee)
            .unwrap();
        app.filter_change(true);
        settle(&mut app);

        assert_eq!(app.issue_tab.filters.assignee, AssigneeFilter::Me);
        assert!(app.issue_tab.pending, "the issues reload");
        assert_eq!(app.pending_job, None, "the PRs do not");
    }

    #[test]
    fn the_issues_panel_cycles_the_issue_repo_not_the_pr_one() {
        let mut app = issues_app();
        app.repos = vec!["api".to_string(), "web".to_string()];
        app.filter_cursor = 0; // Repo
        app.filter_change(true);
        assert_eq!(app.issue_tab.filters.repo.as_deref(), Some("api"));
        assert_eq!(app.filters.repo, None);
    }

    #[test]
    fn an_author_typed_on_the_issues_tab_goes_to_the_issue_filters() {
        let mut app = issues_app();
        app.filter_cursor = fields_for(Tab::Issues)
            .iter()
            .position(|f| *f == FilterField::Author)
            .unwrap();
        app.filter_activate();
        assert!(app.input_kind == Some(InputKind::Author));
        for c in "octocat".chars() {
            app.input_push(c);
        }
        app.input_commit();

        assert_eq!(
            app.issue_tab.filters.author,
            AuthorFilter::Is("octocat".to_string())
        );
        assert_eq!(app.filters.author, AuthorFilter::Any);
        assert!(app.issue_tab.pending);
    }

    // --- filters per repo, label picker ---

    /// Marks `repo`'s labels as on their way, so opening the picker waits for
    /// the test's answer instead of running `gh`.
    fn labels_in_flight(app: &mut App, repo: &str) {
        app.labels_loading.insert(repo.to_string());
    }

    fn answer_labels(app: &mut App, repo: &str, labels: Result<&[&str], &str>) {
        app.tx
            .send(Loaded::Labels(LabelsResult {
                repo: repo.to_string(),
                labels: labels
                    .map(|names| names.iter().map(|n| n.to_string()).collect())
                    .map_err(str::to_string),
            }))
            .unwrap();
        app.on_tick();
    }

    /// The PRs panel on `Label`, with `api` selected.
    fn app_on_api_labels() -> App {
        let mut app = app_on(FilterField::Label);
        app.filters.repo = Some("api".to_string());
        labels_in_flight(&mut app, "api");
        app
    }

    #[test]
    fn changing_repo_swaps_the_pr_filters() {
        let mut app = app_on(FilterField::Repo);
        app.repos = vec!["api".to_string(), "web".to_string()];

        app.filter_change(true); // api
        app.toggle_mine();
        app.filters.labels = vec!["bug".to_string()];
        let api = app.filters.clone();

        app.filter_change(true); // web, never visited
        let untouched = Filters {
            repo: Some("web".to_string()),
            ..Default::default()
        };
        assert_eq!(app.filters, untouched);

        app.filter_change(false); // back to api
        assert_eq!(app.filters, api);
    }

    #[test]
    fn changing_repo_swaps_the_issue_filters_and_leaves_the_pr_ones() {
        let mut app = issues_app();
        app.repos = vec!["api".to_string(), "web".to_string()];
        app.filters.no_draft = true;
        app.filter_cursor = 0; // Repo

        app.filter_change(true); // api
        app.issue_tab.filters.assignee = AssigneeFilter::Me;
        app.filter_change(true); // web
        assert_eq!(app.issue_tab.filters.assignee, AssigneeFilter::Any);
        app.filter_change(false);
        assert_eq!(app.issue_tab.filters.assignee, AssigneeFilter::Me);
        assert!(app.filters.no_draft);
    }

    /// The folder lost the repo: "all" shows with its own filters, not with
    /// those of the repo that is gone.
    #[test]
    fn falling_back_to_all_drops_the_missing_repos_filters() {
        let root = scratch_dir("fallback-filters");
        std::fs::create_dir_all(root.join("web").join(".git")).unwrap();
        let mut app = App::new(root.clone());
        app.filters.repo = Some("ghost".to_string());
        app.filters.labels = vec!["bug".to_string()];

        app.reconcile_with_the_folder();

        assert_eq!(app.filters, Filters::default());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn enter_on_label_does_nothing_on_all() {
        let mut app = app_on(FilterField::Label);
        app.filter_activate();
        assert!(app.label_picker.is_none());
        assert!(app.labels_loading.is_empty());
        assert_eq!(app.pending_job, None);
    }

    #[test]
    fn ticked_labels_go_to_the_filter_and_reload_the_prs() {
        let mut app = app_on_api_labels();
        app.filter_activate();
        answer_labels(&mut app, "api", Ok(&["bug", "good first issue"]));

        let picker = app.label_picker.as_mut().expect("the picker is open");
        picker.down();
        picker.toggle();
        app.commit_label_picker();

        assert!(app.label_picker.is_none());
        assert_eq!(app.filters.labels, ["good first issue"]);
        assert_eq!(app.pending_job, Some(Job::Prs));
    }

    #[test]
    fn the_issues_picker_edits_the_issue_labels() {
        let mut app = issues_app();
        app.issue_tab.filters.repo = Some("api".to_string());
        app.issue_tab.filters.labels = vec!["bug".to_string()];
        app.filter_cursor = fields_for(Tab::Issues)
            .iter()
            .position(|f| *f == FilterField::Label)
            .unwrap();
        labels_in_flight(&mut app, "api");
        app.filter_activate();

        app.label_picker.as_mut().unwrap().toggle();
        app.commit_label_picker();

        assert!(app.issue_tab.filters.labels.is_empty());
        assert!(app.issue_tab.pending);
        assert_eq!(app.pending_job, None, "the PRs do not reload");
    }

    #[test]
    fn esc_or_unchanged_ticks_reload_nothing() {
        let mut app = app_on_api_labels();
        app.filters.labels = vec!["bug".to_string()];

        app.filter_activate();
        app.label_picker.as_mut().unwrap().toggle();
        app.close_label_picker();
        assert_eq!(app.filters.labels, ["bug"]);

        app.filter_activate();
        app.commit_label_picker();
        assert_eq!(app.filters.labels, ["bug"]);
        assert_eq!(app.pending_job, None);
    }

    #[test]
    fn labels_are_asked_once_and_an_answer_after_esc_is_kept() {
        let mut app = app_on_api_labels();
        app.filter_activate();
        app.close_label_picker();
        answer_labels(&mut app, "api", Ok(&["bug"]));

        app.filter_activate();
        assert_eq!(app.label_picker.unwrap().rows(), [("bug", false)]);
        assert!(app.labels_loading.is_empty(), "not asked again");
    }

    #[test]
    fn labels_of_another_repo_do_not_reach_the_open_picker() {
        let mut app = app_on_api_labels();
        app.filter_activate();
        labels_in_flight(&mut app, "web");
        answer_labels(&mut app, "web", Ok(&["css"]));

        assert!(app.label_picker.as_ref().unwrap().rows().is_empty());
        assert_eq!(app.labels["web"], ["css"]);
        assert!(app.labels_loading.contains("api"));
    }

    #[test]
    fn a_failed_label_load_is_not_kept() {
        let mut app = app_on_api_labels();
        app.filter_activate();
        answer_labels(&mut app, "api", Err("no network"));

        assert_eq!(
            app.label_picker.as_ref().unwrap().load,
            LabelLoad::Failed("no network".to_string())
        );
        assert!(!app.labels.contains_key("api"));
        assert!(!app.labels_loading.contains("api"), "reopening asks again");
    }

    #[test]
    fn a_held_reload_waits_for_the_label_picker() {
        let mut app = app_on_api_labels();
        app.filter_reload = Some((Job::Prs, Instant::now()));
        app.filter_activate();

        app.on_tick();
        assert_eq!(app.pending_job, None);

        app.close_label_picker();
        app.on_tick();
        assert_eq!(app.pending_job, Some(Job::Prs));
    }

    #[test]
    fn labels_picked_for_a_repo_since_gone_do_not_land_on_all() {
        let mut app = app_on_api_labels();
        app.filter_activate();
        answer_labels(&mut app, "api", Ok(&["bug"]));
        app.label_picker.as_mut().unwrap().toggle();
        app.filter_memory.switch(&mut app.filters, None);

        app.commit_label_picker();

        assert!(app.filters.labels.is_empty());
        assert_eq!(app.pending_job, None);
    }

    #[test]
    fn the_filter_cursor_stays_inside_the_shorter_issues_panel() {
        let mut app = issues_app();
        app.active_tab = Tab::Prs;
        app.issue_tab.loaded = true;
        app.filter_cursor = fields_for(Tab::Prs).len() - 1;
        app.set_tab(Tab::Issues);
        assert!(app.filter_cursor < fields_for(Tab::Issues).len());
    }

    /// An `App` on the Releases tab with a load "in flight", so any reload
    /// queues (`release_tab.pending`) instead of running `gh`, as
    /// `issues_app` does.
    fn releases_app() -> App {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.active_tab = Tab::Releases;
        app.release_tab.loading = true;
        app
    }

    fn releases_answer(rows: Vec<RepoRelease>) -> Loaded {
        Loaded::Releases(ReleasesResult {
            releases: rows,
            all_repos: vec!["api".to_string(), "web".to_string(), "cli".to_string()],
            scanned: 3,
            errors: 1,
        })
    }

    /// A reload asked for during a load is not lost: it starts on the tick
    /// that brings the load in flight.
    #[test]
    fn a_queued_release_reload_starts_once_the_load_in_flight_is_over() {
        let mut app = releases_app();
        app.release_tab.pending = true;
        app.tx.send(releases_answer(Vec::new())).unwrap();

        app.on_tick();

        assert!(app.release_tab.loading, "the queued reload runs");
        assert!(!app.release_tab.pending);
    }

    /// The header's spinner turns while the releases load, whatever else
    /// is idle.
    #[test]
    fn a_release_load_alone_keeps_the_app_busy() {
        let mut app = releases_app();
        app.loading = false;
        app.repos_loading = false;
        app.issue_tab.loading = false;
        app.repo_tab.cloning = false;
        assert!(app.is_busy());

        app.release_tab.loading = false;
        assert!(!app.is_busy());
    }

    #[test]
    fn a_release_load_counts_the_released_repos_and_says_what_failed() {
        let mut app = releases_app();
        app.tx
            .send(releases_answer(vec![
                sample_row("web", None),
                sample_row("api", Some("2026-09-01T00:00:00Z")),
            ]))
            .unwrap();
        app.on_tick();

        let repos: Vec<&str> = app
            .visible_releases()
            .iter()
            .map(|r| r.repo.as_str())
            .collect();
        assert_eq!(repos, ["api", "web"], "the released repo first");
        assert_eq!(app.status, "1 release(s) — 3 repo(s) — 1 failed");
        assert!(!app.release_tab.loading);
        assert_eq!(
            app.selected_url().as_deref(),
            Some("https://github.com/acme/api/releases/tag/v1.0.0")
        );
    }

    #[test]
    fn a_release_load_behind_another_tab_keeps_that_tab_line() {
        let mut app = releases_app();
        app.active_tab = Tab::Prs;
        app.prs_loaded = true;
        app.status = "3 PR(s) — 2 repo(s)".to_string();
        app.tx.send(releases_answer(Vec::new())).unwrap();
        app.on_tick();
        assert_eq!(app.status, "3 PR(s) — 2 repo(s)");

        app.set_tab(Tab::Releases);
        assert!(
            app.status.starts_with("0 release(s)"),
            "got {:?}",
            app.status
        );
    }

    #[test]
    fn the_releases_tab_loads_on_its_first_visit_only() {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.prs_loaded = true;
        app.set_tab(Tab::Releases);
        assert!(app.release_tab.loading, "first visit: a load starts");
        assert_eq!(app.status, "Loading releases…");

        app.release_tab.loading = false;
        app.release_tab.loaded = true;
        app.set_tab(Tab::Prs);
        app.set_tab(Tab::Releases);
        assert!(!app.release_tab.loading, "second visit: no reload");
    }

    /// `r` is a reload like the auto-refresh's: the countdown restarts.
    #[test]
    fn r_on_the_releases_tab_reloads_them_and_restarts_the_countdown() {
        let mut app = releases_app();
        app.auto_refresh = AutoRefresh::M1;
        app.last_refresh = Instant::now() - Duration::from_secs(50);

        app.refresh();

        assert!(app.release_tab.pending);
        assert_eq!(app.pending_job, None, "the PRs are not reloaded");
        assert!(app.time_to_refresh().unwrap() > Duration::from_secs(59));
    }

    #[test]
    fn the_auto_refresh_reloads_the_releases_once_they_are_loaded() {
        let mut app = releases_app();
        app.loading = true; // the PR job queues instead of running `gh`
        app.background_reload();
        assert!(
            !app.release_tab.pending,
            "never loaded: the first visit will"
        );

        app.release_tab.loaded = true;
        app.background_reload();
        assert!(app.release_tab.pending);
        assert!(app.pending_job.is_some(), "the PRs reload too");
    }

    #[test]
    fn the_end_of_a_clone_batch_reloads_loaded_releases() {
        let mut app = releases_app();
        app.loading = true;
        app.release_tab.loaded = true;
        app.tx.send(Loaded::Clone(CloneEvent::Finished)).unwrap();
        app.on_tick();
        assert!(app.release_tab.pending);
    }

    #[test]
    fn the_search_narrows_the_releases_and_enter_follows_it() {
        let mut app = releases_app();
        app.release_tab.apply_load(vec![
            sample_row("api", Some("2026-09-01T00:00:00Z")),
            sample_row("web", None),
        ]);
        app.start_search();
        for c in "web".chars() {
            app.input_push(c);
        }
        let repos: Vec<&str> = app
            .visible_releases()
            .iter()
            .map(|r| r.repo.as_str())
            .collect();
        assert_eq!(repos, ["web"]);
        assert_eq!(
            app.selected_url().as_deref(),
            Some("https://github.com/acme/web/releases"),
            "a repo without release opens its releases page"
        );
    }

    /// The tab has no filter: `f` opens a panel that says so, and none of
    /// the panel's keys may index into its empty list of rows.
    #[test]
    fn the_releases_filter_panel_is_empty_and_its_keys_do_nothing() {
        let mut app = releases_app();
        assert!(app.active_fields().is_empty());

        app.toggle_filter_panel();
        app.filter_cursor_next();
        app.filter_cursor_prev();
        app.filter_change(true);
        app.filter_activate();

        assert!(app.filter_panel_open);
        assert_eq!(app.filter_cursor, 0);
        assert!(app.input_kind.is_none());
        assert!(!app.release_tab.pending, "nothing to reload");
    }

    #[test]
    fn m_on_the_releases_tab_changes_nothing() {
        let mut app = releases_app();
        let before = app.filters.clone();
        app.toggle_mine();
        assert_eq!(app.filters, before);
        assert!(!app.release_tab.pending);
        assert_eq!(app.pending_job, None);
    }

    #[test]
    fn the_columns_panel_edits_the_release_columns() {
        let mut app = releases_app();
        app.column_cursor_next();
        app.column_toggle();
        assert!(!app.columns.releases.entries[1].visible);
        assert!(app.columns.prs.entries[1].visible, "the PR columns stay");
    }

    // --- the infinite scroll ---

    /// `api` sent a full page (two PRs stand for it), `web` one PR; the
    /// cursor on `web`'s PR, nothing loading.
    fn paged_app() -> App {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.prs = vec![
            sample_pr("api", 1),
            sample_pr("api", 2),
            sample_pr("web", 9),
        ];
        app.prs_loaded = true;
        app.pr_pages.sync(&app.filters);
        app.pr_pages.set_full(vec!["api".to_string()]);
        app.table_state.select(Some(3));
        app
    }

    /// `api`'s next page, as `spawn_more_prs` would send it.
    fn api_page(app: &App, numbers: &[u64], limit: usize) -> Loaded {
        Loaded::MorePrs(MorePrsResult {
            repo: "api".to_string(),
            filters: app.filters.clone(),
            limit,
            prs: Ok(numbers.iter().map(|&n| sample_pr("api", n)).collect()),
        })
    }

    #[test]
    fn reaching_the_more_row_during_a_load_queues_the_next_page() {
        let mut app = paged_app();
        app.loading = true; // a reload in flight: no `gh` started here

        app.previous(); // from web#9 onto `api`'s More row

        assert_eq!(app.selected_more().as_deref(), Some("api"));
        assert_eq!(app.pr_pages.pending.as_deref(), Some("api"));
        assert_eq!(app.pr_pages.limit("api"), gh::PR_PAGE, "not asked yet");
        assert_eq!(app.enter_action(), EnterAction::More);
        assert_eq!(app.selected_url(), None);
    }

    /// The reload `paged_app` would get again: same rows, `api` still full.
    fn same_pr_load() -> Loaded {
        Loaded::Prs(FetchResult {
            prs: vec![
                sample_pr("api", 1),
                sample_pr("api", 2),
                sample_pr("web", 9),
            ],
            all_repos: vec!["api".to_string(), "web".to_string()],
            scanned: 2,
            errors: 0,
            full: vec!["api".to_string()],
        })
    }

    #[test]
    fn a_queued_page_is_dropped_once_the_cursor_left_its_row() {
        let mut app = paged_app();
        app.loading = true;
        app.previous(); // onto `api`'s More row: queued
        app.next(); // back on web#9
        app.tx.send(same_pr_load()).unwrap(); // the reload ends
        app.on_tick();

        assert_eq!(app.pr_pages.pending, None);
        assert_eq!(app.pr_pages.loading, None, "no page asked");
        assert!(!app.loading);
    }

    #[test]
    fn a_queued_page_goes_once_the_load_ends_if_the_cursor_waits() {
        let mut app = paged_app();
        app.loading = true;
        app.previous(); // onto `api`'s More row: queued
        // A run load ends: unlike a PR reload, it leaves the PRs cursor
        // where it is.
        app.tx.send(empty_run_load()).unwrap();
        app.on_tick();

        assert_eq!(app.pr_pages.pending, None);
        assert_eq!(app.pr_pages.loading.as_deref(), Some("api"));
        assert_eq!(app.pr_pages.limit("api"), 2 * gh::PR_PAGE);
    }

    #[test]
    fn a_page_takes_the_repo_rows_place_the_cursor_on_the_first_new_pr() {
        let mut app = paged_app();
        app.table_state.select(Some(2)); // on the More row
        app.loading = true;
        app.pr_pages.loading = Some("api".to_string());
        let limit = app.pr_pages.next_page("api");

        app.tx.send(api_page(&app, &[1, 2, 3, 4], limit)).unwrap();
        app.on_tick();

        let rows: Vec<u64> = app.visible_prs().iter().map(|pr| pr.number).collect();
        assert_eq!(rows, [1, 2, 3, 4, 9], "in place, before web");
        assert_eq!(app.selected_pr().map(|pr| pr.number), Some(3));
        assert!(!app.loading);
        assert_eq!(app.pr_pages.loading, None);
        // Four PRs for a limit of a hundred: api has no more.
        assert!(!app.pr_pages.has_more("api"));
        assert_eq!(app.status, "5 PR(s) — 2 more from api");
    }

    #[test]
    fn a_page_landing_above_the_cursor_leaves_it_on_its_pr() {
        let mut app = paged_app();
        app.loading = true;
        let limit = app.pr_pages.next_page("api");

        app.tx.send(api_page(&app, &[1, 2, 3], limit)).unwrap();
        app.on_tick();

        assert_eq!(app.selected_pr().map(|pr| pr.number), Some(9));
    }

    #[test]
    fn a_page_asked_with_other_filters_is_dropped() {
        let mut app = paged_app();
        app.loading = true;
        let limit = app.pr_pages.next_page("api");
        let page = api_page(&app, &[1, 2, 3], limit);
        app.filters.toggle_no_draft();

        app.tx.send(page).unwrap();
        app.on_tick();

        assert_eq!(app.prs.len(), 3, "the rows stay as they were");
    }

    #[test]
    fn a_failed_page_keeps_the_more_row_for_another_try() {
        let mut app = paged_app();
        app.loading = true;
        let limit = app.pr_pages.next_page("api");

        app.tx
            .send(Loaded::MorePrs(MorePrsResult {
                repo: "api".to_string(),
                filters: app.filters.clone(),
                limit,
                prs: Err("HTTP 502".to_string()),
            }))
            .unwrap();
        app.on_tick();

        assert!(app.pr_pages.has_more("api"));
        assert_eq!(app.pr_pages.limit("api"), gh::PR_PAGE);
        assert_eq!(app.status, "api: HTTP 502");
    }

    // --- the detail view ---

    /// Two PRs, the cursor on the second, nothing loading. The root does not
    /// exist: the thread `open_detail` starts fails to run `gh` there.
    fn detail_app() -> App {
        let mut app = App::new(PathBuf::from("/nonexistent/gh-ui-test"));
        app.prs = vec![sample_pr("api", 412), sample_pr("web", 233)];
        app.prs_loaded = true;
        app.table_state.select(Some(1));
        app
    }

    /// `open_detail`, then the answer of the thread it started, taken off
    /// the channel: that thread fails (the root does not exist) and its
    /// error would otherwise land in the middle of the test, whenever the
    /// scheduler lets it. The test then decides alone what arrives.
    fn open_quietly(app: &mut App) {
        app.open_detail();
        app.rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the load thread always answers");
    }

    fn detail_answer(repo: &str, number: u64, detail: Result<&str, &str>) -> Loaded {
        Loaded::Detail(DetailResult {
            key: DetailKey::Pr {
                repo: repo.into(),
                number,
            },
            // From `sample_detail`, so this keeps compiling as `PrDetail`
            // gains fields.
            detail: detail
                .map(|title| {
                    let mut d = crate::detail::sample_detail();
                    d.title = title.to_string();
                    Box::new(Detail::Pr(d))
                })
                .map_err(str::to_string),
        })
    }

    #[test]
    fn v_opens_the_selected_pr_and_spins() {
        let mut app = detail_app();
        app.open_detail();
        let view = app.detail.as_ref().expect("a view is open");
        assert_eq!(
            view.key,
            DetailKey::Pr {
                repo: "web".into(),
                number: 233
            }
        );
        assert_eq!(view.title, "PR 233");
        assert!(view.loading);
        assert!(app.is_busy(), "the header spinner turns");
    }

    #[test]
    fn v_does_nothing_outside_the_prs_tab() {
        for tab in [Tab::Runs, Tab::Issues, Tab::Repos, Tab::Releases] {
            let mut app = detail_app();
            app.active_tab = tab;
            app.open_detail();
            assert!(app.detail.is_none(), "{tab:?}");
        }
    }

    #[test]
    fn v_on_an_empty_list_does_nothing() {
        let mut app = detail_app();
        app.prs.clear();
        app.table_state.select(None);
        app.open_detail();
        assert!(app.detail.is_none());
    }

    #[test]
    fn the_answer_fills_the_open_view() {
        let mut app = detail_app();
        open_quietly(&mut app);
        app.tx
            .send(detail_answer("web", 233, Ok("Dark mode")))
            .unwrap();
        app.on_tick();
        let view = app.detail.as_ref().unwrap();
        assert!(!view.loading);
        assert_eq!(view.detail.as_ref().unwrap().title(), "Dark mode");
        assert!(!app.loading, "a detail answer is not a PR/run load");
    }

    /// Opened #412, went back, opened #233: #412's late answer is not
    /// #233's.
    #[test]
    fn an_answer_for_another_pr_is_dropped() {
        let mut app = detail_app();
        open_quietly(&mut app); // web#233
        app.tx.send(detail_answer("api", 412, Ok("late"))).unwrap();
        app.on_tick();
        let view = app.detail.as_ref().unwrap();
        assert!(view.loading, "still waiting for its own answer");
        assert!(view.detail.is_none());
    }

    #[test]
    fn a_failed_load_says_why() {
        let mut app = detail_app();
        open_quietly(&mut app);
        app.tx
            .send(detail_answer(
                "web",
                233,
                Err("`gh pr view` failed: not found"),
            ))
            .unwrap();
        app.on_tick();
        let view = app.detail.as_ref().unwrap();
        assert_eq!(
            view.error.as_deref(),
            Some("`gh pr view` failed: not found")
        );
    }

    /// Every PR reload puts the cursor back on row 0 (`apply_prs`). Leaving
    /// the view must land on the PR that was open, not on row 0.
    #[test]
    fn closing_puts_the_cursor_back_on_the_pr() {
        let mut app = detail_app();
        app.open_detail(); // row 1, web#233
        app.table_state.select(Some(0)); // what a reload behind the view does
        app.close_detail();
        assert!(app.detail.is_none());
        assert_eq!(app.table_state.selected(), Some(1));
    }

    /// Merged meanwhile, or filtered out: the cursor stays where the
    /// reload put it.
    #[test]
    fn closing_on_a_pr_gone_from_the_list_leaves_the_cursor_alone() {
        let mut app = detail_app();
        app.open_detail(); // web#233
        app.prs.pop();
        app.table_state.select(Some(0));
        app.close_detail();
        assert_eq!(app.table_state.selected(), Some(0));
    }

    #[test]
    fn enter_in_the_view_opens_the_loaded_pr() {
        let mut app = detail_app();
        open_quietly(&mut app);
        assert_eq!(app.detail_url(), None, "nothing loaded yet");
        app.tx
            .send(detail_answer("web", 233, Ok("Dark mode")))
            .unwrap();
        app.on_tick();
        assert_eq!(
            app.detail_url().as_deref(),
            Some("https://github.com/acme/api/pull/412")
        );
    }

    #[test]
    fn r_reloads_the_detail_and_keeps_its_text_meanwhile() {
        let mut app = detail_app();
        open_quietly(&mut app);
        app.tx
            .send(detail_answer("web", 233, Ok("Dark mode")))
            .unwrap();
        app.on_tick();
        app.reload_detail();
        let view = app.detail.as_ref().unwrap();
        assert!(view.loading);
        assert!(view.detail.is_some(), "no blank screen during a reload");
        assert!(!app.loading, "the PR list is not reloaded");
    }

    /// A second `r` while the first reload runs starts nothing: one
    /// answer is on its way already.
    #[test]
    fn r_while_loading_starts_no_second_load() {
        let mut app = detail_app();
        open_quietly(&mut app);
        app.reload_detail();
        assert!(
            app.rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "no second thread, so no second answer"
        );
    }

    /// The auto-refresh keeps an open detail live: waiting for CI is the
    /// main reason to stay on the Checks section.
    #[test]
    fn the_auto_refresh_reloads_an_open_detail() {
        let mut app = detail_app();
        open_quietly(&mut app);
        app.tx
            .send(detail_answer("web", 233, Ok("Dark mode")))
            .unwrap();
        app.on_tick();
        app.auto_refresh = AutoRefresh::M1;
        app.last_refresh = Instant::now() - Duration::from_secs(90);
        app.on_tick();
        assert!(app.detail.as_ref().unwrap().loading);
        assert!(app.loading, "the list reloads behind the view too");
    }
}
