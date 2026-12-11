//! Behavioural tests for importing (printing) audio into a channel slot via a
//! device-written template splice. All against the in-memory filesystem, so
//! they never touch a real card.

use tascam_core::command::{redo, revert, Command, ImportTrack, ImportTracks};
use tascam_core::fs::{FileSystem, MemFs};

const DIR: &str = "/card/MTR/References";
fn path(name: &str) -> String {
    format!("{DIR}/{name}")
}

/// A minimal but faithful Model-style template: RIFF/WAVE with a `bext`-like
/// chunk carrying "device" bytes, a 24-bit/44.1k/mono `fmt `, and an empty
/// `data` chunk LAST (the real layout). The `bext` payload stands in for the
/// real device header we must preserve verbatim.
fn template() -> Vec<u8> {
    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(id);
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(body);
        if body.len() % 2 == 1 {
            v.push(0); // word-align pad
        }
        v
    }
    // PCM(1), mono(1), 44100, byteRate 132300, blockAlign 3, 24-bit.
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&44100u32.to_le_bytes());
    fmt.extend_from_slice(&132300u32.to_le_bytes());
    fmt.extend_from_slice(&3u16.to_le_bytes());
    fmt.extend_from_slice(&24u16.to_le_bytes());

    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    body.extend_from_slice(&chunk(b"bext", b"TASCAM Model12 ORIGINATION")); // device bytes
    body.extend_from_slice(&chunk(b"fmt ", &fmt));
    body.extend_from_slice(&chunk(b"data", &[])); // empty, LAST

    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// A full-size (5548-byte) empty template matching what `fixtures/make_wav.py`
/// writes: the real Model-12 chunk order bext(1116)→cue(2380)→LIST(1984)→
/// fmt(16)→empty data, so a fixture card's empty slots splice exactly like a
/// real card's. Guards the fixture generator against format drift.
fn full_empty_template() -> Vec<u8> {
    fn chunk(id: &[u8; 4], len: usize) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(id);
        v.extend_from_slice(&(len as u32).to_le_bytes());
        v.extend(std::iter::repeat(0u8).take(len));
        v
    }
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&1u16.to_le_bytes()); // PCM
    fmt.extend_from_slice(&1u16.to_le_bytes()); // mono
    fmt.extend_from_slice(&44100u32.to_le_bytes());
    fmt.extend_from_slice(&132300u32.to_le_bytes());
    fmt.extend_from_slice(&3u16.to_le_bytes());
    fmt.extend_from_slice(&24u16.to_le_bytes());

    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    body.extend_from_slice(&chunk(b"bext", 1116));
    body.extend_from_slice(&chunk(b"cue ", 2380));
    body.extend_from_slice(&chunk(b"LIST", 1984));
    {
        let mut c = Vec::new();
        c.extend_from_slice(b"fmt ");
        c.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        c.extend_from_slice(&fmt);
        body.extend_from_slice(&c);
    }
    body.extend_from_slice(&chunk(b"data", 0)); // empty, LAST

    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

#[test]
fn import_into_a_full_size_device_template_round_trips() {
    let fs = MemFs::new();
    fs.mkdir(DIR);
    for tr in 1..=12u8 {
        fs.touch(&format!("{DIR}/01_References_TR{tr:02}.wav"), 5548, true);
    }
    let p = path("01_References_TR07.wav");
    let tmpl = full_empty_template();
    assert_eq!(tmpl.len(), 5548, "fixture empty template must be exactly 5548 bytes");
    fs.write_bytes(&p, &tmpl).unwrap();
    fs.set_locked(&p, true).unwrap();
    let original = fs.read_bytes(&p).unwrap();

    let pcm: Vec<u8> = vec![0x0A, 0x0B, 0x0C, 0x1A, 0x1B, 0x1C]; // 2 samples
    let receipt = ImportTrack::new(DIR, 7, pcm.clone()).apply(&fs).unwrap();

    let written = fs.read_bytes(&p).unwrap();
    // Everything is the template verbatim except the two patched little-endian
    // size fields: RIFF size at [4..8] and the data size at [5544..5548].
    assert_eq!(&written[0..4], b"RIFF");
    assert_eq!(&written[8..5544], &original[8..5544], "full device header kept");
    assert_eq!(&written[5548..], &pcm[..], "audio appended after the template");
    assert_eq!(
        u32::from_le_bytes(written[5544..5548].try_into().unwrap()) as usize,
        pcm.len(),
        "data size patched"
    );
    assert_eq!(
        u32::from_le_bytes(written[4..8].try_into().unwrap()) as usize,
        written.len() - 8,
        "RIFF size patched"
    );

    revert(&fs, &receipt).unwrap();
    assert_eq!(fs.read_bytes(&p).unwrap(), original, "undo restores the template");
}

