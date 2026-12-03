//! Real-time playback mixer (`tascam_audio`).
//!
//! Decodes a song's (locally cached) mono tracks into memory with symphonia,
//! then mixes them live in a cpal output callback: per-strip gain, pan,
//! mute/solo, and a master, summed to stereo at the device's sample rate with
//! linear-interpolated resampling. Control is lock-free — Dart pushes parameter
//! changes through atomics the audio thread reads each frame — so faders and pan
//! move the sound at the playhead with no re-render.
//!
//! The strip layout is device-driven (`DeviceProfile::console_strips`): Tascam
//! is TR01–06 mono + 7/8 + 9/10 (TR11/12 are the recorded master, not strips);
//! OP-1 Field is 4 stereo strips (one interleaved `track_n.wav` each). Strip
//! indices match `MixerState.strips` on the Dart side, both built from the same
//! spec (see `song_layout`).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use flutter_rust_bridge::frb;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use std::io::Write;
use std::path::PathBuf;

use tascam_core::device::{detect_profile_for_song, TASCAM};
use tascam_core::fs::{join, RealFs};
use tascam_core::model::TrackKind;
use tascam_core::scan::{scan_song, scan_song_with};

use crate::api::settings::fingerprint_of;

const MAX_STRIPS: usize = 8;
const UNITY: f32 = 0.78; // matches Dart's kUnityGain (fader position for ~0 dB)

// Channel EQ, modelled on the Model 12's 3-band: LOW shelf, swept MID peak,
// HIGH shelf, each ±12 dB. Knob values arrive normalized (shelves/amount
// -1..1, mid-freq 0..1) and are mapped to RBJ biquad coefficients per buffer.
const EQ_MAX_DB: f32 = 15.0;
const EQ_LOW_HZ: f32 = 80.0;
const EQ_HIGH_HZ: f32 = 10_000.0; // default high-shelf corner (Hz; UI also offers 7 k)
const EQ_MID_Q: f32 = 0.9; // broad, musical mid bell
const EQ_MID_NARROW_Q: f32 = 3.5; // notch-like mid for surgical cuts
const EQ_MID_LO_HZ: f32 = 100.0;
const EQ_MID_MID_HZ: f32 = 600.0; // centre of the sweep (knob detent)
const EQ_MID_HI_HZ: f32 = 8_000.0;

/// Map the mid-sweep knob (0..1) to Hz: 100 ← 600 (centre) → 8 k, log on each
/// half so the knob's detent sits at 600 Hz like the Model 12.
fn mid_hz(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.5 {
        EQ_MID_LO_HZ * (EQ_MID_MID_HZ / EQ_MID_LO_HZ).powf(v / 0.5)
    } else {
        EQ_MID_MID_HZ * (EQ_MID_HI_HZ / EQ_MID_MID_HZ).powf((v - 0.5) / 0.5)
    }
}

/// Normalized biquad coefficients (a0 == 1).
#[frb(ignore)]
#[derive(Clone, Copy)]
struct Coeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

/// One biquad section's state (transposed direct form II).
#[frb(ignore)]
#[derive(Clone, Copy, Default)]
struct Biquad {
    z1: f32,
    z2: f32,
}

impl Biquad {
    #[inline]
    fn process(&mut self, x: f32, c: &Coeffs) -> f32 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }
}

/// Per-strip EQ filter state: 4 bands (low shelf, mid-wide bell, mid-narrow
/// notch, high shelf) for up to 2 channels.
#[frb(ignore)]
#[derive(Clone, Copy, Default)]
struct StripEq {
    state: [[Biquad; 4]; 2], // [channel][band]
}

impl StripEq {
    /// Run one channel's sample through the 4 bands in series.
    #[inline]
    fn run(&mut self, ch: usize, x: f32, co: &[Coeffs; 4]) -> f32 {
        let s = &mut self.state[ch];
        let y = s[0].process(x, &co[0]);
        let y = s[1].process(y, &co[1]);
        let y = s[2].process(y, &co[2]);
        s[3].process(y, &co[3])
    }
}

// One-knob channel compressor with two selectable voices (the knob lowers the
// threshold; a stereo strip is stereo-linked). The LED picks the character:
//  • FAST — 1176-style FET peak-catcher: near-instant attack, quick release, a
//    high ratio and a touch of drive for punch and harmonic colour.
//  • SLOW — LA-2A-style optical leveller: gentle attack, long release and a low
//    ratio for smooth, program-dependent level-smoothing with soft warmth.
const COMP_RANGE_DB: f32 = 30.0; // knob 0..1 → threshold 0 … −30 dBFS
// Level-matched auto makeup: instead of a static estimate, the makeup tracks the
// *actual* average gain reduction (a slow running mean of the reduction gain) and
// restores exactly that, so output loudness ≈ input and A/B is honest. The knob
// then changes dynamics/character, not perceived level.
const COMP_MAKEUP_AVG_S: f32 = 1.5; // time constant of the reduction-gain average
const COMP_MAKEUP_MAX: f32 = 8.0; // cap the restored gain at +18 dB (safety)

const COMP_FAST_ATTACK_S: f32 = 0.0003; // ~0.3 ms
const COMP_FAST_RELEASE_S: f32 = 0.08;
const COMP_FAST_RATIO: f32 = 8.0;
const COMP_FAST_DRIVE: f32 = 0.12; // odd-harmonic punch
const COMP_FAST_KNEE_DB: f32 = 0.0; // hard FET knee — grab peaks decisively

const COMP_SLOW_ATTACK_S: f32 = 0.015; // 15 ms
// Dual-stage optical release (LA-2A T4 cell): a fast initial recovery plus a
// long tail. Two parallel release envelopes (60 ms ∥ 1000 ms), averaged, give
// the program-dependent recovery that stops the comp pumping on bleed.
const COMP_SLOW_RELEASE_FAST_S: f32 = 0.06; // 60 ms — initial recovery (~half)
const COMP_SLOW_RELEASE_SLOW_S: f32 = 1.0; // 1000 ms — slow tail (~half)
const COMP_SLOW_RATIO: f32 = 3.0;
const COMP_SLOW_DRIVE: f32 = 0.06; // gentle warmth
const COMP_SLOW_KNEE_DB: f32 = 8.0; // soft optical knee — gradual onset

// Sidechain (detector) high-pass. Without it the detector is broadband, so the
// loudest band — almost always the lows (kick, bass, instrument body) — controls
// the compressor and ducks the *whole* strip, highs included, on every low hit:
// the mix goes dull and pumps. High-passing only the detector signal (the audio
// path stays full-band) stops the lows from driving gain reduction, keeping the
// highs up while the comp still catches the mids/transients.
const COMP_SC_HPF_HZ: f32 = 100.0;

/// A strip's compressor settings for the current buffer (None = bypassed).
#[frb(ignore)]
#[derive(Clone, Copy)]
struct CompSet {
    thresh: f32,   // linear threshold
    mk_coef: f32,  // one-pole coefficient for the reduction-gain running mean
    ratio: f32,    // compression ratio (voice-dependent)
    atk: f32,      // envelope attack coefficient
    rel: f32,      // envelope release coefficient (fast, or the only one)
    rel2: f32,     // second (slow) release coefficient — used by the dual stage
    knee: f32,     // soft-knee width in dB (0 = hard knee)
    drive: f32,    // soft-saturation amount (voice colour × knob)
}

/// Peak-following gain reduction (linear) with an optional soft knee. `env` and
/// `thresh` are linear amplitudes; `knee_db` is the knee width in dB (0 = hard,
/// decisive corner — the FET/1176 character; wide = gradual, optical/LA-2A).
#[inline]
fn comp_gain_knee(env: f32, thresh: f32, ratio: f32, knee_db: f32) -> f32 {
    if env <= 0.0 {
        return 1.0;
    }
    let slope = 1.0 / ratio - 1.0; // ≤ 0: dB of gain change per dB over threshold
    if knee_db <= 0.0 {
        // Hard knee — cheap power-law: unity at threshold, soft above.
        if env <= thresh {
            1.0
        } else {
            (env / thresh).powf(slope)
        }
    } else {
        // Soft knee: a quadratic spline across ±knee/2 around the threshold, so
        // gain reduction eases in gradually (the T4 optical-cell onset).
        let x_db = 20.0 * env.log10();
        let t_db = 20.0 * thresh.log10();
        let over = x_db - t_db;
        let half = knee_db * 0.5;
        let gr_db = if over <= -half {
            0.0
        } else if over >= half {
            slope * over
        } else {
            let a = over + half; // 0..knee
            slope * a * a / (2.0 * knee_db)
        };
        10f32.powf(gr_db / 20.0)
    }
}

/// Gentle soft-saturation blending toward tanh by `drive` (0 = clean). Adds the
/// small odd-harmonic colour that distinguishes the two compressor voices.
#[inline]
fn soft_sat(x: f32, drive: f32) -> f32 {
    if drive <= 0.0 {
        x
    } else {
        x + drive * (x.tanh() - x)
    }
}

/// Level-matched makeup from the running mean of the reduction gain: restore the
/// gain that was actually taken away (1/mean), capped for safety. `mk` is the
/// slow average of the reduction gain (≤ 1), so quiet material that rarely
/// crosses the threshold gets little makeup and the strip does not jump louder.
#[inline]
fn auto_makeup(mk: f32) -> f32 {
    (1.0 / mk.max(1.0e-4)).min(COMP_MAKEUP_MAX)
}

/// Advance one compressor stage's detector envelope and return its linear gain
/// (reduction × level-matched makeup). `detector` is the stage input's rectified
/// level; `mk` carries the running mean of the reduction gain. Single
/// attack/release one-pole — used by the FAST (1176) stage.
#[inline]
fn comp_gain_stage(detector: f32, env: &mut f32, mk: &mut f32, cs: &CompSet) -> f32 {
    *env = if detector > *env {
        cs.atk * *env + (1.0 - cs.atk) * detector
    } else {
        cs.rel * *env + (1.0 - cs.rel) * detector
    };
    let gr = comp_gain_knee(*env, cs.thresh, cs.ratio, cs.knee); // reduction, ≤ 1
    *mk = cs.mk_coef * *mk + (1.0 - cs.mk_coef) * gr;
    gr * auto_makeup(*mk)
}

/// Advance a dual-release optical stage (the LA-2A/SLOW voice). Two release
/// envelopes share the attack but recover at different rates (fast ∥ slow);
/// averaging them yields the T4 cell's fast-initial-then-slow-tail recovery,
/// which keeps the comp from pumping on sustained bleed. On attack both envelopes
/// track the detector so the onset is immediate.
#[inline]
fn comp_gain_stage_dual(
    detector: f32,
    env_a: &mut f32,
    env_b: &mut f32,
    mk: &mut f32,
    cs: &CompSet,
) -> f32 {
    *env_a = if detector > *env_a {
        cs.atk * *env_a + (1.0 - cs.atk) * detector
    } else {
        cs.rel * *env_a + (1.0 - cs.rel) * detector
    };
    *env_b = if detector > *env_b {
        cs.atk * *env_b + (1.0 - cs.atk) * detector
    } else {
        cs.rel2 * *env_b + (1.0 - cs.rel2) * detector
    };
    let env = 0.5 * (*env_a + *env_b);
    let gr = comp_gain_knee(env, cs.thresh, cs.ratio, cs.knee); // reduction, ≤ 1
    *mk = cs.mk_coef * *mk + (1.0 - cs.mk_coef) * gr;
    gr * auto_makeup(*mk)
}

/// Build a compressor stage from a knob amount and its (voice-fixed) timing.
/// `release2` is the second (slow) release for the optical dual stage — pass the
/// same value as `release` for a single-release stage; `knee_db` is the soft-knee
/// width. `None` when the amount is negligible (stage bypassed).
#[allow(clippy::too_many_arguments)]
fn comp_set_for(
    k: f32,
    fs: f32,
    attack: f32,
    release: f32,
    release2: f32,
    ratio: f32,
    knee_db: f32,
    drive: f32,
) -> Option<CompSet> {
    if k < 0.005 {
        return None;
    }
    let thresh = 10f32.powf(-k * COMP_RANGE_DB / 20.0);
    Some(CompSet {
        thresh,
        mk_coef: (-1.0 / (fs * COMP_MAKEUP_AVG_S)).exp(),
        ratio,
        atk: (-1.0 / (fs * attack)).exp(),
        rel: (-1.0 / (fs * release)).exp(),
        rel2: (-1.0 / (fs * release2)).exp(),
        knee: knee_db,
        drive: drive * k,
    })
}

/// Per-strip audio-thread DSP state: EQ filters + compressor envelopes + the
/// level-matched makeup averages.
#[frb(ignore)]
#[derive(Clone, Copy)]
struct StripDsp {
    eq: StripEq,
    env_fast: f32, // FAST compressor detector envelope (linear)
    env_slow_a: f32, // SLOW stage detector envelope — fast release (linear)
    env_slow_b: f32, // SLOW stage detector envelope — slow release (linear)
    mk_fast: f32, // FAST stage: running mean of the reduction gain (1 = none)
    mk_slow: f32, // SLOW stage: running mean of the reduction gain (1 = none)
    sc_fast: [Biquad; 2], // sidechain detector HPF state — FAST stage, per channel
    sc_slow: [Biquad; 2], // sidechain detector HPF state — SLOW stage, per channel
}

