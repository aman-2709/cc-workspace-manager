//! The marker-discovery walk (REQUIREMENTS.md §4).
//!
//! An iterative preorder DFS (not `ignore::Walk`: that hides `.git`, interleaves files with
//! sub-directories, and so cannot answer "does a registered project already contain me?"
//! deterministically). Only directory entries and metadata are read. Every directory is opened by
//! descriptor relative to its parent and verified by `(dev, ino)` ([`super::dirfd`]), so a
//! directory swapped for a symlink mid-walk is skipped, never followed. Excluded directories are
//! pruned before descending; nothing here ever writes.

use super::dirfd::{DirHandle, Identity, Kind, OpenError};
use super::exclusions::Exclusions;
use super::status::{Phase, RootStatus, SharedStatus, Skipped, Unreadable, MAX_UNREADABLE_LISTED};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const MARKER_NAME: &str = "CLAUDE.md";
const BATCH_SIZE: usize = 64;
const BATCH_INTERVAL: Duration = Duration::from_millis(250);
const PROGRESS_EVERY_DIRS: u64 = 64;

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub roots: Vec<PathBuf>,
    pub exclude: Vec<String>,
    pub max_depth: usize,
    pub same_file_system: bool,
    pub home: PathBuf,
    /// v0.2.2: the XDG user directories ([`super::user_dirs`]): like home, never a project root
    /// themselves; what lies below them is walked as usual.
    pub user_dirs: Vec<PathBuf>,
    pub boundaries: Vec<PathBuf>,
    pub fuse_mounts: Vec<PathBuf>,
}

impl ScanOptions {
    /// Home and the user directories are never project roots (§4.2): only the folder itself.
    pub fn never_a_root(&self, dir: &Path) -> bool {
        dir == self.home || self.user_dirs.iter().any(|d| d == dir)
    }
}

impl ScanOptions {
    /// Canonicalize the home directory and add canonical forms of the hard boundaries, so symlinked
    /// prefixes (`/home -> /data/home`) cannot defeat the comparisons.
    fn normalized(&self) -> Self {
        let mut o = self.clone();
        o.home = fs::canonicalize(&self.home).unwrap_or_else(|_| self.home.clone());
        for b in &self.boundaries {
            if let Ok(c) = fs::canonicalize(b) {
                if !o.boundaries.contains(&c) {
                    o.boundaries.push(c);
                }
            }
        }
        o
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub canonical_path: String,
    pub name: String,
    /// SHA-256 of the (bounded) marker content; `None` if it could not be read.
    pub marker_hash: Option<[u8; 32]>,
}

/// A walk of one directory below a configured root (live events, §4.5): the same rules as a
/// full scan, applied from `start`, with the nesting state of `start` supplied by the caller.
#[derive(Debug, Clone)]
pub struct Subtree {
    /// The configured root `start` lies in (canonical); user exclusions are relative to it.
    pub root: PathBuf,
    /// Canonical directory to walk.
    pub start: PathBuf,
    /// A registered project already contains `start` (strictly above it).
    pub inside_project: bool,
    /// Walk at most this many levels below `start` (development roots); `None`: down to
    /// `max_depth` below the root.
    pub max_rel_depth: Option<usize>,
}

/// What a reconciliation's marker scan covers (REQUIREMENTS.md §4.5).
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    /// Every configured root, `max_depth` deep (first launch, or "scan entire home").
    Full,
    /// Only these development roots (parents of session-discovered projects), depth-limited;
    /// the configured roots are checked for availability but not walked.
    DevRoots(&'a [Subtree]),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanSummary {
    pub dirs_visited: u64,
    pub projects_found: u64,
    pub skipped: Skipped,
    /// Folders that could not be read (bounded, see [`MAX_UNREADABLE_LISTED`]).
    pub unreadable: Vec<Unreadable>,
    pub cancelled: bool,
}

/// Count an I/O error; returns the reason it is listed under.
fn record_io_error(skipped: &mut Skipped, e: &io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::PermissionDenied => {
            skipped.permission += 1;
            "permission"
        }
        io::ErrorKind::NotFound => {
            skipped.vanished += 1;
            "vanished"
        }
        _ => {
            skipped.other += 1;
            "other"
        }
    }
}

/// How to open a frame's directory.
enum Open {
    /// A walk root, already opened.
    Root(DirHandle),
    /// `name` inside `parent`, which must still be the directory `expected` that was listed.
    Child {
        parent: Rc<DirHandle>,
        name: OsString,
        expected: Identity,
    },
}

