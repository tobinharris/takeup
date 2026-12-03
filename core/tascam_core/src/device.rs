//! Device profiles: the per-recorder business rules, behind one trait.
//!
//! Everything that used to be "the Model 12" — where songs live on the card,
//! how track files are named, what a song's status means, which mutations are
//! allowed, and how the device presents in the UI — is expressed as a
//! [`DeviceProfile`]. [`TascamProfile`] preserves the original behaviour
//! exactly; [`Op1FieldProfile`] adds Teenage Engineering's OP-1 Field.
//!
//! The scan layer ([`crate::scan`]) is generic over a profile; the Tascam-only
//! commands stay gated behind [`Caps`].

use crate::fs::{basename, join, parent, Entry, FileSystem};
use crate::model::{SongStatus, Track};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// What a device is allowed to do. Gates both the UI (hide affordances) and,
/// in time, the command layer. Defaults are conservative (everything off).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// Rename a song. For Tascam this also renames the per-track files; for
    /// OP-1F it is a folder-rename only (see [`Caps::track_rename`]).
    pub rename: bool,
    /// Track files carry the song name and must be renamed in lock-step
    /// (Tascam). False when track names are fixed (OP-1F `track_N.aif`).
    pub track_rename: bool,
    /// Drop-to-import a WAV onto a slot (template splice). Tascam-only.
    pub import: bool,
    /// Create an empty song by cloning `song.sys` + a track template. Tascam-only.
    pub create_song: bool,
    /// Per-file lock/unlock (macOS `uchg`). Tascam-only.
    pub lock: bool,
    /// Re-time (shift mtime + `bext`). Tascam-only.
    pub retime: bool,
    /// On-device name length limit (characters), if the hardware has one.
    /// `Some(11)` for the Model 12; `None` when unknown/none.
    pub name_max: Option<usize>,
}

impl Caps {
    /// Nothing allowed — the base other profiles opt into.
    pub const NONE: Caps = Caps {
        rename: false,
        track_rename: false,
        import: false,
        create_song: false,
        lock: false,
        retime: false,
        name_max: None,
    };
}

/// How a song's audio tracks map onto mixer channel strips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackLayout {
    /// `count` mono tracks, one per strip (Tascam Model 12 = 12).
    Mono { count: u8 },
    /// `count` stereo pairs, one pair per stereo strip (OP-1 Field = 4).
    StereoPairs { count: u8 },
}

/// How a device accepts a dropped audio file for import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStrategy {
    /// Model-series SD card: write directly onto the card — move the original into
    /// an in-folder `_rename_backup/` and rename the spliced file into the slot.
    /// The card is exfat and fully writable.
    InFolderRename,
    /// OP-1 Field over Field Kit: the NFS mount is effectively **read-only**
    /// (every write fails at the OS level — `O_TRUNC`→ENOENT, write+`close`→EIO,
    /// truncate→ENOENT; hardware-confirmed). We can't write the tape, so instead
    /// **prepare** a device-ready WAV off-device and let the user drag it in via
    /// Field Kit's own import (which owns the device write and `tape.json`).
    PrepareForExternalImport,
}

/// One console channel strip, as both the mixer engine and the UI should build
/// it — the single source of truth for a device's strip layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripSpec {
    /// UI label, e.g. `"1"`..`"6"`, `"7/8"` (Tascam) or `"1"`..`"4"` (OP-1F).
    pub label: String,
    /// True when the strip is a stereo pair sharing one fader.
    pub stereo: bool,
    /// Device track numbers feeding this strip. The engine reads the shape:
    /// `[n]` + `!stereo` = one mono file; `[a, b]` + `stereo` = two mono files
    /// (Tascam 7/8); `[n]` + `stereo` = one interleaved stereo file (OP-1F
    /// `track_n.wav`, L/R split across the pair).
    pub tracks: Vec<u8>,
}

/// Header/chrome metadata. String keys the Flutter side maps to assets,
/// colours and the light/dark theme; kept as data so the core stays UI-free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceDisplay {
    /// Human name, e.g. "TASCAM Model 12" or "OP-1 Field".
    pub name: String,
    /// Connection noun for the status line: "SD Card Inserted" / "USB connected".
    pub connection: String,
    /// Theme id the UI switches chrome on: "tascam" (dark hero) / "op1f" (light).
    pub theme_id: String,
    /// Device image asset path the header shows.
    pub image_asset: String,
}

/// The per-recorder rule set. One implementor per supported device.
pub trait DeviceProfile {
    /// Stable identifier, e.g. `"tascam"` / `"op1_field"`.
    fn id(&self) -> &'static str;

    /// Does a mounted volume root look like this device? (Marker folders.)
    fn detect(&self, fs: &dyn FileSystem, mount: &str) -> bool;

