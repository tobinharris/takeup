//! Reference quick-play helpers.
//!
//! The mixer's "References" audition box plays a reference track looped while
//! you mix another song. Mono references play straight from their file, but a
//! stereo pair (two mono device WAVs, e.g. TR07 + TR08) must play *phase-locked*
//! — two independent players would drift and smear the stereo image. So we
//! interleave the pair into a single temporary stereo WAV and play that.
//!
//! The device tracks are already 24-bit/44.1k mono PCM, so this is a pure byte
//! interleave (no decode/resample): find each file's `data` payload and weave
//! 3-byte samples L,R,L,R… into a clean minimal stereo WAV.

use std::path::PathBuf;

/// Find a RIFF/WAVE file's `fmt ` channels/rate/bits and its `data` payload
/// range, walking the chunk list (tolerates the device's bext/cue/LIST chunks).
fn parse(bytes: &[u8]) -> Result<(u16, u32, u16, std::ops::Range<usize>), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let (mut ch, mut rate, mut bits) = (0u16, 0u32, 0u16);
    let mut data: Option<std::ops::Range<usize>> = None;
    let mut i = 12usize;
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let size =
            u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]) as usize;
        let body = i + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            ch = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]);
            rate = u32::from_le_bytes([
                bytes[body + 4],
                bytes[body + 5],
                bytes[body + 6],
                bytes[body + 7],
            ]);
            bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
        } else if id == b"data" {
            let end = (body + size).min(bytes.len());
            data = Some(body..end);
        }
        i = body + size + (size & 1);
    }
    let data = data.ok_or("no data chunk")?;
    Ok((ch, rate, bits, data))
}

/// Interleave two mono 24-bit WAVs into one stereo 24-bit WAV (bytes).
fn interleave_stereo(left: &[u8], right: &[u8]) -> Result<Vec<u8>, String> {
    let (lc, lr, lb, ld) = parse(left)?;
    let (rc, rr, rb, rd) = parse(right)?;
    if lc != 1 || rc != 1 {
        return Err("reference tracks must be mono".into());
    }
    if lb != 24 || rb != 24 {
        return Err("reference tracks must be 24-bit".into());
    }
    if lr != rr {
        return Err("stereo pair has mismatched sample rates".into());
    }
    let rate = lr;
    let lpcm = &left[ld];
    let rpcm = &right[rd];
    // Align on the shorter channel so a length mismatch can't read past an end.
    let frames = lpcm.len().min(rpcm.len()) / 3;

    let block_align: u16 = 6; // 2 ch * 3 bytes
    let byte_rate: u32 = rate * block_align as u32;
    let data_len = frames * block_align as usize;

    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for f in 0..frames {
        let o = f * 3;
        out.extend_from_slice(&lpcm[o..o + 3]);
        out.extend_from_slice(&rpcm[o..o + 3]);
    }
    Ok(out)
}

/// A short, stable temp-file name for a pair, so repeat plays reuse one file.
fn preview_path(left_path: &str, right_path: &str, tag: u64) -> PathBuf {
    let mut h = 0xcbf29ce484222325u64; // FNV-1a over the inputs + a size/mtime tag
    for b in left_path.bytes().chain(right_path.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h ^= tag;
    std::env::temp_dir().join(format!("tascam_ref_{h:016x}.wav"))
}

/// Build (or reuse) a phase-locked stereo preview WAV for a mono pair and return
/// its path. Idempotent: the file name is derived from the inputs and their
/// sizes, so an unchanged pair reuses the cached file instead of rewriting it.
pub fn build_stereo_preview(left_path: String, right_path: String) -> Result<String, String> {
    let lmeta = std::fs::metadata(&left_path).map_err(|e| format!("{left_path}: {e}"))?;
    let rmeta = std::fs::metadata(&right_path).map_err(|e| format!("{right_path}: {e}"))?;
    let tag = lmeta.len() ^ rmeta.len().rotate_left(1);
    let out = preview_path(&left_path, &right_path, tag);
    if out.exists() {
        return Ok(out.to_string_lossy().into_owned());
    }
    let left = std::fs::read(&left_path).map_err(|e| format!("{left_path}: {e}"))?;
    let right = std::fs::read(&right_path).map_err(|e| format!("{right_path}: {e}"))?;
    let stereo = interleave_stereo(&left, &right)?;
    std::fs::write(&out, &stereo).map_err(|e| format!("write preview: {e}"))?;
    Ok(out.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono_wav(samples: &[[u8; 3]], rate: u32) -> Vec<u8> {
        let data: Vec<u8> = samples.iter().flat_map(|s| s.iter().copied()).collect();
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * 3).to_le_bytes());
        out.extend_from_slice(&3u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn interleaves_two_mono_tracks_into_stereo() {
        let l = mono_wav(&[[1, 2, 3], [7, 8, 9]], 44_100);
        let r = mono_wav(&[[10, 20, 30], [70, 80, 90]], 44_100);
        let s = interleave_stereo(&l, &r).unwrap();
        let (ch, rate, bits, data) = parse(&s).unwrap();
        assert_eq!((ch, rate, bits), (2, 44_100, 24));
        // Frame 0 = L0 then R0; frame 1 = L1 then R1.
        assert_eq!(&s[data.clone()][0..3], &[1, 2, 3]);
        assert_eq!(&s[data.clone()][3..6], &[10, 20, 30]);
        assert_eq!(&s[data.clone()][6..9], &[7, 8, 9]);
        assert_eq!(&s[data][9..12], &[70, 80, 90]);
    }

    #[test]
    fn aligns_on_the_shorter_channel() {
        let l = mono_wav(&[[1, 1, 1], [2, 2, 2], [3, 3, 3]], 44_100);
        let r = mono_wav(&[[9, 9, 9]], 44_100); // 1 frame only
        let s = interleave_stereo(&l, &r).unwrap();
        let (_, _, _, data) = parse(&s).unwrap();
        assert_eq!(data.len(), 6, "one stereo frame = 6 bytes");
    }

    #[test]
    fn rejects_mismatched_rates() {
        let l = mono_wav(&[[1, 1, 1]], 44_100);
        let r = mono_wav(&[[1, 1, 1]], 48_000);
        assert!(interleave_stereo(&l, &r).is_err());
    }
}
