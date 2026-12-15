//! A file tree in a side panel on the left of the editor, opened and closed with `space e` and
//! focused with `space E`. Files ignored by git are dimmed (or hidden with
//! `editor.explorer.hide-gitignored`), files changed in git are marked (see the `git_status`
//! module), and the panel can create, rename, move (cut and paste) and delete files.
//!
//! The panel lives in [`EditorView`], which shrinks the editor area to make room for it and hands
//! it the keys while it is focused. Keys the panel doesn't use go to the editor keymap only when
//! they lead to a command that opens a picker or a prompt (`space f`, `:`, ...), never to one that
//! would edit the buffer hidden behind the panel. The panel gives the focus back as soon as the
//! editor moves to another view, buffer or selection (a picker opened a file, `:42`, ...).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::bail;
use helix_core::unicode::width::UnicodeWidthChar;
use helix_core::Selection;
use helix_view::document::Mode;
use helix_view::editor::Action;
use helix_view::graphics::{Modifier, Rect, Style};
use helix_view::input::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use helix_view::{current_ref, doc, DocumentId, Editor, ViewId};
use tui::buffer::Buffer as Surface;

use crate::commands;
use crate::compositor;
use crate::job::Callback;
use crate::keymap::{KeyTrie, KeyTrieNode, Keymaps};
use crate::ui::{self, EditorView, PromptEvent};
use crate::{ctrl, key};

mod git_status;
mod gitignore;
mod icons;

use git_status::GitStatus;
use gitignore::{DirRules, Matcher, Outer};

const HELP: &str = "a: new (end with / for a directory)  r: rename  x: cut  p: paste  d: delete  \
                    R: refresh  H: show/hide git ignored  ]g/[g: next/previous change  g: goto  z: view  \
                    q: close  esc: back to the editor";

const VIEW_HELP: &str = "z/c: center  t: top  b: bottom  j/k: scroll  h/l: scroll sideways";

const GOTO_HELP: &str = "g: top  e: bottom  h: scroll to the start  l: scroll to the end";

/// Columns of the git markers on the right: a space after the names, the marker, and a space
/// before the separator.
const MARKER_WIDTH: u16 = 3;

/// Columns moved by a sideways scroll: two levels of indentation.
const SIDEWAYS: usize = 4;

#[derive(Clone)]
struct Node {
    path: PathBuf,
    name: String,
    depth: usize,
    is_dir: bool,
    /// Ignored by git, directly or because a parent directory is.
    ignored: bool,
}

pub struct Explorer {
    root: PathBuf,
    /// The visible tree, flattened in display order.
    nodes: Vec<Node>,
    /// Listed directories, so expanding or collapsing one doesn't read the others again.
    listings: Listings,
    /// Git's ignore rules from outside the tree.
    outer: Outer,
    expanded: HashSet<PathBuf>,
    cursor: usize,
    scroll: usize,
    /// Columns of the entries scrolled out on the left.
    hscroll: usize,
    /// `z`, `g`, `]` or `[` was pressed, the next key completes the command (`zz`, `gl`, `]g`...).
    prefix: Option<char>,
    git: GitStatus,
    /// Screen area of the panel and of its list of nodes in the last render, for mouse events.
    area: Rect,
    body: Rect,
    focused: bool,
    /// Path marked with `x`, moved by `p`.
    cut: Option<PathBuf>,
    /// `H` flips `editor.explorer.hide-gitignored` for this session.
    flip_hidden: bool,
    /// Whether `nodes` was listed with ignored files hidden.
    hiding: bool,
    /// Path waiting for the `y` that confirms its deletion.
    confirm_delete: Option<PathBuf>,
    /// The view, buffer and selection of the editor while the panel had the focus. When they
    /// change, the user went back to editing (a picker opened a file, `:42` moved the cursor...),
    /// so the panel gives the focus back.
    focus_target: Option<(ViewId, DocumentId, Selection)>,
    /// File of the current buffer last revealed by `follow`.
    followed: Option<PathBuf>,
}

/// What the panel did with a key.
pub enum KeyResult {
    Handled,
    Close,
}

impl Explorer {
    pub fn new(editor: &Editor) -> Self {
        let mut explorer = Self::empty(helix_stdx::env::current_working_dir());
        explorer.sync_focus_target(editor);
        explorer.refresh(editor);
        let current = doc!(editor).path();
        explorer.followed = current.map(Path::to_path_buf);
        if let Some(path) = current {
            explorer.reveal(path, true);
        }
        explorer
    }

