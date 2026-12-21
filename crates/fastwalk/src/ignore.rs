//! User-supplied directory skip lists.
//!
//! Replaces spacebooster's `walk_stats::is_skipped`: the walker
//! consults an [`IgnoreList`] before descending into any directory.
//!
//! Two complementary matching modes:
//!
//! * **By prefix path** — registered absolute paths skip the
//!   directory itself and everything below it. Use this for
//!   one-off "don't index `/var/cache`" rules.
//! * **By component name** — a `node_modules` entry skips
//!   *every* directory named `node_modules` anywhere in the
//!   tree. This is the practical rule for build / cache /
//!   vendored dirs that appear at many depths.
//!
//! Path canonicalisation is best-effort: registered paths are
//! canonicalised once at construction so that, for example, `~/foo`
//! after expansion matches the resolved `/home/user/foo`. Paths
//! that fail to canonicalise (because they don't exist yet, etc.)
//! are stored as-is.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// A list of directories the walker should not descend into.
///
/// Construct with [`from_paths`](Self::from_paths) or
/// [`from_iter`](FromIterator::from_iter). Queries are O(n) over the
/// list — typically a small handful of entries; the walker calls
/// `is_skipped` once per directory, never per file.
#[derive(Debug, Default, Clone)]
pub struct IgnoreList {
    paths: Vec<PathBuf>,
    /// Basenames that always-match. Carries entries like
    /// `"node_modules"` — any directory with that final
    /// component is skipped no matter where it lives.
    names: Vec<OsString>,
    /// When set, every directory whose basename starts with
    /// `.` is treated as ignored. The behaviour matches
    /// `find`'s and `fd`'s "hidden by default" convention:
    /// dot-folders are usually app state / VCS / per-user
    /// caches that the user does not want surfaced when
    /// searching for files. Composes additively with `names`
    /// and `paths`, and is overridden by enabling it to false
    /// (the constructor default).
    skip_dotdirs: bool,
    /// Optional *allow-list* of subtree roots. When non-empty,
    /// `is_skipped` additionally returns `true` for any
    /// directory that is neither an ancestor of, nor inside,
    /// one of these paths. Combined with the other rules
    /// additively: a directory inside an include-only root is
    /// still skipped if its basename matches `names`, etc.
    ///
    /// Use this to scope a walk to a curated set of subtrees
    /// without losing the standard ignore semantics. The
    /// daemon's two-phase bootstrap uses it to ingest priority
    /// folders (`~/Documents`, `~/Desktop`) before the rest of
    /// the tree.
    include_only: Vec<PathBuf>,
}

