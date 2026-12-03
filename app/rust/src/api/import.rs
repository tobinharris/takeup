//! Reference / backing-track import.
//!
//! Decode a dropped audio file, resample it to the song's native rate, convert
//! to 24-bit mono per target channel, and hand the raw PCM to `tascam_core`'s
//! reversible `ImportTracks` command (via the shared undo stack in `rename`).
//!
//! The device write itself — template splice, lock dance, undo — lives in the
//! core; this module is only decode + sample-rate/format conversion.

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use tascam_core::device::{detect_profile_for_song, TrackLayout};
use tascam_core::fs::{join, RealFs};
use tascam_core::scan::scan_song_with;

/// Hard ceiling on an imported track's length, so a stray huge file can't fill
/// the card. 20 minutes at 44.1k/24-bit mono ≈ 159 MB per channel.
const MAX_IMPORT_SECS: u32 = 20 * 60;

/// OP-1 Field tapes are 44.1 kHz; imports resample to this. We don't read a slot
/// to discover the rate (see `prepare_import`). Mirrors the core's own constant.
const OP1_FIELD_RATE: u32 = 44_100;

/// Decode an audio file into planar per-channel f32 samples + its sample rate.
/// Keeps channels separate (unlike the engine's mono-fold decoder) so a stereo
/// file can be split across two track slots.
fn decode_planar(path: &str) -> Result<(Vec<Vec<f32>>, u32), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = std::path::Path::new(path).extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("not a readable audio file: {e}"))?;
    let mut format = probed.format;
    let track = format.default_track().ok_or("no audio track")?;
    let track_id = track.id;
    let channels = track
        .codec_params
        .channels
        .map(|c| c.count())
        .unwrap_or(1)
        .max(1);
    let rate = track.codec_params.sample_rate.unwrap_or(44_100);
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("decoder: {e}"))?;

    let mut planar: Vec<Vec<f32>> = vec![Vec::new(); channels];
    let mut buf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(_) => break,
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                if buf.is_none() {
                    let spec = *decoded.spec();
                    let cap = decoded.capacity() as u64;
                    buf = Some(SampleBuffer::<f32>::new(cap, spec));
                }
                let sb = buf.as_mut().unwrap();
                sb.copy_interleaved_ref(decoded);
                for frame in sb.samples().chunks(channels) {
                    for (ch, s) in frame.iter().enumerate() {
                        planar[ch].push(*s);
                    }
                }
            }
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(_) => break,
        }
    }
    if planar.iter().all(|c| c.is_empty()) {
        return Err("file contained no audio".into());
    }
    Ok((planar, rate))
}

/// Linear-interpolating resample (same scheme as the engine's playback interp).
fn resample(src: &[f32], from: u32, to: u32) -> Vec<f32> {
    if src.is_empty() || from == to || from == 0 || to == 0 {
        return src.to_vec();
    }
    let ratio = to as f64 / from as f64;
    let n = ((src.len() as f64) * ratio).round() as usize;
    let last = src.len() - 1;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let pos = i as f64 / ratio;
        let i0 = pos.floor() as usize;
        let frac = (pos - i0 as f64) as f32;
        let a = src[i0.min(last)];
        let b = src[(i0 + 1).min(last)];
        out.push(a + (b - a) * frac);
    }
    out
}

/// Fold several planar channels down to one (average).
fn mono_fold(planar: &[Vec<f32>]) -> Vec<f32> {
    if planar.len() == 1 {
        return planar[0].clone();
    }
    let frames = planar.iter().map(|c| c.len()).max().unwrap_or(0);
    let n = planar.len() as f32;
    (0..frames)
        .map(|i| planar.iter().map(|c| c.get(i).copied().unwrap_or(0.0)).sum::<f32>() / n)
        .collect()
}

