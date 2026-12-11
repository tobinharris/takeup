//! Command + undo engine.
//!
//! Every mutation is a [`Command`] that executes immediately and returns a
//! [`Receipt`] describing exactly what changed, so [`revert`] can undo it
//! precisely. [`CommandStack`] keeps the history (and can be journaled to disk)
//! to give Cmd+Z and crash recovery.

use crate::error::{CoreError, Result};
use crate::fs::{basename, join, parent, FileSystem};
use crate::scan::scan_song;
use crate::model::{SongStatus, TrackKind};
use serde::{Deserialize, Serialize};

const BACKUP_DIR: &str = "_rename_backup";

/// Characters that are illegal in exFAT filenames (the card's filesystem),
/// plus the path separators. A song name is both a folder name and the
/// `<middle>` of each track file, so it must be a legal single path component.
const ILLEGAL_NAME_CHARS: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Validate a proposed song name (used for both the folder and the track
/// `<middle>`). Kept permissive — TASCAM names contain spaces — but rejects
/// anything that would break a path or the card's exFAT filesystem.
pub fn validate_name(name: &str) -> Result<()> {
    let invalid = |reason: &str| {
        Err(CoreError::InvalidName {
            name: name.to_string(),
            reason: reason.to_string(),
        })
    };
    if name.trim().is_empty() {
        return invalid("name is empty");
    }
    if name != name.trim() {
        return invalid("name has leading or trailing spaces");
    }
    if name == "." || name == ".." {
        return invalid("reserved name");
    }
    if name.ends_with('.') {
        return invalid("name cannot end with a dot");
    }
    if let Some(c) = name.chars().find(|c| ILLEGAL_NAME_CHARS.contains(c)) {
        return invalid(&format!("'{c}' is not allowed in a name"));
    }
    if name.chars().any(|c| (c as u32) < 0x20) {
        return invalid("name contains a control character");
    }
    if name.len() > 200 {
        return invalid("name is too long");
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RenameOp {
    pub from: String,
    pub to: String,
    pub from_locked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MoveOp {
    pub from: String,
    pub to: String,
    pub from_locked: bool,
}

/// A file copied into place (a track duplicate). Undo deletes `to`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CopyOp {
    pub from: String,
    pub to: String,
    /// Whether `to` was locked after copying (so undo unlocks before deleting).
    pub relock: bool,
}

/// Two track slots whose file *contents* were exchanged (a channel swap). The
/// filenames `a`/`b` stay put — only their bytes swap — so each `TRnn` slot now
/// plays the other's audio. The operation is its own inverse, so undo and redo
/// both just run it again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwapOp {
    pub a: String,
    pub b: String,
    /// Whether the slots were (re-)locked after the swap.
    pub relock: bool,
}

/// A track file whose audio polarity was inverted in place (every PCM sample
/// negated). Its own inverse, so undo and redo both re-run it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InvertOp {
    pub path: String,
    /// Whether the file was (re-)locked after the rewrite.
    pub relock: bool,
}

/// An exact, reversible record of what a command did to one song folder.
///
/// File-level `moves`/`renames` are recorded against the folder path *as it was
/// when the command ran* (`folder`). If the folder itself was also renamed,
/// `folder_rename` captures that, and undo restores the folder first so those
/// recorded paths line up again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Receipt {
    pub folder: String,
    /// Placeholder files moved aside (into the backup dir).
    pub moves: Vec<MoveOp>,
    /// Real track files renamed into place.
    pub renames: Vec<RenameOp>,
    /// Files copied into place (track duplicates); undo deletes them.
    #[serde(default)]
    pub copies: Vec<CopyOp>,
    /// Channel swaps (content exchanges); undo/redo re-run each one.
    #[serde(default)]
    pub swaps: Vec<SwapOp>,
    /// Phase (polarity) inversions; undo/redo re-run each one.
    #[serde(default)]
    pub inverts: Vec<InvertOp>,
    /// Whether renamed files were (re-)locked after the rename.
    pub relocked: bool,
    /// The song folder itself was renamed (old path → new path).
    #[serde(default)]
    pub folder_rename: Option<MoveOp>,
    /// A song folder created from scratch (e.g. "References"). Its files are
    /// recorded as `copies`; undo deletes those, then removes this now-empty
    /// directory, and redo re-creates it first.
    #[serde(default)]
    pub created_dir: Option<String>,
}

impl Receipt {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
            && self.renames.is_empty()
            && self.copies.is_empty()
            && self.swaps.is_empty()
            && self.inverts.is_empty()
            && self.folder_rename.is_none()
            && self.created_dir.is_none()
    }
}

/// A human-previewable description of what a command *would* do.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub folder: String,
    pub summary: String,
    pub moves: Vec<(String, String)>,
    pub renames: Vec<(String, String)>,
    /// Old → new folder basename, when the folder itself would be renamed.
    #[serde(default)]
    pub folder_rename: Option<(String, String)>,
    /// True when the command would overwrite a channel that holds real audio
    /// (drives the UI's "replace?" warning). False for renames and empty slots.
    #[serde(default)]
    pub replaces_recorded: bool,
}

pub trait Command {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan>;
    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt>;
}

/// Rename a song to `new_name`: the song folder *and* every track file's
/// `<middle>` are made to equal `new_name`, handling the dual-placeholder case
/// and the macOS lock flag.
///
/// Two cases fall out of the same logic:
/// - `new_name` == the current folder name → a pure "fix": only the track
///   files change (what the CLI's `fix` does).
/// - `new_name` != the current folder name → a full rename: the folder is
///   renamed too, and the tracks follow.
pub struct RenameSong {
    pub folder: String,
    pub new_name: String,
    pub relock: bool,
}

impl RenameSong {
    pub fn new(folder: impl Into<String>, new_name: impl Into<String>) -> Self {
        RenameSong {
            folder: folder.into(),
            new_name: new_name.into(),
            relock: true,
        }
    }