impl Default for StripDsp {
    fn default() -> Self {
        // The makeup averages start at unity so an engaging compressor ramps its
        // makeup up from "no boost" rather than dividing by zero.
        StripDsp {
            eq: StripEq::default(),
            env_fast: 0.0,
            env_slow_a: 0.0,
            env_slow_b: 0.0,
            mk_fast: 1.0,
            mk_slow: 1.0,
            sc_fast: [Biquad::default(); 2],
            sc_slow: [Biquad::default(); 2],
        }
    }
}

// Master preview chain: an auto monitor gain (per song, so quiet "to the line"
// recordings come up to a usable level) plus a user LOUDNESS control, feeding a
// brickwall limiter. The auto gain peak-normalises the default mix to just under
// the ceiling — clean, essentially no limiting on its own. LOUDNESS then adds
// makeup drive on top, pushing the mix into the limiter for commercial density;
// the limiter keeps it clean until switched off.
const LIM_CEILING: f32 = 0.9; // ≈ −0.9 dBFS output ceiling
const LIM_ATTACK_S: f32 = 0.001; // 1 ms gain-reduction attack
const LIM_RELEASE_S: f32 = 0.100; // 100 ms release
const MON_CLEAN_PEAK: f32 = 0.85; // peak target at LOUDNESS=clean (~no limiting)
const MON_MAX: f32 = 8.0; // cap the auto boost (+18 dB) to protect noisy files
const LOUD_MAX_DB: f32 = 18.0; // extra drive into the limiter at LOUDNESS=max

/// Stereo-linked master peak limiter state (persists across callbacks).
#[frb(ignore)]
#[derive(Clone, Copy)]
struct Limiter {
    gain: f32, // current gain reduction (1.0 = none)
}

impl Default for Limiter {
    fn default() -> Self {
        Limiter { gain: 1.0 }
    }
}

#[inline]
fn normalize(b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) -> Coeffs {
    Coeffs { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 }
}

/// RBJ low-shelf (slope S = 1).
fn low_shelf(fs: f32, f0: f32, gain_db: f32) -> Coeffs {
    let a = 10f32.powf(gain_db / 40.0);
    let w0 = 2.0 * std::f32::consts::PI * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let beta = 2.0 * a.sqrt() * (sn / 2.0 * std::f32::consts::SQRT_2);
    normalize(
        a * ((a + 1.0) - (a - 1.0) * cs + beta),
        2.0 * a * ((a - 1.0) - (a + 1.0) * cs),
        a * ((a + 1.0) - (a - 1.0) * cs - beta),
        (a + 1.0) + (a - 1.0) * cs + beta,
        -2.0 * ((a - 1.0) + (a + 1.0) * cs),
        (a + 1.0) + (a - 1.0) * cs - beta,
    )
}

/// RBJ high-shelf (slope S = 1).
fn high_shelf(fs: f32, f0: f32, gain_db: f32) -> Coeffs {
    let a = 10f32.powf(gain_db / 40.0);
    let w0 = 2.0 * std::f32::consts::PI * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let beta = 2.0 * a.sqrt() * (sn / 2.0 * std::f32::consts::SQRT_2);
    normalize(
        a * ((a + 1.0) + (a - 1.0) * cs + beta),
        -2.0 * a * ((a - 1.0) + (a + 1.0) * cs),
        a * ((a + 1.0) + (a - 1.0) * cs - beta),
        (a + 1.0) - (a - 1.0) * cs + beta,
        2.0 * ((a - 1.0) - (a + 1.0) * cs),
        (a + 1.0) - (a - 1.0) * cs - beta,
    )
}

/// RBJ peaking EQ.
fn peaking(fs: f32, f0: f32, gain_db: f32, q: f32) -> Coeffs {
    let a = 10f32.powf(gain_db / 40.0);
    let w0 = 2.0 * std::f32::consts::PI * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let alpha = sn / (2.0 * q);
    normalize(
        1.0 + alpha * a,
        -2.0 * cs,
        1.0 - alpha * a,
        1.0 + alpha / a,
        -2.0 * cs,
        1.0 - alpha / a,
    )
}

/// RBJ high-pass (Q).
fn high_pass(fs: f32, f0: f32, q: f32) -> Coeffs {
    let w0 = 2.0 * std::f32::consts::PI * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let alpha = sn / (2.0 * q);
    normalize(
        (1.0 + cs) / 2.0,
        -(1.0 + cs),
        (1.0 + cs) / 2.0,
        1.0 + alpha,
        -2.0 * cs,
        1.0 - alpha,
    )
}

/// RBJ low-pass (Q).
fn low_pass(fs: f32, f0: f32, q: f32) -> Coeffs {
    let w0 = 2.0 * std::f32::consts::PI * f0 / fs;
    let (sn, cs) = w0.sin_cos();
    let alpha = sn / (2.0 * q);
    normalize(
        (1.0 - cs) / 2.0,
        1.0 - cs,
        (1.0 - cs) / 2.0,
        1.0 + alpha,
        -2.0 * cs,
        1.0 - alpha,
    )
}

/// Build a strip's 3 band coefficients from normalized knob values, or `None`
/// when all bands are flat (so the callback can bypass EQ for that strip).
#[allow(clippy::too_many_arguments)]
fn strip_coeffs(
    fs: f32,
    low: f32,
    low_hz: f32,
    mid_wide_freq: f32,
    mid_wide_amt: f32,
    mid_narrow_freq: f32,
    mid_narrow_amt: f32,
    high_hz: f32,
    high_amt: f32,
) -> Option<[Coeffs; 4]> {
    if low.abs() < 0.01
        && mid_wide_amt.abs() < 0.01
        && mid_narrow_amt.abs() < 0.01
        && high_amt.abs() < 0.01
    {
        return None;
    }
    let nyq = fs * 0.5;
    let lo_f = low_hz.min(nyq * 0.95);
    let mw_f = mid_hz(mid_wide_freq).min(nyq * 0.95);
    let mn_f = mid_hz(mid_narrow_freq).min(nyq * 0.95);
    let hi_f = high_hz.min(nyq * 0.95);
    Some([
        low_shelf(fs, lo_f, low * EQ_MAX_DB),
        peaking(fs, mw_f, mid_wide_amt * EQ_MAX_DB, EQ_MID_Q),
        peaking(fs, mn_f, mid_narrow_amt * EQ_MAX_DB, EQ_MID_NARROW_Q),
        high_shelf(fs, hi_f, high_amt * EQ_MAX_DB),
    ])
}

// ---- Reverb: two morphing per-strip sends --------------------------------
//
// Each strip has a VERB knob feeding whichever of two reverbs its LED selects.
// Teenage-Engineering-style, the *single* knob steps through three voices as it
// turns — each voice owns a zone of the throw, and within a zone only the wet
// level rises (from ~silent), so the whole travel is usable and the long
// "texture" voice stays a quiet wash, never a blast:
//   • ROOM  — instruments: Booth → Studio → Chamber (0.4 → 1.6 s).
//   • VOCAL — voices:      Plate → Hall  → Texture (1.5 → 6 s), band-limited.
// Each is a Schroeder/Freeverb network (8 damped combs + 4 all-passes per
// channel, stereo-spread), mono-in/stereo-out. Because the knob picks the
// voice, the reverbs are per-strip (one ROOM + one VOCAL each) rather than two
// shared buses — cheap for eight strips, and each tail rings out on its own.

// Freeverb tunings (samples @ 44.1 kHz), scaled to the device rate at build.
const COMB_TUNING: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS_TUNING: [usize; 4] = [556, 441, 341, 225];
const REVERB_SPREAD: usize = 23; // right-channel delay offset for stereo width
const ALLPASS_FB: f32 = 0.5;
const REVERB_TARGET: f32 = 1.0; // normalise each voice's tail to ~unity; wet() sets level
// Early-reflection taps (time secs, relative gain), alternating L/R for width.
// Present on every reverb; scaled by the per-voice `er_gain`.
const REVERB_ER: [(f32, f32); 5] =
    [(0.007, 0.8), (0.011, 0.65), (0.017, 0.5), (0.023, 0.4), (0.029, 0.3)];

// Per-voice EQ dips: fixed peaking cuts that shape a voice's return (e.g. the
// texture voice's de-mud at 500 Hz and gentle 10 kHz tame).
const VERB_DIP_LO_HZ: f32 = 500.0;
const VERB_DIP_MID_HZ: f32 = 2_000.0; // texture scoop across ~1.5–2.5 kHz
const VERB_DIP_HI_HZ: f32 = 10_000.0;
const VERB_DIP_Q: f32 = 1.0;
const VERB_DIP_MID_Q: f32 = 2.0; // ~1.5–2.5 kHz band

/// One reverb voice (fixed character). The knob picks a bus's voice by zone;
/// within a zone only the wet level rises (see [`voice_zone`]).
#[frb(ignore)]
#[derive(Clone, Copy)]
struct VoiceParams {
    rt60_s: f32,
    predelay_s: f32,
    damp: f32,
    hpf_hz: f32,
    lpf_hz: f32,
    er_gain: f32,
    dip_lo_db: f32,  // peaking cut at VERB_DIP_LO_HZ (0 = flat)
    dip_mid_db: f32, // peaking cut at VERB_DIP_MID_HZ (0 = flat)
    dip_hi_db: f32,  // peaking cut at VERB_DIP_HI_HZ (0 = flat)
}

// ROOM voices: tight booth → studio room → large chamber.
const ROOM_VOICES: [VoiceParams; 3] = [
    VoiceParams { rt60_s: 0.4, predelay_s: 0.008, damp: 0.15, hpf_hz: 400.0, lpf_hz: 18_000.0, er_gain: 0.9, dip_lo_db: 0.0, dip_mid_db: 0.0, dip_hi_db: 0.0 },
    VoiceParams { rt60_s: 0.8, predelay_s: 0.015, damp: 0.25, hpf_hz: 300.0, lpf_hz: 16_000.0, er_gain: 0.6, dip_lo_db: 0.0, dip_mid_db: 0.0, dip_hi_db: 0.0 },
    VoiceParams { rt60_s: 1.6, predelay_s: 0.025, damp: 0.35, hpf_hz: 300.0, lpf_hz: 8_000.0, er_gain: 0.35, dip_lo_db: 0.0, dip_mid_db: 0.0, dip_hi_db: 0.0 },
];
// VOCAL voices: bright plate → lush hall → long diffuse texture. Texture opens
// the top (HPF 200, LPF 15 k) and scoops the mud (−3 dB @500 & @10 k) so its
// long tail reads as an airy wash, not a dark mid-heavy one.
const VOCAL_VOICES: [VoiceParams; 3] = [
    VoiceParams { rt60_s: 1.5, predelay_s: 0.025, damp: 0.30, hpf_hz: 300.0, lpf_hz: 7_000.0, er_gain: 0.0, dip_lo_db: 0.0, dip_mid_db: 0.0, dip_hi_db: 0.0 },
    VoiceParams { rt60_s: 2.5, predelay_s: 0.055, damp: 0.35, hpf_hz: 500.0, lpf_hz: 6_000.0, er_gain: 0.0, dip_lo_db: 0.0, dip_mid_db: 0.0, dip_hi_db: 0.0 },
    VoiceParams { rt60_s: 7.0, predelay_s: 0.090, damp: 0.33, hpf_hz: 200.0, lpf_hz: 15_000.0, er_gain: 0.0, dip_lo_db: -3.0, dip_mid_db: -3.0, dip_hi_db: -3.0 },
];
// Per-voice wet ceiling (the level the knob reaches at the end of that voice's
// zone). Texture is held low so its long tail is ambience, not volume.
const ROOM_MIX: [f32; 3] = [0.085, 0.085, 0.080];
const VOCAL_MIX: [f32; 3] = [0.090, 0.085, 0.050];
// Longest pre-delay across all voices, for sizing the pre-delay buffers.
const REVERB_MAX_PREDELAY_S: f32 = 0.10;

// Knob zone boundaries: each voice owns a slice of the throw. Within a zone the
// wet mix ramps up from ~silent, so entering HALL or TEXTURE resets to a subtle
// level you then dial in (rather than piling onto the previous voice's wetness).
const VERB_Z1: f32 = 0.40; // voice 0 | voice 1
const VERB_Z2: f32 = 0.72; // voice 1 | voice 2

/// Map the knob value to (voice index, in-zone position 0..1).
fn voice_zone(v: f32) -> (usize, f32) {
    let v = v.clamp(0.0, 1.0);
    if v < VERB_Z1 {
        (0, v / VERB_Z1)
    } else if v < VERB_Z2 {
        (1, (v - VERB_Z1) / (VERB_Z2 - VERB_Z1))
    } else {
        (2, (v - VERB_Z2) / (1.0 - VERB_Z2))
    }
}

/// Wet output gain within a zone: ramps 0 → the voice's ceiling, curved so the
/// bottom of each zone has fine control.
#[inline]
fn wet_gain(u: f32, ceiling: f32) -> f32 {
    ceiling * u.clamp(0.0, 1.0).powf(1.4)
}

/// A damped feedback comb filter (one-pole low-pass in the loop = Freeverb).
#[frb(ignore)]
struct Comb {
    buf: Vec<f32>,
    idx: usize,
    filt: f32,
    fb: f32,
    damp: f32,
}

