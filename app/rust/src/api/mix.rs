//! Audio preview: list a song's tracks and render quick stereo mixdowns.
//!
//! Mixdowns are produced by shelling out to `ffmpeg` into a cached temp file
//! that Dart then plays. This is read-only with respect to the card — inputs are
//! the locked WAVs, output goes to the OS temp dir.
//!
//! Two mixdowns:
//! - [`render_master`] — the "whole mix" the console previews. On a Model-series
//!   card the stereo MAIN mix is usually recorded to TR11/TR12, so when both are
//!   present we simply interleave them (no summing, no level guesswork). When
//!   they're absent we fall back to summing the input tracks (TR01..=10).
//! - [`render_mix`] — sums *every* recorded track. Kept for callers that want a
//!   raw sum; note it double-counts the master when 11/12 are present, which is
//!   exactly why the console uses [`render_master`] instead.

use std::path::{Path, PathBuf};
use std::process::Command;
use tascam_core::fs::{join, RealFs};
use tascam_core::model::TrackKind;
use tascam_core::scan::scan_song;

#[derive(Debug, Clone)]
pub struct TrackDto {
    /// Track number 1..=12.
    pub tr: u32,
    pub file_name: String,
    /// Absolute path to the WAV.
    pub path: String,
    pub recorded: bool,
    pub locked: bool,
    pub size_bytes: u64,
}

/// List a song folder's 12 tracks (recorded + empty placeholders), in order.
pub fn list_tracks(folder: String) -> Result<Vec<TrackDto>, String> {
    let fs = RealFs;
    let song = scan_song(&fs, &folder).map_err(|e| e.to_string())?;
    let mut tracks: Vec<TrackDto> = song
        .tracks
        .iter()
        .map(|t| TrackDto {
            tr: t.tr as u32,
            file_name: t.file_name.clone(),
            path: join(&folder, &t.file_name),
            recorded: t.kind() == TrackKind::Recorded,
            locked: t.locked,
            size_bytes: t.size,
        })
        .collect();
    tracks.sort_by_key(|t| t.tr);
    Ok(tracks)
}

/// Render (or reuse a cached) stereo "whole mix" of a song and return its path.
///
/// Prefers the recorded stereo master (TR11/TR12 interleaved); falls back to a
/// peak-limited sum of the input tracks (TR01..=10) when no master was recorded.
/// Cached by song name + newest mtime, so it only re-renders when files change.
pub fn render_master(folder: String) -> Result<String, String> {
    let fs = RealFs;
    let song = scan_song(&fs, &folder).map_err(|e| e.to_string())?;

    let recorded_path = |tr: u8| -> Option<String> {
        song.tracks
            .iter()
            .find(|t| t.tr == tr && t.kind() == TrackKind::Recorded)
            .map(|t| join(&folder, &t.file_name))
    };

    // (cache tag, inputs, filter_complex)
    let (tag, inputs, filter): (String, Vec<String>, String) =
        match (recorded_path(11), recorded_path(12)) {
            (Some(l), Some(r)) => (
                "master".to_string(),
                vec![l, r],
                // Two mono files -> one interleaved stereo stream (L, R).
                "amerge=inputs=2".to_string(),
            ),
            _ => {
                let inputs: Vec<String> = song
                    .tracks
                    .iter()
                    .filter(|t| t.tr <= 10 && t.kind() == TrackKind::Recorded)
                    .map(|t| join(&folder, &t.file_name))
                    .collect();
                if inputs.is_empty() {
                    return Err("This song has no recorded tracks to mix.".to_string());
                }
                let filter = sum_filter(inputs.len());
                (format!("sum{}", inputs.len()), inputs, filter)
            }
        };

    let out = mix_cache_path(&song.name, song.mtime, &tag);
    if out.exists() {
        return Ok(out.to_string_lossy().into_owned());
    }
    run_ffmpeg(&inputs, &filter, &out)?;
    Ok(out.to_string_lossy().into_owned())
}

