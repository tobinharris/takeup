# Takeup

A desktop app for managing, renaming, previewing and mixing songs recorded on
**TASCAM Model-series recorders** (Model 12 / 16 / 24) — a friendlier, safer
alternative to TASCAM's own Audio File Manager. It also reads **OP-1 Field** and
**Tapelet** recordings.

> **Headline principle: nothing is ever unrecoverable.** Every change to a card
> is a reversible, journaled command. The app never leaves a card in a state you
> can't undo.

TASCAM's Audio File Manager renames song *folders* but not the per-track WAV
files inside them, and offers no undo. Takeup fixes that safely, then goes
further — browsing, audio preview, a real-time mixer console, WAV import,
multi-device support and more.

**Free and open source (MIT).** A signed, notarized Mac build is available
pay-what-you-want (free included) — see [takeupapp.com](https://takeupapp.com).

Status: **macOS v1 in active build.** See [`PLAN.md`](PLAN.md) for the full
product and technical plan.

---

## What it does

- **Browse** the songs on a TASCAM SD card (the `MTR` folder).
- **Rename** songs with instant apply + full undo/redo — renames the per-track
  `01_<NAME>_TRnn.wav` files to match the folder, handles half-finished renames,
  and clears/re-applies the macOS `uchg` (immutable) lock around the operation.
- **Preview** tracks: waveforms, single-track audition, scrub.
- **Mix**: a real-time channel strip (gain, pan, mute, solo, EQ, per-track
  delay, compression), master bus, transport and bounce-to-stereo.
- **Import** dropped WAVs onto track slots.
- **Multi-device**: TASCAM Model series, plus OP-1 Field and Tapelet profiles.
- **Safety guards** throughout, with a journal so a crash or a yanked card is
  still recoverable.

---

## Architecture

**Flutter (UI) + Rust core via [`flutter_rust_bridge`](https://github.com/fzyzcjy/flutter_rust_bridge).**

```
Flutter app  ──FRB──▶  tascam_core (Rust)  ──▶  Filesystem trait (RealFs / MemFs for tests)
   UI, state            model · scan · CommandStack · safety
                        audio (Rust): cpal · symphonia · mixer/DSP · meters ──▶ UI
```

| Path         | What it is                                                              |
|--------------|-------------------------------------------------------------------------|
| `app/`       | Flutter/Dart app (Riverpod state) + the Rust bridge crate (audio: `cpal` + `symphonia` + mixer DSP). |
| `core/`      | Portable Rust: `tascam_core` (model, scanning, command/undo engine, safety rules, FS abstraction) and `tascam_cli` (a `tascam` binary that dogfoods the core). |
| `fixtures/`  | Generator for throwaway, fully synthetic device-shaped SD cards for safe testing. |
| `legacy/`    | The original Python rename tool this app productises.                   |
| `PLAN.md`    | Product & technical plan and roadmap.                                   |
| `DECISIONS.md` | Short log of the significant architectural & product decisions, and why. |

Each core command returns a **receipt** describing exactly what it did, so undo
is precise rather than reconstructed. A `CommandStack` gives Cmd+Z / Cmd+Shift+Z
and is journaled to disk.

---

## Getting started

### Prerequisites

- **Flutter** 3.47+ (Dart 3.13+), managed via [fvm](https://fvm.app) — `fvm flutter doctor` should be clean for macOS desktop.
- **Rust** (stable toolchain via [rustup](https://rustup.rs)).
- **macOS 12+** (desktop v1 target; Windows/iOS are on the roadmap).

### Run the app (macOS)

```bash
cd app
fvm flutter pub get
fvm flutter run -d macos
```

The Rust bridge crate is built automatically as part of the macOS build — no
separate codegen step is needed for a normal run (the generated bindings are
committed). If you change the Rust API surface, regenerate with:

```bash
cd app
fvm exec flutter_rust_bridge_codegen generate
```

### Run the CLI / tests (Rust core)

```bash
cd core
cargo test                                          # unit tests (in-memory FS)
cargo run -p tascam_cli -- scan <MTR path>          # list songs
cargo run -p tascam_cli -- fix  <MTR path>          # dry-run rename plan
cargo run -p tascam_cli -- fix  <MTR path> --apply  # apply (writes a journal)
cargo run -p tascam_cli -- undo tascam_journal.json # revert
```

---

## ⚠️ Testing safely — do not point this at your only card

Mutating features (rename, import, undo) change files on disk. **Always exercise
them against a generated fixture card, never your real recordings**, until you
trust a given operation.

```bash
# Generate an anonymized, fully synthetic TASCAM card in a temp dir:
fixtures/make_fixture_card.sh
# → prints the .../MTR path to use
```

Point the app's **MTR folder** field at the printed `.../MTR` path and Scan, or
run the CLI against it. The fixture tracks are valid device-shaped WAVs, so both
the mutating *and* the audio/mixer features can be exercised safely. See
[`fixtures/README.md`](fixtures/README.md) for the card layouts it generates.

---

## A note on names

Takeup is an independent tool **for TASCAM Model-series recorders** (and reads
OP-1 Field and Tapelet recordings). It is **not affiliated with, endorsed by, or
sponsored by** TEAC / TASCAM or Teenage Engineering. "TASCAM", "Model", "OP-1"
and "Field" are trademarks of their respective owners and are used here only to
describe compatibility.

---

Made by Tobes from Bear and Puma. Licensed under [MIT](LICENSE).