impl Comb {
    fn new(len: usize, fb: f32, damp: f32) -> Self {
        Comb { buf: vec![0.0; len.max(1)], idx: 0, filt: 0.0, fb, damp }
    }
    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let out = self.buf[self.idx];
        self.filt = out * (1.0 - self.damp) + self.filt * self.damp;
        self.buf[self.idx] = input + self.filt * self.fb;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
        out
    }
}

/// A Schroeder all-pass diffuser.
#[frb(ignore)]
struct Allpass {
    buf: Vec<f32>,
    idx: usize,
    fb: f32,
}

impl Allpass {
    fn new(len: usize, fb: f32) -> Self {
        Allpass { buf: vec![0.0; len.max(1)], idx: 0, fb }
    }
    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let buffered = self.buf[self.idx];
        let out = -input + buffered;
        self.buf[self.idx] = input + buffered * self.fb;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
        out
    }
}

/// A short ring buffer for pre-delay and early-reflection taps.
#[frb(ignore)]
struct Delay {
    buf: Vec<f32>,
    idx: usize,
}

impl Delay {
    fn new(len: usize) -> Self {
        Delay { buf: vec![0.0; len.max(1)], idx: 0 }
    }
    #[inline]
    fn push(&mut self, x: f32) {
        self.buf[self.idx] = x;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
    }
    /// Sample written `back` frames ago (clamped to the buffer length).
    #[inline]
    fn tap(&self, back: usize) -> f32 {
        let len = self.buf.len();
        let b = back.min(len - 1);
        self.buf[(self.idx + len - b) % len]
    }
}

/// One per-strip reverb: pre-delay → early reflections → comb/all-pass tail →
/// return filtering. Mono in, stereo out. Its voice is re-set each buffer from
/// the knob (see [`Reverb::set_voice`]); comb/all-pass buffers are fixed-length,
/// so morphing only updates feedback, damping, filters and the pre-delay tap.
#[frb(ignore)]
struct Reverb {
    fs: f32,
    predelay: Delay,
    predelay_samps: usize,
    er: Vec<(usize, f32)>, // scaled early-reflection taps (time, relative gain)
    er_gain: f32,          // current morphed ER level
    input_gain: f32,       // normalises the tail to ~unity across decay times
    wet: f32,              // current output level (held while a tail rings out)
    ring: usize,           // frames left to process after the send stops (tail)
    ring_max: usize,       // tail length in frames for the current voice
    combs: [[Comb; 8]; 2],
    allpass: [[Allpass; 4]; 2],
    hpf: [Biquad; 2],
    hpf_co: Coeffs,
    peak_lo: [Biquad; 2], // de-mud dip (per-voice)
    peak_lo_co: Coeffs,
    peak_mid: [Biquad; 2], // presence-band scoop (per-voice)
    peak_mid_co: Coeffs,
    peak_hi: [Biquad; 2], // high tame dip (per-voice)
    peak_hi_co: Coeffs,
    lpf: [Biquad; 2],
    lpf_co: Coeffs,
}

impl Reverb {
    /// Build an idle reverb at the device rate, sized for the longest voice.
    fn new(fs: f32) -> Self {
        let scale = |s: usize| (((s as f32) * fs / 44_100.0).round() as usize).max(1);
        let combs: [[Comb; 8]; 2] = std::array::from_fn(|ch| {
            let spread = if ch == 1 { scale(REVERB_SPREAD) } else { 0 };
            std::array::from_fn(|k| Comb::new(scale(COMB_TUNING[k]) + spread, 0.0, 0.25))
        });
        let allpass: [[Allpass; 4]; 2] = std::array::from_fn(|ch| {
            let spread = if ch == 1 { scale(REVERB_SPREAD) } else { 0 };
            std::array::from_fn(|k| Allpass::new(scale(ALLPASS_TUNING[k]) + spread, ALLPASS_FB))
        });
        let max_pre = (REVERB_MAX_PREDELAY_S * fs).ceil() as usize;
        Reverb {
            fs,
            predelay: Delay::new(max_pre + 2),
            predelay_samps: 1,
            er: REVERB_ER
                .iter()
                .map(|&(t, g)| (scale((t * 44_100.0) as usize), g))
                .collect(),
            er_gain: 0.0,
            input_gain: 1.0,
            wet: 0.0,
            ring: 0,
            ring_max: 0,
            combs,
            allpass,
            hpf: [Biquad::default(); 2],
            hpf_co: high_pass(fs, 500.0, std::f32::consts::FRAC_1_SQRT_2),
            peak_lo: [Biquad::default(); 2],
            peak_lo_co: peaking(fs, VERB_DIP_LO_HZ, 0.0, VERB_DIP_Q),
            peak_mid: [Biquad::default(); 2],
            peak_mid_co: peaking(fs, VERB_DIP_MID_HZ, 0.0, VERB_DIP_MID_Q),
            peak_hi: [Biquad::default(); 2],
            peak_hi_co: peaking(fs, VERB_DIP_HI_HZ, 0.0, VERB_DIP_Q),
            lpf: [Biquad::default(); 2],
            lpf_co: low_pass(fs, fs * 0.45, std::f32::consts::FRAC_1_SQRT_2),
        }
    }

    /// Morph to a blended voice: update comb feedback/damping (so the decay time
    /// lands right at any rate), the return filters, pre-delay tap and ER level.
    fn set_voice(&mut self, p: &VoiceParams) {
        let fs = self.fs;
        for ch in 0..2 {
            for comb in self.combs[ch].iter_mut() {
                let d = comb.buf.len() as f32 / fs; // comb delay in seconds
                comb.fb = 10f32.powf(-3.0 * d / p.rt60_s).clamp(0.0, 0.98);
                comb.damp = p.damp;
            }
        }
        let norm: f32 = self.combs[0].iter().map(|c| 1.0 / (1.0 - c.fb * c.fb)).sum();
        self.input_gain = REVERB_TARGET / norm.sqrt().max(1e-6);
        self.predelay_samps =
            ((p.predelay_s * fs).round() as usize).clamp(1, self.predelay.buf.len() - 1);
        self.er_gain = p.er_gain;
        self.hpf_co = high_pass(fs, p.hpf_hz.min(fs * 0.45), std::f32::consts::FRAC_1_SQRT_2);
        self.lpf_co = low_pass(fs, p.lpf_hz.min(fs * 0.45), std::f32::consts::FRAC_1_SQRT_2);
        self.peak_lo_co = peaking(fs, VERB_DIP_LO_HZ.min(fs * 0.45), p.dip_lo_db, VERB_DIP_Q);
        self.peak_mid_co =
            peaking(fs, VERB_DIP_MID_HZ.min(fs * 0.45), p.dip_mid_db, VERB_DIP_MID_Q);
        self.peak_hi_co = peaking(fs, VERB_DIP_HI_HZ.min(fs * 0.45), p.dip_hi_db, VERB_DIP_Q);
        self.ring_max = (p.rt60_s * fs) as usize + 1;
    }

    #[inline]
    fn process(&mut self, input: f32) -> (f32, f32) {
        self.predelay.push(input);
        let fed = self.predelay.tap(self.predelay_samps) * self.input_gain;

        // Early reflections, panned alternately for width (ER level is morphed).
        let (mut er_l, mut er_r) = (0.0f32, 0.0f32);
        if self.er_gain > 0.0 {
            for (k, &(off, g)) in self.er.iter().enumerate() {
                let t = self.predelay.tap(off) * g * self.er_gain * self.input_gain;
                if k % 2 == 0 {
                    er_l += t;
                } else {
                    er_r += t;
                }
            }
        }

        let mut wet = [0.0f32; 2];
        for ch in 0..2 {
            let mut acc = 0.0;
            for comb in self.combs[ch].iter_mut() {
                acc += comb.process(fed);
            }
            for ap in self.allpass[ch].iter_mut() {
                acc = ap.process(acc);
            }
            wet[ch] = acc;
        }

        // Return EQ chain: high-pass → de-mud dip → high tame → low-pass.
        let mut l = self.hpf[0].process(wet[0] + er_l, &self.hpf_co);
        l = self.peak_lo[0].process(l, &self.peak_lo_co);
        l = self.peak_mid[0].process(l, &self.peak_mid_co);
        l = self.peak_hi[0].process(l, &self.peak_hi_co);
        l = self.lpf[0].process(l, &self.lpf_co);
        let mut r = self.hpf[1].process(wet[1] + er_r, &self.hpf_co);
        r = self.peak_lo[1].process(r, &self.peak_lo_co);
        r = self.peak_mid[1].process(r, &self.peak_mid_co);
        r = self.peak_hi[1].process(r, &self.peak_hi_co);
        r = self.lpf[1].process(r, &self.lpf_co);
        (l, r)
    }
}

/// One channel strip's source tracks (indices into [`MixData::tracks`]).
struct StripMap {
    tracks: Vec<usize>,
    stereo: bool,
}

/// Build the engine's [`StripMap`]s and total decoded-buffer count from a
/// device's strip specs: each mono strip takes one buffer, each stereo strip
/// two (two mono files, or one stereo file split L/R). Strip order matches the
/// UI's (`song_layout` builds from the same specs).
fn pack_strips(specs: &[tascam_core::device::StripSpec]) -> (Vec<StripMap>, usize) {
    let mut strips = Vec::with_capacity(specs.len());
    let mut nbufs = 0usize;
    for spec in specs {
        if spec.stereo {
            strips.push(StripMap { tracks: vec![nbufs, nbufs + 1], stereo: true });
            nbufs += 2;
        } else {
            strips.push(StripMap { tracks: vec![nbufs], stereo: false });
            nbufs += 1;
        }
    }
    (strips, nbufs)
}

/// A decoded song ready to mix. Immutable once built; swapped in behind a mutex.
struct MixData {
    tracks: Vec<Vec<f32>>, // 12 mono buffers (empty for unrecorded tracks)
    strips: Vec<StripMap>, // 8 strips referencing `tracks`
    frames: usize,
    src_rate: u32,
}

// ---- Delay: one shared send/return bus -----------------------------------
//
// Like the reverbs, DELAY is now PER-STRIP: each strip owns a mono delay line
// (fed by its DELAY send, post-fader) and its own plate for AMBIENT, returned
// panned with the strip. So each channel sets its own TIME (TIME knob / tap
// tempo → per-strip `delay_time` atomic) and MODE (`delay_mode` atomic):
//   0 SLAP  — one bright repeat, no regeneration (vocal slapback / early refl.).
//   1 ECHO  — a standard delay: moderate regen, gently darkened tails.
//   2 AMBIENT — long dark regen whose wet also feeds the strip's own plate,
//               smearing the repeats into a second tail behind the mix verb.
// A per-strip send GATE (smoothed) mutes the whole chain when the send is 0, so
// dropping DELAY to 0% silences the tail promptly instead of ringing on.
const DELAY_MAX_S: f32 = 1.5; // ring buffer headroom (longest settable time)
const DELAY_MIN_S: f32 = 0.02; // shortest settable time (20 ms — tight slap)
const DELAY_TIME_S: f32 = 0.38; // default repeat time
const DELAY_MODE_DEFAULT: u32 = 1; // ECHO

/// Fixed character per delay MODE: feedback (regeneration), the feedback-path
/// low-pass cutoff (lower = darker tails), and how much of the wet is diffused
/// into the delay's own plate reverb (0 = none; only AMBIENT routes there).
struct DelayModeSpec {
    feedback: f32,
    damp_hz: f32,
    to_verb: f32,
}
const DELAY_MODES: [DelayModeSpec; 3] = [
    DelayModeSpec { feedback: 0.0, damp_hz: 9_000.0, to_verb: 0.0 }, // SLAP
    DelayModeSpec { feedback: 0.34, damp_hz: 3_500.0, to_verb: 0.0 }, // ECHO
    DelayModeSpec { feedback: 0.52, damp_hz: 2_200.0, to_verb: 0.6 }, // AMBIENT
];

/// The shared delay bus: a mono ring buffer with a damped feedback path. Time
/// and feedback/damping are re-derived each buffer from the live atomics.
struct DelayBus {
    buf: Vec<f32>,
    idx: usize,
    samps: usize, // read offset = delay time in samples
    fb: f32,
    damp_z: f32,  // one-pole feedback-LPF state
    damp_co: f32, // its coefficient
    to_verb: f32, // AMBIENT: wet fraction fed into the delay's plate reverb
    last_wet: f32, // most recent output (for the plate feed, 1-frame delayed)
    gate: f32,    // smoothed send gate 0..1 — mutes the return when send is 0
    gate_co: f32, // its one-pole coefficient (~40 ms fade)
}

impl DelayBus {
    fn new(fs: f32) -> DelayBus {
        let max = (fs * DELAY_MAX_S).ceil() as usize + 2;
        let mut b = DelayBus {
            buf: vec![0.0; max],
            idx: 0,
            samps: 1,
            fb: 0.0,
            damp_z: 0.0,
            damp_co: 1.0,
            to_verb: 0.0,
            last_wet: 0.0,
            gate: 0.0,
            gate_co: 1.0 - (-1.0 / (fs * 0.04)).exp(),
        };
        b.set_time_s(DELAY_TIME_S, fs);
        b.set_mode(DELAY_MODE_DEFAULT, fs);
        b
    }