    /// Compute `(moves, renames, folder_rename)` from the current on-disk state.
    ///
    /// All file paths are expressed under the *current* folder path; the
    /// optional folder rename is applied last (and undone first).
    fn plan_ops(
        &self,
        fs: &dyn FileSystem,
    ) -> Result<(Vec<MoveOp>, Vec<RenameOp>, Option<MoveOp>)> {
        // Device-aware: naming rules and whether track files follow the song
        // name come from the detected profile (mount = the folder's grandparent,
        // `<mount>/<songs_root>/<song>`), falling back to Tascam.
        let mount = parent(parent(&self.folder));
        let profile =
            crate::device::detect_profile(fs, mount).unwrap_or(&crate::device::TASCAM);
        let caps = profile.caps();
        let target = profile.normalize_name(&self.new_name)?;
        if let Some(max) = caps.name_max {
            if target.chars().count() > max {
                return Err(CoreError::InvalidName {
                    name: target.clone(),
                    reason: format!("longer than {max} characters — the device would hide it"),
                });
            }
        }
        let cur_name = basename(&self.folder).to_string();

        // Devices whose track files carry fixed names (OP-1 Field `track_N.wav`)
        // rename the folder only — no track-file renames, no lock flags.
        if !caps.track_rename {
            let folder_rename = if target != cur_name {
                let new_folder = join(parent(&self.folder), &target);
                if fs.exists(&new_folder) {
                    return Err(CoreError::TargetExists(new_folder));
                }
                Some(MoveOp {
                    from: self.folder.clone(),
                    to: new_folder,
                    from_locked: false,
                })
            } else {
                None
            };
            return Ok((Vec::new(), Vec::new(), folder_rename));
        }

        // ---- Tascam: rename the folder and each track's `<middle>` in lock-step.
        let song = scan_song(fs, &self.folder)?;
        let target = &target;
        let backup = join(&self.folder, BACKUP_DIR);

        let mut moves = Vec::new();
        let mut renames = Vec::new();

        // The middle the real audio currently uses, if there is any audio.
        let real_from = match &song.status {
            SongStatus::Ambiguous { middles } => {
                return Err(CoreError::Ambiguous {
                    folder: self.folder.clone(),
                    middles: middles.clone(),
                })
            }
            SongStatus::Empty => None,
            // Tracks already match the folder name; the source middle is that name.
            SongStatus::Ok => Some(cur_name.clone()),
            SongStatus::NeedsRename { from } | SongStatus::Dual { from } => Some(from.clone()),
        };

        let is_dual = matches!(song.status, SongStatus::Dual { .. });

        // Dual: a full set of placeholders already carries the folder name →
        // move them aside so the real audio can take that name cleanly.
        if is_dual {
            for t in song.tracks.iter().filter(|t| t.middle == cur_name) {
                moves.push(MoveOp {
                    to: join(&backup, &t.file_name),
                    from: join(&self.folder, &t.file_name),
                    from_locked: t.locked,
                });
            }
        }

        // Real audio → rename its middle to the target (skip when already equal).
        if let Some(from) = &real_from {
            if from != target {
                for t in song.tracks.iter().filter(|t| t.middle == *from) {
                    let dst_name = format!("01_{}_TR{:02}.wav", target, t.tr);
                    let dst = join(&self.folder, &dst_name);
                    if !is_dual && fs.exists(&dst) {
                        return Err(CoreError::TargetExists(dst));
                    }
                    renames.push(RenameOp {
                        from: join(&self.folder, &t.file_name),
                        to: dst,
                        from_locked: t.locked,
                    });
                }
            }
        }

        // Rename the folder itself when the target differs from its current name.
        let folder_rename = if *target != cur_name {
            let new_folder = join(parent(&self.folder), target);
            if fs.exists(&new_folder) {
                return Err(CoreError::TargetExists(new_folder));
            }
            Some(MoveOp {
                from: self.folder.clone(),
                to: new_folder,
                from_locked: fs.is_locked(&self.folder).unwrap_or(false),
            })
        } else {
            None
        };

        Ok((moves, renames, folder_rename))
    }
}

impl Command for RenameSong {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        let (moves, renames, folder_rename) = self.plan_ops(fs)?;

        let mut parts: Vec<String> = Vec::new();
        if let Some(fr) = &folder_rename {
            parts.push(format!(
                "rename folder {} → {}",
                basename(&fr.from),
                basename(&fr.to)
            ));
        }
        if !moves.is_empty() {
            parts.push(format!("move {} placeholder(s) aside", moves.len()));
        }
        if !renames.is_empty() {
            parts.push(format!("rename {} track(s)", renames.len()));
        }
        let summary = if parts.is_empty() {
            "already correct — nothing to do".to_string()
        } else {
            parts.join(", ")
        };

        Ok(Plan {
            folder: self.folder.clone(),
            summary,
            moves: moves
                .iter()
                .map(|m| (basename(&m.from).to_string(), format!("{}/", BACKUP_DIR)))
                .collect(),
            renames: renames
                .iter()
                .map(|r| (basename(&r.from).to_string(), basename(&r.to).to_string()))
                .collect(),
            folder_rename: folder_rename
                .as_ref()
                .map(|fr| (basename(&fr.from).to_string(), basename(&fr.to).to_string())),
            replaces_recorded: false,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        let (moves, renames, folder_rename) = self.plan_ops(fs)?;
        let mut receipt = Receipt {
            folder: self.folder.clone(),
            relocked: self.relock,
            ..Default::default()
        };

        // 1) Move placeholders into the backup dir.
        if !moves.is_empty() {
            fs.make_dir_all(&join(&self.folder, BACKUP_DIR))?;
        }
        for m in &moves {
            if m.from_locked {
                fs.set_locked(&m.from, false)?;
            }
            fs.rename(&m.from, &m.to)?;
            receipt.moves.push(m.clone());
        }

        // 2) Rename the real tracks into place; re-lock if requested.
        for r in &renames {
            if r.from_locked {
                fs.set_locked(&r.from, false)?;
            }
            fs.rename(&r.from, &r.to)?;
            if self.relock {
                fs.set_locked(&r.to, true)?;
            }
            receipt.renames.push(r.clone());
        }

        // 3) Rename the folder itself, last, so the file ops above ran against
        //    stable paths. Carries the whole directory (backup dir included).
        if let Some(fr) = &folder_rename {
            if fr.from_locked {
                fs.set_locked(&fr.from, false)?;
            }
            fs.rename(&fr.from, &fr.to)?;
            if fr.from_locked {
                fs.set_locked(&fr.to, true)?;
            }
            receipt.folder_rename = Some(fr.clone());
        }

        Ok(receipt)
    }
}

/// Move or duplicate one track to another channel slot within a song, by
/// renaming (or, with `duplicate`, copying) its file's `TRnn`. A file already
/// in the target slot is moved aside into the backup dir first, so a replace is
/// fully reversible. `duplicate` leaves the source file in place.
pub struct MoveTrack {
    pub folder: String,
    pub from_tr: u8,
    pub to_tr: u8,
    pub duplicate: bool,
    pub relock: bool,
}

impl MoveTrack {
    pub fn new(folder: impl Into<String>, from_tr: u8, to_tr: u8, duplicate: bool) -> Self {
        MoveTrack {
            folder: folder.into(),
            from_tr,
            to_tr,
            duplicate,
            relock: true,
        }
    }

