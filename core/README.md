# tascam core

Portable domain logic + CLI for the Takeup app. No UI, no platform
assumptions beyond the `FileSystem` trait — this is the layer the Flutter app will
call through `flutter_rust_bridge`.

## Crates

- **`tascam_core`** — model, folder scanning, command + undo engine, safety rules,
  and a filesystem abstraction (`RealFs` for disk, `MemFs` for tests).
- **`tascam_cli`** — a `tascam` binary that dogfoods the core; successor to the
  original `legacy/tascam_rename.py`.

## Run

```bash
cargo test                                   # unit tests (in-memory FS)
cargo run -p tascam_cli -- scan  /Volumes/TASCAM_M/MTR
cargo run -p tascam_cli -- fix   /Volumes/TASCAM_M/MTR            # dry-run
cargo run -p tascam_cli -- fix   /Volumes/TASCAM_M/MTR --apply    # writes journal
cargo run -p tascam_cli -- undo  tascam_journal.json
```

## Design notes

- `01_<middle>_TRnn.wav`; `<middle>` must equal the song folder name.
- Dual folders (real audio + empty placeholder set) → placeholders moved to
  `_rename_backup/`, real audio renamed in.
- macOS `uchg` lock is cleared to rename and re-applied after (toggle with
  `--no-relock`). Windows read-only attribute is the TODO in `fs.rs`.
- Every mutation returns a `Receipt`; `revert()` undoes renames first, then
  restores placeholders (order matters — see `command.rs`).
