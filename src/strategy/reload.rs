//! Noticing that a config file changed on disk while greed is running.

use crate::asset::AssetSymbol;
use itertools::Itertools;
use log::info;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Which config files get reloaded when they change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReloadPolicy {
    /// Nothing reloads, as in a backtest, which must use one config throughout.
    Never,
    /// CSV files always reload; TOML files only when `toml` is set.
    OnChange { toml: bool },
}

impl ReloadPolicy {
    pub fn watches(&self, path: &Path) -> bool {
        match self {
            Self::Never => false,
            Self::OnChange { toml } => *toml || path.extension() == Some(OsStr::new("csv")),
        }
    }
}

/// What is compared to decide that a file changed. Any difference counts, so restoring an older
/// copy is noticed too.
#[derive(Debug, PartialEq)]
struct FileStamp {
    modified: Option<SystemTime>,
    length: u64,
}

impl FileStamp {
    /// `None` if the file can't be seen at all.
    fn of(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self {
            modified: metadata.modified().ok(),
            length: metadata.len(),
        })
    }
}

/// Remembers how a file looked, to tell when it changes. It only reads the file's metadata, which
/// is cheap enough to do on every tick.
#[derive(Debug)]
pub struct FileWatch {
    path: PathBuf,
    stamp: Option<FileStamp>,
}

impl FileWatch {
    /// Create this before reading the file, so that a change made during the read is noticed.
    pub fn new(path: PathBuf) -> Self {
        let stamp = FileStamp::of(&path);
        Self { path, stamp }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file changed since the last call, which includes it vanishing or returning.
    pub fn changed(&mut self) -> bool {
        let stamp = FileStamp::of(&self.path);
        let changed = stamp != self.stamp;
        self.stamp = stamp;
        changed
    }
}

/// Logs which symbols a reload added and removed.
pub fn log_symbol_changes(before: &[AssetSymbol], after: &[AssetSymbol]) {
    let added = missing_from(after, before);
    if !added.is_empty() {
        info!("-- added symbols: {}", added.iter().join(", "));
    }
    let removed = missing_from(before, after);
    if !removed.is_empty() {
        info!("-- removed symbols: {}", removed.iter().join(", "));
    }
}

/// The unique symbols in `symbols` that are not in `other`.
fn missing_from<'a>(symbols: &'a [AssetSymbol], other: &[AssetSymbol]) -> Vec<&'a AssetSymbol> {
    symbols
        .iter()
        .filter(|symbol| !other.contains(symbol))
        .unique()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn never_watches_nothing() {
        assert!(!ReloadPolicy::Never.watches(Path::new("a.csv")));
        assert!(!ReloadPolicy::Never.watches(Path::new("a.toml")));
    }

    #[test]
    fn csv_is_watched_without_opting_in() {
        let policy = ReloadPolicy::OnChange { toml: false };
        assert!(policy.watches(Path::new("a.csv")));
        assert!(!policy.watches(Path::new("a.toml")));
        assert!(ReloadPolicy::OnChange { toml: true }.watches(Path::new("a.toml")));
    }

    #[test]
    fn watch_notices_writes_removal_and_return() {
        let path = std::env::temp_dir().join(format!("greed_watch_{}", Uuid::new_v4()));
        std::fs::write(&path, "a").unwrap();
        let mut watch = FileWatch::new(path.clone());
        assert!(!watch.changed());

        std::fs::write(&path, "ab").unwrap();
        assert!(watch.changed());
        assert!(!watch.changed());

        std::fs::remove_file(&path).unwrap();
        assert!(watch.changed());
        assert!(!watch.changed());

        std::fs::write(&path, "ab").unwrap();
        assert!(watch.changed());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn missing_from_lists_each_symbol_once() {
        let vti = AssetSymbol::new("VTI");
        let spy = AssetSymbol::new("SPY");
        let symbols = [vti.clone(), spy.clone(), spy.clone()];
        assert_eq!(missing_from(&symbols, &[vti]), vec![&spy]);
    }
}
