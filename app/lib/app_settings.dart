// App-wide (not per-song) preferences, persisted off the SD card in
// Application Support via the Rust `read_app_settings` / `write_app_settings`
// blob. The schema lives here on the Dart side.
//
// Settings are keyed by card path so each SD card remembers its own choices
// (the user framed auto-colour as a per-card toggle). A missing file or key
// falls back to defaults, so first launch and unknown cards just work.

import 'dart:convert';

import 'src/rust/api/settings.dart';

/// Preferences that apply to one SD card (keyed by its MTR folder path).
class CardSettings {
  const CardSettings({this.autoColorLabels = true});

  /// Tint channel-strip tape labels by instrument convention. On by default;
  /// an explicit opt-out is honoured (see [fromJson]).
  final bool autoColorLabels;

  CardSettings copyWith({bool? autoColorLabels}) => CardSettings(
        autoColorLabels: autoColorLabels ?? this.autoColorLabels,
      );

  Map<String, dynamic> toJson() => {'autoColorLabels': autoColorLabels};

  // A stored `false` stays off; a missing key means a card saved before this
  // setting existed, which should get the new default (on).
  factory CardSettings.fromJson(Map<String, dynamic> j) => CardSettings(
        autoColorLabels: j['autoColorLabels'] as bool? ?? true,
      );
}

/// Load the saved settings for one card path, or defaults if none/corrupt.
Future<CardSettings> loadCardSettings(String cardPath) async {
  try {
    final raw = await readAppSettings();
    if (raw == null || raw.isEmpty) return const CardSettings();
    final root = jsonDecode(raw);
    final cards = (root is Map) ? root['cards'] : null;
    final entry = (cards is Map) ? cards[cardPath] : null;
    if (entry is Map) {
      return CardSettings.fromJson(entry.cast<String, dynamic>());
    }
  } catch (_) {
    // Corrupt or unreadable settings → defaults rather than a crash.
  }
  return const CardSettings();
}

/// The songs-root path last opened (a device's MTR/tapes folder), so the app
/// reopens the same device next launch instead of resetting to a default.
/// Null when nothing has been chosen yet.
Future<String?> loadLastSongsRoot() async {
  try {
    final raw = await readAppSettings();
    if (raw == null || raw.isEmpty) return null;
    final root = jsonDecode(raw);
    final v = (root is Map) ? root['lastSongsRoot'] : null;
    return (v is String && v.isNotEmpty) ? v : null;
  } catch (_) {
    return null;
  }
}

/// Persist the last-opened songs-root path (read-modify-write, other keys kept).
Future<void> saveLastSongsRoot(String songsRoot) async {
  Map<String, dynamic> root = {};
  try {
    final raw = await readAppSettings();
    if (raw != null && raw.isNotEmpty) {
      final decoded = jsonDecode(raw);
      if (decoded is Map) root = decoded.cast<String, dynamic>();
    }
  } catch (_) {
    // Start fresh if the existing blob is unreadable.
  }
  root['lastSongsRoot'] = songsRoot;
  await writeAppSettings(json: jsonEncode(root));
}

/// Merge `settings` for `cardPath` into the app blob and persist it, leaving
/// other cards' entries untouched (read-modify-write).
Future<void> saveCardSettings(String cardPath, CardSettings settings) async {
  Map<String, dynamic> root = {};
  try {
    final raw = await readAppSettings();
    if (raw != null && raw.isNotEmpty) {
      final decoded = jsonDecode(raw);
      if (decoded is Map) root = decoded.cast<String, dynamic>();
    }
  } catch (_) {
    // Start fresh if the existing blob is unreadable.
  }
  final cards = (root['cards'] is Map)
      ? (root['cards'] as Map).cast<String, dynamic>()
      : <String, dynamic>{};
  cards[cardPath] = settings.toJson();
  root['cards'] = cards;
  await writeAppSettings(json: jsonEncode(root));
}
