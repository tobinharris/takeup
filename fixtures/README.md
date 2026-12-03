# Fixtures — throwaway card layouts for safe testing

A **generated**, anonymized TASCAM MTR card you can point the app or CLI at
instead of a real SD card. Use it whenever you want to exercise a *mutating*
feature (rename, undo/redo, re-time) without risking real recordings.

The track files are faithful, fully **synthetic device-shaped WAVs** (written by
`make_wav.py`): empty slots are exact 5548-byte Model-12 templates
(`bext`/`cue`/`LIST`/`fmt`/empty-`data`, `data` last) and "recorded" slots carry
real 24-bit/44.1k mono audio (a distinct tone per channel). No bytes come from a
real card. Because they're valid WAVs, a fixture song **loads in the mixer** and
a dropped WAV can be **imported** onto a slot (the template-splice needs a
parseable 24-bit header to preserve) — so mutating *and* audio features can be
exercised here. Nothing is committed — the generator writes a fresh tree each
run, outside the repo by default.

## Use

```sh
# Generate into a temp dir (prints the MTR path):
fixtures/make_fixture_card.sh

# ...or into a specific location:
fixtures/make_fixture_card.sh ~/tascam_fixture
```

Then set the app's **MTR folder** field to the printed `.../MTR` path and Scan,
or run the CLI against it:

```sh
core/target/debug/tascam scan "<printed MTR path>"
core/target/debug/tascam fix  "<printed MTR path>" --apply
```

## What it contains

One folder per real-world shape the core already unit-tests (see
`core/tascam_core/tests/rename_tests.rs`):

| Folder       | Status        | Why it's here                                   |
|--------------|---------------|-------------------------------------------------|
| `Two Can`    | **Ok**        | tracks already match the folder name            |
| `Lane`       | **NeedsRename** | auto name `001015_0001`, folder already named |
| `Robber`     | **Dual**      | real audio + empty placeholders already renamed |
| `Empty Take` | **Empty**     | folder with no track WAVs                        |
| `Messy`      | **Ambiguous** | two old names present — the tool must refuse     |

Distinct folder/file mtimes are set so "most recently worked on first" ordering
can be demoed once that feature lands.
