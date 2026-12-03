//! App-facing rename API: preview, apply, and undo/redo a song rename.
//!
//! A single process-global [`CommandStack`] holds the undo/redo history for the
//! session, so the Flutter side can drive Cmd+Z / Cmd+Shift+Z without owning any
//! Rust state itself. All work goes through `tascam_core` against the real disk.

use std::sync::{Mutex, OnceLock};

use tascam_core::command::{
    ClearTrack, Command, CommandStack, CreateSong, ImportTracks, MoveTrack, PhaseInvertTrack,
    RenameSong, SwapChain, SwapTrack,
};
use tascam_core::device::{detect_profile_for_song, tapelet_write_name_override, DeviceProfile, TAPELET};
use tascam_core::error::CoreError;
use tascam_core::fs::{basename, RealFs};
use tascam_core::validate_name;

/// True when `folder` is a Tapelet session, whose rename writes `nameOverride`
/// into `session_metadata.json` rather than moving the (timestamp) folder.
fn is_tapelet(folder: &str) -> bool {
    detect_profile_for_song(&RealFs, folder).map(|p| p.id()) == Some("tapelet")
}

/// A Tapelet rename "plan": there is no folder/track churn — only the session's
/// display name changes (its `nameOverride`). We reuse `folder_change` to carry
/// the name change so the UI still treats it as a rename; the Dart side labels
/// it "Name" for Tapelet rows.
fn tapelet_rename_plan(folder: &str, new_name: &str) -> RenamePlanDto {
    let cur = TAPELET.song_name(&RealFs, folder);
    let to = new_name.trim().to_string();
    let noop = to == cur;
    RenamePlanDto {
        summary: if noop {
            "Name unchanged".to_string()
        } else {
            format!("Rename to “{to}” (saved in the session, not the folder)")
        },
        folder_change: if noop {
            None
        } else {
            Some(NameChange { from: cur, to })
        },
        moves: Vec::new(),
        renames: Vec::new(),
        noop,
    }
}

/// One `from → to` change, for previewing what a rename would do.
#[derive(Debug, Clone)]
pub struct NameChange {
    pub from: String,
    pub to: String,
}

/// A previewable, human-readable description of a proposed rename.
#[derive(Debug, Clone)]
pub struct RenamePlanDto {
    /// One-line summary, e.g. "rename folder Robber → Robber II, rename 12 track(s)".
    pub summary: String,
    /// The folder basename change, when the folder itself would be renamed.
    pub folder_change: Option<NameChange>,
    /// Placeholder files moved aside (dual-folder case).
    pub moves: Vec<NameChange>,
    /// Real track files renamed into place.
    pub renames: Vec<NameChange>,
    /// True when nothing would change (already correct).
    pub noop: bool,
}

fn stack() -> &'static Mutex<CommandStack> {
    static STACK: OnceLock<Mutex<CommandStack>> = OnceLock::new();
    STACK.get_or_init(|| Mutex::new(CommandStack::new()))
}

/// A previewable description of moving/duplicating a track to another channel.
#[derive(Debug, Clone)]
pub struct TrackMovePlanDto {
    /// One-line summary, e.g. "move TR03 → TR05 (replaces recorded audio)".
    pub summary: String,
    /// True when the target channel holds real audio (drives the UI warning).
    pub replaces_recorded: bool,
}

/// Dry-run a track move/duplicate: `from_tr`/`to_tr` are channel numbers (1..=10),
/// `duplicate` copies instead of moving.
pub fn preview_track_move(
    folder: String,
    from_tr: u8,
    to_tr: u8,
    duplicate: bool,
) -> Result<TrackMovePlanDto, String> {
    let fs = RealFs;
    let plan = MoveTrack::new(&folder, from_tr, to_tr, duplicate)
        .preview(&fs)
        .map_err(|e| e.to_string())?;
    Ok(TrackMovePlanDto {
        summary: plan.summary,
        replaces_recorded: plan.replaces_recorded,
    })
}

/// Apply a track move/duplicate and push it onto the shared undo stack (so the
/// same Cmd+Z / undo path covers it alongside renames).
pub fn apply_track_move(
    folder: String,
    from_tr: u8,
    to_tr: u8,
    duplicate: bool,
) -> Result<(), String> {
    let fs = RealFs;
    let cmd = MoveTrack::new(&folder, from_tr, to_tr, duplicate);
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    s.apply(&fs, &cmd).map_err(|e| e.to_string())?;
    Ok(())
}

/// Dry-run a channel swap: `from_tr`/`to_tr` are channel numbers (1..=10).
/// Both slots must hold a file.
pub fn preview_track_swap(
    folder: String,
    from_tr: u8,
    to_tr: u8,
) -> Result<TrackMovePlanDto, String> {
    let fs = RealFs;
    let plan = SwapTrack::new(&folder, from_tr, to_tr)
        .preview(&fs)
        .map_err(|e| e.to_string())?;
    Ok(TrackMovePlanDto {
        summary: plan.summary,
        replaces_recorded: plan.replaces_recorded,
    })
}