    fn empty(root: PathBuf) -> Self {
        Self {
            outer: Outer::read(&root),
            root,
            nodes: Vec::new(),
            listings: HashMap::new(),
            expanded: HashSet::new(),
            cursor: 0,
            scroll: 0,
            hscroll: 0,
            prefix: None,
            git: GitStatus::default(),
            area: Rect::default(),
            body: Rect::default(),
            focused: true,
            cut: None,
            flip_hidden: false,
            hiding: false,
            confirm_delete: None,
            focus_target: None,
            followed: None,
        }
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    pub fn focus(&mut self, editor: &Editor) {
        self.focused = true;
        self.sync_focus_target(editor);
        // Files may have changed on disk while the focus was elsewhere.
        self.refresh(editor);
    }

    pub fn unfocus(&mut self) {
        self.focused = false;
        self.confirm_delete = None;
        self.prefix = None;
    }

    /// Width of the panel, leaving at least half of `available` to the editor. Grows past the
    /// configured width to fit the widest visible name, unless `explorer.grow-with-content` is off.
    pub fn width(&self, editor: &Editor, available: u16) -> u16 {
        let config = &editor.config().explorer;
        let width = if config.grow_with_content {
            config.width.max(self.content_width(editor))
        } else {
            config.width
        };
        width.min(available / 2)
    }

    /// Width needed to show the title and every visible node without truncating or scrolling
    /// sideways.
    fn content_width(&self, editor: &Editor) -> u16 {
        let show_icons = editor.config().explorer.icons;
        let show_git = editor.config().explorer.git_status;
        let widest_node = self
            .nodes
            .iter()
            .map(|node| node_width(node, self.expanded.contains(&node.path), show_icons))
            .max()
            .unwrap_or(0);
        let marker_width = if show_git
            && self
                .nodes
                .iter()
                .any(|node| self.git.get(&node.path).is_some())
        {
            MARKER_WIDTH as usize
        } else {
            0
        };
        // +1 for the separator column on the right.
        widest_node
            .max(width(&self.title()))
            .saturating_add(marker_width)
            .saturating_add(1) as u16
    }

    /// Text of the panel's title row.
    fn title(&self) -> String {
        self.root
            .file_name()
            .map(|name| format!(" {}/", name.to_string_lossy()))
            .unwrap_or_else(|| format!(" {}", self.root.display()))
    }

    fn sync_focus_target(&mut self, editor: &Editor) {
        self.focus_target = Some(focus_target(editor));
    }

    /// Gives the focus back to the editor when it shows another view, buffer or selection than
    /// when the panel last handled an event.
    fn check_focus_target(&mut self, editor: &Editor) {
        if self.focused && self.focus_target.as_ref() != Some(&focus_target(editor)) {
            self.unfocus();
        }
    }

    /// Catches up with what happened in the editor since the last render: gives the focus back,
    /// applies `hide-gitignored` and reveals the current file. Runs before the views are drawn,
    /// which depend on the focus, after every event wherever it went (a picker, a command, a job).
    pub fn update(&mut self, editor: &Editor) {
        self.check_focus_target(editor);
        if self.hiding != self.hide_ignored(editor) {
            self.refresh(editor);
        }
        if editor.config().explorer.auto_reveal {
            self.follow(doc!(editor).path());
        }
        self.git.update(&self.root, editor);
    }

    fn hide_ignored(&self, editor: &Editor) -> bool {
        editor.config().explorer.hide_gitignored != self.flip_hidden
    }

    fn selected(&self) -> Option<&Node> {
        self.nodes.get(self.cursor)
    }

    /// Updates the tree from disk, keeping the expanded directories and the selection. Only the
    /// directories that changed since they were listed are read again. The git status is always
    /// read again, in the background.
    pub fn refresh(&mut self, editor: &Editor) {
        let cwd = helix_stdx::env::current_working_dir();
        if cwd != self.root {
            self.root = cwd;
            self.outer = Outer::read(&self.root);
            self.expanded.clear();
            self.listings.clear();
            self.cursor = 0;
            self.scroll = 0;
            self.hscroll = 0;
            self.git = GitStatus::default();
        }
        drop_changed_listings(&mut self.listings);
        self.hiding = self.hide_ignored(editor);
        self.rebuild();
        self.git.request(&self.root, editor);
    }

    /// Reads every directory again, for the changes `refresh` can't see (global git excludes,
    /// coarse modification times).
    fn reload(&mut self, editor: &Editor) {
        self.outer = Outer::read(&self.root);
        self.listings.clear();
        self.refresh(editor);
    }

    fn rebuild(&mut self) {
        let selected = self.selected().map(|node| node.path.clone());
        self.expanded.retain(|dir| dir.is_dir());
        // Collapsed directories are listed again when expanded, instead of being checked for
        // changes on every refresh.
        self.listings
            .retain(|dir, _| *dir == self.root || self.expanded.contains(dir));
        let mut lister = Lister {
            root: &self.root,
            outer: &self.outer,
            listings: &mut self.listings,
        };
        self.nodes = lister.tree(&self.expanded, self.hiding);
        self.cursor = self.cursor.min(self.nodes.len().saturating_sub(1));
        if let Some(path) = selected {
            self.select(&path);
        }
    }

    fn select(&mut self, path: &Path) {
        if let Some(index) = self.nodes.iter().position(|node| node.path == path) {
            self.cursor = index;
        }
    }

    /// Expands the parent directories of `path` and selects it. Without `into_ignored`, a path
    /// inside a directory ignored by git is left alone.
    pub fn reveal(&mut self, path: &Path, into_ignored: bool) {
        let Some(parent) = path.parent() else {
            return;
        };
        let Ok(relative) = parent.strip_prefix(&self.root) else {
            return;
        };
        let mut lister = Lister {
            root: &self.root,
            outer: &self.outer,
            listings: &mut self.listings,
        };
        let mut dirs = Vec::new();
        let mut dir = self.root.clone();
        let mut dir_ignored = false;
        for component in relative.components() {
            let child = dir.join(component);
            let entry = lister
                .listing(&dir, dir_ignored)
                .entries
                .iter()
                .find(|entry| entry.path == child);
            // Not listed: gone, or inside `.git`.
            let Some(entry) = entry else {
                return;
            };
            if entry.ignored && !into_ignored {
                return;
            }
            dir_ignored = entry.ignored;
            dirs.push(child.clone());
            dir = child;
        }
        let mut changed = false;
        for dir in dirs {
            changed |= self.expanded.insert(dir);
        }
        if changed {
            self.rebuild();
        }
        self.select(path);
    }

    /// Reveals the file of the current buffer when it changed since the last time, unless the panel
    /// is focused: then the user is moving through the tree and the selection stays theirs.
    fn follow(&mut self, current: Option<&Path>) {
        if self.focused || current == self.followed.as_deref() {
            return;
        }
        self.followed = current.map(Path::to_path_buf);
        if let Some(path) = current {
            // An ignored directory (`target`, `node_modules`) can be huge, the user goes in there
            // on purpose.
            self.reveal(path, false);
        }
    }

    /// Directory that new and pasted files go to: the selected directory, or the parent of the
    /// selected file.
    fn target_dir(&self) -> PathBuf {
        match self.selected() {
            Some(node) if node.is_dir => node.path.clone(),
            Some(node) => node.path.parent().unwrap_or(&self.root).to_path_buf(),
            None => self.root.clone(),
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        let last = self.nodes.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
    }

    /// Opens the selected file, or expands/collapses the selected directory.
    fn activate(&mut self, editor: &mut Editor) {
        let Some(node) = self.selected() else {
            return;
        };
        let path = node.path.clone();
        if node.is_dir {
            if !self.expanded.remove(&path) {
                self.expanded.insert(path);
            }
            self.rebuild();
        } else {
            match editor.open(&path, Action::Replace) {
                Ok(_) => self.unfocus(),
                Err(err) => editor.set_error(format!("Failed to open {}: {err}", path.display())),
            }
        }
    }

    fn expand(&mut self, editor: &mut Editor) {
        match self.selected() {
            Some(node) if node.is_dir && self.expanded.contains(&node.path) => self.move_cursor(1),
            Some(_) => self.activate(editor),
            None => {}
        }
    }

    /// Collapses the selected directory, or goes to the parent directory.
    fn collapse(&mut self) {
        let Some(node) = self.selected() else {
            return;
        };
        let path = node.path.clone();
        if node.is_dir && self.expanded.remove(&path) {
            self.rebuild();
        } else if let Some(parent) = path.parent() {
            self.select(parent);
        }
    }

    /// Handles a key when the panel is focused. Returns `None` when the key is for the editor: the
    /// panel isn't focused, or the key leads to a command that opens a picker or a prompt, so
    /// `space e`, `space E`, the pickers and `:` keep working from the panel. Key sequences that
    /// lead elsewhere are cancelled. While a deletion waits for its confirmation the panel takes
    /// every key, so that only the very next one can confirm it.
    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        mode: Mode,
        keymaps: &mut Keymaps,
        cx: &mut commands::Context,
    ) -> Option<KeyResult> {
        // A sticky menu entered before the panel took the focus keeps its keys, until `esc`.
        if !self.focused || keymaps.sticky().is_some() {
            return None;
        }
        let result = self.handle_focused_key(key, mode, keymaps, cx);
        if matches!(result, Some(KeyResult::Handled)) {
            // The panel's own actions may change the buffer behind it (deleting closes it).
            self.sync_focus_target(cx.editor);
        }
        result
    }

    fn handle_focused_key(
        &mut self,
        key: KeyEvent,
        mode: Mode,
        keymaps: &mut Keymaps,
        cx: &mut commands::Context,
    ) -> Option<KeyResult> {
        if !keymaps.pending().is_empty() {
            // Within a menu the panel let through (the space menu): only keys towards a picker or
            // a prompt go on.
            let mut sequence = keymaps.pending().to_vec();
            sequence.push(key);
            let route = route(keymaps, mode, &sequence);
            if route == Route::Keymap {
                return None;
            }
            // `esc` cancels the pending keys, the same way the keymap does.
            keymaps.get(mode, key!(Esc));
            cx.editor.autoinfo = None;
            if route == Route::Editor {
                self.unfocus();
            } else if key != key!(Esc) {
                cx.editor.set_status(
                    "Only pickers and prompts open from the explorer, esc goes back to the editor",
                );
            }
            return Some(KeyResult::Handled);
        }
        if let Some(path) = self.confirm_delete.take() {
            if key == key!('y') {
                if let Err(err) = self.delete(&path, cx.editor) {
                    cx.editor.set_error(format!("Failed to delete: {err}"));
                }
            } else {
                cx.editor.set_status("Delete cancelled");
            }
            return Some(KeyResult::Handled);
        }

        match self.prefix.take() {
            Some('z') => {
                self.view_key(key);
                return Some(KeyResult::Handled);
            }
            Some('g') => {
                self.goto_key(key);
                return Some(KeyResult::Handled);
            }
            Some(bracket) => {
                if key == key!('g') {
                    let forward = bracket == ']';
                    if !self.jump_to_change(forward) {
                        let direction = if forward { "below" } else { "above" };
                        cx.editor
                            .set_status(format!("No changed file {direction} the cursor"));
                    }
                }
                return Some(KeyResult::Handled);
            }
            None => {}
        }

        let half_page = (self.body.height as isize / 2).max(1);
        match key {
            key!('j') | key!(Down) => self.move_cursor(1),
            key!('k') | key!(Up) => self.move_cursor(-1),
            ctrl!('d') | key!(PageDown) => self.move_cursor(half_page),
            ctrl!('u') | key!(PageUp) => self.move_cursor(-half_page),
            key!(Home) => self.cursor = 0,
            key!('G') | key!(End) => self.move_cursor(isize::MAX),
            key!('l') | key!(Right) => self.expand(cx.editor),
            key!('h') | key!(Left) => self.collapse(),
            key!(Enter) => self.activate(cx.editor),
            key!('a') => self.prompt_create(cx),
            key!('r') => self.prompt_rename(cx),
            key!('x') => {
                if let Some(node) = self.selected() {
                    cx.editor.set_status(format!(
                        "Cut {}, press p on the destination to move it",
                        node.name
                    ));
                    self.cut = Some(node.path.clone());
                }
            }
            key!('p') => {
                if let Err(err) = self.paste(cx.editor) {
                    cx.editor.set_error(format!("Failed to move: {err}"));
                }
            }
            key!('d') => {
                if let Some(node) = self.selected() {
                    cx.editor
                        .set_status(format!("Delete {}? (y/n)", self.relative(&node.path)));
                    self.confirm_delete = Some(node.path.clone());
                }
            }
            key!('R') => {
                self.reload(cx.editor);
                cx.editor.set_status("Explorer refreshed");
            }
            key!('H') => {
                self.flip_hidden = !self.flip_hidden;
                self.refresh(cx.editor);
            }
            key!('z') => {
                self.prefix = Some('z');
                cx.editor.set_status(VIEW_HELP);
            }
            key!('g') => {
                self.prefix = Some('g');
                cx.editor.set_status(GOTO_HELP);
            }
            key!(']') | key!('[') => {
                let (bracket, direction) = match key {
                    key!(']') => (']', "next"),
                    _ => ('[', "previous"),
                };
                self.prefix = Some(bracket);
                cx.editor
                    .set_status(format!("g: {direction} file changed in git"));
            }
            key!('?') => cx.editor.set_status(HELP),
            key!(Esc) => self.unfocus(),
            key!('q') => return Some(KeyResult::Close),
            _ if mode != Mode::Insert => match route(keymaps, mode, &[key]) {
                Route::Keymap => return None,
                Route::Editor => self.unfocus(),
                Route::Panel => {}
            },
            _ => {}
        }
        Some(KeyResult::Handled)
    }

    /// The key after `z`, like the editor's view mode.
    fn view_key(&mut self, key: KeyEvent) {
        let height = (self.body.height as usize).max(1);
        match key {
            key!('z') | key!('c') => self.scroll = self.cursor.saturating_sub(height / 2),
            key!('t') => self.scroll = self.cursor,
            key!('b') => self.scroll = (self.cursor + 1).saturating_sub(height),
            key!('j') | key!(Down) => self.scroll_by(1),
            key!('k') | key!(Up) => self.scroll_by(-1),
            key!('h') | key!(Left) => self.hscroll = self.hscroll.saturating_sub(SIDEWAYS),
            key!('l') | key!(Right) => self.hscroll += SIDEWAYS,
            _ => {}
        }
    }

    /// The key after `g`, like the editor's goto mode.
    fn goto_key(&mut self, key: KeyEvent) {
        match key {
            key!('g') => self.cursor = 0,
            key!('e') => self.move_cursor(isize::MAX),
            key!('h') => self.hscroll = 0,
            // Brought back to the end of the longest name by `render`.
            key!('l') => self.hscroll = usize::MAX,
            _ => {}
        }
    }

    /// `]g` and `[g`: selects the next (or previous) file marked by git after the cursor, in the
    /// order of the tree, expanding the directories on the way. Stops at the last one, without
    /// wrapping around. Returns whether there was one to go to.
    fn jump_to_change(&mut self, forward: bool) -> bool {
        let current = self
            .selected()
            .map(|node| tree_key(&self.root, &node.path, node.is_dir));
        let mut files: Vec<(TreeKey, PathBuf)> = self
            .git
            .paths()
            // Directories are marked for the changes below them.
            .filter(|path| !path.is_dir())
            .map(|path| (tree_key(&self.root, path, false), path.to_path_buf()))
            .filter(|(key, _)| match &current {
                Some(current) if forward => key > current,
                Some(current) => key < current,
                None => true,
            })
            .collect();
        files.sort_unstable();
        if !forward {
            files.reverse();
        }
        // A file that can't be shown (hidden as ignored) is skipped.
        for (_, path) in files {
            self.reveal(&path, true);
            if self.selected().is_some_and(|node| node.path == path) {
                return true;
            }
        }
        false
    }

    /// Scrolls the list by `delta` rows, dragging the cursor along when it would leave the screen.
    fn scroll_by(&mut self, delta: isize) {
        let height = (self.body.height as usize).max(1);
        let last = self.nodes.len().saturating_sub(1);
        self.scroll = self.scroll.saturating_add_signed(delta).min(last);
        self.cursor = self
            .cursor
            .clamp(self.scroll, self.scroll + height - 1)
            .min(last);
    }

    fn relative<'a>(&self, path: &'a Path) -> std::borrow::Cow<'a, str> {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
    }

    fn prompt_create(&self, cx: &mut commands::Context) {
        let dir = self.target_dir();
        let shown = match self.relative(&dir) {
            relative if relative.is_empty() => String::new(),
            relative => format!("{relative}/"),
        };
        ui::prompt(
            cx,
            format!("new: {shown}").into(),
            None,
            ui::completers::none,
            move |cx, input, event| {
                let input = input.trim();
                if event != PromptEvent::Validate || input.is_empty() {
                    return;
                }
                let is_dir = input.ends_with('/');
                let path = helix_stdx::path::normalize(dir.join(input.trim_end_matches('/')));
                // Not `exists`, which follows symlinks: writing to a broken one would create its
                // target, wherever it points.
                if path.symlink_metadata().is_ok() {
                    cx.editor
                        .set_error(format!("{} already exists", path.display()));
                    return;
                }
                match cx.editor.create_path(&path, is_dir) {
                    Ok(()) => refresh_later(cx, path, None),
                    Err(err) => cx.editor.set_error(format!("Failed to create: {err}")),
                }
            },
        );
    }

    fn prompt_rename(&self, cx: &mut commands::Context) {
        let Some(node) = self.selected() else {
            return;
        };
        let old = node.path.clone();
        ui::prompt_with_input(
            cx,
            "rename: ".into(),
            node.name.clone(),
            None,
            ui::completers::none,
            move |cx, input, event| {
                let input = input.trim();
                if event != PromptEvent::Validate || input.is_empty() {
                    return;
                }
                let new = old.parent().unwrap_or(Path::new("")).join(input);
                match move_entry(cx.editor, &old, &new) {
                    Ok(new) => refresh_later(cx, new, Some(old.clone())),
                    Err(err) => cx.editor.set_error(format!("Failed to rename: {err}")),
                }
            },
        );
    }

    /// Keeps the cut path pointing to the same entry after `old` was renamed to `new`.
    fn moved(&mut self, old: &Path, new: &Path) {
        if let Some(cut) = &mut self.cut {
            if let Ok(relative) = cut.strip_prefix(old) {
                *cut = new.join(relative);
            }
        }
    }

    fn paste(&mut self, editor: &mut Editor) -> anyhow::Result<()> {
        let Some(cut) = self.cut.clone() else {
            bail!("nothing to paste, mark a file with x first");
        };
        let Some(name) = cut.file_name() else {
            bail!("can't move {}", cut.display());
        };
        let new = match move_entry(editor, &cut, &self.target_dir().join(name)) {
            Ok(new) => new,
            Err(err) => {
                if cut.symlink_metadata().is_err() {
                    self.cut = None;
                }
                return Err(err);
            }
        };
        self.cut = None;
        self.refresh(editor);
        self.reveal(&new, true);
        Ok(())
    }

    fn delete(&mut self, path: &Path, editor: &mut Editor) -> anyhow::Result<()> {
        let documents: Vec<DocumentId> = editor
            .documents()
            .filter(|doc| {
                doc.path()
                    .is_some_and(|doc_path| doc_path.starts_with(path))
            })
            .map(|doc| doc.id())
            .collect();
        if let Some(doc) = documents
            .iter()
            .filter_map(|id| editor.document(*id))
            .find(|doc| doc.is_modified())
        {
            bail!("{} has unsaved changes", doc.display_name());
        }
        // Delete first: if that fails, the buffers stay open.
        editor.delete_path(path, true)?;
        if self.cut.as_ref().is_some_and(|cut| cut.starts_with(path)) {
            self.cut = None;
        }
        self.refresh(editor);
        let closed = documents.into_iter().fold(true, |closed, id| {
            editor.close_document(id, true).is_ok() && closed
        });
        if !closed {
            bail!("deleted, but couldn't close its buffers");
        }
        editor.set_status(format!("Deleted {}", self.relative(path)));
        Ok(())
    }

    pub fn contains(&self, column: u16, row: u16) -> bool {
        (self.area.left()..self.area.right()).contains(&column)
            && (self.area.top()..self.area.bottom()).contains(&row)
    }

    pub fn handle_mouse(&mut self, event: &MouseEvent, cx: &mut commands::Context) {
        if !self.focused && matches!(event.kind, MouseEventKind::Down(_)) {
            // The panel takes the keys from here, insert mode would have none left to leave it.
            if cx.editor.mode() == Mode::Insert {
                commands::MappableCommand::normal_mode.execute(cx);
            }
        }
        let editor = &mut *cx.editor;
        if self.confirm_delete.take().is_some() {
            editor.set_status("Delete cancelled");
        }
        self.prefix = None;
        // Like the editor: the view moves by `scroll-lines`, dragging the selection along when it
        // would leave the screen.
        let lines = editor.config().scroll_lines.unsigned_abs() as isize;
        match event.kind {
            MouseEventKind::ScrollDown => self.scroll_by(lines),
            MouseEventKind::ScrollUp => self.scroll_by(-lines),
            MouseEventKind::ScrollRight => self.hscroll += SIDEWAYS,
            MouseEventKind::ScrollLeft => self.hscroll = self.hscroll.saturating_sub(SIDEWAYS),
            MouseEventKind::Down(MouseButton::Left) => {
                // Find the clicked entry in what is on screen, before `focus` reloads the tree and
                // possibly shifts the rows.
                let clicked = (self.body.top()..self.body.bottom())
                    .contains(&event.row)
                    .then(|| self.scroll + (event.row - self.body.top()) as usize)
                    .and_then(|index| self.nodes.get(index))
                    .map(|node| node.path.clone());
                if !self.focused {
                    self.focus(editor);
                }
                let Some(path) = clicked else {
                    return;
                };
                if let Some(index) = self.nodes.iter().position(|node| node.path == path) {
                    self.cursor = index;
                    self.activate(editor);
                }
            }
            _ => {}
        }
        if self.focused {
            self.sync_focus_target(editor);
        }
    }

    pub fn render(&mut self, area: Rect, surface: &mut Surface, editor: &Editor) {
        self.area = area;
        let theme = &editor.theme;
        surface.clear_with(
            area,
            theme
                .try_get("ui.explorer")
                .unwrap_or_else(|| theme.get("ui.background")),
        );
        if area.width < 4 || area.height < 3 {
            self.body = Rect::default();
            return;
        }

        let separator = theme.get("ui.window");
        for y in area.top()..area.bottom() {
            surface.set_string(area.right() - 1, y, "│", separator);
        }
        let content = area.clip_right(1);

        let directory = theme.get("ui.text.directory");
        let text = theme.get("ui.text");
        let ignored = theme
            .try_get("ui.explorer.ignored")
            .or_else(|| theme.try_get("ui.text.inactive"))
            .unwrap_or_else(|| Style::default().add_modifier(Modifier::DIM));
        let cursor = if self.focused {
            theme.get("ui.selection")
        } else {
            theme.try_get("ui.cursorline.primary").unwrap_or_default()
        };

        let title = self.title();
        surface.set_stringn(
            content.x,
            content.y,
            &title,
            content.width as usize,
            directory.add_modifier(Modifier::BOLD),
        );

        let mut body = content.clip_top(1);
        if let Some(cut) = &self.cut {
            body = body.clip_bottom(1);
            let name = cut.file_name().unwrap_or_default().to_string_lossy();
            surface.set_stringn(
                content.x,
                body.bottom(),
                &format!(" cut: {name} (p to paste)"),
                content.width as usize,
                ignored,
            );
        }
        self.body = body;

        let height = body.height as usize;
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if height > 0 && self.cursor >= self.scroll + height {
            self.scroll = self.cursor + 1 - height;
        }

        if self.nodes.is_empty() {
            surface.set_stringn(body.x, body.y, " (empty)", body.width as usize, ignored);
            return;
        }

        let current = doc!(editor).path();
        let show_icons = editor.config().explorer.icons;
        let show_git = editor.config().explorer.git_status;
        let mut rows = Vec::with_capacity(height);
        for node in self.nodes.iter().skip(self.scroll).take(height) {
            let mark = show_git.then(|| self.git.get(&node.path)).flatten();
            let mut style = if node.is_dir { directory } else { text };
            if let Some(mark) = mark {
                // The color of the change, but not its background or modifiers.
                style.fg = mark.style(theme).fg.or(style.fg);
            }
            if node.ignored {
                style = style.patch(ignored);
            }
            if current == Some(node.path.as_path()) {
                style = style.add_modifier(Modifier::BOLD);
            }
            if self.cut.as_ref() == Some(&node.path) {
                style = style.add_modifier(Modifier::ITALIC);
            }
            let expanded = self.expanded.contains(&node.path);
            let chevron = match (node.is_dir, expanded) {
                (true, true) => "▾ ",
                (true, false) => "▸ ",
                (false, _) => "  ",
            };
            let mut segments = vec![(format!(" {}{chevron}", "  ".repeat(node.depth)), style)];
            if show_icons {
                let (glyph, color) = if node.is_dir {
                    icons::directory(expanded)
                } else {
                    icons::file(&node.name)
                };
                let mut icon_style = Style::default().fg(color);
                if node.ignored {
                    icon_style = icon_style.patch(ignored);
                }
                segments.push((format!("{glyph} "), icon_style));
            }
            let slash = if node.is_dir { "/" } else { "" };
            segments.push((format!("{}{slash}", node.name), style));
            rows.push((segments, mark, node.is_dir));
        }

        // Room for the git markers on the right, when there are any.
        let marker_width = if rows.iter().any(|(_, mark, _)| mark.is_some()) {
            MARKER_WIDTH
        } else {
            0
        };
        let names = body.clip_right(marker_width);
        let widest = rows
            .iter()
            .map(|(segments, _, _)| segments.iter().map(|(text, _)| width(text)).sum())
            .max()
            .unwrap_or(0);
        self.hscroll = self
            .hscroll
            .min(widest.saturating_sub(names.width as usize));

        for (row, (segments, mark, is_dir)) in rows.into_iter().enumerate() {
            let y = body.y + row as u16;
            if self.scroll + row == self.cursor {
                surface.set_style(Rect::new(body.x, y, body.width, 1), cursor);
            }
            let mut x = names.x;
            let mut skip = self.hscroll;
            for (text, style) in &segments {
                let visible = skip_columns(text, &mut skip);
                let width = names.right().saturating_sub(x) as usize;
                (x, _) = surface.set_stringn(x, y, visible, width, *style);
            }
            if let Some(mark) = mark {
                let marker = if is_dir { "●" } else { mark.letter() };
                surface.set_stringn(
                    names.right(),
                    y,
                    &format!(" {marker} "),
                    marker_width as usize,
                    mark.style(theme),
                );
            }
        }
    }
}

