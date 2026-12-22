//! The Issues tab's logic: an issue as `gh issue list` returns it, the tab's
//! own filters, and the linked-PR label. Pure: `gh.rs` runs the command,
//! `fetch.rs` carries the result, this module decides what it means — so
//! every rule here is unit-tested without running `gh`.

use crate::filters::{AuthorFilter, ME, Since, push_label_args};
use crate::memory::RepoFilters;
use crate::model::{Author, Label};
use serde::{Deserialize, Serialize};

/// An issue, as `gh issue list --json ...` returns it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub author: Author,
    /// Same `{ "login": … }` shape as the author.
    #[serde(default)]
    pub assignees: Vec<Author>,
    #[serde(default)]
    pub labels: Vec<Label>,
    pub created_at: String,
    pub updated_at: String,
    pub url: String,
    /// The PRs linked to the issue: GitHub's "Development" section, or a
    /// `closes #N` in the PR. A PR that merely mentions it is not here.
    /// Renamed: `rename_all` would look for `linkedPrs`.
    #[serde(default, rename = "closedByPullRequestsReferences")]
    pub linked_prs: Vec<PrRef>,
    /// Not in the JSON: the folder the issue comes from, filled in by the
    /// loader, as `Pr::repo`.
    #[serde(skip)]
    pub repo: String,
}

/// A PR linked to an issue: its number and where it lives, which may be
/// another repo than the issue's.
#[derive(Debug, Deserialize)]
pub struct PrRef {
    pub number: u64,
    pub repository: RepoRef,
}

#[derive(Debug, Deserialize)]
pub struct RepoRef {
    pub name: String,
    pub owner: Author,
}

/// The PRs column's text: blank without a linked PR, `#123` for one in the
/// issue's own repo, `owner/name#123` for one elsewhere, `3 PRs` beyond one.
/// "Own repo" compares the PR repo's name with the issue's folder name,
/// ignoring case as GitHub does.
pub fn linked_prs_label(issue: &Issue) -> String {
    // Slice patterns: match on how many elements there are, and bind them.
    match issue.linked_prs.as_slice() {
        [] => String::new(),
        [pr] => pr_ref_label(pr, &issue.repo),
        many => format!("{} PRs", many.len()),
    }
}

/// One linked PR: `#123` in the issue's own repo (its folder, `repo`),
/// `owner/name#123` elsewhere.
pub fn pr_ref_label(pr: &PrRef, repo: &str) -> String {
    if pr.repository.name.eq_ignore_ascii_case(repo) {
        format!("#{}", pr.number)
    } else {
        format!(
            "{}/{}#{}",
            pr.repository.owner.login, pr.repository.name, pr.number
        )
    }
}

/// Whose issues: anyone's, mine, or nobody's (the triage view).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AssigneeFilter {
    #[default]
    Any,
    Me,
    Nobody,
}

impl AssigneeFilter {
    /// The label shown in the header and in the filter panel.
    pub fn label(self) -> &'static str {
        match self {
            AssigneeFilter::Any => "any",
            AssigneeFilter::Me => ME,
            AssigneeFilter::Nobody => "nobody",
        }
    }

    pub fn next(self) -> Self {
        match self {
            AssigneeFilter::Any => AssigneeFilter::Me,
            AssigneeFilter::Me => AssigneeFilter::Nobody,
            AssigneeFilter::Nobody => AssigneeFilter::Any,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            AssigneeFilter::Any => AssigneeFilter::Nobody,
            AssigneeFilter::Me => AssigneeFilter::Any,
            AssigneeFilter::Nobody => AssigneeFilter::Me,
        }
    }
}

/// The Issues tab's filters. Their own, so `author:@me` on the PRs tab does
/// not force the same on the issues; saved in `issuefilters.json`, one set per
/// repo (see `memory.rs`).
/// `#[serde(default)]`: a field missing from the file takes its default
/// instead of failing the whole file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct IssueFilters {
    pub author: AuthorFilter,
    pub assignee: AssigneeFilter,
    /// Logical AND. Empty = no filter.
    pub labels: Vec<String>,
    pub since: Since,
    /// `None` = all repos; `Some(name)` = a single folder. Changed through
    /// `FilterMemory::switch`: each repo has its own filters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

