//! The table columns: what each one displays, in which order, and which ones
//! are shown. One enum per tab; the order/visibility logic is shared.

use crate::config;
use crate::issues::{Issue, linked_prs_label};
use crate::model::{ChecksState, Label, Pr, Run};
use crate::releases::RepoRelease;
use crate::repos::{Repo, RepoState};
use chrono::NaiveDate;
use ratatui::layout::Constraint;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Cell;
use serde::{Deserialize, Serialize};

/// What `ColumnLayout` needs to know about a column, whichever tab it belongs
/// to: the full list, a header label, a width.
/// `'static` is required by `all()`: the type `&'static [Self]` is only
/// well-formed when `Self: 'static`, and the compiler will not infer that for
/// a type parameter — so the bound has to be written down. Putting it on the
/// trait rather than on each `impl` spares every generic consumer
/// (`ColumnLayout<C>`, `column_lines<C>`) from repeating it.
pub trait Column: Copy + PartialEq + 'static {
    fn all() -> &'static [Self];
    fn header(self) -> &'static str;
    fn width(self) -> Constraint;

    /// Whether a layout nobody has customized shows this column. Most do; a
    /// column rarely worth its width starts hidden, one `c` away.
    fn shown_by_default(self) -> bool {
        true
    }
}

/// The columns of the PRs tab.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum PrColumn {
    Status,
    Repo,
    Updated,
    Number,
    Title,
    Author,
    Review,
    Diff,
    Labels,
}

// `Status` first: a fresh install reads the verdict before anything else, as
// on GitHub's own PR list. A saved layout gets it appended last instead (see
// `normalize`), which one move in the columns panel fixes.
const PR_COLUMNS: [PrColumn; 9] = [
    PrColumn::Status,
    PrColumn::Repo,
    PrColumn::Updated,
    PrColumn::Number,
    PrColumn::Title,
    PrColumn::Author,
    PrColumn::Review,
    PrColumn::Diff,
    PrColumn::Labels,
];

impl Column for PrColumn {
    fn all() -> &'static [Self] {
        &PR_COLUMNS
    }

    fn header(self) -> &'static str {
        match self {
            // A word a first look can read, not `St`: three more cells than
            // the glyph needs, taken from the elastic title.
            PrColumn::Status => "State",
            PrColumn::Repo => "Repo",
            PrColumn::Updated => "Updated",
            PrColumn::Number => "#",
            PrColumn::Title => "Title",
            PrColumn::Author => "Author",
            PrColumn::Review => "Review",
            PrColumn::Diff => "+/-",
            PrColumn::Labels => "Labels",
        }
    }

    /// The widths of the former literal array in `render_pr_table`, unchanged.
    fn width(self) -> Constraint {
        match self {
            PrColumn::Status => Constraint::Length(5), // `State`
            PrColumn::Repo => Constraint::Length(16),
            PrColumn::Updated => Constraint::Length(10),
            PrColumn::Number => Constraint::Length(7),
            PrColumn::Title => Constraint::Fill(2), // elastic, 2 shares of the rest
            PrColumn::Author => Constraint::Length(20),
            PrColumn::Review => Constraint::Length(9),
            PrColumn::Diff => Constraint::Length(11),
            PrColumn::Labels => Constraint::Fill(1), // elastic, 1 share of the rest
        }
    }
}

/// Label + color of a run based on (status, conclusion). Used by
/// `RunColumn::cell` below; moved here (from `ui.rs`) because nothing in
/// `ui.rs` calls it anymore — `columns.rs` is its only user.
fn run_look(status: &str, conclusion: &str) -> (&'static str, Style) {
    match (status, conclusion) {
        ("completed", "success") => ("✓ success", Style::new().fg(Color::Green)),
        ("completed", "failure") => ("✗ failure", Style::new().fg(Color::Red)),
        ("completed", "cancelled") => ("cancelled", Style::new().fg(Color::DarkGray)),
        ("completed", "skipped") => ("skipped", Style::new().fg(Color::DarkGray)),
        ("in_progress", _) => ("● running", Style::new().fg(Color::Yellow)),
        ("queued", _) => ("queued", Style::new().fg(Color::Gray)),
        _ => ("-", Style::new().fg(Color::DarkGray)),
    }
}

/// Same idea for a PR's review decision. Used by `PrColumn::cell` above.
fn review_look(decision: &str) -> (&'static str, Style) {
    match decision {
        "APPROVED" => ("approved", Style::new().fg(Color::Green)),
        "CHANGES_REQUESTED" => ("changes", Style::new().fg(Color::Red)),
        "REVIEW_REQUIRED" => ("review", Style::new().fg(Color::Yellow)),
        _ => ("-", Style::new().fg(Color::DarkGray)),
    }
}

/// A PR's one-glyph verdict, shown in the `State` column. The order of the
/// variants IS the precedence `pr_status` applies: the first one that matches
/// wins, so a PR that is several things at once still gets exactly one glyph
/// and the column never jitters horizontally.
#[derive(Clone, Copy, PartialEq, Debug)]
enum PrStatus {
    /// Dormant: the author says it is not ready, so it asks nothing of anyone.
    Draft,
    /// The branch no longer merges: the author must rebase.
    Conflict,
    /// Changes requested or a check failed: the author has work to do.
    Failing,
    /// The checks have not arrived yet (they come after the list), and every
    /// verdict below depends on them. Only changes requested can beat it to
    /// `Failing`: a failed check needs the checks too.
    Checking,
    /// Same place, but the checks could not be read: `…` would promise them.
    Unknown,
    /// A check is queued or running: nothing to do yet but wait.
    Running,
    /// Approved with nothing against it: merge it.
    Ready,
    /// Nothing to report — typically still waiting on a reviewer.
    Idle,
}

/// The verdict for `pr`. A pure function over a `Pr`, so the precedence is
/// testable on its own, without an `App`.
fn pr_status(pr: &Pr) -> PrStatus {
    if pr.is_draft {
        return PrStatus::Draft;
    }
    // A conflicting branch cannot merge whatever CI says. "UNKNOWN" (GitHub
    // has not computed it yet) deliberately falls through.
    if pr.mergeable == "CONFLICTING" {
        return PrStatus::Conflict;
    }
    // Before `Running`: with changes requested, "just wait" would be a lie.
    // Before the checks, too: they would not change the verdict.
    if pr.review_decision == "CHANGES_REQUESTED" {
        return PrStatus::Failing;
    }
    let Some(checks) = pr.checks else {
        return PrStatus::Checking;
    };
    if checks == ChecksState::Unknown {
        return PrStatus::Unknown;
    }
    if checks == ChecksState::Failing {
        return PrStatus::Failing;
    }
    if checks == ChecksState::Running {
        return PrStatus::Running;
    }
    // Only reached once everything above is ruled out, so the tick really
    // means "merge it".
    if pr.review_decision == "APPROVED" {
        return PrStatus::Ready;
    }
    PrStatus::Idle
}

/// Glyph + color of a verdict, same shape as `review_look` and `run_look`.
/// Every glyph is one gh-ui already draws (`·` in the panel hints, `✗` `●`
/// `✓` in `run_look`, `!` is ASCII), so a terminal that runs gh-ui today
/// renders this column too.
fn status_look(status: PrStatus) -> (&'static str, Style) {
    match status {
        PrStatus::Draft => ("·", Style::new().fg(Color::DarkGray)),
        PrStatus::Conflict => ("!", Style::new().fg(Color::Red)),
        PrStatus::Failing => ("✗", Style::new().fg(Color::Red)),
        // The ellipsis of the status line's "Loading…".
        PrStatus::Checking => ("…", Style::new().fg(Color::DarkGray)),
        PrStatus::Unknown => ("?", Style::new().fg(Color::DarkGray)),
        // The Actions tab's running run, glyph and color alike.
        PrStatus::Running => ("●", Style::new().fg(Color::Yellow)),
        PrStatus::Ready => ("✓", Style::new().fg(Color::Green)),
        // Blank on purpose: waiting on a reviewer is the common case, and a
        // glyph on every row would say nothing.
        PrStatus::Idle => (" ", Style::new()),
    }
}

/// The `State` column's legend, one line of the help popup. Next to
/// `status_look` so the two cannot drift apart, and short enough to fit
/// `HELP_WIDTH` after the 12 columns a help row spends on its key. `…`
/// (checks loading) and `?` (checks unreadable) are left out: transient
/// or rare, and the line has no room left. The README lists them.
pub const STATUS_LEGEND: &str = "· draft  ! conflict  ✗ failed  ● running  ✓ ready";

