# Takeup — brand guidelines

A working guide to how Takeup looks and sounds. It's a small, DAWless-community
tool, so the brand should feel like gear you'd keep on the desk — not a SaaS
logo. Treat this as a starting kit, not a rulebook; tighten it as the product
grows.

---

## 1. The idea: tape-room futurism

Takeup sits in the gap between two worlds the DAWless scene already lives in:

- **60s–70s tape-room gear** — reel-to-reel machines, VU meters, slab lettering
  on brushed panels, warm amber lamps, magnetic-tape scanlines. Tactile, honest,
  slightly industrial.
- **Teenage-Engineering-era minimalism** — flat, monochrome, one hot accent,
  tight grids, technical mono labels, lots of air. Modern, playful, precise.

The logo already does this: **Zilla Slab** (a warm slab serif) set in a slanted,
scanlined tape badge. The slab is the retro warmth; the clean geometry and the
single angle are the contemporary side. Everything else should hold that same
tension — **warm where it introduces the brand, clean where it does the work.**

Guiding rule of thumb:
> **Lean retro for identity and marketing** (scanlines, amber, cream, slab type).
> **Lean clean for the product UI** (mono labels, flat surfaces, whitespace).
> The record-red accent is the thread that ties both together.

---

## 2. Logo

The wordmark is **"takeup", always lowercase**, in Zilla Slab, on the angled
scanline "take-up reel" badge (the slant reads as tape in motion).

- Primary asset: [`assets/takeup-logo.png`](assets/takeup-logo.png) (480×141).
  Export SVG + 2× PNG for production; add a dark-on-light variant and a
  badge-only (no wordmark) mark for avatars/favicons.
- **Clear space:** keep at least the cap-height of the "t" clear on all sides.
- **Minimum size:** ~96 px wide on screen / 20 mm in print before the scanlines
  muddy — below that, use a flat (un-scanlined) version.
- **Variants:** light-on-dark (default), dark-on-light (cream/paper), and a
  1-colour flat version for embroidery, stickers and single-colour print.

**Don't:** stretch or re-slant it, re-type it in another face, capitalise it,
add effects, put scanlines behind body text, or place the badge on a busy photo
without a solid panel behind it.

---

## 3. Typography

| Role | Face | Notes |
|------|------|-------|
| Wordmark + display headings | **Zilla Slab** | The brand face. Medium (500) for the wordmark, SemiBold/Bold (600/700) for headlines. Keep headlines short. |
| UI + body | **System UI / Inter** | Neutral, contemporary, highly legible. This does the real work in the app and in long copy. |
| Technical labels, meta, readouts | **Monospace** (SF Mono / JetBrains Mono) | The engineering voice — channel numbers, timecodes, captions, button micro-labels, "REC" / "44.1k" style tags. Use sparingly; it's seasoning. |

Zilla Slab is free (SIL OFL) — bundle the web font rather than hot-linking.
Pair it with mono for a "slab headline + technical caption" rhythm that reads as
gear, not web copy.

---

## 4. Colour

Dark studio base with a warm, tactile accent set. Tokens match the site/app
(`docs/index.html`), extended with a paper tone for light surfaces and an
optional cold accent for the sci-fi side.

**Core**
| Token | Hex | Use |
|-------|-----|-----|
| Carbon | `#0d0e11` | Primary dark background |
| Panel | `#16181f` / `#1c1f27` | Raised surfaces, cards |
| Hairline | `#272b35` / `#333845` | Borders, scanlines, dividers |
| Ink | `#eceef2` | Text on dark |
| Paper | `#efe9dd` | Tape-label cream — light surfaces, print, stickers |
| Ink (on paper) | `#16181f` | Text on light |

**Accents** — use **one hot accent at a time**; keep it to ~10% of any view.
| Token | Hex | Meaning / use |
|-------|-----|---------------|
| REC red | `#ec4a4a` | The signal colour. Primary buttons, the "record" dot, one call-to-action. The brand's through-line. |
| VU amber | `#e8b14c` | Analog warmth — meters, knob indicators, highlights, retro lockups. The secondary accent. |
| CRT cyan | `#4cc9d6` | *Optional, rare.* A cold "future" counterpoint for the sci-fi side — a single data point, an LED, a hover. Never alongside amber at full strength. |

Red and amber are the everyday pair (tape-room). Cyan is a guest, not a
regular. On cream/paper layouts, drop the glow and let the accents sit flat.

---

## 5. Motifs & texture

Pull from the console, not from stock "tech" imagery.

- **Tape scanlines** — fine horizontal hairlines (from the logo). Texture for
  hero panels, badges and section flags. Never behind running text.
- **The slant badge** — a ~10–12° parallelogram, the "take-up reel" in motion.
  For logo lockups, sticker shapes and section markers.
- **VU / level bars, faders, knobs** — tactile console furniture; good for
  hero visuals and feature illustration.
- **Key-dots & LED/dot-matrix readouts** — the contemporary TE accent; small,
  precise, mono-labelled.

**Retro dial vs clean dial:** turn the retro elements *up* on the landing page,
social and merch (warmth sells the story); turn them *down* in the product UI so
the tool stays fast and legible. Same palette, different intensity.

---

## 6. Voice

Maker-to-maker, dry, a little British. Plain words, concrete claims, no hype.

- Lowercase "takeup" as the mark; normal sentence case everywhere else.
- Say what it does, not how it'll change your life. "Rename 31 songs in ten
  seconds," not "revolutionise your workflow."
- No exclamation marks, no "unleash / seamless / powerful", no eyebrow labels.
- Trust the reader — they're people who record to tape on purpose.

---

## 7. Where it shows up

- **App chrome** — clean dial: dark panels, mono labels, red for the active/REC
  state, amber on meters.
- **Web / takeupapp.com** — retro dial: scanlined hero, slab headlines, the
  record-red CTA, amber warmth.
- **Social avatar** — the badge-only mark on carbon.
- **Stickers / merch** — paper/cream die-cut slant badge; "dawless" + takeup
  lockups for the Bear and Puma shop.

---

*This is v0.1 — written from the first logo. Revisit once there's an SVG master,
a dark-on-light variant, and real screenshots to pull accent usage from.*
