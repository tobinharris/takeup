//! Behavioural tests for the rename + undo engine, run against the in-memory
//! filesystem so they need no real card. These encode the real-world cases we
//! learned from the actual drive.

use tascam_core::command::{redo, revert, validate_name, Command, CommandStack, RenameSong};
use tascam_core::fs::{FileSystem, MemFs};
use tascam_core::model::SongStatus;
use tascam_core::scan::{scan_root, scan_song};

const REC: u64 = 20_000_000; // a "recorded" track
const EMPTY: u64 = 5548; // an empty/placeholder track

/// Lay down a 12-track song under `folder` whose files use `middle`.
/// `recorded` lists which track numbers hold real audio (rest are empty).
fn lay_song(fs: &MemFs, folder: &str, middle: &str, recorded: &[u8], locked: bool) {
    for tr in 1..=12u8 {
        let size = if recorded.contains(&tr) { REC } else { EMPTY };
        let name = format!("{folder}/01_{middle}_TR{tr:02}.wav");
        fs.touch(&name, size, locked);
    }
}

#[test]
fn simple_rename_matches_folder_and_round_trips() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/Lane");
    lay_song(&fs, "/card/MTR/Lane", "001015_0001", &[1, 2, 11, 12], true);

    // Before: old numeric name, locked.
    let song = scan_song(&fs, "/card/MTR/Lane").unwrap();
    assert!(matches!(song.status, SongStatus::NeedsRename { .. }));

    let cmd = RenameSong::new("/card/MTR/Lane", "Lane");
    let receipt = cmd.apply(&fs).unwrap();
    assert_eq!(receipt.renames.len(), 12);
    assert!(receipt.moves.is_empty());

    // After: all tracks carry the folder name and are re-locked.
    let song = scan_song(&fs, "/card/MTR/Lane").unwrap();
    assert_eq!(song.status, SongStatus::Ok);
    assert!(fs.exists("/card/MTR/Lane/01_Lane_TR01.wav"));
    assert!(!fs.exists("/card/MTR/Lane/01_001015_0001_TR01.wav"));
    assert!(fs.is_locked("/card/MTR/Lane/01_Lane_TR01.wav").unwrap());

    // Undo restores the exact original names and lock state.
    revert(&fs, &receipt).unwrap();
    let song = scan_song(&fs, "/card/MTR/Lane").unwrap();
    assert!(matches!(song.status, SongStatus::NeedsRename { .. }));
    assert!(fs.exists("/card/MTR/Lane/01_001015_0001_TR01.wav"));
    assert!(fs.is_locked("/card/MTR/Lane/01_001015_0001_TR01.wav").unwrap());
}

#[test]
fn dual_folder_moves_placeholders_then_renames_real_audio() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/Robber");
    // Real audio under the old name...
    lay_song(&fs, "/card/MTR/Robber", "001031_0001", &[1, 2, 3, 11, 12], true);
    // ...plus a full set of EMPTY placeholders already named after the folder.
    lay_song(&fs, "/card/MTR/Robber", "Robber", &[], false);

    let song = scan_song(&fs, "/card/MTR/Robber").unwrap();
    assert!(matches!(song.status, SongStatus::Dual { .. }));

    let receipt = RenameSong::new("/card/MTR/Robber", "Robber").apply(&fs).unwrap();
    assert_eq!(receipt.moves.len(), 12);
    assert_eq!(receipt.renames.len(), 12);

    // Real audio now carries the folder name (and is big, not a placeholder).
    let song = scan_song(&fs, "/card/MTR/Robber").unwrap();
    assert_eq!(song.status, SongStatus::Ok);
    assert_eq!(song.tracks.iter().find(|t| t.tr == 1).unwrap().size, REC);
    // Placeholders are tucked in the backup dir.
    assert!(fs.exists("/card/MTR/Robber/_rename_backup/01_Robber_TR01.wav"));

    // Undo puts both sets back exactly.
    revert(&fs, &receipt).unwrap();
    assert!(fs.exists("/card/MTR/Robber/01_001031_0001_TR01.wav"));
    assert!(fs.exists("/card/MTR/Robber/01_Robber_TR01.wav"));
    assert_eq!(
        fs.list_dir("/card/MTR/Robber/_rename_backup")
            .map(|v| v.len())
            .unwrap_or(0),
        0
    );
}

#[test]
fn already_correct_is_a_noop() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/UTURN");
    lay_song(&fs, "/card/MTR/UTURN", "UTURN", &[1, 2], true);

    let receipt = RenameSong::new("/card/MTR/UTURN", "UTURN").apply(&fs).unwrap();
    assert!(receipt.is_empty());
    assert_eq!(scan_song(&fs, "/card/MTR/UTURN").unwrap().status, SongStatus::Ok);
}

#[test]
fn ambiguous_song_is_refused() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/Mess");
    lay_song(&fs, "/card/MTR/Mess", "oldone", &[1], true);
    lay_song(&fs, "/card/MTR/Mess", "oldtwo", &[1], true);

    let err = RenameSong::new("/card/MTR/Mess", "Mess").apply(&fs);
    assert!(err.is_err());
}