fn width(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
}

/// Columns a node's row takes: the leading space, its indentation and chevron, its icon when
/// shown, and its name (with a trailing `/` for directories). Mirrors the segments built in
/// [`Explorer::render`].
fn node_width(node: &Node, expanded: bool, show_icons: bool) -> usize {
    // Leading space, two columns of indentation per depth, two-column chevron.
    let mut total = 1 + node.depth * 2 + 2;
    if show_icons {
        let (glyph, _) = if node.is_dir {
            icons::directory(expanded)
        } else {
            icons::file(&node.name)
        };
        total += width(glyph) + 1;
    }
    total += width(&node.name);
    if node.is_dir {
        total += 1;
    }
    total
}

/// Sorts paths in the order of the tree: component by component, directories before files, then by
/// name ignoring case, like [`list_dir`]. A directory comes before what it holds.
type TreeKey = Vec<(bool, String, String)>;

fn tree_key(root: &Path, path: &Path, is_dir: bool) -> TreeKey {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let count = relative.components().count();
    relative
        .components()
        .enumerate()
        .map(|(index, component)| {
            let name = component.as_os_str().to_string_lossy();
            let dir = index + 1 < count || is_dir;
            (!dir, name.to_lowercase(), name.into_owned())
        })
        .collect()
}

/// What remains of `text` after its first `skip` columns, taking them off `skip`. A wide character
/// cut in half is dropped.
fn skip_columns<'a>(text: &'a str, skip: &mut usize) -> &'a str {
    for (index, ch) in text.char_indices() {
        if *skip == 0 {
            return &text[index..];
        }
        *skip = skip.saturating_sub(ch.width().unwrap_or(0));
    }
    ""
}

