# tascam_manager (Flutter app)

The Flutter/Dart UI for **Takeup**, plus the
`rust_lib_tascam_manager` bridge crate. See the
[root README](../README.md) for the project overview, architecture and the Rust
core/CLI, and [`../PLAN.md`](../PLAN.md) for the full plan.

## Run as a macOS app

```bash
cd app
fvm flutter pub get
fvm flutter run -d macos
```

The Rust bridge crate builds automatically as part of the macOS build — no
separate step needed. If you change the Rust API surface, regenerate the
bindings with:

```bash
fvm exec flutter_rust_bridge_codegen generate
```

> **Safety:** point the app's MTR folder at a generated fixture card
> (`fixtures/make_fixture_card.sh`) rather than a real SD card while testing
> mutating features. See [`../fixtures/README.md`](../fixtures/README.md).
