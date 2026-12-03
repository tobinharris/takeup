# Takeup — Product & Technical Plan

> A desktop (later mobile) app for managing, renaming, previewing and mixing songs
> recorded on TASCAM Model-series recorders (Model 12 / 16 / 24). A friendlier,
> safer alternative to TASCAM's own Audio File Manager.

Status: **macOS v1 in active build.** Core + CLI, Flutter shell, rename/browse/
preview, a real-time **mixer console** (milestone 5), **WAV import +
References** (milestone 6), **multi-device profiles** (milestone 12: OP-1 Field,
hardware-confirmed), a **mixer polish round** (milestone 13: super channel,
per-track delay, song notes, cheat sheets, level-matched comp) and **Tapelet**
as a third device (milestone 14, now v3) are done; re-time, theming, packaging remain.
macOS desktop is v1.

---

## 1. Why this exists

TASCAM's own Audio File Manager renames song *folders* but not the per-track
WAV files inside them, and offers no undo. We already built a Python tool that
fixes this safely (`tascam_rename.py`), after learning the real-world gotchas:

- Track files are named `01_<NAME>_TRnn.wav` (nn = 01–12); `<NAME>` must match
  the song folder name.
- Files on the card carry the macOS **`uchg` (immutable)** flag — "locked".
- Some folders end up with **both** the real audio (old name) *and* a full set
  of empty (~5548-byte) placeholder tracks already bearing the folder name — a
  botched rename that must be handled, not blindly overwritten.
- `song.sys` is an undocumented binary and contains **no filenames** — renaming
  WAVs is therefore safe, and *cloning* `song.sys` verbatim to seed a new song
  works (hardware-confirmed, see §7 milestone 6); *editing/decoding* it is still
  out of scope for v1.
- TASCAM warns: never add/alter/delete files inside **`MTR`**. User files belong
  in **`MUSIC`** (subfolders allowed up to 2 levels).

The product turns that hard-won knowledge into a polished, safe, undoable app.

**Headline differentiator: nothing is ever unrecoverable.** Every mutation is a
reversible, journaled command.

---

## 2. Scope & phased roadmap

| Phase | Platform | Deliverable |
|------|----------|-------------|
| **v1.0** | macOS | File manager: detect cards, browse MTR songs, per-song file preview, batch rename with **instant apply + undo/redo**, lock/unlock, safety guards, copy/export songs. |
| **v1.x** | Windows | Reuse Rust core; swap lock mechanism (`uchg` → read-only attribute); Microsoft Store / signed installer. |
| **v2** | mac/win | Audio preview: waveforms, single-track audition, scrub. |
| **v3** | mac/win | **Playback mixer / mini-DAW**: 12-channel strip (gain, pan, mute, solo, EQ), master bus, transport, **bounce-to-stereo → MUSIC folder**. |
| **v4** | iPadOS/iOS | Companion: sandbox-aware (Files / USB-C card reader, security-scoped bookmarks; no `uchg`). |

v1.0 is essentially productising `tascam_rename.py`.

---

## 3. Tech stack

**Flutter (UI, all platforms) + Rust core via `flutter_rust_bridge`.**

- **Flutter / Dart** — one UI codebase for macOS → Windows → iPad. State: Riverpod.
- **`tascam_core` (Rust)** — domain model, filename parsing, command + undo engine,
  safety rules, filesystem abstraction. Portable to every target, fully unit-tested.
- **`tascam_audio` (Rust, from v2)** — `cpal` (audio I/O) + `symphonia` (WAV decode)
  + a small mixer graph (per-channel gain/pan/mute/solo, biquad EQ, master). Real-time
  audio without dropping to C++/JUCE; same code on mac/win/iOS.

**Rejected alternatives:** JUCE (C++ UI rebuild), pure-Flutter audio (no real-time
mixer), native Swift (fragments Windows).

### Architecture (3 layers)

```
Flutter app  ──FRB──▶  tascam_core (Rust)  ──▶  Filesystem trait (RealFs / MemFs for tests)
   UI, state            model · scan · CommandStack · safety
                        tascam_audio (Rust): cpal · symphonia · mixer/DSP · meters ──▶ UI
```