/// Lay a song with one real template in the TR05 slot; other slots are stubs.
fn lay(fs: &MemFs) {
    fs.mkdir(DIR);
    for tr in 1..=12u8 {
        fs.touch(&format!("{DIR}/01_References_TR{tr:02}.wav"), 5548, true);
    }
    // Give TR05 and TR06 real, parseable templates (locked, as on a card).
    for tr in [5u8, 6] {
        let p = path(&format!("01_References_TR{tr:02}.wav"));
        fs.write_bytes(&p, &template()).unwrap();
        fs.set_locked(&p, true).unwrap();
    }
}

#[test]
fn import_splices_audio_keeping_the_device_header_and_round_trips() {
    let fs = MemFs::new();
    lay(&fs);
    let original = fs.read_bytes(&path("01_References_TR05.wav")).unwrap();

    // 4 mono 24-bit samples = 12 bytes.
    let pcm: Vec<u8> = vec![
        0x01, 0x02, 0x03, 0x11, 0x12, 0x13, 0x21, 0x22, 0x23, 0x31, 0x32, 0x33,
    ];
    let cmd = ImportTrack::new(DIR, 5, pcm.clone());

    let plan = cmd.preview(&fs).unwrap();
    assert!(!plan.replaces_recorded, "the slot was an empty template");

    let receipt = cmd.apply(&fs).unwrap();
    assert_eq!(receipt.moves.len(), 1, "original slot moved to backup");
    assert_eq!(receipt.copies.len(), 1, "staged import copied into the slot");

    let written = fs.read_bytes(&path("01_References_TR05.wav")).unwrap();
    // data was empty & last, so the new payload starts at the template's EOF.
    let data_start = original.len();
    // Everything except the two patched size fields (RIFF size at [4..8] and the
    // data size at [data_start-4..data_start]) is byte-for-byte the template:
    // WAVE tag + bext + fmt + the "data" fourcc.
    assert_eq!(&written[0..4], b"RIFF");
    assert_eq!(
        &written[8..data_start - 4],
        &original[8..data_start - 4],
        "device header (bext/fmt) preserved verbatim"
    );
    assert_eq!(&written[data_start..], &pcm[..], "audio appended");

    // data size field (4 bytes before payload) and RIFF size patched.
    let dsz = u32::from_le_bytes(
        written[data_start - 4..data_start].try_into().unwrap(),
    );
    assert_eq!(dsz as usize, pcm.len(), "data chunk size patched");
    let riff = u32::from_le_bytes(written[4..8].try_into().unwrap());
    assert_eq!(riff as usize, written.len() - 8, "RIFF size patched");

    // The device's bext bytes survived.
    assert!(
        written.windows(14).any(|w| w == b"TASCAM Model12"),
        "Originator kept"
    );

    // Slot is locked again.
    assert!(fs.is_locked(&path("01_References_TR05.wav")).unwrap());

    // One undo restores the original slot exactly.
    revert(&fs, &receipt).unwrap();
    assert_eq!(
        fs.read_bytes(&path("01_References_TR05.wav")).unwrap(),
        original,
        "undo restores the original template"
    );

    // Redo re-imports the same audio.
    redo(&fs, &receipt).unwrap();
    assert_eq!(
        fs.read_bytes(&path("01_References_TR05.wav")).unwrap(),
        written,
        "redo reproduces the imported file"
    );
}