/// Apply a channel swap and push it onto the shared undo stack.
pub fn apply_track_swap(folder: String, from_tr: u8, to_tr: u8) -> Result<(), String> {
    let fs = RealFs;
    let cmd = SwapTrack::new(&folder, from_tr, to_tr);
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    s.apply(&fs, &cmd).map_err(|e| e.to_string())?;
    // A same-size swap keeps the content fingerprint, so drop the stale cache.
    crate::api::engine::invalidate_decoded_cache_for(&folder);
    Ok(())
}

/// Apply a drag-to-reorder as a single undoable action: an ordered chain of
/// channel content-swaps (`from_trs[i]` ↔ `to_trs[i]`), recorded in one receipt
/// so one undo reverses the whole move. Two parallel lists (rather than tuples)
/// keep the generated binding simple.
pub fn apply_track_reorder(
    folder: String,
    from_trs: Vec<u8>,
    to_trs: Vec<u8>,
) -> Result<(), String> {
    if from_trs.len() != to_trs.len() {
        return Err("reorder: mismatched swap lists".to_string());
    }
    let pairs: Vec<(u8, u8)> = from_trs.into_iter().zip(to_trs).collect();
    let fs = RealFs;
    let cmd = SwapChain::new(folder.clone(), pairs);
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    s.apply(&fs, &cmd).map_err(|e| e.to_string())?;
    // Content-swaps keep byte sizes (and the fingerprint), so drop the cache.
    crate::api::engine::invalidate_decoded_cache_for(&folder);
    Ok(())
}

/// Prepare a dropped audio file for a read-only device (OP-1 Field): decode,
/// resample to 44.1k and convert to a device-ready 24-bit stereo WAV, written to
/// `dest`. Does **not** touch the device — the user drags the result into Field
/// Kit, which performs the actual tape write. Returns the path written.
///
/// `trs` is the target channel(s) (informational — the file is the same for any
/// channel; the UI names `dest` after the channel). No undo stack: this writes
/// an ordinary local file the user owns.
pub fn prepare_import_file(
    folder: String,
    trs: Vec<u8>,
    src_path: String,
    dest: String,
) -> Result<String, String> {
    let _ = (folder, trs); // reserved for future per-channel shaping
    let bytes = crate::api::import::prepare_stereo_wav(&src_path)?;
    std::fs::write(&dest, &bytes).map_err(|e| format!("write {dest}: {e}"))?;
    Ok(dest)
}

/// Import an audio file into one or two channel slots as a single undoable
/// action. `trs` is the target channel(s): one for a mono strip, or two adjacent
/// channels for a stereo strip (L→`trs[0]`, R→`trs[1]`). The file is decoded,
/// resampled to the song's rate, and printed as device-valid 24-bit mono WAV(s)
/// via a template splice (keeps the slot's device header; reversible). Writes to
/// the card, so it goes through the shared undo stack.
pub fn apply_reference_import(
    folder: String,
    trs: Vec<u8>,
    src_path: String,
) -> Result<(), String> {
    use tascam_core::device::ImportStrategy;
    let fs = RealFs;
    let profile = tascam_core::device::detect_profile_for_song(&fs, &folder);
    if let Some(ImportStrategy::PrepareForExternalImport) = profile.map(|p| p.import_strategy()) {
        // This device's mount is read-only (OP-1 Field over Field Kit); the UI
        // must route the drop to `prepare_import_file` instead, not here.
        return Err(
            "this device is read-only — prepare a file for Field Kit instead".to_string(),
        );
    }
    // Model-series (or unknown): in-folder rename onto the writable card; relock
    // only where the device has a per-file lock (`uchg`).
    let items = crate::api::import::prepare_import(&src_path, &folder, &trs)?;
    let relock = profile.map(|p| p.caps().lock).unwrap_or(true);
    let cmd = ImportTracks::new(folder.clone(), items).with_relock(relock);
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    s.apply(&fs, &cmd).map_err(|e| e.to_string())?;
    // New audio changes the slot's byte size, so drop any stale decoded cache.
    crate::api::engine::invalidate_decoded_cache_for(&folder);
    Ok(())
}

/// Create a new, empty song folder (e.g. "References") on the card by cloning an
/// existing song's `song.sys` and one of its empty track templates into 12 fresh
/// `01_<name>_TRnn.wav` slots. Reversible via the shared undo stack: one undo
/// deletes the files and removes the folder. `mtr` is the card's MTR directory;
/// `template_song` is an existing song folder to clone from. Returns the new
/// song's folder path so the UI can select it.
///
/// Cloning `song.sys` is unverified on real hardware — confirm the created song
/// mounts and plays on a Model 12 before trusting this.
pub fn apply_create_song(
    mtr: String,
    name: String,
    template_song: String,
) -> Result<String, String> {
    let fs = RealFs;
    let cmd = CreateSong::new(&mtr, &name, &template_song);
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    let receipt = s.apply(&fs, &cmd).map_err(|e| e.to_string())?;
    receipt
        .created_dir
        .ok_or_else(|| "song was not created".to_string())
}