    /// Advance the send gate toward `on` (1 when the send is open, 0 when shut)
    /// and return the new level. Multiply the strip's delay return by this so a
    /// send of 0 fades the tail out in ~40 ms rather than letting it ring on.
    #[inline]
    fn step_gate(&mut self, on: bool) -> f32 {
        let target = if on { 1.0 } else { 0.0 };
        self.gate += self.gate_co * (target - self.gate);
        self.gate
    }

    /// Point the read head at `t` seconds (clamped to the buffer / min time).
    #[inline]
    fn set_time_s(&mut self, t: f32, fs: f32) {
        let max = self.buf.len() - 1;
        self.samps = ((t.clamp(DELAY_MIN_S, DELAY_MAX_S) * fs).round() as usize).clamp(1, max);
    }

    /// Adopt a MODE's feedback / darkening / plate-feed character.
    #[inline]
    fn set_mode(&mut self, mode: u32, fs: f32) {
        let m = &DELAY_MODES[(mode as usize).min(DELAY_MODES.len() - 1)];
        self.fb = m.feedback;
        self.to_verb = m.to_verb;
        let fc = (m.damp_hz / fs).min(0.49);
        self.damp_co = 1.0 - (-2.0 * std::f32::consts::PI * fc).exp();
    }

    /// Push one bus-input sample, return the delayed sample. Always call it (even
    /// with 0 input) so existing repeats keep ringing out.
    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let len = self.buf.len();
        let read = (self.idx + len - self.samps) % len;
        let delayed = self.buf[read];
        // Darken the feedback path a touch each pass (Abbey-Road-ish tails).
        self.damp_z += self.damp_co * (delayed - self.damp_z);
        self.buf[self.idx] = input + self.damp_z * self.fb;
        self.idx = (self.idx + 1) % len;
        self.last_wet = delayed;
        delayed
    }
}

/// Build the delay's dedicated plate reverb (driven only by AMBIENT mode): a
/// fixed medium-plate voice at a modest wet, so the diffused repeats sit behind
/// the mix rather than washing it out.
fn make_delay_verb(fs: f32) -> Reverb {
    let mut r = Reverb::new(fs);
    r.set_voice(&VOCAL_VOICES[1]);
    r.wet = 0.55;
    r
}

/// Per-strip mix parameters, as atomics the audio thread reads lock-free.
/// f32 values are stored as their bit pattern in an `AtomicU32`.
struct Params {
    gain: [AtomicU32; MAX_STRIPS], // fader position 0..1 (used directly as amplitude)
    pan: [AtomicU32; MAX_STRIPS],  // -1..1
    mute: [AtomicBool; MAX_STRIPS],
    solo: [AtomicBool; MAX_STRIPS],
    bypass: [AtomicBool; MAX_STRIPS], // EQ + COMP + FX off (dry), gain/pan kept
    eq_low: [AtomicU32; MAX_STRIPS],      // low-shelf amount -1..1
    eq_lo_freq: [AtomicU32; MAX_STRIPS],  // low-shelf corner (Hz, sweepable)
    eq_mw_freq: [AtomicU32; MAX_STRIPS],  // mid-wide sweep 0..1
    eq_mw_amt: [AtomicU32; MAX_STRIPS],   // mid-wide bell amount -1..1
    eq_mn_freq: [AtomicU32; MAX_STRIPS],  // mid-narrow sweep 0..1
    eq_mn_amt: [AtomicU32; MAX_STRIPS],   // mid-narrow notch amount -1..1
    eq_hi_freq: [AtomicU32; MAX_STRIPS],  // high-shelf corner (Hz: 10 k or 7 k)
    eq_hi_amt: [AtomicU32; MAX_STRIPS],   // high-shelf amount -1..1
    comp_fast: [AtomicU32; MAX_STRIPS],   // FAST (1176) compressor amount 0..1
    comp_slow: [AtomicU32; MAX_STRIPS],   // SLOW (LA-2A) compressor amount 0..1
    send_room: [AtomicU32; MAX_STRIPS],   // ROOM reverb send 0..1
    send_vocal: [AtomicU32; MAX_STRIPS],  // VOCAL reverb send 0..1
    send_delay: [AtomicU32; MAX_STRIPS],  // per-strip DELAY send 0..1
    delay_time: [AtomicU32; MAX_STRIPS],  // per-strip DELAY repeat time, s (f32 bits)
    delay_mode: [AtomicU32; MAX_STRIPS],  // per-strip DELAY character: 0 SLAP / 1 ECHO / 2 AMBIENT
    master: AtomicU32,      // master amplitude 0..1
    limiter_on: AtomicBool, // master brickwall limiter engaged
    loudness: AtomicU32,    // 0..1: extra makeup drive into the limiter
}

impl Params {
    fn new() -> Self {
        let zero = || std::array::from_fn(|_| AtomicU32::new((0.0f32).to_bits()));
        Params {
            gain: std::array::from_fn(|_| AtomicU32::new(0)),
            pan: zero(),
            mute: std::array::from_fn(|_| AtomicBool::new(false)),
            solo: std::array::from_fn(|_| AtomicBool::new(false)),
            bypass: std::array::from_fn(|_| AtomicBool::new(false)),
            eq_low: zero(),
            eq_lo_freq: std::array::from_fn(|_| AtomicU32::new(EQ_LOW_HZ.to_bits())),
            eq_mw_freq: std::array::from_fn(|_| AtomicU32::new((0.5f32).to_bits())),
            eq_mw_amt: zero(),
            eq_mn_freq: std::array::from_fn(|_| AtomicU32::new((0.5f32).to_bits())),
            eq_mn_amt: zero(),
            eq_hi_freq: std::array::from_fn(|_| AtomicU32::new(EQ_HIGH_HZ.to_bits())),
            eq_hi_amt: zero(),
            comp_fast: zero(),
            comp_slow: zero(),
            send_room: zero(),
            send_vocal: zero(),
            send_delay: zero(),
            delay_time: std::array::from_fn(|_| AtomicU32::new(DELAY_TIME_S.to_bits())),
            delay_mode: std::array::from_fn(|_| AtomicU32::new(DELAY_MODE_DEFAULT)),
            master: AtomicU32::new(UNITY.to_bits()),
            limiter_on: AtomicBool::new(true),
            loudness: AtomicU32::new((0.5f32).to_bits()),
        }
    }
}

/// Shared state between Dart (via the FRB calls) and the audio callback.
struct Shared {
    playing: AtomicBool,
    playhead: AtomicU64, // f64 bits: current position in source frames
    data: Mutex<Option<Arc<MixData>>>,
    params: Params,
    out_rate: AtomicU32,
    frames: AtomicU64,   // length of the loaded song, source frames
    src_rate: AtomicU32, // sample rate of the loaded song
    peak: AtomicU32,     // f32 bits: recent output peak — LEFT, for the meter
    peak2: AtomicU32,    // f32 bits: recent output peak — RIGHT, for the meter
    monitor: AtomicU32,  // f32 bits: preview makeup gain into the limiter
}

impl Shared {
    fn new() -> Self {
        Shared {
            playing: AtomicBool::new(false),
            playhead: AtomicU64::new((0.0f64).to_bits()),
            data: Mutex::new(None),
            params: Params::new(),
            out_rate: AtomicU32::new(44_100),
            frames: AtomicU64::new(0),
            src_rate: AtomicU32::new(44_100),
            peak: AtomicU32::new(0),
            peak2: AtomicU32::new(0),
            monitor: AtomicU32::new((1.0f32).to_bits()),
        }
    }
}

static ENGINE: OnceLock<Arc<Shared>> = OnceLock::new();

/// The process-wide engine, spawning the audio thread on first use.
fn engine() -> Arc<Shared> {
    ENGINE
        .get_or_init(|| {
            let shared = Arc::new(Shared::new());
            spawn_audio(shared.clone());
            shared
        })
        .clone()
}

/// Dedicated audio thread: owns the (non-Send) cpal stream for the app's life.
fn spawn_audio(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let host = cpal::default_host();
        let Some(device) = host.default_output_device() else {
            eprintln!("audio: no output device");
            return;
        };
        let Ok(supported) = device.default_output_config() else {
            eprintln!("audio: no default output config");
            return;
        };
        let mut config: cpal::StreamConfig = supported.into();
        config.channels = 2;
        shared.out_rate.store(config.sample_rate.0, Relaxed);

        let cb = shared.clone();
        let fs = config.sample_rate.0 as f32;
        // DSP state lives on the audio thread (persists across callbacks).
        let mut dsp = [StripDsp::default(); MAX_STRIPS];
        let mut limiter = Limiter::default();
        // One ROOM + one VOCAL reverb per strip (the knob selects the voice).
        let mut room: [Reverb; MAX_STRIPS] = std::array::from_fn(|_| Reverb::new(fs));
        let mut vocal: [Reverb; MAX_STRIPS] = std::array::from_fn(|_| Reverb::new(fs));
        // Per-strip DELAY line + its own AMBIENT plate ("second tail"); the
        // plate is dry-silent until that strip's mode is AMBIENT.
        let mut delay: [DelayBus; MAX_STRIPS] = std::array::from_fn(|_| DelayBus::new(fs));
        let mut delay_verb: [Reverb; MAX_STRIPS] = std::array::from_fn(|_| make_delay_verb(fs));
        let stream = device.build_output_stream(
            &config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                fill(
                    out, &cb, &mut dsp, &mut limiter, &mut room, &mut vocal, &mut delay,
                    &mut delay_verb,
                )
            },
            move |err| eprintln!("audio stream error: {err}"),
            None,
        );
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("audio: build stream failed: {e}");
                return;
            }
        };
        if let Err(e) = stream.play() {
            eprintln!("audio: stream play failed: {e}");
            return;
        }
        // Keep the stream (and thus playback) alive for the app's lifetime.
        loop {
            std::thread::park();
        }
    });
}

/// Linear-interpolated sample lookup into a mono buffer.
#[inline]
fn sample_at(buf: &[f32], i: usize, frac: f32) -> f32 {
    if buf.is_empty() {
        return 0.0;
    }
    let a = buf[i.min(buf.len() - 1)];
    let b = buf[(i + 1).min(buf.len() - 1)];
    a + (b - a) * frac
}

/// Equal-power pan for a mono strip: pan -1..1 → (left, right) gains.
#[inline]
fn pan_gains(pan: f32) -> (f32, f32) {
    let t = (pan.clamp(-1.0, 1.0) + 1.0) * 0.25 * std::f32::consts::PI; // 0..π/2
    (t.cos(), t.sin())
}