    /// The folder under `mount` whose immediate subfolders are songs
    /// (Tascam `MTR`, OP-1F `tapes`).
    fn songs_root(&self, mount: &str) -> String;

    /// Is `file_name` an audio track? If so, return its `(middle, index)` —
    /// `middle` is the embedded song name for devices that have one (Tascam),
    /// else empty (OP-1F).
    fn parse_track(&self, file_name: &str) -> Option<(String, u8)>;

    /// Classify a song from its tracks grouped by `middle`.
    fn classify(&self, folder_name: &str, by_middle: &BTreeMap<String, Vec<Track>>) -> SongStatus;

    /// How this device's tracks map onto mixer strips.
    fn layout(&self) -> TrackLayout;

    /// The console channel strips, in order. Strip index = position; both the
    /// mixer engine and the UI build from this so their indices always align.
    fn console_strips(&self) -> Vec<StripSpec>;

    /// The console strips for a *specific* song's tracks. The default is the
    /// device's fixed layout ([`Self::console_strips`], used by Tascam/OP-1F,
    /// whose track set is the same for every song). Devices whose track set
    /// varies per song override this to build strips from the tracks actually
    /// present — Tapelet, whose sessions differ in count and era.
    fn console_strips_for(&self, _tracks: &[Track]) -> Vec<StripSpec> {
        self.console_strips()
    }

    /// Build a song folder's tracks from its directory `entries`. The default
    /// keeps each file that [`Self::parse_track`] recognises, in listing order
    /// (Tascam/OP-1F, whose track files follow one strict naming scheme).
    /// Devices whose sessions hold an irregular mix of files override this —
    /// Tapelet treats every `.wav` as a source track, minus its mixdown/proxy
    /// artefacts, and assigns a positional track number.
    fn scan_tracks(&self, entries: &[Entry]) -> Vec<Track> {
        entries
            .iter()
            .filter(|e| !e.is_dir)
            .filter_map(|e| {
                let (middle, tr) = self.parse_track(&e.name)?;
                Some(Track {
                    file_name: e.name.clone(),
                    middle,
                    tr,
                    size: e.size,
                    locked: e.locked,
                })
            })
            .collect()
    }

    /// What the device is allowed to do.
    fn caps(&self) -> Caps;

    /// How a drop-to-import writes and backs up. Defaults to the Model-series
    /// in-folder rename; devices whose mount can't `mkdir`/`rename` in place
    /// (OP-1 Field) override this.
    fn import_strategy(&self) -> ImportStrategy {
        ImportStrategy::InFolderRename
    }

    /// Normalise and validate a user-entered song/tape name under this device's
    /// naming rules, returning the name to actually use on disk (folder, and —
    /// where [`Caps::track_rename`] — the track `<middle>`). The default keeps
    /// the name as typed (the Tascam convention, which is case- and
    /// space-significant); see [`Op1FieldProfile`] for the OP-1 Field's rule.
    fn normalize_name(&self, name: &str) -> crate::error::Result<String> {
        crate::command::validate_name(name)?;
        Ok(name.to_string())
    }

    /// The song's display name for a given folder. Default: the folder
    /// basename (Tascam/OP-1F). Devices that store the name elsewhere override
    /// this — Tapelet reads `nameOverride` from `session_metadata.json`. `fs`
    /// lets an override read a sidecar; the default ignores it.
    fn song_name(&self, _fs: &dyn FileSystem, folder: &str) -> String {
        basename(folder).to_string()
    }

    /// Header/chrome metadata.
    fn display(&self) -> DeviceDisplay;
}

// ---- TASCAM Model-series (the original behaviour) ---------------------------

/// TASCAM Model 12/16/24: `MTR/<song>/01_<name>_TRnn.wav`, 12 mono 24-bit
/// tracks, the rename-to-match-folder convention, `song.sys`/`bext`/`uchg`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TascamProfile;

fn tascam_track_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^01_(?P<mid>.+)_TR(?P<n>\d{2})\.wav$").unwrap())
}