/// How loud a date reads: bold today, plain within 30 days, gray beyond. No
/// white nor light gray: they vanish on a light terminal. An unparsable
/// date stays plain.
fn age_style(timestamp: &str, today: NaiveDate) -> Style {
    let Some(date) = timestamp
        .get(..10)
        .and_then(|d| d.parse::<NaiveDate>().ok())
    else {
        return Style::new();
    };
    match (today - date).num_days() {
        ..=0 => Style::new().bold(),
        1..=30 => Style::new(),
        _ => Style::new().fg(Color::DarkGray),
    }
}

/// The day part of a `gh` timestamp, in its age style. `today` is a
/// parameter so the tests pin it.
fn date_cell_on(timestamp: &str, today: NaiveDate) -> Cell<'static> {
    let day = timestamp.get(..10).unwrap_or("").to_string();
    Cell::from(Span::styled(day, age_style(timestamp, today)))
}

/// Every date column of every table goes through here.
fn date_cell(timestamp: &str) -> Cell<'static> {
    date_cell_on(timestamp, chrono::Local::now().date_naive())
}

/// `"d73a4a"` → `(0xd7, 0x3a, 0x4a)`; `None` for anything else. `get`
/// rather than `[..]`: slicing a non-ASCII string mid-character panics.
fn hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    if hex.len() != 6 {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok();
    Some((byte(0)?, byte(2)?, byte(4)?))
}

/// The dot before a label, in the label's GitHub color. Only the dot: a
/// whole name in a dark color would vanish on a dark terminal (and a light
/// one on a light terminal), and full chips read too loud in a long list.
fn label_dot_style(hex: &str) -> Style {
    match hex_rgb(hex) {
        Some((r, g, b)) => Style::new().fg(Color::Rgb(r, g, b)),
        None => Style::new().fg(Color::DarkGray),
    }
}

/// Labels as `● bug ● api`, truncated to the column width: the PRs and
/// issues tables show them alike.
fn labels_cell(labels: &[Label]) -> Cell<'static> {
    Cell::from(Line::from(label_spans(labels)))
}

/// The spans of `● bug ● api`, each dot in its label's color. Shared by
/// the tables and the detail view, so a label looks the same everywhere.
pub(crate) fn label_spans(labels: &[Label]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled("●", label_dot_style(&label.color)));
        spans.push(Span::raw(format!(" {}", label.name)));
    }
    spans
}

impl PrColumn {
    /// The cell of this column for `pr`. `Cell<'static>`: every cell owns its
    /// `String`, so the row keeps borrowing neither the `Pr` nor the `App`.
    pub fn cell(self, pr: &Pr) -> Cell<'static> {
        match self {
            PrColumn::Status => {
                let (glyph, style) = status_look(pr_status(pr));
                Cell::from(Span::styled(glyph, style))
            }
            PrColumn::Repo => Cell::from(pr.repo.clone()),
            PrColumn::Updated => date_cell(&pr.updated_at),
            PrColumn::Number => Cell::from(format!("#{}", pr.number)),
            // Prefixed with "[D]" and grayed out if it is a draft.
            PrColumn::Title => {
                if pr.is_draft {
                    Cell::from(format!("[D] {}", pr.title)).style(Style::new().fg(Color::DarkGray))
                } else {
                    Cell::from(pr.title.clone())
                }
            }
            PrColumn::Author => Cell::from(format!("@{}", pr.author.login)),
            PrColumn::Review => {
                let (label, style) = review_look(&pr.review_decision);
                Cell::from(Span::styled(label, style))
            }
            PrColumn::Diff => Cell::from(Line::from(vec![
                Span::styled(format!("+{}", pr.additions), Style::new().fg(Color::Green)),
                Span::raw("/"),
                Span::styled(format!("-{}", pr.deletions), Style::new().fg(Color::Red)),
            ])),
            PrColumn::Labels => labels_cell(&pr.labels),
        }
    }
}

/// The columns of the Actions tab.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum RunColumn {
    Repo,
    Created,
    Number,
    Workflow,
    Branch,
    Event,
    Status,
    Title,
}

const RUN_COLUMNS: [RunColumn; 8] = [
    RunColumn::Repo,
    RunColumn::Created,
    RunColumn::Number,
    RunColumn::Workflow,
    RunColumn::Branch,
    RunColumn::Event,
    RunColumn::Status,
    RunColumn::Title,
];

impl Column for RunColumn {
    fn all() -> &'static [Self] {
        &RUN_COLUMNS
    }

    fn header(self) -> &'static str {
        match self {
            RunColumn::Repo => "Repo",
            RunColumn::Created => "Created",
            RunColumn::Number => "#",
            RunColumn::Workflow => "Workflow",
            RunColumn::Branch => "Branch",
            RunColumn::Event => "Event",
            RunColumn::Status => "Status",
            RunColumn::Title => "Title",
        }
    }

    fn width(self) -> Constraint {
        match self {
            RunColumn::Repo => Constraint::Length(16),
            RunColumn::Created => Constraint::Length(10),
            RunColumn::Number => Constraint::Length(7),
            RunColumn::Workflow => Constraint::Length(18),
            RunColumn::Branch => Constraint::Length(22),
            RunColumn::Event => Constraint::Length(12),
            RunColumn::Status => Constraint::Length(11),
            RunColumn::Title => Constraint::Fill(1),
        }
    }
}

impl RunColumn {
    pub fn cell(self, run: &Run) -> Cell<'static> {
        match self {
            RunColumn::Repo => Cell::from(run.repo.clone()),
            RunColumn::Created => date_cell(&run.created_at),
            RunColumn::Number => Cell::from(format!("#{}", run.number)),
            RunColumn::Workflow => Cell::from(run.workflow_name.clone()),
            RunColumn::Branch => Cell::from(run.head_branch.clone()),
            RunColumn::Event => Cell::from(run.event.clone()),
            RunColumn::Status => {
                let (label, style) = run_look(&run.status, &run.conclusion);
                Cell::from(Span::styled(label, style))
            }
            RunColumn::Title => Cell::from(run.display_title.clone()),
        }
    }
}

/// The columns of the Repos tab.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum RepoColumn {
    Tick,
    Repo,
    State,
    Visibility,
    Pushed,
    Description,
}

const REPO_COLUMNS: [RepoColumn; 6] = [
    RepoColumn::Tick,
    RepoColumn::Repo,
    RepoColumn::State,
    RepoColumn::Visibility,
    RepoColumn::Pushed,
    RepoColumn::Description,
];

impl Column for RepoColumn {
    fn all() -> &'static [Self] {
        &REPO_COLUMNS
    }

    fn header(self) -> &'static str {
        match self {
            RepoColumn::Tick => "Tick",
            RepoColumn::Repo => "Repo",
            RepoColumn::State => "State",
            RepoColumn::Visibility => "Visibility",
            RepoColumn::Pushed => "Pushed",
            RepoColumn::Description => "Description",
        }
    }

    fn width(self) -> Constraint {
        match self {
            RepoColumn::Tick => Constraint::Length(4),
            RepoColumn::Repo => Constraint::Length(40),
            RepoColumn::State => Constraint::Length(26),
            RepoColumn::Visibility => Constraint::Length(10),
            RepoColumn::Pushed => Constraint::Length(10),
            RepoColumn::Description => Constraint::Fill(1),
        }
    }
}

/// Label + color of a repo's state. A clonable row reads blank: its tick
/// box already says it can be cloned.
fn repo_state_look(state: &RepoState) -> (String, Style) {
    match state {
        RepoState::Clonable => (String::new(), Style::new()),
        RepoState::Cloned => ("✓ cloned".to_string(), Style::new().fg(Color::Green)),
        RepoState::NameTaken(origin) => (
            format!("name taken → {}", origin.as_deref().unwrap_or("?")),
            Style::new().fg(Color::Yellow),
        ),
        RepoState::FolderTaken => (
            "folder taken (not a repo)".to_string(),
            Style::new().fg(Color::Yellow),
        ),
        RepoState::Queued => ("queued".to_string(), Style::new().fg(Color::Gray)),
        RepoState::Cloning => ("cloning…".to_string(), Style::new().fg(Color::Yellow)),
        RepoState::Failed(_) => ("✗ failed".to_string(), Style::new().fg(Color::Red)),
    }
}