fn focus_target(editor: &Editor) -> (ViewId, DocumentId, Selection) {
    let (view, doc) = current_ref!(editor);
    (view.id, doc.id(), doc.selection(view.id).clone())
}

/// `jump_view_left` (`C-w h`) from the leftmost view goes to the panel, when it is open. Returns
/// whether there was no view to the left.
pub fn jump_left(cx: &mut commands::Context) -> bool {
    let tree = &cx.editor.tree;
    if tree
        .find_split_in_direction(tree.focus, helix_view::tree::Direction::Left)
        .is_some()
    {
        return false;
    }
    cx.callback.push(Box::new(|compositor, cx| {
        let explorer = compositor
            .find::<EditorView>()
            .and_then(|view| view.explorer.as_mut());
        if let Some(explorer) = explorer {
            explorer.focus(cx.editor);
        }
    }));
    true
}

/// What `space e` (`toggle_explorer`) and `space E` (`focus_explorer`) do with the panel.
#[derive(Debug, PartialEq, Eq)]
enum PanelAction {
    /// Open the panel, focused.
    Open,
    /// Close the panel. The focus stays where it was, or goes back to the editor.
    Close,
    /// Give the focus to the open panel.
    Focus,
    /// Give the focus back to the editor, keeping the panel open.
    Unfocus,
}

