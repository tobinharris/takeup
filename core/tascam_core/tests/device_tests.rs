//! Tests for the device-profile seam: the TASCAM behaviour is unchanged, and
//! the OP-1 Field profile lists tapes with fixed-name stereo tracks. All on the
//! in-memory filesystem — no real card or device.

use tascam_core::device::{detect_profile, DeviceProfile, TrackLayout, OP1_FIELD, TASCAM};
use tascam_core::fs::MemFs;
use tascam_core::model::SongStatus;
use tascam_core::scan::{scan_root, scan_root_with, scan_song, scan_song_with};

const REC: u64 = 20_000_000;
const EMPTY: u64 = 5548;

fn lay_tascam(fs: &MemFs, folder: &str, middle: &str, recorded: &[u8]) {
    for tr in 1..=12u8 {
        let size = if recorded.contains(&tr) { REC } else { EMPTY };
        fs.touch(&format!("{folder}/01_{middle}_TR{tr:02}.wav"), size, false);
    }
}

fn lay_op1_tape(fs: &MemFs, folder: &str) {
    // Real Field tapes: track_1.wav .. track_4.wav (stereo 32-bit/44.1k) plus
    // tape.json + readme.txt.
    for n in 1..=4u8 {
        fs.touch(&format!("{folder}/track_{n}.wav"), REC, false);
    }
    fs.touch(&format!("{folder}/tape.json"), 616, false);
    fs.touch(&format!("{folder}/readme.txt"), 104, false);
}

/// Lay the OP-1 Field disk layout at `mount` (tapes/ + synth/ + drum/).
fn lay_op1_mount(fs: &MemFs, mount: &str) {
    fs.mkdir(&format!("{mount}/tapes"));
    fs.mkdir(&format!("{mount}/synth"));
    fs.mkdir(&format!("{mount}/drum"));
    fs.mkdir(&format!("{mount}/mixdown"));
}

// ---- TASCAM: behaviour preserved -------------------------------------------

#[test]
fn tascam_profile_matches_default_scan() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/Lane");
    lay_tascam(&fs, "/card/MTR/Lane", "001015_0001", &[1, 2]);

    let viaprofile = scan_song_with(&fs, "/card/MTR/Lane", &TASCAM).unwrap();
    let viadefault = scan_song(&fs, "/card/MTR/Lane").unwrap();

    assert!(matches!(viaprofile.status, SongStatus::NeedsRename { .. }));
    assert_eq!(viaprofile.tracks.len(), 12);
    // The default wrapper is exactly the Tascam profile.
    assert_eq!(viadefault.status, viaprofile.status);
    assert_eq!(viadefault.tracks.len(), viaprofile.tracks.len());
}

#[test]
fn tascam_capabilities_and_layout() {
    let caps = TASCAM.caps();
    assert!(caps.rename && caps.track_rename && caps.import && caps.create_song);
    assert!(caps.lock && caps.retime);
    assert_eq!(caps.name_max, Some(11));
    assert_eq!(TASCAM.layout(), TrackLayout::Mono { count: 12 });
}

// ---- OP-1 Field -------------------------------------------------------------

#[test]
fn op1_field_lists_tapes_with_four_tracks() {
    let fs = MemFs::new();
    fs.mkdir("/OP1/tapes/Mexico");
    fs.mkdir("/OP1/tapes/Robber");
    lay_op1_tape(&fs, "/OP1/tapes/Mexico");
    lay_op1_tape(&fs, "/OP1/tapes/Robber");

    let songs = scan_root_with(&fs, "/OP1/tapes", &OP1_FIELD).unwrap();
    assert_eq!(songs.len(), 2);
    for s in &songs {
        assert_eq!(s.status, SongStatus::Ok); // no rename convention
        assert_eq!(s.tracks.len(), 4); // tape.json is not a track
    }
}

#[test]
fn op1_field_empty_tape_is_empty() {
    let fs = MemFs::new();
    fs.mkdir("/OP1/tapes/Blank");
    let song = scan_song_with(&fs, "/OP1/tapes/Blank", &OP1_FIELD).unwrap();
    assert_eq!(song.status, SongStatus::Empty);
    assert!(song.tracks.is_empty());
}

#[test]
fn op1_field_track_name_matching() {
    assert_eq!(OP1_FIELD.parse_track("track_1.wav"), Some((String::new(), 1)));
    assert_eq!(OP1_FIELD.parse_track("track_4.wav"), Some((String::new(), 4)));
    assert_eq!(OP1_FIELD.parse_track("TRACK_2.WAV"), Some((String::new(), 2)));
    assert_eq!(OP1_FIELD.parse_track("track_1.aif"), Some((String::new(), 1))); // original OP-1
    assert_eq!(OP1_FIELD.parse_track("tape.json"), None);
    assert_eq!(OP1_FIELD.parse_track("readme.txt"), None);
    assert_eq!(OP1_FIELD.parse_track("track_9.wav"), None); // out of range
    assert_eq!(OP1_FIELD.parse_track("01_Song_TR01.wav"), None); // a Tascam file, not OP-1F
    assert_eq!(OP1_FIELD.layout(), TrackLayout::StereoPairs { count: 4 });
}