impl DeviceProfile for TascamProfile {
    fn id(&self) -> &'static str {
        "tascam"
    }

    fn detect(&self, fs: &dyn FileSystem, mount: &str) -> bool {
        // The card's song store is the MTR folder (TASCAM reserves it).
        fs.is_dir(&join(mount, "MTR"))
    }

    fn songs_root(&self, mount: &str) -> String {
        join(mount, "MTR")
    }

    fn parse_track(&self, file_name: &str) -> Option<(String, u8)> {
        let caps = tascam_track_regex().captures(file_name)?;
        let middle = caps.name("mid")?.as_str().to_string();
        let tr: u8 = caps.name("n")?.as_str().parse().ok()?;
        Some((middle, tr))
    }

    fn classify(&self, name: &str, by_middle: &BTreeMap<String, Vec<Track>>) -> SongStatus {
        // Unchanged from the original `scan::classify`.
        let middles: Vec<&String> = by_middle.keys().collect();
        if middles.is_empty() {
            return SongStatus::Empty;
        }
        if middles.len() == 1 && middles[0] == name {
            return SongStatus::Ok;
        }
        let non_target: Vec<&String> = middles.iter().copied().filter(|m| *m != name).collect();
        if non_target.len() > 1 {
            return SongStatus::Ambiguous {
                middles: non_target.into_iter().cloned().collect(),
            };
        }
        let from = non_target[0].clone();
        if by_middle.contains_key(name) {
            SongStatus::Dual { from }
        } else {
            SongStatus::NeedsRename { from }
        }
    }

    fn layout(&self) -> TrackLayout {
        TrackLayout::Mono { count: 12 }
    }

    fn console_strips(&self) -> Vec<StripSpec> {
        // 6 mono (TR1–6) + 7/8 + 9/10. TR11/12 are the recorded master, not
        // strips. Matches the engine's hard-coded Tascam layout in engine.rs.
        let mut v: Vec<StripSpec> = (1..=6)
            .map(|n| StripSpec {
                label: n.to_string(),
                stereo: false,
                tracks: vec![n],
            })
            .collect();
        v.push(StripSpec { label: "7/8".into(), stereo: true, tracks: vec![7, 8] });
        v.push(StripSpec { label: "9/10".into(), stereo: true, tracks: vec![9, 10] });
        v
    }

    fn caps(&self) -> Caps {
        Caps {
            rename: true,
            track_rename: true,
            import: true,
            create_song: true,
            lock: true,
            retime: true,
            name_max: Some(11),
        }
    }

    fn display(&self) -> DeviceDisplay {
        DeviceDisplay {
            name: "TASCAM Model 12".to_string(),
            connection: "SD Card Inserted".to_string(),
            theme_id: "tascam".to_string(),
            image_asset: "assets/model12_device.png".to_string(),
        }
    }
}

// ---- Teenage Engineering OP-1 Field -----------------------------------------

/// OP-1 Field: `tapes/<name>/track_N.wav`, 4 stereo 32-bit/44.1k PCM tracks, no
/// per-track rename convention. Field Kit mounts it over NFS (not under
/// `/Volumes`) at `~/Library/Containers/engineering.teenage.fieldkit/Data/
/// Documents/<DEVICE>`; it is an ordinary POSIX path from there.
#[derive(Debug, Clone, Copy, Default)]
pub struct Op1FieldProfile;

fn op1_track_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Field tapes are `track_1.wav` .. `track_4.wav`. Allow 5–8 for the future
    // "hard-panned 8-mono" view, and `.aif(f)` for the original OP-1's AIFF
    // tapes. Case-insensitive.
    RE.get_or_init(|| Regex::new(r"(?i)^track_(?P<n>[1-8])\.(?:wav|aiff?)$").unwrap())
}

