mod app;
mod columns;
mod config;
mod detail;
mod fetch;
mod filters;
mod gh;
mod issues;
mod labels;
mod memory;
mod model;
mod pages;
mod refresh;
mod releases;
mod repos;
mod runfilters;
mod search;
mod ui;
mod update;

use anyhow::Result;
use app::{App, EnterAction, Tab};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

fn main() -> Result<()> {
    let arg = std::env::args().nth(1);

    // The two flags every command is expected to answer, handled before we take
    // over the terminal: they print one line and leave.
    match arg.as_deref() {
        Some("-V" | "--version") => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("-h" | "--help") => {
            print_usage();
            return Ok(());
        }
        _ => {}
    }

    // Anything else is the folder to scan, defaulting to the current one.
    let root: PathBuf = arg.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));

    let mut app = App::new(root);
    app.start(); // the account, the orgs, and the first load — BEFORE the TUI

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app); // capture the result...
    ratatui::restore(); // ...so we restore the terminal no matter what
    // Dropping the terminal shows the cursor again (every frame hid it).
    // Now, not at the end of `main`: the `exec` below skips destructors.
    drop(terminal);
    result?;

    // `U` scheduled an upgrade: run it now that the TUI is gone. Not before:
    // `gh` rewrites gh-ui's binary in place, which Linux refuses while a
    // process runs it ("Text file busy") — another gh-ui still open, too.
    if let Some(version) = app.upgrade_on_quit() {
        println!("Upgrading gh-ui to {version}…");
        return upgrade(gh::upgrade_command());
    }
    Ok(())
}

/// Hands the process over to `cmd` (`exec`): this process stops running
/// gh-ui's binary, so `gh` may rewrite it, and `gh` prints its own result.
/// `exec` only returns on failure.
#[cfg(unix)]
fn upgrade(mut cmd: Command) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let err = cmd.exec();
    anyhow::bail!("{err}: run `{}` yourself", command_line(&cmd))
}

/// No `exec` outside Unix: run it and wait. (No such build ships today.)
#[cfg(not(unix))]
fn upgrade(mut cmd: Command) -> Result<()> {
    let status = cmd.status()?;
    anyhow::ensure!(
        status.success(),
        "{status}: run `{}` yourself",
        command_line(&cmd)
    );
    Ok(())
}

/// `cmd` as one would type it, for the "run it yourself" hint: read from
/// the command itself, so the hint names what gh-ui actually ran.
fn command_line(cmd: &Command) -> String {
    std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

/// What `gh-ui --help` prints. `env!` reads the values Cargo bakes in at
/// compile time, so they can never drift from `Cargo.toml`.
fn print_usage() {
    println!(
        "\
{name} {version}
{description}

Usage: {name} [FOLDER]

Arguments:
  [FOLDER]  Folder holding the git repos to scan [default: .]

Options:
  -h, --help     Print this help
  -V, --version  Print the version

Requires `gh` to be installed and authenticated (`gh auth login`).
Press `?` inside the app for the keyboard shortcuts.",
        name = env!("CARGO_PKG_NAME"),
        version = env!("CARGO_PKG_VERSION"),
        description = env!("CARGO_PKG_DESCRIPTION"),
    );
}

/// Loop cadence: we wake up at most every 100ms.
const TICK: Duration = Duration::from_millis(100);

/// The main loop: draw (if needed), wait, react, keep the state alive.
fn run(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    let mut needs_redraw = true; // draw at least once at startup

    while !app.should_quit {
        if needs_redraw {
            terminal.draw(|frame| ui::render(frame, app))?;
            needs_redraw = false;
        }

        // `poll(TICK)`: wait AT MOST 100ms for an event to arrive (otherwise we
        // fall through below anyway, to keep the state alive).
        if event::poll(TICK)? {
            match event::read()? {
                // A key was pressed (we ignore releases).
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    // Eight modes, by priority: input, yes/no prompt, label
                    // picker, help, detail, filters, columns, normal.
                    if app.is_input_mode() {
                        handle_input_key(app, key.code);
                    } else if app.confirm.is_some() {
                        handle_confirm_key(app, key.code);
                    } else if app.label_picker.is_some() {
                        handle_label_picker_key(app, key.code);
                    } else if app.show_help {
                        app.toggle_help(); // any key closes the help
                    } else if app.detail.is_some() {
                        handle_detail_key(app, key.code);
                    } else if app.filter_panel_open {
                        handle_filter_panel_key(app, key.code);
                    } else if app.column_panel_open {
                        handle_column_panel_key(app, key.code);
                    } else {
                        handle_normal_key(app, key.code);
                    }
                    needs_redraw = true;
                }
                // Terminal resized → we must redraw everything.
                Event::Resize(_, _) => needs_redraw = true,
                _ => {}
            }
        }

        // Collect the background thread's results and animate the spinner. Returns
        // `true` if there is something new to display.
        if app.on_tick() {
            needs_redraw = true;
        }
    }
    Ok(())
}