    /// `(aside-move of an occupied target, move op, copy op, replaces_recorded)`.
    /// Exactly one of `move`/`copy` is `Some` (move vs duplicate).
    #[allow(clippy::type_complexity)]
    fn plan_ops(
        &self,
        fs: &dyn FileSystem,
    ) -> Result<(Option<MoveOp>, Option<RenameOp>, Option<CopyOp>, bool)> {
        if self.from_tr == self.to_tr {
            return Err(CoreError::Other(
                "source and target channel are the same".into(),
            ));
        }
        let song = scan_song(fs, &self.folder)?;
        let src = song
            .tracks
            .iter()
            .find(|t| t.tr == self.from_tr)
            .ok_or_else(|| CoreError::Other(format!("no track on channel {}", self.from_tr)))?;
        let dst_name = format!("01_{}_TR{:02}.wav", src.middle, self.to_tr);
        let dst = join(&self.folder, &dst_name);
        let src_path = join(&self.folder, &src.file_name);

        // A file already in the target slot (any middle) is moved aside; note
        // whether it held real audio so the UI can warn before replacing it.
        let (aside, replaces_recorded) = match song.tracks.iter().find(|t| t.tr == self.to_tr) {
            Some(t) => (
                Some(MoveOp {
                    from: join(&self.folder, &t.file_name),
                    to: join(&join(&self.folder, BACKUP_DIR), &t.file_name),
                    from_locked: t.locked,
                }),
                t.kind() == TrackKind::Recorded,
            ),
            None => (None, false),
        };

        if self.duplicate {
            Ok((
                aside,
                None,
                Some(CopyOp { from: src_path, to: dst, relock: self.relock }),
                replaces_recorded,
            ))
        } else {
            Ok((
                aside,
                Some(RenameOp { from: src_path, to: dst, from_locked: src.locked }),
                None,
                replaces_recorded,
            ))
        }
    }
}

impl Command for MoveTrack {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        let (aside, rename, copy, replaces_recorded) = self.plan_ops(fs)?;
        let verb = if self.duplicate { "duplicate" } else { "move" };
        let mut summary = format!("{} TR{:02} → TR{:02}", verb, self.from_tr, self.to_tr);
        if replaces_recorded {
            summary.push_str(" (replaces recorded audio)");
        } else if aside.is_some() {
            summary.push_str(" (replaces empty slot)");
        }
        let moves = aside
            .iter()
            .map(|m| (basename(&m.from).to_string(), format!("{}/", BACKUP_DIR)))
            .collect();
        let renames = rename
            .iter()
            .map(|r| (basename(&r.from).to_string(), basename(&r.to).to_string()))
            .chain(
                copy.iter()
                    .map(|c| (basename(&c.from).to_string(), basename(&c.to).to_string())),
            )
            .collect();
        Ok(Plan {
            folder: self.folder.clone(),
            summary,
            moves,
            renames,
            folder_rename: None,
            replaces_recorded,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        let (aside, rename, copy, _) = self.plan_ops(fs)?;
        let mut receipt = Receipt {
            folder: self.folder.clone(),
            relocked: self.relock,
            ..Default::default()
        };

        // Clear the target slot (move any existing file into the backup dir).
        if let Some(m) = &aside {
            fs.make_dir_all(&join(&self.folder, BACKUP_DIR))?;
            if m.from_locked {
                fs.set_locked(&m.from, false)?;
            }
            fs.rename(&m.from, &m.to)?;
            receipt.moves.push(m.clone());
        }

        // Move: rename the source file into the target slot.
        if let Some(r) = &rename {
            if r.from_locked {
                fs.set_locked(&r.from, false)?;
            }
            fs.rename(&r.from, &r.to)?;
            if self.relock {
                fs.set_locked(&r.to, true)?;
            }
            receipt.renames.push(r.clone());
        }

        // Duplicate: copy the source file into the target slot (source stays).
        if let Some(c) = &copy {
            fs.copy(&c.from, &c.to)?;
            if c.relock {
                fs.set_locked(&c.to, true)?;
            }
            receipt.copies.push(c.clone());
        }

        Ok(receipt)
    }
}

/// Exchange the byte contents of two track files via a temp name, leaving both
/// filenames in place. Self-inverse: running it again restores the original.
fn swap_files(fs: &dyn FileSystem, op: &SwapOp) -> Result<()> {
    // Unlock both so they can be renamed (idempotent if already unlocked).
    fs.set_locked(&op.a, false)?;
    fs.set_locked(&op.b, false)?;
    let tmp = join(parent(&op.a), ".__tascam_swap__.tmp");
    fs.rename(&op.a, &tmp)?; // a → tmp
    fs.rename(&op.b, &op.a)?; // b's bytes now live at path a
    fs.rename(&tmp, &op.b)?; // a's bytes now live at path b
    if op.relock {
        fs.set_locked(&op.a, true)?;
        fs.set_locked(&op.b, true)?;
    }
    Ok(())
}

/// Swap two channels: exchange the audio on `from_tr` and `to_tr` by swapping
/// their files' contents (filenames stay, so each `TRnn` slot keeps its channel
/// but gets the other's audio). Both slots must hold a file. Self-inverse.
pub struct SwapTrack {
    pub folder: String,
    pub from_tr: u8,
    pub to_tr: u8,
    pub relock: bool,
}

impl SwapTrack {
    pub fn new(folder: impl Into<String>, from_tr: u8, to_tr: u8) -> Self {
        SwapTrack {
            folder: folder.into(),
            from_tr,
            to_tr,
            relock: true,
        }
    }