/// Render (or reuse a cached) stereo sum of *all* recorded tracks. See the module
/// docs: this double-counts the master when TR11/12 exist — prefer
/// [`render_master`] for the console's "whole mix".
pub fn render_mix(folder: String) -> Result<String, String> {
    let fs = RealFs;
    let song = scan_song(&fs, &folder).map_err(|e| e.to_string())?;

    let inputs: Vec<String> = song
        .tracks
        .iter()
        .filter(|t| t.kind() == TrackKind::Recorded)
        .map(|t| join(&folder, &t.file_name))
        .collect();
    if inputs.is_empty() {
        return Err("This song has no recorded tracks to mix.".to_string());
    }

    let out = mix_cache_path(&song.name, song.mtime, &format!("mix{}", inputs.len()));
    if out.exists() {
        return Ok(out.to_string_lossy().into_owned());
    }
    run_ffmpeg(&inputs, &sum_filter(inputs.len()), &out)?;
    Ok(out.to_string_lossy().into_owned())
}

/// Copy a song's recorded tracks (the `trs` numbers given) into a local cache
/// dir on fast storage, and return that dir. Idempotent — files already copied
/// at the same size are skipped — so it's safe to call in phases (e.g. 11/12
/// first for an instant master, then the rest). Read-only on the card (`cp`).
pub fn cache_tracks(folder: String, trs: Vec<u32>) -> Result<String, String> {
    let fs = RealFs;
    let song = scan_song(&fs, &folder).map_err(|e| e.to_string())?;
    let dir = cache_dir_for(&song.name, song.mtime);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cache dir: {e}"))?;
    for t in &song.tracks {
        if !trs.contains(&(t.tr as u32)) || t.kind() != TrackKind::Recorded {
            continue;
        }
        let dst = dir.join(&t.file_name);
        if std::fs::metadata(&dst).map(|m| m.len()).ok() == Some(t.size) {
            continue; // already cached at full size
        }
        let src = join(&folder, &t.file_name);
        std::fs::copy(&src, &dst).map_err(|e| format!("cache {}: {e}", t.file_name))?;
    }
    Ok(dir.to_string_lossy().into_owned())
}

/// `~/Library/Caches/tascam_manager/tracks/<name>__<mtime>/` (temp dir if no HOME).
fn cache_dir_for(name: &str, mtime: i64) -> PathBuf {
    let safe: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let base = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join("Library/Caches/tascam_manager/tracks"))
        .unwrap_or_else(|| std::env::temp_dir().join("tascam_tracks"));
    base.join(format!("{safe}__{mtime}"))
}

/// Sum `n` mono inputs at unity, catch peaks with a limiter, up-mix to stereo.
fn sum_filter(n: usize) -> String {
    format!("amix=inputs={n}:normalize=0,alimiter=level_in=1:limit=0.95")
}

/// Run ffmpeg with the given inputs + filter_complex, writing a stereo 16-bit
/// WAV to `out`. Removes a partial file on failure so nothing bad gets cached.
fn run_ffmpeg(inputs: &[String], filter: &str, out: &Path) -> Result<(), String> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("temp dir: {e}"))?;
    }
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        "ffmpeg not found. Install it (e.g. `brew install ffmpeg`) to preview mixes.".to_string()
    })?;

    let mut cmd = Command::new(ffmpeg);
    cmd.arg("-y").arg("-nostdin");
    for i in inputs {
        cmd.arg("-i").arg(i);
    }
    cmd.arg("-filter_complex")
        .arg(filter)
        .arg("-ac")
        .arg("2")
        .arg("-c:a")
        .arg("pcm_s16le")
        .arg(out);

    let output = cmd
        .output()
        .map_err(|e| format!("failed to launch ffmpeg: {e}"))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(out); // don't leave a partial file cached
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr.lines().rev().take(4).collect::<Vec<_>>().join(" | ");
        return Err(format!("ffmpeg failed: {tail}"));
    }
    Ok(())
}

/// `<tmp>/tascam_mix/<sanitized name>__<mtime>__<tag>.wav`.
fn mix_cache_path(name: &str, mtime: i64, tag: &str) -> PathBuf {
    let safe: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let mut p = std::env::temp_dir();
    p.push("tascam_mix");
    p.push(format!("{safe}__{mtime}__{tag}.wav"));
    p
}

fn find_ffmpeg() -> Option<PathBuf> {
    // GUI apps launch without the shell's PATH, so check common install sites
    // before falling back to a bare `ffmpeg` (resolved via whatever PATH exists).
    for cand in [
        "/opt/homebrew/bin/ffmpeg",
        "/usr/local/bin/ffmpeg",
        "/usr/bin/ffmpeg",
    ] {
        let p = PathBuf::from(cand);
        if p.exists() {
            return Some(p);
        }
    }
    Some(PathBuf::from("ffmpeg"))
}
