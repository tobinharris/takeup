//! Domain model: the TASCAM card as we understand it.

use serde::{Deserialize, Serialize};

/// Size in bytes of an "empty" TASCAM track (header only, no audio). Used to
/// tell a real recording from a placeholder created by a botched rename.
pub const EMPTY_TRACK_BYTES: u64 = 5548;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    Recorded,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub file_name: String,
    /// The `<middle>` portion of `01_<middle>_TRnn.wav`.
    pub middle: String,
    /// Track number 1..=12.
    pub tr: u8,
    pub size: u64,
    pub locked: bool,
}

impl Track {
    pub fn kind(&self) -> TrackKind {
        if self.size <= EMPTY_TRACK_BYTES {
            TrackKind::Empty
        } else {
            TrackKind::Recorded
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SongStatus {
    /// Track middles already equal the folder name — nothing to do.
    Ok,
    /// Tracks use a single old name that should become the folder name.
    NeedsRename { from: String },
    /// Real audio under `from` plus a full set of placeholder files already
    /// named after the folder; placeholders get moved aside, real audio renamed.
    Dual { from: String },
    /// No `01_*_TRnn.wav` files in the folder.
    Empty,
    /// More than one old name present — refuse to guess.
    Ambiguous { middles: Vec<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Song {
    /// Absolute path to the song folder.
    pub folder: String,
    /// Folder basename — the target `<middle>` for the tracks.
    pub name: String,
    pub status: SongStatus,
    pub tracks: Vec<Track>,
    /// Most recent track mtime (Unix seconds), else the folder's; 0 if unknown.
    /// "Most recently worked on" ordering sorts by this, descending.
    #[serde(default)]
    pub mtime: i64,
}

impl Song {
    pub fn needs_change(&self) -> bool {
        matches!(
            self.status,
            SongStatus::NeedsRename { .. } | SongStatus::Dual { .. }
        )
    }
}
