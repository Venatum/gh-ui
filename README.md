# gh-ui

`htop` for your GitHub work: the open PRs, their CI runs, the issues, the
repos and the releases of every git repo in a folder, in one terminal UI,
with keyboard filters and optional auto-refresh.

![gh-ui: the PRs, Actions, Issues, Repos and Releases tabs](assets/demo.gif)

- **PRs**: every open PR across the folder's repos, with a one-glyph
  verdict (draft, conflict, failing, running, ready), review state, size
  and labels. `m` narrows to yours, `enter` reads one without leaving the
  terminal: its description, checks, files and comments.
- **Actions**: the workflow runs sitting on those PRs' branches; `enter`
  shows a run's jobs and the step that broke.
- **Issues**: the open issues, who is on them and the PRs that close them;
  `enter` reads one and its conversation.
- **Repos**: an owner's repositories, which ones you already have, and a
  batch clone for the others.
- **Releases**: each repo's latest release, how many commits wait for the
  next one, and the repos that never had one; `enter` reads its notes and
  lists its files.

`enter` always goes one level deeper — the row, read in gh-ui — and `o`
straight to its GitHub page.

## Requirements

[`gh`](https://cli.github.com) installed **and authenticated** (`gh auth login`).
Every call goes through it, so gh-ui inherits your existing GitHub login.

## Install

### As a `gh` extension

```bash
gh extension install Venatum/gh-ui
gh ui                       # scan the current folder
gh ui ~/dev/workspace       # scan a specific folder holding several git repos
```

This is the way in. The repo is named `gh-ui`, which is what makes `gh` expose
it as the `gh ui` subcommand. The installer downloads the prebuilt binary for
your platform, so this needs no Rust toolchain. Update with
`gh extension upgrade gh-ui`, or press `U` when gh-ui announces a new release
in its header: the upgrade runs when you quit.

### From a clone

```bash
git clone https://github.com/Venatum/gh-ui.git
cd gh-ui
cargo install --path .
```

Puts `gh-ui` in `~/.cargo/bin`, which is already on your `PATH`. Rerun after
each change to update the installed copy — `cargo run` uses the working tree,
`gh-ui` uses the installed binary, and the two drift apart otherwise.

## Usage

```bash
gh ui                       # scan the current folder
gh ui ~/dev/workspace       # scan a specific folder holding several git repos
gh ui --help                # usage summary
gh ui --version             # version
```

Installed from a clone, the binary is `gh-ui`: same arguments,
`gh-ui ~/dev/workspace`.

The app discovers the subfolders that are git repos and aggregates what
GitHub has for them. The header shows the authenticated account in its
top-right corner (`@?` if `gh` could not resolve it), and hides it when the
terminal is too narrow to fit both it and the status line.

Two ways to narrow a list. `/` searches what is on screen as you type,
without re-querying anything (see [Search](#search-)). The filters panel
(`f`) does the opposite: it changes what gh-ui asks GitHub for, and every
change costs a reload.

## The tabs

### PRs

Every open PR of the scanned repos: a status glyph, repo, last update,
number, title, author, review decision, `+/-` size and labels, repo by repo.
A draft reads `[D]` and grayed. A repo sends 50 PRs at first; when it has
more, its last row reads `··· more PRs`, and the cursor reaching that row
loads the next 50 in place, the rows above kept. A reload asks every repo
for as many as it already shows, and new filters start each one over at 50. `m` shows only yours
(`author:@me`, which also unticks `review asked`: nobody asks for a review of
their own PR), and pressing it again shows everyone's; `review asked` stays
unticked.

#### The `State` column

The first column sums a PR up in one glyph, so you can tell at a glance
which rows need someone. A PR is often several things at once; it still gets
exactly one glyph, the first line of this table that matches:

| Glyph | Meaning                                    | Who acts            |
|-------|--------------------------------------------|---------------------|
| `·`   | draft                                      | nobody, it is dormant |
| `!`   | the branch conflicts with its base         | the author: rebase  |
| `✗`   | changes requested, or a check failed       | the author: fix     |
| `…`   | its checks are still loading (see below)   | nobody: a few seconds |
| `?`   | its checks could not be read: the request failed, or the list moved between the two | you: `r` to retry |
| `●`   | a check is queued or running               | nobody: wait        |
| `✓`   | approved, nothing failing nor running      | whoever merges      |
|       | *(blank)* anything else, typically waiting on a reviewer | a reviewer |

The same legend is in the help screen (`?`). Cancelled, skipped and neutral
checks count as neither failing nor running: a job skipped by a path filter
is a normal outcome, not a problem. A job that was re-run counts by its
latest attempt only, as on GitHub's checks tab: a failure re-run green is
green, and a re-run still queued reads `●`.

The checks are the slow part: GitHub has to gather every check of every PR,
which turns a load of a busy repo from about 2 seconds into 9. So each repo
gets two `gh pr list` calls, never one per PR: the list shows as soon as the
first lands, and the second fills the `State` column in as each repo
answers. Until then a PR reads `…`, or keeps what it showed before a reload.

If you already had a saved layout, `State` is appended to its **right** end
rather than reshuffling it (see [Memory](#memory)). To bring it to the
front: `c`, put the cursor on `State`, `space` to grab it, `↑` until it is on
top, `space` to drop it. It is saved.

#### The detail view (`enter`)

`enter` on a PR opens it in place of the table, between the header and the
footer, to answer
what the browser would otherwise be needed for (`o` still goes straight to
GitHub). `←/→` walk four sections:

- **Overview**: the facts (state, author, branches and size; the review
  decision, what each reviewer said last and who is still waited on; the
  checks; the merge state and the labels), then the description. The
  markdown gets a light touch: headings, lists, quotes and code blocks stand
  out, bold, italic and struck text show as such, inline code in yellow
  without its backticks, `:rocket:` codes as emoji (the common ones) and
  task boxes as `☑`/`☐`; a PR template's `<!-- … -->` instructions are
  hidden as on GitHub, an image reads `[image: its alt text]`, a link `its
  text (https://…)` with the URL whole, for your terminal to open. A table
  lines its columns up, its links' URLs listed under it (or reads row by row
  when it is wider than the view). The HTML a body may carry (a Dependabot
  PR's release notes and commits) reads the same way, and a `<details>`
  block folds to one gray `▸ summary` line until `space`.
- **Checks**: one line per check, failures first, with how long it took or
  how long it has been running. A job re-run counts by its latest attempt
  only, as in the `State` column, which reads the same checks the same way.
- **Files**: the changed files, `git diff --stat` style. `gh` lists 100 at
  most; past that, the last line says how many are shown.
- **Comments**: the conversation and every review, oldest first, times in
  your time zone. A review with nothing to read, or no longer current,
  folds to one gray `▸` line: a bare approval, a review made only of
  comments on the diff (`commented on the diff`), a dismissed one, and one
  made on an `older commit` — GitHub does not tell `gh pr view` which
  threads are resolved, and code that moved on since is the closest sign.
  `space` unfolds all the folded ones that have a summary (`▾`). The comments
  on a line of the diff themselves are not there: `gh pr view` does not
  give them, `enter` opens them on GitHub.

`enter` (or `o`) opens the matching page on GitHub (the PR, its Checks
tab, its Files tab), `space` unfolds every folded review and `<details>`
block at once, or folds them all back (`▾`, their content indented under
them), `r` reloads the view, and `esc` goes back to the list with the cursor
on that PR — or where the list left it, if a reload dropped the PR.

It costs **one `gh pr view` per opening**, about a second, whatever the
section: the four come in the same answer. Nothing is fetched until you
press `enter`, so the list and its auto-refresh cost exactly what they did. While
a detail is open, the auto-refresh reloads it too (one more call per tick),
so the Checks section stays live while you wait for CI.

The same view, with its own sections, opens a run, an issue or a release:
see [Actions](#actions), [Issues](#issues) and [Releases](#releases).

### Actions

The workflow runs of the same repos. Its `my PRs` filter (`m`, on by
default) keeps only the runs sitting on the branch of a PR listed in the PRs
tab — so it follows that tab's filters: with `author:@me` there, these are
the runs of your own PRs. gh-ui fetches a wide window of runs per repo for
it — a busy `main` or `develop` would otherwise fill a narrow one on its own
and leave the tab empty — and shows every run that matches. With the filter
off the tab shows the 20 most recent runs of each repo, all branches
together.

`enter` on a run opens its [detail view](#the-detail-view-enter) on two
sections, from one `gh run view`:

- **Overview**: how it ended, its workflow, number and attempt; the event
  and the commit that started it; when, and how long it took (or has been
  running); how many jobs failed, run and passed.
- **Jobs**: failures first, then what still runs, then the rest. A failed
  or running job lists its steps underneath, with their times — the step
  that broke is the reason to open it; `space` shows the steps of every
  job.

### Issues

The open issues of every repo in the folder, newest update first. The `PRs`
column shows the pull requests linked to the issue (GitHub's "Development"
section, or a `closes #N` in the PR): `#12` in the same repo,
`owner/name#12` elsewhere, `3 PRs` when there are several. `m` shows the
issues assigned to you, and pressing it again shows everyone's.

There is no comments column on purpose: `gh` only gives the comments with
their full text, which would make every load several times slower.
`Created` is there but hidden; show it from the columns panel (`c`).

`enter` on an issue opens its [detail view](#the-detail-view-enter), from
one `gh issue view`: **Overview** (its state — and why it was closed —,
who opened it and when, who is on it, the PRs that close it, its labels,
then its description) and **Comments** (the conversation, as a PR's reads).

### Repos

The repositories of an owner — your account, or one of your orgs, picked
with `owner` in the filters panel. Each row says where it stands against the
folder of the same name in the scanned folder, whose `origin` remote tells
whether it is the same repo: `✓ cloned`, `name taken → other/api` when that
folder holds another repo (`→ ?` without an `origin`), `folder taken (not a
repo)` when something else sits there (neither is clonable: `gh repo clone`
would refuse an existing destination), or blank when there is no such
folder — a repo cloned under another name reads blank too. Archived repos
and forks are hidden unless their box is ticked, and show dimmed with `[A]`
/ `[F]` when they are (`[A]` for an archived fork).

`space` ticks clonable rows; a `[ Clone N repos ]` row then appears under the
list — go down to it and press `enter`, confirm with `y`, and gh-ui clones
them one after the other into the scanned folder, each row showing `queued`,
`cloning…`, then `✓ cloned` or `✗ failed` (tick a failed row again to
retry). When the batch is over, the new repos show up in the other tabs.
The owner stays put while a batch runs, and quitting asks first (`y` to
quit). Started in a folder that holds no git repo, gh-ui opens on this tab.

### Releases

The latest release of every repo in the folder, one row per repo, the most
recently published first: tag, name and date. "Latest" is the release
GitHub badges so, whatever the number of pre-releases published since, or
— for a repo that only ever shipped pre-releases — the most recent one
that is not a draft; a pre-release reads `[P]` after its tag. A repo that
never released keeps its row, grayed, reading `no release`, at the bottom of
the list. `o` opens the release's page as GitHub gives it, or the repo's
releases page on a `no release` row (or when that page could not be had).

The releases are those of the repo the folder's `origin` points to: in a
fork, yours, even when `gh repo set-default` points the folder to the
upstream. An ssh alias (`git@github-perso:o/n`) is resolved through your
`~/.ssh/config` (`ssh -G`, no connection). An `origin` that is not on
github.com is left to `gh` and its own choice of repo (`set-default`
included), which reads it if it is a GitHub Enterprise host you are logged
into, and counts the repo as failed otherwise.

One `gh release view` per repo asks GitHub for its "Latest". A repo
without one — nothing released, or pre-releases only — takes a
`gh release list` more, and one more `gh release view` for the page of
its newest pre-release.

`Unreleased` counts the commits on the default branch since the release's
tag — what the next release would ship. It is asked of your local clone
(`git rev-list --count <tag>..origin/HEAD`), never of the network, so it is
as fresh as your last `git fetch`. A gray `?` means the clone cannot tell:
the tag was never fetched, or there is no `origin/HEAD`
(`git remote set-head origin --auto` sets it).

There are no filters and no `m` here: one row per repo is short enough, and
`/` narrows it. Like the issues, the releases load on the first visit to
the tab, and the auto-refresh keeps them fresh from then on.

`enter` on a release opens its [detail view](#the-detail-view-enter), from
one `gh release view` on the same repo: **Notes** (a release or a
pre-release, its tag, author, date and target, how many files and
downloads, then the release notes) and **Assets** (each file, its size and
how many times it was downloaded). On a `no release` row, `enter` opens
the repo's releases page.

## Shortcuts

### List

| Key          | Action                                       |
|--------------|----------------------------------------------|
| `↑/↓`, `j/k` | navigate the list                            |
| `PgUp/PgDn`  | move a page up / down                        |
| `Home/End`   | jump to the first / last row                 |
| `enter`      | go one level deeper: read the PR, run, issue or release in gh-ui (see the tabs above); Repos: open the repo on GitHub, or on the clone button, clone the ticked repos |
| `o`          | open the selected row on GitHub, on every tab |
| `space`      | Repos tab: tick / untick the repo            |
| `tab`, `1-5` | switch tab (PRs / Actions / Issues / Repos / Releases) |
| `/`          | search the visible list (live, client-side)  |
| `esc`        | clear the search                             |
| `m`          | mine on/off: my PRs · the listed PRs' runs · issues assigned to me |
| `r`          | reload now                                   |
| `a`          | cycle auto-refresh (off, 1mn … 1h)           |
| `A`          | turn auto-refresh off                        |
| `f`          | open the filters panel                       |
| `c`          | open the columns panel                       |
| `U`          | upgrade gh-ui on quit, when the header announces a new release |
| `?`          | help screen (any key closes it)              |
| `q`          | quit (asks `y/n` while a clone batch runs)   |

### Detail view (`enter` on a PR, run, issue or release)

| Key                    | Action                                           |
|------------------------|--------------------------------------------------|
| `←/→`, `h/l`           | previous / next section                          |
| `↑/↓`, `j/k`           | scroll a line (each section keeps its place)     |
| `PgUp/PgDn`, `Home/End` | scroll a page / to either end                   |
| `enter`, `o`           | open the section's page on GitHub                |
| `space`                | unfold / fold everything: reviews, run steps, `<details>` |
| `r`                    | reload the view                                  |
| `esc`                  | back to the list, on the same row                |
| `?`, `q`, `U`          | help, quit, upgrade on quit (when announced)     |

The list's own keys (`tab`, `1-5`, `f`, `c`, `m`, `/`, `a`, `A`) wait until
you are back on it.

### Filters panel (`f`)

| Key          | Action                                             |
|--------------|----------------------------------------------------|
| `↑/↓`, `j/k` | choose a filter                                    |
| `←/→`, `h/l` | change its value (cycles its values, or ticks a box) |
| `space`      | change its value, as `→`                           |
| `enter`      | type an `author`, pick the `label(s)`; elsewhere, as `→` |
| `esc`, `f`   | close the panel                                    |
| `q`          | quit                                               |

Each tab has its own filters:

- **PRs**: `repo`, `author`, `review asked`, `since`, `no-draft`,
  `not reviewed by me` (hides the PRs you already reviewed), `review`
  (`any`, `approved`, `changes`, `required`, `none`, GitHub's `review:`
  qualifier), `label(s)`. `author` cycles through `any`, `@me` and
  `not @me` with `←/→`; `enter` types any other login, `-login` to exclude
  it. `m` sets `author:@me` and unticks `review asked`.
- **Actions**: `repo` (shared with the PRs tab), plus `only my PRs`,
  `status` (all/failed/running/success), `event` and `workflow`. Unlike the
  PR filters these never reach `gh` — they narrow the runs already in
  memory, so they cost no request and apply instantly. `event` and
  `workflow` cycle over the values present in the loaded runs, so a repo
  with no cron never offers `event:schedule`. They apply *before* the
  20-runs-per-repo cut (`my PRs` off), which is what lets `status:failed`
  surface a failure well past that limit. They are not saved: the tab
  reopens on `my PRs`.
- **Issues**: `repo`, `author`, `assignee` (`any`, `@me`, or `nobody` for
  the unassigned ones), `since` and `label(s)` — independent of the PR ones.
- **Repos**: `owner` (your account, then your orgs), `archived`, `forks` and
  `hide cloned` (keeps only what is left to clone).
- **Releases**: none; the panel says so.

On the PRs and the Issues tabs, **each repo keeps its own filters**: changing
`repo` brings back those you left there, labels included, even after a restart.
A repo you never filtered starts without any filter, and `all` has its own set.

`enter` on `label(s)` lists the labels of the selected repo (on `all`, choose
a repo first):

| Key          | Action                                             |
|--------------|----------------------------------------------------|
| any text     | narrow the list to the names holding it            |
| `↑/↓`        | choose a label                                     |
| `space`      | tick / untick it                                   |
| `enter`      | filter on the ticked labels (a row must have them all) |
| `esc`        | close, the filter unchanged                        |

The labels load in the background on the first opening, then stay in memory
until you quit.

### Columns panel (`c`)

| Key          | Action                                             |
|--------------|----------------------------------------------------|
| `↑/↓`, `j/k` | choose a column (or move the grabbed one, see below) |
| `enter`      | show / hide the focused column                     |
| `space`      | grab the focused column, or drop it if already grabbed |
| `esc`        | drop the grabbed column, or close the panel if none is grabbed |
| `c`          | close the panel (dropping any grabbed column)      |
| `q`          | quit                                               |

Moving a column is a direct-manipulation gesture: `space` grabs the column
under the cursor, then `↑`/`↓` move it left/right in the table (the cursor
follows it), and `space`, `enter` or `esc` drops it again. The panel's own
hint line changes to match the mode.

The panel edits the columns of the **active tab**: each tab keeps its own
order and its own hidden columns. At least one column always stays visible.

## Search (`/`)

`/` opens a prompt in the footer and narrows the table **as you type**, k9s
style. `enter` keeps the search and hands the keyboard back to the list, `esc`
clears it — from the prompt or from the list. The active search is shown in the
header, with the counts it hides: `search:"api" 3/57`.

It is a **client-side** filter: it matches the rows already fetched and never
calls GitHub, which is what makes it instantaneous. The flip side is that it
searches the fetched window — the PRs loaded so far and at most 50 open issues
per repo — so to look wider, scroll the PRs down to their `··· more PRs` rows,
or narrow the fetch itself from the filters panel (`since`, `author`,
`label`, `repo`).

The match is a case-insensitive substring over a fixed set of fields,
whether or not their column is visible:

- a PR: repo, number, title, author, branch and labels;
- a run: repo, number, workflow, branch, title and event;
- an issue: repo, number, title, author, assignees and labels;
- a repo: `owner/name` and description;
- a release: repo, tag and name.

It narrows whichever tab is on screen, and stays on when you switch tabs:
a search typed on PRs keeps narrowing Actions or Issues until `esc`. It is
deliberately **not** saved between runs: a search is a lookup, not a
setting.

## Auto-refresh

`a` cycles through `off → 1mn → 5mn → 10mn → 30mn → 1h → off`, and `A` turns
it off in one keystroke, whatever the current pace. It starts **off** the
first time, and the pace you leave it on is remembered between runs.

While it is on, the header carries the pace **and the time left** before the
next reload: `⟳ auto 5mn · 4:12`. It sits at `0:00` while a reload is running,
or while a prompt holds one back. An open detail view reloads on the same
tick as the list.

## Memory

gh-ui saves its settings in its own folder, `~/.config/gh-ui` on Linux and
`~/Library/Application Support/gh-ui` on macOS, on every change, and reloads
them at startup:

| File                | What                                              |
|---------------------|---------------------------------------------------|
| `filters.json`      | the PR filters, per repo                          |
| `issuefilters.json` | the issue filters, per repo                       |
| `repos.json`        | the Repos tab's owner (not its boxes)             |
| `columns.json`      | every tab's column order and hidden columns       |
| `refresh.json`      | the auto-refresh pace                             |

A column added by a future version is appended to your saved layout instead of
resetting it.

The filters are filed under each repo's full path, so two `api` folders in
different places do not mix. The **selected** repo is global, though, and names
a folder inside the one you are scanning. So gh-ui checks it against what is
actually there before every load: a selection that this folder does not hold is
dropped, and the status line says which one (`repo "api" is not here, showing
all`, on the PRs and the Issues tabs alike) instead of leaving you with an empty
table. The saved file is left untouched, so the selection still applies in the
folder you made it for.

## Development

```bash
cargo run                   # scan the current folder
cargo run -- ~/dev/workspace  # scan a specific folder holding several git repos
cargo test
cargo build --release
```

The GIF at the top is recorded by `./demo/record.sh` with
[vhs](https://github.com/charmbracelet/vhs): `demo/gh` stands in for `gh` and
answers from `demo/fixtures`, so the recording needs no network and shows no
real account. `./demo/record.sh --shell` opens the same setup in a shell.

### Architecture

| File            | Role                                                        |
|-----------------|-------------------------------------------------------------|
| `main.rs`       | event loop, keyboard routing, TUI setup/teardown            |
| `app.rs`        | application state and its logic                             |
| `model.rs`      | data structures (`Pr`, `Run`, deserialization of `gh` JSON) |
| `detail/`       | the detail view (`enter`): `mod.rs` the view, its sections and the PR's detail; `markdown.rs` the rendering of bodies and comments; `issue.rs`, `run.rs`, `release.rs` the others' |
| `filters.rs`    | the PR filters: state, `gh` args                            |
| `memory.rs`     | each repo's own PR and issue filters: swap, persistence     |
| `labels.rs`     | the label picker's state                                    |
| `runfilters.rs` | the Actions filters, applied in memory                      |
| `issues.rs`     | the Issues tab: issue model, filters, linked PRs            |
| `repos.rs`      | the Repos tab: clone states, ticks, the clone batch         |
| `releases.rs`   | the Releases tab: the latest release of each repo           |
| `search.rs`     | the `/` search: what a row matches on                       |
| `columns.rs`    | table columns: registry, cells, order/visibility, persistence |
| `refresh.rs`    | the auto-refresh pace                                       |
| `update.rs`     | the self-upgrade: `gh`'s dry-run answer, the header chip    |
| `config.rs`     | where the settings files live                               |
| `gh.rs`         | repo discovery, and every `gh` / `git` command              |
| `fetch.rs`      | background loading (threads + `mpsc` channel)               |
| `ui.rs`         | ratatui rendering                                           |

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option.
