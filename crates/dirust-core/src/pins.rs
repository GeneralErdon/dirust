//! Hand placements (M2b spec §9): files an assignment put somewhere, which
//! later runs leave alone while they are unchanged.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::plan::FileStamp;

/// Pinned files: absolute path → the stamp recorded after placing it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pins(HashMap<PathBuf, FileStamp>);

impl Pins {
    /// Add or replace a pin.
    pub fn insert(&mut self, path: PathBuf, stamp: FileStamp) {
        self.0.insert(path, stamp);
    }

    /// Whether the file at `path` with `stamp` is the one placed by hand
    /// (same path, size and mtime).
    pub fn is_hand_placed(&self, path: &Path, stamp: FileStamp) -> bool {
        self.0.get(path) == Some(&stamp)
    }

    /// Number of pins.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are no pins.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Every pin, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (&Path, FileStamp)> {
        self.0.iter().map(|(p, s)| (p.as_path(), *s))
    }
}