/// Encode f32 samples as 24-bit little-endian PCM bytes, capped to `max_secs`.
fn to_pcm24(samples: &[f32], rate: u32, max_secs: u32) -> Vec<u8> {
    let cap = (rate as usize) * (max_secs as usize);
    let n = samples.len().min(cap.max(1));
    let mut out = Vec::with_capacity(n * 3);
    for &x in &samples[..n] {
        let v = (x.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
        out.push((v & 0xFF) as u8);
        out.push(((v >> 8) & 0xFF) as u8);
        out.push(((v >> 16) & 0xFF) as u8);
    }
    out
}

/// Encode two f32 channels as interleaved 32-bit little-endian **integer** stereo
/// PCM (L,R,L,R…), capped to `max_secs` — the OP-1 Field's on-disk track format
/// (PCM format 1, 2ch, 32-bit). Shorter channels are zero-padded to the longer.
fn to_pcm32_stereo(left: &[f32], right: &[f32], rate: u32, max_secs: u32) -> Vec<u8> {
    let cap = (rate as usize) * (max_secs as usize);
    let frames = left.len().max(right.len()).min(cap.max(1));
    let mut out = Vec::with_capacity(frames * 8);
    let enc = |x: f32| -> [u8; 4] {
        // Full-scale 32-bit: round in f64 so values near ±1.0 don't overflow i32.
        let v = (x.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0).round() as i32;
        v.to_le_bytes()
    };
    for i in 0..frames {
        out.extend_from_slice(&enc(left.get(i).copied().unwrap_or(0.0)));
        out.extend_from_slice(&enc(right.get(i).copied().unwrap_or(0.0)));
    }
    out
}

/// Encode two f32 channels as interleaved 24-bit little-endian stereo PCM
/// (L,R,L,R…), capped to `max_secs`. 6 bytes/frame. Used for the "prepare for
/// Field Kit" hand-off file — 24-bit is universally accepted by Field Kit's
/// importer (which down-converts to the tape's 16-bit anyway).
fn to_pcm24_stereo(left: &[f32], right: &[f32], rate: u32, max_secs: u32) -> Vec<u8> {
    let cap = (rate as usize) * (max_secs as usize);
    let frames = left.len().max(right.len()).min(cap.max(1));
    let mut out = Vec::with_capacity(frames * 6);
    let mut push = |x: f32| {
        let v = (x.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
        out.push((v & 0xFF) as u8);
        out.push(((v >> 8) & 0xFF) as u8);
        out.push(((v >> 16) & 0xFF) as u8);
    };
    for i in 0..frames {
        push(left.get(i).copied().unwrap_or(0.0));
        push(right.get(i).copied().unwrap_or(0.0));
    }
    out
}

/// Wrap raw PCM in a canonical `RIFF`/`WAVE`/`fmt `(16)/`data` integer-PCM WAV.
fn wav_file(rate: u32, bits: u16, channels: u16, pcm: &[u8]) -> Vec<u8> {
    let block_align = (bits / 8) * channels;
    let byte_rate = rate * block_align as u32;
    let mut fmt = Vec::with_capacity(16);
    fmt.extend_from_slice(&1u16.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&byte_rate.to_le_bytes());
    fmt.extend_from_slice(&block_align.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());
    let mut body = Vec::with_capacity(12 + fmt.len() + 8 + pcm.len());
    body.extend_from_slice(b"WAVE");
    body.extend_from_slice(b"fmt ");
    body.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    body.extend_from_slice(&fmt);
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    body.extend_from_slice(pcm);
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Decode `src_path`, resample to 44.1k, and build a complete **24-bit stereo**
/// WAV ready to import into an OP-1 Field tape via Field Kit (mono source → both
/// sides; stereo → L/R). Returns the full file bytes.
pub(crate) fn prepare_stereo_wav(src_path: &str) -> Result<Vec<u8>, String> {
    let (planar, src_rate) = decode_planar(src_path)?;
    let left = resample(&planar[0], src_rate, OP1_FIELD_RATE);
    let right = if planar.len() == 1 {
        left.clone()
    } else {
        resample(&planar[1], src_rate, OP1_FIELD_RATE)
    };
    let pcm = to_pcm24_stereo(&left, &right, OP1_FIELD_RATE, MAX_IMPORT_SECS);
    Ok(wav_file(OP1_FIELD_RATE, 24, 2, &pcm))
}

/// The sample rate the song's tracks use (read from the first target slot's
/// `fmt ` chunk). The Model writes 44.1k, but we match whatever is on disk so
/// the imported audio plays back at the right speed.
fn song_rate(folder: &str, trs: &[u8]) -> Result<u32, String> {
    // Scan under the folder's own device profile (OP-1 Field `track_N.wav` is
    // invisible to the Tascam-only `scan_song`), matching the core import path.
    let profile = detect_profile_for_song(&RealFs, folder).unwrap_or(&tascam_core::device::TASCAM);
    let song = scan_song_with(&RealFs, folder, profile).map_err(|e| e.to_string())?;
    let tr = *trs.first().ok_or("no target channel")?;
    let t = song
        .tracks
        .iter()
        .find(|t| t.tr == tr)
        .ok_or_else(|| format!("no track slot TR{tr:02}"))?;
    let bytes = std::fs::read(join(folder, &t.file_name)).map_err(|e| e.to_string())?;
    wav_rate(&bytes).ok_or_else(|| "could not read the song's sample rate".into())
}

/// Read the sample rate from a RIFF/WAVE file's `fmt ` chunk.
fn wav_rate(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut i = 12usize;
    while i + 8 <= bytes.len() {
        let id = &bytes[i..i + 4];
        let size = u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]])
            as usize;
        let body = i + 8;
        if id == b"fmt " && body + 8 <= bytes.len() {
            return Some(u32::from_le_bytes([
                bytes[body + 4],
                bytes[body + 5],
                bytes[body + 6],
                bytes[body + 7],
            ]));
        }
        i = body + size + (size & 1);
    }
    None
}

