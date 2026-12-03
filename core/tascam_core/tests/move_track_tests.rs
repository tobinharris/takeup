//! Behavioural tests for moving / duplicating tracks between channel slots,
//! against the in-memory filesystem so they never touch a real card.

use tascam_core::command::{
    redo, revert, ClearTrack, Command, MoveTrack, PhaseInvertTrack, SwapChain, SwapTrack,
};
use tascam_core::fs::{FileSystem, MemFs};

const REC: u64 = 20_000_000; // a "recorded" track
const EMPTY: u64 = 5548; // an empty/placeholder track

/// Lay a 12-track song under `folder` with files using `middle`; `recorded`
/// lists the track numbers that hold real audio (the rest are placeholders).
fn lay_song(fs: &MemFs, folder: &str, middle: &str, recorded: &[u8], locked: bool) {
    for tr in 1..=12u8 {
        let size = if recorded.contains(&tr) { REC } else { EMPTY };
        fs.touch(&format!("{folder}/01_{middle}_TR{tr:02}.wav"), size, locked);
    }
}

const DIR: &str = "/card/MTR/Song";
fn path(name: &str) -> String {
    format!("{DIR}/{name}")
}

#[test]
fn move_onto_empty_slot_round_trips() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true); // TR3 recorded, TR5 empty
    let before = fs.files();

    let cmd = MoveTrack::new(DIR, 3, 5, false);
    let plan = cmd.preview(&fs).unwrap();
    assert!(!plan.replaces_recorded, "TR5 is blank, no warning");

    let receipt = cmd.apply(&fs).unwrap();
    assert_eq!(receipt.renames.len(), 1);
    assert_eq!(receipt.moves.len(), 1); // the empty TR5 placeholder moved aside
    assert!(receipt.copies.is_empty());
    // TR3 vacated; TR5 now holds the recorded audio; old TR5 backed up.
    assert!(!fs.exists(&path("01_Song_TR03.wav")));
    assert_eq!(fs.list_dir(DIR).unwrap().iter().filter(|e| e.name == "01_Song_TR05.wav").count(), 1);
    assert!(fs.exists(&path("_rename_backup/01_Song_TR05.wav")));
    assert!(fs.is_locked(&path("01_Song_TR05.wav")).unwrap());

    revert(&fs, &receipt).unwrap();
    assert_eq!(fs.files(), before, "undo restores the exact file set");
}

#[test]
fn move_onto_recorded_slot_warns_and_round_trips() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true); // TR1 and TR3 both recorded
    let before = fs.files();

    let cmd = MoveTrack::new(DIR, 3, 1, false);
    assert!(cmd.preview(&fs).unwrap().replaces_recorded, "TR1 has audio");

    let receipt = cmd.apply(&fs).unwrap();
    assert!(fs.exists(&path("_rename_backup/01_Song_TR01.wav")));
    assert!(!fs.exists(&path("01_Song_TR03.wav")));

    revert(&fs, &receipt).unwrap();
    assert_eq!(fs.files(), before);
}

#[test]
fn duplicate_copies_and_round_trips() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true);
    let before = fs.files();

    let cmd = MoveTrack::new(DIR, 3, 5, true); // duplicate TR3 → TR5 (empty)
    let receipt = cmd.apply(&fs).unwrap();
    assert_eq!(receipt.copies.len(), 1);
    assert_eq!(receipt.moves.len(), 1); // empty TR5 moved aside first
    // Source stays; a copy now sits at TR5.
    assert!(fs.exists(&path("01_Song_TR03.wav")));
    assert!(fs.exists(&path("01_Song_TR05.wav")));
    assert!(fs.is_locked(&path("01_Song_TR05.wav")).unwrap());

    revert(&fs, &receipt).unwrap();
    assert_eq!(fs.files(), before, "undo deletes the copy and restores TR5");
}

#[test]
fn move_and_duplicate_redo_restores_result() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true);

    for duplicate in [false, true] {
        let cmd = MoveTrack::new(DIR, 3, 6, duplicate);
        let receipt = cmd.apply(&fs).unwrap();
        let after_apply = fs.files();
        revert(&fs, &receipt).unwrap();
        redo(&fs, &receipt).unwrap();
        assert_eq!(fs.files(), after_apply, "redo reproduces the applied state");
        revert(&fs, &receipt).unwrap(); // reset for the next iteration
    }
}

#[test]
fn same_channel_is_rejected() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true);
    assert!(MoveTrack::new(DIR, 3, 3, false).apply(&fs).is_err());
}

/// Size of a named file in `DIR` (for checking that a swap exchanged contents).
fn size_of(fs: &MemFs, name: &str) -> u64 {
    fs.list_dir(DIR)
        .unwrap()
        .into_iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("missing {name}"))
        .size
}

#[test]
fn swap_exchanges_contents_and_round_trips() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true); // TR3 recorded, TR5 empty
    let before = fs.files();
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), REC);
    assert_eq!(size_of(&fs, "01_Song_TR05.wav"), EMPTY);

    let cmd = SwapTrack::new(DIR, 3, 5);
    let receipt = cmd.apply(&fs).unwrap();
    assert_eq!(receipt.swaps.len(), 1);
    // Filenames stay put; their bytes (sizes) have exchanged.
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), EMPTY);
    assert_eq!(size_of(&fs, "01_Song_TR05.wav"), REC);
    assert!(fs.is_locked(&path("01_Song_TR03.wav")).unwrap());
    assert!(fs.is_locked(&path("01_Song_TR05.wav")).unwrap());
    // Same file set, just swapped contents — no stray temp file left behind.
    assert_eq!(fs.files(), before);

    revert(&fs, &receipt).unwrap();
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), REC);
    assert_eq!(size_of(&fs, "01_Song_TR05.wav"), EMPTY);

    redo(&fs, &receipt).unwrap();
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), EMPTY);
    assert_eq!(size_of(&fs, "01_Song_TR05.wav"), REC);
}