impl IssueFilters {
    /// The `gh issue list` arguments (except the repo, which chooses WHICH
    /// folders to scan). The search qualifiers go into one `--search`.
    pub fn to_gh_args(&self) -> Vec<String> {
        let mut args: Vec<String> = Vec::new();
        let mut search: Vec<String> = Vec::new();

        self.author.push_gh_args(&mut args, &mut search);
        match self.assignee {
            AssigneeFilter::Any => {}
            AssigneeFilter::Me => {
                args.push("--assignee".to_string());
                args.push(ME.to_string());
            }
            // No flag for "nobody": only the search has it.
            AssigneeFilter::Nobody => search.push("no:assignee".to_string()),
        }
        push_label_args(&self.labels, &mut args);
        if let Some(updated) = self.since.updated_qualifier() {
            search.push(updated);
        }

        if !search.is_empty() {
            args.push("--search".to_string());
            args.push(search.join(" "));
        }
        args
    }

    /// The header's line, read like a query: `repo:all · author:any ·
    /// assignee:@me · since:1w · labels:bug,ui`.
    pub fn summary(&self) -> String {
        let mut parts = vec![
            format!("repo:{}", self.repo.as_deref().unwrap_or("all")),
            format!("author:{}", self.author.summary()),
            format!("assignee:{}", self.assignee.label()),
        ];
        if self.since != Since::Off {
            parts.push(format!("since:{}", self.since.label()));
        }
        if !self.labels.is_empty() {
            parts.push(format!("labels:{}", self.labels.join(",")));
        }
        parts.join(" · ")
    }

    // --- keyboard-driven mutations; `forward` = the ←/→ direction ---

    pub fn cycle_author(&mut self, forward: bool) {
        self.author = if forward {
            self.author.next()
        } else {
            self.author.prev()
        };
    }

    pub fn cycle_assignee(&mut self, forward: bool) {
        self.assignee = if forward {
            self.assignee.next()
        } else {
            self.assignee.prev()
        };
    }

    pub fn cycle_since(&mut self, forward: bool) {
        self.since = if forward {
            self.since.next()
        } else {
            self.since.prev()
        };
    }

    /// The `m` shortcut: my issues, or everyone's again. Touches nothing else.
    pub fn toggle_mine(&mut self) {
        self.assignee = if self.assignee == AssigneeFilter::Me {
            AssigneeFilter::Any
        } else {
            AssigneeFilter::Me
        };
    }

    /// Stores the author typed in the prompt (see `AuthorFilter::parse`).
    pub fn set_author(&mut self, text: &str) {
        self.author = AuthorFilter::parse(text);
    }
}

impl RepoFilters for IssueFilters {
    fn repo(&self) -> Option<&str> {
        self.repo.as_deref()
    }
    fn set_repo(&mut self, repo: Option<String>) {
        self.repo = repo;
    }
    fn clear_labels(&mut self) {
        self.labels.clear();
    }
}

/// The Issues tab's state, as `ReposTab` holds the Repos tab's: `app.rs`
/// only wires it.
#[derive(Debug, Default)]
pub struct IssuesTab {
    /// Every repo's open issues, newest update first.
    pub issues: Vec<Issue>,
    pub filters: IssueFilters,
    /// Loaded at least once: the auto-refresh keeps it fresh from then on.
    pub loaded: bool,
    /// A load is in flight. Separate from `App::loading`: the issues are
    /// not a `Job`, they never merge with the PR and run flows.
    pub loading: bool,
    /// A reload asked for while one was in flight.
    pub pending: bool,
    /// A note for the next load's line — today, a repo filter we dropped.
    pub notice: Option<String>,
}

impl IssuesTab {
    /// Stores a load, newest update first across every repo. ISO 8601
    /// timestamps sort as text, so no date parsing is needed.
    pub fn apply_load(&mut self, mut issues: Vec<Issue>) {
        issues.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        self.issues = issues;
        self.loaded = true;
        self.loading = false;
    }
}