/// Mix one output frame from the loaded song at source frame `i` (+`frac`
/// interpolation), applying the full per-strip chain (EQ → FAST then SLOW
/// compressor → pan → per-strip reverb) and the master chain (fader → monitor
/// makeup → brickwall limiter → safety clamp). Returns the clamped (L, R).
///
/// This is the single source of truth for the mix: the live callback [`fill`]
/// and the offline [`export_wav`] both call it, so an export is sample-for-sample
/// what you hear. The caller resolves `amp`/`pan` per frame (live) or once
/// (export); the remaining per-strip values are precomputed per run.
#[allow(clippy::too_many_arguments)]
#[inline]
fn mix_frame(
    data: &MixData,
    i: usize,
    frac: f32,
    amp: &[f32; MAX_STRIPS],
    pan: &[f32; MAX_STRIPS],
    eq_co: &[Option<[Coeffs; 4]>; MAX_STRIPS],
    comp_fast_set: &[Option<CompSet>; MAX_STRIPS],
    comp_slow_set: &[Option<CompSet>; MAX_STRIPS],
    send_r: &[f32; MAX_STRIPS],
    send_v: &[f32; MAX_STRIPS],
    send_d: &[f32; MAX_STRIPS],
    sc_hpf_co: &Coeffs,
    dsp: &mut [StripDsp; MAX_STRIPS],
    room: &mut [Reverb; MAX_STRIPS],
    vocal: &mut [Reverb; MAX_STRIPS],
    delay: &mut [DelayBus; MAX_STRIPS],
    delay_verb: &mut [Reverb; MAX_STRIPS],
    master: f32,
    monitor: f32,
    lim_on: bool,
    lim_atk: f32,
    lim_rel: f32,
    limiter: &mut Limiter,
) -> (f32, f32) {
    let (mut l, mut r) = (0.0f32, 0.0f32);

    for (si, strip) in data.strips.iter().enumerate() {
        let a_amp = amp[si];
        // Post-fader mono feed for this strip's reverbs (0 when silenced).
        let mut mono = 0.0f32;
        if a_amp > 0.0 {
            let p = pan[si];
            if strip.stereo {
                let mut a = sample_at(&data.tracks[strip.tracks[0]], i, frac);
                let mut b = sample_at(&data.tracks[strip.tracks[1]], i, frac);
                if let Some(co) = &eq_co[si] {
                    a = dsp[si].eq.run(0, a, co);
                    b = dsp[si].eq.run(1, b, co);
                }
                if let Some(cs) = comp_fast_set[si] {
                    let da = dsp[si].sc_fast[0].process(a, sc_hpf_co).abs();
                    let db = dsp[si].sc_fast[1].process(b, sc_hpf_co).abs();
                    let g = comp_gain_stage(
                        da.max(db),
                        &mut dsp[si].env_fast,
                        &mut dsp[si].mk_fast,
                        &cs,
                    );
                    a = soft_sat(a * g, cs.drive);
                    b = soft_sat(b * g, cs.drive);
                }
                if let Some(cs) = comp_slow_set[si] {
                    let da = dsp[si].sc_slow[0].process(a, sc_hpf_co).abs();
                    let db = dsp[si].sc_slow[1].process(b, sc_hpf_co).abs();
                    let g = comp_gain_stage_dual(
                        da.max(db),
                        &mut dsp[si].env_slow_a,
                        &mut dsp[si].env_slow_b,
                        &mut dsp[si].mk_slow,
                        &cs,
                    );
                    a = soft_sat(a * g, cs.drive);
                    b = soft_sat(b * g, cs.drive);
                }
                let (gl, gr) = if p <= 0.0 { (1.0, 1.0 + p) } else { (1.0 - p, 1.0) };
                l += a * a_amp * gl;
                r += b * a_amp * gr;
                mono = (a + b) * 0.5 * a_amp;
            } else {
                let mut s = sample_at(&data.tracks[strip.tracks[0]], i, frac);
                if let Some(co) = &eq_co[si] {
                    s = dsp[si].eq.run(0, s, co);
                }
                if let Some(cs) = comp_fast_set[si] {
                    let d = dsp[si].sc_fast[0].process(s, sc_hpf_co).abs();
                    let g = comp_gain_stage(
                        d,
                        &mut dsp[si].env_fast,
                        &mut dsp[si].mk_fast,
                        &cs,
                    );
                    s = soft_sat(s * g, cs.drive);
                }
                if let Some(cs) = comp_slow_set[si] {
                    let d = dsp[si].sc_slow[0].process(s, sc_hpf_co).abs();
                    let g = comp_gain_stage_dual(
                        d,
                        &mut dsp[si].env_slow_a,
                        &mut dsp[si].env_slow_b,
                        &mut dsp[si].mk_slow,
                        &cs,
                    );
                    s = soft_sat(s * g, cs.drive);
                }
                let (gl, gr) = pan_gains(p);
                l += s * a_amp * gl;
                r += s * a_amp * gr;
                mono = s * a_amp;
            }
        }

        if send_r[si] > 0.0 || room[si].ring > 0 {
            let inp = if send_r[si] > 0.0 { mono } else { 0.0 };
            let (wl, wr) = room[si].process(inp);
            l += wl * room[si].wet;
            r += wr * room[si].wet;
            room[si].ring = room[si].ring.saturating_sub(1);
        }
        if send_v[si] > 0.0 || vocal[si].ring > 0 {
            let inp = if send_v[si] > 0.0 { mono } else { 0.0 };
            let (wl, wr) = vocal[si].process(inp);
            l += wl * vocal[si].wet;
            r += wr * vocal[si].wet;
            vocal[si].ring = vocal[si].ring.saturating_sub(1);
        }

        // Per-strip DELAY (send/return). The line always advances so repeats
        // ring out, but the smoothed send GATE mutes the return when the send
        // is 0 — so DELAY at 0% goes quiet instead of lingering. The return is
        // panned with the strip so the echo sits where the source does.
        let send_on = send_d[si] > 0.0;
        let g = delay[si].step_gate(send_on);
        let raw = delay[si].process(mono * send_d[si]);
        if g > 1e-4 || delay_verb[si].ring > 0 {
            let dwet = raw * g;
            let (gl, gr) = pan_gains(pan[si]);
            l += dwet * gl;
            r += dwet * gr;
            // AMBIENT (to_verb > 0): diffuse this strip's repeats through its own
            // plate for a second tail; keep it alive while feeding, else ring out.
            if delay[si].to_verb > 0.0 {
                let (vl, vr) = delay_verb[si].process(raw * delay[si].to_verb);
                l += vl * delay_verb[si].wet * g;
                r += vr * delay_verb[si].wet * g;
                delay_verb[si].ring = delay_verb[si].ring_max;
            } else if delay_verb[si].ring > 0 {
                let (vl, vr) = delay_verb[si].process(0.0);
                l += vl * delay_verb[si].wet * g;
                r += vr * delay_verb[si].wet * g;
                delay_verb[si].ring = delay_verb[si].ring.saturating_sub(1);
            }
        }
    }

    // Master fader → monitor makeup → stereo-linked brickwall limiter → clamp.
    l *= master * monitor;
    r *= master * monitor;
    let key = l.abs().max(r.abs());
    let target = if lim_on && key > LIM_CEILING {
        LIM_CEILING / key
    } else {
        1.0
    };
    let coef = if target < limiter.gain { lim_atk } else { lim_rel };
    limiter.gain = coef * limiter.gain + (1.0 - coef) * target;
    l *= limiter.gain;
    r *= limiter.gain;
    (l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0))
}

/// The audio callback: mix the loaded song into `out` (interleaved stereo).
fn fill(
    out: &mut [f32],
    shared: &Shared,
    dsp: &mut [StripDsp; MAX_STRIPS],
    limiter: &mut Limiter,
    room: &mut [Reverb; MAX_STRIPS],
    vocal: &mut [Reverb; MAX_STRIPS],
    delay: &mut [DelayBus; MAX_STRIPS],
    delay_verb: &mut [Reverb; MAX_STRIPS],
) {
    let silence = |o: &mut [f32]| o.iter_mut().for_each(|s| *s = 0.0);

    // try_lock so the callback never blocks on a load/unload swap.
    let guard = match shared.data.try_lock() {
        Ok(g) => g,
        Err(_) => {
            silence(out);
            return;
        }
    };
    let Some(data) = guard.as_ref() else {
        silence(out);
        return;
    };

    if !shared.playing.load(Relaxed) {
        silence(out);
        let prev = f32::from_bits(shared.peak.load(Relaxed));
        shared.peak.store((prev * 0.8).to_bits(), Relaxed);
        let prev_r = f32::from_bits(shared.peak2.load(Relaxed));
        shared.peak2.store((prev_r * 0.8).to_bits(), Relaxed);
        return;
    }

    let out_rate = shared.out_rate.load(Relaxed).max(1);
    let ratio = data.src_rate as f64 / out_rate as f64;
    let master = f32::from_bits(shared.params.master.load(Relaxed));
    let lim_on = shared.params.limiter_on.load(Relaxed);
    let n = data.strips.len();
    let any_solo = (0..n).any(|i| shared.params.solo[i].load(Relaxed));
    let total = data.frames;

    // Per-strip EQ coefficients for this buffer (None = flat/bypassed). A
    // bypassed strip's filter state is cleared so re-engaging EQ starts clean.
    let fs = out_rate as f32;
    // Shared sidechain detector high-pass coeffs (fixed ~100 Hz) for every strip.
    let sc_hpf_co = high_pass(fs, COMP_SC_HPF_HZ, std::f32::consts::FRAC_1_SQRT_2);
    let mut eq_co: [Option<[Coeffs; 4]>; MAX_STRIPS] = [None; MAX_STRIPS];
    // Two compressors per strip, applied in series: FAST (1176) then SLOW (LA-2A).
    let mut comp_fast_set: [Option<CompSet>; MAX_STRIPS] = [None; MAX_STRIPS];
    let mut comp_slow_set: [Option<CompSet>; MAX_STRIPS] = [None; MAX_STRIPS];
    let mut send_r: [f32; MAX_STRIPS] = [0.0; MAX_STRIPS];
    let mut send_v: [f32; MAX_STRIPS] = [0.0; MAX_STRIPS];
    let mut send_d: [f32; MAX_STRIPS] = [0.0; MAX_STRIPS];
    for si in 0..n {
        send_r[si] = f32::from_bits(shared.params.send_room[si].load(Relaxed));
        send_v[si] = f32::from_bits(shared.params.send_vocal[si].load(Relaxed));
        send_d[si] = f32::from_bits(shared.params.send_delay[si].load(Relaxed));
        // Live per-strip DELAY time + mode — re-derived each buffer so the TIME
        // knob / tap tempo and the mode selector take effect immediately.
        delay[si].set_time_s(f32::from_bits(shared.params.delay_time[si].load(Relaxed)), fs);
        delay[si].set_mode(shared.params.delay_mode[si].load(Relaxed), fs);
        // Morph each active reverb to the voice its knob selects, and keep its
        // tail alive this buffer. Inactive reverbs ring out on their own.
        if send_r[si] > 0.0 {
            let (zi, u) = voice_zone(send_r[si]);
            room[si].set_voice(&ROOM_VOICES[zi]);
            room[si].wet = wet_gain(u, ROOM_MIX[zi]);
            room[si].ring = room[si].ring_max;
        }
        if send_v[si] > 0.0 {
            let (zi, u) = voice_zone(send_v[si]);
            vocal[si].set_voice(&VOCAL_VOICES[zi]);
            vocal[si].wet = wet_gain(u, VOCAL_MIX[zi]);
            vocal[si].ring = vocal[si].ring_max;
        }
        // Both mid bands (wide + narrow) and the high shelf are always applied;
        // the UI's WIDE/NARROW and 10K/7K switches just choose which values the
        // knobs edit, so the engine only sees the resulting per-band amounts.
        let co = strip_coeffs(
            fs,
            f32::from_bits(shared.params.eq_low[si].load(Relaxed)),
            f32::from_bits(shared.params.eq_lo_freq[si].load(Relaxed)),
            f32::from_bits(shared.params.eq_mw_freq[si].load(Relaxed)),
            f32::from_bits(shared.params.eq_mw_amt[si].load(Relaxed)),
            f32::from_bits(shared.params.eq_mn_freq[si].load(Relaxed)),
            f32::from_bits(shared.params.eq_mn_amt[si].load(Relaxed)),
            f32::from_bits(shared.params.eq_hi_freq[si].load(Relaxed)),
            f32::from_bits(shared.params.eq_hi_amt[si].load(Relaxed)),
        );
        if co.is_none() {
            dsp[si].eq = StripEq::default();
        }
        eq_co[si] = co;

        // Both compressors are always in the chain; each knob has its own amount.
        // Clear a stage's sidechain detector filter when it's bypassed so
        // re-engaging it starts from a clean filter (matching the EQ above).
        comp_fast_set[si] = comp_set_for(
            f32::from_bits(shared.params.comp_fast[si].load(Relaxed)),
            fs,
            COMP_FAST_ATTACK_S,
            COMP_FAST_RELEASE_S,
            COMP_FAST_RELEASE_S, // single-release: second == first
            COMP_FAST_RATIO,
            COMP_FAST_KNEE_DB,
            COMP_FAST_DRIVE,
        );
        if comp_fast_set[si].is_none() {
            dsp[si].sc_fast = [Biquad::default(); 2];
            dsp[si].mk_fast = 1.0;
        }
        comp_slow_set[si] = comp_set_for(
            f32::from_bits(shared.params.comp_slow[si].load(Relaxed)),
            fs,
            COMP_SLOW_ATTACK_S,
            COMP_SLOW_RELEASE_FAST_S,
            COMP_SLOW_RELEASE_SLOW_S, // dual-stage optical release
            COMP_SLOW_RATIO,
            COMP_SLOW_KNEE_DB,
            COMP_SLOW_DRIVE,
        );
        if comp_slow_set[si].is_none() {
            dsp[si].sc_slow = [Biquad::default(); 2];
            dsp[si].env_slow_a = 0.0;
            dsp[si].env_slow_b = 0.0;
            dsp[si].mk_slow = 1.0;
        }

        // Per-strip BYPASS: drop EQ, both compressors, and the reverb sends into
        // their flat/inactive paths so the strip plays dry (gain + pan only).
        // Settings themselves are untouched — this just overrides this buffer.
        if shared.params.bypass[si].load(Relaxed) {
            eq_co[si] = None;
            dsp[si].eq = StripEq::default();
            comp_fast_set[si] = None;
            comp_slow_set[si] = None;
            dsp[si].sc_fast = [Biquad::default(); 2];
            dsp[si].sc_slow = [Biquad::default(); 2];
            dsp[si].env_fast = 0.0;
            dsp[si].env_slow_a = 0.0;
            dsp[si].env_slow_b = 0.0;
            dsp[si].mk_fast = 1.0;
            dsp[si].mk_slow = 1.0;
            send_r[si] = 0.0;
            send_v[si] = 0.0;
            send_d[si] = 0.0;
        }
    }

    // Master preview chain: monitor makeup gain + limiter smoothing coefficients.
    // The LOUDNESS control adds makeup drive on top of the auto gain, pushing the
    // mix into the limiter (0 = clean/dynamic, 1 = +LOUD_MAX_DB, commercial-loud).
    let loudness = f32::from_bits(shared.params.loudness.load(Relaxed)).clamp(0.0, 1.0);
    let monitor =
        f32::from_bits(shared.monitor.load(Relaxed)) * 10f32.powf(loudness * LOUD_MAX_DB / 20.0);
    let lim_atk = (-1.0 / (fs * LIM_ATTACK_S)).exp();
    let lim_rel = (-1.0 / (fs * LIM_RELEASE_S)).exp();

    let mut pos = f64::from_bits(shared.playhead.load(Relaxed));
    let mut peak_l = 0.0f32;
    let mut peak_r = 0.0f32;

    for frame in out.chunks_mut(2) {
        if pos as usize + 1 >= total {
            frame[0] = 0.0;
            frame[1] = 0.0;
            pos = total as f64;
            shared.playing.store(false, Relaxed);
            continue;
        }
        let i = pos as usize;
        let frac = (pos - i as f64) as f32;

        // Resolve each strip's fader amplitude + pan for this frame (live params,
        // read per frame so fader/pan/mute/solo moves respond immediately).
        let mut amp = [0.0f32; MAX_STRIPS];
        let mut pan = [0.0f32; MAX_STRIPS];
        for si in 0..n {
            let silenced = shared.params.mute[si].load(Relaxed)
                || (any_solo && !shared.params.solo[si].load(Relaxed));
            amp[si] = if silenced {
                0.0
            } else {
                f32::from_bits(shared.params.gain[si].load(Relaxed))
            };
            pan[si] = f32::from_bits(shared.params.pan[si].load(Relaxed));
        }

        let (l, r) = mix_frame(
            data, i, frac, &amp, &pan, &eq_co, &comp_fast_set, &comp_slow_set,
            &send_r, &send_v, &send_d, &sc_hpf_co, dsp, room, vocal, delay, delay_verb,
            master, monitor, lim_on, lim_atk, lim_rel, limiter,
        );
        frame[0] = l;
        frame[1] = r;
        peak_l = peak_l.max(l.abs());
        peak_r = peak_r.max(r.abs());
        pos += ratio;
    }

    shared.playhead.store(pos.to_bits(), Relaxed);
    // Fast attack, slow release for a readable meter — per channel (L / R).
    let prev_l = f32::from_bits(shared.peak.load(Relaxed));
    let next_l = if peak_l > prev_l { peak_l } else { prev_l * 0.85 + peak_l * 0.15 };
    shared.peak.store(next_l.to_bits(), Relaxed);
    let prev_r = f32::from_bits(shared.peak2.load(Relaxed));
    let next_r = if peak_r > prev_r { peak_r } else { prev_r * 0.85 + peak_r * 0.15 };
    shared.peak2.store(next_r.to_bits(), Relaxed);
}