    fn plan_op(&self, fs: &dyn FileSystem) -> Result<SwapOp> {
        if self.from_tr == self.to_tr {
            return Err(CoreError::Other(
                "source and target channel are the same".into(),
            ));
        }
        let song = scan_song(fs, &self.folder)?;
        let find = |tr: u8| {
            song.tracks
                .iter()
                .find(|t| t.tr == tr)
                .ok_or_else(|| CoreError::Other(format!("no track on channel {tr}")))
        };
        let a = find(self.from_tr)?;
        let b = find(self.to_tr)?;
        Ok(SwapOp {
            a: join(&self.folder, &a.file_name),
            b: join(&self.folder, &b.file_name),
            relock: self.relock,
        })
    }
}

impl Command for SwapTrack {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        let op = self.plan_op(fs)?;
        Ok(Plan {
            folder: self.folder.clone(),
            summary: format!("swap TR{:02} ↔ TR{:02}", self.from_tr, self.to_tr),
            moves: Vec::new(),
            renames: vec![(
                basename(&op.a).to_string(),
                basename(&op.b).to_string(),
            )],
            folder_rename: None,
            replaces_recorded: false,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        let op = self.plan_op(fs)?;
        swap_files(fs, &op)?;
        Ok(Receipt {
            folder: self.folder.clone(),
            relocked: self.relock,
            swaps: vec![op],
            ..Default::default()
        })
    }
}

/// Reorder channels by applying an ordered chain of content-swaps as a *single*
/// undoable action. A drag-to-reorder across N slots is a rotation, expressed as
/// N adjacent swaps; recording them all in one [`Receipt`] means one Cmd+Z puts
/// the whole move back (undo replays the swaps in reverse, redo forward).
///
/// `pairs` are `(from_tr, to_tr)` channel numbers, applied in the given order.
/// Because [`swap_files`] exchanges *contents* and leaves each `TRnn` filename in
/// place, every channel's file path is stable across the chain, so all paths are
/// resolved once from a single scan up front.
pub struct SwapChain {
    pub folder: String,
    pub pairs: Vec<(u8, u8)>,
    pub relock: bool,
}

impl SwapChain {
    pub fn new(folder: impl Into<String>, pairs: Vec<(u8, u8)>) -> Self {
        SwapChain {
            folder: folder.into(),
            pairs,
            relock: true,
        }
    }

    fn plan_ops(&self, fs: &dyn FileSystem) -> Result<Vec<SwapOp>> {
        if self.pairs.is_empty() {
            return Err(CoreError::Other("nothing to reorder".into()));
        }
        let song = scan_song(fs, &self.folder)?;
        let path_for = |tr: u8| -> Result<String> {
            song.tracks
                .iter()
                .find(|t| t.tr == tr)
                .map(|t| join(&self.folder, &t.file_name))
                .ok_or_else(|| CoreError::Other(format!("no track on channel {tr}")))
        };
        let mut ops = Vec::with_capacity(self.pairs.len());
        for &(a, b) in &self.pairs {
            if a == b {
                return Err(CoreError::Other(
                    "reorder would swap a channel with itself".into(),
                ));
            }
            ops.push(SwapOp {
                a: path_for(a)?,
                b: path_for(b)?,
                relock: self.relock,
            });
        }
        Ok(ops)
    }
}

impl Command for SwapChain {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        let ops = self.plan_ops(fs)?;
        Ok(Plan {
            folder: self.folder.clone(),
            summary: format!("reorder: {} swap(s)", ops.len()),
            moves: Vec::new(),
            renames: ops
                .iter()
                .map(|o| (basename(&o.a).to_string(), basename(&o.b).to_string()))
                .collect(),
            folder_rename: None,
            replaces_recorded: false,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        let ops = self.plan_ops(fs)?;
        for op in &ops {
            swap_files(fs, op)?;
        }
        Ok(Receipt {
            folder: self.folder.clone(),
            relocked: self.relock,
            swaps: ops,
            ..Default::default()
        })
    }
}

/// Clear a channel: move its recorded audio into the backup dir and drop an
/// empty placeholder into the slot, so the device shows the channel empty. The
/// placeholder is copied from one of the song's *own* placeholder tracks, which
/// carry song-specific header bytes, so it's byte-correct for this song.
/// Reversible by the standard copy-then-move revert (no new undo logic).
pub struct ClearTrack {
    pub folder: String,
    pub tr: u8,
    pub relock: bool,
}

impl ClearTrack {
    pub fn new(folder: impl Into<String>, tr: u8) -> Self {
        ClearTrack {
            folder: folder.into(),
            tr,
            relock: true,
        }
    }

    /// `(recorded file moved aside, placeholder copied into the slot)`.
    fn plan_ops(&self, fs: &dyn FileSystem) -> Result<(MoveOp, CopyOp)> {
        let song = scan_song(fs, &self.folder)?;
        let rec = song
            .tracks
            .iter()
            .find(|t| t.tr == self.tr && t.kind() == TrackKind::Recorded)
            .ok_or_else(|| {
                CoreError::Other(format!("channel {} has no recorded audio to clear", self.tr))
            })?;
        let placeholder = song
            .tracks
            .iter()
            .find(|t| t.kind() == TrackKind::Empty)
            .ok_or_else(|| {
                CoreError::Other("no empty placeholder in this song to clear into".into())
            })?;
        let rec_path = join(&self.folder, &rec.file_name);
        Ok((
            MoveOp {
                from: rec_path.clone(),
                to: join(&join(&self.folder, BACKUP_DIR), &rec.file_name),
                from_locked: rec.locked,
            },
            CopyOp {
                from: join(&self.folder, &placeholder.file_name),
                to: rec_path,
                relock: self.relock,
            },
        ))
    }
}

impl Command for ClearTrack {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        let (move_op, _) = self.plan_ops(fs)?;
        Ok(Plan {
            folder: self.folder.clone(),
            summary: format!("clear TR{:02} (move its audio to {BACKUP_DIR}/)", self.tr),
            moves: vec![(basename(&move_op.from).to_string(), format!("{BACKUP_DIR}/"))],
            renames: Vec::new(),
            folder_rename: None,
            replaces_recorded: false,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        let (move_op, copy_op) = self.plan_ops(fs)?;
        fs.make_dir_all(&join(&self.folder, BACKUP_DIR))?;
        if move_op.from_locked {
            fs.set_locked(&move_op.from, false)?;
        }
        fs.rename(&move_op.from, &move_op.to)?;
        fs.copy(&copy_op.from, &copy_op.to)?;
        if copy_op.relock {
            fs.set_locked(&copy_op.to, true)?;
        }
        Ok(Receipt {
            folder: self.folder.clone(),
            relocked: self.relock,
            moves: vec![move_op],
            copies: vec![copy_op],
            ..Default::default()
        })
    }
}

/// Invert the polarity of a PCM WAV: negate every sample in the `data` chunk.
/// Supports 16- and 24-bit little-endian PCM (what the Model series records).
/// Its own inverse, bar the single-LSB clamp at a full-scale negative sample.
fn invert_wav_pcm(bytes: &[u8]) -> Result<Vec<u8>> {
    let err = |m: &str| CoreError::Other(format!("phase invert: {m}"));
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(err("not a RIFF/WAVE file"));
    }
    let mut out = bytes.to_vec();
    let mut bits: Option<u16> = None;
    let mut i = 12usize;
    while i + 8 <= out.len() {
        let id = [out[i], out[i + 1], out[i + 2], out[i + 3]];
        let size =
            u32::from_le_bytes([out[i + 4], out[i + 5], out[i + 6], out[i + 7]]) as usize;
        let body = i + 8;
        if &id == b"fmt " && body + 16 <= out.len() {
            bits = Some(u16::from_le_bytes([out[body + 14], out[body + 15]]));
        } else if &id == b"data" {
            let end = (body + size).min(out.len());
            match bits.ok_or_else(|| err("fmt chunk not found before data"))? {
                16 => {
                    let mut j = body;
                    while j + 2 <= end {
                        let s = i16::from_le_bytes([out[j], out[j + 1]]).saturating_neg();
                        out[j..j + 2].copy_from_slice(&s.to_le_bytes());
                        j += 2;
                    }
                }
                24 => {
                    let mut j = body;
                    while j + 3 <= end {
                        let mut v = (out[j] as i32)
                            | ((out[j + 1] as i32) << 8)
                            | ((out[j + 2] as i32) << 16);
                        if v & 0x80_0000 != 0 {
                            v |= !0xFF_FFFF;
                        }
                        let n = (-v).clamp(-0x80_0000, 0x7F_FFFF);
                        out[j] = (n & 0xFF) as u8;
                        out[j + 1] = ((n >> 8) & 0xFF) as u8;
                        out[j + 2] = ((n >> 16) & 0xFF) as u8;
                        j += 3;
                    }
                }
                other => return Err(err(&format!("unsupported bit depth {other}"))),
            }
            return Ok(out);
        }
        // RIFF chunks are word-aligned (odd sizes get a pad byte).
        i = body + size + (size & 1);
    }
    Err(err("no data chunk"))
}

/// Invert one file's polarity in place (unlock, rewrite negated samples, relock).
fn invert_file(fs: &dyn FileSystem, op: &InvertOp) -> Result<()> {
    let flipped = invert_wav_pcm(&fs.read_bytes(&op.path)?)?;
    fs.set_locked(&op.path, false)?;
    fs.write_bytes(&op.path, &flipped)?;
    if op.relock {
        fs.set_locked(&op.path, true)?;
    }
    Ok(())
}

/// Invert a channel's audio polarity in place (handy for mid/side). Self-inverse.
pub struct PhaseInvertTrack {
    pub folder: String,
    pub tr: u8,
    pub relock: bool,
}

impl PhaseInvertTrack {
    pub fn new(folder: impl Into<String>, tr: u8) -> Self {
        PhaseInvertTrack {
            folder: folder.into(),
            tr,
            relock: true,
        }
    }