### Command pattern (the undo model)

Each command returns a **receipt** describing exactly what it did, so undo is
precise rather than reconstructed — the first-class version of the undo *script*
the Python tool emits.

```rust
trait Command {
    fn preview(&self, ctx: &Ctx) -> Plan;              // dry-run → UI preview
    fn apply(&self, ctx: &mut Ctx) -> Result<Receipt>; // instant, on disk
    fn revert(ctx: &mut Ctx, r: &Receipt) -> Result<()>;
}
// RenameSong { folder, new_name } → Receipt { renames[], moved_placeholders[], lock_changes[] }
```

A `CommandStack` gives Cmd+Z / Cmd+Shift+Z. The stack is **journaled to disk** so a
crash or a yanked card is still recoverable.

---

## 4. Distribution

- **Free & open source (MIT),** credited to Tobes (Bear and Puma).
- **v1 ships direct (not Mac App Store).** A card manager needs broad external-volume
  access + `chflags`; MAS sandboxing fights that. Distribute a **notarized DMG**
  (Developer ID signing + notarization). MAS can be a later second channel.
- **Signed Mac build** offered pay-what-you-want (free included), with optional
  sponsor links. Commercial/payment specifics are kept out of the public repo.
- **Windows (later):** code-signing + signed installer.
- **Supporting:** landing page (takeupapp.com via GitHub Pages), support docs,
  privacy page, opt-in crash reporting.

---

## 5. Risks & constraints

- **Trademark:** do **not** name it "TASCAM …" or use their logo. Pick an own name,
  describe as *"for TASCAM Model-series recorders"*, include a "not affiliated" notice.
- **Name = Takeup** (own name chosen; home at takeupapp.com, GitHub Pages; MIT;
  credited to Tobes / Bear and Puma). Bundle id
  `com.bearandpuma.takeup`; user-facing strings, display name and storage dirs
  (`~/Library/.../Takeup/`) all renamed. **Deferred:** the internal package slugs
  `tascam_manager` (Dart) and `rust_lib_tascam_manager` (Rust bridge crate) are
  still the old names — a mechanical but fragile rename (pubspec/Cargo, podspec
  filenames, gradle/CMake, and the FRB-generated FFI symbols → needs a full
  codegen regen + clean rebuild). Do it in a dedicated branch, not user-visible.
- **`song.sys`:** don't *decode or edit* it in v1 (rename is safe without it;
  reorder/delete-track would require decoding it — separate, risky R&D). We do
  now **clone it byte-for-byte** from an existing song to create a new empty
  song (milestone 6) — confirmed to mount/record/play on a real Model 12. One
  cosmetic quirk: the created song inherits the template's record date.
- **Data-loss safety is the whole value prop:** build a corpus of real card layouts
  (anonymized fixtures), test the core hard, dry-run everything, journal every mutation.
- **Confirm WAV spec** the Model writes (sample rate / bit depth) before the audio engine.
- **exFAT / platform quirks:** lock mechanisms, timestamps, filename Unicode differ
  mac ↔ win — hide behind the filesystem trait.
