//! Per-song mixer settings persistence (fader/pan/EQ/comp, master, and later
//! per-track names).
//!
//! Stored **off the SD card** in Application Support — never written back to the
//! card — keyed by a *content fingerprint* rather than the folder name, because
//! the app renames songs (Milestone 3 rewrites the filenames) and a rename must
//! not detach a song from its saved settings. The JSON schema is owned by the
//! Dart side; this module only fingerprints and does atomic file IO.

use std::io::Write;
use std::path::PathBuf;

use tascam_core::device::{
    detect_profile_for_song, tapelet_read_notes, tapelet_write_notes, TASCAM,
};
use tascam_core::fs::RealFs;
use tascam_core::model::Track;
use tascam_core::scan::scan_song_with;

/// Deterministic FNV-1a (64-bit) — stable across Rust versions, unlike the
/// std hasher, so a toolchain upgrade can't silently orphan saved settings.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Stable identity for a set of tracks: a hash of their sorted (track-number,
/// byte-size) pairs. Renaming changes filenames, not sizes; moving the card
/// preserves content — so this survives both, and byte-exact sizes make
/// collisions between distinct recordings effectively impossible. `None` when
/// there are no sized tracks to key on.
///
/// Internal helper (used by the engine and [`song_fingerprint`]); hidden from
/// the bridge because its `&[Track]` argument isn't an FRB-mirrored type.
#[flutter_rust_bridge::frb(ignore)]
pub fn fingerprint_of(tracks: &[Track]) -> Option<String> {
    let mut pairs: Vec<(u8, u64)> = tracks
        .iter()
        .filter(|t| t.size > 0)
        .map(|t| (t.tr, t.size))
        .collect();
    if pairs.is_empty() {
        return None;
    }
    pairs.sort_unstable();
    let mut bytes = Vec::with_capacity(pairs.len() * 9);
    for (tr, size) in pairs {
        bytes.push(tr);
        bytes.extend_from_slice(&size.to_le_bytes());
    }
    Some(format!("{:016x}", fnv1a(&bytes)))
}

/// Stable fingerprint for the song in `folder` (see [`fingerprint_of`]).
///
/// Device-aware: the song's tracks are parsed under the profile detected from
/// the mount (the folder's grandparent, `<mount>/<songs_root>/<song>`), falling
/// back to Tascam. Without this an OP-1F tape parses to zero tracks under the
/// Tascam naming rules, so no fingerprint is produced and the song's saved mix
/// can neither be written nor restored.
pub fn song_fingerprint(folder: String) -> Result<String, String> {
    let fs = RealFs;
    let profile = match detect_profile_for_song(&fs, &folder) {
        Some(p) => p,
        None => &TASCAM,
    };
    let song = scan_song_with(&fs, &folder, profile).map_err(|e| e.to_string())?;
    fingerprint_of(&song.tracks).ok_or_else(|| "no tracks to fingerprint".to_string())
}

/// `~/Library/Application Support/Takeup/songs/` (created if missing).
/// Application Support, not Caches — the OS can purge Caches, where the track
/// cache lives; saved mixes must persist.
fn settings_dir() -> Result<PathBuf, String> {
    let home = std::env::var("HOME").map_err(|_| "no HOME".to_string())?;
    let dir = PathBuf::from(home).join("Library/Application Support/Takeup/songs");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create settings dir: {e}"))?;
    Ok(dir)
}

fn settings_path(fingerprint: &str) -> Result<PathBuf, String> {
    // fingerprint is our own hex; reject anything else so it can't escape the dir.
    if fingerprint.is_empty() || !fingerprint.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("bad fingerprint".into());
    }
    Ok(settings_dir()?.join(format!("{fingerprint}.json")))
}

/// `~/Library/Application Support/Takeup/app.json` — a single blob of
/// app-wide preferences (not per song). Its parent is the `songs/` dir's
/// parent, so it shares the same Application Support root.
fn app_settings_path() -> Result<PathBuf, String> {
    let dir = settings_dir()?; // ensures the Takeup tree exists
    let root = dir
        .parent()
        .ok_or_else(|| "no app support root".to_string())?;
    Ok(root.join("app.json"))
}

/// Read the app-wide settings JSON, or `None` if it's never been written (or is
/// unreadable) — the caller falls back to defaults. The schema is Dart-owned
/// (e.g. per-card UI toggles); this layer only does atomic file IO.
pub fn read_app_settings() -> Option<String> {
    let path = app_settings_path().ok()?;
    std::fs::read_to_string(path).ok()
}