    fn target(&self, fs: &dyn FileSystem) -> Result<InvertOp> {
        let song = scan_song(fs, &self.folder)?;
        let rec = song
            .tracks
            .iter()
            .find(|t| t.tr == self.tr && t.kind() == TrackKind::Recorded)
            .ok_or_else(|| {
                CoreError::Other(format!("channel {} has no recorded audio to invert", self.tr))
            })?;
        Ok(InvertOp {
            path: join(&self.folder, &rec.file_name),
            relock: self.relock,
        })
    }
}

impl Command for PhaseInvertTrack {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        let op = self.target(fs)?;
        Ok(Plan {
            folder: self.folder.clone(),
            summary: format!("phase-invert TR{:02}", self.tr),
            moves: Vec::new(),
            renames: vec![(
                basename(&op.path).to_string(),
                basename(&op.path).to_string(),
            )],
            folder_rename: None,
            replaces_recorded: false,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        let op = self.target(fs)?;
        invert_file(fs, &op)?;
        Ok(Receipt {
            folder: self.folder.clone(),
            relocked: self.relock,
            inverts: vec![op],
            ..Default::default()
        })
    }
}

/// The `fmt ` fields we care about when splicing audio into a template.
struct WavFmt {
    channels: u16,
    /// Parsed for completeness; the caller resamples to match before import.
    #[allow(dead_code)]
    rate: u32,
    bits: u16,
}

/// Walk a RIFF/WAVE file's top-level chunks. Returns the `fmt ` fields and the
/// `data` chunk's payload byte range `[start, end)`. Used to splice new audio
/// into a device-written template while keeping every other chunk verbatim.
fn parse_wav(bytes: &[u8]) -> Result<(WavFmt, std::ops::Range<usize>)> {
    let err = |m: &str| CoreError::Other(format!("WAV: {m}"));
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(err("not a RIFF/WAVE file"));
    }
    let mut fmt: Option<WavFmt> = None;
    let mut data: Option<std::ops::Range<usize>> = None;
    let mut i = 12usize;
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let size =
            u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]) as usize;
        let body = i + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            fmt = Some(WavFmt {
                channels: u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]),
                rate: u32::from_le_bytes([
                    bytes[body + 4],
                    bytes[body + 5],
                    bytes[body + 6],
                    bytes[body + 7],
                ]),
                bits: u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]),
            });
        } else if id == b"data" {
            let end = (body + size).min(bytes.len());
            data = Some(body..end);
        }
        i = body + size + (size & 1);
    }
    let fmt = fmt.ok_or_else(|| err("no fmt chunk"))?;
    let data = data.ok_or_else(|| err("no data chunk"))?;
    Ok((fmt, data))
}

/// Build a device-valid track WAV by splicing `pcm` into `template` — a file the
/// device itself wrote (empty placeholder or a sibling track). Every chunk before
/// `data` (bext/cue/LIST/fmt, carrying the device's own Originator + timestamps)
/// is kept byte-for-byte; the `data` payload is replaced and the RIFF + data size
/// fields are patched.
///
/// `expect_bits`/`expect_channels` are the format the caller encoded `pcm` in, and
/// must match the template's `fmt` chunk — Tascam Model `(24, 1)` (24-bit mono),
/// OP-1 Field `(32, 2)` (32-bit stereo). We check rather than assume, so a
/// template whose layout we didn't expect is rejected instead of corrupted.
///
/// Both devices write `data` as the LAST chunk (confirmed from real cards), so
/// this is a plain truncate-and-append; we require that here too.
fn splice_track_audio(
    template: &[u8],
    pcm: &[u8],
    expect_bits: u16,
    expect_channels: u16,
) -> Result<Vec<u8>> {
    let err = |m: &str| CoreError::Other(format!("import: {m}"));
    let (fmt, data) = parse_wav(template)?;
    if fmt.bits != expect_bits {
        return Err(err(&format!(
            "template is {}-bit; expected {expect_bits}-bit for this device",
            fmt.bits
        )));
    }
    if fmt.channels != expect_channels {
        return Err(err(&format!(
            "template has {} channels; expected {expect_channels} for this device",
            fmt.channels
        )));
    }
    let frame = (expect_bits as usize / 8) * expect_channels as usize;
    if frame == 0 || pcm.len() % frame != 0 {
        return Err(err(&format!(
            "PCM length must be a multiple of {frame} bytes ({expect_bits}-bit × {expect_channels}ch)"
        )));
    }
    // `data` must be the final chunk (allowing a trailing word-pad byte).
    if data.end + 1 < template.len() {
        return Err(err("template's data chunk is not last (unexpected layout)"));
    }
    let mut out = Vec::with_capacity(data.start + pcm.len());
    out.extend_from_slice(&template[..data.start]);
    out.extend_from_slice(pcm);
    // data size field = the 4 bytes immediately before the payload.
    let dsize = (pcm.len() as u32).to_le_bytes();
    out[data.start - 4..data.start].copy_from_slice(&dsize);
    // RIFF size field (offset 4) = total file length - 8.
    let riff = ((out.len() - 8) as u32).to_le_bytes();
    out[4..8].copy_from_slice(&riff);
    Ok(out)
}