- **Timestamps (ordering + re-time) — card inspected 2026-11-07, confirmed:**
  each per-song time signal lives in **two** places, both set from the recorder's
  clock at record time:
  1. the WAV/folder **mtime**, and
  2. a **BWF `bext` chunk inside every track WAV**, holding `Originator`
     (`"TASCAM Model12"`) + `OriginationDate` + `OriginationTime`
     (e.g. `2000-11-04` / `04:31:34`).
  `song.sys` is a 2 KB opaque blob — left alone. There is **no device-clock /
  time-set file on the card** (the clock is the recorder's internal RTC), so the
  app can correct the *files'* dates but not the device. A wrong recorder clock
  offsets everything by a *constant*, so sorting by mtime already gives correct
  "most-recent-first" ordering (shipped). **Re-time** = apply a fixed offset to
  **both** the mtime and the `bext` date/time, through the command/undo engine;
  `FileSystem` needs `get_mtime`/`set_mtime` (RealFs + MemFs), and editing the
  `bext` field means a small in-place WAV header write (files are locked →
  reuse the unlock→write→relock dance). Auto-names like `001121_0001` also encode
  the date but are just strings now — **do not** rewrite them.
- **Model detection (future):** the `bext` `Originator` string is the real model
  name, so the header's "Model 12" label could be *detected* from one track
  header instead of hard-coded.

---

## 6. Repository layout (target)

```
tascam-util/
  PLAN.md                     # this file
  legacy/                     # the original Python tool (reference / dogfood)
    tascam_rename.py
  core/                       # Rust workspace
    Cargo.toml
    tascam_core/              # domain library
    tascam_cli/               # CLI that dogfoods the core (replaces the Python tool)
  app/                        # Flutter app (added when UI work starts)
  fixtures/                   # anonymized card layouts for tests
```

---

## 7. Milestones

1. ✅ **Core + CLI:** `scan`, `fix --apply`, `undo` in Rust, with unit tests on an
   in-memory filesystem covering simple rename, dual-folder placeholders, and lock
   round-trips. CLI dogfoods the core.
2. ✅ **Flutter shell:** Flutter + flutter_rust_bridge wired to `tascam_core`;
   `scan_songs` → song-list UI with status badges. Runtime bridge test passing.
3. ✅ **Rename UX:** free-text inline rename (folder **and** tracks together),
   live preview of every change, confirm prompt, undo/redo, re-scan after apply.
   Core gained `validate_name`, folder-rename in `RenameSong`/`Receipt`, `redo`,
   and a redo stack on `CommandStack` (10 unit tests). Bridged to Dart as
   `preview_rename` / `apply_rename` / `undo` / `redo` / `validate_song_name`.
4. ✅ **Browse + preview UX:** done this round —
   - **Search** box (live name filter) + **sort** (Most recent / Name / Needs
     attention); recency uses a new `mtime` carried on `Entry`/`Song`/`SongDto`
     (`get_mtime` TODO on `FileSystem` still pending for re-time).
   - **Audio preview** on a per-song detail page: `render_mix` (Rust shells
     `ffmpeg` to sum the recorded mono 24-bit/44.1k tracks → cached stereo temp
     WAV, read-only on the card) + per-track play, via `just_audio`; transport
     with play/pause + seek. `list_tracks` Rust API.
   - **Inline rename** everywhere: list rows and the detail header title both edit
     in place (same validate→preview→confirm→apply path, shared undo stack). ✓/✕
     affordances show **only when actionable**; **Esc** cancels.
   - **Device header + hero:** `_DeviceHeader` shows a studio-desk hero
     (`assets/hero_bg.jpg`) with the Model 12 (`assets/model12_device.png`, white
     knocked out) resting on it; title, **settings** dialog (set SD/MTR folder),
     red "!" badge when unset, and a live **offline indicator** (3 s poll of
     `Directory.existsSync`). `_cardOnline` is the hook for offline gating later.
   - **Re-time** tool (shift mtime + `bext` date/time by a fixed offset) is
     **still pending** — see §5. This is the main unfinished piece of (4).
5. ✅ **Mixer UI + real-time engine** (branch `milestone-5-mixer-console`): the
   detail page is now a full channel-strip console over a live mix. v2/v3 pulled
   forward and the ffmpeg-render stopgap replaced by a real Rust engine.
   - **Real-time audio engine** (`app/rust/src/api/engine.rs`): `cpal` output +
     `symphonia` WAV decode, tracks decoded to an in-memory PCM cache (off-card,
     under Caches), mixed per audio callback. Per-channel gain/pan/mute/solo with
     peak/RMS **meters** streamed to the UI. All card reads are read-only.
   - **Per-strip DSP:** 4-band `StripEq` (biquads) incl. a sweepable **notch**
     mode with LCD value readouts; a two-stage compressor chain (**FAST** 1176-ish
     + **SLOW** LA-2A-ish) with a **sidechain high-pass** on the detector so the
     low-mids don't pump; soft-sat drive; **VERB** room/vocal reverb sends.
   - **Master chain:** master fader → auto monitor gain × **LOUDNESS** drive →
     gated **brickwall limiter** → ±1.0 safety clamp (commercial-ish loudness
     without colouring the monitor path).
   - **Reversible track edits on the card** — move / duplicate / swap a track
     between channels (drag handles; Cmd = duplicate), **Clear channel**, **Phase
     invert** — all through the `Command`/`Receipt`/undo engine (`MoveTrack` etc.
     in `tascam_core`, `MemFs`-tested), so Cmd+Z restores everything.
   - **Non-destructive strip reset** ("Reset strip settings"): clears label, EQ,
     comp, pan, FX to defaults but leaves the audio files and filenames untouched.
   - **Auto-colour track labels** by instrument convention — opt-in per SD card,
     on by default. Needed the app's first **app-wide settings store** (atomic
     `Takeup/app.json` blob; `read_app_settings`/`write_app_settings` in Rust,
     schema in `app/lib/app_settings.dart`), keyed by card path.
   - **Audition UX:** hover a channel's SOLO to audition it (short debounce so a
     stray mouse-pass doesn't glitch; dims the other strips); pressing the **notch**
     EQ knob auto-solos the track while sweeping for problem frequencies.
   - **Persistence:** per-song mixer settings keyed by a content fingerprint
     (`~/Library/Application Support/Takeup/songs/<fp>.json`) + decoded-PCM cache.
   - **Song list polish:** per-song **duration** (read cheaply from one track's WAV
     header), inset row separators, floating toasts over the list (not the console),
     11-char device-name warning + duplicate-name check.