/// Shortcuts in normal mode (list navigation).
fn handle_normal_key(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Char('q') => app.request_quit(),
        KeyCode::Char('j') | KeyCode::Down => app.next(),
        KeyCode::Char('k') | KeyCode::Up => app.previous(),
        KeyCode::PageDown => app.page_down(),
        KeyCode::PageUp => app.page_up(),
        KeyCode::Home => app.first(),
        KeyCode::End => app.last(),
        KeyCode::Char('r') => app.refresh(),
        KeyCode::Char('a') => app.cycle_auto_refresh(),
        KeyCode::Char('A') => app.disable_auto_refresh(),
        KeyCode::Char('U') => app.ask_upgrade(),
        // enter goes one level deeper (see `App::enter_action`); `o` goes
        // straight to GitHub, on every tab.
        KeyCode::Enter => match app.enter_action() {
            EnterAction::Clone => app.ask_clone(),
            EnterAction::Detail => app.open_detail(),
            EnterAction::More => app.load_selected_more(),
            EnterAction::Browser => open_selected(app),
        },
        KeyCode::Char('o') => open_selected(app),
        KeyCode::Char(' ') => app.toggle_tick(),
        KeyCode::Char('f') => app.toggle_filter_panel(), // opens the panel
        KeyCode::Char('c') => app.toggle_column_panel(),
        KeyCode::Char('?') => app.toggle_help(),
        KeyCode::Char('/') => app.start_search(),
        // k9s's reflex: esc drops the search without reopening the prompt.
        KeyCode::Esc => app.clear_search(),
        KeyCode::Tab => app.next_tab(),
        KeyCode::Char('1') => app.set_tab(Tab::Prs),
        KeyCode::Char('2') => app.set_tab(Tab::Runs),
        KeyCode::Char('3') => app.set_tab(Tab::Issues),
        KeyCode::Char('4') => app.set_tab(Tab::Repos),
        KeyCode::Char('5') => app.set_tab(Tab::Releases),
        // "Mine" on either tab: my PRs, or the runs of my PRs.
        KeyCode::Char('m') => app.toggle_mine(),
        _ => {}
    }
}

/// Keys in the detail view. `?` and `q` work as everywhere, and `U` as in
/// the list: the header, which announces it, stays on screen; the list's
/// own keys (tab, 1-5, f, c, m, /) wait until `esc`.
fn handle_detail_key(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Esc => app.close_detail(),
        KeyCode::Char('q') => app.request_quit(),
        KeyCode::Char('?') => app.toggle_help(),
        KeyCode::Char('U') => app.ask_upgrade(),
        KeyCode::Char('r') => app.reload_detail(),
        // One level deeper again, or straight there: the section's page.
        KeyCode::Enter | KeyCode::Char('o') => {
            if let Some(url) = app.detail_url() {
                open_url(&url);
            }
        }
        _ => {
            // The other keys move the text: the list is not on screen, so
            // the arrows scroll rather than pick a row.
            let Some(view) = app.detail.as_mut() else {
                return;
            };
            match code {
                KeyCode::Char(' ') => view.toggle_folded(),
                KeyCode::Right | KeyCode::Char('l') => view.next_section(),
                KeyCode::Left | KeyCode::Char('h') => view.prev_section(),
                KeyCode::Down | KeyCode::Char('j') => view.scroll_by(1),
                KeyCode::Up | KeyCode::Char('k') => view.scroll_by(-1),
                KeyCode::PageDown => view.page_down(),
                KeyCode::PageUp => view.page_up(),
                KeyCode::Home => view.home(),
                KeyCode::End => view.end(),
                _ => {}
            }
        }
    }
}