impl IgnoreList {
    /// Construct from an iterator of paths. Each path is kept as given and,
    /// where it resolves to something else (a symlinked parent, such as
    /// macOS's `/var` → `/private/var`), canonicalised too, so a walk
    /// started from either spelling skips it.
    #[must_use]
    pub fn from_paths<I, P>(paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let given = paths;
        let mut paths: Vec<PathBuf> = Vec::new();
        for p in given {
            let p: &Path = p.as_ref();
            for q in [p.to_path_buf(), std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())] {
                if !paths.contains(&q) {
                    paths.push(q);
                }
            }
        }
        Self { paths, names: Vec::new(), skip_dotdirs: false, include_only: Vec::new() }
    }

    /// An empty ignore list — nothing is skipped.
    #[must_use]
    pub const fn empty() -> Self {
        Self { paths: Vec::new(), names: Vec::new(), skip_dotdirs: false, include_only: Vec::new() }
    }

    /// Attach a set of *basename* skip patterns.
    ///
    /// Use for "skip every `node_modules` anywhere in the tree"
    /// rules where pinning to a single absolute path doesn't
    /// scale (developer trees have hundreds of `node_modules`
    /// at different depths).
    ///
    /// Builder-style so it composes with
    /// [`from_paths`](Self::from_paths):
    ///
    /// ```
    /// # use fastwalk::IgnoreList;
    /// let list = IgnoreList::from_paths(["/var/cache"]).with_names([
    ///     "node_modules", ".git", "target",
    /// ]);
    /// # let _ = list;
    /// ```
    #[must_use]
    pub fn with_names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.names.extend(names.into_iter().map(Into::into));
        self
    }

    /// Toggle "skip every directory whose basename starts with
    /// `.`" on or off. Defaults to off in [`Self::from_paths`]
    /// / [`Self::empty`]; the daemon flips it on by default and
    /// exposes a CLI flag (`--include-dotdirs`) for users who
    /// want dot-folders indexed.
    ///
    /// Composes with `names` and `paths`: a directory is skipped
    /// if *any* rule matches, so an explicit entry in `names`
    /// (e.g. `.cache`) still applies even with this off.
    #[must_use]
    pub const fn with_skip_dotdirs(mut self, skip: bool) -> Self {
        self.skip_dotdirs = skip;
        self
    }

    /// Restrict the walk to subtrees rooted at one of `paths`.
    /// Directories that are neither ancestors of, nor descended
    /// from, any of these paths are skipped. Pass an empty
    /// iterator (or skip this call entirely) to disable the
    /// restriction.
    ///
    /// Paths are canonicalised where possible so that
    /// `~/Documents` (post-expansion) compares equal to the
    /// resolved `/home/<user>/Documents`. Non-existent paths
    /// are retained as-is, which means they simply won't match
    /// anything during the walk — useful for "this priority
    /// path doesn't exist on this host, ignore it" without
    /// callers having to filter the list themselves.
    #[must_use]
    pub fn with_include_only<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.include_only = paths
            .into_iter()
            .map(|p| {
                let p = p.as_ref();
                std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
            })
            .collect();
        self
    }

    /// Is the list empty?
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.names.is_empty() && !self.skip_dotdirs && self.include_only.is_empty()
    }

    /// Number of registered path entries (excluding names).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.paths.len()
    }

    /// Returns `true` if `dir` is registered exactly, lies
    /// under a registered prefix, or its final component
    /// matches one of the [`with_names`](Self::with_names)
    /// patterns.
    #[must_use]
    pub fn is_skipped(&self, dir: &Path) -> bool {
        // Cheap checks first: name match (catches the common
        // developer-tree case) then the dot-folder rule.
        if let Some(name) = dir.file_name() {
            if !self.names.is_empty() && self.names.iter().any(|n| n == name) {
                return true;
            }
            if self.skip_dotdirs {
                // `OsStr` doesn't have a portable `starts_with`
                // for a `char`, so go through bytes on Unix and
                // a lossy UTF-8 view on other targets. The "."
                // byte is ASCII either way.
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStrExt;
                    if name.as_bytes().first() == Some(&b'.') {
                        return true;
                    }
                }
                #[cfg(not(unix))]
                {
                    if name.to_string_lossy().starts_with('.') {
                        return true;
                    }
                }
            }
        }
        if !self.paths.is_empty() && self.paths.iter().any(|p| dir == p.as_path() || dir.starts_with(p)) {
            return true;
        }
        // Include-only restriction: keep `dir` only if it's an
        // ancestor of an include (so we can descend toward it)
        // or already inside one. Anything else is skipped.
        if !self.include_only.is_empty() {
            let inside_or_ancestor = self
                .include_only
                .iter()
                .any(|inc| dir == inc.as_path() || dir.starts_with(inc) || inc.starts_with(dir));
            if !inside_or_ancestor {
                return true;
            }
        }
        false
    }
}

