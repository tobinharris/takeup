// Runtime smoke test for the Rust bridge: opens the cargokit-built dylib
// directly (so it runs under `flutter test`, no app window) and calls the
// generated `scanSongs` binding against a fixture.
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:tascam_manager/src/rust/api/scan.dart';
import 'package:tascam_manager/src/rust/frb_generated.dart';

const _dylib =
    'build/macos/Build/Intermediates.noindex/Pods.build/Debug/'
    'rust_lib_tascam_manager.build/aarch64-apple-darwin/debug/'
    'librust_lib_tascam_manager.dylib';

const _fixture = '/tmp/mtr_fixture';

void main() {
  test('scanSongs returns classified songs through the bridge', () async {
    await RustLib.init(externalLibrary: ExternalLibrary.open(_dylib));

    final songs = await scanSongs(root: _fixture);
    final byName = {for (final s in songs) s.name: s};

    expect(songs.length, 3);
    expect(byName['UTURN']!.status, isA<SongStatusDto_Ok>());
    expect(byName['Lane']!.status, isA<SongStatusDto_NeedsRename>());
    expect(byName['Robber']!.status, isA<SongStatusDto_Dual>());
    expect(byName['Robber']!.recordedCount, 3);
    expect(byName['UTURN']!.trackCount, 12);
  });
}
