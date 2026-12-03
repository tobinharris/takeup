# Decision log

The significant architectural, product and strategy calls behind Takeup, newest
first. Each entry: the decision, why, and the main alternative rejected. Detail
and status live in [`PLAN.md`](PLAN.md); this is the short "why it is the way it
is" record.

---

## 2026-12-03 — Name is **Takeup**; free & open source (MIT)

Own name (trademark-safe), home at takeupapp.com, credited to Tobes / Bear and
Puma. App identity `com.bearandpuma.takeup`. Shipped as a free, open-source tool
with a signed Mac build offered pay-what-you-want.
- **Why:** a respected free tool is a stronger calling card than a niche paid
  app; open source invites other device profiles and community.
- **Rejected:** an earlier paid one-off model; keeping the previous working app
  names and company-branded identity.

## 2026-12-03 — Public repo starts with a fresh history

Published as a single clean initial commit; the full development history is kept
local/private.
- **Why:** 69 commits of history still contained pricing, payment provider and a
  device serial that shouldn't be public; a fresh start is simpler and safer than
  rewriting history.
- **Rejected:** pushing the full history; scrubbing it with a filter (fragile).

## 2026-12-02 — OP-1 Field import = prepare file + Field Kit hand-off

The Field Kit NFS mount is effectively **read-only** (every write syscall fails,
hardware-confirmed). So importing a WAV onto an OP-1 Field tape writes a
device-ready file to the Desktop and asks the user to drag it into Field Kit,
which performs the real write.
- **Why:** we cannot write the tape directly over the mount.
- **Rejected:** writing `track_N.wav` in place (with an off-device backup) — built
  and then removed once the mount proved unwritable.
- **Open:** the device won't play the imported track yet (likely needs 16-bit,
  and possibly a `tape.json` clip entry). See PLAN.md milestone 12 / "2b".

## 2026-11-14 — One portable engine, per-device `DeviceProfile`s

TASCAM Model, OP-1 Field and Tapelet are handled by profiles behind one scan +
mixer engine, not separate apps or UIs.
- **Why:** the mixing experience and safety model are shared; only layout,
  naming and capabilities differ.
- **Rejected:** rebuilding device-specific UIs (e.g. an OP-1-style mixer).

## 2026-11-14 — Seed new songs by cloning `song.sys` byte-for-byte

Creating a new empty song (e.g. a "References" song) clones an existing song's
opaque `song.sys` rather than generating one. Hardware-confirmed to mount/record/
play on a Model 12.
- **Why:** `song.sys` is undocumented; cloning a known-good one is safe where
  authoring one is not.
- **Rejected:** decoding/authoring `song.sys` (risky R&D, deferred).

## 2026-11-07 — Re-time via file mtime + BWF `bext`, never the device clock

Ordering uses file mtime; a "re-time" applies a fixed offset to both the mtime
and the `bext` OriginationDate/Time in each track WAV.
- **Why:** there is no device-clock file on the card (it's the recorder's RTC);
  a wrong clock offsets everything by a constant, so mtime ordering is already
  correct.
- **Rejected:** rewriting the auto-name strings (e.g. `001121_0001`) — they
  encode a date but are just labels.

## 2026-11-05 — Everything mutating is a reversible, journaled command

Every change returns a **receipt** of exactly what it did; a `CommandStack` gives
Cmd+Z / Cmd+Shift+Z and is journaled to disk.
- **Why:** the whole value proposition is "nothing is ever unrecoverable" — undo
  must be precise, not reconstructed, and survive a crash or yanked card.
- **Rejected:** fire-and-forget mutations with no journal.

## 2026-11-05 — Write device-valid WAVs by template-splicing

Writes (import, phase-invert) splice audio into a copy of the slot's existing
file, preserving its device-specific header chunks (`bext`/`cue`/`LIST`/`fmt`).
- **Why:** the recorders are fussy about header layout; reusing a real header is
  safer than synthesising one.
- **Rejected:** generating headers from scratch for device writes.

## 2026-11-05 — Rust core + Flutter UI via flutter_rust_bridge

Portable domain + audio logic in Rust (`tascam_core`), UI in Flutter, bridged by
FRB. All IO goes through a `FileSystem` trait with a `RealFs` and an in-memory
`MemFs`.
- **Why:** test the dangerous (card-mutating) logic hard and headlessly against
  `MemFs`; reuse the core across macOS/Windows.
- **Rejected:** a pure-Dart app (weaker for the DSP/filesystem core and reuse).

## 2026-11-05 — Ship direct (notarized DMG), not the Mac App Store

- **Why:** a card manager needs broad external-volume access + `chflags`; MAS
  sandboxing fights that.
- **Rejected:** MAS-first (possible later as a second channel).

## 2026-11-05 — Test against synthetic fixtures, never a real card

A generator builds throwaway, device-shaped SD cards; mutating features are
exercised there.
- **Why:** real recordings are irreplaceable; the safety story has to be proven
  somewhere safe.
- **Rejected:** testing on real cards.