/// A minimal issue for the tests of every module.
#[cfg(test)]
pub fn sample_issue(repo: &str, number: u64, updated_at: &str) -> Issue {
    Issue {
        number,
        title: format!("issue {number}"),
        author: Author {
            login: "alice".to_string(),
        },
        assignees: Vec::new(),
        labels: Vec::new(),
        created_at: "2026-09-01T00:00:00Z".to_string(),
        updated_at: updated_at.to_string(),
        url: format!("https://github.com/acme/{repo}/issues/{number}"),
        linked_prs: Vec::new(),
        repo: repo.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr_ref(owner: &str, name: &str, number: u64) -> PrRef {
        PrRef {
            number,
            repository: RepoRef {
                name: name.to_string(),
                owner: Author {
                    login: owner.to_string(),
                },
            },
        }
    }

    /// The `--search` value of a command line, if any.
    fn search_of(args: &[String]) -> Option<&str> {
        let i = args.iter().position(|a| a == "--search")?;
        args.get(i + 1).map(String::as_str)
    }

    #[test]
    fn an_issue_parses_from_gh_json() {
        let json = r#"{
            "number": 7, "title": "crash on start", "author": {"login": "alice"},
            "assignees": [{"login": "bob"}], "labels": [{"name": "bug"}],
            "createdAt": "2026-09-01T00:00:00Z", "updatedAt": "2026-09-20T10:00:00Z",
            "url": "https://github.com/acme/api/issues/7",
            "closedByPullRequestsReferences": [{
                "id": "PR_x", "number": 12, "url": "u",
                "repository": {"id": "R_x", "name": "api", "owner": {"id": "O_x", "login": "acme"}}
            }]
        }"#;
        let issue: Issue = serde_json::from_str(json).unwrap();
        assert_eq!(issue.number, 7);
        assert_eq!(issue.assignees[0].login, "bob");
        assert_eq!(issue.labels[0].name, "bug");
        assert_eq!(issue.linked_prs[0].number, 12);
        assert_eq!(issue.linked_prs[0].repository.owner.login, "acme");
        assert_eq!(issue.repo, "", "filled in by the loader, not the JSON");
    }

    #[test]
    fn an_issue_without_assignees_labels_or_prs_still_parses() {
        let json = r#"{
            "number": 1, "title": "t", "author": {"login": "a"},
            "createdAt": "c", "updatedAt": "u", "url": "l"
        }"#;
        let issue: Issue = serde_json::from_str(json).unwrap();
        assert!(issue.assignees.is_empty());
        assert!(issue.linked_prs.is_empty());
    }

    #[test]
    fn the_prs_column_reads_as_blank_a_number_a_full_ref_or_a_count() {
        let mut issue = sample_issue("api", 7, "2026-09-20T00:00:00Z");
        assert_eq!(linked_prs_label(&issue), "");

        issue.linked_prs = vec![pr_ref("acme", "api", 12)];
        assert_eq!(linked_prs_label(&issue), "#12");

        // GitHub ignores case in repo names: so do we.
        issue.linked_prs = vec![pr_ref("acme", "API", 12)];
        assert_eq!(linked_prs_label(&issue), "#12");

        issue.linked_prs = vec![pr_ref("acme", "web", 3)];
        assert_eq!(linked_prs_label(&issue), "acme/web#3");

        issue.linked_prs = vec![pr_ref("acme", "api", 12), pr_ref("acme", "web", 3)];
        assert_eq!(linked_prs_label(&issue), "2 PRs");
    }

    #[test]
    fn the_assignee_cycles_both_ways() {
        let mut a = AssigneeFilter::Any;
        a = a.next();
        assert_eq!(a, AssigneeFilter::Me);
        a = a.next();
        assert_eq!(a, AssigneeFilter::Nobody);
        assert_eq!(a.next(), AssigneeFilter::Any);
        assert_eq!(AssigneeFilter::Any.prev(), AssigneeFilter::Nobody);
        assert_eq!(AssigneeFilter::Me.prev(), AssigneeFilter::Any);
    }

    #[test]
    fn default_filters_add_no_argument() {
        assert!(IssueFilters::default().to_gh_args().is_empty());
    }

    #[test]
    fn my_issues_use_the_assignee_flag() {
        let f = IssueFilters {
            assignee: AssigneeFilter::Me,
            ..Default::default()
        };
        assert_eq!(f.to_gh_args(), ["--assignee", "@me"]);
    }

    #[test]
    fn unassigned_issues_go_through_the_search() {
        let f = IssueFilters {
            assignee: AssigneeFilter::Nobody,
            ..Default::default()
        };
        assert_eq!(search_of(&f.to_gh_args()), Some("no:assignee"));
    }

    #[test]
    fn an_author_is_a_flag_and_an_excluded_one_a_search_qualifier() {
        let f = IssueFilters {
            author: AuthorFilter::Is("octocat".to_string()),
            ..Default::default()
        };
        assert_eq!(f.to_gh_args(), ["--author", "octocat"]);

        let f = IssueFilters {
            author: AuthorFilter::not_me(),
            ..Default::default()
        };
        assert_eq!(search_of(&f.to_gh_args()), Some("-author:@me"));
    }

    #[test]
    fn labels_and_since_combine_with_the_rest_in_one_search() {
        let f = IssueFilters {
            assignee: AssigneeFilter::Nobody,
            labels: vec!["bug".to_string(), "ui".to_string()],
            since: Since::W1,
            ..Default::default()
        };
        let args = f.to_gh_args();
        assert_eq!(&args[..4], ["--label", "bug", "--label", "ui"]);
        // A single --search holding every qualifier.
        assert_eq!(args.iter().filter(|a| *a == "--search").count(), 1);
        let search = search_of(&args).unwrap();
        assert!(
            search.starts_with("no:assignee updated:>="),
            "got {search:?}"
        );
    }

    #[test]
    fn the_summary_reads_like_a_query() {
        let f = IssueFilters {
            assignee: AssigneeFilter::Me,
            since: Since::W1,
            labels: vec!["bug".to_string(), "ui".to_string()],
            ..Default::default()
        };
        assert_eq!(
            f.summary(),
            "repo:all · author:any · assignee:@me · since:1w · labels:bug,ui"
        );
    }

    #[test]
    fn m_toggles_my_issues_and_nothing_else() {
        let mut f = IssueFilters {
            assignee: AssigneeFilter::Nobody,
            since: Since::W1,
            ..Default::default()
        };
        f.toggle_mine();
        assert_eq!(f.assignee, AssigneeFilter::Me);
        f.toggle_mine();
        assert_eq!(f.assignee, AssigneeFilter::Any);
        assert_eq!(f.since, Since::W1);
    }

    #[test]
    fn a_typed_author_follows_the_prs_tab_rules() {
        let mut f = IssueFilters::default();
        f.set_author("@octocat");
        assert_eq!(f.author, AuthorFilter::Is("octocat".to_string()));
    }

    #[test]
    fn the_filters_survive_a_json_round_trip() {
        let f = IssueFilters {
            author: AuthorFilter::not_me(),
            assignee: AssigneeFilter::Nobody,
            labels: vec!["bug".to_string()],
            since: Since::M1,
            repo: Some("api".to_string()),
        };
        let json = serde_json::to_string(&f).unwrap();
        assert_eq!(serde_json::from_str::<IssueFilters>(&json).unwrap(), f);
    }

    #[test]
    fn a_missing_field_takes_its_default() {
        let partial: IssueFilters = serde_json::from_str(r#"{"assignee":"Me"}"#).unwrap();
        assert_eq!(partial.assignee, AssigneeFilter::Me);
        assert_eq!(partial.since, Since::Off);
    }

    #[test]
    fn a_load_is_sorted_newest_update_first_and_marks_the_tab_loaded() {
        let mut tab = IssuesTab {
            loading: true,
            ..Default::default()
        };
        tab.apply_load(vec![
            sample_issue("api", 1, "2026-09-01T00:00:00Z"),
            sample_issue("web", 2, "2026-09-20T00:00:00Z"),
            sample_issue("api", 3, "2026-09-10T00:00:00Z"),
        ]);
        let numbers: Vec<u64> = tab.issues.iter().map(|i| i.number).collect();
        assert_eq!(numbers, [2, 3, 1]);
        assert!(tab.loaded);
        assert!(!tab.loading);
    }
}