/// `space e`: opens and focuses the panel, or closes it, focused or not.
fn toggle_action(explorer: Option<&Explorer>) -> PanelAction {
    match explorer {
        Some(_) => PanelAction::Close,
        None => PanelAction::Open,
    }
}

/// `space E`: opens and focuses the panel, focuses it when open, or gives the focus back to the
/// editor when it is already focused.
fn focus_action(explorer: Option<&Explorer>) -> PanelAction {
    match explorer {
        Some(explorer) if explorer.is_focused() => PanelAction::Unfocus,
        Some(_) => PanelAction::Focus,
        None => PanelAction::Open,
    }
}

fn apply(editor_view: &mut EditorView, editor: &Editor, action: PanelAction) {
    match (action, &mut editor_view.explorer) {
        (PanelAction::Open, _) => editor_view.explorer = Some(Explorer::new(editor)),
        (PanelAction::Close, _) => editor_view.explorer = None,
        (PanelAction::Focus, Some(explorer)) => explorer.focus(editor),
        (PanelAction::Unfocus, Some(explorer)) => explorer.unfocus(),
        (PanelAction::Focus | PanelAction::Unfocus, None) => {}
    }
}

/// `space e`: opens and focuses the panel, or closes it.
pub fn toggle(editor_view: &mut EditorView, editor: &Editor) {
    let action = toggle_action(editor_view.explorer.as_ref());
    apply(editor_view, editor, action);
}

/// `space E`: opens or focuses the panel, or gives the focus back to the editor.
pub fn focus(editor_view: &mut EditorView, editor: &Editor) {
    let action = focus_action(editor_view.explorer.as_ref());
    apply(editor_view, editor, action);
}

/// Refreshes the panel and selects `path` once the prompt that changed the files has closed. When
/// `path` was renamed from `moved_from`, a cut path inside it follows.
fn refresh_later(cx: &mut compositor::Context, path: PathBuf, moved_from: Option<PathBuf>) {
    cx.jobs.callback(async move {
        Ok(Callback::EditorCompositor(Box::new(
            move |editor, compositor| {
                let explorer = compositor
                    .find::<EditorView>()
                    .and_then(|view| view.explorer.as_mut());
                if let Some(explorer) = explorer {
                    if let Some(old) = moved_from {
                        explorer.moved(&old, &path);
                    }
                    explorer.refresh(editor);
                    explorer.reveal(&path, true);
                    if explorer.focused {
                        explorer.sync_focus_target(editor);
                    }
                }
            },
        )))
    });
}

/// `:reload` and `:reload-all` read the tree from disk again too, like `R`, once the command has
/// run.
pub fn reload_later(cx: &mut compositor::Context) {
    cx.jobs.callback(async move {
        Ok(Callback::EditorCompositor(Box::new(
            |editor, compositor| {
                let explorer = compositor
                    .find::<EditorView>()
                    .and_then(|view| view.explorer.as_mut());
                if let Some(explorer) = explorer {
                    explorer.reload(editor);
                    if explorer.focused {
                        explorer.sync_focus_target(editor);
                    }
                }
            },
        )))
    });
}

/// Moves or renames `old` to `new`, creating the missing parent directories, and returns where it
/// went: `new`, normalized. Open buffers follow the file, including the ones inside a moved
/// directory.
fn move_entry(editor: &mut Editor, old: &Path, new: &Path) -> anyhow::Result<PathBuf> {
    // A rename to `../name` would otherwise leave `..` in the paths of the buffers below.
    let new = helix_stdx::path::normalize(new);
    if old == new {
        return Ok(new);
    }
    // `Editor::move_path` quietly does nothing when `old` is gone.
    if old.symlink_metadata().is_err() {
        bail!("{} no longer exists", old.display());
    }
    if new.symlink_metadata().is_ok() && !same_entry(old, &new) {
        bail!("{} already exists", new.display());
    }
    if new.starts_with(old) {
        bail!("can't move a directory into itself");
    }
    // Missing parent directories, deepest first, removed again if the move fails.
    let created: Vec<PathBuf> = new
        .ancestors()
        .skip(1)
        .take_while(|dir| !dir.exists())
        .map(Path::to_path_buf)
        .collect();
    if let Some(parent) = new.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // `Editor::move_path` only updates the buffer of `old` itself.
    let inside: Vec<(DocumentId, PathBuf)> = if old.is_dir() {
        editor
            .documents()
            .filter_map(|doc| {
                let relative = doc.path()?.strip_prefix(old).ok()?;
                Some((doc.id(), new.join(relative)))
            })
            .collect()
    } else {
        Vec::new()
    };
    // `Editor::move_path` checks that `old` exists with `exists`, which follows symlinks, and skips
    // the rename of a broken one.
    let moved = if old.exists() {
        editor.move_path(old, &new)
    } else {
        std::fs::rename(old, &new)
    };
    if let Err(err) = moved {
        for dir in created {
            let _ = std::fs::remove_dir(dir);
        }
        return Err(err.into());
    }
    for (id, path) in inside {
        editor.set_doc_path(id, &path);
    }
    Ok(new)
}

/// Whether `new`, found on disk, is `old` itself under another case: on a case-insensitive
/// filesystem, renaming `readme.md` to `README.md` finds the destination already there.
fn same_entry(old: &Path, new: &Path) -> bool {
    let (Some(old_name), Some(new_name)) = (old.file_name(), new.file_name()) else {
        return false;
    };
    let lowercase = |name: &std::ffi::OsStr| name.to_string_lossy().to_lowercase();
    if old.parent() != new.parent() || lowercase(old_name) != lowercase(new_name) {
        return false;
    }
    // The directory doesn't hold an entry by the new name, so the match was the old one.
    let Some(Ok(entries)) = new.parent().map(std::fs::read_dir) else {
        return false;
    };
    !entries
        .filter_map(Result::ok)
        .any(|entry| entry.file_name() == new_name)
}

/// Where a key sequence typed in the focused panel goes.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// Nowhere else: the panel's own key, or a sequence it cancels.
    Panel,
    /// To the keymap: a command that opens a picker or a prompt, or a menu holding one (the space
    /// menu, wherever it is mapped).
    Keymap,
    /// Back to the editor: `jump_view_right` (`C-w l`), since the editor is right of the panel.
    Editor,
}

fn route(keymaps: &Keymaps, mode: Mode, sequence: &[KeyEvent]) -> Route {
    let keymap = keymaps.map();
    match keymap.get(&mode).and_then(|trie| trie.search(sequence)) {
        Some(KeyTrie::Node(node)) if holds(node) => Route::Keymap,
        Some(KeyTrie::MappableCommand(command)) if opens_ui(command.name()) => Route::Keymap,
        Some(KeyTrie::MappableCommand(command)) if command.name() == JUMP_RIGHT => Route::Editor,
        Some(KeyTrie::Sequence(commands))
            if commands.iter().all(|command| opens_ui(command.name())) =>
        {
            Route::Keymap
        }
        _ => Route::Panel,
    }
}

const JUMP_RIGHT: &str = "jump_view_right";

/// Whether the menu `node` holds a command the panel lets through.
fn holds(node: &KeyTrieNode) -> bool {
    node.values().any(|trie| match trie {
        KeyTrie::MappableCommand(command) => {
            opens_ui(command.name()) || command.name() == JUMP_RIGHT
        }
        KeyTrie::Sequence(commands) => commands.iter().all(|command| opens_ui(command.name())),
        KeyTrie::Node(node) => holds(node),
    })
}

/// Commands that open a picker, a prompt or a panel, which act on the buffer only through what the
/// user picks there. The others (paste, comment, rename symbol...) would edit the buffer hidden
/// behind the panel.
fn opens_ui(name: &str) -> bool {
    name.ends_with("_picker")
        || name.starts_with("file_explorer")
        || matches!(
            name,
            "command_mode"
                | "command_palette"
                | "global_search"
                | "toggle_explorer"
                | "focus_explorer"
                | "claude_code"
                | "git_diff_view"
        )
}

type Listings = HashMap<PathBuf, Listing>;

/// The entries of a directory, as listed at `stamp`.
struct Listing {
    stamp: Stamp,
    listed_at: SystemTime,
    /// Whether the directory itself was ignored, which makes all its entries ignored.
    dir_ignored: bool,
    /// The directory's own ignore rules, for listing the directories below it.
    rules: Arc<DirRules>,
    entries: Vec<Node>,
}

/// Modification times of a directory and of its `.gitignore`. The first changes when entries are
/// added, removed or renamed, the second when the ignore rules of the directory change.
type Stamp = (Option<SystemTime>, Option<SystemTime>);

fn stamp(dir: &Path) -> Stamp {
    let modified = |path: &Path| path.metadata().and_then(|meta| meta.modified()).ok();
    (modified(dir), modified(&dir.join(".gitignore")))
}