6. ✅ **WAV import + References** (mixer round, continues milestone 5):
   - **Drop-to-import** — drag an audio file from Finder onto a channel to print
     it as a device-valid 24-bit/44.1k mono WAV via a **template splice**: keep
     a slot's real device header (`bext`/`cue`/`LIST`/`fmt`) byte-for-byte,
     append the new PCM, patch the RIFF + `data` sizes. Mono source folds onto a
     mono strip; stereo splits L/R across a stereo pair as **one undo**.
     `ImportTrack`/`ImportTracks` in `tascam_core` (MemFs-tested); decode /
     resample / 24-bit encode (symphonia) in `app/rust/src/api/import.rs`,
     capped at 20 min/track. Confirmed importing onto a real Model 12 song.
   - **Create a song** ("New song" button → defaults to **References**) — clone
     an existing song's `song.sys` + an empty track template into 12 fresh
     `01_<name>_TRnn.wav` slots as one reversible command (`CreateSong`; added
     `FileSystem::remove_dir`, which refuses a non-empty dir, so undo removes the
     folder cleanly). Enforces the 11-char device-name limit; clones only an
     *empty* placeholder, never audio. **Hardware-confirmed** on a Model 12.
   - **References audition box** (master section) — a "vinyl" per non-empty
     reference track, strip-aware (TR1–6 mono; 7/8, 9/10, 11/12 pairs, stereo
     ones badged **ST**), labelled from the reference song's own saved strip
     names. **Hover to audition** (pauses the mix, plays the reference, resumes
     on release, debounced so sweeps don't blip it); **click to pin** it looping
     over the mix; each remembers its playhead and resumes. Independent
     `just_audio` player; stereo pairs played **phase-locked** via a Rust
     `build_stereo_preview` interleave into a cached temp stereo WAV.
   - **Fixtures upgraded** — `fixtures/make_wav.py` now emits faithful, fully
     synthetic device-shaped WAVs (empty = exact 5548-byte template; recorded =
     real 24-bit tone per channel), so a fixture song loads in the mixer **and**
     a dropped WAV can be imported — all on a throwaway card per the safety rule.
   - **Device fact** confirmed from the manual: the card's **MUSIC** folder +
     **SD PLAY mode** is the Model's native **backing-track player** (playback
     only); **MTR** is songs. A future "send reference to MUSIC" is an option.
7. **UI / theme overhaul (next):** a cohesive visual system — colour tokens,
   typography, spacing, component styling — light + dark, building on the hero
   header's look.
8. **Keep-local-cache (later, user-flagged):** download tracks to the laptop for
   offline playback; then queued mutations (renames, re-time) must be clearly
   badged "pending — applies when the card returns", gated on `_cardOnline`.