#[test]
fn stereo_import_into_two_slots_is_one_undo() {
    let fs = MemFs::new();
    lay(&fs);
    let orig5 = fs.read_bytes(&path("01_References_TR05.wav")).unwrap();
    let orig6 = fs.read_bytes(&path("01_References_TR06.wav")).unwrap();

    let left: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06]; // 2 samples
    let right: Vec<u8> = vec![0x10, 0x20, 0x30, 0x40, 0x50, 0x60];
    let cmd = ImportTracks::new(DIR, vec![(5, left.clone()), (6, right.clone())]);

    let receipt = cmd.apply(&fs).unwrap();
    assert_eq!(receipt.moves.len(), 2, "both slots moved aside");
    assert_eq!(receipt.copies.len(), 2, "both imports copied in");

    let w5 = fs.read_bytes(&path("01_References_TR05.wav")).unwrap();
    let w6 = fs.read_bytes(&path("01_References_TR06.wav")).unwrap();
    assert_eq!(&w5[w5.len() - left.len()..], &left[..], "L audio in TR05");
    assert_eq!(&w6[w6.len() - right.len()..], &right[..], "R audio in TR06");

    // A SINGLE revert restores both slots exactly.
    revert(&fs, &receipt).unwrap();
    assert_eq!(fs.read_bytes(&path("01_References_TR05.wav")).unwrap(), orig5);
    assert_eq!(fs.read_bytes(&path("01_References_TR06.wav")).unwrap(), orig6);

    // Redo re-imports both.
    redo(&fs, &receipt).unwrap();
    assert_eq!(fs.read_bytes(&path("01_References_TR05.wav")).unwrap(), w5);
    assert_eq!(fs.read_bytes(&path("01_References_TR06.wav")).unwrap(), w6);
}

/// Regression: importing onto a slot that was *already* imported-to used to fail
/// with "target already exists" because the backup kept the bare slot name and
/// collided. The current file is now parked under a free `name.N`, so a repeat
/// import succeeds, every version stays recoverable, and undo peels back one
/// layer at a time. (You can drop a mono L, then later re-drop a better L.)
#[test]
fn reimporting_a_slot_backs_up_each_version_without_collision() {
    let fs = MemFs::new();
    lay(&fs);
    let slot = path("01_References_TR05.wav");
    let pristine = fs.read_bytes(&slot).unwrap();

    let a: Vec<u8> = vec![0x0A, 0x0A, 0x0A, 0x0B, 0x0B, 0x0B]; // 2 samples
    let b: Vec<u8> = vec![0x0C, 0x0C, 0x0C, 0x0D, 0x0D, 0x0D];

    let receipt_a = ImportTrack::new(DIR, 5, a.clone()).apply(&fs).unwrap();
    let after_a = fs.read_bytes(&slot).unwrap();
    assert_eq!(&after_a[after_a.len() - a.len()..], &a[..], "A printed into TR05");

    // The second import onto the same slot must NOT error (this is the bug).
    let receipt_b = ImportTrack::new(DIR, 5, b.clone())
        .apply(&fs)
        .expect("re-import onto an already-imported slot must succeed");
    let after_b = fs.read_bytes(&slot).unwrap();
    assert_eq!(&after_b[after_b.len() - b.len()..], &b[..], "B printed into TR05");

    // Both earlier versions are preserved: pristine template under the bare name,
    // A's import under `.wav.1` — nothing clobbered.
    let backup = format!("{DIR}/_rename_backup");
    assert_eq!(
        fs.read_bytes(&format!("{backup}/01_References_TR05.wav")).unwrap(),
        pristine,
        "pristine template kept under the bare backup name"
    );
    assert_eq!(
        fs.read_bytes(&format!("{backup}/01_References_TR05.wav.1")).unwrap(),
        after_a,
        "A's imported audio kept under the deduped backup name"
    );

    // Undo B → slot is A again; undo A → slot is the pristine template.
    revert(&fs, &receipt_b).unwrap();
    assert_eq!(fs.read_bytes(&slot).unwrap(), after_a, "undo B restores A");
    revert(&fs, &receipt_a).unwrap();
    assert_eq!(fs.read_bytes(&slot).unwrap(), pristine, "undo A restores pristine");

    // Redo in order reproduces B (exercises the per-import unique `.import` stage).
    redo(&fs, &receipt_a).unwrap();
    assert_eq!(fs.read_bytes(&slot).unwrap(), after_a, "redo A");
    redo(&fs, &receipt_b).unwrap();
    assert_eq!(fs.read_bytes(&slot).unwrap(), after_b, "redo B");
}

#[test]
fn stereo_import_rejects_duplicate_target_channel() {
    let fs = MemFs::new();
    lay(&fs);
    let cmd = ImportTracks::new(DIR, vec![(5, vec![0u8; 3]), (5, vec![0u8; 3])]);
    assert!(cmd.apply(&fs).is_err(), "same channel targeted twice is rejected");
}

#[test]
fn import_rejects_bad_pcm_length() {
    let fs = MemFs::new();
    lay(&fs);
    // 10 bytes is not a whole number of 24-bit (3-byte) samples.
    let cmd = ImportTrack::new(DIR, 5, vec![0u8; 10]);
    assert!(cmd.apply(&fs).is_err(), "non-multiple-of-3 PCM rejected");
}