impl DeviceProfile for Op1FieldProfile {
    fn id(&self) -> &'static str {
        "op1_field"
    }

    fn detect(&self, fs: &dyn FileSystem, mount: &str) -> bool {
        // Field disk layout: tapes/ + synth/ + drum/ (+ mixdown/). Require the
        // tapes folder plus one of the others so a stray "tapes" directory on
        // some other volume isn't misread as an OP-1 Field.
        fs.is_dir(&join(mount, "tapes"))
            && (fs.is_dir(&join(mount, "synth")) || fs.is_dir(&join(mount, "drum")))
    }

    fn songs_root(&self, mount: &str) -> String {
        join(mount, "tapes")
    }

    fn parse_track(&self, file_name: &str) -> Option<(String, u8)> {
        let caps = op1_track_regex().captures(file_name)?;
        let n: u8 = caps.name("n")?.as_str().parse().ok()?;
        // OP-1F track files carry no song name, so there is no "middle".
        Some((String::new(), n))
    }

    fn classify(&self, _folder_name: &str, by_middle: &BTreeMap<String, Vec<Track>>) -> SongStatus {
        // Fixed track names ⇒ no rename-to-match convention. A tape with any
        // track is just Ok; an empty folder is Empty.
        if by_middle.values().any(|v| !v.is_empty()) {
            SongStatus::Ok
        } else {
            SongStatus::Empty
        }
    }

    fn layout(&self) -> TrackLayout {
        TrackLayout::StereoPairs { count: 4 }
    }

    fn console_strips(&self) -> Vec<StripSpec> {
        // No-song fallback: the nominal 4-track tape. The real strip set is built
        // per song from the track files present (see `console_strips_for`).
        (1..=4)
            .map(|n| StripSpec {
                label: n.to_string(),
                stereo: true,
                tracks: vec![n],
            })
            .collect()
    }

    fn console_strips_for(&self, tracks: &[Track]) -> Vec<StripSpec> {
        // One stereo strip per `track_N.wav` that exists (including empty 44-byte
        // placeholders — the user wants a channel for every track file), keyed on
        // the real track number so the engine opens `track_n.wav`. Sorted
        // ascending, de-duplicated, capped at the 8 the Field writes.
        let mut nums: Vec<u8> = tracks.iter().map(|t| t.tr).collect();
        nums.sort_unstable();
        nums.dedup();
        nums.truncate(8);
        if nums.is_empty() {
            return self.console_strips();
        }
        nums.into_iter()
            .map(|n| StripSpec {
                label: n.to_string(),
                stereo: true,
                tracks: vec![n],
            })
            .collect()
    }

    fn caps(&self) -> Caps {
        Caps {
            // Folder-rename looks viable over Field Kit; tracks keep fixed names.
            rename: true,
            track_rename: false,
            // Drop-to-import works in our own mixer: the dropped audio is written
            // as a device-shaped 32-bit stereo track WAV (template splice on the
            // existing track_N.wav). Device-side playback — whether the OP-1 reads
            // the raw file without a matching tape.json clip — is still unverified
            // on hardware; see the OP-1 Field import plan, milestone 2.
            import: true,
            // No song.sys / lock / bext analogue on the Field.
            name_max: None, // on-device tape-name limit still TBC
            ..Caps::NONE
        }
    }

    fn import_strategy(&self) -> ImportStrategy {
        // The Field Kit NFS mount is read-only in practice, so we can't write the
        // tape. Prepare a device-ready WAV for the user to import via Field Kit.
        ImportStrategy::PrepareForExternalImport
    }

    /// The OP-1 Field names its tapes in lower case, so normalise to match the
    /// device's own convention (trim, then lower-case) before validating. This
    /// keeps the name the app shows identical to the name the device will show,
    /// and the preview surfaces the change (e.g. `Intro → intro`) before apply.
    fn normalize_name(&self, name: &str) -> crate::error::Result<String> {
        let normalized = name.trim().to_lowercase();
        crate::command::validate_name(&normalized)?;
        Ok(normalized)
    }

    fn display(&self) -> DeviceDisplay {
        DeviceDisplay {
            name: "OP-1 Field".to_string(),
            connection: "USB connected".to_string(),
            theme_id: "op1f".to_string(),
            image_asset: "assets/op1field_device.png".to_string(),
        }
    }
}

// ---- Tapelet (local session folders) ----------------------------------------

/// Tapelet: a local folder (e.g. `~/Downloads/Tapelet`) of timestamp session
/// subfolders, each holding `channel-N.wav` (mono 32-bit float @ 44.1k) and a
/// `session_metadata.json`. It is a **flat** layout — the folder itself is the
/// songs root (no `MTR`/`tapes` level).
///
/// Every `.wav` in a session is a source track (one mono strip each), bar the
/// mixdown `master.wav` and the scrub render `editing_proxy.wav`; see
/// [`DeviceProfile::scan_tracks`]. This spans every era — `channel-N`, `trackN`,
/// the `NN <input>` scheme, split `track-N-L/R`, and plain named clips. The
/// display name is the folder timestamp unless `nameOverride` is set in the
/// JSON; renaming writes `nameOverride` rather than moving the folder. Scratch
/// notes come from a `notes.txt` sidecar if present, else the JSON `notes`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TapeletProfile;

fn tapelet_track_regex() -> &'static Regex {
    // Tapelet's track files are a leading channel/track number across every era:
    //   channel-N.wav        (recent)
    //   trackN.wav           (earliest, 2025)
    //   "NN <input name>.wav" (the long middle era, e.g. `01 mic:line:hiz 1.wav`)
    // Capture the leading number; anything after it (an input description) is a
    // label we ignore here. Non-numbered files (e.g. `Vocal.wav`) are not tracks.
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:channel-|track)?(?P<n>\d+)(?:[ ._-].*)?\.wav$").unwrap()
    })
}

/// Tapelet shows one mono channel per recorded track; cap at the mixer engine's
/// strip count (a handful of sessions recorded more inputs than that).
const TAPELET_MAX_STRIPS: usize = 8;

/// Case-insensitive `.wav` test.
fn is_wav(name: &str) -> bool {
    name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".wav")
}