/// Keys in the filter panel.
fn handle_filter_panel_key(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Esc | KeyCode::Char('f') => app.close_filter_panel(),
        KeyCode::Char('q') => app.request_quit(),
        KeyCode::Down | KeyCode::Char('j') => app.filter_cursor_next(),
        KeyCode::Up | KeyCode::Char('k') => app.filter_cursor_prev(),
        KeyCode::Right | KeyCode::Char('l') => app.filter_change(true),
        KeyCode::Left | KeyCode::Char('h') => app.filter_change(false),
        KeyCode::Char(' ') => app.filter_change(true),
        KeyCode::Enter => app.filter_activate(),
        _ => {}
    }
}

/// Keys in the label picker. The letters narrow the list, so only the arrows
/// move, and `q` types a q.
fn handle_label_picker_key(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Esc => return app.close_label_picker(),
        KeyCode::Enter => return app.commit_label_picker(),
        _ => {}
    }
    let Some(picker) = &mut app.label_picker else {
        return;
    };
    match code {
        KeyCode::Down => picker.down(),
        KeyCode::Up => picker.up(),
        KeyCode::Char(' ') => picker.toggle(),
        KeyCode::Backspace => picker.backspace(),
        KeyCode::Char(c) => picker.push(c),
        _ => {}
    }
}

/// Shortcuts of the column panel (key `c`). The list is vertical but the table
/// is horizontal: the top of the list is the leftmost column, so `↑`/`k` moves
/// (the cursor, or the grabbed column) towards the LEFT, `↓`/`j` towards the
/// RIGHT.
///
/// Two modes, tracked by `App::column_grabbed`: browsing (the default), and
/// "grabbed" after `space` — a direct-manipulation gesture that replaces the
/// earlier uppercase `J`/`K` move keys. While grabbed, the same `↑`/`↓` move
/// the focused column instead of the cursor; `space` drops it again.
fn handle_column_panel_key(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Char('q') => app.request_quit(),
        // Always closes, grabbed or not: `close_column_panel` clears the
        // grab flag itself, so leaving the panel never leaves it stale.
        KeyCode::Char('c') => app.close_column_panel(),
        // Esc drops first if grabbed (so a second esc is needed to close);
        // otherwise it closes the panel right away.
        KeyCode::Esc => {
            if app.column_grabbed {
                app.column_drop();
            } else {
                app.close_column_panel();
            }
        }
        // Toggling the flag IS grabbing when not grabbed, and dropping when
        // already grabbed — one call covers both directions.
        KeyCode::Char(' ') => app.column_grab_toggle(),
        KeyCode::Enter => {
            if app.column_grabbed {
                app.column_drop();
            } else {
                app.column_toggle();
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if app.column_grabbed {
                app.column_move(false);
            } else {
                app.column_cursor_next();
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if app.column_grabbed {
                app.column_move(true);
            } else {
                app.column_cursor_prev();
            }
        }
        _ => {}
    }
}

/// Keys in text input mode (author / search).
fn handle_input_key(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Esc => app.input_cancel(),
        KeyCode::Enter => app.input_commit(),
        KeyCode::Backspace => app.input_backspace(),
        KeyCode::Char(c) => app.input_push(c),
        _ => {}
    }
}

/// Keys on a yes/no prompt: only an explicit `y` says yes.
fn handle_confirm_key(app: &mut App, code: KeyCode) {
    match code {
        KeyCode::Char('y' | 'Y') => app.confirm_yes(),
        KeyCode::Char('n' | 'N') | KeyCode::Esc => app.confirm_no(),
        _ => {}
    }
}