// ---- OP-1 Field: 32-bit stereo track splice ---------------------------------

const OP1_DIR: &str = "/op1/tapes/song";
fn op1_path(name: &str) -> String {
    format!("{OP1_DIR}/{name}")
}

/// A minimal OP-1 Field track template: RIFF/WAVE with a 32-bit/44.1k/**stereo**
/// `fmt ` and an empty `data` chunk LAST — the 44-byte header-only placeholder the
/// device writes for an unrecorded track (confirmed from a real card).
fn op1_template() -> Vec<u8> {
    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(id);
        v.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v.extend_from_slice(body);
        v
    }
    // PCM(1), stereo(2), 44100, byteRate 352800, blockAlign 8, 32-bit.
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&2u16.to_le_bytes());
    fmt.extend_from_slice(&44100u32.to_le_bytes());
    fmt.extend_from_slice(&352800u32.to_le_bytes());
    fmt.extend_from_slice(&8u16.to_le_bytes());
    fmt.extend_from_slice(&32u16.to_le_bytes());

    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    body.extend_from_slice(&chunk(b"fmt ", &fmt));
    body.extend_from_slice(&chunk(b"data", &[])); // empty, LAST

    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Lay an OP-1 Field tape so `detect_profile_for_song` resolves `op1_field`
/// (needs `tapes/` + `synth/` at the mount) and the slots parse as `track_N.wav`.
fn lay_op1(fs: &MemFs) {
    fs.mkdir(OP1_DIR);
    fs.mkdir("/op1/synth"); // second marker folder for detection
    for n in 1..=4u8 {
        let p = op1_path(&format!("track_{n}.wav"));
        fs.write_bytes(&p, &op1_template()).unwrap();
    }
}

#[test]
fn op1_field_import_writes_a_32bit_stereo_track_and_round_trips() {
    let fs = MemFs::new();
    lay_op1(&fs);
    let slot = op1_path("track_3.wav");
    let template = op1_template();
    let original = fs.read_bytes(&slot).unwrap();
    let header_len = original.len(); // data was empty & last → payload starts at EOF

    // 3 interleaved 32-bit stereo frames = 24 bytes (8 bytes/frame).
    let pcm: Vec<u8> = (0..24).map(|i| i as u8).collect();
    // No per-file lock on the Field (Caps::lock == false), as the app passes.
    let cmd = ImportTracks::new(OP1_DIR, vec![(3, pcm.clone())]).with_relock(false);

    let plan = cmd.preview(&fs).unwrap();
    assert!(!plan.replaces_recorded, "an empty placeholder is not recorded audio");

    let receipt = cmd.apply(&fs).unwrap();
    let written = fs.read_bytes(&slot).unwrap();

    // The template header (incl. the 32-bit/stereo fmt) is kept verbatim, up to
    // the data-size field (the last 4 bytes before the payload, which is patched).
    assert_eq!(
        &written[8..header_len - 4],
        &template[8..header_len - 4],
        "device fmt header kept"
    );
    // …the audio is appended after it…
    assert_eq!(&written[header_len..], &pcm[..], "stereo audio appended");
    // …and the data + RIFF sizes are patched.
    assert_eq!(
        u32::from_le_bytes(written[header_len - 4..header_len].try_into().unwrap()) as usize,
        pcm.len(),
        "data size patched"
    );
    assert_eq!(
        u32::from_le_bytes(written[4..8].try_into().unwrap()) as usize,
        written.len() - 8,
        "RIFF size patched"
    );

    // One undo restores the placeholder exactly; redo re-imports.
    revert(&fs, &receipt).unwrap();
    assert_eq!(fs.read_bytes(&slot).unwrap(), original, "undo restores the slot");
    redo(&fs, &receipt).unwrap();
    assert_eq!(fs.read_bytes(&slot).unwrap(), written, "redo reproduces the import");
}

#[test]
fn op1_field_import_rejects_non_stereo_frame_length() {
    let fs = MemFs::new();
    lay_op1(&fs);
    // 12 bytes is a whole number of 24-bit mono samples but NOT of 8-byte
    // 32-bit stereo frames — must be rejected against the OP-1 Field template.
    let cmd = ImportTracks::new(OP1_DIR, vec![(3, vec![0u8; 12])]).with_relock(false);
    assert!(cmd.apply(&fs).is_err(), "non-multiple-of-8 PCM rejected for 32-bit stereo");
}