/// An archived or forked repo is rarely the one wanted: its whole row fades.
/// `dim` rather than a gray: the cells keep their own colors, only softer.
pub fn repo_row_style(repo: &Repo) -> Style {
    if repo.is_archived || repo.is_fork {
        Style::new().dim()
    } else {
        Style::new()
    }
}

/// `public` green, `private` yellow, `internal` cyan (not blue: the ANSI
/// blue barely reads on a black background).
fn visibility_look(visibility: &str) -> (String, Style) {
    let color = match visibility {
        "PUBLIC" => Color::Green,
        "PRIVATE" => Color::Yellow,
        "INTERNAL" => Color::Cyan,
        _ => Color::Reset,
    };
    (visibility.to_lowercase(), Style::new().fg(color))
}

impl RepoColumn {
    /// `state` and `ticked` come from the tab, not from the repo: the same
    /// repo reads differently depending on the folder and the batch.
    pub fn cell(self, repo: &Repo, state: &RepoState, ticked: bool) -> Cell<'static> {
        match self {
            RepoColumn::Tick => match state {
                RepoState::Clonable | RepoState::Failed(_) => {
                    Cell::from(if ticked { "[x]" } else { "[ ]" })
                }
                _ => Cell::from(""),
            },
            // Marked like a draft PR's `[D]`: the dimmed row says "less
            // relevant", the suffix says why.
            RepoColumn::Repo => Cell::from(match (repo.is_archived, repo.is_fork) {
                (true, _) => format!("{} [A]", repo.name_with_owner),
                (_, true) => format!("{} [F]", repo.name_with_owner),
                _ => repo.name_with_owner.clone(),
            }),
            RepoColumn::State => {
                let (label, style) = repo_state_look(state);
                Cell::from(Span::styled(label, style))
            }
            RepoColumn::Visibility => {
                let (label, style) = visibility_look(&repo.visibility);
                Cell::from(Span::styled(label, style))
            }
            // Never pushed to: blank.
            RepoColumn::Pushed => repo
                .pushed_at
                .as_deref()
                .map_or_else(|| Cell::from(String::new()), date_cell),
            RepoColumn::Description => match state {
                // Why the clone failed. The status line says it too, but the
                // next step of the batch overwrites it within the same tick:
                // the row is where the reason stays.
                RepoState::Failed(message) => Cell::from(Span::styled(
                    format!("✗ {message}"),
                    Style::new().fg(Color::Red),
                )),
                _ => Cell::from(Span::styled(
                    repo.description.clone().unwrap_or_default(),
                    Style::new().fg(Color::DarkGray),
                )),
            },
        }
    }
}

/// The columns of the Issues tab.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum IssueColumn {
    Repo,
    Number,
    Updated,
    Title,
    Author,
    Assignees,
    Labels,
    Prs,
    Created,
}

const ISSUE_COLUMNS: [IssueColumn; 9] = [
    IssueColumn::Repo,
    IssueColumn::Number,
    IssueColumn::Updated,
    IssueColumn::Title,
    IssueColumn::Author,
    IssueColumn::Assignees,
    IssueColumn::Labels,
    IssueColumn::Prs,
    IssueColumn::Created,
];

impl Column for IssueColumn {
    fn all() -> &'static [Self] {
        &ISSUE_COLUMNS
    }

    fn header(self) -> &'static str {
        match self {
            IssueColumn::Repo => "Repo",
            IssueColumn::Number => "#",
            IssueColumn::Updated => "Updated",
            IssueColumn::Title => "Title",
            IssueColumn::Author => "Author",
            IssueColumn::Assignees => "Assignees",
            IssueColumn::Labels => "Labels",
            IssueColumn::Prs => "PRs",
            IssueColumn::Created => "Created",
        }
    }

    fn width(self) -> Constraint {
        match self {
            IssueColumn::Repo => Constraint::Length(16),
            IssueColumn::Number => Constraint::Length(7),
            IssueColumn::Updated => Constraint::Length(10),
            // The title is what an issue is read by: 3 shares of the rest.
            IssueColumn::Title => Constraint::Fill(3),
            // 16, not the PRs' 20: logins rarely run longer, and the
            // four columns go to the title and the labels.
            IssueColumn::Author => Constraint::Length(16),
            // As wide as Author: a long second login may be cut.
            IssueColumn::Assignees => Constraint::Length(16),
            IssueColumn::Labels => Constraint::Fill(1), // elastic, 1 share of the rest
            // `#12345` and `3 PRs` fit; a rare `owner/name#12` is cut.
            IssueColumn::Prs => Constraint::Length(10),
            IssueColumn::Created => Constraint::Length(10),
        }
    }

    /// `Updated` already orders the table; the creation date is there for
    /// whoever wants it.
    fn shown_by_default(self) -> bool {
        self != IssueColumn::Created
    }
}

impl IssueColumn {
    /// The cell of this column for `issue`; owned, as the other tables'.
    pub fn cell(self, issue: &Issue) -> Cell<'static> {
        match self {
            IssueColumn::Repo => Cell::from(issue.repo.clone()),
            IssueColumn::Number => Cell::from(format!("#{}", issue.number)),
            IssueColumn::Updated => date_cell(&issue.updated_at),
            IssueColumn::Title => Cell::from(issue.title.clone()),
            IssueColumn::Author => Cell::from(format!("@{}", issue.author.login)),
            // Nobody on it: a gray `-`, as a PR's missing review decision.
            IssueColumn::Assignees if issue.assignees.is_empty() => {
                Cell::from(Span::styled("-", Style::new().fg(Color::DarkGray)))
            }
            IssueColumn::Assignees => Cell::from(
                issue
                    .assignees
                    .iter()
                    .map(|a| format!("@{}", a.login))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            IssueColumn::Labels => labels_cell(&issue.labels),
            // Green when a PR is on the way: the issue is being worked on.
            IssueColumn::Prs => match linked_prs_label(issue) {
                label if label.is_empty() => Cell::from(label),
                label => Cell::from(Span::styled(label, Style::new().fg(Color::Green))),
            },
            IssueColumn::Created => date_cell(&issue.created_at),
        }
    }
}

/// The columns of the Releases tab.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseColumn {
    Repo,
    Tag,
    Name,
    Published,
    Unreleased,
}

const RELEASE_COLUMNS: [ReleaseColumn; 5] = [
    ReleaseColumn::Repo,
    ReleaseColumn::Tag,
    ReleaseColumn::Name,
    ReleaseColumn::Published,
    ReleaseColumn::Unreleased,
];

impl Column for ReleaseColumn {
    fn all() -> &'static [Self] {
        &RELEASE_COLUMNS
    }

    fn header(self) -> &'static str {
        match self {
            ReleaseColumn::Repo => "Repo",
            ReleaseColumn::Tag => "Tag",
            ReleaseColumn::Name => "Name",
            ReleaseColumn::Published => "Published",
            ReleaseColumn::Unreleased => "Unreleased",
        }
    }

    fn width(self) -> Constraint {
        match self {
            ReleaseColumn::Repo => Constraint::Length(16),
            // `v12.3.0-rc.10 [P]` fits; a longer tag is cut.
            ReleaseColumn::Tag => Constraint::Length(20),
            ReleaseColumn::Name => Constraint::Fill(1),
            ReleaseColumn::Published => Constraint::Length(10),
            // As wide as its header.
            ReleaseColumn::Unreleased => Constraint::Length(10),
        }
    }
}

/// A repo that never released fades out whole: it stays listed, since
/// seeing it is the point, but reads as "nothing here".
pub fn release_row_style(row: &RepoRelease) -> Style {
    match row.release {
        Some(_) => Style::new(),
        None => Style::new().fg(Color::DarkGray),
    }
}

/// The Unreleased count: yellow when commits wait for a release, gray at
/// zero, and a gray `?` when the local clone cannot tell (tag not fetched,
/// no `origin/HEAD`) — unknown must not read as "nothing to ship".
fn unreleased_look(count: Option<u64>) -> (String, Style) {
    match count {
        Some(0) => ("0".to_string(), Style::new().fg(Color::DarkGray)),
        Some(n) => (n.to_string(), Style::new().fg(Color::Yellow)),
        None => ("?".to_string(), Style::new().fg(Color::DarkGray)),
    }
}

