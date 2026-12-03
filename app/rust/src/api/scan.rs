//! App-facing scan API. Thin DTOs over `tascam_core`, bridged to Dart by FRB.

use tascam_core::device::detect_profile_for_root;
use tascam_core::fs::RealFs;
use tascam_core::model::{SongStatus, TrackKind};
use tascam_core::scan::{scan_root, scan_root_with};

#[derive(Debug, Clone)]
pub enum SongStatusDto {
    Ok,
    NeedsRename { from: String },
    Dual { from: String },
    Empty,
    Ambiguous { middles: Vec<String> },
}

#[derive(Debug, Clone)]
pub struct SongDto {
    pub name: String,
    pub folder: String,
    pub status: SongStatusDto,
    pub track_count: u32,
    pub recorded_count: u32,
    /// Newest file mtime in the folder, Unix seconds (0 if unknown).
    pub mtime: i64,
    /// Song length in seconds from one recorded track's WAV header; 0 if
    /// unknown (no recorded track, or an unreadable/odd header).
    pub duration_secs: f64,
}

/// Scan a songs root and return one entry per song folder.
///
/// Device-aware: the songs root (Tascam `MTR` / OP-1F `tapes`) sits under the
/// mount, so we detect the device from the root's parent and scan with that
/// profile. An unrecognised layout falls back to the Tascam profile, so
/// existing cards behave exactly as before.
pub fn scan_songs(root: String) -> Result<Vec<SongDto>, String> {
    let fs = RealFs;
    // The songs root is the device mount's subfolder for nested devices
    // (Tascam `MTR`, OP-1F `tapes`) or the mount itself for flat ones
    // (Tapelet). `detect_profile_for_root` resolves either.
    let songs = match detect_profile_for_root(&fs, &root) {
        Some(profile) => scan_root_with(&fs, &root, profile),
        None => scan_root(&fs, &root),
    }
    .map_err(|e| e.to_string())?;
    Ok(songs.into_iter().map(to_dto).collect())
}

fn to_dto(s: tascam_core::model::Song) -> SongDto {
    let status = match s.status {
        SongStatus::Ok => SongStatusDto::Ok,
        SongStatus::NeedsRename { from } => SongStatusDto::NeedsRename { from },
        SongStatus::Dual { from } => SongStatusDto::Dual { from },
        SongStatus::Empty => SongStatusDto::Empty,
        SongStatus::Ambiguous { middles } => SongStatusDto::Ambiguous { middles },
    };
    let recorded = s
        .tracks
        .iter()
        .filter(|t| t.kind() == TrackKind::Recorded)
        .count() as u32;
    // All tracks in a song are recorded together and share a length, so one
    // recorded track's header gives the song duration.
    let duration_secs = s
        .tracks
        .iter()
        .find(|t| t.kind() == TrackKind::Recorded)
        .and_then(|t| wav_duration_secs(&format!("{}/{}", s.folder, t.file_name)))
        .unwrap_or(0.0);
    SongDto {
        name: s.name,
        folder: s.folder,
        status,
        track_count: s.tracks.len() as u32,
        recorded_count: recorded,
        mtime: s.mtime,
        duration_secs,
    }
}

/// Best-effort WAV duration in seconds, read from the header only (a small
/// prefix), so scanning stays fast. Returns `None` for anything that isn't a
/// parseable PCM WAV. Duration = data-chunk bytes ÷ byte-rate; if the `data`
/// header sits beyond the prefix, falls back to the file size minus a nominal
/// 44-byte header (the error is sub-millisecond on a multi-MB recording).
fn wav_duration_secs(path: &str) -> Option<f64> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 4096];
    let n = f.read(&mut buf).ok()?;
    let b = &buf[..n];
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let u32le = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let mut byte_rate: Option<u32> = None;
    let mut data_size: Option<u32> = None;
    let mut off = 12usize;
    while off + 8 <= b.len() {
        let id = &b[off..off + 4];
        let size = u32le(&b[off + 4..off + 8]) as usize;
        let body = off + 8;
        if id == b"fmt " && body + 16 <= b.len() {
            byte_rate = Some(u32le(&b[body + 8..body + 12])); // fmt: byteRate @ +8
        } else if id == b"data" {
            data_size = Some(size as u32);
            break;
        }
        off = body + size + (size & 1); // chunks are word-aligned
    }
    let br = byte_rate?;
    if br == 0 {
        return None;
    }
    let bytes = match data_size {
        Some(d) => d as u64,
        None => std::fs::metadata(path).ok()?.len().saturating_sub(44),
    };
    Some(bytes as f64 / br as f64)
}
