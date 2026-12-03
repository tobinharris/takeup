//! App-facing device/layout API. Lets the UI build its console strips from the
//! same device profile the mixer engine uses, so the two never drift.

use tascam_core::device::{detect_profile, detect_profile_for_song};
use tascam_core::fs::{basename, RealFs};
use tascam_core::model::TrackKind;
use tascam_core::scan::scan_song_with;

/// One console channel strip for the UI, in engine-strip order.
#[derive(Debug, Clone)]
pub struct StripInfoDto {
    /// 0-based strip index — matches the engine's param index for this strip.
    pub index: u32,
    /// UI label ("1".."6", "7/8" for Tascam; "1".."4" for OP-1F).
    pub label: String,
    /// True when the strip is a stereo pair sharing a fader.
    pub stereo: bool,
    /// True when any of the strip's tracks holds real audio.
    pub recorded: bool,
    /// Device track numbers feeding this strip (for drag/drop on devices that
    /// allow it; informational on others).
    pub track_nums: Vec<u32>,
}

/// A song's console layout plus the device it belongs to.
#[derive(Debug, Clone)]
pub struct SongLayoutDto {
    /// Device profile id ("tascam" / "op1_field").
    pub device_id: String,
    /// Human device name ("TASCAM Model 12" / "OP-1 Field").
    pub device_name: String,
    /// Connection noun for the header ("SD Card Inserted" / "USB connected").
    pub connection: String,
    /// Theme id the UI switches chrome on ("tascam" / "op1f").
    pub theme_id: String,
    /// Whether this device accepts a dropped WAV onto a channel slot at all. The
    /// UI gates the drop target on this so devices that can't (Tapelet) don't
    /// offer it. True for both Tascam (writes the card) and OP-1 Field (prepares
    /// a file — see `import_prepare_only`).
    pub can_import: bool,
    /// When true, a drop doesn't write the device (its mount is read-only —
    /// OP-1 Field over Field Kit); instead the app prepares a device-ready WAV
    /// and tells the user to import it via Field Kit. The UI routes the drop to
    /// `prepareImportFile` + a hand-off dialog rather than `applyReferenceImport`.
    pub import_prepare_only: bool,
    /// The channel strips, in order.
    pub strips: Vec<StripInfoDto>,
}

/// A currently-connected recorder the app can open.
#[derive(Debug, Clone)]
pub struct DeviceInfoDto {
    /// Device profile id ("tascam" / "op1_field").
    pub device_id: String,
    /// Human device name ("TASCAM Model 12" / "OP-1 Field").
    pub device_name: String,
    /// Connection noun for the header ("SD Card Inserted" / "USB connected").
    pub connection: String,
    /// Theme id the UI switches chrome on ("tascam" / "op1f").
    pub theme_id: String,
    /// The mount root the device was found at.
    pub mount: String,
    /// Where the UI should scan for songs (Tascam `MTR`, OP-1F `tapes`).
    pub songs_root: String,
    /// Short label to disambiguate multiple devices (the mount's basename).
    pub label: String,
}

/// Mount roots to probe for a known device: every volume under `/Volumes`, and
/// every device folder the TE Field Kit exposes in its app container (the
/// OP-1 Field mounts over NFS there, not under `/Volumes`).
fn candidate_mounts() -> Vec<String> {
    let mut mounts = Vec::new();
    let mut push_children = |dir: std::path::PathBuf| {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for ent in rd.flatten() {
                if ent.path().is_dir() {
                    let name = ent.file_name().to_string_lossy().into_owned();
                    if !name.starts_with('.') {
                        mounts.push(ent.path().to_string_lossy().into_owned());
                    }
                }
            }
        }
    };
    push_children(std::path::PathBuf::from("/Volumes"));
    if let Ok(home) = std::env::var("HOME") {
        let home = std::path::PathBuf::from(home);
        push_children(
            home.join("Library/Containers/engineering.teenage.fieldkit/Data/Documents"),
        );
        // Tapelet keeps its sessions in a plain local folder (no /Volumes mount);
        // probe the known default so it appears in the switcher automatically.
        // `detect_profile` still confirms it before it is offered.
        let tapelet = home.join("Downloads/Tapelet");
        if tapelet.is_dir() {
            mounts.push(tapelet.to_string_lossy().into_owned());
        }
    }
    mounts
}

/// Every known recorder currently connected, for the device switcher. Probes
/// each candidate mount with `detect_profile`; unknown volumes are skipped.
pub fn list_devices() -> Vec<DeviceInfoDto> {
    let fs = RealFs;
    let mut out = Vec::new();
    for mount in candidate_mounts() {
        if let Some(p) = detect_profile(&fs, &mount) {
            let d = p.display();
            out.push(DeviceInfoDto {
                device_id: p.id().to_string(),
                device_name: d.name,
                connection: d.connection,
                theme_id: d.theme_id,
                songs_root: p.songs_root(&mount),
                label: basename(&mount).to_string(),
                mount,
            });
        }
    }
    // Stable order: Tascam (SD) before OP-1F, then by label.
    out.sort_by(|a, b| a.device_id.cmp(&b.device_id).then(a.label.cmp(&b.label)));
    out
}

/// Resolve a song folder's console layout under its detected device profile.
/// The device is detected from the mount (the folder's grandparent,
/// `<mount>/<songs_root>/<song>`); an unrecognised layout falls back to Tascam.
pub fn song_layout(folder: String) -> Result<SongLayoutDto, String> {
    let fs = RealFs;
    // Nested devices put the mount at the folder's grandparent; flat ones
    // (Tapelet) at its parent. `detect_profile_for_song` tries both.
    let profile = match detect_profile_for_song(&fs, &folder) {
        Some(p) => p,
        None => &tascam_core::device::TASCAM,
    };
    let song = scan_song_with(&fs, &folder, profile).map_err(|e| e.to_string())?;

    let is_recorded = |tr: u8| -> bool {
        song.tracks
            .iter()
            .any(|t| t.tr == tr && t.kind() == TrackKind::Recorded)
    };

    let strips = profile
        .console_strips_for(&song.tracks)
        .into_iter()
        .enumerate()
        .map(|(i, spec)| StripInfoDto {
            index: i as u32,
            label: spec.label,
            stereo: spec.stereo,
            recorded: spec.tracks.iter().any(|&n| is_recorded(n)),
            track_nums: spec.tracks.iter().map(|&n| n as u32).collect(),
        })
        .collect();

    let d = profile.display();
    Ok(SongLayoutDto {
        device_id: profile.id().to_string(),
        device_name: d.name,
        connection: d.connection,
        theme_id: d.theme_id,
        can_import: profile.caps().import,
        import_prepare_only: matches!(
            profile.import_strategy(),
            tascam_core::device::ImportStrategy::PrepareForExternalImport
        ),
        strips,
    })
}