/// Dry-run clearing a channel (move its audio to backup, drop a placeholder).
pub fn preview_clear_track(folder: String, tr: u8) -> Result<TrackMovePlanDto, String> {
    let fs = RealFs;
    let plan = ClearTrack::new(&folder, tr)
        .preview(&fs)
        .map_err(|e| e.to_string())?;
    Ok(TrackMovePlanDto {
        summary: plan.summary,
        replaces_recorded: plan.replaces_recorded,
    })
}

/// Clear a channel and push it onto the shared undo stack.
pub fn apply_clear_track(folder: String, tr: u8) -> Result<(), String> {
    let fs = RealFs;
    let cmd = ClearTrack::new(&folder, tr);
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    s.apply(&fs, &cmd).map_err(|e| e.to_string())?;
    Ok(())
}

/// Invert a channel's audio polarity in place and push it onto the undo stack.
pub fn apply_phase_invert(folder: String, tr: u8) -> Result<(), String> {
    let fs = RealFs;
    let cmd = PhaseInvertTrack::new(&folder, tr);
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    s.apply(&fs, &cmd).map_err(|e| e.to_string())?;
    // Polarity flip keeps byte sizes, so the content fingerprint is unchanged —
    // drop the decoded cache so the reload re-decodes the inverted audio.
    crate::api::engine::invalidate_decoded_cache_for(&folder);
    Ok(())
}

/// Validate a proposed song name without touching disk. Returns `None` if the
/// name is usable, or a short human reason if not (for live field validation).
pub fn validate_song_name(name: String) -> Option<String> {
    match validate_name(&name) {
        Ok(()) => None,
        Err(CoreError::InvalidName { reason, .. }) => Some(reason),
        Err(e) => Some(e.to_string()),
    }
}

/// Dry-run a rename of the song at `folder` to `new_name`.
pub fn preview_rename(folder: String, new_name: String) -> Result<RenamePlanDto, String> {
    if is_tapelet(&folder) {
        return Ok(tapelet_rename_plan(&folder, &new_name));
    }
    let fs = RealFs;
    let plan = RenameSong::new(&folder, &new_name)
        .preview(&fs)
        .map_err(|e| e.to_string())?;
    let noop = plan.folder_rename.is_none() && plan.moves.is_empty() && plan.renames.is_empty();
    Ok(RenamePlanDto {
        summary: plan.summary,
        folder_change: plan
            .folder_rename
            .map(|(from, to)| NameChange { from, to }),
        moves: plan
            .moves
            .into_iter()
            .map(|(from, to)| NameChange { from, to })
            .collect(),
        renames: plan
            .renames
            .into_iter()
            .map(|(from, to)| NameChange { from, to })
            .collect(),
        noop,
    })
}

/// Apply a rename and push it onto the undo stack. Returns the song's folder
/// path *after* the rename (unchanged if only tracks moved), so the UI can
/// re-select it after re-scanning.
pub fn apply_rename(folder: String, new_name: String) -> Result<String, String> {
    // Tapelet: the display name is `nameOverride` in the session JSON, so a
    // rename is a metadata write, not a folder move. It stays off the undo
    // stack (re-renaming is the way back); the folder path is unchanged.
    if is_tapelet(&folder) {
        tapelet_write_name_override(&RealFs, &folder, &new_name).map_err(|e| e.to_string())?;
        return Ok(folder);
    }
    let fs = RealFs;
    let cmd = RenameSong::new(&folder, &new_name);
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    let receipt = s.apply(&fs, &cmd).map_err(|e| e.to_string())?;
    let new_folder = receipt
        .folder_rename
        .as_ref()
        .map(|m| m.to.clone())
        .unwrap_or(folder);
    Ok(new_folder)
}

/// Undo the most recent rename. Returns the restored song's name, or `None` if
/// there was nothing to undo.
pub fn undo_rename() -> Result<Option<String>, String> {
    let fs = RealFs;
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    let r = s.undo_last(&fs).map_err(|e| e.to_string())?;
    Ok(r.map(|r| basename(&r.folder).to_string()))
}

/// Redo the most recently undone rename. Returns the re-applied song's name, or
/// `None` if there was nothing to redo.
pub fn redo_rename() -> Result<Option<String>, String> {
    let fs = RealFs;
    let mut s = stack().lock().map_err(|_| "rename history is poisoned".to_string())?;
    let r = s.redo_last(&fs).map_err(|e| e.to_string())?;
    Ok(r.map(|r| {
        let p = r
            .folder_rename
            .as_ref()
            .map(|m| m.to.clone())
            .unwrap_or(r.folder);
        basename(&p).to_string()
    }))
}

pub fn can_undo() -> bool {
    stack().lock().map(|s| s.can_undo()).unwrap_or(false)
}

pub fn can_redo() -> bool {
    stack().lock().map(|s| s.can_redo()).unwrap_or(false)
}