#[test]
fn full_rename_moves_folder_and_tracks_and_round_trips() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/Robber");
    lay_song(&fs, "/card/MTR/Robber", "Robber", &[1, 2, 3], true); // already "Ok"
    assert_eq!(scan_song(&fs, "/card/MTR/Robber").unwrap().status, SongStatus::Ok);

    let receipt = RenameSong::new("/card/MTR/Robber", "Robber II").apply(&fs).unwrap();
    assert_eq!(receipt.renames.len(), 12);
    let fr = receipt.folder_rename.clone().expect("folder renamed");
    assert_eq!(fr.from, "/card/MTR/Robber");
    assert_eq!(fr.to, "/card/MTR/Robber II");

    // Folder moved, tracks moved with it and now carry the new name & lock.
    assert!(!fs.exists("/card/MTR/Robber/01_Robber_TR01.wav"));
    assert!(fs.exists("/card/MTR/Robber II/01_Robber II_TR01.wav"));
    assert!(fs.is_locked("/card/MTR/Robber II/01_Robber II_TR01.wav").unwrap());
    assert_eq!(scan_song(&fs, "/card/MTR/Robber II").unwrap().status, SongStatus::Ok);

    // Undo restores the original folder path, names and locks exactly.
    revert(&fs, &receipt).unwrap();
    assert!(fs.exists("/card/MTR/Robber/01_Robber_TR01.wav"));
    assert!(!fs.exists("/card/MTR/Robber II/01_Robber II_TR01.wav"));
    assert_eq!(scan_song(&fs, "/card/MTR/Robber").unwrap().status, SongStatus::Ok);

    // Redo puts the rename back.
    redo(&fs, &receipt).unwrap();
    assert!(fs.exists("/card/MTR/Robber II/01_Robber II_TR01.wav"));
    assert!(fs.is_locked("/card/MTR/Robber II/01_Robber II_TR01.wav").unwrap());
}

#[test]
fn full_rename_of_needs_rename_song_fixes_middle_and_folder() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/Lane");
    lay_song(&fs, "/card/MTR/Lane", "001015_0001", &[1, 2], true);

    // Rename straight to a brand-new name, skipping the folder name entirely.
    let receipt = RenameSong::new("/card/MTR/Lane", "Memory Lane").apply(&fs).unwrap();
    assert_eq!(receipt.renames.len(), 12);
    assert!(receipt.folder_rename.is_some());
    let song = scan_song(&fs, "/card/MTR/Memory Lane").unwrap();
    assert_eq!(song.status, SongStatus::Ok);
    assert!(fs.exists("/card/MTR/Memory Lane/01_Memory Lane_TR01.wav"));
}

#[test]
fn rename_onto_existing_folder_is_refused() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/One");
    fs.mkdir("/card/MTR/Two");
    lay_song(&fs, "/card/MTR/One", "One", &[1], true);
    lay_song(&fs, "/card/MTR/Two", "Two", &[1], true);

    let err = RenameSong::new("/card/MTR/One", "Two").apply(&fs);
    assert!(err.is_err(), "must not clobber an existing song folder");
    // Nothing moved.
    assert!(fs.exists("/card/MTR/One/01_One_TR01.wav"));
}

#[test]
fn invalid_names_are_refused() {
    assert!(validate_name("Good Name").is_ok());
    for bad in ["", "   ", ".", "..", "a/b", "trailing ", "dot.", "a:b", "a*b"] {
        assert!(validate_name(bad).is_err(), "'{bad}' should be rejected");
    }

    let fs = MemFs::new();
    fs.mkdir("/card/MTR/Song");
    lay_song(&fs, "/card/MTR/Song", "Song", &[1], true);
    assert!(RenameSong::new("/card/MTR/Song", "bad/name").apply(&fs).is_err());
}

#[test]
fn command_stack_redo_after_undo() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/A");
    lay_song(&fs, "/card/MTR/A", "oldA", &[1], true);

    let mut stack = CommandStack::new();
    stack.apply(&fs, &RenameSong::new("/card/MTR/A", "Alpha")).unwrap();
    assert!(stack.can_undo() && !stack.can_redo());
    assert!(fs.exists("/card/MTR/Alpha/01_Alpha_TR01.wav"));

    stack.undo_last(&fs).unwrap();
    assert!(!stack.can_undo() && stack.can_redo());
    assert!(fs.exists("/card/MTR/A/01_oldA_TR01.wav"));

    stack.redo_last(&fs).unwrap();
    assert!(stack.can_undo() && !stack.can_redo());
    assert!(fs.exists("/card/MTR/Alpha/01_Alpha_TR01.wav"));

    // A fresh apply clears the redo branch.
    stack.undo_last(&fs).unwrap();
    stack.apply(&fs, &RenameSong::new("/card/MTR/A", "Beta")).unwrap();
    assert!(!stack.can_redo());
}