/// Files that are present in a Tapelet session but are *not* source tracks:
/// `master.wav` (the stereo mixdown) and `editing_proxy.wav` (the scrub/preview
/// render). Everything else that ends in `.wav` is a track.
fn tapelet_is_nontrack(name: &str) -> bool {
    name.eq_ignore_ascii_case("master.wav") || name.eq_ignore_ascii_case("editing_proxy.wav")
}

/// A stable ordering key for a Tapelet track file. The numbered schemes
/// (`channel-N` / `trackN` / `NN <input>`) sort first by that number so
/// `channel-2` precedes `channel-10`; named clips (`Vocal.wav`,
/// `reddit-….wav`, split `track-N-L/R.wav`) sort after, by lowercased name.
fn tapelet_order_key(name: &str) -> (u8, u32, String) {
    match tapelet_track_regex()
        .captures(name)
        .and_then(|c| c.name("n"))
        .and_then(|m| m.as_str().parse::<u32>().ok())
    {
        Some(n) => (0, n, name.to_ascii_lowercase()),
        None => (1, 0, name.to_ascii_lowercase()),
    }
}

/// Read a session's `session_metadata.json` as a JSON value.
fn tapelet_metadata(fs: &dyn FileSystem, folder: &str) -> Option<serde_json::Value> {
    let bytes = fs.read_bytes(&join(folder, "session_metadata.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A session's `nameOverride`, if present and non-blank.
fn tapelet_name_override(fs: &dyn FileSystem, folder: &str) -> Option<String> {
    let v = tapelet_metadata(fs, folder)?;
    v.get("nameOverride")
        .and_then(|n| n.as_str())
        .map(|s| s.to_string())
}

/// Set one string field in `session_metadata.json`, preserving every other
/// field. Written via the filesystem's own `write_bytes`; creates a minimal
/// `{ <key>: <value> }` object if the file is missing or malformed.
fn tapelet_set_field(
    fs: &dyn FileSystem,
    folder: &str,
    key: &str,
    value: &str,
) -> crate::error::Result<()> {
    let path = join(folder, "session_metadata.json");
    let mut v = tapelet_metadata(fs, folder).unwrap_or_else(|| serde_json::json!({}));
    if !v.is_object() {
        v = serde_json::json!({});
    }
    v.as_object_mut()
        .expect("object")
        .insert(key.to_string(), serde_json::Value::String(value.to_string()));
    let bytes = serde_json::to_vec_pretty(&v)
        .map_err(|e| crate::error::CoreError::Other(format!("encode metadata: {e}")))?;
    fs.write_bytes(&path, &bytes)
}

/// A Tapelet session's scratch notes. A hand-written `notes.txt` beside the
/// session is the **override** layer: early Tapelet (and users) wrote notes
/// there, so when it exists it *is* the note, ahead of the structured `notes`
/// field in `session_metadata.json`. Returns `None` only when neither source
/// is readable.
pub fn tapelet_read_notes(fs: &dyn FileSystem, folder: &str) -> Option<String> {
    let txt = join(folder, "notes.txt");
    if fs.exists(&txt) {
        if let Ok(bytes) = fs.read_bytes(&txt) {
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    let v = tapelet_metadata(fs, folder)?;
    Some(
        v.get("notes")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string(),
    )
}

/// Write a Tapelet session's notes. The structured `notes` field in
/// `session_metadata.json` stays canonical; if a `notes.txt` override already
/// exists it is kept in sync (so the override layer doesn't shadow the new
/// value on the next read). A `notes.txt` is never created where there wasn't
/// one.
pub fn tapelet_write_notes(
    fs: &dyn FileSystem,
    folder: &str,
    text: &str,
) -> crate::error::Result<()> {
    tapelet_set_field(fs, folder, "notes", text)?;
    let txt = join(folder, "notes.txt");
    if fs.exists(&txt) {
        fs.write_bytes(&txt, text.as_bytes())?;
    }
    Ok(())
}

/// Rename a Tapelet session: write `nameOverride` into `session_metadata.json`
/// rather than renaming the folder (whose name is the immutable record
/// timestamp). An empty/blank name clears the override, falling back to the
/// folder basename as the display name.
pub fn tapelet_write_name_override(
    fs: &dyn FileSystem,
    folder: &str,
    name: &str,
) -> crate::error::Result<()> {
    tapelet_set_field(fs, folder, "nameOverride", name.trim())
}

impl DeviceProfile for TapeletProfile {
    fn id(&self) -> &'static str {
        "tapelet"
    }

    fn detect(&self, fs: &dyn FileSystem, mount: &str) -> bool {
        // A Tapelet root holds session subfolders, each with its own
        // session_metadata.json. Treat the mount as Tapelet if any immediate
        // subfolder has one (early-returns on the first match).
        let Ok(entries) = fs.list_dir(mount) else {
            return false;
        };
        entries.iter().any(|e| {
            e.is_dir && fs.exists(&join(&join(mount, &e.name), "session_metadata.json"))
        })
    }

    fn songs_root(&self, mount: &str) -> String {
        // Flat: the folder itself is where the sessions live.
        mount.to_string()
    }

    fn parse_track(&self, file_name: &str) -> Option<(String, u8)> {
        let caps = tapelet_track_regex().captures(file_name)?;
        let n: u8 = caps.name("n")?.as_str().parse().ok()?;
        // Tapelet channel files carry no embedded song name.
        Some((String::new(), n))
    }

    fn classify(&self, _folder_name: &str, by_middle: &BTreeMap<String, Vec<Track>>) -> SongStatus {
        // Fixed channel names ⇒ no rename convention. Any channel ⇒ Ok.
        if by_middle.values().any(|v| !v.is_empty()) {
            SongStatus::Ok
        } else {
            SongStatus::Empty
        }
    }

    fn layout(&self) -> TrackLayout {
        TrackLayout::Mono { count: TAPELET_MAX_STRIPS as u8 }
    }

    fn console_strips(&self) -> Vec<StripSpec> {
        // Tapelet's layout is session-dependent (see `console_strips_for`); with
        // no song in hand there are no strips.
        Vec::new()
    }

    fn scan_tracks(&self, entries: &[Entry]) -> Vec<Track> {
        // Every `.wav` in the session is a source track, except the mixdown
        // (`master.wav`) and the scrub render (`editing_proxy.wav`). Tapelet has
        // no single track-naming scheme across its eras (channel-N, trackN,
        // "NN <input>", split track-N-L/R, or a plain named clip like
        // `Vocal.wav`), so we take the files that are there and give each a
        // positional track number — the engine's join key for opening the file
        // — in a stable, musical order (numbered schemes first, by number).
        let mut files: Vec<&Entry> = entries
            .iter()
            .filter(|e| !e.is_dir)
            .filter(|e| is_wav(&e.name) && !tapelet_is_nontrack(&e.name))
            .collect();
        files.sort_by(|a, b| tapelet_order_key(&a.name).cmp(&tapelet_order_key(&b.name)));
        files
            .iter()
            .enumerate()
            .map(|(i, e)| Track {
                file_name: e.name.clone(),
                middle: String::new(),
                tr: i as u8,
                size: e.size,
                locked: e.locked,
            })
            .collect()
    }

    fn console_strips_for(&self, tracks: &[Track]) -> Vec<StripSpec> {
        // One mono strip per track, in the order `scan_tracks` assigned (its
        // positional `tr`, already stable and musical). The track set varies per
        // session and per era, so strips follow the files that are actually
        // there rather than a fixed layout — nothing is wrongly paired or shown
        // empty. Labels are sequential 1..N; capped at the engine's strip count.
        let mut idxs: Vec<u8> = tracks.iter().map(|t| t.tr).collect();
        idxs.sort_unstable();
        idxs.dedup();
        idxs.truncate(TAPELET_MAX_STRIPS);
        idxs.iter()
            .enumerate()
            .map(|(i, &tr)| StripSpec {
                label: (i + 1).to_string(),
                stereo: false,
                tracks: vec![tr],
            })
            .collect()
    }

    fn caps(&self) -> Caps {
        // Browse / mix / export, plus rename — which for Tapelet writes
        // `nameOverride` into the session JSON, not a folder rename (handled in
        // the app's rename path). The track files are fixed, so no track_rename.
        Caps {
            rename: true,
            ..Caps::NONE
        }
    }

    fn song_name(&self, fs: &dyn FileSystem, folder: &str) -> String {
        tapelet_name_override(fs, folder)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| basename(folder).to_string())
    }

    fn display(&self) -> DeviceDisplay {
        DeviceDisplay {
            name: "Tapelet".to_string(),
            connection: "Local folder".to_string(),
            theme_id: "tapelet".to_string(),
            // No Tapelet device photo; the header draws a glyph for this id, so
            // this path is only a nominal fallback.
            image_asset: "assets/model12_device.png".to_string(),
        }
    }
}

// ---- registry / detection ---------------------------------------------------

pub static TASCAM: TascamProfile = TascamProfile;
pub static OP1_FIELD: Op1FieldProfile = Op1FieldProfile;
pub static TAPELET: TapeletProfile = TapeletProfile;

/// Every supported profile, in detection priority order.
pub fn all_profiles() -> [&'static dyn DeviceProfile; 3] {
    [&TASCAM, &OP1_FIELD, &TAPELET]
}

/// The first profile whose marker folders are present under `mount`, if any.
pub fn detect_profile(fs: &dyn FileSystem, mount: &str) -> Option<&'static dyn DeviceProfile> {
    all_profiles().into_iter().find(|p| p.detect(fs, mount))
}

/// Detect the profile for a song `folder`, handling both the nested layout
/// (`<mount>/<songs_root>/<song>`, so the mount is the grandparent — Tascam /
/// OP-1F) and the flat layout (`<mount>/<song>`, so the mount is the parent —
/// Tapelet). Grandparent is tried first so existing devices are unaffected.
pub fn detect_profile_for_song(
    fs: &dyn FileSystem,
    folder: &str,
) -> Option<&'static dyn DeviceProfile> {
    detect_profile(fs, parent(parent(folder))).or_else(|| detect_profile(fs, parent(folder)))
}

/// Detect the profile for a songs `root`, handling the nested case (root is the
/// songs subfolder, mount is its parent) and the flat case (root is the mount).
pub fn detect_profile_for_root(
    fs: &dyn FileSystem,
    root: &str,
) -> Option<&'static dyn DeviceProfile> {
    detect_profile(fs, parent(root)).or_else(|| detect_profile(fs, root))
}

