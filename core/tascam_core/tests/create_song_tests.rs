//! Behavioural tests for creating a new song folder by cloning an existing
//! song's `song.sys` + an empty track template. All against the in-memory FS.

use tascam_core::command::{redo, revert, Command, CreateSong, DEVICE_NAME_LIMIT};
use tascam_core::fs::{FileSystem, MemFs, RealFs};

const MTR: &str = "/card/MTR";

/// Lay a plausible source song with a song.sys, some recorded tracks and some
/// empty placeholders — the shape CreateSong clones from.
fn lay_source(fs: &MemFs) {
    let src = format!("{MTR}/Two Can");
    fs.mkdir(&src);
    fs.write_bytes(&format!("{src}/song.sys"), b"SONGSYS-DEVICE-BLOB").unwrap();
    for tr in 1..=12u8 {
        let p = format!("{src}/01_Two Can_TR{tr:02}.wav");
        if tr <= 4 {
            fs.touch(&p, 200_000, true); // "recorded"
        } else {
            // Empty placeholder: a tiny valid-ish blob <= EMPTY_TRACK_BYTES.
            fs.write_bytes(&p, b"EMPTY-TEMPLATE-5548-ish").unwrap();
            fs.set_locked(&p, true).unwrap();
        }
    }
}

#[test]
fn creates_folder_song_sys_and_twelve_tracks() {
    let fs = MemFs::new();
    lay_source(&fs);

    let cmd = CreateSong::new(MTR, "References", format!("{MTR}/Two Can"));
    let plan = cmd.preview(&fs).unwrap();
    assert!(plan.summary.contains("References"));

    let receipt = cmd.apply(&fs).unwrap();
    let dir = format!("{MTR}/References");

    assert!(fs.is_dir(&dir), "song folder created");
    assert!(fs.exists(&format!("{dir}/song.sys")), "song.sys cloned");
    for tr in 1..=12u8 {
        let p = format!("{dir}/01_References_TR{tr:02}.wav");
        assert!(fs.exists(&p), "TR{tr:02} created");
        assert!(fs.is_locked(&p).unwrap(), "new track locked like the device's");
    }
    // song.sys content came from the template, and is left unlocked.
    assert_eq!(
        fs.read_bytes(&format!("{dir}/song.sys")).unwrap(),
        b"SONGSYS-DEVICE-BLOB"
    );
    assert!(!fs.is_locked(&format!("{dir}/song.sys")).unwrap());
    // Every new track is a clone of the *empty* placeholder, never the audio.
    assert_eq!(
        fs.read_bytes(&format!("{dir}/01_References_TR01.wav")).unwrap(),
        b"EMPTY-TEMPLATE-5548-ish"
    );
    assert_eq!(receipt.copies.len(), 13, "song.sys + 12 tracks");
    assert_eq!(receipt.created_dir.as_deref(), Some(dir.as_str()));
}

#[test]
fn undo_removes_every_file_and_the_folder_then_redo_restores() {
    let fs = MemFs::new();
    lay_source(&fs);
    let before = fs.files();

    let receipt = CreateSong::new(MTR, "References", format!("{MTR}/Two Can"))
        .apply(&fs)
        .unwrap();
    let dir = format!("{MTR}/References");
    assert!(fs.is_dir(&dir));

    revert(&fs, &receipt).unwrap();
    assert!(!fs.exists(&dir), "folder gone after undo");
    assert_eq!(fs.files(), before, "disk back to exactly its prior state");

    redo(&fs, &receipt).unwrap();
    assert!(fs.is_dir(&dir), "folder recreated on redo");
    assert!(fs.exists(&format!("{dir}/01_References_TR12.wav")));
    assert!(fs.is_locked(&format!("{dir}/01_References_TR12.wav")).unwrap());
}

#[test]
fn rejects_a_name_longer_than_the_device_shows() {
    let fs = MemFs::new();
    lay_source(&fs);
    let too_long = "X".repeat(DEVICE_NAME_LIMIT + 1);
    let err = CreateSong::new(MTR, &too_long, format!("{MTR}/Two Can"))
        .apply(&fs)
        .unwrap_err();
    assert!(format!("{err}").contains("Model 12"), "explains the device limit");
}

#[test]
fn rejects_creating_over_an_existing_song() {
    let fs = MemFs::new();
    lay_source(&fs);
    // "Two Can" already exists.
    assert!(CreateSong::new(MTR, "Two Can", format!("{MTR}/Two Can"))
        .apply(&fs)
        .is_err());
}

/// Real-disk smoke test: proves RealFs::remove_dir and the macOS lock dance
/// work end-to-end (MemFs can't exercise chflags or std::fs::remove_dir).
#[test]
fn realfs_create_lock_and_undo_on_a_temp_dir() {
    let fs = RealFs;
    let root = std::env::temp_dir().join(format!(
        "tascam_create_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mtr = root.join("MTR");
    let src = mtr.join("Two Can");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("song.sys"), b"SYS").unwrap();
    for tr in 1..=12u8 {
        let p = src.join(format!("01_Two Can_TR{tr:02}.wav"));
        // One recorded, rest empty (<= 5548 bytes).
        let bytes = if tr == 1 { vec![0u8; 200_000] } else { vec![0u8; 5548] };
        std::fs::write(p, bytes).unwrap();
    }

    let mtr_s = mtr.to_string_lossy().to_string();
    let src_s = src.to_string_lossy().to_string();
    let receipt = CreateSong::new(&mtr_s, "References", &src_s)
        .apply(&fs)
        .unwrap();

    let dir = mtr.join("References");
    assert!(dir.is_dir());
    let tr1 = dir.join("01_References_TR01.wav");
    assert!(tr1.exists());
    assert!(fs.is_locked(&tr1.to_string_lossy()).unwrap(), "track locked on disk");

    revert(&fs, &receipt).unwrap();
    assert!(!dir.exists(), "folder removed from disk on undo");
    assert!(src.is_dir(), "the template song is untouched");

    redo(&fs, &receipt).unwrap();
    assert!(dir.join("01_References_TR12.wav").exists());

    // Clean up (unlock first, since the tracks are immutable).
    for tr in 1..=12u8 {
        let p = dir.join(format!("01_References_TR{tr:02}.wav"));
        let _ = fs.set_locked(&p.to_string_lossy(), false);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn fails_when_the_template_song_has_no_empty_track() {
    let fs = MemFs::new();
    let src = format!("{MTR}/Full");
    fs.mkdir(&src);
    fs.write_bytes(&format!("{src}/song.sys"), b"SYS").unwrap();
    for tr in 1..=12u8 {
        fs.touch(&format!("{src}/01_Full_TR{tr:02}.wav"), 200_000, true); // all recorded
    }
    assert!(CreateSong::new(MTR, "References", &src).apply(&fs).is_err());
}