#[test]
fn command_stack_undoes_in_reverse() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/A");
    fs.mkdir("/card/MTR/B");
    lay_song(&fs, "/card/MTR/A", "oldA", &[1], true);
    lay_song(&fs, "/card/MTR/B", "oldB", &[1], true);

    let mut stack = CommandStack::new();
    stack.apply(&fs, &RenameSong::new("/card/MTR/A", "A")).unwrap();
    stack.apply(&fs, &RenameSong::new("/card/MTR/B", "B")).unwrap();
    assert_eq!(stack.done.len(), 2);

    // Journal round-trips.
    let json = stack.to_json().unwrap();
    let mut restored = CommandStack::from_json(&json).unwrap();
    assert_eq!(restored.done.len(), 2);

    restored.undo_last(&fs).unwrap(); // undoes B
    assert!(fs.exists("/card/MTR/B/01_oldB_TR01.wav"));
    assert!(fs.exists("/card/MTR/A/01_A_TR01.wav"));
    restored.undo_last(&fs).unwrap(); // undoes A
    assert!(fs.exists("/card/MTR/A/01_oldA_TR01.wav"));
}

#[test]
fn scan_root_reports_mtime_for_recency_ordering() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR");
    // Three songs with distinct newest-file mtimes.
    fs.mkdir("/card/MTR/Old");
    fs.touch_at("/card/MTR/Old/01_Old_TR01.wav", REC, true, 1_000);
    fs.mkdir("/card/MTR/Mid");
    fs.touch_at("/card/MTR/Mid/01_Mid_TR01.wav", REC, true, 1_000);
    fs.touch_at("/card/MTR/Mid/01_Mid_TR02.wav", REC, true, 2_000); // newest wins
    fs.mkdir("/card/MTR/New");
    fs.touch_at("/card/MTR/New/01_New_TR01.wav", REC, true, 3_000);

    let songs = scan_root(&fs, "/card/MTR").unwrap();
    let mt = |name: &str| songs.iter().find(|s| s.name == name).unwrap().mtime;
    assert_eq!(mt("Old"), 1_000);
    assert_eq!(mt("Mid"), 2_000, "a song's mtime is its newest file");
    assert_eq!(mt("New"), 3_000);

    // Sorting most-recent-first gives New, Mid, Old regardless of scan order.
    let mut ordered = songs.clone();
    ordered.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    let order: Vec<&str> = ordered.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(order, ["New", "Mid", "Old"]);
}

// ---- OP-1 Field: folder-only rename ----------------------------------------

/// Lay an OP-1 Field mount (`tapes/` + `synth/` so detection fires) with one
/// tape holding fixed-name stereo tracks.
fn lay_op1_tape(fs: &MemFs, mount: &str, tape: &str) {
    fs.mkdir(&format!("{mount}/synth"));
    fs.mkdir(&format!("{mount}/tapes/{tape}"));
    for n in 1..=4u8 {
        fs.touch(&format!("{mount}/tapes/{tape}/track_{n}.wav"), REC, false);
    }
    fs.touch(&format!("{mount}/tapes/{tape}/tape.json"), 616, false);
}

#[test]
fn op1_rename_moves_only_the_folder_and_round_trips() {
    let fs = MemFs::new();
    lay_op1_tape(&fs, "/OP1", "album 4");

    let cmd = RenameSong::new("/OP1/tapes/album 4", "intro");
    let receipt = cmd.apply(&fs).unwrap();

    // Folder-only: no track-file renames, no placeholder moves.
    assert!(receipt.renames.is_empty());
    assert!(receipt.moves.is_empty());
    assert!(receipt.folder_rename.is_some());

    // The folder moved; the track files kept their fixed names underneath it.
    assert!(!fs.exists("/OP1/tapes/album 4"));
    assert!(fs.exists("/OP1/tapes/intro/track_1.wav"));
    assert!(fs.exists("/OP1/tapes/intro/track_4.wav"));
    assert!(fs.exists("/OP1/tapes/intro/tape.json"));

    // Undo puts the folder (and its contents) back exactly.
    revert(&fs, &receipt).unwrap();
    assert!(fs.exists("/OP1/tapes/album 4/track_1.wav"));
    assert!(!fs.exists("/OP1/tapes/intro"));
}

#[test]
fn op1_rename_lowercases_to_match_the_device() {
    let fs = MemFs::new();
    lay_op1_tape(&fs, "/OP1", "tape 1");

    // A mixed-case name is normalised to the OP-1 Field's lower-case convention.
    let plan = RenameSong::new("/OP1/tapes/tape 1", "Verse Two").preview(&fs).unwrap();
    assert_eq!(
        plan.folder_rename,
        Some(("tape 1".to_string(), "verse two".to_string()))
    );

    RenameSong::new("/OP1/tapes/tape 1", "Verse Two").apply(&fs).unwrap();
    assert!(fs.exists("/OP1/tapes/verse two/track_1.wav"));
}

#[test]
fn op1_rename_onto_existing_tape_is_refused() {
    let fs = MemFs::new();
    lay_op1_tape(&fs, "/OP1", "one");
    lay_op1_tape(&fs, "/OP1", "two");
    // Renaming "one" to the already-taken "two" must fail rather than clobber it.
    assert!(RenameSong::new("/OP1/tapes/one", "two").apply(&fs).is_err());
    assert!(fs.exists("/OP1/tapes/one/track_1.wav"));
}
