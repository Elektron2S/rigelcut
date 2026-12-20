//! Recent-files list: pure list logic (most recent first, de-duplicated, capped).

use std::path::{Path, PathBuf};

/// Maximum number of remembered files.
pub const MAX_RECENT: usize = 10;

/// Canonical form of `path` (falls back to the path itself if it cannot be resolved).
pub fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Move/insert `canon` (already canonical) to the front of `list`, drop duplicates, cap at `max`.
pub fn promote(list: &mut Vec<PathBuf>, canon: PathBuf, max: usize) {
    list.retain(|p| *p != canon);
    list.insert(0, canon);
    list.truncate(max);
}

/// Record `path` as most recently used.
pub fn push(list: &mut Vec<PathBuf>, path: &Path) {
    promote(list, canonical(path), MAX_RECENT);
}

/// Remove `path` from the list (e.g. because the file no longer exists).
pub fn remove(list: &mut Vec<PathBuf>, path: &Path) {
    list.retain(|p| p != path);
}

/// Directory to start a file dialog in: `dir` if it still exists.
pub fn dialog_dir(dir: &Option<PathBuf>) -> Option<&Path> {
    dir.as_deref().filter(|d| d.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn most_recent_first() {
        let mut l = vec![];
        promote(&mut l, p("/a"), 10);
        promote(&mut l, p("/b"), 10);
        assert_eq!(l, vec![p("/b"), p("/a")]);
    }

    #[test]
    fn dedupes_and_moves_to_front() {
        let mut l = vec![];
        for x in ["/a", "/b", "/c", "/a"] {
            promote(&mut l, p(x), 10);
        }
        assert_eq!(l, vec![p("/a"), p("/c"), p("/b")]);
    }

    #[test]
    fn caps_at_max() {
        let mut l = vec![];
        for i in 0..15 {
            promote(&mut l, p(&format!("/f{i}")), MAX_RECENT);
        }
        assert_eq!(l.len(), 10);
        assert_eq!(l[0], p("/f14"));
        assert_eq!(l[9], p("/f5"));
    }

    #[test]
    fn push_dedupes_by_canonical_path() {
        let dir = std::env::temp_dir().join(format!("ff-recent-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let f = dir.join("x.svg");
        std::fs::write(&f, "").unwrap();
        let alias = dir.join("sub").join("..").join("x.svg");
        let mut l = vec![];
        push(&mut l, &f);
        push(&mut l, &alias);
        assert_eq!(l.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_and_dialog_dir() {
        let mut l = vec![p("/a"), p("/b")];
        remove(&mut l, Path::new("/a"));
        assert_eq!(l, vec![p("/b")]);
        assert!(dialog_dir(&Some(p("/definitely/not/here"))).is_none());
        assert!(dialog_dir(&None).is_none());
    }

    #[test]
    fn old_settings_without_field_load() {
        let s: crate::model::Settings = serde_json::from_str("{}").unwrap();
        assert!(s.recent_files.is_empty());
    }
}