/// Decode `src_path`, resample to the song's rate, and produce `(tr, PCM)` items
/// ready for `tascam_core`'s `ImportTracks` command, encoded in the target
/// device's on-disk track format. The shape depends on the device's
/// [`TrackLayout`] (detected from `folder`), not just the target count:
///
/// - **Mono tracks** (Tascam Model): one 24-bit LE mono item per target slot —
///   one target folds the file to mono; two targets split L→`trs[0]`, R→`trs[1]`
///   (a mono source is duplicated to both).
/// - **Stereo-pair tracks** (OP-1 Field): a single target `tr` is one interleaved
///   32-bit LE stereo file — a stereo source maps L/R, a mono source duplicates
///   to both sides.
pub(crate) fn prepare_import(
    src_path: &str,
    folder: &str,
    trs: &[u8],
) -> Result<Vec<(u8, Vec<u8>)>, String> {
    if trs.is_empty() || trs.len() > 2 {
        return Err("import targets one or two channels".into());
    }
    let (planar, src_rate) = decode_planar(src_path)?;

    let layout = detect_profile_for_song(&RealFs, folder).map(|p| p.layout());
    if let Some(TrackLayout::StereoPairs { .. }) = layout {
        // One interleaved 32-bit stereo file per target slot, at the device's
        // native 44.1k. We deliberately DON'T read the slot to discover the rate
        // (OP-1 Field tapes are always 44.1k, and the Field Kit mount can ENOENT
        // when opening an empty placeholder) — the core synthesises the WAV.
        let dst_rate = OP1_FIELD_RATE;
        let left = resample(&planar[0], src_rate, dst_rate);
        let right = if planar.len() == 1 {
            left.clone() // mono source → both sides
        } else {
            resample(&planar[1], src_rate, dst_rate)
        };
        let pcm = to_pcm32_stereo(&left, &right, dst_rate, MAX_IMPORT_SECS);
        return Ok(trs.iter().map(|&tr| (tr, pcm.clone())).collect());
    }

    // Mono tracks (Tascam SD card): 24-bit LE mono, one item per slot. The slot
    // read here is reliable on the card, so match its native rate.
    let dst_rate = song_rate(folder, trs)?;
    let channel_for = |i: usize| -> Vec<f32> {
        if trs.len() == 1 {
            mono_fold(&planar)
        } else if planar.len() == 1 {
            planar[0].clone() // mono source → both sides
        } else {
            planar[i.min(planar.len() - 1)].clone()
        }
    };

    let mut items = Vec::with_capacity(trs.len());
    for (i, &tr) in trs.iter().enumerate() {
        let resampled = resample(&channel_for(i), src_rate, dst_rate);
        let pcm = to_pcm24(&resampled, dst_rate, MAX_IMPORT_SECS);
        items.push((tr, pcm));
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_up_and_down_changes_length_by_ratio() {
        let src: Vec<f32> = (0..100).map(|i| i as f32 / 100.0).collect();
        assert_eq!(resample(&src, 44_100, 44_100).len(), 100);
        assert_eq!(resample(&src, 22_050, 44_100).len(), 200); // 2× up
        assert_eq!(resample(&src, 44_100, 22_050).len(), 50); // 2× down
    }

    #[test]
    fn pcm24_is_three_bytes_per_sample_and_caps() {
        let s = vec![0.0f32; 10];
        assert_eq!(to_pcm24(&s, 44_100, 20 * 60).len(), 30);
        // cap: 1 second at 10 Hz = 10 samples max.
        let long = vec![0.5f32; 100];
        assert_eq!(to_pcm24(&long, 10, 1).len(), 30);
    }

    #[test]
    fn pcm32_stereo_is_eight_bytes_per_frame_and_interleaves() {
        // Two frames: L=[full+, 0], R=[0, full-]. 8 bytes/frame.
        let left = vec![1.0f32, 0.0];
        let right = vec![0.0f32, -1.0];
        let out = to_pcm32_stereo(&left, &right, 44_100, 20 * 60);
        assert_eq!(out.len(), 2 * 8, "two stereo frames, 8 bytes each");
        // Frame 0: L = +full-scale i32, R = 0.
        assert_eq!(&out[0..4], &2_147_483_647i32.to_le_bytes());
        assert_eq!(&out[4..8], &0i32.to_le_bytes());
        // Frame 1: L = 0, R = -full-scale.
        assert_eq!(&out[8..12], &0i32.to_le_bytes());
        assert_eq!(&out[12..16], &(-2_147_483_647i32).to_le_bytes());
    }

    #[test]
    fn pcm32_stereo_pads_and_caps() {
        // Shorter channel is zero-padded to the longer.
        let out = to_pcm32_stereo(&[0.5, 0.5, 0.5], &[0.5], 44_100, 20 * 60);
        assert_eq!(out.len(), 3 * 8);
        // Cap: 1 second at 10 Hz = 10 frames max → 80 bytes.
        let long = vec![0.25f32; 100];
        assert_eq!(to_pcm32_stereo(&long, &long, 10, 1).len(), 10 * 8);
    }

    #[test]
    fn prepare_stereo_wav_builds_a_decodable_24bit_stereo_file() {
        let root = std::env::temp_dir().join(format!("tascam_prep_{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let src = root.join("drop.wav");
        std::fs::write(&src, mono16_wav(22_050, 400)).unwrap(); // 22.05k mono source

        let bytes = prepare_stereo_wav(&src.to_string_lossy()).unwrap();
        // Valid RIFF/WAVE 24-bit stereo at 44.1k.
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(wav_rate(&bytes), Some(44_100));

        // Round-trips through the engine's decoder as stereo (mono → both sides).
        let out = root.join("prepared.wav");
        std::fs::write(&out, &bytes).unwrap();
        let (planar, rate) = decode_planar(&out.to_string_lossy()).unwrap();
        assert_eq!(planar.len(), 2, "prepared file is stereo");
        assert_eq!(rate, 44_100);
        assert_eq!(planar[0], planar[1], "mono source duplicated to both sides");

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn mono_fold_averages_channels() {
        let planar = vec![vec![1.0, 1.0], vec![-1.0, 3.0]];
        assert_eq!(mono_fold(&planar), vec![0.0, 2.0]);
    }

    #[test]
    fn wav_rate_reads_fmt() {
        // RIFF/WAVE + fmt(16) with rate 48000.
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(b"WAVE");
        b.extend_from_slice(b"fmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&48_000u32.to_le_bytes());
        b.extend_from_slice(&[0u8; 8]);
        assert_eq!(wav_rate(&b), Some(48_000));
    }

    // ---- end-to-end: import onto an OP-1 Field tape, decode what we wrote ----

    /// A minimal 16-bit mono PCM WAV at `rate` with `frames` ascending samples —
    /// a stand-in for a dropped source file that symphonia can decode.
    fn mono16_wav(rate: u32, frames: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            data.extend_from_slice(&((i as i16).wrapping_mul(256)).to_le_bytes());
        }
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&1u16.to_le_bytes()); // PCM
        fmt.extend_from_slice(&1u16.to_le_bytes()); // mono
        fmt.extend_from_slice(&rate.to_le_bytes());
        fmt.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
        fmt.extend_from_slice(&2u16.to_le_bytes()); // block align
        fmt.extend_from_slice(&16u16.to_le_bytes()); // bits
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        body.extend_from_slice(&fmt);
        body.extend_from_slice(b"data");
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&data);
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// A 44-byte OP-1 Field placeholder track: 32-bit/stereo/44.1k, empty data.
    fn op1_placeholder() -> Vec<u8> {
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&1u16.to_le_bytes());
        fmt.extend_from_slice(&2u16.to_le_bytes());
        fmt.extend_from_slice(&44_100u32.to_le_bytes());
        fmt.extend_from_slice(&352_800u32.to_le_bytes());
        fmt.extend_from_slice(&8u16.to_le_bytes());
        fmt.extend_from_slice(&32u16.to_le_bytes());
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        body.extend_from_slice(&fmt);
        body.extend_from_slice(b"data");
        body.extend_from_slice(&0u32.to_le_bytes());
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// `prepare_import` on an OP-1 Field tape turns a mono source into one 32-bit
    /// stereo item, and splicing it into `track_N.wav` yields a slot that decodes
    /// back as a 2-channel 44.1k file — i.e. it plays in our mixer (same symphonia
    /// decoder) with the mono source duplicated to both sides. Uses a real temp
    /// dir, not the card. (Production routes the OP-1 Field drop through
    /// `prepare_stereo_wav` for a Field Kit hand-off, since the device mount is
    /// read-only; this exercises the shared decode/resample/splice path.)
    #[test]
    fn op1_field_prepare_and_splice_yields_a_playable_stereo_slot() {
        use tascam_core::command::{Command, ImportTracks};
        use tascam_core::fs::RealFs;

        let root = std::env::temp_dir().join(format!("tascam_op1_import_{}", std::process::id()));
        let tape = root.join("tapes").join("song");
        std::fs::create_dir_all(&tape).unwrap();
        std::fs::create_dir_all(root.join("synth")).unwrap(); // detection marker
        for n in 1..=4u8 {
            std::fs::write(tape.join(format!("track_{n}.wav")), op1_placeholder()).unwrap();
        }
        let src = root.join("drop.wav");
        std::fs::write(&src, mono16_wav(22_050, 500)).unwrap(); // 22.05k → resampled to 44.1k

        let folder = tape.to_string_lossy().to_string();
        let items = prepare_import(&src.to_string_lossy(), &folder, &[3]).unwrap();
        assert_eq!(items.len(), 1, "one stereo file for the single OP-1F target");
        assert_eq!(items[0].0, 3);
        assert_eq!(items[0].1.len() % 8, 0, "whole 32-bit stereo frames");

        ImportTracks::new(folder.clone(), items)
            .with_relock(false)
            .apply(&RealFs)
            .unwrap();

        // Decode the written slot with the engine's decoder: stereo, 44.1k.
        let slot = tape.join("track_3.wav");
        let (planar, rate) = decode_planar(&slot.to_string_lossy()).unwrap();
        assert_eq!(planar.len(), 2, "written slot is stereo");
        assert_eq!(rate, 44_100, "at the tape's 44.1k rate");
        assert!(!planar[0].is_empty(), "has audio");
        assert_eq!(planar[0], planar[1], "mono source duplicated to both sides");

        std::fs::remove_dir_all(&root).ok();
    }
}