impl ReleaseColumn {
    /// The cell of this column for `row`; owned, as the other tables'.
    pub fn cell(self, row: &RepoRelease) -> Cell<'static> {
        let Some(release) = &row.release else {
            // No release: the tag's cell says so, the others stay blank.
            return Cell::from(match self {
                ReleaseColumn::Repo => row.repo.clone(),
                ReleaseColumn::Tag => "no release".to_string(),
                _ => String::new(),
            });
        };
        match self {
            ReleaseColumn::Repo => Cell::from(row.repo.clone()),
            // Marked like an archived repo's `[A]`.
            ReleaseColumn::Tag if release.is_prerelease => {
                Cell::from(format!("{} [P]", release.tag_name))
            }
            ReleaseColumn::Tag => Cell::from(release.tag_name.clone()),
            ReleaseColumn::Name => Cell::from(release.name.clone()),
            ReleaseColumn::Published => release
                .published_at
                .as_deref()
                .map_or_else(|| Cell::from(String::new()), date_cell),
            ReleaseColumn::Unreleased => {
                let (label, style) = unreleased_look(row.unreleased);
                Cell::from(Span::styled(label, style))
            }
        }
    }
}

/// One column and whether it is shown. The ORDER of the entries in
/// `ColumnLayout` is the order of the table: no second collection to keep in
/// sync with this one.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct ColumnEntry<C> {
    pub column: C,
    pub visible: bool,
}

/// The layout of one table: every column, in display order.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct ColumnLayout<C> {
    // A plain `#[serde(default)]` would make serde's derive add a `C: Default`
    // bound on every impl (it can't see that `Vec<T>: Default` needs no bound
    // on `T`), which would ripple out to `PrColumn`/`RunColumn` for no reason.
    // Naming the function sidesteps that: serde just calls it, generically.
    #[serde(default = "Vec::new")]
    pub entries: Vec<ColumnEntry<C>>,
}

// Written by hand rather than derived: `derive(Default)` would need
// `Vec::default()` (empty), whereas the default layout is "every column in the
// order of `C::all()`, shown unless `shown_by_default` says otherwise".
impl<C: Column> Default for ColumnLayout<C> {
    fn default() -> Self {
        Self {
            entries: C::all()
                .iter()
                .map(|&column| ColumnEntry {
                    column,
                    visible: column.shown_by_default(),
                })
                .collect(),
        }
    }
}

impl<C: Column> ColumnLayout<C> {
    /// Makes a layout read from disk usable again: drops duplicates, then
    /// appends (at the end, as they would be by default) every column the file did not mention.
    /// This is what makes a config written today survive a future new column.
    pub fn normalize(&mut self) {
        let mut seen: Vec<C> = Vec::new();
        self.entries.retain(|entry| {
            if seen.contains(&entry.column) {
                false
            } else {
                seen.push(entry.column);
                true
            }
        });

        for &column in C::all() {
            if !seen.contains(&column) {
                self.entries.push(ColumnEntry {
                    column,
                    visible: column.shown_by_default(),
                });
            }
        }
    }

    /// The shown columns, in display order.
    pub fn visible(&self) -> impl Iterator<Item = C> + '_ {
        self.entries.iter().filter(|e| e.visible).map(|e| e.column)
    }

    pub fn visible_count(&self) -> usize {
        self.entries.iter().filter(|e| e.visible).count()
    }

    /// Moves the entry at `i` one step towards the LEFT of the table (up in the
    /// panel). Returns its new index: the caller moves its cursor with it, so
    /// several moves can be chained.
    pub fn move_up(&mut self, i: usize) -> usize {
        if i == 0 || i >= self.entries.len() {
            return i;
        }
        self.entries.swap(i, i - 1);
        i - 1
    }

    /// Same, towards the RIGHT of the table.
    pub fn move_down(&mut self, i: usize) -> usize {
        if i + 1 >= self.entries.len() {
            return i;
        }
        self.entries.swap(i, i + 1);
        i + 1
    }

    /// Shows/hides the column at `i`, EXCEPT when it is the last visible one:
    /// a table with no column at all is not a state we let the user reach.
    pub fn toggle(&mut self, i: usize) {
        // Destructured copy: reading `visible` here rather than holding a
        // borrow of `self.entries` lets us call `visible_count()` next.
        let Some(&ColumnEntry { visible, .. }) = self.entries.get(i) else {
            return;
        };
        if visible && self.visible_count() == 1 {
            return;
        }
        self.entries[i].visible = !visible;
    }
}

/// The layout of every table, as persisted. Its own file, next to
/// `filters.json` but separate from it: two independent settings, two files.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Columns {
    pub prs: ColumnLayout<PrColumn>,
    pub runs: ColumnLayout<RunColumn>,
    pub repos: ColumnLayout<RepoColumn>,
    pub issues: ColumnLayout<IssueColumn>,
    pub releases: ColumnLayout<ReleaseColumn>,
}

impl Columns {
    /// Parses the config's contents. Split out of `load` so the behaviour that
    /// matters — parse, then normalize layouts — is testable without
    /// touching the filesystem. An unreadable or malformed file yields the
    /// defaults, like `FilterMemory::load` does.
    fn from_json(content: &str) -> Self {
        let mut columns: Self = serde_json::from_str(content).unwrap_or_default();
        // Every normalize call is unconditional: they run even when the file
        // exactly matches our current defaults, so that old configs written
        // before new columns were added still yield complete layouts. If the
        // file already contains all columns in the right order, normalize is
        // fast; if it's partial, normalize fills the gaps.
        columns.prs.normalize();
        columns.runs.normalize();
        columns.repos.normalize();
        columns.issues.normalize();
        columns.releases.normalize();
        columns
    }