/// Resolve a channel slot: its file path, whether it's locked, and whether it
/// holds real audio (vs an empty placeholder).
/// The on-disk sample format of a device's track files, as `(bits, channels)`:
/// Model-series mono tracks are 24-bit/1ch; OP-1 Field tracks 32-bit/2ch
/// (interleaved stereo). Derived from the detected profile's [`TrackLayout`] so
/// the splice's validation matches the format the app's importer encodes. An
/// unrecognised folder falls back to the Model format.
fn import_pcm_format(fs: &dyn FileSystem, folder: &str) -> (u16, u16) {
    use crate::device::TrackLayout;
    match crate::device::detect_profile_for_song(fs, folder).map(|p| p.layout()) {
        Some(TrackLayout::StereoPairs { .. }) => (32, 2),
        _ => (24, 1),
    }
}

fn import_slot(fs: &dyn FileSystem, folder: &str, tr: u8) -> Result<(String, bool, bool)> {
    // Scan under the folder's own device profile — not the Tascam default — so
    // non-Model track names (OP-1 Field `track_N.wav`) are recognised. Without
    // this the scan finds no tracks and the slot lookup fails with "no track
    // slot" for every non-Tascam device.
    let profile =
        crate::device::detect_profile_for_song(fs, folder).unwrap_or(&crate::device::TASCAM);
    let song = crate::scan::scan_song_with(fs, folder, profile)?;
    let t = song
        .tracks
        .iter()
        .find(|t| t.tr == tr)
        .ok_or_else(|| CoreError::Other(format!("no track slot TR{tr:02}")))?;
    Ok((
        join(folder, &t.file_name),
        t.locked,
        t.kind() == TrackKind::Recorded,
    ))
}

