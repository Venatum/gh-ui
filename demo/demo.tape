# The README's GIF. Run through ./demo/record.sh, which sets DEMO_PATH,
# DEMO_HOME and DEMO_WORKSPACE: running `vhs demo/demo.tape` directly would
# show the real account and the real repos.

Output assets/demo.gif

Set Shell "bash"
Set FontSize 14
Set Width 1400
Set Height 780
Set Padding 12
Set Theme "Catppuccin Mocha"
Set TypingSpeed 80ms

Hide
Type `export PATH="$DEMO_PATH" HOME="$DEMO_HOME" PS1="$ " && unset GH_NO_EXTENSION_UPDATE_NOTIFIER && cd "$DEMO_WORKSPACE" && clear`
Enter
Show

Type "gh ui"
Sleep 400ms
Enter
Sleep 3s

# PRs: the State glyphs first, then move around, search, only mine.
Down 3
Sleep 800ms
Type "/"
Sleep 400ms
Type "fix"
Sleep 1.5s
Enter
Sleep 1s
Escape
Sleep 800ms

# The PR under the cursor, read without leaving gh-ui: its sections, then
# the reviews folded in Comments, unfolded with space.
Enter
Sleep 3s
Right
Sleep 1.5s
Right
Sleep 1.5s
Right
Sleep 2s
Type " "
Sleep 2s
Escape
Sleep 1s

# A Dependabot PR: its release notes and commits folded, as on GitHub,
# then unfolded with space.
Down@50ms 13
Sleep 600ms
Enter
Sleep 3s
Type " "
Sleep 3.5s
Escape
Sleep 1s

Type "m"
Sleep 2s
Type "m"
Sleep 1s

# One repo and one of its labels, ticked in a list rather than typed. The next
# repo has no filter yet; coming back finds the label again.
Type "f"
Sleep 800ms
Right
Sleep 1.2s
Down@80ms 7
Sleep 500ms
Enter
Sleep 1.8s
Type "bug"
Sleep 800ms
Type " "
Sleep 1s
Enter
Sleep 1.8s
Up@80ms 7
Sleep 400ms
Right
Sleep 2s
Left
Sleep 2.5s
Left
Sleep 1s
Type "f"
Sleep 800ms

# Actions: the runs of those PRs.
Type "2"
Sleep 2.5s

# Issues: the ones assigned to me, from the filters panel.
Type "3"
Sleep 2s
Type "f"
Sleep 800ms
Down 2
Sleep 500ms
Right
Sleep 1.5s
Type "f"
Sleep 2s

# Repos: my public repos, then an org's, with what is already cloned.
Type "4"
Sleep 2.5s
Type "f"
Sleep 800ms
Right
Sleep 1.2s
Down
Right
Sleep 600ms
Down
Right
Sleep 1s
Type "f"
Sleep 3s

# Releases: each repo's latest, and the commits waiting for the next one.
Type "5"
Sleep 3.5s

# gh-ui's own new release, announced in the header: U, then y, upgrades it
# on quit.
Type "U"
Sleep 2s
Type "y"
Sleep 2.5s

# Quit off camera: the GIF loops back from the Releases tab, not a shell.
Hide
Type "q"
Sleep 500ms