9. **Re-time** (see §5): `get_mtime`/`set_mtime` + `bext` in-place edit, journaled.
10. **Packaging:** notarized DMG; signed build offered pay-what-you-want.
11. **v2 audio (deeper):** waveforms + audition. **v3 mixer:** channel strip +
    bounce-to-stereo → MUSIC.
12. **Multi-device / OP-1 Field (in progress):** generalise the app from "the
    Model 12" to a **device profile** so the *existing* shell + mixer work
    against other recorders' filesystems. First target: Teenage Engineering
    **OP-1 Field**. We are **not** rebuilding an OP-1F-style UI — same mixing we
    have now, chrome re-skin only.
    - ✅ **The seam — `DeviceProfile` in `tascam_core`** (`device.rs`): `id`,
      `detect`, `songs_root`, `parse_track`, `classify`, `layout`, `caps`,
      `display`, plus `detect_profile`/`all_profiles`/`profile_by_id`.
      `TascamProfile` preserves the original behaviour exactly; `Op1FieldProfile`
      added. Scan is generic via `scan_song_with`/`scan_root_with(&dyn
      DeviceProfile)`; the old `scan_song`/`scan_root` stay as Tascam-default
      wrappers so every existing caller is untouched. 9 MemFs tests; all prior
      suites still green.
    - ✅ **Scan wired, device-aware** (`app/rust/src/api/scan.rs`): `scan_songs`
      detects the profile from the songs root's parent and scans with it
      (fallback: Tascam). Signature unchanged ⇒ **no FRB codegen needed**. CLI
      `scan` is device-aware too and prints the detected device.
    - **OP-1F facts — HARDWARE-CONFIRMED (read-only) 2026-11-14:**
      - Field Kit mounts the device over **NFS** (an ordinary POSIX path), **not
        under `/Volumes`**, at `~/Library/Containers/engineering.teenage.
        fieldkit/Data/Documents/<DEVICE>` (e.g. `OP-1-XXXXXXXX`). `std::fs`/
        `RealFs` read it fine.
      - Disk layout: top level `tapes/ synth/ drum/ mixdown/`; songs under
        `tapes/<name>/`. Tape names are device-lowercased/truncated (e.g.
        `u-turn rubbe`, `lane ribbon`).
      - Each tape: `track_1.wav`..`track_4.wav` (**WAV, not AIFF**), **stereo,
        32-bit PCM, 44.1 kHz** (`fmt`: ch=2, rate=44100, bits=32) + `tape.json`
        + `readme.txt`. There are always 4 track files, so a tape is effectively
        never "Empty".
      - No `song.sys`/`bext`/`uchg`/11-char analogue.
    - **OP-1F has no rename convention:** fixed track names ⇒ songs are always
      `SongStatus::Ok`; "rename" = folder-rename only. NeedsRename/Dual/Ambiguous
      stays Tascam-only.
    - **Capability-gated commands:** `CreateSong`, `ImportTrack`, template
      splice, lock, re-time stay **Tascam-only** behind `caps()`; the UI hides
      them for OP-1F rather than porting them.
    - **Safety / writes:** reads over the NFS mount are normal POSIX and fine
      (the engine already decodes to a local PCM cache, so nothing streams live
      off the device). **Folder-rename looks viable** (Finder renames tapes over
      Field Kit) and is **folder-only** (tracks keep fixed names). Before
      enabling (`caps().write_safe`), confirm our `std::fs::rename` behaves on
      the NFS mount **and** the OP-1F shows the new tape name (watch for an
      on-device name limit, cf. the Model 12's 11-char rule). Never mutate the
      real device without permission (same rule as the SD card); test on
      fixtures first.
    - ✅ **Mixer — OP-1F stems play through the existing (dark) console.**
      `DeviceProfile::console_strips()` is now the single source of truth for
      the strip layout; both the engine (`pack_strips` in `engine.rs`) and the
      UI (`song_layout` FRB API → `MixerState.fromLayout`) build from it, so
      their strip indices always align. Tascam is unchanged (6 mono + 7/8 +
      9/10 → buffers [0..5],[6,7],[8,9]; a unit test pins this). OP-1F = 4
      stereo strips, each one interleaved `track_n.wav` decoded L/R into a pair
      (`decode_wav_stereo`); WAV/32-bit/44.1k so symphonia handles it with **no
      resample**. `engine_load` + `song_layout` detect the device from the
      mount and scan with the profile; the decoded-PCM cache is now
      buffer-count-exact so the two devices' caches can't cross-map. *Deferred
      fun:* a "treat the tape as 8 hard-panned mono channels" view — ignore for
      now. *Not yet device-aware (degrade gracefully for OP-1F, follow-ups):*
      `list_tracks`, saved per-song settings, the ffmpeg whole-mix/References
      render, and track-edit commands (correctly `caps`-gated off).
    - ✅ **Device auto-detect + switcher.** Rust `list_devices()` probes **both**
      `/Volumes/*` (Tascam SD) **and** the Field Kit container
      `~/Library/Containers/engineering.teenage.fieldkit/Data/Documents/*`
      (OP-1F) with `detect_profile`, returning `{device_id, device_name,
      connection, theme_id, mount, songs_root, label}`. Flutter replaces the
      hard-coded `_rootController` default with the detected device: auto-selects
      the last-opened one (persisted as `lastSongsRoot` in `app.json`) else the
      first found, re-detects on the existing 3 s poll (so hot-plug/eject works),
      and the header carries a device picker. The settings dialog stays as a
      manual "set folder" fallback. *Deferred:* a persisted `known_devices` list
      so **offline** devices still appear in the picker.
    - ✅ **Theme — chrome/header only.** `MaterialApp` stays dark (console
      untouched). `_DeviceHeader` branches on `theme_id`: Tascam → the existing
      dark studio hero + "SD Card Inserted"; OP-1F → a **Flutter-drawn** light
      header (brushed-aluminium gradient bar, a row of black/brown/grey/red
      OP-1 key dots, a black LCD with white device name + "USB connected"). No
      photo asset needed.
    - **Phasing:** (a) ✅ seam + device-aware scan (browse works by pointing the
      path at the Field Kit `tapes` folder; hardware-confirmed via CLI); (c) ✅
      mixer 4-stereo-strip layout so the console plays tapes (open a tape via the
      manual path today; **hardware-confirmed playing on a real OP-1 Field**);
      (b) ✅ auto-detect + switcher + OP-1F header (device enumeration confirmed
      on hardware; visual check pending); (d) ✅ folder-rename — device-aware
      `RenameSong`: when `caps().track_rename` is false it renames the folder
      only (tracks keep `track_N.wav`, no lock), and `DeviceProfile::normalize_name`
      lower-cases to match the device's own tape naming. Reversible via the shared
      undo stack; MemFs-tested. The Model-12 name-length caution is gated to
      devices that actually have the limit. *Still to confirm on hardware: a
      rename over the Field Kit NFS mount shows in the OP-1F's own tape list, and
      the device's real name limit.*
    - ✅ **Per-song mix persistence bug (OP-1F):** `song_fingerprint` used the
      Tascam-only `scan_song`, so OP-1F tapes produced no fingerprint and their
      saved mixes were never written/restored ("reset every restart"). Now
      device-aware like the rest. (Caveat: two *empty* tapes with identical track
      sizes could share one settings file — recorded tapes are unique.)
    - ✅ **Light OP-1F mixer skin (extends the original "chrome+header only"):**
      a `ConsoleSkin` InheritedWidget resolves surface tokens to the dark Console
      palette (Tascam) or a light OP-1 set (background/strips/labels), switched on
      the layout's `theme_id`. OP-1-style controls gated on `skin.isOp1`:
      white-collared rotary, square "key + round swell" buttons, plastic-blob
      fader. Master section kept as-is. Tuning (collar width, swell size, blob)
      pending a visual pass on hardware.
    - ✅ **WAV import → per-track channels + Field Kit hand-off.** Dropping a WAV
      on an OP-1F channel now works, and the mixer shows **one stereo strip per
      `track_N.wav` present** (up to 8) so empty placeholder tracks are visible,
      greyed, importable channels (`Op1FieldProfile::console_strips_for`). The
      original `no track slot TR01` error was a profile-blind `scan_song`
      assuming the Model layout — the scan/import path is now profile-aware.
    - **OP-1F mount is READ-ONLY — HARDWARE-CONFIRMED 2026-12-02.** The Field Kit
      NFS mount rejects every write syscall (`O_TRUNC`→`ENOENT`, write+close→
      `EIO`, truncate→`ENOENT`), so we cannot write a tape directly. The import
      therefore **prepares** a device-ready WAV on the Desktop named after the
      target channel (`track_N.wav`), reveals it in Finder, and prompts the user
      to drag it into Field Kit, which performs the real write. Driven by
      `DeviceProfile::import_strategy` (`InFolderRename` for the Model splice;
      `PrepareForExternalImport` for OP-1F). The abandoned
      write-to-device-with-off-device-backup path was stripped.
    - 🐞 **BUG / Milestone 2b — imported track doesn't play on the device.** After
      dragging the prepared file into Field Kit, the OP-1F does **not** play the
      imported audio (it plays fine in our own mixer). Prepared files are
      currently **24-bit** stereo; the device records **16-bit/44.1k** on tape and
      likely needs 16-bit. **Next:** emit 16-bit stereo (or match the device's own
      track WAV format exactly) and re-test on hardware. Also still open: whether
      the OP-1 needs a matching `tape.json` `clips` entry (+ length fixup) to
      recognise the audio at all.
13. ✅ **Mixer polish round (branch `milestone-12-op1-field`):** deepening the
    console into a usable mixing surface. All on real recordings; Rust engine
    changes need a `flutter run` relaunch (not hot-reload).
    - ✅ **"Super channel"** — a per-control detail layer toggled per strip (and
      console-wide) that keeps the strip's exact footprint, revealing the FET
      comp beside the OPT, EQ freq sweeps, a NOTCH band, and the extra sends.
      FX are now **fully per-strip** (the planned master-flip FX rack is retired).
    - ✅ **Per-track DELAY** — `DelayBus` + AMBIENT plate per strip, three modes
      (SLAP/ECHO/AMBIENT) cycled by a plate-style knob, a log-mapped TIME knob
      with per-strip tap tempo and a **BPM readout** beside the ms, and a smoothed
      send gate so DELAY at 0% actually goes quiet.
    - ✅ **Song notes** — a scrap of note paper below the rack, song-scoped; the
      off-card JSON settings file is the source of truth, atomically mirrored to a
      `notes.txt` on the card (additive, never touches audio).
    - ✅ **Mix-reference cheat sheets** — three static reference cards (frequency
      character, ranges, vocal EQ) in a grid beside the notes; pin one to float a
      non-modal enlarged copy bottom-right while mixing. Pure Dart, data redrawn
      in the console's style (source images not shipped).
    - ✅ **Rename-aware console** — renaming a song no longer forces the open
      console to reload; it adopts the new folder in place so copy/move still
      works.
    - ✅ **Level-matched compressor makeup** — the comps restored a *static
      estimate* of lost level, which made conservatively-tracked material jump
      louder. Now each stage tracks the actual average gain reduction and restores
      exactly that (capped +18 dB), so loudness stays matched and A/B is honest.
14. ✅ **Tapelet — third device profile (v1):** the Tapelet recorder app's local
    session folders (`~/Downloads/Tapelet/<timestamp>/`), added via the same
    `DeviceProfile` seam as OP-1F — no engine DSP changes, no FRB regen.
    - **On disk:** flat mount (sessions ARE the subfolders), name + notes in
      `session_metadata.json`, WAVs mono 32-bit float @ 44.1k. Track naming
      evolved across 194 real sessions: earliest `trackN.wav`, a long middle era
      of `NN <input>.wav` (e.g. `01 mic:line:hiz 1.wav`), recent `channel-N.wav`.
    - `TapeletProfile` detects a mount by a subfolder holding
      `session_metadata.json`; new `DeviceProfile::song_name` reads the JSON
      `nameOverride`; `tapelet_read/write_notes` round-trip the `notes` field
      (preserving the rest), so the notes feature works unchanged. Flat-aware
      `detect_profile_for_song` / `_for_root`. Songs are read-only-named (folder
      is a timestamp); header shows a drawn cassette glyph; dark chrome reused.
    - ✅ **v2 — all schemes, one mono channel per track.** v1 handled only
      `channel-N` (as 4 stereo pairs), leaving 153/194 sessions reading Empty.
      The track regex now matches every scheme and the strips follow the tracks a
      session actually has (new session-aware `DeviceProfile::console_strips_for`;
      Tascam/OP-1F unchanged). **188/194 now load**. Repeated song names (same
      song, many takes) are told apart by the **record date** shown per list row
      (parsed from the timestamp folder name).
    - ✅ **v3 — adapter business rules.** (1) **Every `.wav` is a track** except
      `master.wav` / `editing_proxy.wav`: new `DeviceProfile::scan_tracks` seam
      (default = the old per-file loop) lets Tapelet take all its clips —
      including named ones (`Vocal.wav`, `reddit-*.wav`) — and assign a
      positional track number (the engine's join key). **190/194 now load** (the
      4 left are genuinely no-wav). (2) **Rename writes `nameOverride`** in the
      session JSON, not the folder (off the undo stack; name field freeform).
      (3) **`notes.txt` overrides** the JSON `notes` when present. All within the
      profile seam — no FRB regen.
    - **v4 backlog:** smarter filter for imported reference clips / the stereo
      master; stereo-pairing for true stereo sources; `NN <input>` as a strip
      label; Tapelet rename on the undo stack; dedicated theme + device image.

---

## 8. Toolchain status (this machine, as of scaffold)

- Xcode 16.2 + clang ✅
- Rust (rustup) ✅
- Flutter 3.47.9 (Homebrew, at `/opt/homebrew/share/flutter/bin`) ✅
- flutter_rust_bridge_codegen 2.13.0 ✅
- **ffmpeg** 9.0.1 at `/opt/homebrew/bin/ffmpeg` — used by `render_mix`. GUI apps
  launch without the shell PATH, so `mix.rs` probes `/opt/homebrew/bin`,
  `/usr/local/bin`, `/usr/bin` before a bare `ffmpeg`. (Bundling it is a packaging
  task.)
- **Dart deps:** `just_audio` (AVFoundation on macOS — used for the References
  audition player; integrates via **Swift Package Manager**, so it's *not* in
  `Podfile.lock`), `desktop_drop ^0.4.4` (Finder file-drop for WAV import; a
  CocoaPods plugin → needs `pod install`), plus the Rust bridge. Assets:
  `assets/hero_bg.jpg`, `assets/model12_device.png` (regen from `~/Downloads`
  Gemini images via ImageMagick — border + corner `alpha floodfill` to knock out
  white).

**PATH gotchas:** put `/opt/homebrew/share/flutter/bin` **first** (an old Homebrew
`dart` 2.18 otherwise shadows Flutter's bundled Dart). A stray `fvm` in
`/opt/homebrew/bin` pins an old Flutter and breaks `flutter_rust_bridge_codegen`;
keep `/opt/homebrew/bin` off the PATH **when running codegen**. CocoaPods 1.13.0 is
older than recommended (1.16.2) but builds fine for now.

- **codegen** (`flutter_rust_bridge_codegen generate`):
  `PATH=/opt/homebrew/share/flutter/bin:$HOME/.cargo/bin:/usr/bin:/bin:/usr/sbin:/sbin`
  (no `/opt/homebrew/bin`).
- **`flutter run`** when a plugin needs `pod install` (first added: `just_audio`):
  CocoaPods is installed via **asdf** (`~/.asdf/shims/pod`, ruby 3.1.2), and the
  shim re-execs `asdf`, which lives in `/opt/homebrew/bin`. So `flutter run` needs
  BOTH `/opt/homebrew/bin` and `~/.asdf/shims` on PATH — but still with the Flutter
  bin **first** so its bundled Dart wins:
  `PATH=/opt/homebrew/share/flutter/bin:/opt/homebrew/bin:$HOME/.cargo/bin:/usr/bin:/bin:/usr/sbin:/sbin:$HOME/.asdf/shims`.
  Without these, flutter reports "CocoaPods not installed / broken" and skips
  `pod install`, so plugin code won't link.