/// Pick a backup path that does not yet exist. The first choice is `dir/name`;
/// if that is taken — because this slot was imported-to before, so its earlier
/// original is already parked there — fall back to `dir/name.1`, `dir/name.2`,
/// … and return the first free one. This upholds the "nothing is ever
/// unrecoverable" guard (a repeat import never clobbers an earlier backup) while
/// letting a slot be re-imported, which a fixed backup name blocks outright.
fn free_backup_path(fs: &dyn FileSystem, dir: &str, name: &str) -> String {
    let base = join(dir, name);
    if !fs.exists(&base) {
        return base;
    }
    let mut n = 1u32;
    loop {
        let candidate = format!("{base}.{n}");
        if !fs.exists(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Splice `pcm` (24-bit LE mono) into one slot via a device-template splice,
/// doing the on-disk work and returning the (move, copy) ops that record it for
/// undo/redo: the slot's existing file (empty placeholder or recorded audio) is
/// moved aside into the backup dir, the spliced file is staged there too, then
/// copied into the slot. This reuses the same move+copy undo/redo machinery as
/// [`ClearTrack`], so one undo restores the slot exactly.
fn import_one(
    fs: &dyn FileSystem,
    folder: &str,
    tr: u8,
    pcm: &[u8],
    relock: bool,
) -> Result<(MoveOp, CopyOp)> {
    let (slot, slot_locked, _) = import_slot(fs, folder, tr)?;
    let name = basename(&slot).to_string();
    let backup = join(folder, BACKUP_DIR);
    // Never clobber an earlier backup: a slot imported-to before already has its
    // original parked under `name`, so move the current file aside under a free
    // `name.N`. Staging rides the same unique base so a repeat import's `.import`
    // file can't overwrite a prior one (which would corrupt that one's redo).
    let orig_backup = free_backup_path(fs, &backup, &name);
    let staged = format!("{orig_backup}.import");

    // Splice using the slot's current file as the template, before moving it.
    // The expected PCM format is the device's track format (what the app encoded
    // `pcm` as): Model mono tracks are 24-bit/1ch, OP-1 Field stereo tracks
    // 32-bit/2ch. Derived from the detected profile's layout so it stays the one
    // source of truth shared with the app's encoder.
    let (bits, channels) = import_pcm_format(fs, folder);
    let template = fs.read_bytes(&slot)?;
    let spliced = splice_track_audio(&template, pcm, bits, channels)?;

    fs.make_dir_all(&backup)?;
    fs.write_bytes(&staged, &spliced)?;

    // Move the original slot file aside (frees the slot path).
    if slot_locked {
        fs.set_locked(&slot, false)?;
    }
    fs.rename(&slot, &orig_backup)?;

    // Copy the staged import into the slot.
    fs.copy(&staged, &slot)?;
    if relock {
        fs.set_locked(&slot, true)?;
    }

    Ok((
        MoveOp {
            from: slot.clone(),
            to: orig_backup,
            from_locked: slot_locked,
        },
        CopyOp {
            from: staged,
            to: slot,
            relock,
        },
    ))
}

/// Print imported audio into a single channel slot (see [`import_one`]).
///
/// `pcm` is 24-bit little-endian **mono** samples at the song's sample rate; the
/// caller (the engine side) is responsible for decode + resample + mono-fold.
pub struct ImportTrack {
    pub folder: String,
    pub tr: u8,
    pub pcm: Vec<u8>,
    pub relock: bool,
}

impl ImportTrack {
    pub fn new(folder: impl Into<String>, tr: u8, pcm: Vec<u8>) -> Self {
        ImportTrack {
            folder: folder.into(),
            tr,
            pcm,
            relock: true,
        }
    }
}

impl Command for ImportTrack {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        let (slot, _, recorded) = import_slot(fs, &self.folder, self.tr)?;
        Ok(Plan {
            folder: self.folder.clone(),
            summary: format!("import audio → TR{:02}", self.tr),
            moves: vec![(basename(&slot).to_string(), format!("{BACKUP_DIR}/"))],
            renames: Vec::new(),
            folder_rename: None,
            replaces_recorded: recorded,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        let (m, c) = import_one(fs, &self.folder, self.tr, &self.pcm, self.relock)?;
        Ok(Receipt {
            folder: self.folder.clone(),
            relocked: self.relock,
            moves: vec![m],
            copies: vec![c],
            ..Default::default()
        })
    }
}

/// Print imported audio into one or more slots as a single undoable action — a
/// stereo file dropped on a stereo strip becomes TRnn + TRnn+1 in one receipt,
/// so one undo restores both. Each item is `(tr, device-format pcm)`. The
/// original of each slot is moved into the in-folder backup dir and the spliced
/// file renamed in; `relock` re-applies the `uchg` flag after (Model-series).
pub struct ImportTracks {
    pub folder: String,
    pub items: Vec<(u8, Vec<u8>)>,
    pub relock: bool,
}

impl ImportTracks {
    pub fn new(folder: impl Into<String>, items: Vec<(u8, Vec<u8>)>) -> Self {
        ImportTracks {
            folder: folder.into(),
            items,
            relock: true,
        }
    }

    /// Re-apply the slot's lock after writing. Defaults to `true` (Model-series
    /// `uchg`); devices with no per-file lock pass `false`.
    pub fn with_relock(mut self, relock: bool) -> Self {
        self.relock = relock;
        self
    }

    /// Reject the same channel targeted twice in one import (would collide).
    fn check_no_dupes(&self) -> Result<()> {
        for i in 0..self.items.len() {
            for j in (i + 1)..self.items.len() {
                if self.items[i].0 == self.items[j].0 {
                    return Err(CoreError::Other(format!(
                        "channel TR{:02} targeted twice in one import",
                        self.items[i].0
                    )));
                }
            }
        }
        Ok(())
    }
}

impl Command for ImportTracks {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        if self.items.is_empty() {
            return Err(CoreError::Other("nothing to import".into()));
        }
        let mut moves = Vec::with_capacity(self.items.len());
        let mut replaces = false;
        for (tr, _) in &self.items {
            let (slot, _, recorded) = import_slot(fs, &self.folder, *tr)?;
            moves.push((basename(&slot).to_string(), format!("{BACKUP_DIR}/")));
            replaces |= recorded;
        }
        Ok(Plan {
            folder: self.folder.clone(),
            summary: format!("import audio → {} channel(s)", self.items.len()),
            moves,
            renames: Vec::new(),
            folder_rename: None,
            replaces_recorded: replaces,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        if self.items.is_empty() {
            return Err(CoreError::Other("nothing to import".into()));
        }
        self.check_no_dupes()?;
        let mut moves = Vec::with_capacity(self.items.len());
        let mut copies = Vec::with_capacity(self.items.len());
        for (tr, pcm) in &self.items {
            let (m, c) = import_one(fs, &self.folder, *tr, pcm, self.relock)?;
            moves.push(m);
            copies.push(c);
        }
        Ok(Receipt {
            folder: self.folder.clone(),
            relocked: self.relock,
            moves,
            copies,
            ..Default::default()
        })
    }
}

/// Longest song name the Model 12 will show in its browser — folders named
/// longer than this are hidden on the device, so a song we create must fit.
pub const DEVICE_NAME_LIMIT: usize = 11;

/// Create a brand-new, empty song folder on the card (e.g. "References") that
/// the device will recognise, by *cloning* an existing song's `song.sys` and one
/// of its empty placeholder tracks into 12 fresh `01_<name>_TRnn.wav` slots.
///
/// We clone rather than hand-author because the exact `song.sys` layout is the
/// device's own and not something we want to synthesise. The whole thing is one
/// reversible receipt: a `created_dir` plus the 13 copied files, so a single
/// undo deletes the files and removes the now-empty folder.
///
/// NOTE: cloning `song.sys` is unverified against real hardware — a created song
/// must be confirmed to mount and play on a Model 12 before this is trusted.
pub struct CreateSong {
    /// The card's `MTR` directory, where song folders live.
    pub mtr: String,
    /// The new song's name (folder + each track's `<middle>`).
    pub name: String,
    /// An existing song folder to clone `song.sys` and an empty template from.
    pub template_song: String,
    pub relock: bool,
}

impl CreateSong {
    pub fn new(
        mtr: impl Into<String>,
        name: impl Into<String>,
        template_song: impl Into<String>,
    ) -> Self {
        CreateSong {
            mtr: mtr.into(),
            name: name.into(),
            template_song: template_song.into(),
            relock: true,
        }
    }

    /// Resolve `(new_folder, song_sys_src, empty_track_src)` and validate inputs
    /// against the current disk state, without mutating anything.
    fn resolve(&self, fs: &dyn FileSystem) -> Result<(String, String, String)> {
        validate_name(&self.name)?;
        if self.name.chars().count() > DEVICE_NAME_LIMIT {
            return Err(CoreError::InvalidName {
                name: self.name.clone(),
                reason: format!(
                    "longer than {DEVICE_NAME_LIMIT} characters — the Model 12 would hide it"
                ),
            });
        }
        let new_folder = join(&self.mtr, &self.name);
        if fs.exists(&new_folder) {
            return Err(CoreError::TargetExists(new_folder));
        }

        let song_sys = join(&self.template_song, "song.sys");
        if !fs.exists(&song_sys) {
            return Err(CoreError::Other(format!(
                "template song has no song.sys to clone: {song_sys}"
            )));
        }

        // Clone a true empty placeholder (device-authored header, no audio) so
        // the new slots are valid-but-empty, never a copy of someone's audio.
        let song = scan_song(fs, &self.template_song)?;
        let empty = song
            .tracks
            .iter()
            .find(|t| t.kind() == TrackKind::Empty)
            .ok_or_else(|| {
                CoreError::Other(format!(
                    "template song {} has no empty track to use as a slot template",
                    self.template_song
                ))
            })?;
        let empty_src = join(&self.template_song, &empty.file_name);
        Ok((new_folder, song_sys, empty_src))
    }
}

impl Command for CreateSong {
    fn preview(&self, fs: &dyn FileSystem) -> Result<Plan> {
        let (new_folder, _, _) = self.resolve(fs)?;
        Ok(Plan {
            folder: new_folder,
            summary: format!("create song \"{}\" (song.sys + 12 empty tracks)", self.name),
            moves: Vec::new(),
            renames: Vec::new(),
            folder_rename: None,
            replaces_recorded: false,
        })
    }

    fn apply(&self, fs: &dyn FileSystem) -> Result<Receipt> {
        let (new_folder, song_sys_src, empty_src) = self.resolve(fs)?;

        fs.make_dir_all(&new_folder)?;
        let mut copies = Vec::with_capacity(13);

        // song.sys first — left unlocked; the device owns its lifecycle.
        let sys_dst = join(&new_folder, "song.sys");
        fs.copy(&song_sys_src, &sys_dst)?;
        copies.push(CopyOp {
            from: song_sys_src,
            to: sys_dst,
            relock: false,
        });

        // 12 empty track slots, each a clone of the device's empty placeholder.
        for tr in 1..=12u8 {
            let name = format!("01_{}_TR{:02}.wav", self.name, tr);
            let dst = join(&new_folder, &name);
            fs.copy(&empty_src, &dst)?;
            if self.relock {
                fs.set_locked(&dst, true)?;
            }
            copies.push(CopyOp {
                from: empty_src.clone(),
                to: dst,
                relock: self.relock,
            });
        }

        Ok(Receipt {
            folder: new_folder.clone(),
            relocked: self.relock,
            copies,
            created_dir: Some(new_folder),
            ..Default::default()
        })
    }
}

/// Reverse a receipt. Order matters: restore the folder to its original path
/// first (so the recorded file paths are valid again), delete any duplicated
/// files, then undo the track renames (freeing the target names), *then*
/// restore the placeholders moved aside.
pub fn revert(fs: &dyn FileSystem, r: &Receipt) -> Result<()> {
    // Swaps and phase inversions are self-inverse — undo by re-running them.
    for op in r.swaps.iter().rev() {
        swap_files(fs, op)?;
    }
    for op in r.inverts.iter().rev() {
        invert_file(fs, op)?;
    }
    if let Some(fr) = &r.folder_rename {
        if fr.from_locked {
            fs.set_locked(&fr.to, false)?;
        }
        fs.rename(&fr.to, &fr.from)?;
        if fr.from_locked {
            fs.set_locked(&fr.from, true)?;
        }
    }
    // Delete duplicated files before restoring anything moved aside, so the
    // backup can come back to a now-free target path.
    for op in r.copies.iter().rev() {
        if op.relock {
            fs.set_locked(&op.to, false)?;
        }
        fs.remove(&op.to)?;
    }
    for op in r.renames.iter().rev() {
        if r.relocked {
            fs.set_locked(&op.to, false)?;
        }
        fs.rename(&op.to, &op.from)?;
        if op.from_locked {
            fs.set_locked(&op.from, true)?;
        }
    }
    for op in r.moves.iter().rev() {
        fs.rename(&op.to, &op.from)?;
        if op.from_locked {
            fs.set_locked(&op.from, true)?;
        }
    }
    // A created song folder: its files were just deleted above (as `copies`), so
    // the directory is now empty and can be removed to fully undo the creation.
    if let Some(dir) = &r.created_dir {
        fs.remove_dir(dir)?;
    }
    Ok(())
}

/// Re-apply a receipt forward (redo). Replays the exact recorded operations in
/// the same order [`RenameSong::apply`] used, so an undone command can be put
/// back without recomputing it from disk.
pub fn redo(fs: &dyn FileSystem, r: &Receipt) -> Result<()> {
    // Re-create a song folder first, so its files (recorded as `copies`) have a
    // parent to be copied into.
    if let Some(dir) = &r.created_dir {
        fs.make_dir_all(dir)?;
    }
    if !r.moves.is_empty() {
        fs.make_dir_all(&join(&r.folder, BACKUP_DIR))?;
    }
    for op in &r.moves {
        if op.from_locked {
            fs.set_locked(&op.from, false)?;
        }
        fs.rename(&op.from, &op.to)?;
    }
    for op in &r.renames {
        if op.from_locked {
            fs.set_locked(&op.from, false)?;
        }
        fs.rename(&op.from, &op.to)?;
        if r.relocked {
            fs.set_locked(&op.to, true)?;
        }
    }
    // Re-create duplicated files after their target slots were cleared above.
    for op in &r.copies {
        fs.copy(&op.from, &op.to)?;
        if op.relock {
            fs.set_locked(&op.to, true)?;
        }
    }
    // Swaps and phase inversions are self-inverse — redo by re-running them.
    for op in &r.swaps {
        swap_files(fs, op)?;
    }
    for op in &r.inverts {
        invert_file(fs, op)?;
    }
    if let Some(fr) = &r.folder_rename {
        if fr.from_locked {
            fs.set_locked(&fr.from, false)?;
        }
        fs.rename(&fr.from, &fr.to)?;
        if fr.from_locked {
            fs.set_locked(&fr.to, true)?;
        }
    }
    Ok(())
}

/// History of applied commands, for undo/redo and for journaling to disk.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct CommandStack {
    /// Applied and not undone — the top is the next thing `undo_last` reverses.
    pub done: Vec<Receipt>,
    /// Undone and re-doable — cleared as soon as a fresh command is applied.
    #[serde(default)]
    pub undone: Vec<Receipt>,
}

impl CommandStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn can_undo(&self) -> bool {
        !self.done.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.undone.is_empty()
    }

    pub fn apply(&mut self, fs: &dyn FileSystem, cmd: &dyn Command) -> Result<Receipt> {
        let receipt = cmd.apply(fs)?;
        if !receipt.is_empty() {
            self.done.push(receipt.clone());
            // A new action starts a fresh branch of history.
            self.undone.clear();
        }
        Ok(receipt)
    }

    pub fn undo_last(&mut self, fs: &dyn FileSystem) -> Result<Option<Receipt>> {
        match self.done.pop() {
            Some(r) => {
                revert(fs, &r)?;
                self.undone.push(r.clone());
                Ok(Some(r))
            }
            None => Ok(None),
        }
    }

    pub fn redo_last(&mut self, fs: &dyn FileSystem) -> Result<Option<Receipt>> {
        match self.undone.pop() {
            Some(r) => {
                redo(fs, &r)?;
                self.done.push(r.clone());
                Ok(Some(r))
            }
            None => Ok(None),
        }
    }

    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|e| CoreError::Other(e.to_string()))
    }

    pub fn from_json(s: &str) -> Result<Self> {
        serde_json::from_str(s).map_err(|e| CoreError::Other(e.to_string()))
    }
}
