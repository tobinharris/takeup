//! Scanning: turn folders on disk into the [`Song`] model.
//!
//! Generic over a [`DeviceProfile`] (via the `*_with` functions); the plain
//! [`scan_song`] / [`scan_root`] keep the TASCAM Model-series behaviour so
//! existing callers are unchanged.

use crate::device::{DeviceProfile, TascamProfile};
use crate::error::Result;
use crate::fs::{join, FileSystem};
use crate::model::{Song, Track};
use regex::Regex;

/// Parse `01_<middle>_TRnn.wav` into `(middle, tr)` — the TASCAM Model-series
/// track naming. Kept as a free function (several callers use it directly); the
/// device-generic entry point is [`DeviceProfile::parse_track`].
pub fn parse_track(file_name: &str) -> Option<(String, u8)> {
    // Compiled once per process.
    let re = track_regex();
    let caps = re.captures(file_name)?;
    let middle = caps.name("mid")?.as_str().to_string();
    let tr: u8 = caps.name("n")?.as_str().parse().ok()?;
    Some((middle, tr))
}

fn track_regex() -> &'static Regex {
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^01_(?P<mid>.+)_TR(?P<n>\d{2})\.wav$").unwrap())
}

/// Scan a single song folder under a given device profile.
pub fn scan_song_with(
    fs: &dyn FileSystem,
    folder: &str,
    profile: &dyn DeviceProfile,
) -> Result<Song> {
    // The name is usually the folder basename, but a device may keep it in a
    // sidecar (Tapelet's `nameOverride`); the profile decides.
    let name = profile.song_name(fs, folder);
    let entries = fs.list_dir(folder)?;

    // The profile turns the directory listing into tracks. Most devices map one
    // strictly-named file per track; Tapelet takes every `.wav` bar its
    // artefacts (see `DeviceProfile::scan_tracks`).
    let tracks = profile.scan_tracks(&entries);
    let mut by_middle: std::collections::BTreeMap<String, Vec<Track>> =
        std::collections::BTreeMap::new();
    for t in &tracks {
        by_middle.entry(t.middle.clone()).or_default().push(t.clone());
    }

    // "Most recently worked on" signal: newest mtime across the folder's files
    // (tracks and song.sys). Survives our renames, which preserve file mtimes.
    let mtime: i64 = entries
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| e.mtime)
        .max()
        .unwrap_or(0);

    let status = profile.classify(&name, &by_middle);
    Ok(Song {
        folder: folder.to_string(),
        name,
        status,
        tracks,
        mtime,
    })
}

/// Scan a single song folder (TASCAM Model-series — the default device).
pub fn scan_song(fs: &dyn FileSystem, folder: &str) -> Result<Song> {
    scan_song_with(fs, folder, &TascamProfile)
}

/// Scan every immediate (non-hidden) subfolder of a songs root, under a profile.
pub fn scan_root_with(
    fs: &dyn FileSystem,
    root: &str,
    profile: &dyn DeviceProfile,
) -> Result<Vec<Song>> {
    let mut songs = Vec::new();
    let mut entries = fs.list_dir(root)?;
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for e in entries {
        if e.is_dir && !e.name.starts_with('.') {
            let mut song = scan_song_with(fs, &join(root, &e.name), profile)?;
            if song.mtime == 0 {
                song.mtime = e.mtime; // folder mtime as a fallback for empties
            }
            songs.push(song);
        }
    }
    Ok(songs)
}

/// Scan an MTR root (TASCAM Model-series — the default device).
pub fn scan_root(fs: &dyn FileSystem, root: &str) -> Result<Vec<Song>> {
    scan_root_with(fs, root, &TascamProfile)
}
