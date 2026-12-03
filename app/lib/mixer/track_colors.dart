// Auto-colouring for channel-strip tape labels.
//
// Opt-in (per SD card). When on, a strip's masking-tape label is tinted by what
// the user wrote on it, following the colour conventions engineers reach for on
// hardware consoles and in DAWs: drums red, bass blue, guitars green, keys
// purple, lead vocal gold, backing vocals pink, effects cyan. It's a reading
// aid — scan the console and every guitar is green — never anything that
// touches the audio or the card.
//
// Matching is deliberately forgiving: labels are short (≤ 5 chars) and usually
// abbreviations ("GTR", "VOX2", "BV", "KICK"), so we test case-insensitively
// whether the label *contains* a known token, trying the longest tokens first
// so "BGV" wins over "BV" and "GUITAR" over "GTR". Unrecognised labels keep the
// default cream tape, so a wrong guess is impossible — at worst, no tint.

import 'package:flutter/painting.dart';

/// A broad instrument family, each with a conventional console colour.
enum TrackCategory {
  drums,
  bass,
  guitar,
  keys,
  leadVocal,
  backingVocal,
  fx,
}

/// Pale "masking-tape" tints — light enough that the dark marker ink
/// (`0xFF2A2018`) stays legible, saturated enough to tell apart at a glance.
const Map<TrackCategory, Color> _tapeTint = {
  TrackCategory.drums: Color(0xFFF2C6C0), // warm red
  TrackCategory.bass: Color(0xFFC3D4F2), // blue
  TrackCategory.guitar: Color(0xFFCBE6C2), // green
  TrackCategory.keys: Color(0xFFDCC9F0), // purple
  TrackCategory.leadVocal: Color(0xFFF2DC98), // gold
  TrackCategory.backingVocal: Color(0xFFF2CCE0), // pink
  TrackCategory.fx: Color(0xFFBFE6EC), // cyan
};

/// Tokens that map a label to a category. Order within a list is irrelevant;
/// across categories we always match the *longest* token first (built below),
/// so specific abbreviations beat their shorter substrings.
const Map<TrackCategory, List<String>> _tokens = {
  TrackCategory.drums: [
    'KICK', 'KIK', 'SNARE', 'SNR', 'HAT', 'HH', 'TOM', 'PERC', 'DRUM',
    'DRM', 'CYM', 'RIDE', 'CLAP', 'CONGA', 'OH', 'OHEAD',
  ],
  TrackCategory.bass: ['BASS', 'BAS', 'SUB', '808', 'DI'],
  TrackCategory.guitar: ['GUITAR', 'GUIT', 'GTR', 'GIT', 'ELEC', 'ACGTR'],
  TrackCategory.keys: [
    'PIANO', 'PNO', 'KEYS', 'KEY', 'SYNTH', 'SYN', 'ORGAN', 'ORG',
    'RHODES', 'WURLI', 'PAD',
  ],
  TrackCategory.leadVocal: ['VOCAL', 'VOX', 'VOC', 'LEAD', 'SING', 'LV'],
  TrackCategory.backingVocal: [
    'BGVOX', 'BGV', 'BVOX', 'BV', 'BACK', 'BCK', 'HARM', 'CHOIR', 'GANG',
  ],
  TrackCategory.fx: ['VERB', 'DELAY', 'DLY', 'REV', 'AMB', 'SFX', 'NOISE', 'FX'],
};

/// `(token, category)` pairs sorted longest-token-first, so a containment scan
/// returns the most specific match. Built once at startup.
final List<MapEntry<String, TrackCategory>> _ranked = () {
  final out = <MapEntry<String, TrackCategory>>[];
  for (final e in _tokens.entries) {
    for (final t in e.value) {
      out.add(MapEntry(t, e.key));
    }
  }
  out.sort((a, b) => b.key.length.compareTo(a.key.length));
  return out;
}();

/// The category a label reads as, or `null` if nothing is recognised.
TrackCategory? categoryForLabel(String label) {
  final up = label.toUpperCase();
  if (up.trim().isEmpty) return null;
  for (final entry in _ranked) {
    if (up.contains(entry.key)) return entry.value;
  }
  return null;
}

/// The tape tint for a label, or `null` to keep the default cream (unrecognised,
/// or auto-colour is off — callers pass `enabled: false` to force the latter).
Color? autoTapeColor(String label, {bool enabled = true}) {
  if (!enabled) return null;
  final cat = categoryForLabel(label);
  return cat == null ? null : _tapeTint[cat];
}