/// Modification times are coarse (a kernel tick on Linux), so a change made right after a listing
/// can keep the same time. Like git's "racy" entries, a listing made this soon after a change is
/// never trusted.
const RACY: Duration = Duration::from_secs(2);

impl Listing {
    fn is_current(&self, dir: &Path) -> bool {
        let (dir_time, ignore_time) = self.stamp;
        let racy = [dir_time, ignore_time]
            .into_iter()
            .flatten()
            .any(|time| time + RACY >= self.listed_at);
        !racy && stamp(dir) == self.stamp
    }
}

/// Drops the listings of the directories that changed on disk, with the ones below them: a
/// `.gitignore` applies to the whole subtree.
fn drop_changed_listings(listings: &mut Listings) {
    let changed: Vec<PathBuf> = listings
        .iter()
        .filter(|(dir, listing)| !listing.is_current(dir))
        .map(|(dir, _)| dir.clone())
        .collect();
    if !changed.is_empty() {
        listings.retain(|dir, _| !changed.iter().any(|changed| dir.starts_with(changed)));
    }
}

/// Reads directories into `listings`, with the ignore rules of the tree rooted at `root`.
struct Lister<'a> {
    root: &'a Path,
    outer: &'a Outer,
    listings: &'a mut Listings,
}

impl Lister<'_> {
    /// The visible tree: the entries of the root, and of the `expanded` directories below them.
    fn tree(&mut self, expanded: &HashSet<PathBuf>, hide_ignored: bool) -> Vec<Node> {
        let mut nodes = Vec::new();
        let root = self.root;
        self.push_children(root, 0, false, expanded, hide_ignored, &mut nodes);
        nodes
    }

    fn push_children(
        &mut self,
        dir: &Path,
        depth: usize,
        dir_ignored: bool,
        expanded: &HashSet<PathBuf>,
        hide_ignored: bool,
        nodes: &mut Vec<Node>,
    ) {
        let entries: Vec<Node> = self
            .listing(dir, dir_ignored)
            .entries
            .iter()
            .filter(|entry| !(hide_ignored && entry.ignored))
            .cloned()
            .collect();
        for mut node in entries {
            node.depth = depth;
            let path = node.path.clone();
            let ignored = node.ignored;
            let expand = node.is_dir && expanded.contains(&path);
            nodes.push(node);
            if expand {
                self.push_children(&path, depth + 1, ignored, expanded, hide_ignored, nodes);
            }
        }
    }

    /// The listing of `dir`, read from disk unless it is already there. The directories above it
    /// up to the root are expected to be listed already, for their ignore rules.
    fn listing(&mut self, dir: &Path, dir_ignored: bool) -> &Listing {
        let listed = self
            .listings
            .get(dir)
            .is_some_and(|listing| listing.dir_ignored == dir_ignored);
        if !listed {
            let stamp = stamp(dir);
            let listed_at = SystemTime::now();
            // Everything inside an ignored directory is ignored, its rules don't matter.
            let (rules, entries) = if dir_ignored {
                (Arc::default(), list_dir(dir, None))
            } else {
                let rules = DirRules::read(dir);
                let mut chain = vec![rules.clone()];
                chain.extend(
                    dir.ancestors()
                        .skip(1)
                        .take_while(|parent| parent.starts_with(self.root))
                        .map(|parent| match self.listings.get(parent) {
                            Some(listing) => listing.rules.clone(),
                            None => DirRules::read(parent),
                        }),
                );
                let entries = list_dir(dir, Some(&Matcher::new(&chain, self.outer)));
                (rules, entries)
            };
            let listing = Listing {
                stamp,
                listed_at,
                dir_ignored,
                rules,
                entries,
            };
            self.listings.insert(dir.to_path_buf(), listing);
        }
        &self.listings[dir]
    }
}

/// Entries of `dir`, directories first. Without a `matcher`, the directory is ignored by git, and
/// so is everything inside it.
fn list_dir(dir: &Path, matcher: Option<&Matcher>) -> Vec<Node> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut nodes: Vec<Node> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name() != ".git")
        .map(|entry| {
            let path = entry.path();
            // Only symlinks need another stat to know where they lead.
            let is_dir = match entry.file_type() {
                Ok(file_type) if !file_type.is_symlink() => file_type.is_dir(),
                _ => path.is_dir(),
            };
            let ignored = matcher.is_none_or(|matcher| matcher.is_ignored(&path, is_dir));
            Node {
                name: entry.file_name().to_string_lossy().into_owned(),
                is_dir,
                ignored,
                depth: 0,
                path,
            }
        })
        .collect();
    // Lowercasing once per entry, not once per comparison.
    nodes.sort_by_cached_key(|node| (!node.is_dir, node.name.to_lowercase()));
    nodes
}

// See `benches/explorer.rs`.
#[cfg(feature = "bench")]
pub mod bench {
    use std::path::{Path, PathBuf};

    use super::Explorer;

    /// A panel with some directories expanded.
    pub struct Tree(Explorer);

    impl Tree {
        pub fn new(root: &Path, expanded: &[PathBuf]) -> Self {
            let mut explorer = Explorer::empty(root.to_path_buf());
            explorer.expanded.extend(expanded.iter().cloned());
            explorer.rebuild();
            Self(explorer)
        }

        /// Lists `dir` again, like expanding it. The directories above it are expected to be
        /// expanded.
        pub fn list(&mut self, dir: &Path) -> usize {
            let explorer = &mut self.0;
            explorer.listings.remove(dir);
            let mut lister = super::Lister {
                root: &explorer.root,
                outer: &explorer.outer,
                listings: &mut explorer.listings,
            };
            lister.listing(dir, false).entries.len()
        }

        /// What `Explorer::refresh` does, without an editor for the config.
        pub fn refresh(&mut self) -> usize {
            super::drop_changed_listings(&mut self.0.listings);
            self.0.rebuild();
            self.0.nodes.len()
        }

        /// Reads every directory again, like `R`.
        pub fn reload(&mut self) -> usize {
            self.0.listings.clear();
            self.refresh()
        }
    }

    /// Opens a panel on `root` and reveals `path`, like `space e` does for the current buffer.
    pub fn reveal(root: &Path, path: &Path) -> usize {
        let mut explorer = Explorer::empty(root.to_path_buf());
        explorer.rebuild();
        explorer.reveal(path, false);
        explorer.nodes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_tree(
        root: &Path,
        expanded: &HashSet<PathBuf>,
        hide_ignored: bool,
        listings: &mut Listings,
    ) -> Vec<Node> {
        let outer = Outer::read(root);
        let mut lister = Lister {
            root,
            outer: &outer,
            listings,
        };
        lister.tree(expanded, hide_ignored)
    }

    /// The ignored entries of `dir`, the way the `ignore` crate tells them.
    fn ignored_by_walk(dir: &Path) -> HashSet<PathBuf> {
        let not_ignored: HashSet<PathBuf> = ignore::WalkBuilder::new(dir)
            .max_depth(Some(1))
            .hidden(false)
            .ignore(false)
            .parents(true)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .build()
            .filter_map(Result::ok)
            .filter(|entry| entry.depth() == 1)
            .map(|entry| entry.into_path())
            .collect();
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| !not_ignored.contains(path) && !path.ends_with(".git"))
            .collect()
    }

    #[test]
    fn ignores_what_the_ignore_crate_ignores() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let write = |path: &str, contents: &str| {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        };
        write(".git/info/exclude", "excluded.txt\n");
        write(".gitignore", "*.log\n/build\nonly_dir/\n!keep.log\n");
        write("a.log", "");
        write("keep.log", "");
        write("excluded.txt", "");
        write("build/out", "");
        write("only_dir", "");
        write("src/build/out", "");
        write("src/only_dir/x", "");
        write("src/.gitignore", "!b.log\ngenerated.rs\n");
        write("src/b.log", "");
        write("src/c.log", "");
        write("src/generated.rs", "");
        write("src/main.rs", "");
        write("src/deep/.gitignore", "*.rs\n");
        write("src/deep/lib.rs", "");
        write("src/deep/d.log", "");
        // A repository of its own: the outer rules stop at it.
        write("nested/.git/info/exclude", "");
        write("nested/a.log", "");
        write("nested/generated.rs", "");