/// Decode a mono (or down-mixed) WAV to f32 samples + its sample rate.
fn decode_wav_mono(path: &str) -> Result<(Vec<f32>, u32), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("wav");
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("probe {path}: {e}"))?;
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
        .map_err(|e| format!("decoder {path}: {e}"))?;

    let mut out: Vec<f32> = Vec::new();
    let mut buf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(_) => break, // end of stream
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
                let s = sb.samples();
                if channels == 1 {
                    out.extend_from_slice(s);
                } else {
                    for frame in s.chunks(channels) {
                        out.push(frame.iter().sum::<f32>() / channels as f32);
                    }
                }
            }
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(_) => break,
        }
    }
    Ok((out, rate))
}

/// Decode a WAV to two f32 channel buffers (L, R) + its sample rate. A mono
/// source mirrors onto both. Used for OP-1 Field tapes, whose `track_n.wav`
/// files are interleaved stereo and feed one stereo strip each.
fn decode_wav_stereo(path: &str) -> Result<(Vec<f32>, Vec<f32>, u32), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("wav");
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("probe {path}: {e}"))?;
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
        .map_err(|e| format!("decoder {path}: {e}"))?;

    let mut left: Vec<f32> = Vec::new();
    let mut right: Vec<f32> = Vec::new();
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
                    left.push(frame[0]);
                    right.push(if channels > 1 { frame[1] } else { frame[0] });
                }
            }
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(_) => break,
        }
    }
    Ok((left, right, rate))
}

// ---- decoded-PCM cache ----------------------------------------------------
//
// Decoding a song straight off the SD card is slow (card I/O). On first open we
// decode as normal, then write the decoded f32 tracks to a local cache keyed by
// the song's content fingerprint; reopens read that one local file and skip both
// the card read and the WAV decode. The stored monitor gain skips the loudness
// scan too. Any missing/short/old-version cache silently falls back to the card.

const CACHE_MAGIC: &[u8; 4] = b"TSD1";
const CACHE_VERSION: u32 = 2; // v2: monitor gain is a clean peak-target base

/// `~/Library/Caches/Takeup/decoded/<fingerprint>.pcm` (dir created).
fn decoded_cache_path(fp: &str) -> Option<PathBuf> {
    if fp.is_empty() || !fp.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let home = std::env::var("HOME").ok()?;
    let dir = PathBuf::from(home).join("Library/Caches/Takeup/decoded");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("{fp}.pcm")))
}