/// Write the app-wide settings JSON atomically (temp file + rename).
pub fn write_app_settings(json: String) -> Result<(), String> {
    let path = app_settings_path()?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("create tmp: {e}"))?;
        f.write_all(json.as_bytes()).map_err(|e| format!("write: {e}"))?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename: {e}"))?;
    Ok(())
}

/// Read a song's saved settings JSON, or `None` if absent or unreadable
/// (a missing/corrupt file falls back to defaults rather than erroring).
pub fn read_song_settings(fingerprint: String) -> Option<String> {
    let path = settings_path(&fingerprint).ok()?;
    std::fs::read_to_string(path).ok()
}

/// Write a song's settings JSON atomically (temp file + rename) so a crash
/// mid-write can never leave a half-written, corrupt file.
pub fn write_song_settings(fingerprint: String, json: String) -> Result<(), String> {
    let path = settings_path(&fingerprint)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("create tmp: {e}"))?;
        f.write_all(json.as_bytes()).map_err(|e| format!("write: {e}"))?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename: {e}"))?;
    Ok(())
}

/// Mirror a song's notes ONTO the SD card as plain text — `notes.txt` inside the
/// song folder — written atomically (temp file + rename) so a crash mid-write
/// can't leave a half-written scrap. This is only a *mirror*: the off-card
/// settings JSON is the source of truth. It adds/overwrites this one sidecar and
/// never touches the song's audio. An empty `text` removes the file, so clearing
/// the notepad leaves no stray note behind on the card.
pub fn write_song_note(folder: String, text: String) -> Result<(), String> {
    // Tapelet keeps its notes in the session's own `session_metadata.json`
    // `notes` field, so they match what Tapelet shows and travel with the
    // session; every other device uses the plain `notes.txt` sidecar below.
    if is_tapelet(&folder) {
        return tapelet_write_notes(&RealFs, &folder, &text).map_err(|e| e.to_string());
    }
    let dir = PathBuf::from(&folder);
    if !dir.is_dir() {
        return Err("song folder not found".into());
    }
    let path = dir.join("notes.txt");
    if text.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("remove note: {e}")),
        };
    }
    let tmp = path.with_extension("txt.tmp");
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("create tmp: {e}"))?;
        f.write_all(text.as_bytes()).map_err(|e| format!("write: {e}"))?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename: {e}"))?;
    Ok(())
}

/// Read a song's `notes.txt` sidecar from the SD card, or `None` if absent or
/// unreadable. Used as a restore fallback when this machine has no off-card
/// settings for the song (e.g. the card was moved to a new computer), so notes
/// typed on one machine reappear on another.
pub fn read_song_note(folder: String) -> Option<String> {
    if is_tapelet(&folder) {
        return tapelet_read_notes(&RealFs, &folder);
    }
    let path = PathBuf::from(&folder).join("notes.txt");
    std::fs::read_to_string(path).ok()
}

/// True when `folder` is a Tapelet session — notes live in its
/// `session_metadata.json` rather than a `notes.txt` sidecar.
fn is_tapelet(folder: &str) -> bool {
    detect_profile_for_song(&RealFs, folder).map(|p| p.id()) == Some("tapelet")
}

#[cfg(test)]
mod note_tests {
    use super::{read_song_note, write_song_note};

    #[test]
    fn write_read_clear_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tascam_note_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.to_string_lossy().to_string();

        // Absent → None.
        assert_eq!(read_song_note(folder.clone()), None);

        // Write → file exists with exact bytes, no stray tmp left behind.
        write_song_note(folder.clone(), "take 4 was the one\nmic 3ft back".into()).unwrap();
        assert_eq!(
            read_song_note(folder.clone()).as_deref(),
            Some("take 4 was the one\nmic 3ft back")
        );
        assert!(!dir.join("notes.txt.tmp").exists(), "tmp file left behind");

        // Overwrite replaces, doesn't append.
        write_song_note(folder.clone(), "redo BVs".into()).unwrap();
        assert_eq!(read_song_note(folder.clone()).as_deref(), Some("redo BVs"));

        // Empty text removes the sidecar; clearing an already-clear note is ok.
        write_song_note(folder.clone(), String::new()).unwrap();
        assert_eq!(read_song_note(folder.clone()), None);
        write_song_note(folder.clone(), String::new()).unwrap();

        // Missing folder → Err, never a panic.
        assert!(write_song_note(dir.join("nope").to_string_lossy().into(), "x".into()).is_err());

        std::fs::remove_dir_all(&dir).ok();
    }
}