struct Frame {
    open: Open,
    /// Built from the root's canonical path and the entry names; never resolved through symlinks.
    path: PathBuf,
    depth: usize,
    /// A registered project already contains this directory.
    inside_project: bool,
}

struct Walker<'a> {
    opts: &'a ScanOptions,
    /// Registered projects (canonical paths): directories below them follow the nested rule.
    known: &'a HashSet<String>,
    cancel: &'a AtomicBool,
    status: &'a SharedStatus,
    sink: &'a mut dyn FnMut(Vec<Candidate>) -> bool,
    summary: ScanSummary,
    batch: Vec<Candidate>,
    last_flush: Instant,
    seen: HashSet<String>,
    roots: Vec<RootStatus>,
}

/// Walk every configured root, streaming batches of project candidates to `sink`
/// (which returns `false` to abort, e.g. when the database writer is gone).
pub fn scan(
    opts: &ScanOptions,
    cancel: &AtomicBool,
    status: &SharedStatus,
    sink: &mut dyn FnMut(Vec<Candidate>) -> bool,
) -> ScanSummary {
    scan_scope(opts, &HashSet::new(), Scope::Full, cancel, status, sink)
}

/// The marker scan of a reconciliation: [`Scope::Full`] walks every root, [`Scope::DevRoots`]
/// only the given development roots. `known` projects make the directories below them nested.
pub fn scan_scope(
    opts: &ScanOptions,
    known: &HashSet<String>,
    scope: Scope<'_>,
    cancel: &AtomicBool,
    status: &SharedStatus,
    sink: &mut dyn FnMut(Vec<Candidate>) -> bool,
) -> ScanSummary {
    let opts = &opts.normalized();
    status.update(|s| {
        s.phase = Phase::Scanning;
        s.dirs_visited = 0;
        s.projects_found = 0;
        s.skipped = Skipped::default();
        s.unreadable.clear();
    });
    let mut w = Walker {
        opts,
        known,
        cancel,
        status,
        sink,
        summary: ScanSummary::default(),
        batch: Vec::new(),
        last_flush: Instant::now(),
        seen: HashSet::new(),
        roots: Vec::new(),
    };
    match scope {
        Scope::Full => {
            for root in &opts.roots {
                if w.summary.cancelled {
                    break;
                }
                w.scan_root(root);
            }
        }
        Scope::DevRoots(subtrees) => {
            for root in &opts.roots {
                let state = w.root_state(root).map(|_| "ok").unwrap_or_else(|s| s);
                w.roots.push(RootStatus {
                    path: root.to_string_lossy().into_owned(),
                    state,
                });
            }
            for sub in subtrees {
                if w.summary.cancelled {
                    break;
                }
                w.scan_subtree(sub);
            }
        }
    }
    w.flush();
    let (summary, roots) = (w.summary.clone(), w.roots);
    status.update(|s| {
        s.phase = Phase::Idle;
        s.dirs_visited = summary.dirs_visited;
        s.projects_found = summary.projects_found;
        s.skipped = summary.skipped.clone();
        s.unreadable = summary.unreadable.clone();
        s.roots = roots;
    });
    summary
}

/// Walk one directory below a configured root with the full-scan rules (no status updates).
/// Used for live events: a directory or `CLAUDE.md` that appeared in a watched area.
pub fn scan_subtree(
    opts: &ScanOptions,
    sub: &Subtree,
    known: &HashSet<String>,
    cancel: &AtomicBool,
    sink: &mut dyn FnMut(Vec<Candidate>) -> bool,
) -> ScanSummary {
    let opts = &opts.normalized();
    let status = SharedStatus::default();
    let mut w = Walker {
        opts,
        known,
        cancel,
        status: &status,
        sink,
        summary: ScanSummary::default(),
        batch: Vec::new(),
        last_flush: Instant::now(),
        seen: HashSet::new(),
        roots: Vec::new(),
    };
    w.scan_subtree(sub);
    w.flush();
    w.summary
}