/// Look a profile up by its [`DeviceProfile::id`].
pub fn profile_by_id(id: &str) -> Option<&'static dyn DeviceProfile> {
    all_profiles().into_iter().find(|p| p.id() == id)
}

#[cfg(test)]
mod tapelet_tests {
    use super::*;
    use crate::fs::MemFs;

    fn with_session(meta: &str) -> MemFs {
        let fs = MemFs::new();
        fs.mkdir("/tap");
        fs.mkdir("/tap/2026-10-23_07-32-48");
        fs.write_bytes("/tap/2026-10-23_07-32-48/session_metadata.json", meta.as_bytes())
            .unwrap();
        fs
    }

    #[test]
    fn detect_root_and_song() {
        let fs = with_session(r#"{"nameOverride":"","notes":""}"#);
        // A session subfolder with session_metadata.json marks the root.
        assert!(TAPELET.detect(&fs, "/tap"));
        assert!(!TAPELET.detect(&fs, "/nope"));
        // Flat helpers resolve the profile from a song folder / root.
        let song = "/tap/2026-10-23_07-32-48";
        assert_eq!(
            detect_profile_for_song(&fs, song).map(|p| p.id()),
            Some("tapelet")
        );
        assert_eq!(
            detect_profile_for_root(&fs, "/tap").map(|p| p.id()),
            Some("tapelet")
        );
    }

    #[test]
    fn parse_track_matches_every_scheme() {
        // channel-N (recent), trackN (earliest), "NN <input>" (middle era).
        assert_eq!(TAPELET.parse_track("channel-2.wav"), Some((String::new(), 2)));
        assert_eq!(TAPELET.parse_track("channel-10.wav"), Some((String::new(), 10)));
        assert_eq!(TAPELET.parse_track("CHANNEL-0.WAV"), Some((String::new(), 0)));
        assert_eq!(TAPELET.parse_track("track1.wav"), Some((String::new(), 1)));
        assert_eq!(TAPELET.parse_track("01 mic:line:hiz 1.wav"), Some((String::new(), 1)));
        assert_eq!(TAPELET.parse_track("03 line 3.wav"), Some((String::new(), 3)));
        // Non-numbered files and non-wavs are not tracks.
        assert_eq!(TAPELET.parse_track("Vocal.wav"), None);
        assert_eq!(TAPELET.parse_track("notes.txt"), None);
    }

    #[test]
    fn console_strips_are_one_mono_channel_per_track() {
        let track = |name: &str, tr: u8| Track {
            file_name: name.to_string(),
            middle: String::new(),
            tr,
            size: 1_000_000,
            locked: false,
        };
        // Older "NN name" session: three numbered mono inputs → three mono strips.
        let tracks = vec![
            track("01 mic 1.wav", 1),
            track("02 mic 2.wav", 2),
            track("03 line 3.wav", 3),
        ];
        let strips = TAPELET.console_strips_for(&tracks);
        assert_eq!(strips.len(), 3);
        assert!(strips.iter().all(|s| !s.stereo));
        assert_eq!(strips[0].tracks, vec![1]);
        assert_eq!(strips[0].label, "1");
        assert_eq!(strips[2].tracks, vec![3]);
        assert_eq!(strips[2].label, "3");
        // Sparse channel numbers (a channel-N session) still label sequentially.
        let chan = vec![track("channel-2.wav", 2), track("channel-9.wav", 9)];
        let cs = TAPELET.console_strips_for(&chan);
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0].tracks, vec![2]);
        assert_eq!(cs[0].label, "1");
        assert_eq!(cs[1].tracks, vec![9]);
        assert_eq!(cs[1].label, "2");
        // No tracks → no strips (Empty session).
        assert!(TAPELET.console_strips_for(&[]).is_empty());
    }

    #[test]
    fn song_name_prefers_override_then_folder() {
        let fs = with_session(r#"{"nameOverride":"She Feeds The Horses"}"#);
        assert_eq!(
            TAPELET.song_name(&fs, "/tap/2026-10-23_07-32-48"),
            "She Feeds The Horses"
        );
        // Blank override falls back to the folder basename.
        let fs2 = with_session(r#"{"nameOverride":"  "}"#);
        assert_eq!(
            TAPELET.song_name(&fs2, "/tap/2026-10-23_07-32-48"),
            "2026-10-23_07-32-48"
        );
    }

    #[test]
    fn notes_roundtrip_preserves_other_fields() {
        let fs = with_session(r#"{"nameOverride":"Horses","notes":"old","starRating":3}"#);
        let folder = "/tap/2026-10-23_07-32-48";
        assert_eq!(tapelet_read_notes(&fs, folder).as_deref(), Some("old"));
        tapelet_write_notes(&fs, folder, "new note").unwrap();
        assert_eq!(tapelet_read_notes(&fs, folder).as_deref(), Some("new note"));
        // Other fields survive the notes edit.
        let v = tapelet_metadata(&fs, folder).unwrap();
        assert_eq!(v.get("nameOverride").and_then(|x| x.as_str()), Some("Horses"));
        assert_eq!(v.get("starRating").and_then(|x| x.as_i64()), Some(3));
    }

    #[test]
    fn scan_tracks_takes_every_wav_but_the_artefacts() {
        let fs = with_session(r#"{}"#);
        let folder = "/tap/2026-10-23_07-32-48";
        // A mix of schemes plus the two artefacts and non-wav sidecars.
        for f in [
            "channel-0.wav",
            "channel-2.wav",
            "channel-10.wav",
            "Vocal.wav",
            "reddit-foo.wav",
            "master.wav",         // mixdown — not a track
            "editing_proxy.wav",  // scrub render — not a track
            "notes.txt",          // sidecar — not a track
        ] {
            fs.write_bytes(&join(folder, f), b"x").unwrap();
        }
        let entries = fs.list_dir(folder).unwrap();
        let tracks = TAPELET.scan_tracks(&entries);
        // master.wav / editing_proxy.wav / notes.txt / the JSON are excluded.
        let names: Vec<&str> = tracks.iter().map(|t| t.file_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "channel-0.wav",   // numbered schemes first, by number
                "channel-2.wav",
                "channel-10.wav",
                "reddit-foo.wav",  // then named clips, by lowercased name
                "Vocal.wav",
            ]
        );
        // Positional track numbers (the engine's join key) are 0..N, unique.
        assert_eq!(tracks.iter().map(|t| t.tr).collect::<Vec<_>>(), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn notes_txt_overrides_json_and_stays_in_sync_on_write() {
        let fs = with_session(r#"{"notes":"json-note"}"#);
        let folder = "/tap/2026-10-23_07-32-48";
        fs.write_bytes(&join(folder, "notes.txt"), b"txt-note").unwrap();
        // The sidecar wins over the JSON field.
        assert_eq!(tapelet_read_notes(&fs, folder).as_deref(), Some("txt-note"));
        // Writing updates the JSON and keeps the existing sidecar in sync, so
        // the next read (still sidecar-first) reflects the new value.
        tapelet_write_notes(&fs, folder, "edited").unwrap();
        assert_eq!(tapelet_read_notes(&fs, folder).as_deref(), Some("edited"));
        assert_eq!(
            tapelet_metadata(&fs, folder)
                .unwrap()
                .get("notes")
                .and_then(|x| x.as_str()),
            Some("edited")
        );
        // With no sidecar, the JSON field is the note.
        let fs2 = with_session(r#"{"notes":"only-json"}"#);
        assert_eq!(tapelet_read_notes(&fs2, folder).as_deref(), Some("only-json"));
    }

    #[test]
    fn rename_writes_name_override_not_the_folder() {
        let fs = with_session(r#"{"notes":"keep"}"#);
        let folder = "/tap/2026-10-23_07-32-48";
        tapelet_write_name_override(&fs, folder, "  She Feeds The Horses  ").unwrap();
        assert_eq!(TAPELET.song_name(&fs, folder), "She Feeds The Horses");
        // Notes field is untouched by the rename.
        assert_eq!(tapelet_read_notes(&fs, folder).as_deref(), Some("keep"));
        // Clearing the override falls back to the folder timestamp.
        tapelet_write_name_override(&fs, folder, "   ").unwrap();
        assert_eq!(TAPELET.song_name(&fs, folder), "2026-10-23_07-32-48");
    }
}
