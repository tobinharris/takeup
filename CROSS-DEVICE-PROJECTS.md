# Cross-device Mixers — design note

> Status: **pondering / design.** Not scheduled, not in `PLAN.md` as a milestone
> yet. This captures the mental model so it stops living only in a chat. Names
> marked _(working title)_ are still provisional — see Open questions.

A **Mixer** _(working title; front-runner — see §7)_ is one creative work that
may draw on recordings living on several devices — e.g. acoustic tracking on a
TASCAM Model 12, mixdown and touches on an OP-1 Field, final stems off to a DAW —
plus tracks the Mixer hosts itself. It is the console you build by patching
sources into it.

---

## 1. The problem

Takeup is **device-centric**. Each `DeviceProfile` (`tascam`, `op1_field`,
`tapelet`) scans a mounted volume and shows the songs on *that* card. A Tascam
tracking session and the OP-1 Field tape it was mixed down to are two unrelated
items in two separate lists — and both vanish when the device is unplugged.

But in the musician's head it's **one song**, worked across machines. The whole
feature is: let Takeup hold that one thing.

## 2. What we already have (so this is extension, not greenfield)

- **A device-independent identity + persistence layer.** `songFingerprint()`
  (`app/lib/src/rust/api/settings.dart`) gives every song a stable, device-aware
  **content fingerprint**; the off-card settings store (`readSongSettings` /
  `writeSongSettings`, keyed by that fingerprint, in app-support) already treats
  **the laptop as the source of truth and the card as a mirror**. Today it holds
  only mix settings + notes. This feature just lets it hold *more* and *span
  devices*.
- **Per-device capability rules.** `Caps` + `ImportStrategy` in
  `core/tascam_core/src/device.rs` already encode which writes each device
  permits — this *is* the send/get spec (see §3.3).
- **A stereo bounce.** `exportWav(dest)` (`engine.dart`) already prints the
  current mix; "collect stems" and "render a mixdown" are its siblings.
- **A disk-based device already exists.** Tapelet is a `DeviceProfile` over flat
  local sessions — proof that "a source that lives on the laptop" is just a
  source, not a special case (see §3.1).
- **Mixdowns already exist on every device** (see §3.7): Tascam tracks 11/12,
  OP-1 Field `side_a`/`side_b`, Tapelet `master.wav`.
- **Per-song notes**, kept off-card by fingerprint — the thing a mixdown's notes
  extend.

## 3. The model

### 3.1 One axis: linked ↔ unlinked

A Mixer holds tracks. Every track is either **linked** or **unlinked** — one
axis, not two kinds of thing. "Linking" is a *relationship a track can have or
lose*, not a category:

- **Linked** — a live cord to a source (a Tascam song's track, an OP-1 Field
  tape track, a Tapelet session track). The Mixer holds a *snapshot*; the device
  is authoritative for the audio (§3.4). Badge shows source + slot (§3.5).
- **Unlinked** — no cord. Home is the Mixer (the laptop), stored in the Mixer's
  folder. Fully owned and editable. A new in-Mixer track is unlinked by default.

Two explicit operations — and only these — change a track's link state; nothing
silent:

- **Unlink** — sever the cord, *keep the cached snapshot as an owned copy*.
  Master transfers device → Mixer.
- **Publish** — write a track to a device. **Fire-and-forget by default**; the
  track stays unlinked unless you tick **"keep linked"**, which establishes a
  cord to the new device copy (master transfers Mixer → device).