impl<P: AsRef<Path>> FromIterator<P> for IgnoreList {
    fn from_iter<I: IntoIterator<Item = P>>(iter: I) -> Self {
        Self::from_paths(iter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_ignores_nothing() {
        let list = IgnoreList::empty();
        assert!(!list.is_skipped(Path::new("/anything")));
        assert!(list.is_empty());
    }

    #[test]
    fn exact_match_skipped() {
        let list = IgnoreList::from_paths(["/nonexistent/skip_me"]);
        assert!(list.is_skipped(Path::new("/nonexistent/skip_me")));
    }

    #[test]
    fn descendants_skipped() {
        let list = IgnoreList::from_paths(["/nonexistent/skip_me"]);
        assert!(list.is_skipped(Path::new("/nonexistent/skip_me/inner")));
        assert!(list.is_skipped(Path::new("/nonexistent/skip_me/inner/deeper")));
    }

    #[test]
    fn siblings_not_skipped() {
        let list = IgnoreList::from_paths(["/nonexistent/skip_me"]);
        assert!(!list.is_skipped(Path::new("/nonexistent/skip_me_too")));
        assert!(!list.is_skipped(Path::new("/nonexistent/other")));
    }

    #[test]
    fn names_skip_anywhere_in_tree() {
        let list = IgnoreList::empty().with_names(["node_modules", ".git"]);
        assert!(list.is_skipped(Path::new("/home/a/proj/node_modules")));
        assert!(!list.is_skipped(Path::new("/home/a/proj/node_modules/deep/dir")));
        assert!(list.is_skipped(Path::new("/home/a/proj/.git")));
        // The basename match only fires on the leaf; nested
        // children of a node_modules don't match by name (the
        // walker is expected to stop at the parent and not
        // descend further, which is the right semantic).
        assert!(!list.is_skipped(Path::new("/home/a/proj/src")));
    }

    #[test]
    fn skip_dotdirs_filters_hidden_basenames() {
        let list = IgnoreList::empty().with_skip_dotdirs(true);
        assert!(list.is_skipped(Path::new("/home/a/.config")));
        assert!(list.is_skipped(Path::new("/home/a/.cache")));
        assert!(list.is_skipped(Path::new("/.hidden")));
        // Non-dot basenames pass.
        assert!(!list.is_skipped(Path::new("/home/a/projects")));
        // Only the *leaf* matters — a child of a dot-dir is not
        // itself a dot-dir (the walker stops at the parent).
        assert!(!list.is_skipped(Path::new("/home/a/.config/foo")));
    }

    #[test]
    fn skip_dotdirs_default_off() {
        let list = IgnoreList::empty();
        assert!(!list.is_skipped(Path::new("/home/a/.config")));
    }

    #[test]
    fn include_only_keeps_ancestors_and_descendants() {
        let list = IgnoreList::empty().with_include_only([Path::new("/home/alice/Documents")]);
        // Ancestors: must descend through them to reach the
        // priority subtree, so they shouldn't be skipped.
        assert!(!list.is_skipped(Path::new("/")));
        assert!(!list.is_skipped(Path::new("/home")));
        assert!(!list.is_skipped(Path::new("/home/alice")));
        // The priority subtree root itself.
        assert!(!list.is_skipped(Path::new("/home/alice/Documents")));
        // Inside the priority subtree.
        assert!(!list.is_skipped(Path::new("/home/alice/Documents/work")));
        // Siblings of an ancestor — skipped.
        assert!(list.is_skipped(Path::new("/home/alice/Pictures")));
        assert!(list.is_skipped(Path::new("/var")));
    }

    #[test]
    fn include_only_with_multiple_subtrees_is_union() {
        let list = IgnoreList::empty()
            .with_include_only([Path::new("/home/a/Documents"), Path::new("/home/a/Desktop")]);
        assert!(!list.is_skipped(Path::new("/home/a/Documents")));
        assert!(!list.is_skipped(Path::new("/home/a/Desktop")));
        assert!(!list.is_skipped(Path::new("/home/a/Documents/sub")));
        // A path that doesn't appear in the union is skipped.
        assert!(list.is_skipped(Path::new("/home/a/Downloads")));
    }

    #[test]
    fn include_only_composes_with_names() {
        // Even inside an include-only subtree, name-based
        // ignores still apply.
        let list = IgnoreList::empty()
            .with_include_only([Path::new("/home/a/projects")])
            .with_names(["target", "node_modules"]);
        assert!(!list.is_skipped(Path::new("/home/a/projects")));
        assert!(!list.is_skipped(Path::new("/home/a/projects/foo")));
        assert!(list.is_skipped(Path::new("/home/a/projects/foo/target")));
        assert!(list.is_skipped(Path::new("/home/a/projects/foo/node_modules")));
    }

    #[test]
    fn paths_and_names_compose() {
        let list = IgnoreList::from_paths(["/var/cache"]).with_names(["target"]);
        // Prefix-style rule still works.
        assert!(list.is_skipped(Path::new("/var/cache/foo")));
        // Name-style rule fires regardless of location.
        assert!(list.is_skipped(Path::new("/home/dev/proj/target")));
    }
}