#[test]
fn swap_same_channel_is_rejected() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true);
    assert!(SwapTrack::new(DIR, 3, 3).apply(&fs).is_err());
}

#[test]
fn reorder_cascade_rotates_and_is_one_undo() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    // TR01..03 recorded, TR04 empty.
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true);
    let before = fs.files();

    // Drag TR01 to sit after TR04: a rotation of slots 1→4, expressed as the
    // adjacent swap chain (1,2)(2,3)(3,4). Contents end up [old2 old3 old4 old1],
    // so the empty slot (old TR04) lands on TR03 and a recorded one on TR04.
    let cmd = SwapChain::new(DIR, vec![(1, 2), (2, 3), (3, 4)]);
    let receipt = cmd.apply(&fs).unwrap();
    assert_eq!(receipt.swaps.len(), 3, "one receipt carries the whole chain");
    assert_eq!(size_of(&fs, "01_Song_TR01.wav"), REC);
    assert_eq!(size_of(&fs, "01_Song_TR02.wav"), REC);
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), EMPTY);
    assert_eq!(size_of(&fs, "01_Song_TR04.wav"), REC);
    // No stray temp file, every slot still locked.
    assert_eq!(fs.files().len(), before.len());
    assert!(fs.is_locked(&path("01_Song_TR04.wav")).unwrap());

    // A single revert reverses the entire reorder.
    revert(&fs, &receipt).unwrap();
    assert_eq!(fs.files(), before, "one undo puts the whole cascade back");

    // A single redo reproduces the reordered result.
    redo(&fs, &receipt).unwrap();
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), EMPTY);
    assert_eq!(size_of(&fs, "01_Song_TR04.wav"), REC);
}

#[test]
fn reorder_rejects_self_swap() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true);
    assert!(SwapChain::new(DIR, vec![(2, 2)]).apply(&fs).is_err());
    assert!(SwapChain::new(DIR, vec![]).apply(&fs).is_err());
}

#[test]
fn clear_moves_audio_aside_and_drops_placeholder() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2, 3], true); // TR3 recorded; TR4+ placeholders
    let before = fs.files();

    let receipt = ClearTrack::new(DIR, 3).apply(&fs).unwrap();
    assert_eq!(receipt.moves.len(), 1);
    assert_eq!(receipt.copies.len(), 1);
    // The slot now holds an empty placeholder; the audio is backed up and locked.
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), EMPTY);
    assert!(fs.exists(&path("_rename_backup/01_Song_TR03.wav")));
    assert!(fs.is_locked(&path("01_Song_TR03.wav")).unwrap());

    revert(&fs, &receipt).unwrap();
    assert_eq!(fs.files(), before, "undo restores the recorded audio");
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), REC);

    redo(&fs, &receipt).unwrap();
    assert_eq!(size_of(&fs, "01_Song_TR03.wav"), EMPTY);
}

#[test]
fn clear_without_a_placeholder_is_rejected() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    // Every one of the 12 tracks recorded → no placeholder to clear into.
    lay_song(&fs, DIR, "Song", &(1..=12).collect::<Vec<u8>>(), true);
    assert!(ClearTrack::new(DIR, 3).apply(&fs).is_err());
}

/// A minimal 16-bit mono PCM WAV (header is a fixed 44 bytes, data at offset 44).
fn wav16(samples: &[i16]) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut b = Vec::with_capacity(44 + data_len);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    b.extend_from_slice(b"WAVE");
    b.extend_from_slice(b"fmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&44_100u32.to_le_bytes());
    b.extend_from_slice(&(44_100u32 * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes()); // block align
    b.extend_from_slice(&16u16.to_le_bytes()); // bits
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

fn samples16(bytes: &[u8]) -> Vec<i16> {
    bytes[44..]
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect()
}

#[test]
fn phase_invert_negates_samples_and_round_trips() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    lay_song(&fs, DIR, "Song", &[1, 2], true);
    // A real recorded WAV (> EMPTY_TRACK_BYTES so it scans as Recorded).
    let mut s = vec![0i16; 3000];
    s[0] = 1000;
    s[1] = -2000;
    s[2] = 123;
    let p = path("01_Song_TR03.wav");
    fs.write_bytes(&p, &wav16(&s)).unwrap();
    fs.set_locked(&p, true).unwrap();

    let receipt = PhaseInvertTrack::new(DIR, 3).apply(&fs).unwrap();
    assert_eq!(receipt.inverts.len(), 1);
    let got = samples16(&fs.read_bytes(&p).unwrap());
    assert_eq!(&got[0..3], &[-1000, 2000, -123]);
    assert!(fs.is_locked(&p).unwrap());

    revert(&fs, &receipt).unwrap();
    assert_eq!(&samples16(&fs.read_bytes(&p).unwrap())[0..3], &[1000, -2000, 123]);

    redo(&fs, &receipt).unwrap();
    assert_eq!(&samples16(&fs.read_bytes(&p).unwrap())[0..3], &[-1000, 2000, -123]);
}