This is what makes disk sources (Tapelet, Takeup itself) **not special**: they're
just sources whose `Caps` differ. Linking is uniform across every source type;
"it lives on the laptop" is a fact about the source, not a separate track
concept. (Resolves the old Open Q#3.)

### 3.2 Console goes from card-scoped to Mixer-scoped — the one real move

Everything else hangs off this. Today the mixer console (`StripSpec`,
`app/lib/mixer/console_page.dart`) opens on one song on one card. In this model
it opens on a **Mixer**, whose strips draw from several sources (and from the
local cache, so it works unplugged). Metaphor to carry through the UI:

> A Mixer is a **mixing console with a patchbay.** Each strip has a source — some
> patched to a device (linked), some local (unlinked). The little device icon
> under a strip is the patch cable showing where its signal comes from.

### 3.3 Send / get is specified by `Caps`

Per-track sync isn't a new decision — it's a UI projection of what the device
already permits:

- **Tascam** (`InFolderRename`, writable exfat): send **and** get are real
  writes. _"Send this version to the Tascam (overwrites empty Track 3)" / "Get
  the Tascam's version."_
- **OP-1 Field** (`PrepareForExternalImport`, read-only NFS): get is real; send
  **can't** be a direct write, so the icon offers _"Prepare for OP-1 Field"_ →
  stage a device-ready WAV, user drags it in via Field Kit (the existing
  2026-12-02 decision, surfaced per-track).

Don't say "push/pull" in the UI. Say **where it lives** and **send / get**.
Nobody needs the word sync.

### 3.4 One master — staleness is a display problem, not a conflict

A linked track is a **read-through projection**. Its audio can't be edited
locally; the only way a device diverges from the snapshot is a change made *on
the device* or via Takeup's own card-mode (§3.5). So a linked track always has
exactly **one master: the device**, and an unlinked track always has exactly one
master: the Mixer. No two-masters problem either way.

- The cache exists only for offline use, never as a rival copy.
- **Detection is free:** when connected, if the device's `songFingerprint()` ≠
  the cached snapshot's, the source has moved on. Badge it:
  _"The OP-1 Field has an update — review changes."_ The review step exists so a
  rename / reorder / added track doesn't surprise you; we never silently
  overwrite the snapshot.
- Getting an unlinked track or a mixdown *onto* a device is an explicit
  **publish** (§3.1), not a sync — so it can't create a second master either.

### 3.5 Slot ≠ position — this is what makes reordering safe

On a Tascam, "Track 3" is a **slot** (an identity), not a position; order *is*
meaning on the card. In a Mixer, order is just how you like your strips laid out.
Keep them separate:

- A linked track **carries its slot as a badge** (the device icon, labelled
  `→ Tr3`). Dragging it around the Mixer reorders the *view* only and touches the
  card **never** — and it isn't confusing because the badge makes the slot
  permanent and visible wherever the strip sits.
- Two editing surfaces, made to *feel* categorically different:
  - **Mixer edits** (arrange strips, mix, add an unlinked track): always safe,
    laptop-only, no connection needed.
  - **Card edits** (rename, actually move a slot, write): a distinct, explicit
    **card-mode**, gated by connection + `Caps`, run through the existing
    journaled CommandStack so it's undoable.
  - The device badge is the doorway to card-mode for that one track:
    _"Reorder here = just the view. Open on card to change the Tascam itself."_

### 3.6 Theme — one Mixer theme + an origin badge, no theme-mixing

Per-track device chrome (OP-1 Field strips in the OP-1 Field theme) would look
like a ransom note, worse the moment a Mixer mixes Tascam + OP-1 Field + unlinked
strips. Give the Mixer **one** calm frame and spend the "where did this come
from" legibility on the **badge** — the device glyph plus maybe a thin accent
stripe / fader-cap colour keyed to origin. Same information, one coherent surface.

### 3.7 Mixdowns — a first-class artifact, already latent everywhere

A **mixdown** is a stereo rendering of a work. The concept already exists on
every device in a different costume — Tascam stereo master (tracks 11/12 in this
workflow), OP-1 Field `side_a`/`side_b`, Tapelet `master.wav` — which is the tell
that it's the right abstraction, not a bolt-on.

Model it as a first-class artifact with **provenance**:

```
Mixdown
├─ file          (cached or owned WAV)
├─ source        Takeup bounce | OP-1F side A | Tascam 11/12 | dragged-in
├─ timestamp
├─ notes         (extends the existing per-song notes)
└─ mix snapshot  (optional — the settings that produced a Takeup bounce)
```

- **A Mixer has a mixdown history** (ordered list of renders). The payoff is
  A/B over time — last week's bounce against today's — and a dragged-in reference
  (a WAV off the OP-1 Field, say) sitting alongside with its own notes.
- **Mixdowns flow between containers.** The OP-1 Field's `side_a` is *its*
  mixdown and can be dragged into a Takeup Mixer as a reference stem — an output
  of one context becoming an input of another. This is literally the
  mix-on-OP-1F → bring-it-on / send-to-DAW path.
- **Auto-import** is natural: a linked Tascam song with 11/12 populated, or
  OP-1 Field sides, register themselves into the history, timestamped.
- Device recordings (a Song, a Tape) also *have* a mixdown — usually one current
  one — so "the mixdown of this Song" is a sensible affordance outside Mixers too.
- Caution: history can balloon on disk (OP-1 Field tapes are 32-bit/44.1k).
  Keep it prunable / opt-in.

## 4. Minimal Lovable Version

1. **Create a Mixer** — appears in the sidebar under **Mixers** (alongside
   **Songs** and **Tapes**); lives in a default Takeup location on disk (the
   Mixer folder is its unlinked-track store).
2. **Empty state offers two doors:**
   - **"Link a source"** → pick a detected device recording (Tascam song /
     OP-1 Field tape / Tapelet session). Its tracks appear as console strips with
     an **origin badge** below the linked ones.
   - **"Add a track"** → unlinked track. Drag-in first; *record* marked "coming
     soon" (recording is a new subsystem — §7).
3. **The console opens on the Mixer** — strips as today, origin badges on linked
   ones, no send/get yet beyond what already exists for import.

That alone delivers "my OP-1 Field and Tascam song, together, visible unplugged."
Unlink, send/get, collect-stems, publish, mixdown history, and recording layer on
after.

## 5. Suggested sequencing

- **Phase A — Local library / cache.** Extend the fingerprint store from
  "settings for a song" to "a cached copy of a song" so opened recordings survive
  unplugging. De-risks everything else (B and C both read audio that isn't
  mounted). Treat the cache as read-only snapshots tagged by fingerprint.
- **Phase B — Mixer + linking + unlink.** The MLV above, plus the unlink
  operation (promote snapshot to owned copy). A Mixer is a small JSON record
  (same off-card store) listing linked fingerprints + its unlinked-track files.
  Start linking **manual**; auto-suggest later.
- **Phase C — Send / get, collect, publish, mixdowns, record.** Per-track
  send/get driven by `Caps`; batch **Collect/Export** (multi-file sibling of
  `exportWav`) for DAW handoff; **render targets** (to a Tascam slot, to an
  OP-1 Field side `side_a.wav`, to a DAW stem folder); **mixdown history** with
  provenance + auto-import; in-app **recording** last (new capture/input engine).

## 6. Fit with existing principles

- **Nothing is ever unrecoverable** survives intact: a Mixer only *reads and
  renders* its linked sources; the only device writes go through card-mode or an
  explicit publish, both journaled. Linking never mutates a source; unlink only
  keeps a copy.
- **Laptop is the source of truth** is extended, not changed: the off-card store
  already decided this for settings; now it also holds audio (cache), the Mixer
  record, and mixdown history.

## 7. Open questions

- **Name of the top-level thing — front-runner: "Mixer".** Each device keeps its
  own noun (Song / Tape / Session); the cross-device container gets its own,
  **Mixer**, which matches the console being its centre of gravity and gives the
  sidebar grouping Songs / Tapes / Mixers. Disambiguates nicely: **Mixer** = the
  workspace, **mixdown** = what it renders. One watch-point: "a Mixer" (saved
  thing) vs "the mixer" (console view) share a word. Not locked.
- **Does publish auto-link?** Recommendation: **no** — fire-and-forget by
  default, with an opt-in "keep linked". Avoids silently acquiring a master.
- **Name of the laptop source.** "Takeup" / "On this Mac" for an unlinked track's
  origin badge. MLV: the Mixer folder is the store; no separate profile needed.
- **~~Does linking differ for disk sources?~~ Resolved (§3.1):** linking is a
  relationship, uniform across all sources; disk sources just have different
  `Caps`.
- **Staleness granularity.** Song-level fingerprint is enough for MLV; per-track
  hashing (to badge *which* track changed) is a later refinement.
- **Recording.** New subsystem (audio-in via cpal, arming, levels) — free in the
  data model (an unlinked track is just a WAV the Mixer owns), expensive in the
  engine. Keep the line clear so Mixers-host-unlinked-tracks doesn't block on
  Takeup-is-now-a-recorder.