impl Walker<'_> {
    fn root_state(&self, root: &Path) -> Result<PathBuf, &'static str> {
        let canonical = fs::canonicalize(root).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => "missing",
            _ => "unreadable",
        })?;
        if canonical.to_str().is_none() {
            return Err("non_utf8");
        }
        if self
            .opts
            .boundaries
            .iter()
            .any(|b| canonical == *b || canonical.starts_with(b))
        {
            return Err("forbidden");
        }
        match fs::metadata(&canonical) {
            Ok(m) if m.is_dir() => Ok(canonical),
            Ok(_) => Err("not_a_directory"),
            Err(_) => Err("unreadable"),
        }
    }

    fn count_open_error(&mut self, e: OpenError, path: &Path) {
        let reason = match e {
            OpenError::Replaced => {
                self.summary.skipped.changed += 1;
                "changed"
            }
            OpenError::Io(e) => record_io_error(&mut self.summary.skipped, &e),
        };
        self.list_unreadable(path, reason);
    }

    /// Remember an unreadable folder for the status (once, bounded).
    fn list_unreadable(&mut self, path: &Path, reason: &'static str) {
        let list = &mut self.summary.unreadable;
        if list.len() >= MAX_UNREADABLE_LISTED {
            return;
        }
        let path = crate::view::display_path(&path.to_string_lossy(), &self.opts.home);
        if !list.iter().any(|u| u.path == path) {
            list.push(Unreadable { path, reason });
        }
    }

    fn exclusions_for(&self, canonical_root: &Path) -> Option<Exclusions> {
        Exclusions::new(
            canonical_root,
            &self.opts.home,
            &self.opts.exclude,
            &self.opts.boundaries,
            &self.opts.fuse_mounts,
        )
        .ok()
    }

    fn scan_root(&mut self, root: &Path) {
        let display = root.to_string_lossy().into_owned();
        let canonical = match self.root_state(root) {
            Ok(c) => c,
            Err(state) => {
                self.roots.push(RootStatus {
                    path: display,
                    state,
                });
                return;
            }
        };
        let Some(exclusions) = self.exclusions_for(&canonical) else {
            self.roots.push(RootStatus {
                path: display,
                state: "unreadable",
            });
            return;
        };
        let handle = match DirHandle::open_root(&canonical) {
            Ok(h) => h,
            Err(e) => {
                self.count_open_error(e, &canonical);
                self.roots.push(RootStatus {
                    path: display,
                    state: "unreadable",
                });
                return;
            }
        };
        self.roots.push(RootStatus {
            path: display,
            state: "ok",
        });
        let root_dev = handle.identity().dev;
        let limit = self.opts.max_depth;
        self.walk(
            Frame {
                open: Open::Root(handle),
                path: canonical,
                depth: 0,
                inside_project: false,
            },
            &exclusions,
            root_dev,
            limit,
        );
    }

    /// Walk `sub.start` as if a full scan of `sub.root` had reached it.
    fn scan_subtree(&mut self, sub: &Subtree) {
        let Ok(rel) = sub.start.strip_prefix(&sub.root) else {
            return;
        };
        let depth = rel.components().count();
        if depth > self.opts.max_depth
            || fs::canonicalize(&sub.start).ok().as_deref() != Some(sub.start.as_path())
        {
            return;
        }
        let Some(exclusions) = self.exclusions_for(&sub.root) else {
            return;
        };
        // Every directory from the root down to `start` must be one a full scan would enter.
        let mut path = sub.root.clone();
        for c in rel.components() {
            path.push(c);
            if path.to_str().is_none()
                || exclusions
                    .exclude_dir(&path, path.file_name().unwrap_or_default())
                    .is_some()
            {
                return;
            }
        }
        let (Ok(root_md), Ok(handle)) = (fs::metadata(&sub.root), DirHandle::open_root(&sub.start))
        else {
            return;
        };
        use std::os::unix::fs::MetadataExt;
        if self.opts.same_file_system && handle.identity().dev != root_md.dev() {
            return;
        }
        let limit = sub
            .max_rel_depth
            .map_or(self.opts.max_depth, |d| self.opts.max_depth.min(depth + d));
        self.walk(
            Frame {
                open: Open::Root(handle),
                path: sub.start.clone(),
                depth,
                inside_project: sub.inside_project,
            },
            &exclusions,
            root_md.dev(),
            limit,
        );
    }

    /// Preorder walk from `first`, at most `depth_limit` levels below the configured root.
    fn walk(&mut self, first: Frame, exclusions: &Exclusions, root_dev: u64, depth_limit: usize) {
        let mut stack = vec![first];
        while let Some(frame) = stack.pop() {
            if self.cancel.load(Ordering::Relaxed) {
                self.summary.cancelled = true;
                return;
            }
            self.visit(frame, exclusions, root_dev, depth_limit, &mut stack);
        }
    }

    fn visit(
        &mut self,
        frame: Frame,
        exclusions: &Exclusions,
        root_dev: u64,
        depth_limit: usize,
        stack: &mut Vec<Frame>,
    ) {
        self.summary.dirs_visited += 1;
        if self
            .summary
            .dirs_visited
            .is_multiple_of(PROGRESS_EVERY_DIRS)
        {
            self.publish_progress();
        }
        let mut dir = match frame.open {
            Open::Root(h) => h,
            Open::Child {
                parent,
                name,
                expected,
            } => match parent.open_child(&name, expected) {
                Ok(h) => h,
                Err(e) => {
                    self.count_open_error(e, &frame.path);
                    return;
                }
            },
        };
        let (entries, errors) = dir.entries();
        for e in &errors {
            let reason = record_io_error(&mut self.summary.skipped, e);
            self.list_unreadable(&frame.path, reason);
        }

        let mut marker: Option<bool> = None; // Some(is_symlink) for a valid marker
        let mut has_git = false;
        let mut subdirs: Vec<(OsString, Identity)> = Vec::new();
        for entry in entries {
            if entry.name == ".git" {
                has_git = true; // any kind: a .git file marks a worktree or submodule
            }
            match entry.kind {
                Kind::File if entry.name == MARKER_NAME => marker = Some(false),
                Kind::Symlink if entry.name == MARKER_NAME => {
                    if dir.symlink_resolves_to_file_beneath(&entry.name) {
                        marker = Some(true);
                    } else {
                        self.summary.skipped.rejected_markers += 1;
                    }
                }
                // (a *directory* named CLAUDE.md is not a marker; it is walked like any other)
                Kind::Dir(id) => subdirs.push((entry.name, id)),
                Kind::File | Kind::Symlink | Kind::Other => {}
            }
        }

        let mut inside_project = frame.inside_project;
        if let Some(symlink) = marker {
            if !self.opts.never_a_root(&frame.path) && (!inside_project || has_git) {
                let hash = dir.marker_hash(std::ffi::OsStr::new(MARKER_NAME), symlink);
                self.register(&frame.path, hash);
                inside_project = true;
            }
        }
        // A registered project (e.g. found from a session) contains its subdirectories too.
        if frame.path.to_str().is_some_and(|p| self.known.contains(p)) {
            inside_project = true;
        }

        if frame.depth >= depth_limit {
            return;
        }
        subdirs.sort_by(|a, b| a.0.cmp(&b.0));
        let dir = Rc::new(dir);
        for (name, id) in subdirs.into_iter().rev() {
            if name.to_str().is_none() {
                self.summary.skipped.non_utf8 += 1;
                continue;
            }
            let child = frame.path.join(&name);
            if exclusions.exclude_dir(&child, &name).is_some()
                || (self.opts.same_file_system && id.dev != root_dev)
            {
                self.summary.skipped.excluded += 1;
                continue;
            }
            stack.push(Frame {
                open: Open::Child {
                    parent: Rc::clone(&dir),
                    name,
                    expected: id,
                },
                path: child,
                depth: frame.depth + 1,
                inside_project,
            });
        }
    }

    fn register(&mut self, dir: &Path, marker_hash: Option<[u8; 32]>) {
        let Some(path) = dir.to_str() else { return };
        if !self.seen.insert(path.to_string()) {
            return; // overlapping roots
        }
        let name = dir
            .file_name()
            .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
        self.summary.projects_found += 1;
        self.batch.push(Candidate {
            canonical_path: path.to_string(),
            name,
            marker_hash,
        });
        if self.batch.len() >= BATCH_SIZE || self.last_flush.elapsed() >= BATCH_INTERVAL {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.last_flush = Instant::now();
        self.publish_progress();
        if self.batch.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.batch);
        if !(self.sink)(batch) {
            self.summary.cancelled = true;
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn publish_progress(&self) {
        let (dirs, found, skipped, unreadable) = (
            self.summary.dirs_visited,
            self.summary.projects_found,
            self.summary.skipped.clone(),
            self.summary.unreadable.clone(),
        );
        self.status.update(|s| {
            s.dirs_visited = dirs;
            s.projects_found = found;
            s.skipped = skipped;
            s.unreadable = unreadable;
        });
    }
}