    /// Reloads the layout, falling back to the defaults if the file is
    /// missing or unreadable — the same lenient behaviour as `FilterMemory::load`.
    /// Always normalized, so a partial or outdated file still yields a
    /// complete layout.
    pub fn load() -> Self {
        let Some(path) = config::path("columns.json") else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(content) => Self::from_json(&content),
            Err(_) => Self::default(),
        }
    }

    /// Saves the layout as JSON (silent on failure).
    pub fn save(&self) {
        let Some(path) = config::path("columns.json") else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(&path, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PrChecks;

    #[test]
    fn every_header_starts_with_a_capital() {
        let headers = PR_COLUMNS
            .iter()
            .map(|c| c.header())
            .chain(RUN_COLUMNS.iter().map(|c| c.header()))
            .chain(REPO_COLUMNS.iter().map(|c| c.header()))
            .chain(ISSUE_COLUMNS.iter().map(|c| c.header()))
            .chain(RELEASE_COLUMNS.iter().map(|c| c.header()));
        for header in headers {
            let first = header.chars().next().expect("a non-empty header");
            // `#` and `+/-` are symbols: nothing to capitalize.
            assert!(
                !first.is_lowercase(),
                "{header:?} should start with a capital"
            );
        }
    }

    /// A `Pr` built from JSON with `extra` spliced in as its last field, so
    /// each test only spells out the part it is about. Its checks are read
    /// from the same JSON's `statusCheckRollup` (none when absent, like a
    /// repo without CI), as if both requests of a load had landed.
    fn pr_with(extra: &str) -> Pr {
        let json = format!(
            r#"{{
                "number": 42, "title": "fixes a bug", "author": {{"login": "moi"}},
                "isDraft": false, "url": "u", "updatedAt": "2026-01-02T03:04:05Z",
                "additions": 7, "deletions": 3, "labels": [{{"name": "bug"}}],
                "headRefName": "feature/x", {extra}
            }}"#
        );
        let mut pr: Pr = serde_json::from_str(&json).unwrap();
        let checks: PrChecks = serde_json::from_str(&json).unwrap();
        pr.checks = Some(checks.state());
        pr
    }

    fn sample_pr() -> Pr {
        pr_with(r#""mergeable": "MERGEABLE""#)
    }

    #[test]
    fn each_pr_cell_renders_its_own_column() {
        let pr = sample_pr();

        assert_eq!(PrColumn::Number.cell(&pr), Cell::from("#42".to_string()));
        assert_eq!(PrColumn::Author.cell(&pr), Cell::from("@moi".to_string()));
        // Only the date part of the timestamp.
        assert_eq!(PrColumn::Updated.cell(&pr), date_cell(&pr.updated_at));
    }

    #[test]
    fn a_draft_title_is_prefixed() {
        let mut pr = sample_pr();
        pr.is_draft = true;

        let cell = PrColumn::Title.cell(&pr);

        assert_eq!(
            cell,
            Cell::from("[D] fixes a bug".to_string()).style(Style::new().fg(Color::DarkGray))
        );
    }

    fn day(date: &str) -> NaiveDate {
        date.parse().unwrap()
    }

    #[test]
    fn a_date_fades_with_age() {
        let today = day("2026-09-27");
        let style = |at: &str| age_style(at, today);

        assert_eq!(style("2026-09-27T08:00:00Z"), Style::new().bold());
        assert_eq!(style("2026-09-26T23:00:00Z"), Style::new());
        assert_eq!(style("2026-08-28T00:00:00Z"), Style::new()); // 30 days
        assert_eq!(
            style("2026-08-27T00:00:00Z"),
            Style::new().fg(Color::DarkGray)
        );
        assert_eq!(style("not a date"), Style::new());
    }

    #[test]
    fn a_date_cell_shows_the_day_in_its_age_style() {
        let today = day("2026-09-27");

        assert_eq!(
            date_cell_on("2026-01-02T03:04:05Z", today),
            Cell::from(Span::styled("2026-01-02", Style::new().fg(Color::DarkGray)))
        );
    }

    #[test]
    fn every_date_column_goes_through_the_age_style() {
        // Old dates only: they read gray whatever today is. A recent one
        // reads plain, and a plain span equals an unstyled cell, so a column
        // that skipped `date_cell` would still pass.
        let old = "2020-01-02T03:04:05Z";
        let gray = Cell::from(Span::styled("2020-01-02", Style::new().fg(Color::DarkGray)));
        let mut pr = sample_pr();
        pr.updated_at = old.to_string();
        let mut run: Run = serde_json::from_str(
            r#"{
                "workflowName": "CI", "displayTitle": "t", "headBranch": "b",
                "status": "queued", "event": "push",
                "createdAt": "", "number": 7, "url": "u"
            }"#,
        )
        .unwrap();
        run.created_at = old.to_string();
        let mut repo = crate::repos::sample_repo("acme/api");
        repo.pushed_at = Some(old.to_string());
        let mut issue = crate::issues::sample_issue("api", 7, old);
        issue.created_at = old.to_string();
        let release = crate::releases::sample_row("api", Some(old));

        assert_eq!(PrColumn::Updated.cell(&pr), gray);
        assert_eq!(RunColumn::Created.cell(&run), gray);
        assert_eq!(
            RepoColumn::Pushed.cell(&repo, &RepoState::Clonable, false),
            gray
        );
        assert_eq!(IssueColumn::Updated.cell(&issue), gray);
        assert_eq!(IssueColumn::Created.cell(&issue), gray);
        assert_eq!(ReleaseColumn::Published.cell(&release), gray);
    }

    fn label(name: &str, color: &str) -> Label {
        Label {
            name: name.to_string(),
            color: color.to_string(),
        }
    }

    #[test]
    fn a_label_dot_takes_the_label_color() {
        assert_eq!(
            label_dot_style("d73a4a"),
            Style::new().fg(Color::Rgb(0xd7, 0x3a, 0x4a))
        );
    }

    #[test]
    fn an_unreadable_label_color_falls_back_to_gray() {
        for color in ["", "zzzzzz", "fff", "é1b2c3"] {
            assert_eq!(
                label_dot_style(color),
                Style::new().fg(Color::DarkGray),
                "{color:?}"
            );
        }
    }

    #[test]
    fn a_label_is_a_colored_dot_then_its_plain_name() {
        let labels = [label("bug", "d73a4a"), label("api", "fbca04")];

        assert_eq!(
            labels_cell(&labels),
            Cell::from(Line::from(vec![
                Span::styled("●", label_dot_style("d73a4a")),
                Span::raw(" bug"),
                Span::raw(" "),
                Span::styled("●", label_dot_style("fbca04")),
                Span::raw(" api"),
            ]))
        );
    }

    #[test]
    fn a_run_cell_renders_its_own_column() {
        let run: Run = serde_json::from_str(
            r#"{
                "workflowName": "CI", "displayTitle": "fixes a bug",
                "headBranch": "feature/x", "status": "in_progress",
                "event": "push", "createdAt": "2026-01-02T03:04:05Z",
                "number": 7, "url": "u"
            }"#,
        )
        .unwrap();

        assert_eq!(RunColumn::Workflow.cell(&run), Cell::from("CI".to_string()));
        assert_eq!(
            RunColumn::Branch.cell(&run),
            Cell::from("feature/x".to_string())
        );
    }

    #[test]
    fn default_layout_shows_every_column_in_order() {
        let layout = ColumnLayout::<PrColumn>::default();
        assert_eq!(
            layout.visible().collect::<Vec<_>>(),
            PrColumn::all().to_vec()
        );
        assert_eq!(layout.visible_count(), PrColumn::all().len());
    }

    #[test]
    fn normalize_appends_a_missing_column_at_the_end_visible() {
        // A config file written before the other columns existed.
        let mut layout = ColumnLayout {
            entries: vec![ColumnEntry {
                column: PrColumn::Title,
                visible: true,
            }],
        };
        layout.normalize();

        assert_eq!(layout.entries[0].column, PrColumn::Title);
        assert_eq!(layout.entries.len(), PrColumn::all().len());
        assert!(layout.entries[1..].iter().all(|e| e.visible));
    }

    #[test]
    fn normalize_drops_a_duplicated_column_keeping_the_first() {
        let mut layout = ColumnLayout {
            entries: vec![
                ColumnEntry {
                    column: PrColumn::Title,
                    visible: false,
                },
                ColumnEntry {
                    column: PrColumn::Title,
                    visible: true,
                },
            ],
        };
        layout.normalize();

        let titles = layout
            .entries
            .iter()
            .filter(|e| e.column == PrColumn::Title)
            .count();
        assert_eq!(titles, 1);
        assert!(!layout.entries[0].visible, "the first occurrence wins");
    }

    #[test]
    fn run_columns_have_their_own_list() {
        let layout = ColumnLayout::<RunColumn>::default();
        assert_eq!(layout.visible().next(), Some(RunColumn::Repo));
        assert_eq!(layout.visible_count(), 8);
    }

    #[test]
    fn move_down_swaps_with_the_next_column_and_returns_its_new_index() {
        let mut layout = ColumnLayout::<PrColumn>::default();

        assert_eq!(layout.move_down(0), 1);
        let order: Vec<_> = layout.visible().collect();
        assert_eq!(order[0], PrColumn::Repo);
        assert_eq!(order[1], PrColumn::Status);
    }

    #[test]
    fn move_up_swaps_with_the_previous_column() {
        let mut layout = ColumnLayout::<PrColumn>::default();

        // Index 3 is `Number`; moving it up puts it where `Updated` was.
        assert_eq!(layout.move_up(3), 2);
        let order: Vec<_> = layout.visible().collect();
        assert_eq!(order[2], PrColumn::Number);
        assert_eq!(order[3], PrColumn::Updated);
    }

    #[test]
    fn moving_past_either_end_is_a_no_op() {
        let mut layout = ColumnLayout::<PrColumn>::default();
        let before = layout.clone();
        let last = layout.entries.len() - 1;

        assert_eq!(layout.move_up(0), 0);
        assert_eq!(layout.move_down(last), last);
        assert_eq!(layout, before);
    }

    #[test]
    fn toggle_hides_then_shows_a_column_again() {
        let mut layout = ColumnLayout::<PrColumn>::default();

        layout.toggle(8); // labels
        assert_eq!(layout.visible_count(), 8);
        assert!(!layout.visible().any(|c| c == PrColumn::Labels));

        layout.toggle(8);
        assert_eq!(layout.visible_count(), 9);
    }

    #[test]
    fn the_last_visible_column_cannot_be_hidden() {
        let mut layout = ColumnLayout::<PrColumn>::default();
        for i in 1..layout.entries.len() {
            layout.toggle(i);
        }
        assert_eq!(layout.visible_count(), 1);

        layout.toggle(0);

        assert_eq!(layout.visible_count(), 1, "hiding the last one is refused");
    }

    #[test]
    fn an_out_of_range_index_is_ignored() {
        let mut layout = ColumnLayout::<PrColumn>::default();
        let before = layout.clone();

        layout.toggle(99);
        assert_eq!(layout.move_down(99), 99);

        assert_eq!(layout, before);
    }

    #[test]
    fn a_column_is_stored_under_its_snake_case_name() {
        // Guards the on-disk format: renaming a variant would break configs.
        let entry = ColumnEntry {
            column: PrColumn::Updated,
            visible: false,
        };
        let json = serde_json::to_string(&entry).unwrap();

        assert_eq!(json, r#"{"column":"updated","visible":false}"#);
    }

    #[test]
    fn a_layout_survives_a_json_round_trip() {
        let mut columns = Columns::default();
        columns.prs.move_down(0);
        columns.prs.toggle(7);
        columns.runs.toggle(4);

        let json = serde_json::to_string_pretty(&columns).unwrap();
        let back: Columns = serde_json::from_str(&json).unwrap();

        assert_eq!(back, columns);
    }

    #[test]
    fn a_default_columns_holds_both_tabs_complete() {
        let columns = Columns::default();

        assert_eq!(columns.prs.entries.len(), PrColumn::all().len());
        assert_eq!(columns.runs.entries.len(), RunColumn::all().len());
        assert_eq!(columns.repos.entries.len(), RepoColumn::all().len());
    }

    #[test]
    fn loading_a_partial_config_normalizes_both_tabs() {
        // "prs" is missing columns (the rest must be appended), and "runs" has
        // a duplicated entry (must be deduplicated). `#[serde(default)]` alone
        // would let a missing "runs" key sneak through as an already-complete
        // default layout without ever calling `normalize`; a duplicate can only
        // be fixed by `normalize`, so this pins that call for both tabs.
        let columns = Columns::from_json(
            r#"{
                "prs":{"entries":[{"column":"title","visible":true}]},
                "runs":{"entries":[
                    {"column":"repo","visible":true},
                    {"column":"repo","visible":true}
                ]}
            }"#,
        );

        assert_eq!(columns.prs.entries[0].column, PrColumn::Title);
        assert_eq!(columns.prs.entries.len(), PrColumn::all().len());
        // The duplicated "repo" entry is deduplicated, then the rest of the
        // columns are appended: this only happens through `normalize`.
        assert_eq!(columns.runs.entries.len(), RunColumn::all().len());
    }

    #[test]
    fn a_malformed_config_falls_back_to_the_defaults() {
        let columns = Columns::from_json("{ not json");

        assert_eq!(columns, Columns::default());
    }

    #[test]
    fn an_entries_less_layout_self_heals_through_normalize() {
        // A hand-edited file dropping "entries" entirely is a likely typo
        // (e.g. clearing a tab's layout to "reset" it): `entries` needs its
        // own `#[serde(default)]` so this doesn't fail the whole file and
        // reset BOTH tabs to their defaults.
        let columns = Columns::from_json(r#"{"prs":{}}"#);

        assert_eq!(columns.prs.entries.len(), PrColumn::all().len());
        assert_eq!(
            columns.prs.visible().collect::<Vec<_>>(),
            PrColumn::all().to_vec()
        );
        // "runs" is entirely absent too: still a complete, normalized layout.
        assert_eq!(columns.runs.entries.len(), RunColumn::all().len());
    }

    #[test]
    fn run_look_colors() {
        assert_eq!(run_look("completed", "success").0, "✓ success");
        assert_eq!(run_look("completed", "failure").0, "✗ failure");
        assert_eq!(run_look("completed", "cancelled").0, "cancelled");
        assert_eq!(run_look("in_progress", "").0, "● running");
        assert_eq!(run_look("queued", "").0, "queued");
    }

    /// A draft is the author saying "not yet": it asks nothing of anyone, so
    /// it stays quiet even when its review decision is bad news.
    #[test]
    fn a_draft_outranks_every_other_state() {
        let mut pr = sample_pr();
        pr.is_draft = true;
        pr.review_decision = "CHANGES_REQUESTED".to_string();

        assert_eq!(pr_status(&pr), PrStatus::Draft);
    }

    #[test]
    fn changes_requested_reads_as_failing_and_approved_as_ready() {
        let mut pr = sample_pr();

        pr.review_decision = "CHANGES_REQUESTED".to_string();
        assert_eq!(pr_status(&pr), PrStatus::Failing);

        pr.review_decision = "APPROVED".to_string();
        assert_eq!(pr_status(&pr), PrStatus::Ready);
    }

    /// The common case. The column stays blank so the eye is only drawn by
    /// the rows that have something to say.
    #[test]
    fn a_pr_waiting_on_a_reviewer_is_idle_and_draws_nothing() {
        let mut pr = sample_pr();
        pr.review_decision = "REVIEW_REQUIRED".to_string();

        assert_eq!(pr_status(&pr), PrStatus::Idle);
        assert_eq!(status_look(PrStatus::Idle).0, " ");
    }

    /// The column is 2 cells wide: a glyph of several characters would be
    /// clipped and would break the table's alignment.
    #[test]
    fn every_status_glyph_is_a_single_character() {
        for status in [
            PrStatus::Draft,
            PrStatus::Conflict,
            PrStatus::Failing,
            PrStatus::Checking,
            PrStatus::Unknown,
            PrStatus::Running,
            PrStatus::Ready,
            PrStatus::Idle,
        ] {
            let (glyph, _) = status_look(status);
            assert_eq!(
                glyph.chars().count(),
                1,
                "{status:?} draws {glyph:?}, which is not one character"
            );
        }
    }

    /// A conflicting branch cannot merge whatever CI says, and the work it
    /// needs (a rebase) is not the work a red build needs. Red like a
    /// failure: both are the author's to fix, the shape tells them apart.
    #[test]
    fn a_conflict_outranks_a_failing_build() {
        let pr = pr_with(
            r#""mergeable": "CONFLICTING",
               "statusCheckRollup": [{"status": "COMPLETED", "conclusion": "FAILURE"}]"#,
        );

        assert_eq!(pr_status(&pr), PrStatus::Conflict);
        assert_eq!(
            status_look(PrStatus::Conflict),
            ("!", Style::new().fg(Color::Red))
        );
    }

    /// GitHub computes mergeability lazily: "UNKNOWN" means "not yet",
    /// never "broken".
    #[test]
    fn an_unknown_mergeability_is_not_a_conflict() {
        let pr = pr_with(r#""mergeable": "UNKNOWN""#);

        assert_eq!(pr_status(&pr), PrStatus::Idle);
    }

    #[test]
    fn a_failing_build_reads_as_failing() {
        let pr = pr_with(
            r#""mergeable": "MERGEABLE",
               "statusCheckRollup": [{"status": "COMPLETED", "conclusion": "FAILURE"}]"#,
        );

        assert_eq!(pr_status(&pr), PrStatus::Failing);
    }

    /// The same glyph and color as a running workflow on the Actions tab,
    /// so the two tabs speak one language.
    #[test]
    fn a_running_build_reads_as_running_like_on_the_actions_tab() {
        let pr = pr_with(
            r#""mergeable": "MERGEABLE",
               "statusCheckRollup": [{"status": "IN_PROGRESS", "conclusion": ""}]"#,
        );
        let (run_label, run_style) = run_look("in_progress", "");

        assert_eq!(pr_status(&pr), PrStatus::Running);
        let (glyph, style) = status_look(PrStatus::Running);
        assert!(run_label.starts_with(glyph), "{run_label:?} vs {glyph:?}");
        assert_eq!(style, run_style);
    }

    /// "Just wait" would be a lie: the author already has work to do.
    #[test]
    fn changes_requested_beats_a_build_still_running() {
        let pr = pr_with(
            r#""reviewDecision": "CHANGES_REQUESTED",
               "statusCheckRollup": [{"status": "IN_PROGRESS", "conclusion": ""}]"#,
        );

        assert_eq!(pr_status(&pr), PrStatus::Failing);
    }

    /// The tick only shows once nothing is failing nor running: it means
    /// "merge it".
    #[test]
    fn an_approved_pr_waits_for_its_build_before_it_reads_ready() {
        let running = pr_with(
            r#""reviewDecision": "APPROVED",
               "statusCheckRollup": [{"status": "QUEUED", "conclusion": ""}]"#,
        );
        let green = pr_with(
            r#""reviewDecision": "APPROVED", "mergeable": "MERGEABLE",
               "statusCheckRollup": [{"status": "COMPLETED", "conclusion": "SUCCESS"}]"#,
        );

        assert_eq!(pr_status(&running), PrStatus::Running);
        assert_eq!(pr_status(&green), PrStatus::Ready);
    }

    /// Until its checks arrive, a PR cannot read ready, running nor failed
    /// on CI: it waits. What needs no checks still shows at once.
    #[test]
    fn a_pr_whose_checks_are_loading_reads_checking() {
        let mut approved = pr_with(r#""reviewDecision": "APPROVED""#);
        let mut changes = pr_with(r#""reviewDecision": "CHANGES_REQUESTED""#);
        let mut conflict = pr_with(r#""mergeable": "CONFLICTING""#);
        for pr in [&mut approved, &mut changes, &mut conflict] {
            pr.checks = None;
        }

        assert_eq!(pr_status(&approved), PrStatus::Checking);
        assert_eq!(pr_status(&changes), PrStatus::Failing);
        assert_eq!(pr_status(&conflict), PrStatus::Conflict);
    }

    /// No checks at all is no reason to withhold the green tick.
    #[test]
    fn approved_in_a_repo_without_ci_is_still_ready() {
        let pr = pr_with(r#""reviewDecision": "APPROVED""#);

        assert_eq!(pr_status(&pr), PrStatus::Ready);
    }

    /// The legend and `status_look` sit side by side; this is what actually
    /// holds them together. `Idle` draws a space: nothing to explain.
    /// `Checking` and `Unknown` are left out on purpose (see `STATUS_LEGEND`).
    #[test]
    fn the_legend_names_every_glyph_the_column_can_draw() {
        for status in [
            PrStatus::Draft,
            PrStatus::Conflict,
            PrStatus::Failing,
            PrStatus::Running,
            PrStatus::Ready,
        ] {
            let (glyph, _) = status_look(status);
            assert!(
                STATUS_LEGEND.contains(glyph),
                "{status:?} draws {glyph:?}, which the legend does not name"
            );
        }
    }

    #[test]
    fn the_status_cell_renders_the_verdicts_glyph() {
        let mut pr = sample_pr();
        pr.review_decision = "APPROVED".to_string();

        assert_eq!(
            PrColumn::Status.cell(&pr),
            Cell::from(Span::styled("✓", Style::new().fg(Color::Green)))
        );
    }

    /// Guards the on-disk format, like the `updated` case above.
    #[test]
    fn the_status_column_is_stored_under_its_snake_case_name() {
        let entry = ColumnEntry {
            column: PrColumn::Status,
            visible: true,
        };
        let json = serde_json::to_string(&entry).unwrap();

        assert_eq!(json, r#"{"column":"status","visible":true}"#);
    }

    /// A fresh install sees the verdict first, where GitHub's own PR list
    /// puts it.
    #[test]
    fn a_fresh_pr_layout_opens_on_the_status_column() {
        let layout = ColumnLayout::<PrColumn>::default();
        assert_eq!(layout.visible().next(), Some(PrColumn::Status));
    }

    /// A word, not `St`: the header is what tells a first look what the
    /// glyphs are, and the columns panel lists the column by it. The column
    /// is exactly as wide, so the word is never cut.
    #[test]
    fn the_status_column_reads_state_in_full() {
        assert_eq!(PrColumn::Status.header(), "State");
        assert_eq!(PrColumn::Status.width(), Constraint::Length(5));
    }

    /// A `columns.json` saved before the column existed gets it appended at
    /// the end, shown, without its own order being reshuffled.
    #[test]
    fn a_layout_saved_before_the_status_column_gets_it_last() {
        let columns = Columns::from_json(
            r#"{"prs":{"entries":[
                {"column":"repo","visible":true},
                {"column":"updated","visible":true},
                {"column":"number","visible":true},
                {"column":"title","visible":true},
                {"column":"author","visible":true},
                {"column":"review","visible":true},
                {"column":"diff","visible":true},
                {"column":"labels","visible":true}
            ]}}"#,
        );

        assert_eq!(columns.prs.entries[0].column, PrColumn::Repo);
        assert_eq!(
            columns.prs.entries.last(),
            Some(&ColumnEntry {
                column: PrColumn::Status,
                visible: true
            })
        );
    }

    #[test]
    fn a_repo_row_shows_its_name_visibility_and_date() {
        let repo = crate::repos::sample_repo("acme/api");
        let state = RepoState::Clonable;

        assert_eq!(
            RepoColumn::Repo.cell(&repo, &state, false),
            Cell::from("acme/api".to_string())
        );
        assert_eq!(
            RepoColumn::Visibility.cell(&repo, &state, false),
            Cell::from(Span::styled("private", Style::new().fg(Color::Yellow)))
        );
        assert_eq!(
            RepoColumn::Pushed.cell(&repo, &state, false),
            date_cell("2026-09-20T10:00:00Z")
        );
    }

    #[test]
    fn each_visibility_has_its_color() {
        let mut repo = crate::repos::sample_repo("acme/api");
        for (visibility, color) in [
            ("PUBLIC", Color::Green),
            ("PRIVATE", Color::Yellow),
            ("INTERNAL", Color::Cyan),
        ] {
            repo.visibility = visibility.to_string();
            assert_eq!(
                RepoColumn::Visibility.cell(&repo, &RepoState::Clonable, false),
                Cell::from(Span::styled(
                    visibility.to_lowercase(),
                    Style::new().fg(color)
                ))
            );
        }
    }

    #[test]
    fn an_archived_or_forked_repo_is_marked_and_dimmed() {
        let plain = crate::repos::sample_repo("acme/api");
        let mut archived = crate::repos::sample_repo("acme/old");
        archived.is_archived = true;
        let mut fork = crate::repos::sample_repo("acme/copy");
        fork.is_fork = true;
        let name = |repo: &Repo| RepoColumn::Repo.cell(repo, &RepoState::Clonable, false);

        assert_eq!(name(&archived), Cell::from("acme/old [A]".to_string()));
        assert_eq!(name(&fork), Cell::from("acme/copy [F]".to_string()));
        assert_eq!(repo_row_style(&plain), Style::new());
        assert_eq!(repo_row_style(&archived), Style::new().dim());
        assert_eq!(repo_row_style(&fork), Style::new().dim());
    }

    #[test]
    fn only_a_clonable_or_failed_row_has_a_tick_box() {
        let repo = crate::repos::sample_repo("acme/api");
        let tick = |state: RepoState, ticked| RepoColumn::Tick.cell(&repo, &state, ticked);

        assert_eq!(tick(RepoState::Clonable, true), Cell::from("[x]"));
        assert_eq!(tick(RepoState::Clonable, false), Cell::from("[ ]"));
        assert_eq!(
            tick(RepoState::Failed("x".into()), false),
            Cell::from("[ ]")
        );
        assert_eq!(tick(RepoState::Cloned, false), Cell::from(""));
        assert_eq!(tick(RepoState::NameTaken(None), false), Cell::from(""));
    }

    #[test]
    fn repo_states_read_as_words() {
        assert_eq!(repo_state_look(&RepoState::Clonable).0, "");
        assert_eq!(repo_state_look(&RepoState::Cloned).0, "✓ cloned");
        assert_eq!(
            repo_state_look(&RepoState::NameTaken(Some("other/api".into()))).0,
            "name taken → other/api"
        );
        assert_eq!(
            repo_state_look(&RepoState::NameTaken(None)).0,
            "name taken → ?"
        );
        assert_eq!(
            repo_state_look(&RepoState::FolderTaken).0,
            "folder taken (not a repo)"
        );
        assert_eq!(repo_state_look(&RepoState::Queued).0, "queued");
        assert_eq!(repo_state_look(&RepoState::Cloning).0, "cloning…");
        assert_eq!(
            repo_state_look(&RepoState::Failed("x".into())).0,
            "✗ failed"
        );
    }

    #[test]
    fn a_config_written_before_the_repos_tab_still_gets_its_columns() {
        let columns = Columns::from_json(r#"{"prs":{"entries":[]}}"#);
        assert_eq!(columns.repos.entries.len(), RepoColumn::all().len());
    }

    /// Final review C1: the reason a clone failed must reach the screen —
    /// the status line is overwritten within the same tick.
    #[test]
    fn a_failed_row_shows_why_in_its_description() {
        let repo = crate::repos::sample_repo("acme/api");
        let state = RepoState::Failed("fatal: repository not found".to_string());
        assert_eq!(
            RepoColumn::Description.cell(&repo, &state, false),
            Cell::from(Span::styled(
                "✗ fatal: repository not found".to_string(),
                Style::new().fg(Color::Red)
            ))
        );
    }

    #[test]
    fn a_never_pushed_repo_has_a_blank_date() {
        let mut repo = crate::repos::sample_repo("acme/api");
        repo.pushed_at = None;
        assert_eq!(
            RepoColumn::Pushed.cell(&repo, &RepoState::Clonable, false),
            Cell::from(String::new())
        );
    }

    #[test]
    fn the_issue_layout_hides_only_created_by_default() {
        let layout = ColumnLayout::<IssueColumn>::default();
        let hidden: Vec<IssueColumn> = layout
            .entries
            .iter()
            .filter(|e| !e.visible)
            .map(|e| e.column)
            .collect();
        assert_eq!(hidden, [IssueColumn::Created]);
        assert_eq!(layout.entries.len(), IssueColumn::all().len());
    }

    #[test]
    fn a_config_written_before_the_issues_tab_gets_the_default_issue_layout() {
        let columns = Columns::from_json(r#"{"prs":{"entries":[]}}"#);
        assert_eq!(columns.issues, ColumnLayout::<IssueColumn>::default());
    }

    /// At 120 columns the title must stay readable: the fixed-width columns
    /// may not eat the room it needs.
    #[test]
    fn the_issue_title_and_labels_keep_room_at_120_columns() {
        use ratatui::layout::{Layout, Rect};

        let visible: Vec<IssueColumn> = ColumnLayout::<IssueColumn>::default().visible().collect();
        let widths: Vec<Constraint> = visible.iter().map(|c| c.width()).collect();
        // 120 minus the table's two borders and its "▌ " highlight symbol;
        // one space between columns, as the table puts.
        let areas = Layout::horizontal(widths)
            .spacing(1)
            .split(Rect::new(0, 0, 116, 1));
        let title = visible
            .iter()
            .position(|c| *c == IssueColumn::Title)
            .unwrap();
        assert!(
            areas[title].width >= 24,
            "the title gets {} columns",
            areas[title].width
        );
        // `● bug ● ui` needs 10; below 8 a single label is cut.
        let labels = visible
            .iter()
            .position(|c| *c == IssueColumn::Labels)
            .unwrap();
        assert!(
            areas[labels].width >= 8,
            "the labels get {} columns",
            areas[labels].width
        );
    }

    /// A column the saved layout does not mention is appended as it would
    /// be by default: `Created` hidden, the others shown.
    #[test]
    fn a_partial_issue_layout_appends_the_missing_columns_with_their_default() {
        let columns =
            Columns::from_json(r#"{"issues":{"entries":[{"column":"title","visible":true}]}}"#);
        let entries = &columns.issues.entries;
        assert_eq!(entries.len(), IssueColumn::all().len());
        assert_eq!(entries[0].column, IssueColumn::Title);
        for entry in entries {
            assert_eq!(
                entry.visible,
                entry.column != IssueColumn::Created,
                "{:?}",
                entry.column
            );
        }
    }

    #[test]
    fn an_issue_row_shows_its_number_people_date_and_linked_pr() {
        let mut issue = crate::issues::sample_issue("api", 7, "2026-09-20T10:00:00Z");
        issue.assignees = vec![
            crate::model::Author {
                login: "bob".to_string(),
            },
            crate::model::Author {
                login: "carol".to_string(),
            },
        ];
        issue.linked_prs = vec![crate::issues::PrRef {
            number: 12,
            repository: crate::issues::RepoRef {
                name: "api".to_string(),
                owner: crate::model::Author {
                    login: "acme".to_string(),
                },
            },
        }];

        assert_eq!(
            IssueColumn::Number.cell(&issue),
            Cell::from("#7".to_string())
        );
        assert_eq!(
            IssueColumn::Author.cell(&issue),
            Cell::from("@alice".to_string())
        );
        assert_eq!(
            IssueColumn::Assignees.cell(&issue),
            Cell::from("@bob, @carol".to_string())
        );
        assert_eq!(
            IssueColumn::Updated.cell(&issue),
            date_cell(&issue.updated_at)
        );
        assert_eq!(
            IssueColumn::Prs.cell(&issue),
            Cell::from(Span::styled("#12", Style::new().fg(Color::Green)))
        );
    }

    #[test]
    fn a_release_row_shows_its_tag_name_and_date() {
        let row = crate::releases::sample_row("api", Some("2026-09-20T10:00:00Z"));

        assert_eq!(
            ReleaseColumn::Repo.cell(&row),
            Cell::from("api".to_string())
        );
        assert_eq!(
            ReleaseColumn::Tag.cell(&row),
            Cell::from("v1.0.0".to_string())
        );
        assert_eq!(
            ReleaseColumn::Name.cell(&row),
            Cell::from("Release v1.0.0".to_string())
        );
        assert_eq!(
            ReleaseColumn::Published.cell(&row),
            date_cell("2026-09-20T10:00:00Z")
        );
        assert_eq!(release_row_style(&row), Style::new());
    }

    /// Marked like an archived repo's `[A]`: the suffix says what it is.
    #[test]
    fn a_pre_release_tag_is_marked() {
        let mut row = crate::releases::sample_row("api", Some("2026-09-20T10:00:00Z"));
        if let Some(release) = &mut row.release {
            release.tag_name = "v2.0.0-rc.1".to_string();
            release.is_prerelease = true;
        }
        assert_eq!(
            ReleaseColumn::Tag.cell(&row),
            Cell::from("v2.0.0-rc.1 [P]".to_string())
        );
    }

    /// A repo that never released keeps its row, grayed, and says so where
    /// the tag would be.
    #[test]
    fn a_repo_without_release_reads_no_release_and_is_grayed() {
        let row = crate::releases::sample_row("docs", None);

        assert_eq!(
            ReleaseColumn::Tag.cell(&row),
            Cell::from("no release".to_string())
        );
        assert_eq!(ReleaseColumn::Name.cell(&row), Cell::from(String::new()));
        assert_eq!(
            ReleaseColumn::Published.cell(&row),
            Cell::from(String::new())
        );
        assert_eq!(release_row_style(&row), Style::new().fg(Color::DarkGray));
    }

    /// Commits waiting since the release: yellow when there are some, gray
    /// at zero, and a gray `?` when this clone cannot tell.
    #[test]
    fn the_unreleased_column_reads_a_count_or_a_gray_question_mark() {
        let mut row = crate::releases::sample_row("api", Some("2026-09-20T10:00:00Z"));
        let gray = Style::new().fg(Color::DarkGray);

        row.unreleased = Some(4);
        assert_eq!(
            ReleaseColumn::Unreleased.cell(&row),
            Cell::from(Span::styled("4", Style::new().fg(Color::Yellow)))
        );
        row.unreleased = Some(0);
        assert_eq!(
            ReleaseColumn::Unreleased.cell(&row),
            Cell::from(Span::styled("0", gray))
        );
        row.unreleased = None;
        assert_eq!(
            ReleaseColumn::Unreleased.cell(&row),
            Cell::from(Span::styled("?", gray))
        );

        // No release, no tag to count from: blank.
        let never = crate::releases::sample_row("docs", None);
        assert_eq!(
            ReleaseColumn::Unreleased.cell(&never),
            Cell::from(String::new())
        );
    }

    #[test]
    fn a_config_written_before_the_releases_tab_gets_the_default_release_layout() {
        let columns = Columns::from_json(r#"{"prs":{"entries":[]}}"#);
        assert_eq!(columns.releases, ColumnLayout::<ReleaseColumn>::default());
        assert_eq!(columns.releases.entries.len(), ReleaseColumn::all().len());
    }

    #[test]
    fn an_issue_nobody_works_on_reads_as_a_gray_dash_and_no_pr() {
        // `sample_issue` has no assignee and no linked PR.
        let issue = crate::issues::sample_issue("api", 7, "2026-09-20T10:00:00Z");

        assert_eq!(
            IssueColumn::Assignees.cell(&issue),
            Cell::from(Span::styled("-", Style::new().fg(Color::DarkGray)))
        );
        assert_eq!(IssueColumn::Prs.cell(&issue), Cell::from(String::new()));
    }
}