#[test]
fn console_strips_match_each_device() {
    // Tascam: 6 mono + 7/8 + 9/10 (8 strips; TR11/12 omitted).
    let t = TASCAM.console_strips();
    assert_eq!(t.len(), 8);
    assert!(t[0..6].iter().all(|s| !s.stereo && s.tracks.len() == 1));
    assert_eq!(t[6], tascam_core::device::StripSpec { label: "7/8".into(), stereo: true, tracks: vec![7, 8] });
    assert_eq!(t[7].tracks, vec![9, 10]);

    // OP-1F: the no-song fallback is 4 stereo strips, each one stereo file.
    let o = OP1_FIELD.console_strips();
    assert_eq!(o.len(), 4);
    assert!(o.iter().all(|s| s.stereo && s.tracks.len() == 1));
    assert_eq!(o.iter().map(|s| s.tracks[0]).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
}

#[test]
fn op1_field_shows_one_stereo_strip_per_track_file() {
    let fs = MemFs::new();
    // A real-shape tape has eight track_N.wav files (track_5..8 are empty
    // placeholders on the device) — the mixer shows a channel for every one.
    fs.mkdir("/OP1/tapes/mex");
    for n in 1..=8u8 {
        fs.touch(&format!("/OP1/tapes/mex/track_{n}.wav"), REC, false);
    }
    let song = scan_song_with(&fs, "/OP1/tapes/mex", &OP1_FIELD).unwrap();
    let strips = OP1_FIELD.console_strips_for(&song.tracks);
    assert_eq!(strips.len(), 8, "one strip per track file present");
    assert!(strips.iter().all(|s| s.stereo && s.tracks.len() == 1));
    assert_eq!(
        strips.iter().map(|s| (s.label.clone(), s.tracks[0])).collect::<Vec<_>>(),
        (1..=8u8).map(|n| (n.to_string(), n)).collect::<Vec<_>>(),
    );

    // A four-track tape → four strips.
    let fs4 = MemFs::new();
    fs4.mkdir("/OP1/tapes/four");
    lay_op1_tape(&fs4, "/OP1/tapes/four");
    let song4 = scan_song_with(&fs4, "/OP1/tapes/four", &OP1_FIELD).unwrap();
    assert_eq!(OP1_FIELD.console_strips_for(&song4.tracks).len(), 4);
}

#[test]
fn op1_field_capabilities_are_narrow() {
    let caps = OP1_FIELD.caps();
    assert!(caps.rename); // folder-rename viable over Field Kit
    assert!(!caps.track_rename); // tracks keep fixed names
    assert!(caps.import); // drop-to-import writes a 32-bit stereo track WAV
    // No song.sys / lock / bext analogue on the Field.
    assert!(!caps.create_song && !caps.lock && !caps.retime);
}

// ---- cross-profile isolation + detection -----------------------------------

#[test]
fn profiles_do_not_parse_each_others_tracks() {
    let fs = MemFs::new();
    fs.mkdir("/OP1/tapes/Mexico");
    lay_op1_tape(&fs, "/OP1/tapes/Mexico");

    // The default (Tascam) scan sees no tracks in an OP-1F tape folder.
    let astascam = scan_song(&fs, "/OP1/tapes/Mexico").unwrap();
    assert!(astascam.tracks.is_empty());
    assert_eq!(astascam.status, SongStatus::Empty);
}

#[test]
fn detect_profile_picks_the_right_device() {
    let tascam = MemFs::new();
    tascam.mkdir("/card/MTR");
    tascam.mkdir("/card/MUSIC");
    assert_eq!(detect_profile(&tascam, "/card").map(|p| p.id()), Some("tascam"));

    let op1 = MemFs::new();
    lay_op1_mount(&op1, "/OP1");
    assert_eq!(detect_profile(&op1, "/OP1").map(|p| p.id()), Some("op1_field"));

    let unknown = MemFs::new();
    unknown.mkdir("/misc/stuff");
    assert!(detect_profile(&unknown, "/misc").is_none());

    // A bare `tapes` folder without the Field's siblings is not an OP-1F.
    let stray = MemFs::new();
    stray.mkdir("/stray/tapes");
    assert!(detect_profile(&stray, "/stray").is_none());
}

#[test]
fn default_scan_root_still_tascam() {
    let fs = MemFs::new();
    fs.mkdir("/card/MTR/Lane");
    lay_tascam(&fs, "/card/MTR/Lane", "Lane", &[1]);
    let songs = scan_root(&fs, "/card/MTR").unwrap();
    assert_eq!(songs.len(), 1);
    assert_eq!(songs[0].status, SongStatus::Ok);
}