        // From the root of the repository, and from a directory below it.
        for root in [repo.clone(), repo.join("src")] {
            let expanded: HashSet<PathBuf> =
                ["src", "src/build", "src/only_dir", "src/deep", "nested"]
                    .iter()
                    .map(|path| repo.join(path))
                    .filter(|path| path.starts_with(&root))
                    .collect();
            let mut listings = HashMap::new();
            build_tree(&root, &expanded, false, &mut listings);
            for dir in std::iter::once(&root).chain(&expanded) {
                let listing = &listings[dir];
                if listing.dir_ignored {
                    continue;
                }
                let ignored: HashSet<PathBuf> = listing
                    .entries
                    .iter()
                    .filter(|node| node.ignored)
                    .map(|node| node.path.clone())
                    .collect();
                assert_eq!(ignored, ignored_by_walk(dir), "in {}", dir.display());
            }
        }
    }

    fn names(nodes: &[Node]) -> Vec<(String, bool)> {
        nodes
            .iter()
            .map(|node| {
                let indent = "  ".repeat(node.depth);
                (format!("{indent}{}", node.name), node.ignored)
            })
            .collect()
    }

    /// `count` files named by their index, directly in `dir`.
    fn flat_nodes(dir: &Path, count: usize) -> Vec<Node> {
        (0..count)
            .map(|index| Node {
                path: dir.join(index.to_string()),
                name: index.to_string(),
                depth: 0,
                is_dir: false,
                ignored: false,
            })
            .collect()
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("src/nested/.gitignore"), "secret.txt\n").unwrap();
        std::fs::write(root.join("src/nested/secret.txt"), "").unwrap();
        std::fs::write(root.join("src/nested/public.txt"), "").unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::write(root.join("target/debug/app"), "").unwrap();
        std::fs::write(root.join("build.log"), "").unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();
        dir
    }

    #[test]
    fn lists_directories_first_and_dims_ignored_files() {
        let dir = repo();
        let root = dir.path();
        let expanded: HashSet<PathBuf> = ["src", "src/nested", "target"]
            .iter()
            .map(|path| root.join(path))
            .collect();
        let tree = build_tree(root, &expanded, false, &mut HashMap::new());
        let expected = [
            ("src", false),
            ("  nested", false),
            ("    .gitignore", false),
            ("    public.txt", false),
            ("    secret.txt", true),
            ("  main.rs", false),
            ("target", true),
            ("  debug", true),
            (".gitignore", false),
            ("build.log", true),
            ("README.md", false),
        ];
        let expected: Vec<(String, bool)> = expected
            .iter()
            .map(|(name, ignored)| (name.to_string(), *ignored))
            .collect();
        assert_eq!(names(&tree), expected);
    }

    #[test]
    fn skips_columns_of_wide_characters() {
        let mut skip = 3;
        assert_eq!(skip_columns("ab", &mut skip), "");
        assert_eq!(skip, 1);
        assert_eq!(skip_columns("日本x", &mut skip), "本x");
        assert_eq!(skip, 0);
        // Half of a wide character is dropped with it.
        let mut skip = 1;
        assert_eq!(skip_columns("日本", &mut skip), "本");
    }

    #[test]
    fn view_keys_scroll_like_the_editor() {
        let dir = repo();
        let mut explorer = Explorer::empty(dir.path().to_path_buf());
        explorer.nodes = flat_nodes(dir.path(), 20);
        explorer.body = Rect::new(0, 0, 10, 6);
        explorer.cursor = 10;
        explorer.view_key(key!('z'));
        assert_eq!(explorer.scroll, 7);
        explorer.view_key(key!('t'));
        assert_eq!(explorer.scroll, 10);
        explorer.view_key(key!('b'));
        assert_eq!(explorer.scroll, 5);
        // Scrolling drags the cursor along when it would leave the screen.
        explorer.view_key(key!('j'));
        assert_eq!((explorer.scroll, explorer.cursor), (6, 10));
        explorer.scroll = 10;
        explorer.view_key(key!('j'));
        assert_eq!((explorer.scroll, explorer.cursor), (11, 11));
        explorer.view_key(key!('l'));
        explorer.view_key(key!('l'));
        explorer.view_key(key!('h'));
        assert_eq!(explorer.hscroll, SIDEWAYS);
        explorer.goto_key(key!('l'));
        assert_eq!(explorer.hscroll, usize::MAX);
        explorer.goto_key(key!('h'));
        assert_eq!(explorer.hscroll, 0);
        explorer.goto_key(key!('e'));
        assert_eq!(explorer.cursor, 19);
        explorer.goto_key(key!('g'));
        assert_eq!(explorer.cursor, 0);
    }

    #[test]
    fn mouse_wheel_scrolls_the_view_at_once() {
        let dir = repo();
        let mut explorer = Explorer::empty(dir.path().to_path_buf());
        explorer.nodes = flat_nodes(dir.path(), 20);
        explorer.body = Rect::new(0, 0, 10, 6);
        // `handle_mouse` needs a whole editor: these are the wheel's `scroll_by(±scroll-lines)`,
        // with the default of 3.
        // With the selection at the top, the view moves right away and drags the selection along.
        explorer.scroll_by(3);
        assert_eq!((explorer.scroll, explorer.cursor), (3, 3));
        // A selection still on screen stays where it is.
        explorer.cursor = 7;
        explorer.scroll_by(3);
        assert_eq!((explorer.scroll, explorer.cursor), (6, 7));
        explorer.scroll_by(-3);
        explorer.scroll_by(-3);
        assert_eq!((explorer.scroll, explorer.cursor), (0, 5));

        // It stops with the last entry at the top, the selection held on it, like the editor.
        for _ in 0..10 {
            explorer.scroll_by(3);
        }
        assert_eq!((explorer.scroll, explorer.cursor), (19, 19));
        explorer.scroll_by(-3);
        assert_eq!((explorer.scroll, explorer.cursor), (16, 19));

        // An empty tree has nothing to scroll.
        explorer.nodes.clear();
        explorer.cursor = 0;
        explorer.scroll = 0;
        explorer.scroll_by(3);
        assert_eq!((explorer.scroll, explorer.cursor), (0, 0));
    }

    #[test]
    fn pickers_and_the_command_line_lead_to_the_keymap() {
        let keymaps = Keymaps::default();
        let route = |sequence: &[KeyEvent]| route(&keymaps, Mode::Normal, sequence);
        let leads = |sequence: &[KeyEvent]| route(sequence) == Route::Keymap;
        for sequence in [
            // Window menus, for `l` back to the editor.
            &[ctrl!('w')][..],
            &[key!(' '), key!('w')],
            &[key!(' ')],
            &[key!(':')],
            &[key!(' '), key!('f')],
            &[key!(' '), key!('e')],
            &[key!(' '), key!('E')],
            &[key!(' '), key!('s')],
            &[key!(' '), key!('/')],
            &[key!(' '), key!('?')],
        ] {
            assert!(leads(sequence), "{sequence:?}");
        }
        // Other menus and commands would act on the buffer behind the panel.
        for sequence in [
            &[key!('m')][..],
            &[key!('z')],
            &[key!('i')],
            &[key!('u')],
            &[key!(' '), key!('p')],
            &[key!(' '), key!('R')],
            &[key!(' '), key!('c')],
            &[key!(' '), key!('G')],
            &[key!(' '), key!('x')],
            &[ctrl!('w'), key!('v')],
            &[ctrl!('w'), key!('h')],
            &[key!(' '), key!('w'), key!('q')],
        ] {
            assert_eq!(route(sequence), Route::Panel, "{sequence:?}");
        }
        for sequence in [
            &[ctrl!('w'), key!('l')][..],
            &[ctrl!('w'), ctrl!('l')],
            &[ctrl!('w'), key!(Right)],
            &[key!(' '), key!('w'), key!('l')],
        ] {
            assert_eq!(route(sequence), Route::Editor, "{sequence:?}");
        }
    }

    #[test]
    fn remapped_space_menu_leads_to_the_keymap() {
        let mut keymap = crate::keymap::default::default();
        let normal = keymap.get_mut(&Mode::Normal).unwrap().node_mut().unwrap();
        let space = normal.shift_remove(&key!(' ')).unwrap();
        normal.insert(key!(','), space);
        let keymaps = Keymaps::new(Box::new(arc_swap::ArcSwap::from_pointee(keymap)));
        assert_eq!(route(&keymaps, Mode::Normal, &[key!(',')]), Route::Keymap);
        assert_eq!(route(&keymaps, Mode::Normal, &[key!(' ')]), Route::Panel);
    }

    #[test]
    fn jumps_between_changed_files_in_tree_order() {
        use git_status::Mark;
        let dir = repo();
        let root = dir.path();
        let mut explorer = Explorer::empty(root.to_path_buf());
        explorer.hiding = true;
        explorer.rebuild();
        explorer.git.set(
            [
                ("README.md", Mark::Modified),
                ("src/main.rs", Mark::Added),
                ("src/nested/public.txt", Mark::Untracked),
                ("src", Mark::Added),
                ("src/nested", Mark::Untracked),
                // Hidden as ignored, skipped.
                ("target/debug/app", Mark::Modified),
                ("target/debug", Mark::Modified),
                ("target", Mark::Modified),
            ]
            .map(|(path, mark)| (root.join(path), mark)),
        );
        let selected = |explorer: &Explorer| {
            let path = &explorer.selected().unwrap().path;
            // Always `/`, so the expected paths below hold on Windows too.
            path.strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        };
        assert_eq!(selected(&explorer), "src");

        // Collapsed directories are expanded on the way.
        assert!(explorer.jump_to_change(true));
        assert_eq!(selected(&explorer), "src/nested/public.txt");
        assert!(explorer.jump_to_change(true));
        assert_eq!(selected(&explorer), "src/main.rs");
        assert!(explorer.jump_to_change(true));
        assert_eq!(selected(&explorer), "README.md");
        // No wrapping around.
        assert!(!explorer.jump_to_change(true));
        assert_eq!(selected(&explorer), "README.md");

        assert!(explorer.jump_to_change(false));
        assert_eq!(selected(&explorer), "src/main.rs");
        assert!(explorer.jump_to_change(false));
        assert_eq!(selected(&explorer), "src/nested/public.txt");
        assert!(!explorer.jump_to_change(false));
        assert_eq!(selected(&explorer), "src/nested/public.txt");

        // From a directory, the files inside it come next.
        explorer.select(&root.join("src"));
        assert!(explorer.jump_to_change(true));
        assert_eq!(selected(&explorer), "src/nested/public.txt");
    }

    #[test]
    fn tree_order_puts_directories_first() {
        let root = Path::new("/r");
        let key = |path: &str, is_dir| tree_key(root, &root.join(path), is_dir);
        let mut paths = vec![
            key("b.txt", false),
            key("A.txt", false),
            key("z/inner.rs", false),
            key("z", true),
            key("a/b/c.rs", false),
            key("a/d.rs", false),
        ];
        paths.sort();
        assert_eq!(
            paths,
            [
                key("a/b/c.rs", false),
                key("a/d.rs", false),
                key("z", true),
                key("z/inner.rs", false),
                key("A.txt", false),
                key("b.txt", false),
            ]
        );
    }

    #[test]
    fn follows_the_current_file_while_unfocused() {
        let dir = repo();
        let root = dir.path();
        let mut explorer = Explorer::empty(root.to_path_buf());
        explorer.rebuild();
        explorer.focused = false;
        let selected = |explorer: &Explorer| explorer.selected().unwrap().path.clone();

        let public = root.join("src/nested/public.txt");
        explorer.follow(Some(&public));
        assert!(explorer.expanded.contains(&root.join("src/nested")));
        assert_eq!(selected(&explorer), public);

        // Same buffer: the selection moved by the user stays.
        explorer.cursor = 0;
        explorer.follow(Some(&public));
        assert_eq!(explorer.cursor, 0);

        // Ignored directories aren't opened.
        explorer.follow(Some(&root.join("target/debug/app")));
        assert!(!explorer.expanded.contains(&root.join("target")));
        assert_eq!(explorer.cursor, 0);

        // While focused, the tree doesn't move under the user.
        explorer.focused = true;
        explorer.follow(Some(&root.join("README.md")));
        assert_eq!(explorer.cursor, 0);
    }

    #[test]
    fn collapsed_directories_are_not_kept() {
        let dir = repo();
        let root = dir.path();
        let mut explorer = Explorer::empty(root.to_path_buf());
        explorer.reveal(&root.join("src/nested/public.txt"), true);
        assert!(explorer.listings.contains_key(&root.join("src/nested")));

        explorer.expanded.remove(&root.join("src"));
        explorer.expanded.remove(&root.join("src/nested"));
        explorer.rebuild();
        assert_eq!(explorer.listings.keys().collect::<Vec<_>>(), [root]);
    }

    #[test]
    fn a_case_only_rename_is_not_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("readme.md");
        let new = dir.path().join("README.md");
        std::fs::write(&old, "").unwrap();
        // What a case-insensitive filesystem finds at `new` is `old` itself.
        assert!(same_entry(&old, &new));
        std::fs::write(&new, "").unwrap();
        let case_sensitive = std::fs::read_dir(dir.path()).unwrap().count() == 2;
        if case_sensitive {
            // Here `new` really is another file.
            assert!(!same_entry(&old, &new));
        } else {
            // Writing `new` wrote `old` (macOS, Windows): still a case-only rename.
            assert!(same_entry(&old, &new));
        }
        assert!(!same_entry(&old, &dir.path().join("other.md")));
    }

    #[test]
    fn the_cut_path_follows_a_rename() {
        let mut explorer = Explorer::empty(PathBuf::from("/project"));
        explorer.cut = Some(PathBuf::from("/project/src/main.rs"));
        explorer.moved(Path::new("/project/lib"), Path::new("/project/core"));
        assert_eq!(
            explorer.cut.as_deref(),
            Some(Path::new("/project/src/main.rs"))
        );
        explorer.moved(Path::new("/project/src"), Path::new("/project/app"));
        assert_eq!(
            explorer.cut.as_deref(),
            Some(Path::new("/project/app/main.rs"))
        );
    }

    #[test]
    fn space_e_toggles_and_space_shift_e_focuses() {
        let dir = repo();
        let mut explorer = Explorer::empty(dir.path().to_path_buf());

        assert_eq!(toggle_action(None), PanelAction::Open);
        assert_eq!(focus_action(None), PanelAction::Open);

        explorer.focused = true;
        assert_eq!(toggle_action(Some(&explorer)), PanelAction::Close);
        assert_eq!(focus_action(Some(&explorer)), PanelAction::Unfocus);

        explorer.focused = false;
        assert_eq!(toggle_action(Some(&explorer)), PanelAction::Close);
        assert_eq!(focus_action(Some(&explorer)), PanelAction::Focus);
    }

    #[test]
    fn unfocus_cancels_a_pending_delete() {
        let mut explorer = Explorer::empty(PathBuf::from("/project"));
        explorer.focused = true;
        explorer.confirm_delete = Some(PathBuf::from("/project/src"));
        explorer.unfocus();
        assert!(explorer.confirm_delete.is_none());
    }

    #[test]
    fn hides_ignored_files() {
        let dir = repo();
        let root = dir.path();
        let expanded: HashSet<PathBuf> = [root.join("src"), root.join("src/nested")].into();
        let tree = build_tree(root, &expanded, true, &mut HashMap::new());
        let names: Vec<String> = names(&tree).into_iter().map(|(name, _)| name).collect();
        assert_eq!(
            names,
            [
                "src",
                "  nested",
                "    .gitignore",
                "    public.txt",
                "  main.rs",
                ".gitignore",
                "README.md"
            ]
        );
    }

    #[test]
    fn lists_again_only_what_changed() {
        let dir = repo();
        let root = dir.path();
        let expanded: HashSet<PathBuf> = [root.join("src")].into();
        let mut listings = HashMap::new();
        let names_of = |listings: &mut Listings| -> Vec<(String, bool)> {
            names(&build_tree(root, &expanded, false, listings))
        };
        names_of(&mut listings);

        // Unchanged directories come from the listings.
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        assert!(!names_of(&mut listings).contains(&("  lib.rs".into(), false)));
        // The directory's modification time changed, so it is listed again.
        drop_changed_listings(&mut listings);
        assert!(names_of(&mut listings).contains(&("  lib.rs".into(), false)));

        // A changed `.gitignore` lists its directory and everything below it again.
        std::fs::write(root.join(".gitignore"), "target/\n*.log\n*.rs\n").unwrap();
        drop_changed_listings(&mut listings);
        let tree = names_of(&mut listings);
        assert!(tree.contains(&("  lib.rs".into(), true)));
        assert!(tree.contains(&("  main.rs".into(), true)));
    }

    /// Opens `dir` so that its modification time can be changed. Windows only opens a directory
    /// with `FILE_FLAG_BACKUP_SEMANTICS`, and needs write access to change its times.
    fn open_dir(dir: &Path) -> std::fs::File {
        let mut options = std::fs::OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            options.write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        #[cfg(not(windows))]
        options.read(true);
        options.open(dir).unwrap()
    }

    #[test]
    fn listing_is_current_until_the_directory_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let an_hour_ago = SystemTime::now() - Duration::from_secs(3600);
        open_dir(root).set_modified(an_hour_ago).unwrap();
        let mut listings = HashMap::new();
        build_tree(root, &HashSet::new(), false, &mut listings);
        assert!(listings[root].is_current(root));

        std::fs::write(root.join("new.txt"), "").unwrap();
        assert!(!listings[root].is_current(root));
    }
}