/// Drop the decoded-PCM cache for the song at `folder`. A track edit that keeps
/// the same byte sizes (phase invert, a same-size swap) leaves the content
/// fingerprint unchanged, so the stale cache would otherwise replay the old
/// audio on reload. Called by the track-edit apply paths; best-effort.
pub(crate) fn invalidate_decoded_cache_for(folder: &str) {
    if let Ok(song) = scan_song(&RealFs, folder) {
        if let Some(fp) = fingerprint_of(&song.tracks) {
            if let Some(path) = decoded_cache_path(&fp) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Load decoded tracks from the cache: `(tracks, frames, src_rate, monitor)`.
/// Returns `None` unless the stored buffer count equals `expected_bufs` (the
/// current layout's), so a cache written under a different strip layout — a
/// different device, or the pre-strip-packed Tascam format — is ignored rather
/// than mis-mapped onto the strips.
fn read_decoded_cache(fp: &str, expected_bufs: usize) -> Option<(Vec<Vec<f32>>, usize, u32, f32)> {
    let bytes = std::fs::read(decoded_cache_path(fp)?).ok()?;
    let mut off = 0usize;
    let take = |off: &mut usize, n: usize| -> Option<&[u8]> {
        let s = bytes.get(*off..*off + n)?;
        *off += n;
        Some(s)
    };
    if take(&mut off, 4)? != CACHE_MAGIC {
        return None;
    }
    let u32_at = |off: &mut usize| -> Option<u32> {
        Some(u32::from_le_bytes(take(off, 4)?.try_into().ok()?))
    };
    let u64_at = |off: &mut usize| -> Option<u64> {
        Some(u64::from_le_bytes(take(off, 8)?.try_into().ok()?))
    };
    if u32_at(&mut off)? != CACHE_VERSION {
        return None;
    }
    let src_rate = u32_at(&mut off)?;
    let frames = u64_at(&mut off)? as usize;
    let monitor = f32::from_le_bytes(take(&mut off, 4)?.try_into().ok()?);
    let n = u32_at(&mut off)? as usize;
    if n != expected_bufs {
        return None;
    }
    let mut lens = Vec::with_capacity(n);
    for _ in 0..n {
        lens.push(u64_at(&mut off)? as usize);
    }
    let mut tracks = Vec::with_capacity(n);
    for &len in &lens {
        let slice = take(&mut off, len * 4)?;
        let mut v = Vec::with_capacity(len);
        for c in slice.chunks_exact(4) {
            v.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
        tracks.push(v);
    }
    Some((tracks, frames, src_rate, monitor))
}

/// Write decoded tracks to the cache atomically (temp file + rename).
fn write_decoded_cache(fp: &str, data: &MixData, monitor: f32) {
    let Some(path) = decoded_cache_path(fp) else {
        return;
    };
    let tmp = path.with_extension("pcm.tmp");
    let Ok(file) = std::fs::File::create(&tmp) else {
        return;
    };
    let mut w = std::io::BufWriter::new(file);
    let written = (|| -> std::io::Result<()> {
        w.write_all(CACHE_MAGIC)?;
        w.write_all(&CACHE_VERSION.to_le_bytes())?;
        w.write_all(&data.src_rate.to_le_bytes())?;
        w.write_all(&(data.frames as u64).to_le_bytes())?;
        w.write_all(&monitor.to_le_bytes())?;
        w.write_all(&(data.tracks.len() as u32).to_le_bytes())?;
        for t in &data.tracks {
            w.write_all(&(t.len() as u64).to_le_bytes())?;
        }
        for t in &data.tracks {
            let mut bytes = Vec::with_capacity(t.len() * 4);
            for &s in t {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            w.write_all(&bytes)?;
        }
        w.flush()
    })();
    if written.is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Peak-scan the default mix (strips at unity, centred) and derive a monitor
/// makeup gain that lifts quiet "to the line" recordings to a usable level.
fn compute_monitor(strips: &[StripMap], tracks: &[Vec<f32>], frames: usize) -> f32 {
    let mut mix_peak = 0.0f32;
    for f in 0..frames {
        let (mut l, mut r) = (0.0f32, 0.0f32);
        for strip in strips {
            if strip.stereo {
                let a = tracks[strip.tracks[0]].get(f).copied().unwrap_or(0.0);
                let b = tracks[strip.tracks[1]].get(f).copied().unwrap_or(0.0);
                l += a * UNITY;
                r += b * UNITY;
            } else {
                let s = tracks[strip.tracks[0]].get(f).copied().unwrap_or(0.0)
                    * UNITY
                    * std::f32::consts::FRAC_1_SQRT_2; // centred equal-power
                l += s;
                r += s;
            }
        }
        l *= UNITY; // master at unity
        r *= UNITY;
        mix_peak = mix_peak.max(l.abs()).max(r.abs());
    }
    (MON_CLEAN_PEAK / mix_peak.max(1e-6)).clamp(0.5, MON_MAX)
}

// ---- FRB surface ----------------------------------------------------------

/// Decode a song (from a folder of WAVs — typically the local cache) into the
/// engine and return its duration in milliseconds. Paused at position 0.
pub fn engine_load(folder: String) -> Result<f64, String> {
    let sh = engine();
    let fs = RealFs;
    // Device-aware: detect the recorder from the song folder. Nested devices
    // put the mount at the grandparent (<mount>/<songs_root>/<song>); flat ones
    // (Tapelet) at the parent. Falls back to Tascam.
    let profile: &dyn tascam_core::device::DeviceProfile =
        match detect_profile_for_song(&fs, &folder) {
            Some(p) => p,
            None => &TASCAM,
        };
    let song = scan_song_with(&fs, &folder, profile).map_err(|e| e.to_string())?;

    // Strip layout + decoded-buffer packing come from the device's console spec,
    // so the engine and the UI (`song_layout`) always agree on strip indices.
    // Each mono strip takes one buffer; each stereo strip takes two (two mono
    // files, or one interleaved stereo file split L/R). For Tascam this is the
    // same 6-mono + 7/8 + 9/10 layout as before (TR11/12 omitted).
    let specs = profile.console_strips_for(&song.tracks);
    let (strips, nbufs) = pack_strips(&specs);

    // Stable cache key from track content (survives the app's own renames).
    let fp = fingerprint_of(&song.tracks);

    // Decoded tracks + loudness: served from the local decoded-PCM cache when
    // present (and matching this layout's buffer count), otherwise decoded off
    // the device (then cached in the background).
    let cached = fp.as_deref().and_then(|fp| read_decoded_cache(fp, nbufs));
    let from_cache = cached.is_some();
    let (tracks, frames, src_rate, monitor) = match cached {
        Some(c) => c,
        None => {
            let recorded_file = |tr: u8| -> Option<String> {
                song.tracks
                    .iter()
                    .find(|t| t.tr == tr && t.kind() == TrackKind::Recorded)
                    .map(|t| join(&folder, &t.file_name))
            };
            let mut tracks: Vec<Vec<f32>> = vec![Vec::new(); nbufs];
            let mut frames = 0usize;
            let mut src_rate = 44_100u32;
            for (spec, strip) in specs.iter().zip(strips.iter()) {
                match (spec.stereo, spec.tracks.as_slice()) {
                    // One interleaved stereo file (OP-1 Field `track_n.wav`).
                    (true, [n]) => {
                        if let Some(path) = recorded_file(*n) {
                            let (l, r, rate) = decode_wav_stereo(&path)?;
                            src_rate = rate;
                            frames = frames.max(l.len()).max(r.len());
                            tracks[strip.tracks[0]] = l;
                            tracks[strip.tracks[1]] = r;
                        }
                    }
                    // Two mono files sharing a stereo strip (Tascam 7/8, 9/10).
                    (true, [a, b]) => {
                        if let Some(path) = recorded_file(*a) {
                            let (buf, rate) = decode_wav_mono(&path)?;
                            src_rate = rate;
                            frames = frames.max(buf.len());
                            tracks[strip.tracks[0]] = buf;
                        }
                        if let Some(path) = recorded_file(*b) {
                            let (buf, rate) = decode_wav_mono(&path)?;
                            src_rate = rate;
                            frames = frames.max(buf.len());
                            tracks[strip.tracks[1]] = buf;
                        }
                    }
                    // One mono file (Tascam TR1–6).
                    (false, [n]) => {
                        if let Some(path) = recorded_file(*n) {
                            let (buf, rate) = decode_wav_mono(&path)?;
                            src_rate = rate;
                            frames = frames.max(buf.len());
                            tracks[strip.tracks[0]] = buf;
                        }
                    }
                    _ => {}
                }
            }
            let monitor = compute_monitor(&strips, &tracks, frames);
            (tracks, frames, src_rate, monitor)
        }
    };

    // Default parameters: recorded strips at unity, others down.
    for (si, strip) in strips.iter().enumerate() {
        let recorded = strip.tracks.iter().any(|&t| !tracks[t].is_empty());
        sh.params.gain[si].store((if recorded { UNITY } else { 0.0 }).to_bits(), Relaxed);
        sh.params.pan[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.mute[si].store(false, Relaxed);
        sh.params.solo[si].store(false, Relaxed);
        sh.params.eq_low[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.eq_lo_freq[si].store(EQ_LOW_HZ.to_bits(), Relaxed);
        sh.params.eq_mw_freq[si].store((0.5f32).to_bits(), Relaxed); // 600 Hz detent
        sh.params.eq_mw_amt[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.eq_mn_freq[si].store((0.5f32).to_bits(), Relaxed);
        sh.params.eq_mn_amt[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.eq_hi_freq[si].store(EQ_HIGH_HZ.to_bits(), Relaxed);
        sh.params.eq_hi_amt[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.comp_fast[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.comp_slow[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.send_room[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.send_vocal[si].store((0.0f32).to_bits(), Relaxed);
        sh.params.send_delay[si].store((0.0f32).to_bits(), Relaxed);
        // Per-strip DELAY back to defaults (Dart re-pushes any saved values).
        sh.params.delay_time[si].store(DELAY_TIME_S.to_bits(), Relaxed);
        sh.params.delay_mode[si].store(DELAY_MODE_DEFAULT, Relaxed);
    }
    sh.params.master.store(UNITY.to_bits(), Relaxed);
    sh.monitor.store(monitor.to_bits(), Relaxed);

    let data = Arc::new(MixData { tracks, strips, frames, src_rate });
    sh.src_rate.store(src_rate, Relaxed);
    sh.frames.store(frames as u64, Relaxed);
    sh.playhead.store((0.0f64).to_bits(), Relaxed);
    sh.playing.store(false, Relaxed);
    *sh.data.lock().unwrap() = Some(data.clone());

    // On a cache miss, persist the decoded tracks in the background so the next
    // open of this song skips both the card read and the WAV decode.
    if !from_cache {
        if let Some(fp) = fp {
            let data = data.clone();
            std::thread::spawn(move || write_decoded_cache(&fp, &data, monitor));
        }
    }

    Ok(frames as f64 / src_rate.max(1) as f64 * 1000.0)
}

/// Free the loaded song and stop playback.
pub fn engine_unload() {
    let sh = engine();
    sh.playing.store(false, Relaxed);
    *sh.data.lock().unwrap() = None;
}

pub fn engine_play() {
    let sh = engine();
    let pos = f64::from_bits(sh.playhead.load(Relaxed)) as u64;
    if pos + 1 >= sh.frames.load(Relaxed) {
        sh.playhead.store((0.0f64).to_bits(), Relaxed); // restart from the top
    }
    sh.playing.store(true, Relaxed);
}

pub fn engine_pause() {
    engine().playing.store(false, Relaxed);
}

pub fn engine_seek_ms(ms: f64) {
    let sh = engine();
    let rate = sh.src_rate.load(Relaxed).max(1) as f64;
    let frames = sh.frames.load(Relaxed) as f64;
    let frame = (ms / 1000.0 * rate).clamp(0.0, frames);
    sh.playhead.store(frame.to_bits(), Relaxed);
}

pub fn engine_position_ms() -> f64 {
    let sh = engine();
    let pos = f64::from_bits(sh.playhead.load(Relaxed));
    pos / sh.src_rate.load(Relaxed).max(1) as f64 * 1000.0
}

pub fn engine_duration_ms() -> f64 {
    let sh = engine();
    sh.frames.load(Relaxed) as f64 / sh.src_rate.load(Relaxed).max(1) as f64 * 1000.0
}

pub fn engine_is_playing() -> bool {
    engine().playing.load(Relaxed)
}

/// Render the loaded song's current mix — exactly as configured and heard — to a
/// 24-bit stereo WAV at `dest`, at the song's own sample rate. Offline and
/// non-destructive: it clones the decoded song + snapshots the live params, runs
/// the same [`mix_frame`] DSP as playback on its own state, and never touches the
/// SD card or the live audio thread (so playback keeps running during export).
/// Returns the path written.
pub fn export_wav(dest: String) -> Result<String, String> {
    let sh = engine();
    // Clone the Arc under the lock, then release it so the audio callback's
    // try_lock is never starved during the (longer) render below.
    let data = {
        let g = sh
            .data
            .lock()
            .map_err(|_| "audio state is poisoned".to_string())?;
        g.as_ref().cloned()
    }
    .ok_or_else(|| "no song loaded to export".to_string())?;

    let total = data.frames;
    if total == 0 {
        return Err("the loaded song is empty".to_string());
    }
    let src_rate = data.src_rate.max(1);
    let fs = src_rate as f32;
    let n = data.strips.len();
    let p = &sh.params;

    // Fresh DSP state, independent of the live audio thread.
    let mut dsp = [StripDsp::default(); MAX_STRIPS];
    let mut limiter = Limiter::default();
    let mut room: [Reverb; MAX_STRIPS] = std::array::from_fn(|_| Reverb::new(fs));
    let mut vocal: [Reverb; MAX_STRIPS] = std::array::from_fn(|_| Reverb::new(fs));
    // Per-strip DELAY line + AMBIENT plate; time/mode are constant across the
    // render, applied per strip from the saved values in the setup loop below.
    let mut delay: [DelayBus; MAX_STRIPS] = std::array::from_fn(|_| DelayBus::new(fs));
    let mut delay_verb: [Reverb; MAX_STRIPS] = std::array::from_fn(|_| make_delay_verb(fs));

    // Master chain snapshot (constant for the whole render).
    let master = f32::from_bits(p.master.load(Relaxed));
    let lim_on = p.limiter_on.load(Relaxed);
    let loudness = f32::from_bits(p.loudness.load(Relaxed)).clamp(0.0, 1.0);
    let monitor =
        f32::from_bits(sh.monitor.load(Relaxed)) * 10f32.powf(loudness * LOUD_MAX_DB / 20.0);
    let lim_atk = (-1.0 / (fs * LIM_ATTACK_S)).exp();
    let lim_rel = (-1.0 / (fs * LIM_RELEASE_S)).exp();
    let sc_hpf_co = high_pass(fs, COMP_SC_HPF_HZ, std::f32::consts::FRAC_1_SQRT_2);
    let any_solo = (0..n).any(|i| p.solo[i].load(Relaxed));

    // Per-strip EQ/comp/sends + amp/pan, resolved once (params don't move during
    // an export). Mirrors fill's per-buffer setup, including per-strip BYPASS.
    let mut eq_co: [Option<[Coeffs; 4]>; MAX_STRIPS] = [None; MAX_STRIPS];
    let mut comp_fast_set: [Option<CompSet>; MAX_STRIPS] = [None; MAX_STRIPS];
    let mut comp_slow_set: [Option<CompSet>; MAX_STRIPS] = [None; MAX_STRIPS];
    let mut send_r = [0.0f32; MAX_STRIPS];
    let mut send_v = [0.0f32; MAX_STRIPS];
    let mut send_d = [0.0f32; MAX_STRIPS];
    let mut amp = [0.0f32; MAX_STRIPS];
    let mut pan = [0.0f32; MAX_STRIPS];
    for si in 0..n {
        let bypass = p.bypass[si].load(Relaxed);
        send_r[si] = if bypass {
            0.0
        } else {
            f32::from_bits(p.send_room[si].load(Relaxed))
        };
        send_v[si] = if bypass {
            0.0
        } else {
            f32::from_bits(p.send_vocal[si].load(Relaxed))
        };
        send_d[si] = if bypass {
            0.0
        } else {
            f32::from_bits(p.send_delay[si].load(Relaxed))
        };
        delay[si].set_time_s(f32::from_bits(p.delay_time[si].load(Relaxed)), fs);
        delay[si].set_mode(p.delay_mode[si].load(Relaxed), fs);
        if send_r[si] > 0.0 {
            let (zi, u) = voice_zone(send_r[si]);
            room[si].set_voice(&ROOM_VOICES[zi]);
            room[si].wet = wet_gain(u, ROOM_MIX[zi]);
            room[si].ring = room[si].ring_max;
        }
        if send_v[si] > 0.0 {
            let (zi, u) = voice_zone(send_v[si]);
            vocal[si].set_voice(&VOCAL_VOICES[zi]);
            vocal[si].wet = wet_gain(u, VOCAL_MIX[zi]);
            vocal[si].ring = vocal[si].ring_max;
        }
        if !bypass {
            eq_co[si] = strip_coeffs(
                fs,
                f32::from_bits(p.eq_low[si].load(Relaxed)),
                f32::from_bits(p.eq_lo_freq[si].load(Relaxed)),
                f32::from_bits(p.eq_mw_freq[si].load(Relaxed)),
                f32::from_bits(p.eq_mw_amt[si].load(Relaxed)),
                f32::from_bits(p.eq_mn_freq[si].load(Relaxed)),
                f32::from_bits(p.eq_mn_amt[si].load(Relaxed)),
                f32::from_bits(p.eq_hi_freq[si].load(Relaxed)),
                f32::from_bits(p.eq_hi_amt[si].load(Relaxed)),
            );
            comp_fast_set[si] = comp_set_for(
                f32::from_bits(p.comp_fast[si].load(Relaxed)),
                fs,
                COMP_FAST_ATTACK_S,
                COMP_FAST_RELEASE_S,
                COMP_FAST_RELEASE_S,
                COMP_FAST_RATIO,
                COMP_FAST_KNEE_DB,
                COMP_FAST_DRIVE,
            );
            comp_slow_set[si] = comp_set_for(
                f32::from_bits(p.comp_slow[si].load(Relaxed)),
                fs,
                COMP_SLOW_ATTACK_S,
                COMP_SLOW_RELEASE_FAST_S,
                COMP_SLOW_RELEASE_SLOW_S,
                COMP_SLOW_RATIO,
                COMP_SLOW_KNEE_DB,
                COMP_SLOW_DRIVE,
            );
        }
        let silenced = p.mute[si].load(Relaxed) || (any_solo && !p.solo[si].load(Relaxed));
        amp[si] = if silenced {
            0.0
        } else {
            f32::from_bits(p.gain[si].load(Relaxed))
        };
        pan[si] = f32::from_bits(p.pan[si].load(Relaxed));
    }

    // Render every frame through the shared mix path at the source rate (frac 0).
    let mut pcm: Vec<i32> = Vec::with_capacity(total * 2);
    for i in 0..total {
        let (l, r) = mix_frame(
            &data, i, 0.0, &amp, &pan, &eq_co, &comp_fast_set, &comp_slow_set,
            &send_r, &send_v, &send_d, &sc_hpf_co, &mut dsp, &mut room, &mut vocal,
            &mut delay, &mut delay_verb, master, monitor, lim_on, lim_atk, lim_rel,
            &mut limiter,
        );
        pcm.push(to_i24(l));
        pcm.push(to_i24(r));
    }

    write_wav24(&dest, src_rate, &pcm).map_err(|e| format!("failed to write {dest}: {e}"))?;
    Ok(dest)
}

/// Map a clamped [-1.0, 1.0] sample to a signed 24-bit integer.
#[inline]
fn to_i24(x: f32) -> i32 {
    (x.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32
}

/// Write interleaved stereo 24-bit PCM (`pcm` = L,R,L,R… as 24-bit values held in
/// i32) to a canonical PCM `.wav`. Minimal hand-rolled writer — no extra crate.
fn write_wav24(path: &str, rate: u32, pcm: &[i32]) -> std::io::Result<()> {
    use std::io::Write;
    let channels: u16 = 2;
    let bits: u16 = 24;
    let bytes_per_sample: u32 = 3;
    let block_align: u16 = channels * bits / 8; // 6 bytes/frame (WAV fmt: u16)
    let byte_rate: u32 = rate * block_align as u32;
    let data_len: u32 = (pcm.len() as u32) * bytes_per_sample;
    let riff_len: u32 = 36 + data_len;

    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(b"RIFF")?;
    f.write_all(&riff_len.to_le_bytes())?;
    f.write_all(b"WAVE")?;
    f.write_all(b"fmt ")?;
    f.write_all(&16u32.to_le_bytes())?; // PCM fmt chunk size
    f.write_all(&1u16.to_le_bytes())?; // audio format = PCM
    f.write_all(&channels.to_le_bytes())?;
    f.write_all(&rate.to_le_bytes())?;
    f.write_all(&byte_rate.to_le_bytes())?;
    f.write_all(&block_align.to_le_bytes())?;
    f.write_all(&bits.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    for &s in pcm {
        // Low 3 bytes of the i32 are the little-endian two's-complement 24-bit.
        let le = s.to_le_bytes();
        f.write_all(&le[0..3])?;
    }
    f.flush()?;
    Ok(())
}

#[cfg(test)]
mod wav_tests {
    use super::{to_i24, write_wav24};

    fn u16le(b: &[u8]) -> u16 {
        u16::from_le_bytes([b[0], b[1]])
    }
    fn u32le(b: &[u8]) -> u32 {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    #[test]
    fn writes_a_canonical_24bit_header() {
        // 3 stereo frames = 6 samples.
        let pcm: Vec<i32> = vec![to_i24(0.0), to_i24(1.0), to_i24(-1.0), to_i24(0.5), 0, 0];
        let mut path = std::env::temp_dir();
        path.push("tascam_wav_test.wav");
        let path = path.to_string_lossy().to_string();
        write_wav24(&path, 44_100, &pcm).unwrap();
        let d = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(&d[0..4], b"RIFF");
        assert_eq!(&d[8..12], b"WAVE");
        assert_eq!(&d[12..16], b"fmt ");
        assert_eq!(u32le(&d[16..20]), 16, "PCM fmt chunk size");
        assert_eq!(u16le(&d[20..22]), 1, "audio format = PCM");
        assert_eq!(u16le(&d[22..24]), 2, "channels");
        assert_eq!(u32le(&d[24..28]), 44_100, "sample rate");
        assert_eq!(u32le(&d[28..32]), 44_100 * 6, "byte rate");
        assert_eq!(u16le(&d[32..34]), 6, "block align (u16, not u32)");
        assert_eq!(u16le(&d[34..36]), 24, "bits per sample");
        // The data chunk must sit exactly at offset 36, with a correct length,
        // and the file must be exactly header(44) + payload with nothing extra.
        assert_eq!(&d[36..40], b"data", "data tag at the right offset");
        let data_len = u32le(&d[40..44]);
        assert_eq!(data_len, (pcm.len() as u32) * 3);
        assert_eq!(d.len() as u32, 44 + data_len, "no stray trailing bytes");
        assert_eq!(u32le(&d[4..8]), 36 + data_len, "RIFF length");
        // Full-scale sample maps to the 24-bit max; negative round-trips.
        assert_eq!(to_i24(1.0), 8_388_607);
        assert_eq!(to_i24(-1.0), -8_388_607);
    }
}

/// One cheap call per UI tick: `[position_ms, playing (0/1), level]`.
pub fn engine_poll() -> Vec<f64> {
    let sh = engine();
    let pos = f64::from_bits(sh.playhead.load(Relaxed)) / sh.src_rate.load(Relaxed).max(1) as f64
        * 1000.0;
    let playing = if sh.playing.load(Relaxed) { 1.0 } else { 0.0 };
    let level_l = f32::from_bits(sh.peak.load(Relaxed)) as f64;
    let level_r = f32::from_bits(sh.peak2.load(Relaxed)) as f64;
    vec![pos, playing, level_l, level_r]
}

/// Recent output peak (0..1) for the master meter.
pub fn engine_level() -> f64 {
    f32::from_bits(engine().peak.load(Relaxed)) as f64
}

pub fn engine_set_gain(strip: u32, value: f64) {
    let sh = engine();
    if (strip as usize) < MAX_STRIPS {
        sh.params.gain[strip as usize]
            .store((value as f32).clamp(0.0, 1.5).to_bits(), Relaxed);
    }
}

pub fn engine_set_pan(strip: u32, value: f64) {
    let sh = engine();
    if (strip as usize) < MAX_STRIPS {
        sh.params.pan[strip as usize]
            .store((value as f32).clamp(-1.0, 1.0).to_bits(), Relaxed);
    }
}

pub fn engine_set_mute(strip: u32, mute: bool) {
    let sh = engine();
    if (strip as usize) < MAX_STRIPS {
        sh.params.mute[strip as usize].store(mute, Relaxed);
    }
}

pub fn engine_set_solo(strip: u32, solo: bool) {
    let sh = engine();
    if (strip as usize) < MAX_STRIPS {
        sh.params.solo[strip as usize].store(solo, Relaxed);
    }
}

/// Bypass a strip's processing (EQ + both compressors + reverb sends) so it
/// plays dry — gain and pan still apply. Used by the BYPASS button and its
/// hover-momentary audition. Settings are unchanged; only playback is affected.
pub fn engine_set_bypass(strip: u32, bypass: bool) {
    let sh = engine();
    if (strip as usize) < MAX_STRIPS {
        sh.params.bypass[strip as usize].store(bypass, Relaxed);
    }
}

/// Set a strip's full channel EQ at once (normalized knob values): shelf/bell
/// amounts in -1..1, mid sweeps in 0..1, and the high-shelf corner in Hz.
/// Two mid bands — a wide bell and a narrow notch — plus the low and high
/// shelves. The UI holds separate values per WIDE/NARROW and 10K/7K selection
/// and pushes the resulting bands here.
#[allow(clippy::too_many_arguments)]
pub fn engine_set_eq(
    strip: u32,
    low: f64,
    low_freq: f64,
    mid_wide_freq: f64,
    mid_wide_amt: f64,
    mid_narrow_freq: f64,
    mid_narrow_amt: f64,
    high_freq: f64,
    high_amt: f64,
) {
    let sh = engine();
    let s = strip as usize;
    if s < MAX_STRIPS {
        sh.params.eq_low[s].store((low as f32).clamp(-1.0, 1.0).to_bits(), Relaxed);
        sh.params.eq_lo_freq[s].store((low_freq as f32).clamp(40.0, 400.0).to_bits(), Relaxed);
        sh.params.eq_mw_freq[s].store((mid_wide_freq as f32).clamp(0.0, 1.0).to_bits(), Relaxed);
        sh.params.eq_mw_amt[s].store((mid_wide_amt as f32).clamp(-1.0, 1.0).to_bits(), Relaxed);
        sh.params.eq_mn_freq[s].store((mid_narrow_freq as f32).clamp(0.0, 1.0).to_bits(), Relaxed);
        sh.params.eq_mn_amt[s].store((mid_narrow_amt as f32).clamp(-1.0, 1.0).to_bits(), Relaxed);
        sh.params.eq_hi_freq[s].store((high_freq as f32).clamp(1_000.0, 20_000.0).to_bits(), Relaxed);
        sh.params.eq_hi_amt[s].store((high_amt as f32).clamp(-1.0, 1.0).to_bits(), Relaxed);
    }
}

/// Set a strip's two compressor amounts (0 = off … 1 = hardest), applied in
/// series: FAST (1176) then SLOW (LA-2A). The UI keeps a value per voice and
/// pushes both; either at 0 is bypassed.
pub fn engine_set_comp(strip: u32, fast: f64, slow: f64) {
    let sh = engine();
    let s = strip as usize;
    if s < MAX_STRIPS {
        sh.params.comp_fast[s].store((fast as f32).clamp(0.0, 1.0).to_bits(), Relaxed);
        sh.params.comp_slow[s].store((slow as f32).clamp(0.0, 1.0).to_bits(), Relaxed);
    }
}

/// Set a strip's reverb send level (0..1) for a bus: 0 = ROOM, 1 = VOCAL.
pub fn engine_set_reverb_send(strip: u32, bus: u32, value: f64) {
    let sh = engine();
    let s = strip as usize;
    if s >= MAX_STRIPS {
        return;
    }
    let v = (value as f32).clamp(0.0, 1.0).to_bits();
    match bus {
        0 => sh.params.send_room[s].store(v, Relaxed),
        1 => sh.params.send_vocal[s].store(v, Relaxed),
        _ => {}
    }
}

/// Set a strip's send level (0..1) into the shared DELAY bus.
pub fn engine_set_delay_send(strip: u32, value: f64) {
    let sh = engine();
    let s = strip as usize;
    if s < MAX_STRIPS {
        sh.params.send_delay[s].store((value as f32).clamp(0.0, 1.0).to_bits(), Relaxed);
    }
}

/// Set a strip's DELAY repeat time, in seconds (clamped to the line's range).
pub fn engine_set_delay_time(strip: u32, seconds: f64) {
    let sh = engine();
    let s = strip as usize;
    if s < MAX_STRIPS {
        let t = (seconds as f32).clamp(DELAY_MIN_S, DELAY_MAX_S);
        sh.params.delay_time[s].store(t.to_bits(), Relaxed);
    }
}

/// Set a strip's DELAY character: 0 = SLAP, 1 = ECHO, 2 = AMBIENT.
pub fn engine_set_delay_mode(strip: u32, mode: u32) {
    let sh = engine();
    let s = strip as usize;
    if s < MAX_STRIPS {
        sh.params.delay_mode[s].store(mode.min(DELAY_MODES.len() as u32 - 1), Relaxed);
    }
}

/// Override the preview monitor gain (linear). Auto-set per song on load;
/// exposed for a future manual trim.
pub fn engine_set_monitor(value: f64) {
    engine()
        .monitor
        .store((value as f32).clamp(0.0, MON_MAX).to_bits(), Relaxed);
}

pub fn engine_set_master(value: f64) {
    engine()
        .params
        .master
        .store((value as f32).clamp(0.0, 1.5).to_bits(), Relaxed);
}

/// Engage or bypass the master brickwall limiter (preview only; the card is
/// never written). Off lets peaks run up to the final safety clamp.
pub fn engine_set_limiter(enabled: bool) {
    engine().params.limiter_on.store(enabled, Relaxed);
}

/// Monitor LOUDNESS (0..1): extra makeup drive into the limiter. 0 is clean and
/// dynamic; 1 drives the mix hard for a commercial, maximised feel. Preview-only.
pub fn engine_set_loudness(amount: f64) {
    engine()
        .params
        .loudness
        .store((amount as f32).clamp(0.0, 1.0).to_bits(), Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tascam_core::device::{DeviceProfile, OP1_FIELD, TASCAM};

    #[test]
    fn pack_strips_tascam_matches_the_old_hard_coded_layout() {
        // Was: 6 mono buffers [0..5], then stereo 7/8 = [6,7], 9/10 = [8,9].
        let (strips, nbufs) = pack_strips(&TASCAM.console_strips());
        assert_eq!(nbufs, 10);
        assert_eq!(strips.len(), 8);
        for (i, s) in strips[0..6].iter().enumerate() {
            assert!(!s.stereo);
            assert_eq!(s.tracks, vec![i]);
        }
        assert!(strips[6].stereo && strips[6].tracks == vec![6, 7]);
        assert!(strips[7].stereo && strips[7].tracks == vec![8, 9]);
    }

    #[test]
    fn pack_strips_op1_field_is_four_stereo_pairs() {
        let (strips, nbufs) = pack_strips(&OP1_FIELD.console_strips());
        assert_eq!(nbufs, 8);
        assert_eq!(strips.len(), 4);
        assert!(strips.iter().all(|s| s.stereo));
        assert_eq!(strips[0].tracks, vec![0, 1]);
        assert_eq!(strips[3].tracks, vec![6, 7]);
    }

    /// Decode a real OP-1 Field tape track end to end, when one is pointed at via
    /// `OP1_TEST_WAV` (read-only). Skipped otherwise, so it's portable; run it
    /// against a real `track_n.wav` to confirm the 32-bit/stereo decode + L/R
    /// split actually work on hardware data.
    #[test]
    fn decode_real_op1_track_if_present() {
        let Ok(path) = std::env::var("OP1_TEST_WAV") else {
            return; // no device pointed at — skip
        };
        let (l, r, rate) = decode_wav_stereo(&path).expect("decode OP-1F track");
        assert_eq!(rate, 44_100);
        assert!(!l.is_empty() && l.len() == r.len());
        // Real audio isn't pure silence on both channels.
        assert!(l.iter().chain(r.iter()).any(|&s| s.abs() > 1e-6));
    }
}

#[cfg(test)]
mod delay_tests {
    use super::{make_delay_verb, DelayBus, DELAY_MODES};

    #[test]
    fn time_maps_to_samples() {
        let mut d = DelayBus::new(48_000.0);
        d.set_time_s(0.5, 48_000.0);
        assert_eq!(d.samps, 24_000);
        // Clamped to the bus range, never 0 or past the buffer.
        d.set_time_s(0.0, 48_000.0);
        assert!(d.samps >= 1);
        d.set_time_s(99.0, 48_000.0);
        assert!(d.samps < d.buf.len());
    }

    #[test]
    fn modes_set_character() {
        let mut d = DelayBus::new(48_000.0);
        d.set_mode(0, 48_000.0); // SLAP
        assert_eq!(d.fb, 0.0);
        assert_eq!(d.to_verb, 0.0);
        d.set_mode(2, 48_000.0); // AMBIENT
        assert_eq!(d.fb, DELAY_MODES[2].feedback);
        assert!(d.to_verb > 0.0);
        d.set_mode(99, 48_000.0); // out of range clamps to last
        assert_eq!(d.fb, DELAY_MODES[2].feedback);
    }

    #[test]
    fn slapback_is_a_single_repeat() {
        let fs = 48_000.0;
        let mut d = DelayBus::new(fs);
        d.set_mode(0, fs); // feedback 0 → exactly one echo
        d.set_time_s(0.01, fs); // 480 samples
        let n = d.samps;
        assert!(d.process(1.0).abs() < 1e-6); // impulse in, nothing out yet
        for _ in 1..n {
            assert!(d.process(0.0).abs() < 1e-6);
        }
        assert!(d.process(0.0) > 0.5); // the single repeat lands at `samps`
        // No regeneration: it rings out, never a second strong repeat.
        let mut peak = 0.0f32;
        for _ in 0..(2 * n) {
            peak = peak.max(d.process(0.0).abs());
        }
        assert!(peak < 1e-6);
    }

    #[test]
    fn delay_verb_builds() {
        let r = make_delay_verb(44_100.0);
        assert!(r.wet > 0.0);
    }

    #[test]
    fn send_gate_opens_and_shuts() {
        let fs = 48_000.0;
        let mut d = DelayBus::new(fs);
        // Starts shut (no delay until a send opens it).
        assert_eq!(d.gate, 0.0);
        // Holding the send open drives the gate up toward 1 (~40 ms constant,
        // so ~200 ms is comfortably open).
        for _ in 0..(fs as usize / 5) {
            d.step_gate(true);
        }
        assert!(d.gate > 0.99, "gate should open to ~1 ({})", d.gate);
        // Shutting the send fades the gate back toward 0 (kills a lingering tail).
        for _ in 0..(fs as usize / 5) {
            d.step_gate(false);
        }
        assert!(d.gate < 0.01, "gate should shut to ~0 ({})", d.gate);
    }
}