/// Opens the selected item (PR or run) in the browser.
fn open_selected(app: &App) {
    if let Some(url) = app.selected_url() {
        open_url(&url);
    }
}

/// Opens a URL with the system's native opener. `#[cfg(...)]` selects the
/// code compiled per OS: only one of these three lines exists in the binary.
fn open_url(url: &str) {
    if !is_web_page(url) {
        return;
    }
    // `let _ =`: we ignore the Result (if it fails, we don't break the TUI).
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(url).status();

    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(url).status();

    // Not `cmd /C start`: cmd reads `&`, `|` or `%VAR%` in its arguments as
    // its own syntax, and a URL may hold them. rundll32 hands the URL to
    // the default browser with no shell in between.
    #[cfg(target_os = "windows")]
    let _ = Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .status();
}

/// A web page, the only thing gh-ui opens: the URLs come from GitHub, but
/// another scheme handed to the opener (`file:`, a custom protocol) would
/// run whatever the OS associates with it.
fn is_web_page(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `U` (shift) asks before upgrading; `u` stays free.
    #[test]
    fn shift_u_opens_the_upgrade_prompt() {
        let mut app = App::new(PathBuf::from("."));
        app.update = update::Update::Available("v0.5.2".to_string());

        handle_normal_key(&mut app, KeyCode::Char('u'));
        assert_eq!(app.confirm, None);

        handle_normal_key(&mut app, KeyCode::Char('U'));
        assert_eq!(
            app.confirm,
            Some(app::Confirm::Upgrade {
                version: "v0.5.2".to_string()
            })
        );
    }

    /// In the label picker the letters are text, `q`, `j` and `k` included.
    #[test]
    fn letters_narrow_the_label_picker_and_space_ticks() {
        let mut app = App::new(PathBuf::from("."));
        let known = ["quick win".to_string(), "bug".to_string()];
        app.label_picker = Some(labels::LabelPicker::new(
            "api".to_string(),
            &[],
            Some(&known),
        ));
        for key in ['q', 'u', ' '] {
            handle_label_picker_key(&mut app, KeyCode::Char(key));
        }

        assert!(!app.should_quit);
        let picker = app.label_picker.as_ref().unwrap();
        assert_eq!(picker.search, "qu");
        assert_eq!(picker.rows(), [("quick win", true)]);

        handle_label_picker_key(&mut app, KeyCode::Esc);
        assert!(app.label_picker.is_none());
    }

    /// The detail view keeps the header, chip included: `U` works there too.
    #[test]
    fn shift_u_works_in_the_detail_view() {
        let mut app = App::new(PathBuf::from("."));
        app.update = update::Update::Available("v0.5.2".to_string());
        let key = detail::DetailKey::Pr {
            repo: "api".to_string(),
            number: 412,
        };
        app.detail = Some(detail::DetailView::new(key, "t".to_string()));

        handle_detail_key(&mut app, KeyCode::Char('U'));

        assert_eq!(
            app.confirm,
            Some(app::Confirm::Upgrade {
                version: "v0.5.2".to_string()
            })
        );
        assert!(
            app.detail.is_some(),
            "the view stays open behind the prompt"
        );
    }

    /// When `exec` fails, the hint names the very command gh-ui ran.
    #[test]
    fn the_upgrade_hint_is_the_command_itself() {
        assert_eq!(
            command_line(&gh::upgrade_command()),
            "gh extension upgrade gh-ui"
        );
    }

    /// Only a web page reaches the system's opener: another scheme
    /// (`file:`, a custom protocol) would run whatever the OS associates
    /// with it.
    #[test]
    fn only_a_web_page_is_opened() {
        assert!(is_web_page("https://github.com/acme/api/pull/12"));
        assert!(is_web_page("http://ghe.corp/team/svc"));
        assert!(!is_web_page("file:///etc/passwd"));
        assert!(!is_web_page("javascript:alert(1)"));
        assert!(!is_web_page(""));
    }
}
