# Fork features

This fork ([marcos-venicius/helix](https://github.com/marcos-venicius/helix)) is upstream
[Helix](https://github.com/helix-editor/helix) plus the features below. They are not part of
upstream, so please report issues with them here. Everything else works and is documented exactly
as in the [Helix documentation](https://docs.helix-editor.com/).

- [Claude Code popup](#claude-code-popup)
- [Side by side git diff](#side-by-side-git-diff)
- [Git commit log](#git-commit-log)
- [Staged files in the changed files picker](#staged-files-in-the-changed-files-picker)
- [File explorer side panel](#file-explorer-side-panel)
- [Markdown table formatting](#markdown-table-formatting)
- [Binary files are not opened](#binary-files-are-not-opened)
- [Blacksite theme](#blacksite-theme)
- [Sereno themes](#sereno-themes)

To build and install the fork, from the `marcos` branch:

```sh
cargo install --path helix-term --locked
```

## Claude Code popup

Runs [Claude Code](https://code.claude.com/) in a terminal embedded in a popup. Claude gets the
current file, line and selection as context. Sessions keep running in the background when the popup
is hidden, so you can switch between Claude and the code without losing the conversation. The
`claude` CLI must be installed and in `PATH`.

### Usage

| Keys / command | Action |
| --- | --- |
| `space i`, `:claude` (alias `:ai`) | Toggle the popup. The first time, start a session with the current file, line and selection as context. |
| `space I` | Pick one of the running sessions, or start a new one. |
| `:claude <prompt>` | Start a new session and send `<prompt>` as the first message. |
| `C-\` (inside the popup) | Hide the popup. The session keeps running. |

When you reopen a session with something selected, a reference to the selection such as
`@src/main.rs#L10-20` (or `#L10` for a single line) is pasted into Claude's prompt, without sending
it, so you can ask about that spot. With nothing selected (only the cursor), the popup just opens
and nothing is pasted. Reopening with the same selection again pastes nothing.

Every other key, the mouse and pastes go to Claude, so its own shortcuts work in the popup.
Examples: `PageUp`/`PageDown` or the mouse wheel to scroll, `C-o` for the transcript, `/exit` to end
the session.

Buffers without unsaved changes are reloaded from disk when the popup is hidden or a session ends,
so Claude's edits show up in the editor. A new session can't be started from a buffer with unsaved
changes, to avoid conflicting with Claude's edits on disk.

Sessions live until Claude exits or the editor closes. Closing and reopening Helix always starts
fresh.

### Limitations

- Keys are sent with the legacy terminal encoding, which can't tell `C-S-c` from `C-c`. So
  `C-S-<key>` shortcuts reach Claude as `C-<key>`. `S-Enter` and `A-Enter` are sent as `ESC CR`,
  which Claude treats as a newline.
- Claude keeps running while the popup is hidden, so it can change a file you are editing. A buffer
  with unsaved changes is not reloaded, and `:w` will warn that the file changed on disk.
- Claude tracks the mouse, so text can't be selected with the mouse in the popup.

### Ideas

- A file watcher that reloads buffers as soon as Claude changes them, rather than only when the
  popup hides. It could use the `notify` crate to watch open documents, send change events to the
  application event loop, reload buffers without unsaved changes (same logic as
  `reload_documents`) and warn for the others. Helix's own writes would be ignored by comparing the
  mtime with `Document::last_saved_time`. This would be opt-in, e.g. `editor.auto-reload = true`.
- The kitty keyboard protocol in the embedded terminal, so `C-S-<key>` and `S-Enter` are sent
  natively.
- Answers to OSC 10/11 color queries with the theme colors, so Claude picks a matching light or
  dark theme.
- Running sessions shown in the statusline.

## Side by side git diff

Shows a file's HEAD version (left) next to its current contents (right), read-only. Changed lines
are aligned, with `╱` filler where one side has no line. Both sides get syntax highlighting, and
within a changed line, only the words that changed are highlighted. When the file is open with
unsaved changes, the right side shows the buffer and its title says `[modified]`.

The diff can also be inline, in a single column: unchanged lines once, with both line numbers, and
in each hunk its removed lines followed by its added lines. `i` switches between the two layouts,
and [`[editor.diff-view]`](#configuration) sets the one a diff opens with.

The titles on top only have the file name (`HEAD: main.rs`, `Working tree: main.rs`), so a long
path doesn't hide it, and the line below them has the whole path. Inline, the titles are joined
with an arrow (`HEAD: main.rs → Working tree: main.rs`), and the path is shown once, or as
`old → new` for a renamed file.

### Usage

| Keys | Action |
| --- | --- |
| `space =` | Open the diff of the current file. |
| `C-g` in the changed files picker (`space g`) | Open the diff of the selected file on top of the picker: closing the diff goes back to the picker. `Enter` still opens the file. |

Inside the diff:

| Keys | Action |
| --- | --- |
| `n` / `N` | Next / previous hunk |
| `]f` / `[f` | Next / previous file of the picker the diff was opened from (changed files or a commit's files), in its order and filter. Stops at the first and last file, without wrapping around. Closing the diff goes back to the picker on that file |
| `j` / `k`, `C-d` / `C-u`, `C-f` / `C-b`, `PageDown` / `PageUp`, mouse wheel | Scroll |
| `gg` / `ge`, `G` | Top / bottom |
| `h` / `l`, `0` | Scroll horizontally, back to the start of the line |
| `gh` / `gl` | Scroll horizontally all the way to the start / to the end of the longest line |
| `w` | Wrap long lines, or scroll them horizontally again |
| `i` | Switch between side by side and inline, keeping the same line at the top. The next diffs open the same way until Helix is closed, whatever the configuration says |
| `Enter` | Close the diff (and the picker it was opened from) and open the file at the current hunk |
| `?` | Show these keys, until the next key |
| `q`, `Esc` | Close |

The footer, like a statusline, shows the current hunk (e.g. `hunk 2/5`), whose line numbers are
bold, and the layout (`side by side` or `inline`, with `· wrap` when long lines wrap). Between
them it shows the editor's messages, which the diff would otherwise cover, until the next key. The keys
aren't listed on screen: `?` shows them in the editor's info box, and `g`, `]` and `[` show the
keys that can follow them, like in the editor (unless `editor.auto-info` is off).

`]f` and `[f` are for reviewing a change file by file: open the first file's diff with `C-g` in
`space g` (or `Enter` in a commit's files), then step through the others without going back to the
picker. They also work while a diff is still being computed, to skip a file quickly. A file that
can't be shown (binary, no changes) leaves the current diff on screen with a message; the next step
goes on from it.

New files (untracked or staged) only have a right side, and deleted files only have a left side.
Renamed files are compared with their old path in HEAD.

Long lines wrap when soft wrap is on for the file, as in the editor: the setting of its buffer when it
is open, otherwise `soft-wrap.enable` of its language or of `[editor.soft-wrap]`. Continuation lines
have no line number, and scrolling goes one screen line at a time, so a line taller than the screen
can be read whole. `w` switches between wrapping and horizontal scrolling.

Jumping to a hunk keeps 3 lines of context above it. With wrapping, those are screen lines, and a
long changed line is scrolled to the screen line of its first changed word, so the change is always
on screen even when the lines around it are paragraphs.

Both versions are highlighted in the background, in parallel, so a large file doesn't freeze the
editor: the diff opens at once with a "Computing the diff…" message and fills in when it's ready.
`q`/`Esc` meanwhile cancels it. An unchanged file says "No changes" right away.

### Configuration

```toml
[editor.diff-view]
layout = "side-by-side" # how a diff opens: "side-by-side" or "inline"
```

`i` overrides it for the rest of the session.

### Limitations

- Binary files can't be shown.
- `]f` / `[f` only work in a diff opened from a picker: the diff of `space =` has no list of files.
- Lines wrap at the last column, not at word boundaries, and without the `wrap-indicator`.
- A line ending change (CRLF ↔ LF) marks every line as changed.
- The background tints need a theme with true colors. With other themes, only the changed words are
  marked (reversed).

### Ideas

- Search inside the diff.
- Fold long runs of unchanged lines.
- Stage or revert a hunk from the diff.
- Show the file's position in the list (e.g. `file 3/12`) in the footer.

## Git commit log

A picker of the commits reachable from HEAD, newest first, with their short id, date and time (in
the author's time zone), author and summary. Choosing a commit lists the files it changed, and
choosing a file opens the
[side by side diff](#side-by-side-git-diff) of that file in the commit: its version in the
commit's parent on the left, in the commit on the right.

### Usage

| Keys | Action |
| --- | --- |
| `space l`, `:git-log` | Open the commit picker. Typing filters by summary; `%commit`, `%author`, `%date` filter by the other columns. |
| `Enter` in the commit picker | List the files changed by the commit, on top of the commit picker. The status line shows the commit. |
| `Enter`, `C-g` in the files picker | Open the diff of the file, on top of the files picker. |
| `C-s` / `C-v` in the files picker | Open the file as it is now in a split, closing both pickers. |
| `q`, `Esc` in the diff | Back to the files picker. |
| `]f` / `[f` in the diff | Diff of the next / previous file of the commit. |
| `Esc` in the files picker | Back to the commit picker. |
| `Enter` in the diff | Open the file as it is now, at the current hunk, closing both pickers. |

The diff keys are the same as in the [side by side diff](#side-by-side-git-diff). Renames are
detected, so a renamed file is compared with its old path.

### Limitations

- Merge commits are compared with their first parent only.
- `Enter` in the diff opens the file as it is now in the working tree, so the line it jumps to may
  have moved since the commit. Files deleted since then can't be opened.
- Only the history of HEAD is listed, sorted by commit time; there's no graph.
- In a shallow clone, the oldest commit can't be shown: its parent isn't in the repository.

### Ideas

- List the commits that changed the current file.
- Show the commit message and stats in a preview.
- Pick another branch or a range.

## Staged files in the changed files picker

Upstream's changed files picker (`space g`) only lists unstaged changes, so files disappear from it
as soon as they are `git add`ed. In this fork it lists every change compared to HEAD, like
`git status`, staged or not:

- new files that are staged are listed as `+ added` (unstaged ones stay `+ untracked`);
- staged renames (`git mv`) are listed as renamed;
- a file that is staged and then changed again is listed once;
- a file that is added and then deleted from disk is not listed, since it matches HEAD again.

## File explorer side panel

A file tree in a panel on the left of the editor, rooted at the working directory. The editor area
shrinks to make room for it. Files and directories ignored by git (`.gitignore` files, including
nested ones and the ones of parent directories, `.git/info/exclude` and the global excludes file)
are shown dimmed instead of hidden. The `.git` directory is never listed.

The panel grows past its configured width to fit the widest visible name, up to half the screen;
turn `grow-with-content` off to keep it at the configured width and scroll sideways instead
(`zh`/`zl`, shift + mouse wheel).

Entries have file type icons (Nerd Font glyphs, colored by type), and the file of the current buffer
is shown in bold. While the panel isn't focused, it follows the current buffer: switching to another
file (a picker, `:open`, `gd`, ...) expands the tree down to it and selects it, unless the file is
inside a directory ignored by git (`target`, `node_modules`).

Files changed in git are marked like in VS Code's explorer: the name takes the color of the change
and a letter shows on the right, at least one column away from the name: `M` modified, `A` added
(staged), `U` untracked, `R` renamed and `!` in conflict. Directories holding changes, deleted files included, show a `●` in the color of
their most important change (conflict, then modified, deleted, renamed, added, untracked).

`space e` takes the place of upstream's file explorer picker, which is still there as the
`file_explorer` command in the command palette (`space ?`), and on `space .` for the current
buffer's directory. The commands behind the keys are `toggle_explorer` (`space e`) and
`focus_explorer` (`space E`). `toggle_explorer` used to be on `space E` and also focused an open
panel; a keymap of your own that binds it now only opens and closes the panel, so bind
`focus_explorer` for that.

### Usage

| Keys | Action |
| --- | --- |
| `space e` | Open and focus the panel, or close it. Closing leaves the focus where it was, or gives it back to the editor if the panel had it. |
| `space E` | Focus the panel, opening it if needed. When the panel already has the focus, give it back to the editor and keep the panel open. |
| `j`/`k`, arrows | Move. `C-d`/`C-u` move half a page, `gg`/`ge` (or `G`) go to the top/bottom. |
| Mouse wheel | Scroll the list, like in the editor: the view moves right away by `scroll-lines`, and the selection is dragged along only when it would leave the screen. Works without focusing the panel. |
| `l`, `Right` | Expand a directory (or move into an expanded one), open a file. |
| `h`, `Left` | Collapse a directory, or go to the parent directory. |
| `Enter`, mouse click | Expand/collapse a directory, open a file. |
| `a` | Create a file in the selected directory (or next to the selected file). Missing parent directories are created, and a name ending in `/` creates a directory. |
| `r` | Rename. The new name may contain `/` to move the entry to a subdirectory. Changing only the case of a name works on case-insensitive filesystems too. |
| `x`, then `p` | Cut the selected entry, then move it into the selected directory (or next to the selected file). |
| `d`, then `y` | Delete the selected file or directory (directories are deleted recursively). Any other key or a click cancels. |
| `R` | Read the whole tree from disk again. |
| `H` | Show/hide git ignored files for this session. |
| `zz`/`zc`, `zt`, `zb` | Scroll so the selected entry is in the center, at the top or at the bottom. |
| `zj`/`zk` | Scroll down/up one row. |
| `zh`/`zl`, shift + mouse wheel | Scroll sideways, to read names cut by the width of the panel. The git markers stay in place. |
| `gh`/`gl` | Scroll sideways all the way to the start / to the end of the longest name on screen. |
| `]g`/`[g` | Go to the next/previous file changed in git, below/above the selected entry in the order of the tree. Collapsed directories on the way are expanded, the file isn't opened. Stops at the last/first one, without wrapping around. |
| `?` | Show the keys in the status line. |
| `Esc`, `C-w l` | Give the focus back to the editor. From the leftmost view, `C-w h` focuses the panel again. |
| `q` | Close the panel. |

Keys that lead to a picker, a prompt or the panel keep working while the panel is focused: `:`,
and in the space menu (wherever it is mapped) the pickers, `space e`, `space E`, global search, the
command palette, the Claude Code popup and the git diff view. `jump_view_right` (`C-w l`, `space w l`)
goes back to the editor. Other keys the panel doesn't use are ignored, and other space menu entries
(`space p`, `space c`, `space w`, ...) cancel the menu, so they can't edit the buffer behind the
panel. Terminal pastes are ignored too. A sticky menu entered before focusing the
panel keeps its keys until `Esc`. Clicking the panel in insert mode goes back to normal mode.

The panel gives the focus back to the editor as soon as the editor moves to another view, buffer or
selection: opening a file from the panel, a picker or `:open`, a jump within the same file (symbol
picker, `:42`), or clicking in the editor. Opened files show in the current view.

Renames, moves, creations and deletions go through the same code as `:move`, so language servers
are notified (`willRename`, `didCreate`, ...). Open buffers follow renamed and moved files,
including files inside a moved directory. Deleting a file closes its buffers, and deleting is
refused when one of them has unsaved changes. Moves and renames never overwrite an existing file.

The tree is updated from disk when the panel gets the focus and after each operation. Directory
listings of the expanded directories are kept: only the directories whose modification time changed
(or their `.gitignore`'s, with everything below it) are read again. `R` reads everything again,
and so do `:reload` and `:reload-all`, even with the panel unfocused. When the working directory
changes (`:cd`), the tree follows it on the next update.

The git status is read in the background (the same as `space g`) on each of those updates and when
a buffer is saved.

### Configuration

```toml
[editor.explorer]
width = 30               # columns, at most half of the screen
hide-gitignored = false  # hide git ignored files instead of dimming them
icons = true             # file type icons; needs a Nerd Font, turn off otherwise
auto-reveal = true       # follow the current buffer while the panel isn't focused
git-status = true        # mark files changed in git and the directories holding them
grow-with-content = true # grow past `width` to fit the widest visible name, up to half the screen
```

Theme scopes: `ui.explorer` (background, defaults to `ui.background`), `ui.explorer.ignored`
(ignored entries, defaults to `ui.text.inactive`, or dim text), `ui.text.directory` (directories),
`ui.selection` (selected entry while focused), `ui.cursorline.primary` (selected entry while not
focused) and `ui.window` (separator). The git markers use the scopes of the changed files picker:
`diff.plus` (added, untracked), `diff.delta` (modified), `diff.delta.moved` (renamed), `diff.minus`
(deleted) and `diff.delta.conflict` (conflict).

### Limitations

- The tree doesn't watch the disk: files created outside the panel show up on the next update
  (focusing the panel or `R`). The same goes for the git status after a git command run outside
  the editor (`git commit`, `git checkout`).
- Changes to the global git excludes file or `.git/info/exclude`, and to a `.gitignore` of a
  directory above the working directory, are only picked up by `R`.
- One entry at a time: there is no multi-selection for moving or deleting several files.
- Deleting is permanent, there is no trash.
- Directories are read on the UI thread. That takes about 1 ms per 1,000 entries (see
  `cargo bench -p helix-term --features bench --bench explorer`), so only a directory with tens of
  thousands of entries, or a slow network filesystem, pauses the editor noticeably.
- Copying files isn't supported, only moving.
- Icons need a terminal font patched with [Nerd Fonts](https://www.nerdfonts.com/); without one
  they show as boxes, so set `icons = false`. Their colors are fixed, not taken from the theme, and
  file types without a known icon get a generic file icon.

### Ideas

- Copy and paste (`c`/`p`), and a multi-selection for batch moves and deletions.

## Markdown table formatting

Formats Markdown tables: pads the cells so the columns line up and rewrites the delimiter row to
match, keeping each column's alignment (`:--`, `:-:`, `--:`). It works in any buffer, not only
Markdown files.

```text
| Step | Owner | Due |            | Step           | Owner  | Due |
|-|:-:|-:|                        | -------------- | :----: | --: |
| Sync upstream | marcos | Mon | → | Sync upstream  | marcos | Mon |
| Build and test | CI |           | Build and test |   CI   |     |
```

### Usage

| Keys / command | Action |
| --- | --- |
| `space t`, `:format-table` | Format the tables touched by the selections. |

A table is always formatted as a whole, so a cursor anywhere inside it is enough. To format every
table in a file, select it all first (`%`, then `space t`). Each selection can touch several tables:
text between them is left as is. The cursors stay on their lines.

What is formatted:

- A table is a block of consecutive lines containing a `|`. Its second line must be a delimiter row
  (`---`, with optional colons). Without one, if every line starts with `|`, a delimiter row is
  inserted after the first line, so a table can be written without it.
- Outer pipes are optional in the input and always added in the output. `\|` doesn't split cells.
- Rows with fewer cells than the widest row are padded with empty cells. Columns are at least three
  characters wide, the minimum for a delimiter.
- Wide characters (CJK, emoji) are measured by their display width.
- The indentation of the first line is used for the whole table, so tables in list items keep
  their place.

### Limitations

- A `|` inside a code span splits the cell, as in GitHub's renderer: escape it as `\|`.
- A line of prose containing `|` right above or below a table is taken as part of it. Leave an
  empty line between them, which Markdown needs anyway.
- Text that isn't a table (no delimiter row and lines not starting with `|`) is left as is, and the
  status line says there is no table to format.

### Ideas

- Format the table on save in Markdown files, as an opt-in setting.
- Commands to add, delete and move columns, and to move between cells with `Tab`.

## Binary files are not opened

Upstream Helix opens any file as text, so an image, an executable or a zip turns into a buffer
full of garbage that can be edited and saved, corrupting the file. The fork refuses to open binary
files: the buffer isn't created and the status line says
`binary file can't be opened: <path>`.

### Usage

Nothing to configure. It applies to every way of opening a file: the command line, `:open`, the
file and changed files pickers, the file explorer, `gf`, goto definition and the other LSP jumps.

With several files on the command line (`hx logo.png notes.txt`), the text files open and the
binary ones are listed in a single message. If all of them are binary, Helix starts with an empty
buffer.

A file is binary when its first kilobyte has a NUL byte, or it starts with the PDF or PNG magic
number. That covers executables, archives and most image formats. Files starting with a byte-order
mark are text (UTF-16 and UTF-32 have NUL bytes). This is the same check upstream uses to show
`<Binary file>` in the picker preview.

### Limitations

- Binary formats with no NUL byte in their first kilobyte are still opened as text.
- Text files with a NUL byte near the start (some logs, or UTF-16 without a byte-order mark) are
  refused too, and there is no way to force them open.
- A file that becomes binary while it is open is still reloaded as text.

### Ideas

- A `:open!` (or a config option) to force a binary file open as text.
- A read-only hex view instead of the error.
- Open the file with the system's default application, as `gf` already does for binary file URLs.

## Blacksite theme

A near-black dark theme with green phosphor accents: green keywords, cyan functions, amber strings
and a green, amber or cyan cursor and status line for normal, insert and select mode.

### Usage

```toml
theme = "blacksite"
```

Or `:theme blacksite` to try it.

### Limitations

- It needs true colors. On a 256 color terminal the near-black shades collapse into each other.

## Sereno themes

A pair of themes, `sereno_light` for a lit room and `sereno_dark` for a dim one, with the same
roles in both: blue functions, purple keywords, green strings, teal types and orange constants.
They are built for legibility: the syntax colors share one perceived lightness (OKLCH), so none
stands out more than the others, and each keeps its contrast on the changed word highlight of the
[git diff](#side-by-side-git-diff). They are the themes of the
[fork's page](https://marcos-venicius.github.io/helix/) and of its screenshots.

### Usage

```toml
theme = "sereno_light" # or "sereno_dark"
```

Or `:theme sereno_light` / `:theme sereno_dark` to try them. Matching colors for Alacritty and tmux
live in the config-manager dotfiles, which switch between the two with the system theme.

### Limitations

- They need true colors. On a 256 color terminal the warm grays of the background, the panels and
  the cursor line collapse into each other.
