import 'dart:async';
import 'dart:convert';
import 'dart:io' show Platform, Process, File;
import 'dart:math' as math;

import 'package:desktop_drop/desktop_drop.dart';
import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart'
    show KeyDownEvent, KeyEvent, KeyRepeatEvent, LogicalKeyboardKey;
import 'package:just_audio/just_audio.dart';

import '../src/rust/api/device.dart';
import '../src/rust/api/engine.dart';
import '../src/rust/api/mix.dart';
import '../src/rust/api/preview.dart';
import '../src/rust/api/rename.dart';
import '../src/rust/api/scan.dart';
import 'track_colors.dart';
import '../src/rust/api/settings.dart';
import 'console_controls.dart';

/// One playable entry in the References audition box: a single mono track, or a
/// stereo pair (two mono files played phase-locked via a combined temp WAV).
class _RefItem {
  _RefItem(this.label, this.paths, this.stereo);
  final String label;
  final List<String> paths; // 1 for mono, 2 (L, R) for a stereo pair
  final bool stereo;
  String get key => paths.join('|');
}

/// One console channel strip: a mono track, or a stereo pair sharing a fader.
// Sweepable shelf corners. The knob position is 0..1; these map it (log) to a
// corner frequency in Hz. The defaults recover the classic fixed corners so a
// freshly-loaded strip sounds exactly as it did under the old toggles.
double loShelfHz(double v) =>
    40 * math.pow(8, v.clamp(0.0, 1.0)).toDouble(); // 40 → 320 Hz
double hiShelfHz(double v) =>
    3000 * math.pow(16000 / 3000, v.clamp(0.0, 1.0)).toDouble(); // 3 → 16 kHz
const double kLoShelfDefault = 1 / 3; // 40·8^(1/3) ≈ 80 Hz (old fixed low)
const double kHiShelfDefault = 0.7193; // ≈ 10 kHz (old default high corner)
// The old high-shelf toggle offered 7 kHz as its "AIR" corner — its normalized
// position, so a migrated highAir strip lands on the same frequency.
const double kHiShelf7kPos = 0.5062; // 3000·(16/3)^v ≈ 7 kHz

class Strip {
  Strip({required this.label, required this.trackNums, required this.recorded})
    : gain = recorded ? kUnityGain : 0.0;

  final String label; // "1".."6", "7/8", "9/10"
  final List<int> trackNums; // [1] or [7, 8]
  final bool recorded; // any track in the strip holds audio

  // Live mix state (visual now; audible when the DSP engine lands).
  double gain; // 0..1 fader position
  double pan = 0.0; // -1..1 (stereo strips = balance)
  bool mute = false;
  bool solo = false;
  bool bypass = false; // EQ + COMP + FX off (dry); gain/pan still apply

  // Two compressors in series, each with its own amount: FAST (1176) then SLOW
  // (LA-2A). Both always run; the basic strip edits FAST, the expanded super
  // strip adds SLOW alongside it.
  double compFast = 0.0, compSlow = 0.0; // 0..1 each

  // EQ. Low + high are shelves with a sweepable corner (freq 0..1 → Hz) and a
  // gain (-1..1). Two mid bells always apply — a wide bell (basic) and a narrow
  // notch (super) — each with its own sweep + amount.
  double eqLowFreq = kLoShelfDefault, eqLow = 0.0;
  double eqMidWideFreq = 0.5, eqMidWide = 0.0;
  double eqMidNarrowFreq = 0.5, eqMidNarrow = 0.0;
  double eqHighFreq = kHiShelfDefault, eqHigh = 0.0;

  // VERB: two per-strip reverb sends, both always live. The basic strip edits
  // ROOM; the super strip adds VOCAL (ambience).
  double verbRoom = 0.0; // 0..1 send to the ROOM (instrument) reverb
  double verbVocal = 0.0; // 0..1 send to the VOCAL (plate/hall) reverb
  // DELAY: per-strip send/return, revealed below the plate in SUPER. Each strip
  // owns its send level, repeat time and character (SLAP/ECHO/AMBIENT).
  double delaySend = 0.0; // 0..1 send to this strip's DELAY line
  double delayTimeS = 0.38; // repeat time, seconds
  int delayMode = 1; // 0 SLAP / 1 ECHO / 2 AMBIENT
  String name = ''; // user label on the strip's tape (≤ 5 chars)

  bool get stereo => trackNums.length > 1;
}

/// Holds the 8 strips and the derived solo/mute audibility. Visual for now:
/// `isAudible` drives dimming; the real mixer graph will read the same state.
class MixerState extends ChangeNotifier {
  MixerState(this.strips, {this.recorded = const {}});

  final List<Strip> strips;

  /// Track numbers (1..=12) that currently hold real audio — a channel is
  /// draggable only when it's recorded; any channel is a valid drop target.
  final Set<int> recorded;

  // Engine hooks (wired by the pane) — fire the real mixer as state changes.
  void Function(int strip, double gain)? onGain;
  void Function(int strip, double pan)? onPan;
  void Function(int strip, bool mute)? onMute;
  void Function(int strip, bool solo)? onSolo;
  void Function(int strip, bool bypass)? onBypass;
  void Function(
    int strip,
    double low,
    double lowFreq,
    double midWideFreq,
    double midWideAmt,
    double midNarrowFreq,
    double midNarrowAmt,
    double highFreq,
    double highAmt,
  )?
  onEq;
  void Function(int strip, double fast, double slow)? onComp;
  void Function(int strip, int bus, double level)? onReverb;
  void Function(int strip, double level)? onDelay;
  void Function(int strip, double seconds)? onDelayTime;
  void Function(int strip, int mode)? onDelayMode;

  void _pushComp(Strip s) => onComp?.call(indexOf(s), s.compFast, s.compSlow);

  void _pushEq(Strip s) => onEq?.call(
    indexOf(s),
    s.eqLow,
    loShelfHz(s.eqLowFreq),
    s.eqMidWideFreq,
    s.eqMidWide,
    s.eqMidNarrowFreq,
    s.eqMidNarrow,
    hiShelfHz(s.eqHighFreq),
    s.eqHigh,
  );

  int indexOf(Strip s) => strips.indexOf(s);

  bool get anySolo => strips.any((s) => s.solo);

  /// Heard when nothing is soloed (or this strip is soloed) and not muted.
  bool isAudible(Strip s) => s.recorded && (!anySolo || s.solo) && !s.mute;

  void setGain(Strip s, double v) {
    s.gain = v.clamp(0, 1);
    onGain?.call(indexOf(s), s.gain);
    notifyListeners();
  }

  void setPan(Strip s, double v) {
    s.pan = v.clamp(-1, 1);
    onPan?.call(indexOf(s), s.pan);
    notifyListeners();
  }

  void toggleMute(Strip s) {
    s.mute = !s.mute;
    onMute?.call(indexOf(s), s.mute);
    notifyListeners();
  }

  void toggleSolo(Strip s) {
    s.solo = !s.solo;
    onSolo?.call(indexOf(s), s.solo);
    notifyListeners();
  }

  void toggleBypass(Strip s) {
    s.bypass = !s.bypass;
    onBypass?.call(indexOf(s), s.bypass);
    notifyListeners();
  }

  // Compressors — FAST (basic) and SLOW (super). Both always in the chain.
  void setCompFast(Strip s, double v) => _set(() {
    s.compFast = v.clamp(0.0, 1.0);
    _pushComp(s);
  });
  void setCompSlow(Strip s, double v) => _set(() {
    s.compSlow = v.clamp(0.0, 1.0);
    _pushComp(s);
  });

  // High shelf — sweepable corner + gain.
  void setEqHigh(Strip s, double v) => _set(() {
    s.eqHigh = v.clamp(-1.0, 1.0);
    _pushEq(s);
  });
  void setEqHighFreq(Strip s, double v) => _set(() {
    s.eqHighFreq = v.clamp(0.0, 1.0);
    _pushEq(s);
  });
  // Wide mid bell (basic).
  void setEqMidWideFreq(Strip s, double v) => _set(() {
    s.eqMidWideFreq = v.clamp(0.0, 1.0);
    _pushEq(s);
  });
  void setEqMidWide(Strip s, double v) => _set(() {
    s.eqMidWide = v.clamp(-1.0, 1.0);
    _pushEq(s);
  });
  // Narrow mid notch (super).
  void setEqMidNarrowFreq(Strip s, double v) => _set(() {
    s.eqMidNarrowFreq = v.clamp(0.0, 1.0);
    _pushEq(s);
  });
  void setEqMidNarrow(Strip s, double v) => _set(() {
    s.eqMidNarrow = v.clamp(-1.0, 1.0);
    _pushEq(s);
  });
  // Low shelf — sweepable corner + gain.
  void setEqLow(Strip s, double v) => _set(() {
    s.eqLow = v.clamp(-1, 1);
    _pushEq(s);
  });
  void setEqLowFreq(Strip s, double v) => _set(() {
    s.eqLowFreq = v.clamp(0.0, 1.0);
    _pushEq(s);
  });

  // Reverb sends — ROOM (basic) and VOCAL/ambience (super). Both always live.
  void setVerbRoom(Strip s, double v) => _set(() {
    s.verbRoom = v.clamp(0.0, 1.0);
    onReverb?.call(indexOf(s), 0, s.verbRoom);
  });
  void setVerbVocal(Strip s, double v) => _set(() {
    s.verbVocal = v.clamp(0.0, 1.0);
    onReverb?.call(indexOf(s), 1, s.verbVocal);
  });
  // DELAY send — feeds this strip's own delay line in the engine.
  void setDelaySend(Strip s, double v) => _set(() {
    s.delaySend = v.clamp(0.0, 1.0);
    onDelay?.call(indexOf(s), s.delaySend);
  });

  // DELAY repeat time (seconds) — per strip.
  static const double delayMinS = 0.02;
  static const double delayMaxS = 1.5;
  void setDelayTime(Strip s, double seconds) => _set(() {
    s.delayTimeS = seconds.clamp(delayMinS, delayMaxS);
    onDelayTime?.call(indexOf(s), s.delayTimeS);
  });

  // DELAY character — 0 SLAP / 1 ECHO / 2 AMBIENT, per strip.
  void setDelayMode(Strip s, int mode) => _set(() {
    s.delayMode = mode.clamp(0, 2);
    onDelayMode?.call(indexOf(s), s.delayMode);
  });

  void setName(Strip s, String v) =>
      _set(() => s.name = v.length > 5 ? v.substring(0, 5) : v);

  /// Reset a strip's mix state — label, fader, pan, EQ, comp, reverb,
  /// mute/solo — to defaults, and push the cleared values to the engine. Leaves
  /// the underlying audio files and their names untouched (this is a mixer
  /// reset, not the audio "Clear channel").
  void resetStrip(Strip s) => _set(() {
    s.name = '';
    s.gain = s.recorded ? kUnityGain : 0.0;
    s.pan = 0.0;
    s.mute = false;
    s.solo = false;
    s.bypass = false;
    s.compFast = 0.0;
    s.compSlow = 0.0;
    s.eqLowFreq = kLoShelfDefault;
    s.eqLow = 0.0;
    s.eqMidWideFreq = 0.5;
    s.eqMidWide = 0.0;
    s.eqMidNarrowFreq = 0.5;
    s.eqMidNarrow = 0.0;
    s.eqHighFreq = kHiShelfDefault;
    s.eqHigh = 0.0;
    s.verbRoom = 0.0;
    s.verbVocal = 0.0;
    s.delaySend = 0.0;
    s.delayTimeS = 0.38;
    s.delayMode = 1;
    final i = indexOf(s);
    onGain?.call(i, s.gain);
    onPan?.call(i, s.pan);
    onMute?.call(i, s.mute);
    onSolo?.call(i, s.solo);
    onBypass?.call(i, s.bypass);
    _pushEq(s);
    _pushComp(s);
    onReverb?.call(i, 0, 0.0);
    onReverb?.call(i, 1, 0.0);
    onDelay?.call(i, 0.0);
    onDelayTime?.call(i, s.delayTimeS);
    onDelayMode?.call(i, s.delayMode);
  });

  void _set(VoidCallback mutate) {
    mutate();
    notifyListeners();
  }

  /// Per-strip state as JSON-ready maps (for saving the mix).
  Map<String, dynamic> _stripToJson(Strip s) => {
    'gain': s.gain,
    'pan': s.pan,
    'mute': s.mute,
    'solo': s.solo,
    'bypass': s.bypass,
    'compFast': s.compFast,
    'compSlowAmt': s.compSlow,
    'eqLowFreq': s.eqLowFreq,
    'eqLow': s.eqLow,
    'eqMidWideFreq': s.eqMidWideFreq,
    'eqMidWide': s.eqMidWide,
    'eqMidNarrowFreq': s.eqMidNarrowFreq,
    'eqMidNarrow': s.eqMidNarrow,
    'eqHighFreq': s.eqHighFreq,
    'eqHigh': s.eqHigh,
    'verbRoom': s.verbRoom,
    'verbVocal': s.verbVocal,
    'delaySend': s.delaySend,
    'delayTime': s.delayTimeS,
    'delayMode': s.delayMode,
    'name': s.name,
  };

  List<Map<String, dynamic>> stripsJson() => [
    for (final s in strips) _stripToJson(s),
  ];

  /// Per-strip state keyed by each of the strip's track numbers. A track move
  /// or copy changes the song's content fingerprint (so the saved mix no longer
  /// matches by key) and reshuffles which channel holds which audio — keying by
  /// track number lets the label + settings follow the audio to its new slot.
  Map<int, Map<String, dynamic>> stateByTrack() => {
    for (final s in strips)
      for (final tr in s.trackNums) tr: _stripToJson(s),
  };

  /// Apply one saved strip map onto [s] (clamping, ignoring extras, migrating
  /// legacy keys). Shared by the whole-mix restore and the per-track carry.
  void _applyMapToStrip(Strip s, Map m) {
    double d(String k, double fallback) =>
        (m[k] as num?)?.toDouble() ?? fallback;
    s.gain = d('gain', s.gain).clamp(0, 1);
    s.pan = d('pan', s.pan).clamp(-1, 1);
    s.mute = m['mute'] as bool? ?? s.mute;
    s.solo = m['solo'] as bool? ?? s.solo;
    s.bypass = m['bypass'] as bool? ?? s.bypass;
    // COMP: per-voice amounts. Migrate the oldest schema (a single 'comp' + a
    // 'compSlow' bool that chose the voice) into the right voice.
    final oldComp = (m['comp'] as num?)?.toDouble() ?? 0.0;
    final oldSlow = m['compSlow'] is bool && (m['compSlow'] as bool);
    s.compFast = d('compFast', oldSlow ? 0.0 : oldComp).clamp(0, 1);
    s.compSlow = d('compSlowAmt', oldSlow ? oldComp : 0.0).clamp(0, 1);
    // LOW shelf: gain + sweepable corner (pre-sweep blobs default to ≈80 Hz).
    s.eqLow = d('eqLow', s.eqLow).clamp(-1, 1);
    s.eqLowFreq = d('eqLowFreq', s.eqLowFreq).clamp(0, 1);
    // MID: legacy single-band 'eqMid'/'eqMidFreq' migrates into the wide band.
    s.eqMidWideFreq = d(
      'eqMidWideFreq',
      d('eqMidFreq', s.eqMidWideFreq),
    ).clamp(0, 1);
    s.eqMidWide = d('eqMidWide', d('eqMid', s.eqMidWide)).clamp(-1, 1);
    s.eqMidNarrowFreq = d('eqMidNarrowFreq', s.eqMidNarrowFreq).clamp(0, 1);
    s.eqMidNarrow = d('eqMidNarrow', s.eqMidNarrow).clamp(-1, 1);
    // HIGH shelf: now one sweepable band. v2 stores 'eqHigh'/'eqHighFreq'
    // directly; migrate v1's two corner gains + 'highAir' toggle into the single
    // gain/corner that was active, so the sound carries over unchanged.
    if (m.containsKey('eqHigh') || m.containsKey('eqHighFreq')) {
      s.eqHigh = d('eqHigh', s.eqHigh).clamp(-1, 1);
      s.eqHighFreq = d('eqHighFreq', s.eqHighFreq).clamp(0, 1);
    } else {
      final air = m['highAir'] as bool? ?? false;
      s.eqHigh = (air ? d('eqHigh7k', 0.0) : d('eqHigh10k', 0.0)).clamp(-1, 1);
      s.eqHighFreq = air ? kHiShelf7kPos : kHiShelfDefault;
    }
    // 'aux2' is the pre-dual-send schema: fall back to it for the ROOM send.
    s.verbRoom = d('verbRoom', d('aux2', s.verbRoom)).clamp(0, 1);
    s.verbVocal = d('verbVocal', s.verbVocal).clamp(0, 1);
    s.delaySend = d('delaySend', s.delaySend).clamp(0, 1);
    s.delayTimeS = d('delayTime', s.delayTimeS).clamp(delayMinS, delayMaxS);
    s.delayMode = ((m['delayMode'] as num?)?.toInt() ?? s.delayMode).clamp(0, 2);
    final nm = m['name'] as String?;
    if (nm != null) s.name = nm.length > 5 ? nm.substring(0, 5) : nm;
  }

  /// Apply saved per-strip state (from [stripsJson]); clamps and ignores extras.
  void applyStripsJson(List<dynamic> data) {
    for (var i = 0; i < strips.length && i < data.length; i++) {
      _applyMapToStrip(strips[i], data[i] as Map);
    }
    notifyListeners();
  }

  /// Apply carried-over per-track state after a move/copy, matching each strip
  /// by its primary track number so labels + settings follow the audio.
  void applyStateByTrack(Map<int, Map<String, dynamic>> byTrack) {
    for (final s in strips) {
      final m = byTrack[s.trackNums.first];
      if (m != null) _applyMapToStrip(s, m);
    }
    notifyListeners();
  }

  /// Push every strip's current state to the engine (after a bulk restore).
  void pushAllToEngine() {
    for (var i = 0; i < strips.length; i++) {
      final s = strips[i];
      onGain?.call(i, s.gain);
      onPan?.call(i, s.pan);
      onMute?.call(i, s.mute);
      onSolo?.call(i, s.solo);
      onBypass?.call(i, s.bypass);
      _pushEq(s);
      _pushComp(s);
      onReverb?.call(i, 0, s.verbRoom);
      onReverb?.call(i, 1, s.verbVocal);
      onDelay?.call(i, s.delaySend);
      onDelayTime?.call(i, s.delayTimeS);
      onDelayMode?.call(i, s.delayMode);
    }
  }

  /// Build the console strips from a device-aware [SongLayoutDto] (Tascam:
  /// 6 mono + 7/8 + 9/10; OP-1 Field: 4 stereo tapes). Strip order and indices
  /// match the mixer engine, which builds from the same device spec. The
  /// `recorded` track-number set (drag/drop targets) comes from [tracks] — the
  /// exact per-track audio flags; it's empty for devices `list_tracks` doesn't
  /// recognise (e.g. OP-1F), which is fine since their track edits are disabled.
  static MixerState fromLayout(SongLayoutDto layout, List<TrackDto> tracks) {
    return MixerState(
      [
        for (final s in layout.strips)
          Strip(
            label: s.label,
            trackNums: s.trackNums.toList(),
            recorded: s.recorded,
          ),
      ],
      recorded: {
        for (final t in tracks)
          if (t.recorded) t.tr,
      },
    );
  }
}

/// The console view of a song: a channel strip per track group over a transport,
/// styled after the Model 12, playing through the real-time mixer engine.
class ConsolePane extends StatefulWidget {
  const ConsolePane({
    super.key,
    required this.song,
    required this.onApplied,
    this.onClose,
    this.autoColorLabels = false,
    this.references,
  });

  final SongDto song;

  /// The card's "References" song (if one exists and isn't the open song),
  /// surfaced as a hover-to-play audition box in the master section.
  final SongDto? references;

  /// When true, tint each strip's tape label by its instrument convention.
  final bool autoColorLabels;

  /// Called after a rename here so the list re-scans + refreshes undo.
  final Future<void> Function(String message) onApplied;

  /// Shown as a back affordance in the narrow (single-pane) layout.
  final VoidCallback? onClose;

  @override
  State<ConsolePane> createState() => _ConsolePaneState();
}

class _ConsolePaneState extends State<ConsolePane> {
  // Not final: a rename of the open song changes its folder on disk. The parent
  // keeps the SAME console (stable key) and feeds us the fresh SongDto, so we
  // adopt the new path in place (see didUpdateWidget) — no reload, and track
  // copy/move keeps working against the live directory.
  late String _name = widget.song.name;
  late String _folder = widget.song.folder;

  MixerState? _mix;
  bool _loading = true; // listing tracks (fast)
  bool _reloading =
      false; // re-scanning after a track edit (keep console visible)
  bool _engineReady = false; // song decoded into the real-time mixer
  bool _playing = false;
  double _durMs = 0;
  double _main = kUnityGain;
  bool _limiterOn = true; // master brickwall limiter
  double _loudness =
      0.5; // monitor loudness: 0 clean/dynamic → 1 commercial-loud
  // Song-scoped scratch notes. Source of truth is the off-card settings JSON
  // (saved with the rest of the mix); also mirrored to the card as notes.txt.
  String _notes = '';
  Timer? _noteCardTimer; // aggressive debounce for the SD-card mirror write
  // false once the card mirror has caught up with the latest edit (drives the
  // little "saving…/saved" mark on the notepad).
  final ValueNotifier<bool> _noteSaving = ValueNotifier(false);
  String? _auditionLabel; // "SOLO x" shown on the LCD during a hover-preview
  String? _error;
  // Device theme id from the song layout ("tascam" / "op1f"); drives the
  // console skin (OP-1 Field gets a light surface treatment).
  String _themeId = 'tascam';
  // Whether the active device supports drop-to-import a WAV onto a channel.
  // Gates the per-strip drop target so devices that can't (Tapelet) don't offer
  // it.
  bool _canImport = false;
  // Whether a drop prepares a file for external import (OP-1 Field, whose Field
  // Kit mount is read-only) rather than writing the device. Routes the drop to
  // `prepareImportFile` + a hand-off dialog instead of `applyReferenceImport`.
  bool _importPrepareOnly = false;

  // ---- References audition box -------------------------------------------
  // An independent looping player (just_audio), separate from the Rust mixer
  // engine, so a reference can play *over* the song you're mixing. Hover a
  // vinyl to audition it; click to pin it playing while you work.
  final AudioPlayer _refPlayer = AudioPlayer();
  List<_RefItem> _refItems = const [];
  int? _refHover; // vinyl under the pointer (previewing)
  int? _refPinned; // vinyl clicked to keep looping
  int? _refCurrent; // vinyl currently loaded in the player
  int _refToken = 0; // guards against a slow stereo build overriding a newer pick
  bool _refPausedMain = false; // we paused the mix to audition a reference
  Timer? _refExitTimer; // debounce resume, so sweeping vinyls doesn't blip the mix
  final Map<String, String> _stereoCache = {}; // pair key → combined temp WAV
  final Map<String, Duration> _refResume = {}; // item key → last playhead, for resume

  final ValueNotifier<double> _posMs = ValueNotifier(0);
  // Stereo master meters: (level, peakHold) each, 0..1.
  final ValueNotifier<(double, double)> _meterL = ValueNotifier((0, 0));
  final ValueNotifier<(double, double)> _meterR = ValueNotifier((0, 0));
  // Live value readout on the LCD while a control is hovered or turned.
  final ValueNotifier<String?> _readout = ValueNotifier(null);
  Timer? _readoutClear;
  double _peakHoldL = 0;
  double _peakHoldR = 0;
  bool _scrubbing = false;
  bool _polling = false;
  bool _exporting = false; // a WAV export is in flight
  bool _importing = false; // a dropped-file import is in flight
  int? _importingTr; // first track of the strip currently importing (busy UI)
  // Strips widened into their double-width "super" form, keyed by first track.
  final Set<int> _expanded = {};
  Timer? _poll;

  // Per-song settings persistence (off-card, keyed by content fingerprint).
  String? _fingerprint;
  Timer? _saveTimer;
  bool _restoring = false; // suppress saves while applying a restore
  bool _dirty = false; // a genuine user/engine edit is pending a save
  static const int _settingsVersion = 1;

  /// Show a control's value on the LCD; refreshes while turning (which cancels
  /// any pending clear, so dragging off the knob keeps it up). Null clears soon.
  void _report(String? text) {
    _readoutClear?.cancel();
    if (text == null) {
      _readoutClear = Timer(
        const Duration(milliseconds: 600),
        () => _readout.value = null,
      );
    } else {
      _readout.value = text;
    }
  }

  /// Expand/collapse a strip's double-width "super" form (advanced controls).
  void _toggleExpanded(Strip s) {
    final key = s.trackNums.first;
    setState(() {
      if (!_expanded.remove(key)) _expanded.add(key);
    });
  }

  /// True when every recorded strip is in its SUPER form.
  bool get _allSuper {
    final recorded = _mix?.strips.where((s) => s.recorded) ?? const <Strip>[];
    return recorded.isNotEmpty &&
        recorded.every((s) => _expanded.contains(s.trackNums.first));
  }

  /// Console-wide SUPER: expand every recorded strip at once, or collapse them
  /// all. Per-strip chevrons still override individuals afterwards.
  void _toggleAllSuper() {
    final recorded =
        _mix?.strips.where((s) => s.recorded).toList() ?? const <Strip>[];
    final turnOn = !_allSuper;
    setState(() {
      _expanded.clear();
      if (turnOn) {
        for (final s in recorded) {
          _expanded.add(s.trackNums.first);
        }
      }
    });
  }

  /// Toggle the master brickwall limiter. The engine always limits today; fully
  /// wiring this needs a Rust `engine_set_limiter(enabled)` binding (a
  /// `limiter_enabled: AtomicBool` checked in the fill callback) + a bridge
  /// regen. Until that lands this updates the UI + LCD only (no audio change);
  /// activate by uncommenting the engine call below once the binding exists.
  void _toggleLimiter() {
    setState(() => _limiterOn = !_limiterOn);
    _report('LIMITER  ${_limiterOn ? 'ON' : 'OFF'}');
    if (_engineReady) engineSetLimiter(enabled: _limiterOn);
  }

  void _setLoudness(double v) {
    setState(() => _loudness = v.clamp(0.0, 1.0));
    if (_engineReady) engineSetLoudness(amount: _loudness);
    _report('LOUDNESS  ${(_loudness * 100).round()}%');
    _scheduleSave();
  }

  /// A keystroke in the notepad. Off-card persistence rides the usual 500 ms
  /// mix save; the SD-card mirror is debounced harder (1.2 s after the last
  /// keystroke) so a flurry of typing becomes one card write, not dozens.
  void _setNotes(String v) {
    if (v == _notes) return;
    _notes = v;
    _noteSaving.value = true;
    _scheduleSave(); // off-card JSON (source of truth)
    _noteCardTimer?.cancel();
    _noteCardTimer = Timer(const Duration(milliseconds: 1200), _mirrorNoteToCard);
  }

  /// Write the current notes to the card as `notes.txt` (atomic, additive).
  /// Best-effort: a card that's slow or absent must never block editing.
  Future<void> _mirrorNoteToCard() async {
    try {
      await writeSongNote(folder: _folder, text: _notes);
    } catch (_) {
      // Mirror only — the off-card JSON already holds the authoritative copy.
    } finally {
      if (mounted) _noteSaving.value = false;
    }
  }

  @override
  void initState() {
    super.initState();
    _load();
    _loadReferences();
  }

  @override
  void didUpdateWidget(covariant ConsolePane old) {
    super.didUpdateWidget(old);
    // The open song was renamed (folder moved on disk) — adopt the live path so
    // subsequent track copy/move/clear hit the real directory, without a reload.
    if (widget.song.folder != old.song.folder) _folder = widget.song.folder;
    if (widget.song.name != old.song.name) _name = widget.song.name;
  }

  /// Build the References audition items from the card's "References" song:
  /// strip-aware (6 mono + pairs 7/8, 9/10, 11/12), showing only non-empty
  /// slots. A pair with audio on both sides is one phase-locked stereo vinyl;
  /// a pair with only one side falls back to that single mono track.
  Future<void> _loadReferences() async {
    final ref = widget.references;
    if (ref == null) return;
    try {
      _refPlayer.setLoopMode(LoopMode.one);
      final tracks = await listTracks(folder: ref.folder);
      if (!mounted) return;
      final byTr = {for (final t in tracks) t.tr: t};
      bool rec(int n) => byTr[n]?.recorded ?? false;
      String path(int n) => byTr[n]!.path;

      // Pull the reference song's own strip labels (if it has a saved mix), so a
      // vinyl shows "Mexico" rather than "7/8". strips[0..5]=TR1–6, 6=7/8, 7=9/10.
      final labels = await _referenceLabels(ref.folder);
      int? stripIndex(int n) => switch (n) {
            >= 1 && <= 6 => n - 1,
            7 || 8 => 6,
            9 || 10 => 7,
            _ => null, // 11/12 isn't a mixer strip
          };
      String labelFor(int primaryTr, String fallback) {
        final si = stripIndex(primaryTr);
        final nm = si == null ? null : labels[si];
        return (nm != null && nm.isNotEmpty) ? nm : fallback;
      }

      final items = <_RefItem>[];
      for (var n = 1; n <= 6; n++) {
        if (rec(n)) items.add(_RefItem(labelFor(n, '$n'), [path(n)], false));
      }
      for (final pair in const [
        [7, 8],
        [9, 10],
        [11, 12],
      ]) {
        final a = pair[0], b = pair[1];
        final fallback = a == 11 ? 'MIX' : '$a/$b';
        if (rec(a) && rec(b)) {
          items.add(_RefItem(labelFor(a, fallback), [path(a), path(b)], true));
        } else if (rec(a)) {
          items.add(_RefItem(labelFor(a, '$a'), [path(a)], false));
        } else if (rec(b)) {
          items.add(_RefItem(labelFor(b, '$b'), [path(b)], false));
        }
      }
      setState(() => _refItems = items);
    } catch (e) {
      debugPrint('load references failed: $e');
    }
  }

  /// The reference song's 8 strip labels (null where unset), from its saved mix.
  Future<List<String?>> _referenceLabels(String folder) async {
    final labels = List<String?>.filled(8, null);
    try {
      final fp = await songFingerprint(folder: folder);
      final raw = await readSongSettings(fingerprint: fp);
      if (raw == null) return labels;
      final data = jsonDecode(raw) as Map<String, dynamic>;
      final strips = (data['strips'] as List?) ?? const [];
      for (var i = 0; i < strips.length && i < 8; i++) {
        final nm = (strips[i] as Map)['name'] as String?;
        if (nm != null && nm.trim().isNotEmpty) labels[i] = nm.trim();
      }
    } catch (_) {
      // No saved mix / odd schema → fall back to slot labels.
    }
    return labels;
  }

  // The vinyl that should be sounding: a hovered one previews over a pinned one.
  int? get _refActive => _refHover ?? _refPinned;

  void _refHoverEnter(int i) {
    // Hand the ears to the reference: pause the mix while auditioning. Cancel a
    // pending resume so sweeping in from another vinyl keeps the mix paused.
    _refExitTimer?.cancel();
    if (_engineReady && _playing && !_refPausedMain) {
      _refPausedMain = true;
      enginePause();
      setState(() => _playing = false);
    }
    setState(() => _refHover = i);
    _playRef(i);
  }

  void _refHoverExit() {
    setState(() => _refHover = null);
    // Debounce the handback so a quick pass between vinyls doesn't blip the mix.
    _refExitTimer?.cancel();
    _refExitTimer = Timer(const Duration(milliseconds: 150), () {
      if (!mounted || _refHover != null) return; // another vinyl took over
      // Give the ears back to the mix (only if we paused it for this hover).
      if (_refPausedMain) {
        _refPausedMain = false;
        if (_engineReady) {
          enginePlay();
          setState(() => _playing = true);
        }
      }
      _playRef(_refPinned); // keep a pinned reference going over the mix, else stop
    });
  }

  void _refTap(int i) {
    setState(() => _refPinned = _refPinned == i ? null : i);
    _playRef(_refActive);
  }

  /// Play (looped) the reference at `index`, or stop when null. Stereo pairs are
  /// combined into a cached phase-locked WAV first; a `_refToken` guard drops a
  /// build that finished after the pointer moved on.
  Future<void> _playRef(int? index) async {
    final token = ++_refToken;
    // Remember where the currently-loaded reference had got to, so hovering it
    // again resumes rather than restarts.
    final cur = _refCurrent;
    if (cur != null && cur < _refItems.length) {
      _refResume[_refItems[cur].key] = _refPlayer.position;
    }
    try {
      if (index == null) {
        _refCurrent = null;
        await _refPlayer.stop();
        return;
      }
      // Already the loaded, playing reference? leave it running.
      if (index == cur && _refPlayer.playing) return;

      final item = _refItems[index];
      var path = item.paths.first;
      if (item.stereo) {
        path = _stereoCache[item.key] ??
            await buildStereoPreview(
              leftPath: item.paths[0],
              rightPath: item.paths[1],
            );
        if (token != _refToken || !mounted) return;
        _stereoCache[item.key] = path;
      }
      _refCurrent = index;
      final dur = await _refPlayer.setFilePath(path);
      if (token != _refToken || !mounted) return;
      // Resume from where this reference last left off (within its length).
      final resume = _refResume[item.key];
      if (resume != null &&
          resume > Duration.zero &&
          (dur == null || resume < dur)) {
        await _refPlayer.seek(resume);
        if (token != _refToken || !mounted) return;
      }
      await _refPlayer.play();
    } catch (e) {
      debugPrint('reference playback failed: $e');
      if (mounted && token == _refToken) _report('Reference playback failed');
    }
  }

  Future<void> _load() async {
    try {
      final layout = await songLayout(folder: _folder);
      final tracks = await listTracks(folder: _folder);
      if (!mounted) return;
      final mix = MixerState.fromLayout(layout, tracks);
      mix.onGain = (i, v) => engineSetGain(strip: i, value: v);
      mix.onPan = (i, v) => engineSetPan(strip: i, value: v);
      mix.onMute = (i, m) => engineSetMute(strip: i, mute: m);
      mix.onSolo = (i, s) => engineSetSolo(strip: i, solo: s);
      mix.onBypass = (i, b) => engineSetBypass(strip: i, bypass: b);
      mix.onEq = (i, low, lf, mwf, mwa, mnf, mna, hf, ha) => engineSetEq(
        strip: i,
        low: low,
        lowFreq: lf,
        midWideFreq: mwf,
        midWideAmt: mwa,
        midNarrowFreq: mnf,
        midNarrowAmt: mna,
        highFreq: hf,
        highAmt: ha,
      );
      mix.onComp = (i, fast, slow) =>
          engineSetComp(strip: i, fast: fast, slow: slow);
      mix.onReverb = (i, bus, v) =>
          engineSetReverbSend(strip: i, bus: bus, value: v);
      mix.onDelay = (i, v) => engineSetDelaySend(strip: i, value: v);
      mix.onDelayTime = (i, sec) => engineSetDelayTime(strip: i, seconds: sec);
      mix.onDelayMode = (i, m) => engineSetDelayMode(strip: i, mode: m);
      mix.addListener(_scheduleSave);
      setState(() {
        _mix = mix;
        _themeId = layout.themeId;
        _canImport = layout.canImport;
        _importPrepareOnly = layout.importPrepareOnly;
        _loading = false;
      });
      await _initEngine();
    } catch (e, st) {
      debugPrint('ConsolePane load failed: $e\n$st');
      if (mounted) {
        setState(() {
          _error = '$e';
          _loading = false;
        });
      }
    }
  }

  /// Decode the song into the real-time mixer, then poll its state for the UI.
  Future<void> _initEngine() async {
    try {
      final dur = await engineLoad(folder: _folder);
      if (!mounted) return;
      engineSetMaster(value: _main);
      engineSetLimiter(enabled: _limiterOn); // engine resets to on each load
      engineSetLoudness(amount: _loudness);
      setState(() {
        _durMs = dur;
        _engineReady = true;
      });
      // engineLoad has reset the engine to defaults; now restore any saved mix
      // on top (so it wins over the auto defaults).
      await _restoreSettings();
      _poll = Timer.periodic(const Duration(milliseconds: 40), (_) => _tick());
    } catch (e, st) {
      debugPrint('ConsolePane engine init failed: $e\n$st');
      if (mounted) setState(() => _error = '$e');
    }
  }

  /// Load this song's saved mix (if any) and apply it to the UI + engine.
  /// Keyed by a content fingerprint so it survives the app's own renames.
  Future<void> _restoreSettings() async {
    final mix = _mix;
    if (mix == null) return;
    // Suppress saves for the WHOLE restore, not just the apply: the fingerprint
    // lookup and the settings read both await (slow over the OP-1F's NFS mount),
    // and a stray change landing in that window would schedule a save of the
    // still-default mix — overwriting the song's real saved settings. Held until
    // the finally below.
    _restoring = true;
    try {
      final fp = await songFingerprint(folder: _folder);
      if (!mounted) return;
      _fingerprint = fp;
      final raw = await readSongSettings(fingerprint: fp);
      if (!mounted) return;
      if (raw == null) {
        // No off-card mix on this machine — but the card may still carry a
        // notes.txt written elsewhere. Pull it in so notes travel with the card.
        final carded = await readSongNote(folder: _folder);
        if (mounted && carded != null && carded.isNotEmpty) {
          setState(() => _notes = carded);
        }
        return;
      }
      final data = jsonDecode(raw) as Map<String, dynamic>;
      if (data['v'] != _settingsVersion) return;
      _notes = (data['notes'] as String?) ?? '';
      mix.applyStripsJson((data['strips'] as List?) ?? const []);
      final master = (data['master'] as num?)?.toDouble();
      if (master != null) {
        _main = master.clamp(0.0, 1.0);
        engineSetMaster(value: _main);
      }
      final loud = (data['loudness'] as num?)?.toDouble();
      if (loud != null) {
        _loudness = loud.clamp(0.0, 1.0);
        engineSetLoudness(amount: _loudness);
      }
      // DELAY time/mode are now per-strip, restored by applyStripsJson above
      // (legacy top-level 'delayTime'/'delayMode' keys are simply ignored).
      mix.pushAllToEngine();
      if (mounted) setState(() {});
    } catch (_) {
      // Missing / corrupt / older schema → keep the auto defaults.
    } finally {
      _restoring = false;
    }
  }

  // ---- track reorder (drag a whole strip into a gap) -----------------------

  /// A strip was dropped directly ONTO [target]. [fromTrs]/[target.trackNums]
  /// are same-length (mono→mono or stereo→stereo, enforced by the strip's
  /// `onWillAccept`). Pops up the actions valid for the target slot — empty →
  /// Move/Copy here; occupied → Move/Copy & replace, Swap — then applies the
  /// choice across each track pair. (Gaps between strips reorder instead; see
  /// [_handleReorder].)
  Future<void> _handleStripDrop(
    List<int> fromTrs,
    Strip target,
    Offset globalPos,
  ) async {
    final toTrs = target.trackNums;
    if (fromTrs.isEmpty || fromTrs.length != toTrs.length) return;
    if (fromTrs.first == toTrs.first) return; // dropped on its own slot

    final occupied = target.recorded;
    final overlay = Overlay.of(context).context.findRenderObject() as RenderBox;
    final choice = await showMenu<String>(
      context: context,
      position: RelativeRect.fromRect(
        globalPos & const Size(44, 44),
        Offset.zero & overlay.size,
      ),
      items: occupied
          ? const [
              PopupMenuItem(
                value: 'moveReplace',
                child: Text('Move & replace'),
              ),
              PopupMenuItem(
                value: 'copyReplace',
                child: Text('Copy & replace'),
              ),
              PopupMenuDivider(),
              PopupMenuItem(value: 'swap', child: Text('Swap')),
            ]
          : const [
              PopupMenuItem(value: 'move', child: Text('Move here')),
              PopupMenuItem(value: 'copy', child: Text('Copy here')),
            ],
    );
    if (choice == null || !mounted) return;
    switch (choice) {
      case 'move':
      case 'moveReplace':
        await _applyStripMove(fromTrs, toTrs, duplicate: false);
      case 'copy':
      case 'copyReplace':
        await _applyStripMove(fromTrs, toTrs, duplicate: true);
      case 'swap':
        await _applyStripSwap(fromTrs, toTrs);
    }
  }

  String _trList(List<int> trs) =>
      trs.map((n) => n.toString().padLeft(2, '0')).join('/');

  /// Move or copy each [from]→[to] track pair, carrying each channel's mix
  /// settings/label to its new slot (a plain move also vacates the source), then
  /// reload once. A replaced recorded track is backed up by the core command.
  Future<void> _applyStripMove(
    List<int> fromTrs,
    List<int> toTrs, {
    required bool duplicate,
  }) async {
    try {
      final before = _mix?.stateByTrack() ?? const {};
      final carry = Map<int, Map<String, dynamic>>.from(before);
      for (var i = 0; i < fromTrs.length; i++) {
        final src = before[fromTrs[i]];
        if (src != null) {
          carry[toTrs[i]] = src;
          if (!duplicate) carry.remove(fromTrs[i]);
        }
      }
      for (var i = 0; i < fromTrs.length; i++) {
        await applyTrackMove(
          folder: _folder,
          fromTr: fromTrs[i],
          toTr: toTrs[i],
          duplicate: duplicate,
        );
      }
      if (!mounted) return;
      final verb = duplicate ? 'Copied' : 'Moved';
      await _reloadAfterEdit(
        '$verb ${_trList(fromTrs)} → ${_trList(toTrs)}',
        carry: carry,
      );
    } catch (e) {
      debugPrint('track move failed: $e');
      if (mounted) setState(() => _error = '$e');
    }
  }

  /// Swap each track pair (exchange file contents — non-destructive, undoable),
  /// exchanging the strips' carried settings/labels so they follow the audio.
  Future<void> _applyStripSwap(List<int> fromTrs, List<int> toTrs) async {
    try {
      final before = _mix?.stateByTrack() ?? const {};
      final carry = Map<int, Map<String, dynamic>>.from(before);
      for (var i = 0; i < fromTrs.length; i++) {
        final a = before[fromTrs[i]], b = before[toTrs[i]];
        if (a != null) {
          carry[toTrs[i]] = a;
        } else {
          carry.remove(toTrs[i]);
        }
        if (b != null) {
          carry[fromTrs[i]] = b;
        } else {
          carry.remove(fromTrs[i]);
        }
      }
      for (var i = 0; i < fromTrs.length; i++) {
        await applyTrackSwap(
          folder: _folder,
          fromTr: fromTrs[i],
          toTr: toTrs[i],
        );
      }
      if (!mounted) return;
      await _reloadAfterEdit(
        'Swapped ${_trList(fromTrs)} ↔ ${_trList(toTrs)}',
        carry: carry,
      );
    } catch (e) {
      debugPrint('track swap failed: $e');
      if (mounted) setState(() => _error = '$e');
    }
  }

  // ---- cascade reorder (drop a strip into a gap) ---------------------------

  /// Resolve a drag of [fromTrs] into the gap at [insertIndex] to a
  /// `(from, to)` pair of strip indices (destination after the usual
  /// remove-then-insert adjustment), or null if it's a no-op / unknown source.
  (int, int)? _resolveReorder(
    MixerState mix,
    List<int> fromTrs,
    int insertIndex,
  ) {
    final strips = mix.strips;
    if (fromTrs.isEmpty) return null;
    final from = strips.indexWhere(
      (s) => s.trackNums.isNotEmpty && s.trackNums.first == fromTrs.first,
    );
    if (from < 0) return null;
    final to = insertIndex > from ? insertIndex - 1 : insertIndex;
    if (to == from) return null; // gap on either side of the strip itself
    return (from, to);
  }

  /// Whether a gap drop can cascade-reorder: a known source, a real move, and a
  /// span of strips that all share the dragged strip's arity (so each physical
  /// slot in the span has a matching counterpart to shift into).
  bool _canReorder(MixerState mix, List<int> fromTrs, int insertIndex) {
    final r = _resolveReorder(mix, fromTrs, insertIndex);
    if (r == null) return false;
    final (from, to) = r;
    final strips = mix.strips;
    final arity = fromTrs.length;
    for (var k = math.min(from, to); k <= math.max(from, to); k++) {
      if (strips[k].trackNums.length != arity) return false;
    }
    return true;
  }

  /// LCD hint shown while hovering a valid reorder gap.
  String? _reorderTip(MixerState mix, List<int> fromTrs, int insertIndex) {
    final r = _resolveReorder(mix, fromTrs, insertIndex);
    if (r == null || !_canReorder(mix, fromTrs, insertIndex)) return null;
    return 'Reorder → position ${r.$2 + 1}';
  }

  /// Perform a cascade reorder: move the dragged strip to its new position and
  /// shift the strips in between by one slot, as a single undoable chain of
  /// content-swaps. Mix settings/labels follow their audio to the new slots.
  Future<void> _handleReorder(List<int> fromTrs, int insertIndex) async {
    final mix = _mix;
    if (mix == null) return;
    final r = _resolveReorder(mix, fromTrs, insertIndex);
    if (r == null || !_canReorder(mix, fromTrs, insertIndex)) return;
    final (from, to) = r;
    final strips = mix.strips;
    final arity = fromTrs.length;

    final before = mix.stateByTrack();
    final carry = Map<int, Map<String, dynamic>>.from(before);
    final fromList = <int>[];
    final toList = <int>[];

    for (var i = 0; i < arity; i++) {
      final moved = before[strips[from].trackNums[i]];
      if (to > from) {
        // Forward drag: each strip in (from, to] shifts back one slot.
        for (var k = from; k < to; k++) {
          fromList.add(strips[k].trackNums[i]);
          toList.add(strips[k + 1].trackNums[i]);
        }
        for (var k = from + 1; k <= to; k++) {
          final src = before[strips[k].trackNums[i]];
          final dst = strips[k - 1].trackNums[i];
          if (src != null) {
            carry[dst] = src;
          } else {
            carry.remove(dst);
          }
        }
      } else {
        // Backward drag: each strip in [to, from) shifts forward one slot.
        for (var k = from; k > to; k--) {
          fromList.add(strips[k].trackNums[i]);
          toList.add(strips[k - 1].trackNums[i]);
        }
        for (var k = from - 1; k >= to; k--) {
          final src = before[strips[k].trackNums[i]];
          final dst = strips[k + 1].trackNums[i];
          if (src != null) {
            carry[dst] = src;
          } else {
            carry.remove(dst);
          }
        }
      }
      final land = strips[to].trackNums[i];
      if (moved != null) {
        carry[land] = moved;
      } else {
        carry.remove(land);
      }
    }

    try {
      await applyTrackReorder(
        folder: _folder,
        fromTrs: fromList,
        toTrs: toList,
      );
      if (!mounted) return;
      await _reloadAfterEdit(
        'Reordered ${_trList(fromTrs)} → position ${to + 1}',
        carry: carry,
      );
    } catch (e) {
      debugPrint('reorder failed: $e');
      if (mounted) setState(() => _error = '$e');
    }
  }

  // ---- import (drop a WAV onto a track) ------------------------------------

  /// Audio file extensions we accept on a drop (symphonia decodes them; we
  /// always re-encode to a device-valid 24-bit Model WAV).
  static const _audioExts = {
    '.wav', '.aif', '.aiff', '.aifc', '.mp3', '.flac', '.m4a', '.mp4', '.ogg',
  };

  bool _isAudioPath(String path) {
    final i = path.lastIndexOf('.');
    if (i < 0) return false;
    return _audioExts.contains(path.substring(i).toLowerCase());
  }

  /// Print a dropped audio file into `strip`'s channel(s): mono strip → one
  /// slot (folded to mono); stereo strip → L/R split across its two slots.
  /// Overwrites via a reversible template splice, so a replace is undoable.
  Future<void> _handleReferenceImport(Strip strip, String path) async {
    if (_importing || !_engineReady || !_canImport) return;
    // Read-only device (OP-1 Field): we can't write the tape, so prepare a
    // device-ready file and hand it to the user for Field Kit.
    if (_importPrepareOnly) {
      await _handlePrepareForFieldKit(strip, path);
      return;
    }
    String two(int n) => n.toString().padLeft(2, '0');
    final fileName = path.split('/').last;

    // Pick the target channel(s). A mono strip is its single slot. A stereo
    // strip (Tascam 7/8, 9/10) is two mono files, so offer Left-only /
    // Right-only / the pair — this is what lets a mono guitar L and a mono
    // guitar R be dropped onto one stereo strip, one file at a time.
    final List<int> trs;
    if (strip.stereo) {
      final chosen = await _chooseStereoImportTargets(strip, fileName);
      if (chosen == null) return; // cancelled
      trs = chosen;
    } else {
      trs = strip.trackNums;
      final occupied = _mix?.recorded.contains(trs.first) ?? strip.recorded;
      if (occupied && !await _confirmReplace('TR${two(trs.first)}', fileName)) {
        return;
      }
    }
    final label = trs.map((t) => 'TR${two(t)}').join('+');

    setState(() {
      _importing = true;
      // Key the busy overlay to the whole strip (its first slot), even when we
      // only print one channel of a pair.
      _importingTr = strip.trackNums.first;
    });
    _report('Importing $fileName → $label…');
    try {
      await applyReferenceImport(folder: _folder, trs: trs, srcPath: path);
      if (!mounted) return;
      // Preserve every strip's current mixer state across the reload.
      await _reloadAfterEdit(
        'Imported $fileName → $label',
        carry: _mix?.stateByTrack(),
      );
    } catch (e) {
      debugPrint('import failed: $e');
      if (mounted) {
        setState(() => _error = '$e');
        _report('Import failed');
      }
    } finally {
      if (mounted) {
        setState(() {
          _importing = false;
          _importingTr = null;
        });
      }
    }
  }

  /// Confirm overwriting a single occupied slot. Returns true to proceed.
  Future<bool> _confirmReplace(String label, String fileName) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text('Replace $label?'),
        content: Text(
          '$label already holds audio. Importing "$fileName" will replace it.\n\n'
          'The current audio is backed up and this can be undone (⌘Z).',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(ctx, true),
            child: const Text('Replace'),
          ),
        ],
      ),
    );
    return ok == true;
  }

  /// A file was dropped on a stereo strip (two mono slots: L = `trackNums[0]`,
  /// R = `trackNums[1]`). Ask which channel(s) to print it onto — just Left,
  /// just Right, or split across the pair — so a mono L and a mono R can each
  /// go to one side of the same strip. Shows which slots already hold audio
  /// (import replaces them, undoably). Returns the chosen track list, or null
  /// if cancelled.
  Future<List<int>?> _chooseStereoImportTargets(
    Strip strip,
    String fileName,
  ) async {
    String two(int n) => n.toString().padLeft(2, '0');
    final left = strip.trackNums[0];
    final right = strip.trackNums[1];
    bool occupied(int tr) => _mix?.recorded.contains(tr) ?? false;
    String slotLine(int tr, String side) =>
        'TR${two(tr)} ($side) — ${occupied(tr) ? "holds audio, will be replaced" : "empty"}';

    return showDialog<List<int>>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text('Import "$fileName"'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              'Strip ${strip.label} is a stereo pair — two mono tracks. '
              'Where should this file go?',
            ),
            const SizedBox(height: 10),
            Text(slotLine(left, 'left')),
            Text(slotLine(right, 'right')),
            const SizedBox(height: 10),
            Text(
              'A mono file folds to the chosen channel; imports are backed up '
              'and undoable (⌘Z).',
              style: Theme.of(ctx).textTheme.bodySmall,
            ),
          ],
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx),
            child: const Text('Cancel'),
          ),
          TextButton(
            onPressed: () => Navigator.pop(ctx, [left]),
            child: Text('Left (TR${two(left)})'),
          ),
          TextButton(
            onPressed: () => Navigator.pop(ctx, [right]),
            child: Text('Right (TR${two(right)})'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(ctx, [left, right]),
            child: const Text('Stereo pair'),
          ),
        ],
      ),
    );
  }

  /// Read-only device (OP-1 Field over Field Kit): we can't write the tape, so
  /// decode + resample + convert the dropped file to a device-ready 24-bit stereo
  /// WAV on the Desktop, reveal it in Finder, and tell the user to drag it onto
  /// the tape in Field Kit (which owns the actual device write). Never touches
  /// the device.
  Future<void> _handlePrepareForFieldKit(Strip strip, String path) async {
    final tr = strip.trackNums.first;
    final fileName = path.split('/').last;

    setState(() {
      _importing = true;
      _importingTr = tr;
    });
    _report('Preparing $fileName for Field Kit…');
    try {
      final home = Platform.environment['HOME'] ?? '';
      if (home.isEmpty) throw 'could not locate your home folder';
      // Name it after the target track (the device's own naming: track_N.wav),
      // so it's obvious which channel it belongs to; avoid clobbering a prior one.
      var dest = '$home/Desktop/track_$tr.wav';
      var n = 2;
      while (await File(dest).exists()) {
        dest = '$home/Desktop/track_${tr}_$n.wav';
        n++;
      }
      final written = await prepareImportFile(
        folder: _folder,
        trs: strip.trackNums,
        srcPath: path,
        dest: dest,
      );
      if (!mounted) return;
      final outName = written.split('/').last;
      _report('Prepared → $outName');
      // Best-effort reveal in Finder (ignore if it fails).
      try {
        await Process.run('open', ['-R', written]);
      } catch (_) {}
      if (!mounted) return;
      await showDialog<void>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: const Text('Import via Field Kit'),
          content: Text(
            'The OP-1 Field mounts its tapes read-only over Field Kit, so this '
            'app can\'t write to track $tr directly.\n\n'
            'I\'ve prepared a device-ready file (24-bit stereo, 44.1 kHz) on your '
            'Desktop and revealed it in Finder:\n\n$outName\n\n'
            'Drag it onto the tape in Field Kit to add it to track $tr.',
          ),
          actions: [
            FilledButton(
              onPressed: () => Navigator.pop(ctx),
              child: const Text('OK'),
            ),
          ],
        ),
      );
    } catch (e) {
      debugPrint('prepare failed: $e');
      if (mounted) {
        setState(() => _error = '$e');
        _report('Prepare failed');
      }
    } finally {
      if (mounted) {
        setState(() {
          _importing = false;
          _importingTr = null;
        });
      }
    }
  }

  // ---- export --------------------------------------------------------------

  /// Render the current console mix (exactly as heard — EQ, comp, FX, pan,
  /// fader, loudness, limiter) to a 24-bit WAV on the Desktop, then reveal it in
  /// Finder. Offline and non-destructive; never writes to the SD card.
  Future<void> _handleExport() async {
    if (_exporting || !_engineReady) return;
    setState(() => _exporting = true);
    _report('Exporting WAV…');
    try {
      final home = Platform.environment['HOME'] ?? '';
      if (home.isEmpty) throw 'could not locate your home folder';
      final safe = _name.replaceAll(RegExp(r'[^A-Za-z0-9 _.\-]'), '_').trim();
      final base = safe.isEmpty ? 'Export' : safe;
      // Avoid clobbering a previous export of the same song: Name, Name 2, …
      var dest = '$home/Desktop/$base.wav';
      var n = 2;
      while (await File(dest).exists()) {
        dest = '$home/Desktop/$base $n.wav';
        n++;
      }
      final written = await exportWav(dest: dest);
      if (!mounted) return;
      final fileName = written.split('/').last;
      _report('Exported → $fileName');
      await widget.onApplied('Exported WAV to Desktop → $fileName');
      // Best-effort reveal in Finder (ignore if it fails).
      try {
        await Process.run('open', ['-R', written]);
      } catch (_) {}
    } catch (e) {
      debugPrint('export failed: $e');
      if (mounted) {
        setState(() => _error = '$e');
        _report('Export failed');
      }
    } finally {
      if (mounted) setState(() => _exporting = false);
    }
  }

  /// Clear a channel: move its audio to backup, drop an empty placeholder, and
  /// reset the strip. Reversible with ⌘Z. Confirms first (it empties audio).
  Future<void> _handleClear(int tr) async {
    String two(int n) => n.toString().padLeft(2, '0');
    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text('Clear channel $tr?'),
        content: const Text(
          "The recorded audio moves to the song's backup folder and the channel "
          "is emptied; the strip's settings reset. Undo with ⌘Z.",
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx, false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(ctx, true),
            child: const Text('Clear'),
          ),
        ],
      ),
    );
    if (ok != true || !mounted) return;
    try {
      // The cleared channel resets — drop its carried settings.
      final before = _mix?.stateByTrack() ?? const {};
      final carry = Map<int, Map<String, dynamic>>.from(before)..remove(tr);
      await applyClearTrack(folder: _folder, tr: tr);
      if (!mounted) return;
      await _reloadAfterEdit('Cleared TR${two(tr)}', carry: carry);
    } catch (e) {
      debugPrint('clear failed: $e');
      if (mounted) setState(() => _error = '$e');
    }
  }

  /// Flip a channel's polarity in place (for mid/side). Non-destructive and
  /// reversible; the strip's settings stay put.
  Future<void> _handlePhaseInvert(int tr) async {
    String two(int n) => n.toString().padLeft(2, '0');
    try {
      final carry = Map<int, Map<String, dynamic>>.from(
        _mix?.stateByTrack() ?? const {},
      );
      await applyPhaseInvert(folder: _folder, tr: tr);
      if (!mounted) return;
      await _reloadAfterEdit('Phase-inverted TR${two(tr)}', carry: carry);
    } catch (e) {
      debugPrint('phase invert failed: $e');
      if (mounted) setState(() => _error = '$e');
    }
  }

  /// Re-scan from disk and rebuild the mixer + engine after a track edit.
  /// Playback stops. A changed track layout changes the per-song settings
  /// fingerprint, so the saved mix no longer matches by key; [carry] (settings
  /// keyed by track number) is re-applied on top so labels + settings follow
  /// their audio, then saved under the new fingerprint.
  Future<void> _reloadAfterEdit(
    String message, {
    Map<int, Map<String, dynamic>>? carry,
  }) async {
    _poll?.cancel();
    _saveTimer?.cancel();
    _mix?.removeListener(_scheduleSave);
    engineUnload();
    if (!mounted) return;
    // Keep the current console on screen (frozen under a light scrim) rather
    // than blanking to a spinner — the rebuild is fast and the flash-to-empty
    // reads as "it broke". _mix stays non-null; a scrim covers the brief swap.
    setState(() {
      _engineReady = false;
      _playing = false;
      _fingerprint = null;
      _reloading = true;
    });
    try {
      await _load();
      // _load() set the new fingerprint (and likely found no saved mix for it).
      // Lay the carried-over per-track state on top, push it to the engine, and
      // persist it under the new fingerprint so it survives the next reload.
      final mix = _mix;
      if (carry != null &&
          carry.isNotEmpty &&
          mix != null &&
          _fingerprint != null) {
        _restoring = true;
        mix.applyStateByTrack(carry);
        mix.pushAllToEngine();
        _restoring = false;
        await _saveNow();
      }
    } finally {
      if (mounted) setState(() => _reloading = false);
    }
    if (mounted) await widget.onApplied(message);
  }

  /// Debounced save of the current mix (fires 500 ms after the last change).
  void _scheduleSave() {
    if (_restoring || _fingerprint == null) return;
    // A change the user (or the engine) actually made — mark the mix dirty so
    // it's worth persisting. Without this, merely opening a song and leaving
    // would write a default settings file on dispose (and could stamp defaults
    // over a song that already had a saved mix).
    _dirty = true;
    _saveTimer?.cancel();
    _saveTimer = Timer(const Duration(milliseconds: 500), _saveNow);
  }

  Future<void> _saveNow() async {
    final mix = _mix;
    final fp = _fingerprint;
    if (mix == null || fp == null) return;
    final json = jsonEncode({
      'v': _settingsVersion,
      'strips': mix.stripsJson(),
      'master': _main,
      'loudness': _loudness,
      'notes': _notes,
    });
    try {
      await writeSongSettings(fingerprint: fp, json: json);
      _dirty = false;
    } catch (_) {
      // Best-effort; a failed save shouldn't disrupt playback.
    }
  }

  Future<void> _tick() async {
    if (_polling || !mounted) return;
    _polling = true;
    try {
      final s = await enginePoll(); // [positionMs, playing, levelL, levelR]
      if (!mounted || s.length < 3) return;
      if (!_scrubbing) _posMs.value = s[0];
      final playing = s[1] > 0.5;
      if (playing != _playing) setState(() => _playing = playing);
      final levelL = s[2].clamp(0.0, 1.0);
      final levelR = (s.length > 3 ? s[3] : s[2]).clamp(0.0, 1.0);
      _peakHoldL = levelL > _peakHoldL ? levelL : _peakHoldL * 0.94;
      _peakHoldR = levelR > _peakHoldR ? levelR : _peakHoldR * 0.94;
      _meterL.value = (levelL, _peakHoldL);
      _meterR.value = (levelR, _peakHoldR);
    } catch (_) {
    } finally {
      _polling = false;
    }
  }

  @override
  void dispose() {
    _poll?.cancel();
    _hoverTimer?.cancel();
    _auditionArmTimer?.cancel();
    _bypassArmTimer?.cancel();
    _readoutClear?.cancel();
    // Flush a pending mix save before tearing down — but only if the user
    // actually changed something. Saving an unchanged (freshly-restored or
    // untouched) mix here is what let a default state overwrite a song's real
    // saved settings when switching away.
    _saveTimer?.cancel();
    if (_dirty && _fingerprint != null) _saveNow();
    // Flush a pending notepad edit to the card too (fire-and-forget, like the
    // mix save above), then tear down the mirror timer/notifier.
    _noteCardTimer?.cancel();
    if (_noteSaving.value) _mirrorNoteToCard();
    _noteSaving.dispose();
    _mix?.removeListener(_scheduleSave);
    engineUnload();
    _refExitTimer?.cancel();
    _refPlayer.dispose();
    _posMs.dispose();
    _meterL.dispose();
    _meterR.dispose();
    _readout.dispose();
    super.dispose();
  }

  // ---- transport -----------------------------------------------------------

  /// True when a text field currently owns the keyboard — so transport keys
  /// (Space / Enter) type into it instead of driving the deck.
  bool _editableFocused() {
    final ctx = FocusManager.instance.primaryFocus?.context;
    if (ctx == null) return false;
    return ctx.widget is EditableText ||
        ctx.findAncestorWidgetOfExactType<EditableText>() != null;
  }

  /// Console transport keys: Space = play/stop, Enter = back to start — but only
  /// when no text field is focused. With the notepad (or a channel label) in
  /// focus we return `ignored` so Space types a space and Enter inserts a
  /// newline, instead of the key being swallowed by the deck shortcut.
  KeyEventResult _handleConsoleKey(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    if (_editableFocused()) return KeyEventResult.ignored;
    final k = event.logicalKey;
    if (k == LogicalKeyboardKey.space) {
      _togglePlay();
      return KeyEventResult.handled;
    }
    if (k == LogicalKeyboardKey.enter || k == LogicalKeyboardKey.numpadEnter) {
      _seekToStart();
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  void _togglePlay() {
    if (!_engineReady) return;
    if (_playing) {
      enginePause();
      setState(() => _playing = false);
    } else {
      enginePlay();
      setState(() => _playing = true);
    }
  }

  void _seekMs(double ms) {
    final clamped = ms.clamp(0.0, _durMs);
    engineSeekMs(ms: clamped);
    _posMs.value = clamped;
  }

  // ---- hover a SOLO button: momentarily solo that strip in the engine, so you
  // preview it at the live playhead; releasing restores the real solo/mute.
  // A short arm delay means a quick mouse sweep across the button doesn't fire —
  // only a deliberate pause solos. Sweeping between solos while already
  // auditioning switches instantly (no re-arm).
  bool _hovering = false; // an audition is currently active (engine soloed)
  bool _hoverWasPlaying = false;
  Timer? _hoverTimer; // restore delay on exit (bridges sweeps between buttons)
  Timer? _auditionArmTimer; // deliberate-hover delay before an audition starts
  int? _auditionIndex; // strip being auditioned (dims the others), or null
  static const _auditionArmDelay = Duration(milliseconds: 220);

  void _auditionEnter(Strip s) {
    final mix = _mix;
    if (!_engineReady || mix == null) return;
    _hoverTimer
        ?.cancel(); // cancel a pending restore when sweeping between solos
    _auditionArmTimer?.cancel();
    if (_hovering) {
      // Already auditioning: switch to the new strip instantly, no re-arm.
      _activateAudition(s);
    } else {
      // Require a brief, deliberate hover before soloing so a quick pass-over
      // the button doesn't glitch the audio.
      _auditionArmTimer = Timer(_auditionArmDelay, () => _activateAudition(s));
    }
  }

  void _activateAudition(Strip s) {
    final mix = _mix;
    if (!_engineReady || mix == null) return;
    final i = mix.indexOf(s);
    if (!_hovering) {
      _hovering = true;
      _hoverWasPlaying = _playing;
      if (!_playing) {
        enginePlay();
        setState(() => _playing = true);
      }
    }
    setState(() {
      _auditionLabel = 'SOLO ${s.label}';
      _auditionIndex = i;
    });
    for (var j = 0; j < mix.strips.length; j++) {
      engineSetSolo(strip: j, solo: j == i);
    }
    engineSetMute(strip: i, mute: false);
  }

  void _auditionExit() {
    // If the audition was only armed (not yet soloing), a quick pass-over just
    // cancels it — nothing ever changed, so there's nothing to restore.
    _auditionArmTimer?.cancel();
    _auditionArmTimer = null;
    if (!_hovering) return;
    _hoverTimer?.cancel();
    _hoverTimer = Timer(const Duration(milliseconds: 150), () {
      final mix = _mix;
      if (!_hovering || mix == null) return;
      _hovering = false;
      if (mounted) {
        setState(() {
          _auditionLabel = null;
          _auditionIndex = null;
        });
      }
      // Restore the engine's solo/mute to the UI's real state.
      for (var j = 0; j < mix.strips.length; j++) {
        engineSetSolo(strip: j, solo: mix.strips[j].solo);
        engineSetMute(strip: j, mute: mix.strips[j].mute);
      }
      if (!_hoverWasPlaying) {
        enginePause();
        if (mounted) setState(() => _playing = false);
      }
    });
  }

  // ---- bypass hover-audition ------------------------------------------------
  // Hovering a strip's BYPASS button momentarily drops its EQ/COMP/FX so you can
  // hear what the processing is doing; leaving restores the strip to its *latched*
  // bypass state. A short arm delay avoids glitching on a stray mouse-pass, and
  // unlike SOLO this doesn't start playback or dim the other strips.
  Timer? _bypassArmTimer;
  int? _bypassHoverIndex;

  void _bypassHoverEnter(Strip s) {
    final mix = _mix;
    if (!_engineReady || mix == null) return;
    _bypassArmTimer?.cancel();
    if (_bypassHoverIndex != null) {
      _activateBypassHover(s); // already auditioning: switch instantly
    } else {
      _bypassArmTimer = Timer(_auditionArmDelay, () => _activateBypassHover(s));
    }
  }

  void _activateBypassHover(Strip s) {
    final mix = _mix;
    if (!_engineReady || mix == null) return;
    final i = mix.indexOf(s);
    final prev = _bypassHoverIndex;
    if (prev != null && prev != i && prev < mix.strips.length) {
      engineSetBypass(strip: prev, bypass: mix.strips[prev].bypass);
    }
    engineSetBypass(strip: i, bypass: true);
    setState(() {
      _auditionLabel = 'BYPASS ${s.label}';
      _bypassHoverIndex = i;
    });
  }

  void _bypassHoverExit() {
    _bypassArmTimer?.cancel();
    _bypassArmTimer = null;
    final mix = _mix;
    final i = _bypassHoverIndex;
    if (i == null || mix == null) return;
    if (i < mix.strips.length) {
      // Restore to the latched bypass state (not always off).
      engineSetBypass(strip: i, bypass: mix.strips[i].bypass);
    }
    if (mounted) {
      setState(() {
        _auditionLabel = null;
        _bypassHoverIndex = null;
      });
    }
  }

  // ---- build ---------------------------------------------------------------

  @override
  Widget build(BuildContext context) {
    return ConsoleSkin(
      isOp1: _themeId == 'op1f',
      child: Builder(
        builder: (context) {
          final skin = ConsoleSkin.of(context);
          return ColoredBox(
      color: skin.panel,
      child: _loading
          ? const Center(child: CircularProgressIndicator())
          // Transport keys while the console is active: Space = play/stop,
          // Enter = back to start — but _handleConsoleKey bows out (returns
          // `ignored`) whenever a text field owns focus, so typing a space in a
          // label, or a newline in the notepad, works as expected.
          : Focus(
                autofocus: true,
                onKeyEvent: _handleConsoleKey,
                child: Column(
                  children: [
                    if (widget.onClose != null)
                      Align(
                        alignment: Alignment.centerLeft,
                        child: IconButton(
                          tooltip: 'Back to songs',
                          icon: Icon(
                            Icons.arrow_back,
                            color: skin.ink,
                          ),
                          onPressed: widget.onClose,
                        ),
                      ),
                    if (_error != null)
                      Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 16,
                          vertical: 4,
                        ),
                        child: Text(
                          _error!,
                          style: const TextStyle(color: Console.red),
                        ),
                      ),
                    // Only build the console once the strips exist; a failed load
                    // leaves `_mix` null, and the error above explains why.
                    Expanded(
                      child: _mix == null
                          ? const SizedBox.shrink()
                          : Stack(
                              children: [
                                _buildConsole(skin),
                                // While re-scanning after a track edit, hold the
                                // console in place under a light scrim instead of
                                // tearing it down — avoids the "flash to empty".
                                if (_reloading)
                                  Positioned.fill(
                                    child: AbsorbPointer(
                                      child: ColoredBox(
                                        color: skin.panel.withValues(
                                          alpha: 0.55,
                                        ),
                                        child: Center(
                                          child: Column(
                                            mainAxisSize: MainAxisSize.min,
                                            children: [
                                              const SizedBox(
                                                width: 22,
                                                height: 22,
                                                child:
                                                    CircularProgressIndicator(
                                                      strokeWidth: 2,
                                                    ),
                                              ),
                                              const SizedBox(height: 10),
                                              Text(
                                                'Updating…',
                                                style: TextStyle(
                                                  color: skin.ink.withValues(
                                                    alpha: 0.7,
                                                  ),
                                                  fontSize: 12,
                                                  letterSpacing: 1,
                                                ),
                                              ),
                                            ],
                                          ),
                                        ),
                                      ),
                                    ),
                                  ),
                              ],
                            ),
                    ),
                  ],
                ),
              ),
          );
        },
      ),
    );
  }

  /// Rewind playback to the very start (Enter / the transport ⏮ button).
  void _seekToStart() {
    if (_engineReady) _seekMs(0);
  }

  Widget _buildConsole(ConsoleSkin skin) {
    final mix = _mix!;
    return Container(
      color: skin.panel,
      child: Row(
        // Anchor the strips to the top edge; when the window is taller than the
        // strips the master fader fills down from the top beside them, rather
        // than the strips floating centred in the middle.
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          // Channel strips scroll; the master/transport console stays pinned.
          Expanded(
            child: SingleChildScrollView(
              scrollDirection: Axis.vertical,
              child: SingleChildScrollView(
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 14,
                ),
                child: AnimatedBuilder(
                  animation: mix,
                  // IntrinsicHeight + stretch so the thin insertion gaps between
                  // strips span the full strip height (a tall drop zone), while
                  // the strips themselves keep their natural, equal height.
                  builder: (context, _) => Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      IntrinsicHeight(
                        child: Row(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: _buildStripRow(mix),
                        ),
                      ),
                      // Song scratch notes — a scrap of note paper tossed below
                      // the rack, same cream + handwriting as the track tapes —
                      // with the mix-reference cheat sheets stacked beside it.
                      if (_engineReady)
                        Padding(
                          padding: const EdgeInsets.only(left: 20, top: 30),
                          child: Row(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              _NotePad(
                                text: _notes,
                                enabled: _engineReady,
                                onChanged: _setNotes,
                                saving: _noteSaving,
                              ),
                              const SizedBox(width: 28),
                              const Padding(
                                padding: EdgeInsets.only(top: 6),
                                child: _CheatDeck(),
                              ),
                            ],
                          ),
                        ),
                    ],
                  ),
                ),
              ),
            ),
          ),
          VerticalDivider(width: 1, color: skin.stripEdge),
          _buildMasterConsole(skin),
        ],
      ),
    );
  }

  /// Lay out the channel strips with a thin insertion gap between (and around)
  /// each one. Dragging a whole strip (long-press) and dropping into a gap picks
  /// a target slot — the strip to the gap's right — and pops up the valid
  /// actions. Each strip also carries a right-click menu for its per-channel
  /// actions (reset / phase / clear).
  List<Widget> _buildStripRow(MixerState mix) {
    final strips = mix.strips;
    final out = <Widget>[];
    for (var idx = 0; idx < strips.length; idx++) {
      final s = strips[idx];
      // The gap to the LEFT of strip `idx` is insertion index `idx`: a drop here
      // reorders (cascade/shift) with no prompt.
      final ins = idx;
      out.add(
        _StripInsertGap(
          accepts: (f) => _canReorder(mix, f, ins),
          onDrop: (f) => _handleReorder(f, ins),
          tip: (f) => _reorderTip(mix, f, ins),
          onReadout: _report,
        ),
      );
      // The strip body is itself a drop target: dropping one strip ONTO another
      // offers the contextual actions (move/copy/replace/swap). Wrapped in a
      // file drop target so an audio file from Finder prints onto this channel.
      out.add(
        _WavDropTarget(
          enabled: _engineReady && !_importing && _canImport,
          busy: _importingTr == s.trackNums.first,
          strip: s,
          accepts: _isAudioPath,
          onFile: (path) => _handleReferenceImport(s, path),
          onReadout: _report,
          child: _DraggableStrip(
            strip: s,
            mix: mix,
            onDrop: _handleStripDrop,
            onClear: _handleClear,
            onPhaseInvert: _handlePhaseInvert,
            onReadout: _report,
            child: _StripView(
              mix: mix,
              strip: s,
              autoColorLabels: widget.autoColorLabels,
              auditionIndex: _auditionIndex,
              onNotchAuditionStart: () => _activateAudition(s),
              onNotchAuditionEnd: _auditionExit,
              onSoloHoverEnter: () => _auditionEnter(s),
              onSoloHoverExit: _auditionExit,
              onReadout: _report,
              onBypassHoverEnter: () => _bypassHoverEnter(s),
              onBypassHoverExit: _bypassHoverExit,
              expanded: _expanded.contains(s.trackNums.first),
              onToggleExpand: () => _toggleExpanded(s),
            ),
          ),
        ),
      );
    }
    // Trailing gap past the last strip: insertion index == strip count.
    if (strips.isNotEmpty) {
      final ins = strips.length;
      out.add(
        _StripInsertGap(
          accepts: (f) => _canReorder(mix, f, ins),
          onDrop: (f) => _handleReorder(f, ins),
          tip: (f) => _reorderTip(mix, f, ins),
          trailing: true,
          onReadout: _report,
        ),
      );
    }
    return out;
  }

  /// The pinned master console, mirroring the real unit top-to-bottom: LCD
  /// screen (song name + time) → transport → MAIN fader beside the level meter.
  Widget _buildMasterConsole(ConsoleSkin skin) {
    // The OP-1 Field skin cools the master plate from brushed gold to brushed
    // steel (same specular→base→shadow treatment, neutral hue). The skin is
    // passed in: this State's own `context` sits above the ConsoleSkin provider
    // that build() installs, so looking it up here would always fall back.
    final steel = skin.isOp1;
    final plateHi = steel ? Console.steelHi : Console.goldHi;
    final plateBase = steel ? Console.steelPlate : Console.goldPlate;
    final plateShadow = steel ? Console.steelShadow : Console.goldShadow;
    final plateTopEdge = steel ? Console.steelTopEdge : Console.goldTopEdge;
    final plateLitLip = steel ? Console.steelLitLip : Console.goldLitLip;
    final plateInk = steel ? Console.steelInk : Console.goldInk;
    // The recessed wells (the LCD/transport window and the LIMITER/LOUDNESS
    // panel) are near-black on the Tascam plate. On the light OP-1F plate that
    // reads as two dark holes, so match them to the control surface instead —
    // the same colour the strips and key plates use — with a light cut edge and
    // a much softer inner shadow. The transport icons flip to dark ink to stay
    // legible on the now-light well (see _buildTransport).
    final wellFill = steel ? skin.strip : null;
    final wellEdge = steel ? skin.stripEdge : const Color(0xFF05070A);
    final wellInnerShadow =
        steel ? const Color(0x14000000) : const Color(0x80000000);
    final matteFill = steel ? skin.strip : Console.matteDark;
    final matteEdge = steel ? skin.stripEdge : const Color(0xFF07090C);
    final matteInnerShadow =
        steel ? const Color(0x14000000) : const Color(0x55000000);
    return Container(
      width: 236,
      // Brushed plate, like the real unit's MAIN-fader section: a bright
      // specular edge at the top easing into a base and a lower shadow,
      // with a thin highlight line along the very top for the metal sheen.
      decoration: BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [plateHi, plateBase, plateBase, plateShadow],
          stops: const [0.0, 0.14, 0.82, 1.0],
        ),
        border: Border(
          top: BorderSide(color: plateTopEdge, width: 1),
          left: BorderSide(color: plateShadow, width: 1),
        ),
      ),
      // Fine horizontal hairlines brushed across the whole plate (over the gold
      // gradient, behind the console content) for a brushed-metal sheen that
      // reads on the exposed gold margins.
      child: CustomPaint(
        painter: _BrushedMetalPainter(),
        child: Padding(
          // Gold margin around the inset boxes: uniform 10px — the bottom grey
          // box's bottom gap (10) was the reference, so the sides and the top
          // black box's top gap now match it (down from 14).
          padding: const EdgeInsets.all(10),
          child: Column(
            children: [
              // Gloss-black top section: the LCD screen and the transport (scrub bar
              // + play controls) share one glossy black panel, set *into* the gold
              // plate — a dark cut-line edge, an inner shadow down from the top rim
              // and a faint lit lip at the bottom make it read as recessed, not
              // floating (no outward drop shadow). The top sheen keeps the gloss.
              Container(
                width: double.infinity,
                padding: const EdgeInsets.fromLTRB(8, 8, 8, 10),
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(9),
                  color: wellFill,
                  gradient: steel
                      ? null
                      : const LinearGradient(
                          begin: Alignment.topCenter,
                          end: Alignment.bottomCenter,
                          colors: [
                            Color(0xFF26292D),
                            Console.glossBlack,
                            Console.glossBlack,
                          ],
                          stops: [0.0, 0.16, 1.0],
                        ),
                  // Cut-line edge all around (the groove where the well meets the
                  // plate). Uniform so it can keep the rounded corners.
                  border: Border.all(color: wellEdge),
                ),
                // Inner shadow cast down from the top rim + a faint lit lip along
                // the bottom inner edge — the cue that sells "sunk into the plate".
                foregroundDecoration: BoxDecoration(
                  borderRadius: const BorderRadius.all(Radius.circular(9)),
                  gradient: LinearGradient(
                    begin: Alignment.topCenter,
                    end: Alignment.bottomCenter,
                    colors: [
                      wellInnerShadow,
                      const Color(0x00000000),
                      const Color(0x00000000),
                      plateLitLip,
                    ],
                    stops: const [0.0, 0.07, 0.94, 1.0],
                  ),
                ),
                child: Column(
                  children: [
                    _LcdScreen(
                      name: _name,
                      positionMs: _posMs,
                      durationMs: _durMs,
                      nowPlaying: _auditionLabel,
                      readout: _readout,
                      note: _engineReady ? null : 'LOADING…',
                    ),
                    const SizedBox(height: 8),
                    _buildTransport(skin),
                  ],
                ),
              ),
              const SizedBox(height: 12),
              // MAIN fader (drives the engine's master output). The level meter has
              // moved to the matte panel below (it read poorly on the gold).
              Expanded(
                child: Column(
                  children: [
                    Expanded(
                      child: FaderSlider(
                        value: _main,
                        capColor: Console.red,
                        onChanged: (v) {
                          setState(() => _main = v);
                          engineSetMaster(value: v);
                          _scheduleSave();
                        },
                      ),
                    ),
                    const SizedBox(height: 6),
                    ScreenLabel('MAIN', color: plateInk, size: 10),
                  ],
                ),
              ),
              const SizedBox(height: 12),
              // LIMITER + LOUDNESS grouped into a matte (non-glossy) dark panel,
              // inset into the gold: a flat dark fill, a dark cut-line border and a
              // soft top inner shadow — matte, not the glossy top window. On dark,
              // the labels switch back to light screenprint.
              Container(
                width: double.infinity,
                padding: const EdgeInsets.fromLTRB(10, 10, 10, 12),
                decoration: BoxDecoration(
                  color: matteFill,
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(color: matteEdge),
                ),
                foregroundDecoration: BoxDecoration(
                  borderRadius: const BorderRadius.all(Radius.circular(8)),
                  gradient: LinearGradient(
                    begin: Alignment.topCenter,
                    end: Alignment.bottomCenter,
                    colors: [matteInnerShadow, const Color(0x00000000)],
                    stops: const [0.0, 0.1],
                  ),
                ),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    IntrinsicHeight(
                      child: Row(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          // Left: LIMITER + LOUDNESS, left-aligned, centred vertically
                          // against the meter bars.
                          Expanded(
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              mainAxisAlignment: MainAxisAlignment.center,
                              children: [
                                // Master brickwall limiter on/off — a safety net that
                                // catches peaks before the output clips.
                                Row(
                                  children: [
                                    const ScreenLabel('LIMITER'),
                                    const SizedBox(width: 10),
                                    ConsoleButton(
                                      label: _limiterOn ? 'ON' : 'OFF',
                                      active: _limiterOn,
                                      color: Console.soloLed,
                                      enabled: _engineReady,
                                      onTap: _toggleLimiter,
                                      width: 38,
                                      height: 20,
                                      fontSize: 10,
                                    ),
                                  ],
                                ),
                                const SizedBox(height: 12),
                                // Console-wide SUPER: expands every recorded strip
                                // into its advanced form at once; per-strip chevrons
                                // still toggle individuals afterwards.
                                Row(
                                  children: [
                                    const ScreenLabel('SUPER'),
                                    const SizedBox(width: 10),
                                    ConsoleButton(
                                      label: _allSuper ? 'ALL' : 'OFF',
                                      active: _allSuper,
                                      color: Console.soloLed,
                                      enabled: _engineReady,
                                      onTap: _toggleAllSuper,
                                      width: 38,
                                      height: 20,
                                      fontSize: 10,
                                    ),
                                  ],
                                ),
                                const SizedBox(height: 12),
                                // Monitor loudness: clean/dynamic (left) → commercial-
                                // loud (right), driving the mix into the limiter above.
                                const ScreenLabel('LOUDNESS'),
                                const SizedBox(height: 6),
                                MouseRegion(
                                  onEnter: _engineReady
                                      ? (_) => _report(
                                          'LOUDNESS  clean → loud  ·  ${(_loudness * 100).round()}%',
                                        )
                                      : null,
                                  onExit: _engineReady
                                      ? (_) => _report(null)
                                      : null,
                                  child: RotaryKnob(
                                    value: _loudness,
                                    bipolar: false,
                                    color: Console.comp,
                                    size: 30,
                                    enabled: _engineReady,
                                    onChanged: _setLoudness,
                                  ),
                                ),
                              ],
                            ),
                          ),
                          const SizedBox(width: 12),
                          // Right: two narrow stereo master meters (L / R) with tiny
                          // labels beneath. These fill the panel height (IntrinsicHeight).
                          Column(
                            children: [
                              Expanded(
                                child: Row(
                                  mainAxisSize: MainAxisSize.min,
                                  crossAxisAlignment:
                                      CrossAxisAlignment.stretch,
                                  children: [
                                    _LedMeter(
                                      meter: _meterL,
                                      width: 9,
                                      segments: 20,
                                    ),
                                    const SizedBox(width: 4),
                                    _LedMeter(
                                      meter: _meterR,
                                      width: 9,
                                      segments: 20,
                                    ),
                                  ],
                                ),
                              ),
                              const SizedBox(height: 3),
                              const SizedBox(
                                width: 22,
                                child: Row(
                                  mainAxisAlignment:
                                      MainAxisAlignment.spaceBetween,
                                  children: [
                                    ScreenLabel('L', size: 8),
                                    ScreenLabel('R', size: 8),
                                  ],
                                ),
                              ),
                            ],
                          ),
                        ],
                      ),
                    ),
                    const SizedBox(height: 12),
                    // EXPORT: render the current mix to a WAV on the Desktop. Sits
                    // in the matte well, bottom-right (the well grows to fit it).
                    Row(
                      mainAxisAlignment: MainAxisAlignment.end,
                      children: [
                        ConsoleButton(
                          label: _exporting ? 'EXPORTING…' : 'EXPORT WAV',
                          active: _exporting,
                          color: Console.aux,
                          enabled: _engineReady && !_exporting,
                          onTap: _handleExport,
                          width: 108,
                          height: 24,
                          fontSize: 10,
                        ),
                      ],
                    ),
                  ],
                ),
              ),
              _buildReferencesBox(),
            ],
          ),
        ),
      ),
    );
  }

  /// References audition box: a little record per non-empty reference track,
  /// inset in the gold below the master meters. Hover a vinyl to loop-play it
  /// over the song you're mixing; click to pin it playing. Hidden when there's
  /// no References song on the card (or it's the one you're viewing).
  Widget _buildReferencesBox() {
    if (_refItems.isEmpty) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.only(top: 12),
      child: Container(
        width: double.infinity,
        padding: const EdgeInsets.fromLTRB(10, 8, 10, 10),
        decoration: BoxDecoration(
          color: Console.matteDark,
          borderRadius: BorderRadius.circular(8),
          border: Border.all(color: const Color(0xFF07090C)),
        ),
        foregroundDecoration: const BoxDecoration(
          borderRadius: BorderRadius.all(Radius.circular(8)),
          gradient: LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [Color(0x55000000), Color(0x00000000)],
            stops: [0.0, 0.1],
          ),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            const ScreenLabel('REFERENCES'),
            const SizedBox(height: 8),
            Wrap(
              spacing: 10,
              runSpacing: 8,
              children: [
                for (var i = 0; i < _refItems.length; i++) _refVinyl(i),
              ],
            ),
          ],
        ),
      ),
    );
  }

  /// One reference "vinyl": a small record disc + label. Lights green while it
  /// is the sounding reference, and wears an accent ring when pinned.
  Widget _refVinyl(int i) {
    final item = _refItems[i];
    final active = _refActive == i;
    final pinned = _refPinned == i;
    return MouseRegion(
      cursor:
          _engineReady ? SystemMouseCursors.click : SystemMouseCursors.basic,
      onEnter: _engineReady ? (_) => _refHoverEnter(i) : null,
      onExit: _engineReady ? (_) => _refHoverExit() : null,
      child: GestureDetector(
        onTap: _engineReady ? () => _refTap(i) : null,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            SizedBox(
              width: 34,
              height: 34,
              child: Stack(
                clipBehavior: Clip.none,
                children: [
                  Container(
                    width: 34,
                    height: 34,
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: const Color(0xFF0B0D10),
                      border: Border.all(
                        color: pinned
                            ? Console.soloLed
                            : (active
                                ? Console.soloLed.withValues(alpha: 0.6)
                                : const Color(0xFF2A2E33)),
                        width: pinned ? 2 : 1,
                      ),
                      boxShadow: active
                          ? [
                              BoxShadow(
                                color: Console.soloLed.withValues(alpha: 0.5),
                                blurRadius: 8,
                              ),
                            ]
                          : null,
                    ),
                    child: Center(
                      // Record centre: bright hole when sounding, else dim.
                      child: Container(
                        width: 10,
                        height: 10,
                        decoration: BoxDecoration(
                          shape: BoxShape.circle,
                          color: active
                              ? Console.soloLed
                              : const Color(0xFF3A3F45),
                        ),
                      ),
                    ),
                  ),
                  // Stereo badge: a small "ST" tag clipped to the top-right of a
                  // stereo pair's disc, so you can tell it from a mono vinyl.
                  if (item.stereo)
                    Positioned(
                      top: -3,
                      right: -4,
                      child: Container(
                        padding:
                            const EdgeInsets.symmetric(horizontal: 3, vertical: 1),
                        decoration: BoxDecoration(
                          color: const Color(0xFF14171B),
                          borderRadius: BorderRadius.circular(4),
                          border: Border.all(color: Console.aux, width: 0.8),
                        ),
                        child: const Text(
                          'ST',
                          style: TextStyle(
                            fontSize: 7,
                            height: 1.0,
                            fontWeight: FontWeight.w700,
                            color: Console.aux,
                            letterSpacing: 0.3,
                          ),
                        ),
                      ),
                    ),
                ],
              ),
            ),
            const SizedBox(height: 3),
            ScreenLabel(item.label, size: 8),
          ],
        ),
      ),
    );
  }

  /// Transport: scrub bar + skip-to-start, play/pause, skip-to-end, all driving
  /// the engine. Position comes from the polled `_posMs` notifier.
  Widget _buildTransport(ConsoleSkin skin) {
    final ready = _engineReady;
    // On the light OP-1F well the transport icons flip to dark ink; on the
    // Tascam gloss-black well they stay light.
    final iconColor = skin.isOp1 ? skin.ink : Console.screenprint;
    final playColor = skin.isOp1 ? skin.ink : Colors.white;
    return Column(
      children: [
        ValueListenableBuilder<double>(
          valueListenable: _posMs,
          builder: (context, pos, _) {
            final maxMs = _durMs;
            final value = pos.clamp(0.0, maxMs <= 0 ? 1.0 : maxMs);
            return SliderTheme(
              data: SliderThemeData(
                trackHeight: 4,
                activeTrackColor: Console.soloLed,
                inactiveTrackColor: Console.capGrey,
                thumbColor: Console.capGreyHi,
                overlayShape: const RoundSliderOverlayShape(overlayRadius: 10),
                thumbShape: const RoundSliderThumbShape(enabledThumbRadius: 6),
              ),
              child: Slider(
                value: maxMs <= 0 ? 0 : value,
                max: maxMs <= 0 ? 1 : maxMs,
                onChangeStart: ready ? (_) => _scrubbing = true : null,
                onChanged: ready && maxMs > 0 ? (v) => _posMs.value = v : null,
                onChangeEnd: ready
                    ? (v) {
                        _scrubbing = false;
                        _seekMs(v);
                      }
                    : null,
              ),
            );
          },
        ),
        Row(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            IconButton(
              tooltip: 'Return to start',
              color: iconColor,
              onPressed: ready ? () => _seekMs(0) : null,
              icon: const Icon(Icons.skip_previous),
            ),
            IconButton(
              iconSize: 48,
              color: playColor,
              onPressed: ready ? _togglePlay : null,
              icon: !ready
                  ? SizedBox(
                      width: 44,
                      height: 44,
                      child: Padding(
                        padding: const EdgeInsets.all(7),
                        child: CircularProgressIndicator(
                          strokeWidth: 3,
                          color: playColor,
                        ),
                      ),
                    )
                  : Icon(
                      _playing
                          ? Icons.pause_circle_filled
                          : Icons.play_circle_fill,
                    ),
            ),
            IconButton(
              tooltip: 'Jump to end',
              color: iconColor,
              onPressed: ready ? () => _seekMs(_durMs) : null,
              icon: const Icon(Icons.skip_next),
            ),
          ],
        ),
      ],
    );
  }
}

/// Inner content width of a channel strip (80 − 2×4 padding). Knobs centre in
/// this so knob-with-selector rows align with plain knobs.
const double _stripInnerW = 72;
// SUPER re-flows the SAME strip into a denser grid — EQ bands become side-by-side
// gain+freq pairs, the comps and sends double up — so it runs a touch wider than
// the resting single column (it is NOT a second fader column bolted on).
const double _superInnerW = 124;
const double _superStripW = _superInnerW + 10; // + 8px padding + 2px border

/// A single drawn channel strip.
class _StripView extends StatelessWidget {
  const _StripView({
    required this.mix,
    required this.strip,
    required this.autoColorLabels,
    required this.auditionIndex,
    required this.onSoloHoverEnter,
    required this.onSoloHoverExit,
    required this.onNotchAuditionStart,
    required this.onNotchAuditionEnd,
    required this.onReadout,
    required this.onBypassHoverEnter,
    required this.onBypassHoverExit,
    required this.expanded,
    required this.onToggleExpand,
  });

  final MixerState mix;
  final Strip strip;
  final bool autoColorLabels;

  /// Whether this strip is widened into its "super" form (second column of
  /// advanced controls), and the callback to toggle it.
  final bool expanded;
  final VoidCallback onToggleExpand;

  /// Index of the strip being hover-auditioned (dims the others like a real
  /// solo), or null when no audition is active.
  final int? auditionIndex;
  final VoidCallback onSoloHoverEnter;
  final VoidCallback onSoloHoverExit;

  /// Solo this strip while its notch (mid) knob is being adjusted, so the
  /// user can hear the EQ move in isolation without latching SOLO.
  final VoidCallback onNotchAuditionStart;
  final VoidCallback onNotchAuditionEnd;
  final void Function(String? text) onReadout;
  final VoidCallback onBypassHoverEnter;
  final VoidCallback onBypassHoverExit;

  @override
  Widget build(BuildContext context) {
    final skin = ConsoleSkin.of(context);
    final enabled = strip.recorded;
    // During a hover-audition only the auditioned strip is "audible", so the
    // others dim exactly as they do under a real solo (the SOLO button itself
    // stays un-depressed — this is a preview, not a committed solo).
    final audible = auditionIndex != null
        ? mix.indexOf(strip) == auditionIndex
        : mix.isAudible(strip);
    final dimmed = enabled && !audible;
    final showSuper = expanded && enabled;
    final innerW = showSuper ? _superInnerW : _stripInnerW;
    return Opacity(
      opacity: dimmed ? 0.45 : 1.0,
      child: Container(
        // Basic strip = 82 (72 inner + 10). SUPER re-flows the same strip into a
        // denser grid that runs a little wider (see _superStripW) — not a second
        // column beside it.
        width: showSuper ? _superStripW : 82,
        margin: const EdgeInsets.symmetric(horizontal: 2),
        padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 8),
        decoration: BoxDecoration(
          color: skin.strip,
          borderRadius: BorderRadius.circular(6),
          border: Border.all(color: skin.stripEdge),
        ),
        child: SizedBox(
          width: innerW,
          child: Column(
            children: [
              _header(skin, enabled, innerW),
              const SizedBox(height: 8),
              // Processing section: the resting single column, or — in SUPER —
              // the denser re-flow (tied gain+freq EQ pairs, doubled comps/sends).
              if (showSuper)
                ..._superProcessing(context, enabled)
              else ...[
            // OPT: the gentle opto comp (LA-2A), always on the surface. The
            // aggressive FET (1176) joins it in SUPER.
            _knob(
              'OPT',
              Console.comp,
              false,
              strip.compSlow,
              (v) => mix.setCompSlow(strip, v),
              enabled,
              readoutLabel: 'OPT',
              fmt: _fmtPct,
            ),
            const SizedBox(height: 8),
            const ScreenLabel('EQ'),
            const SizedBox(height: 6),
            // High shelf: gain only on the surface; its sweep is a SUPER control.
            _eqStack(
              context,
              enabled: enabled,
              freq: strip.eqHighFreq,
              onFreq: (v) => mix.setEqHighFreq(strip, v),
              freqFmt: _fmtHiHz,
              freqReadout: 'HIGH FREQ',
              gain: strip.eqHigh,
              onGain: (v) => mix.setEqHigh(strip, v),
              gainReadout: 'HIGH',
              caption: 'HIGH',
              showFreq: false,
            ),
            const SizedBox(height: 10),
            // Wide mid bell: sweep + gain, both on the surface (sweepable mid,
            // like the Model 12). The surgical notch lives in SUPER.
            _eqStack(
              context,
              enabled: enabled,
              freq: strip.eqMidWideFreq,
              onFreq: (v) => mix.setEqMidWideFreq(strip, v),
              freqFmt: _fmtFreq,
              freqReadout: 'MID FREQ',
              gain: strip.eqMidWide,
              onGain: (v) => mix.setEqMidWide(strip, v),
              gainReadout: 'MID',
              caption: 'MID',
            ),
            const SizedBox(height: 10),
            // Low shelf: gain only on the surface; its sweep is a SUPER control.
            _eqStack(
              context,
              enabled: enabled,
              freq: strip.eqLowFreq,
              onFreq: (v) => mix.setEqLowFreq(strip, v),
              freqFmt: _fmtLoHz,
              freqReadout: 'LOW FREQ',
              gain: strip.eqLow,
              onGain: (v) => mix.setEqLow(strip, v),
              gainReadout: 'LOW',
              caption: 'LOW',
              showFreq: false,
            ),
            const SizedBox(height: 10),
            const ScreenLabel('SENDS'),
            const SizedBox(height: 6),
            // Room + Plate stacked (one per row) keep the resting strip a clean
            // single column while bringing its height level with the SUPER grid.
            // Delay and the per-send tone stay SUPER / engine-phase extras.
            _VerbControl(
              mix: mix,
              strip: strip,
              enabled: enabled,
              bus: 0,
              onReadout: onReadout,
            ),
            const SizedBox(height: 8),
            _VerbControl(
              mix: mix,
              strip: strip,
              enabled: enabled,
              bus: 1,
              onReadout: onReadout,
            ),
              ],
              const SizedBox(height: 10),
              // ---- lower section: pan -> fader, identical in rest and super ----
            _knob(
              strip.stereo ? 'BAL' : 'PAN',
              Console.pan,
              true,
              strip.pan,
              (v) => mix.setPan(strip, v),
              enabled,
              readoutLabel: strip.stereo ? 'BAL' : 'PAN',
              fmt: (v) => _fmtPan(v),
            ),
            const SizedBox(height: 10),
            // Mute / Solo as compact M · S buttons, side by side above the fader.
            Row(
              mainAxisAlignment: MainAxisAlignment.center,
              children: [
                ConsoleButton(
                  label: 'M',
                  active: strip.mute,
                  color: Console.muteLed,
                  enabled: enabled,
                  onTap: () => mix.toggleMute(strip),
                  width: 26,
                  height: 22,
                  fontSize: 12,
                  light: true,
                ),
                const SizedBox(width: 6),
                // SOLO keeps its hover-to-audition behaviour.
                MouseRegion(
                  onEnter: enabled ? (_) => onSoloHoverEnter() : null,
                  onExit: enabled ? (_) => onSoloHoverExit() : null,
                  child: ConsoleButton(
                    label: 'S',
                    active: strip.solo,
                    color: Console.soloLed,
                    enabled: enabled,
                    onTap: () => mix.toggleSolo(strip),
                    width: 26,
                    height: 22,
                    fontSize: 12,
                    light: true,
                  ),
                ),
              ],
            ),
            const SizedBox(height: 6),
            // BYPASS: click latches EQ + COMP + FX off (gain/pan stay); hover
            // auditions the bypass momentarily — like SOLO — so you can hear
            // exactly what the strip's processing is doing.
            MouseRegion(
              onEnter: enabled ? (_) => onBypassHoverEnter() : null,
              onExit: enabled ? (_) => onBypassHoverExit() : null,
              child: ConsoleButton(
                label: 'BYPASS',
                active: strip.bypass,
                color: _ledPurple,
                enabled: enabled,
                onTap: () => mix.toggleBypass(strip),
                width: 58,
                height: 20,
                fontSize: 10,
                light: true,
              ),
            ),
            const SizedBox(height: 6),
            // State LED above the fader, beside the M/S pair: red when muted,
            // green when this strip is actually passing audio, else dark.
            Icon(
              Icons.circle,
              size: 9,
              color: !enabled
                  ? Console.slot
                  : strip.mute
                  ? Console.red
                  : audible
                  ? Console.soloLed
                  : Console.slot,
            ),
            const SizedBox(height: 6),
            SizedBox(
              height: 150,
              child: FaderSlider(
                value: strip.gain,
                enabled: enabled,
                onChanged: (v) => mix.setGain(strip, v),
              ),
            ),
            const SizedBox(height: 12),
            // Handwritten label on a strip of sticky tape (≤ 5 chars). Each
            // strip gets a slightly different tilt so the tape looks hand-stuck.
            _ChannelLabel(
              name: strip.name,
              enabled: enabled,
              angle: _tapeAngle(strip.label),
              tint: autoTapeColor(strip.name, enabled: autoColorLabels),
              onChanged: (v) => mix.setName(strip, v),
            ),
            const SizedBox(height: 8),
            // Drag grip: the ONLY place to start a reorder drag — grab it and
            // drag straight away (the strip body isn't draggable, so it doesn't
            // fight the knobs). The per-channel right-click menu is owned by
            // _DraggableStrip.
            _StripGrip(enabled: enabled, strip: strip, onReadout: onReadout),
            ],
          ),
        ),
      ),
    );
  }

  /// Strip header: the channel number, centred, with an expand/collapse chevron
  /// to the right that opens the double-width super strip (recorded strips only).
  Widget _header(ConsoleSkin skin, bool enabled, double width) {
    return SizedBox(
      width: width,
      height: 18,
      child: Stack(
        alignment: Alignment.center,
        children: [
          Text(
            strip.label,
            style: TextStyle(
              color: enabled ? skin.ink : skin.ink.withValues(alpha: 0.5),
              fontWeight: FontWeight.w800,
              fontSize: 13,
            ),
          ),
          if (enabled)
            Positioned(
              right: 0,
              child: MouseRegion(
                cursor: SystemMouseCursors.click,
                onEnter: (_) =>
                    onReadout(expanded ? 'Collapse strip' : 'Expand strip'),
                onExit: (_) => onReadout(null),
                child: GestureDetector(
                  onTap: onToggleExpand,
                  child: Icon(
                    expanded ? Icons.chevron_left : Icons.chevron_right,
                    size: 18,
                    color: expanded ? Console.soloLed : skin.ink,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }

  /// A bracketed frequency-over-gain EQ pair (used for both shelves and both mid
  /// bells), with a caption below. Optional audition callbacks solo the strip
  /// while the knobs move (used by the surgical notch band).
  Widget _eqStack(
    BuildContext context, {
    required bool enabled,
    required double freq,
    required ValueChanged<double> onFreq,
    required String Function(double) freqFmt,
    required String freqReadout,
    required double gain,
    required ValueChanged<double> onGain,
    required String gainReadout,
    required String caption,
    VoidCallback? onAuditionStart,
    VoidCallback? onAuditionEnd,
    // A band can show just its frequency sweep, just its gain, or both. The
    // basic strip shows gain-only for the HIGH/LOW shelves (fixed-corner, like
    // the Model 12); SUPER reveals their sweep as a freq-only knob.
    bool showFreq = true,
    bool showGain = true,
  }) {
    final isOp1 = ConsoleSkin.of(context).isOp1;
    final both = showFreq && showGain;
    final knobs = <Widget>[
      if (showFreq)
        _knob(
          '',
          Console.eq,
          false,
          freq,
          onFreq,
          enabled,
          size: 28,
          readoutLabel: freqReadout,
          fmt: freqFmt,
          onChangeStart: onAuditionStart,
          onChangeEnd: onAuditionEnd,
        ),
      if (both) const SizedBox(height: 6),
      if (showGain)
        _knob(
          '',
          Console.eq,
          true,
          gain,
          onGain,
          enabled,
          size: 28,
          readoutLabel: gainReadout,
          fmt: _fmtDb,
          onChangeStart: onAuditionStart,
          onChangeEnd: onAuditionEnd,
        ),
    ];
    return Column(
      children: [
        SizedBox(
          width: _stripInnerW,
          height: both
              ? (isOp1 ? 70 : 62)
              : (isOp1 ? 40 : 34),
          child: Stack(
            alignment: Alignment.center,
            children: [
              // The bracket only reads as a pair when both knobs are present.
              if (both)
                Positioned(
                  left: 6,
                  top: 0,
                  bottom: 0,
                  child: SizedBox(
                    width: 11,
                    child: CustomPaint(painter: _MidBracketPainter(enabled)),
                  ),
                ),
              Column(mainAxisSize: MainAxisSize.min, children: knobs),
            ],
          ),
        ),
        const SizedBox(height: 2),
        ScreenLabel(caption),
      ],
    );
  }

  /// The SUPER re-flow of the processing section: the two comps side by side,
  /// each EQ band as a tied gain+freq pair (HIGH / MID / LOW / NOTCH), then the
  /// three sends (Booth + Plate on a row, Delay centred below). This replaces
  /// the resting column's single comp + 3-band EQ + lone Booth send; the lower
  /// section (pan -> fader) is shared and unchanged.
  List<Widget> _superProcessing(BuildContext context, bool enabled) {
    return [
      // FET (1176) before OPT (LA-2A) — the classic "FET into opto" vocal-chain
      // order. The resting strip shows just OPT; FET is the SUPER opt-in.
      _duoRow(
        _knob('FET', Console.comp, false, strip.compFast,
            (v) => mix.setCompFast(strip, v), enabled,
            readoutLabel: 'FET', fmt: _fmtPct),
        _knob('OPT', Console.comp, false, strip.compSlow,
            (v) => mix.setCompSlow(strip, v), enabled,
            readoutLabel: 'OPT', fmt: _fmtPct),
      ),
      const SizedBox(height: 8),
      const ScreenLabel('EQ'),
      const SizedBox(height: 8),
      // Each band is its gain + its frequency, joined by a tie so the pair reads
      // as one band — the same grammar for every band (no freq-on-the-side).
      _eqPair(context,
          enabled: enabled,
          caption: 'HIGH',
          gain: strip.eqHigh,
          onGain: (v) => mix.setEqHigh(strip, v),
          gainReadout: 'HIGH',
          freq: strip.eqHighFreq,
          onFreq: (v) => mix.setEqHighFreq(strip, v),
          freqFmt: _fmtHiHz,
          freqReadout: 'HIGH FREQ'),
      const SizedBox(height: 8),
      _eqPair(context,
          enabled: enabled,
          caption: 'MID',
          gain: strip.eqMidWide,
          onGain: (v) => mix.setEqMidWide(strip, v),
          gainReadout: 'MID',
          freq: strip.eqMidWideFreq,
          onFreq: (v) => mix.setEqMidWideFreq(strip, v),
          freqFmt: _fmtFreq,
          freqReadout: 'MID FREQ'),
      const SizedBox(height: 8),
      _eqPair(context,
          enabled: enabled,
          caption: 'LOW',
          gain: strip.eqLow,
          onGain: (v) => mix.setEqLow(strip, v),
          gainReadout: 'LOW',
          freq: strip.eqLowFreq,
          onFreq: (v) => mix.setEqLowFreq(strip, v),
          freqFmt: _fmtLoHz,
          freqReadout: 'LOW FREQ'),
      const SizedBox(height: 8),
      // NOTCH: the surgical narrow band. Solo-while-adjusting (either knob) so
      // you can hunt the offending frequency in isolation.
      _eqPair(context,
          enabled: enabled,
          caption: 'NOTCH',
          gain: strip.eqMidNarrow,
          onGain: (v) => mix.setEqMidNarrow(strip, v),
          gainReadout: 'NOTCH',
          freq: strip.eqMidNarrowFreq,
          onFreq: (v) => mix.setEqMidNarrowFreq(strip, v),
          freqFmt: _fmtFreq,
          freqReadout: 'NOTCH FREQ',
          onAuditionStart: onNotchAuditionStart,
          onAuditionEnd: onNotchAuditionEnd),
      const SizedBox(height: 10),
      const ScreenLabel('SENDS'),
      const SizedBox(height: 6),
      // Booth + Plate share a row, Delay centred below.
      _duoRow(
        _VerbControl(
            mix: mix,
            strip: strip,
            enabled: enabled,
            bus: 0,
            onReadout: onReadout,
            width: 52),
        _VerbControl(
            mix: mix,
            strip: strip,
            enabled: enabled,
            bus: 1,
            onReadout: onReadout,
            width: 52),
      ),
      const SizedBox(height: 8),
      // DELAY: the character cycles through the knob itself (SLAP / ECHO /
      // AMBIENT as zones, send within the zone — like the plate) so no selector
      // row is needed. Tied to this strip's repeat TIME (tap TIME 4+ times for
      // tap tempo).
      Row(
        mainAxisAlignment: MainAxisAlignment.center,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          _DelayControl(
              mix: mix,
              strip: strip,
              enabled: enabled,
              onReadout: onReadout,
              width: 46),
          Padding(
            padding: const EdgeInsets.only(top: 11),
            child: SizedBox(
              width: 22,
              height: 6,
              child: CustomPaint(painter: _TiePainter(enabled)),
            ),
          ),
          SizedBox(
            width: 46,
            child: _DelayTimeKnob(
                mix: mix, strip: strip, enabled: enabled, onReadout: onReadout),
          ),
        ],
      ),
    ];
  }

  /// Two controls shoulder to shoulder in equal fixed cells, so the comp pair
  /// and the send pair share one horizontal rhythm. No tie — a tie specifically
  /// means "one band".
  Widget _duoRow(Widget a, Widget b) => Row(
        mainAxisAlignment: MainAxisAlignment.center,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SizedBox(width: 52, child: a),
          const SizedBox(width: 10),
          SizedBox(width: 52, child: b),
        ],
      );

  /// One EQ band in SUPER: the gain knob and its frequency knob, side by side
  /// and joined by a short horizontal tie so the pair reads as a single band.
  Widget _eqPair(
    BuildContext context, {
    required bool enabled,
    required String caption,
    required double gain,
    required ValueChanged<double> onGain,
    required String gainReadout,
    required double freq,
    required ValueChanged<double> onFreq,
    required String Function(double) freqFmt,
    required String freqReadout,
    VoidCallback? onAuditionStart,
    VoidCallback? onAuditionEnd,
  }) {
    return Row(
      mainAxisAlignment: MainAxisAlignment.center,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        // Fixed-width cells so a wider caption (e.g. NOTCH) never shifts the
        // knob and the tie gap stays identical on every band.
        SizedBox(
          width: 46,
          child: _knob(caption, Console.eq, true, gain, onGain, enabled,
              size: 28,
              readoutLabel: gainReadout,
              fmt: _fmtDb,
              onChangeStart: onAuditionStart,
              onChangeEnd: onAuditionEnd),
        ),
        // The tie, vertically centred on the 28px knobs (centre at y=14).
        Padding(
          padding: const EdgeInsets.only(top: 11),
          child: SizedBox(
            width: 22,
            height: 6,
            child: CustomPaint(painter: _TiePainter(enabled)),
          ),
        ),
        SizedBox(
          width: 46,
          child: _knob('Hz', Console.eq, false, freq, onFreq, enabled,
              size: 28,
              readoutLabel: freqReadout,
              fmt: freqFmt,
              onChangeStart: onAuditionStart,
              onChangeEnd: onAuditionEnd),
        ),
      ],
    );
  }

  Widget _knob(
    String label,
    Color color,
    bool bipolar,
    double value,
    ValueChanged<double> onChanged,
    bool enabled, {
    double size = 30,
    String? readoutLabel,
    String Function(double)? fmt,
    Widget? trailing,
    VoidCallback? onChangeStart,
    VoidCallback? onChangeEnd,
  }) {
    final live = enabled && fmt != null && readoutLabel != null;
    String line(double v) => '$readoutLabel  ${fmt!(v)}';

    Widget knob = RotaryKnob(
      value: value,
      bipolar: bipolar,
      color: color,
      size: size,
      enabled: enabled,
      onChangeStart: onChangeStart,
      onChangeEnd: onChangeEnd,
      onChanged: (v) {
        onChanged(v);
        if (live) onReadout(line(v));
      },
    );
    if (live) {
      knob = MouseRegion(
        onEnter: (_) => onReadout(line(value)),
        onExit: (_) => onReadout(null),
        child: knob,
      );
    }
    // A mode selector sits to the right, but the knob stays centred in the
    // strip (via a full-width Stack) so every knob lines up in one column.
    if (trailing != null) {
      knob = SizedBox(
        width: _stripInnerW,
        child: Stack(
          alignment: Alignment.center,
          children: [
            knob,
            Positioned(
              right: 1,
              top: 0,
              bottom: 0,
              child: Center(child: trailing),
            ),
          ],
        ),
      );
    }
    return Column(
      children: [
        knob,
        if (label.isNotEmpty) ...[
          const SizedBox(height: 2),
          ScreenLabel(label),
        ],
      ],
    );
  }
}

/// The drag grip at a strip's bottom. Grab it and drag straight away to pick the
/// strip up and drop it into a gap to reorder (an immediate drag, unlike the
/// whole-strip long-press). Decorative/dimmed for empty strips.
class _StripGrip extends StatelessWidget {
  const _StripGrip({
    required this.enabled,
    required this.strip,
    required this.onReadout,
  });

  final bool enabled;
  final Strip strip;
  final void Function(String? text) onReadout;

  Widget _pad() => Opacity(
    opacity: enabled ? 1 : 0.35,
    child: Container(
      width: _stripInnerW,
      height: 16,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: Console.slot,
        borderRadius: BorderRadius.circular(3),
        border: Border.all(color: Colors.black.withValues(alpha: 0.5)),
      ),
      child: const Icon(
        Icons.drag_indicator,
        size: 13,
        color: Console.screenprint,
      ),
    ),
  );

  @override
  Widget build(BuildContext context) {
    if (!strip.recorded) return _pad();
    return MouseRegion(
      cursor: SystemMouseCursors.grab,
      child: Draggable<List<int>>(
        data: strip.trackNums,
        dragAnchorStrategy: pointerDragAnchorStrategy,
        onDragStarted: () =>
            onReadout('Drag to a gap between strips to reorder'),
        onDragEnd: (_) => onReadout(null),
        feedback: _StripDragChip(strip: strip),
        childWhenDragging: Opacity(opacity: 0.3, child: _pad()),
        child: _pad(),
      ),
    );
  }
}

/// A thin insertion zone between (and around) strips. Shows a bright vertical
/// bar while a compatible strip is dragged over it, and on drop resolves to
/// [target] as the destination slot. Only same-arity drops are accepted
/// (mono→mono, stereo→stereo), and never a strip onto its own slot.
class _StripInsertGap extends StatelessWidget {
  const _StripInsertGap({
    required this.accepts,
    required this.onDrop,
    required this.tip,
    required this.onReadout,
    this.trailing = false,
  });

  /// Whether a drag carrying these track numbers can reorder into this gap.
  final bool Function(List<int> fromTrs) accepts;

  /// Perform the cascade reorder for a drop here (no prompt).
  final void Function(List<int> fromTrs) onDrop;

  /// LCD hint while hovering (null = none).
  final String? Function(List<int> fromTrs) tip;
  final void Function(String? text) onReadout;
  final bool trailing;

  @override
  Widget build(BuildContext context) {
    return DragTarget<List<int>>(
      onWillAcceptWithDetails: (d) => accepts(d.data),
      onMove: (d) => onReadout(tip(d.data)),
      onLeave: (_) => onReadout(null),
      onAcceptWithDetails: (d) {
        onReadout(null);
        onDrop(d.data);
      },
      builder: (context, candidate, rejected) {
        // candidate only holds data that passed onWillAccept, so a non-empty
        // list already means this is a valid reorder target.
        final active = candidate.isNotEmpty;
        return Container(
          width: active ? 18 : (trailing ? 12 : 8),
          alignment: Alignment.center,
          child: active
              ? Container(
                  width: 4,
                  decoration: BoxDecoration(
                    color: _ledBlue,
                    borderRadius: BorderRadius.circular(2),
                    boxShadow: [
                      BoxShadow(
                        color: _ledBlue.withValues(alpha: 0.7),
                        blurRadius: 6,
                      ),
                    ],
                  ),
                )
              : null,
        );
      },
    );
  }
}

/// Wraps a channel strip so it can be picked up (long-press, or grab the grip)
/// and dragged, is itself a drop target for another strip dropped ONTO it (which
/// offers move/copy/replace/swap), and opens its per-channel menu on right-click
/// (reset strip settings / phase invert / clear). Empty strips aren't draggable
/// but still receive drops and keep the right-click menu.
/// An OS file-drop target over a strip: an audio file dragged from Finder onto
/// this channel (filtered by [accepts]) is handed to [onFile] to be printed.
/// Shows a green landing highlight while a file is held over it — distinct from
/// the blue in-app reorder highlight.
class _WavDropTarget extends StatefulWidget {
  const _WavDropTarget({
    required this.enabled,
    required this.busy,
    required this.strip,
    required this.accepts,
    required this.onFile,
    required this.onReadout,
    required this.child,
  });

  final bool enabled;
  final bool busy; // this strip's import is in flight — show the busy overlay
  final Strip strip;
  final bool Function(String path) accepts;
  final void Function(String path) onFile;
  final void Function(String? text) onReadout;
  final Widget child;

  @override
  State<_WavDropTarget> createState() => _WavDropTargetState();
}

class _WavDropTargetState extends State<_WavDropTarget> {
  bool _over = false;

  String get _label => widget.strip.trackNums
      .map((t) => 'TR${t.toString().padLeft(2, '0')}')
      .join('+');

  @override
  Widget build(BuildContext context) {
    return DropTarget(
      enable: widget.enabled,
      onDragEntered: (_) {
        setState(() => _over = true);
        widget.onReadout('Drop an audio file to print it onto $_label');
      },
      onDragExited: (_) {
        setState(() => _over = false);
        widget.onReadout(null);
      },
      onDragDone: (detail) {
        setState(() => _over = false);
        widget.onReadout(null);
        if (!widget.enabled) return;
        final path = detail.files
            .map((f) => f.path)
            .firstWhere(widget.accepts, orElse: () => '');
        if (path.isEmpty) {
          widget.onReadout('Not an audio file');
          return;
        }
        widget.onFile(path);
      },
      child: Stack(
        children: [
          widget.child,
          if (_over && widget.enabled)
            Positioned.fill(
              child: IgnorePointer(
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    color: Console.soloLed.withValues(alpha: 0.12),
                    border: Border.all(color: Console.soloLed, width: 2),
                    borderRadius: BorderRadius.circular(4),
                  ),
                ),
              ),
            ),
          if (widget.busy)
            Positioned.fill(
              child: IgnorePointer(
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    color: Colors.black.withValues(alpha: 0.55),
                    border: Border.all(color: Console.soloLed, width: 2),
                    borderRadius: BorderRadius.circular(4),
                  ),
                  child: Column(
                    mainAxisAlignment: MainAxisAlignment.center,
                    children: [
                      SizedBox(
                        width: 22,
                        height: 22,
                        child: CircularProgressIndicator(
                          strokeWidth: 2.5,
                          valueColor: AlwaysStoppedAnimation(Console.soloLed),
                        ),
                      ),
                      const SizedBox(height: 10),
                      Text(
                        'IMPORTING…',
                        style: TextStyle(
                          color: Console.soloLed,
                          fontSize: 10,
                          fontWeight: FontWeight.w700,
                          letterSpacing: 1.0,
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

class _DraggableStrip extends StatelessWidget {
  const _DraggableStrip({
    required this.strip,
    required this.mix,
    required this.onDrop,
    required this.onClear,
    required this.onPhaseInvert,
    required this.onReadout,
    required this.child,
  });

  final Strip strip;
  final MixerState mix;
  final void Function(List<int> fromTrs, Strip target, Offset globalPos) onDrop;
  final void Function(int tr) onClear;
  final void Function(int tr) onPhaseInvert;
  final void Function(String? text) onReadout;
  final Widget child;

  bool get _stereo => strip.trackNums.length > 1;

  /// A strip may be dropped onto this one if it has the same arity (mono→mono,
  /// stereo→stereo) and isn't this strip itself.
  bool _acceptsOnto(List<int>? src) =>
      src != null &&
      src.length == strip.trackNums.length &&
      src.first != strip.trackNums.first;

  String _ontoTip() {
    final tr = strip.trackNums.first.toString().padLeft(2, '0');
    return strip.recorded
        ? 'Drop on TR$tr → replace / swap'
        : 'Drop on TR$tr → move / copy here';
  }

  Future<void> _showMenu(BuildContext context, Offset globalPos) async {
    final overlay = Overlay.of(context).context.findRenderObject() as RenderBox;
    final recordedTrs = strip.trackNums
        .where((t) => mix.recorded.contains(t))
        .toList();
    String two(int n) => n.toString().padLeft(2, '0');
    final sel = await showMenu<String>(
      context: context,
      position: RelativeRect.fromRect(
        globalPos & const Size(44, 44),
        Offset.zero & overlay.size,
      ),
      items: [
        // Non-destructive mixer reset first, set apart from the audio actions.
        const PopupMenuItem(
          value: 'reset',
          child: Row(
            children: [
              Icon(Icons.restart_alt, size: 16),
              SizedBox(width: 8),
              Text('Reset strip settings'),
            ],
          ),
        ),
        if (recordedTrs.isNotEmpty) const PopupMenuDivider(),
        for (final tr in recordedTrs)
          PopupMenuItem(
            value: 'invert:$tr',
            child: Row(
              children: [
                const Icon(Icons.sync_alt, size: 16),
                const SizedBox(width: 8),
                Text(_stereo ? 'Phase invert TR${two(tr)}' : 'Phase invert'),
              ],
            ),
          ),
        for (final tr in recordedTrs)
          PopupMenuItem(
            value: 'clear:$tr',
            child: Row(
              children: [
                const Icon(Icons.layers_clear_outlined, size: 16),
                const SizedBox(width: 8),
                Text(_stereo ? 'Clear channel TR${two(tr)}' : 'Clear channel'),
              ],
            ),
          ),
      ],
    );
    if (sel == null) return;
    if (sel == 'reset') {
      mix.resetStrip(strip);
    } else if (sel.startsWith('invert:')) {
      onPhaseInvert(int.parse(sel.substring(7)));
    } else if (sel.startsWith('clear:')) {
      onClear(int.parse(sel.substring(6)));
    }
  }

  @override
  Widget build(BuildContext context) {
    final menuChild = GestureDetector(
      behavior: HitTestBehavior.translucent,
      onSecondaryTapUp: (d) => _showMenu(context, d.globalPosition),
      child: child,
    );
    // The strip body itself is NOT a drag source — dragging the whole column
    // fought with adjusting the knobs. The only drag handle is the grip at the
    // bottom of the strip (_StripGrip). The body keeps its right-click menu and
    // still receives drops (below).
    final Widget core = menuChild;

    // Wrap as a drop target so another strip can land ONTO this one.
    return DragTarget<List<int>>(
      onWillAcceptWithDetails: (d) => _acceptsOnto(d.data),
      onMove: (d) => onReadout(_ontoTip()),
      onLeave: (_) => onReadout(null),
      onAcceptWithDetails: (d) {
        onReadout(null);
        onDrop(d.data, strip, d.offset);
      },
      builder: (context, candidate, rejected) {
        final active = candidate.isNotEmpty;
        return Stack(
          children: [
            core,
            if (active)
              Positioned.fill(
                child: IgnorePointer(
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      color: _ledBlue.withValues(alpha: 0.12),
                      borderRadius: BorderRadius.circular(6),
                      border: Border.all(color: _ledBlue, width: 2),
                    ),
                  ),
                ),
              ),
          ],
        );
      },
    );
  }
}

/// The chip that follows the pointer while a whole strip is being dragged.
class _StripDragChip extends StatelessWidget {
  const _StripDragChip({required this.strip});

  final Strip strip;

  @override
  Widget build(BuildContext context) {
    final name = strip.name.isEmpty ? 'CH ${strip.label}' : strip.name;
    return Material(
      color: Colors.transparent,
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
        decoration: BoxDecoration(
          color: _ledBlue.withValues(alpha: 0.95),
          borderRadius: BorderRadius.circular(5),
          boxShadow: const [BoxShadow(color: Color(0x66000000), blurRadius: 6)],
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(Icons.drag_indicator, size: 14, color: Colors.white),
            const SizedBox(width: 4),
            Text(
              name,
              style: const TextStyle(
                color: Colors.white,
                fontSize: 11,
                fontWeight: FontWeight.w800,
                letterSpacing: 0.5,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// The VERB control: one send knob feeding whichever of two shared reverbs its
/// LEDs select. ROOM (blue, default) is a tight instrument ambience; VOCAL
/// (purple) a longer plate/hall. Click an LED to switch — the knob then shows
/// and drives that bus's level; hovering an LED names it on the LCD.
class _VerbControl extends StatelessWidget {
  const _VerbControl({
    required this.mix,
    required this.strip,
    required this.enabled,
    required this.bus,
    required this.onReadout,
    this.width = _stripInnerW,
  });

  final MixerState mix;
  final Strip strip;
  final bool enabled;
  final int bus; // 0 = ROOM (basic strip), 1 = VOCAL/ambience (super strip)
  final void Function(String? text) onReadout;
  // Centring width: the full strip column at rest, a narrow cell in a SUPER duo.
  final double width;

  @override
  Widget build(BuildContext context) {
    final isRoom = bus == 0;
    final names = isRoom ? _roomVoiceNames : _vocalVoiceNames;
    final rt = isRoom ? _roomVoiceRt60 : _vocalVoiceRt60;
    final level = isRoom ? strip.verbRoom : strip.verbVocal;

    // LCD: the voice, its decay, and the mix % *within that voice's zone* (so
    // each voice reads 0–100%, not a slice of the whole knob).
    String line(double v) {
      if (v <= 0.01) return '${isRoom ? 'ROOM' : 'VOCAL'}  OFF';
      final i = _verbVoiceIndex(v);
      return '${names[i]}  ${_fmtDecay(rt[i])}  ${(_verbZonePos(v) * 100).round()}%';
    }

    Widget knob = RotaryKnob(
      value: level,
      color: isRoom ? Console.aux : _ledPurple,
      size: 30,
      enabled: enabled,
      onChanged: (v) {
        if (isRoom) {
          mix.setVerbRoom(strip, v);
        } else {
          mix.setVerbVocal(strip, v);
        }
        if (enabled) onReadout(line(v));
      },
    );
    if (enabled) {
      knob = MouseRegion(
        onEnter: (_) => onReadout(line(level)),
        onExit: (_) => onReadout(null),
        child: knob,
      );
    }

    // Label below the knob names this send's current voice.
    final labelText = names[_verbVoiceIndex(level)];

    return Column(
      children: [
        SizedBox(width: width, child: Center(child: knob)),
        const SizedBox(height: 2),
        // Long voice names (CHAMBER/STUDIO) would wrap in a narrow duo cell;
        // scale the label down to the cell width instead of letting it break.
        SizedBox(
          width: width,
          child: FittedBox(
            fit: BoxFit.scaleDown,
            child: ScreenLabel(labelText),
          ),
        ),
      ],
    );
  }
}

// "Dialed-in" LED colours — blue and purple read as creative, not status
// (orange/red/green/amber are reserved for warnings and meters).
const Color _ledBlue = Color(0xFF4EA6E6);
const Color _ledPurple = Color(0xFFA579E8);

/// A channel label that reads like a strip of sticky tape with a handwritten
/// marker scrawl. Tap to edit (max 5 chars); changes flow back through
/// [onChanged] and are persisted with the rest of the mix.
/// A small, stable tilt (radians) for a strip's tape, keyed by the strip label
/// so it's consistent across rebuilds but varies strip to strip (±~2.6°).
double _tapeAngle(String key) {
  final h = key.hashCode & 0x7fffffff;
  return ((h % 1000) / 1000.0 - 0.5) * 0.09;
}

class _ChannelLabel extends StatefulWidget {
  const _ChannelLabel({
    required this.name,
    required this.enabled,
    required this.angle,
    required this.onChanged,
    this.tint,
  });

  final String name;
  final bool enabled;
  final double angle; // tape tilt in radians (varies per strip)
  final ValueChanged<String> onChanged;

  /// Auto-colour tint for the tape, or null to use the default cream.
  final Color? tint;

  @override
  State<_ChannelLabel> createState() => _ChannelLabelState();
}

class _ChannelLabelState extends State<_ChannelLabel> {
  late final TextEditingController _controller = TextEditingController(
    text: widget.name,
  );
  final FocusNode _focus = FocusNode();

  // Handwritten fonts that ship with macOS (graceful fallback to default).
  static const List<String> _handFallback = [
    'Noteworthy',
    'Marker Felt',
    'Chalkduster',
  ];
  static const Color _ink = Color(0xFF2A2018);

  @override
  void didUpdateWidget(_ChannelLabel old) {
    super.didUpdateWidget(old);
    // Reflect externally-applied names (e.g. a restored mix) when not editing.
    if (widget.name != _controller.text && !_focus.hasFocus) {
      _controller.text = widget.name;
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    _focus.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Transform.rotate(
      angle: widget.angle, // a touch askew, like tape stuck on by hand
      child: Container(
        width: 64,
        height: 24,
        alignment: Alignment.center,
        decoration: BoxDecoration(
          // translucent masking tape — cream by default, or an instrument tint
          // when auto-colour is on and the label matches a known convention.
          color: (widget.tint ?? const Color(0xFFF2E7C9)).withValues(
            alpha: widget.enabled ? 0.9 : 0.5,
          ),
          borderRadius: BorderRadius.circular(1),
          boxShadow: const [
            BoxShadow(
              color: Color(0x55000000),
              blurRadius: 3,
              offset: Offset(0, 1),
            ),
          ],
        ),
        child: TextField(
          controller: _controller,
          focusNode: _focus,
          enabled: widget.enabled,
          maxLength: 5,
          maxLines: 1,
          textAlign: TextAlign.center,
          cursorColor: _ink,
          cursorWidth: 1.2,
          cursorHeight: 14,
          style: const TextStyle(
            fontFamily: 'Bradley Hand',
            fontFamilyFallback: _handFallback,
            fontSize: 15,
            fontWeight: FontWeight.w700,
            color: _ink,
            height: 1.0,
          ),
          decoration: const InputDecoration(
            isDense: true,
            counterText: '',
            border: InputBorder.none,
            contentPadding: EdgeInsets.zero,
            hintText: '• • •',
            hintStyle: TextStyle(
              fontFamily: 'Bradley Hand',
              fontFamilyFallback: _handFallback,
              color: Color(0x55453A2C),
              fontSize: 12,
            ),
          ),
          onChanged: widget.onChanged,
        ),
      ),
    );
  }
}

/// A scrap of note paper that sits below the channel rack: the song's scratch
/// notes, in the same cream + handwriting as the track tapes, tossed down at a
/// slight angle. Edits flow out through [onChanged] (debounced persistence +
/// card mirror live upstream); [saving] drives a tiny "saving…/saved" mark.
class _NotePad extends StatefulWidget {
  const _NotePad({
    required this.text,
    required this.enabled,
    required this.onChanged,
    required this.saving,
  });

  final String text;
  final bool enabled;
  final ValueChanged<String> onChanged;
  final ValueListenable<bool> saving;

  @override
  State<_NotePad> createState() => _NotePadState();
}

class _NotePadState extends State<_NotePad> {
  late final TextEditingController _controller = TextEditingController(
    text: widget.text,
  );
  final FocusNode _focus = FocusNode();

  static const List<String> _handFallback = [
    'Noteworthy',
    'Marker Felt',
    'Chalkduster',
  ];
  static const Color _ink = Color(0xFF2A2018);
  static const Color _paper = Color(0xFFF2E7C9);
  static const double _lineH = 25; // ruled-line spacing + text line height

  @override
  void didUpdateWidget(_NotePad old) {
    super.didUpdateWidget(old);
    // Reflect externally-applied notes (e.g. a restored song) when not editing.
    if (widget.text != _controller.text && !_focus.hasFocus) {
      _controller.text = widget.text;
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    _focus.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Transform.rotate(
      angle: -0.016, // a touch askew, like a scrap left on the desk
      alignment: Alignment.topLeft,
      child: Container(
        width: 360,
        constraints: const BoxConstraints(minHeight: 150),
        padding: const EdgeInsets.fromLTRB(22, 10, 16, 16),
        decoration: BoxDecoration(
          color: _paper.withValues(alpha: widget.enabled ? 0.94 : 0.55),
          borderRadius: BorderRadius.circular(2),
          boxShadow: const [
            BoxShadow(
              color: Color(0x66000000),
              blurRadius: 10,
              offset: Offset(2, 5),
            ),
          ],
        ),
        child: CustomPaint(
          painter: _NotePaperPainter(enabled: widget.enabled, lineH: _lineH),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                children: [
                  Text(
                    'notes',
                    style: TextStyle(
                      fontFamily: 'Bradley Hand',
                      fontFamilyFallback: _handFallback,
                      fontSize: 13,
                      fontWeight: FontWeight.w700,
                      color: _ink.withValues(alpha: 0.45),
                      letterSpacing: 1.5,
                      height: 1.0,
                    ),
                  ),
                  const Spacer(),
                  // Quiet "saving…/saved" mark in the margin.
                  ValueListenableBuilder<bool>(
                    valueListenable: widget.saving,
                    builder: (context, saving, _) => AnimatedOpacity(
                      opacity: saving ? 0.5 : 0.28,
                      duration: const Duration(milliseconds: 200),
                      child: Text(
                        saving ? 'saving…' : 'saved',
                        style: TextStyle(
                          fontFamily: 'Bradley Hand',
                          fontFamilyFallback: _handFallback,
                          fontSize: 11,
                          color: _ink,
                          height: 1.0,
                        ),
                      ),
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 4),
              TextField(
                controller: _controller,
                focusNode: _focus,
                enabled: widget.enabled,
                maxLines: null,
                minLines: 4,
                keyboardType: TextInputType.multiline,
                cursorColor: _ink,
                cursorWidth: 1.4,
                style: const TextStyle(
                  fontFamily: 'Bradley Hand',
                  fontFamilyFallback: _handFallback,
                  fontSize: 16,
                  fontWeight: FontWeight.w600,
                  color: _ink,
                  height: _lineH / 16, // ride the ruled lines
                ),
                decoration: InputDecoration(
                  isDense: true,
                  border: InputBorder.none,
                  contentPadding: EdgeInsets.zero,
                  hintText: widget.enabled
                      ? 'mic 3 feet back · take 4 was the one · redo BVs…'
                      : null,
                  hintStyle: TextStyle(
                    fontFamily: 'Bradley Hand',
                    fontFamilyFallback: _handFallback,
                    fontSize: 15,
                    color: _ink.withValues(alpha: 0.44),
                    height: _lineH / 15,
                  ),
                ),
                onChanged: widget.onChanged,
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Faint ruled lines + a soft left margin rule, so the notepad reads as paper.
class _NotePaperPainter extends CustomPainter {
  _NotePaperPainter({required this.enabled, required this.lineH});

  final bool enabled;
  final double lineH;

  @override
  void paint(Canvas canvas, Size size) {
    final a = enabled ? 1.0 : 0.5;
    final rule = Paint()
      ..color = const Color(0xFF2A2018).withValues(alpha: 0.10 * a)
      ..strokeWidth = 1;
    // Horizontal rules under the title block (title ~ first 22px).
    for (double y = 30; y < size.height; y += lineH) {
      canvas.drawLine(Offset(0, y), Offset(size.width, y), rule);
    }
    // A warm margin line a little in from the left edge.
    final margin = Paint()
      ..color = const Color(0xFFB4502E).withValues(alpha: 0.28 * a)
      ..strokeWidth = 1;
    canvas.drawLine(const Offset(-10, 0), Offset(-10, size.height), margin);
  }

  @override
  bool shouldRepaint(_NotePaperPainter old) =>
      old.enabled != enabled || old.lineH != lineH;
}

// ============================== CHEAT SHEETS ================================
// Static mix-reference cards laid out beside the song notes, each fully readable
// in place. A pin on each card floats a slightly-enlarged copy in the bottom-
// right corner (non-modal) so one reference stays on screen while mixing. The
// content is condensed from a vocal-EQ guide and a set of frequency charts —
// factual data (frequency → character/action), redrawn in the console's own
// style rather than shipping the source images.

enum _CheatKind { character, ranges, vocal }

class _CheatSheet {
  const _CheatSheet(this.title, this.kind);
  final String title;
  final _CheatKind kind;
}

// Move colours reused by the vocal data (cut / balanced / lacking / neutral).
const Color _cutColor = Color(0xFFD26C54); // too much / cut / problem
const Color _balColor = Color(0xFFD9A94A); // balanced / just right / boost-to-taste
const Color _lackColor = Color(0xFF5F89A6); // too little / lacking
const Color _cheatDim = Color(0xFF878E96);

const List<_CheatSheet> _cheatSheets = [
  _CheatSheet('Frequency\nCharacter', _CheatKind.character),
  _CheatSheet('Frequency\nRanges', _CheatKind.ranges),
  _CheatSheet('Vocal EQ', _CheatKind.vocal),
];

class _CharRow {
  const _CharRow(this.band, this.much, this.bal, this.lack);
  final String band, much, bal, lack;
}

const List<_CharRow> _charRows = [
  _CharRow('20–50', 'Rumbly', 'Deep', 'Weak'),
  _CharRow('50–100', 'Boomy', 'Full', 'Weak'),
  _CharRow('100–200', 'Muddy', 'Punchy', 'Thin'),
  _CharRow('200–400', 'Muddy', 'Warm', 'Thin'),
  _CharRow('400–800', 'Boxy', 'Warm', 'Hollow'),
  _CharRow('800–1.5k', 'Honky', 'Natural', 'Scooped'),
  _CharRow('1.5–2.5k', 'Harsh', 'Edgy', 'Distant'),
  _CharRow('2.5–5k', 'Harsh', 'Present', 'Distant'),
  _CharRow('5–10k', 'Piercing', 'Crisp', 'Dull'),
  _CharRow('10–20k', 'Hissy', 'Airy', 'Lifeless'),
];

class _RangeRow {
  const _RangeRow(this.band, this.hz, this.action, this.blurb, this.lives,
      {this.danger = false});
  final String band, hz, action, blurb, lives;
  final bool danger;
}

const List<_RangeRow> _rangeRows = [
  _RangeRow('Low End', '20–200 Hz', 'HP @ 20–35 Hz',
      'Kick & bass live here — give each its own slice.',
      '808s, kick, floor toms, bass · mud in guitars · mic pops & wind'),
  _RangeRow('Low Mids', '200–500 Hz', 'Cut / boost',
      'Transients (punch) and the body & notes of most instruments.',
      'Bass, toms, snare & kick punch, acoustic body, warmth'),
  _RangeRow('Mid Range', '500 Hz–2k', 'Cut / boost',
      'Most frequency info lives here; often needs no fixing.',
      'Almost every instrument has a piece of itself in this range'),
  _RangeRow('High Mids', '2–6k', 'Cut / boost',
      'Danger zone — ears are most sensitive; every move is noticed.',
      'Electric guitars, vocals, snare presence, synth bite · gets harsh',
      danger: true),
  _RangeRow('High End', '6–20k', 'Boost',
      'Where the magic is — “takes the blanket off the speakers.”',
      'Hats, shakers, cymbals, synth sheen, acoustic clarity, sibilance'),
];

class _VocalRow {
  const _VocalRow(this.hz, this.character, this.move, this.tone);
  final String hz, character, move;
  final Color tone;
}

const List<_VocalRow> _vocalRows = [
  _VocalRow('< 80 Hz', 'Rumble, handling, HVAC', 'High-pass — cut it all', _cutColor),
  _VocalRow('80–200', 'Chest, warmth, body', 'Gentle cut if boomy', _cutColor),
  _VocalRow('200–400', 'Mud, boxy, nasal', 'Cut 2–4 dB · most mud lives here', _cutColor),
  _VocalRow('400–1k', 'Fullness, body', 'Usually leave — cuts thin it', _cheatDim),
  _VocalRow('1–3k', 'Intelligibility, consonants', 'Small boost to cut through', _balColor),
  _VocalRow('3–5k', 'Presence, bite', 'Boost 1–3 dB', _balColor),
  _VocalRow('5–8k', 'Sibilance, harshness', 'De-ess first, then cut', _cutColor),
  _VocalRow('8–12k', 'Air, breath, shimmer', 'Shelf +1–2 dB', _balColor),
  _VocalRow('> 12k', 'Sparkle, top end', 'Subtle shelf if dull', _lackColor),
];

const List<String> _vocalRules = [
  'High-pass everything ~80 Hz, 24 dB/oct (deep male → 60, high female → 100).',
  'Start by cutting, not boosting — keep moves under 3 dB.',
  'Find problems: sweep a narrow +8–10 dB band, then cut 2–4 dB where it hurts.',
  'EQ in the mix, never soloed — judge it in context.',
  'For clarity, cut competing instruments at 2–5k instead of boosting the vocal.',
];

// Manila/kraft palette for the inline cheat cards — cooler and tanner than the
// warm cream notepad, so they read as printed reference cards, not scribbles.
const Color _cheatPaper = Color(0xFFE3D5B0);
const Color _cheatPaperInk = Color(0xFF2E2A20);
const Color _cheatPaperDim = Color(0xFF6E6552);
// Cut / balanced / lacking, darkened for contrast on the light card.
const Color _cutInk = Color(0xFFA8432B);
const Color _balInk = Color(0xFF856515);
const Color _lackInk = Color(0xFF3C6A86);

Color _manilaAccent(_CheatKind k) => switch (k) {
      _CheatKind.character => _balInk,
      _CheatKind.ranges => _lackInk,
      _CheatKind.vocal => _cutInk,
    };

/// Map a dark-theme move colour (used by the full-size view) to its manila ink.
Color _manilaTone(Color dark) {
  if (dark == _cutColor) return _cutInk;
  if (dark == _balColor) return _balInk;
  if (dark == _lackColor) return _lackInk;
  return _cheatPaperDim;
}

Widget _cheatPad(Widget c) => Padding(
      padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 3),
      child: c,
    );

/// The cheat sheets beside the notepad: each card is fully readable in place,
/// laid out in a grid that flows onto a second row. A pin on each card floats a
/// slightly-enlarged copy in the bottom-right corner (non-modal, via an
/// [OverlayEntry]) so one reference stays on screen while mixing; clicking the
/// pin again removes it.
class _CheatDeck extends StatefulWidget {
  const _CheatDeck();

  @override
  State<_CheatDeck> createState() => _CheatDeckState();
}

class _CheatDeckState extends State<_CheatDeck> {
  int? _pinned; // index of the card currently floating bottom-right, if any
  OverlayEntry? _entry;

  @override
  void dispose() {
    _entry?.remove();
    _entry = null;
    super.dispose();
  }

  void _togglePin(int i) {
    setState(() => _pinned = (_pinned == i) ? null : i);
    _syncOverlay();
  }

  void _syncOverlay() {
    _entry?.remove();
    _entry = null;
    final idx = _pinned;
    if (idx == null) return;
    _entry = OverlayEntry(
      builder: (_) => _PinnedCheat(
        sheet: _cheatSheets[idx],
        onUnpin: () => _togglePin(idx),
      ),
    );
    Overlay.of(context).insert(_entry!);
  }

  @override
  Widget build(BuildContext context) {
    // Two cards across (348 each + 16 gap); the third flows to a second row.
    return SizedBox(
      width: 712,
      child: Wrap(
        spacing: 16,
        runSpacing: 16,
        children: [
          for (var i = 0; i < _cheatSheets.length; i++)
            _CheatCard(
              sheet: _cheatSheets[i],
              pinned: _pinned == i,
              onPin: () => _togglePin(i),
            ),
        ],
      ),
    );
  }
}

/// A slightly-enlarged cheat card floating in the bottom-right, kept on screen
/// while mixing. Non-modal: only the card absorbs pointer events, the console
/// behind it stays live.
class _PinnedCheat extends StatelessWidget {
  const _PinnedCheat({required this.sheet, required this.onUnpin});
  final _CheatSheet sheet;
  final VoidCallback onUnpin;

  @override
  Widget build(BuildContext context) {
    return Positioned(
      right: 24,
      bottom: 24,
      // A transparent Material so Text in the overlay inherits proper styling
      // (without one, it falls back to the yellow-underlined debug style).
      child: Material(
        type: MaterialType.transparency,
        child: Transform.scale(
          scale: 1.08,
          alignment: Alignment.bottomRight,
          child: _CheatCard(sheet: sheet, pinned: true, onPin: onUnpin),
        ),
      ),
    );
  }
}

/// A fully-readable printed manila reference card. The pin floats a copy in the
/// bottom-right corner; a filled pin marks the one currently floating.
class _CheatCard extends StatelessWidget {
  const _CheatCard({
    required this.sheet,
    required this.pinned,
    required this.onPin,
  });
  final _CheatSheet sheet;
  final bool pinned;
  final VoidCallback onPin;

  @override
  Widget build(BuildContext context) {
    final accent = _manilaAccent(sheet.kind);
    return Container(
      width: 348,
      padding: const EdgeInsets.fromLTRB(16, 11, 14, 13),
      decoration: BoxDecoration(
        color: _cheatPaper,
        borderRadius: BorderRadius.circular(3),
        boxShadow: const [
          BoxShadow(color: Color(0x55000000), blurRadius: 9, offset: Offset(2, 5)),
        ],
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              Expanded(
                child: Text.rich(
                  TextSpan(children: [
                    TextSpan(
                      text: 'MIX TIP:  ',
                      style: TextStyle(color: accent),
                    ),
                    TextSpan(
                      text: sheet.title.replaceAll('\n', ' ').toUpperCase(),
                      style: const TextStyle(color: _cheatPaperInk),
                    ),
                  ]),
                  style: const TextStyle(
                    fontSize: 12.5,
                    fontWeight: FontWeight.w800,
                    letterSpacing: 1.1,
                  ),
                ),
              ),
              const SizedBox(width: 8),
              MouseRegion(
                cursor: SystemMouseCursors.click,
                child: GestureDetector(
                  onTap: onPin,
                  child: Icon(
                    pinned ? Icons.push_pin : Icons.push_pin_outlined,
                    size: 15,
                    color: pinned
                        ? accent
                        : _cheatPaperInk.withValues(alpha: 0.45),
                  ),
                ),
              ),
            ],
          ),
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 7),
            child: Container(
              height: 1,
              color: _cheatPaperInk.withValues(alpha: 0.14),
            ),
          ),
          switch (sheet.kind) {
            _CheatKind.character => const _CharCompact(),
            _CheatKind.ranges => const _RangesCompact(),
            _CheatKind.vocal => const _VocalCompact(),
          },
        ],
      ),
    );
  }
}

/// Compact (manila) Frequency Character table for the inline card.
class _CharCompact extends StatelessWidget {
  const _CharCompact();

  @override
  Widget build(BuildContext context) {
    TextStyle cell(Color c, {bool bold = false}) => TextStyle(
        color: c, fontSize: 10.5, height: 1.0, fontWeight: bold ? FontWeight.w700 : FontWeight.w500);
    Widget head(String t) => Text(t,
        style: const TextStyle(
            color: _cheatPaperDim,
            fontSize: 8,
            fontWeight: FontWeight.w700,
            letterSpacing: 0.4));
    return Table(
      columnWidths: const {
        0: FixedColumnWidth(58),
        1: FlexColumnWidth(),
        2: FlexColumnWidth(),
        3: FlexColumnWidth(),
      },
      defaultVerticalAlignment: TableCellVerticalAlignment.middle,
      children: [
        TableRow(children: [
          _cheatPad(head('FREQ')),
          _cheatPad(head('TOO MUCH')),
          _cheatPad(head('OK')),
          _cheatPad(head('TOO LITTLE')),
        ]),
        for (final r in _charRows)
          TableRow(children: [
            _cheatPad(Text(r.band,
                style: const TextStyle(
                    color: _cheatPaperDim, fontSize: 9.5, fontWeight: FontWeight.w600))),
            _cheatPad(Text(r.much, style: cell(_cutInk))),
            _cheatPad(Text(r.bal, style: cell(_balInk, bold: true))),
            _cheatPad(Text(r.lack, style: cell(_lackInk))),
          ]),
      ],
    );
  }
}

/// Compact (manila) Frequency Ranges — one line per band plus a one-line hint.
class _RangesCompact extends StatelessWidget {
  const _RangesCompact();

  @override
  Widget build(BuildContext context) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        for (final r in _rangeRows)
          Padding(
            padding: const EdgeInsets.only(bottom: 7),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    Text(r.band,
                        style: TextStyle(
                            color: r.danger ? _cutInk : _cheatPaperInk,
                            fontSize: 11,
                            fontWeight: FontWeight.w700)),
                    const SizedBox(width: 6),
                    Text(r.hz,
                        style: const TextStyle(
                            color: _cheatPaperDim, fontSize: 9.5)),
                    const Spacer(),
                    Text(r.action,
                        style: TextStyle(
                            color: r.action == 'Boost'
                                ? _balInk
                                : (r.danger ? _cutInk : _lackInk),
                            fontSize: 9.5,
                            fontWeight: FontWeight.w700)),
                  ],
                ),
                const SizedBox(height: 1),
                Text(r.lives,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                        color: _cheatPaperDim, fontSize: 9.5, height: 1.15)),
              ],
            ),
          ),
      ],
    );
  }
}

/// Compact (manila) Vocal EQ — the band map plus the rules of thumb.
class _VocalCompact extends StatelessWidget {
  const _VocalCompact();

  @override
  Widget build(BuildContext context) {
    Widget head(String t) => Text(t,
        style: const TextStyle(
            color: _cheatPaperDim,
            fontSize: 8,
            fontWeight: FontWeight.w700,
            letterSpacing: 0.4));
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Table(
          columnWidths: const {
            0: FixedColumnWidth(50),
            1: FlexColumnWidth(1.1),
            2: FlexColumnWidth(1.25),
          },
          defaultVerticalAlignment: TableCellVerticalAlignment.middle,
          children: [
            TableRow(children: [
              _cheatPad(head('FREQ')),
              _cheatPad(head('CHARACTER')),
              _cheatPad(head('MOVE')),
            ]),
            for (final v in _vocalRows)
              TableRow(children: [
                _cheatPad(Text(v.hz,
                    style: const TextStyle(
                        color: _cheatPaperInk,
                        fontSize: 9.5,
                        fontWeight: FontWeight.w700))),
                _cheatPad(Text(v.character,
                    style: const TextStyle(
                        color: _cheatPaperDim, fontSize: 9.5, height: 1.1))),
                _cheatPad(Text(v.move,
                    style: TextStyle(
                        color: _manilaTone(v.tone),
                        fontSize: 9.5,
                        height: 1.1,
                        fontWeight: FontWeight.w600))),
              ]),
          ],
        ),
        const SizedBox(height: 9),
        const Text('RULES OF THUMB',
            style: TextStyle(
                color: _cheatPaperDim,
                fontSize: 8,
                fontWeight: FontWeight.w700,
                letterSpacing: 1.0)),
        const SizedBox(height: 5),
        for (final rule in _vocalRules)
          Padding(
            padding: const EdgeInsets.only(bottom: 4),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Container(
                  width: 4,
                  height: 4,
                  margin: const EdgeInsets.only(top: 4, right: 6),
                  decoration:
                      const BoxDecoration(color: _cutInk, shape: BoxShape.circle),
                ),
                Expanded(
                  child: Text(rule,
                      style: const TextStyle(
                          color: _cheatPaperInk, fontSize: 9.5, height: 1.25)),
                ),
              ],
            ),
          ),
      ],
    );
  }
}

// ---- LCD value formatters (shown on hover / while turning a control) --------

/// Bipolar shelf/peak amount (-1..1) as a ±dB string (±15 dB range).
String _fmtDb(double v) {
  final db = v * 15;
  final s = (db >= 0 ? '+' : '') + db.toStringAsFixed(1);
  return '$s dB';
}

/// Unipolar amount (0..1) as a percentage.
String _fmtPct(double v) => '${(v.clamp(0, 1) * 100).round()}%';

// DELAY repeat time <-> a 0..1 knob position, log-mapped so short slap times get
// fine resolution. Range is MixerState.delayMinS .. delayMaxS.
double _delayPosFromSeconds(double s) {
  final lo = MixerState.delayMinS, hi = MixerState.delayMaxS;
  return math.log(s.clamp(lo, hi) / lo) / math.log(hi / lo);
}

double _delaySecondsFromPos(double pos) {
  final lo = MixerState.delayMinS, hi = MixerState.delayMaxS;
  return lo * math.pow(hi / lo, pos.clamp(0.0, 1.0)).toDouble();
}

/// Delay time as ms below a second, else seconds (e.g. "380 ms", "1.20 s").
String _fmtDelayTime(double seconds) => seconds < 1.0
    ? '${(seconds * 1000).round()} ms'
    : '${seconds.toStringAsFixed(2)} s';

/// Delay time plus the tempo whose quarter-note equals it, e.g.
/// "380 ms · 158 BPM" — so you can dial the delay to the track.
String _fmtDelayTimeBpm(double seconds) =>
    '${_fmtDelayTime(seconds)}  ·  ${(60.0 / seconds).round()} BPM';

/// Mid-sweep position (0..1) as a frequency: 100 ← 600 (centre) → 8 k, log on
/// each half (mirrors the engine's `mid_hz`).
String _fmtFreq(double v) {
  final c = v.clamp(0.0, 1.0);
  final hz = c <= 0.5
      ? 100 *
            math.pow(6, c / 0.5) // 100 → 600
      : 600 * math.pow(8000 / 600, (c - 0.5) / 0.5); // 600 → 8000
  return hz >= 1000
      ? '${(hz / 1000).toStringAsFixed(hz >= 9500 ? 0 : 1)} kHz'
      : '${hz.round()} Hz';
}

String _fmtHz(double hz) => hz >= 1000
    ? '${(hz / 1000).toStringAsFixed(hz >= 9500 ? 0 : 1)} kHz'
    : '${hz.round()} Hz';

// Shelf-corner readouts for the sweepable low/high shelves.
String _fmtLoHz(double v) => _fmtHz(loShelfHz(v));
String _fmtHiHz(double v) => _fmtHz(hiShelfHz(v));

// VERB voice display tables — mirror the engine's voice zones so the label and
// LCD name the voice the knob currently selects, with its (fixed) decay time.
const List<String> _roomVoiceNames = ['BOOTH', 'STUDIO', 'CHAMBER'];
const List<double> _roomVoiceRt60 = [0.4, 0.8, 1.6];
const List<String> _vocalVoiceNames = ['PLATE', 'HALL', 'TEXTURE'];
const List<double> _vocalVoiceRt60 = [1.5, 2.5, 7.0];

/// Which voice the knob selects (zone boundaries mirror the engine's Z1/Z2).
int _verbVoiceIndex(double v) => v < 0.40 ? 0 : (v < 0.72 ? 1 : 2);

/// Position within the current voice's zone (0..1) — mirrors the engine's
/// `voice_zone`, so the LCD shows the mix of the voice actually in play.
double _verbZonePos(double v) {
  final c = v.clamp(0.0, 1.0);
  if (c < 0.40) return c / 0.40;
  if (c < 0.72) return (c - 0.40) / (0.72 - 0.40);
  return (c - 0.72) / (1.0 - 0.72);
}

String _fmtDecay(double s) => '${s.toStringAsFixed(1)}s';

/// Pan / balance (-1..1) as CENTRE / L nn / R nn.
String _fmtPan(double v) {
  if (v.abs() < 0.02) return 'CENTRE';
  final amt = (v.abs() * 100).round();
  return v < 0 ? 'L $amt' : 'R $amt';
}

/// A silk-screen bracket spanning the two MID knobs (frequency + amount),
/// grouping them as one control with a small centre nub, like the unit.
/// A slight brushed-metal texture: fine horizontal hairlines across the gold
/// plate. Alternating faint light/dark lines with a seeded random alpha give an
/// irregular "brushed" streak rather than flat banding. Painted once (static),
/// so it never repaints.
class _BrushedMetalPainter extends CustomPainter {
  const _BrushedMetalPainter();

  @override
  void paint(Canvas canvas, Size size) {
    final rnd = math.Random(7);
    final paint = Paint()..strokeWidth = 1.0;
    for (double y = 0; y < size.height; y += 1.2) {
      final light = rnd.nextBool();
      final a = 0.012 + rnd.nextDouble() * 0.04;
      paint.color = (light ? Colors.white : Colors.black).withValues(alpha: a);
      canvas.drawLine(Offset(0, y), Offset(size.width, y), paint);
    }
  }

  @override
  bool shouldRepaint(_BrushedMetalPainter old) => false;
}

class _MidBracketPainter extends CustomPainter {
  _MidBracketPainter(this.enabled);

  final bool enabled;

  @override
  void paint(Canvas canvas, Size size) {
    final p = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.2
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round
      ..color = Console.screenprint.withValues(alpha: enabled ? 0.55 : 0.25);
    const armX = 10.0; // toward the knobs (right)
    const spineX = 5.0;
    const yTop = 14.0; // top knob centre
    final yBot = size.height - 14.0; // bottom knob centre
    final yMid = size.height / 2;
    canvas.drawPath(
      Path()
        ..moveTo(armX, yTop)
        ..lineTo(spineX, yTop)
        ..lineTo(spineX, yBot)
        ..lineTo(armX, yBot),
      p,
    );
    canvas.drawLine(Offset(spineX, yMid), Offset(1.5, yMid), p);
  }

  @override
  bool shouldRepaint(_MidBracketPainter old) => old.enabled != enabled;
}

/// The shared DELAY repeat-time knob (global to the bus) with tap tempo: tap it
/// 4+ times and the average interval between taps sets the time. Dragging
/// rotates it as usual; a quick tap (no drag) is a tempo tap.
class _DelayTimeKnob extends StatefulWidget {
  const _DelayTimeKnob({
    required this.mix,
    required this.strip,
    required this.enabled,
    required this.onReadout,
  });
  final MixerState mix;
  final Strip strip;
  final bool enabled;
  final void Function(String? text) onReadout;

  @override
  State<_DelayTimeKnob> createState() => _DelayTimeKnobState();
}

class _DelayTimeKnobState extends State<_DelayTimeKnob> {
  // Recent tap timestamps; a gap over 2 s starts a fresh count.
  final List<DateTime> _taps = [];

  void _onTap() {
    if (!widget.enabled) return;
    final now = DateTime.now();
    if (_taps.isNotEmpty &&
        now.difference(_taps.last) > const Duration(seconds: 2)) {
      _taps.clear();
    }
    _taps.add(now);
    if (_taps.length > 8) _taps.removeAt(0);
    if (_taps.length >= 4) {
      var ms = 0;
      for (var i = 1; i < _taps.length; i++) {
        ms += _taps[i].difference(_taps[i - 1]).inMilliseconds;
      }
      widget.mix.setDelayTime(widget.strip, ms / (_taps.length - 1) / 1000.0);
      widget.onReadout('TAP  ${_fmtDelayTimeBpm(widget.strip.delayTimeS)}');
    } else {
      widget.onReadout('TAP  ${4 - _taps.length} more');
    }
    setState(() {}); // reflect the new angle immediately after a tap-tempo set
  }

  @override
  Widget build(BuildContext context) {
    final mix = widget.mix;
    final pos = _delayPosFromSeconds(widget.strip.delayTimeS);
    String line(double p) => 'TIME  ${_fmtDelayTimeBpm(_delaySecondsFromPos(p))}';
    Widget knob = RotaryKnob(
      value: pos,
      bipolar: false,
      color: _ledBlue,
      size: 28,
      enabled: widget.enabled,
      onChanged: (p) {
        mix.setDelayTime(widget.strip, _delaySecondsFromPos(p));
        if (widget.enabled) widget.onReadout(line(p));
      },
    );
    if (widget.enabled) {
      knob = MouseRegion(
        onEnter: (_) => widget.onReadout(line(pos)),
        onExit: (_) => widget.onReadout(null),
        child: knob,
      );
    }
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        // A quick tap (no drag) hits onTap for tap tempo; a drag is claimed by
        // the knob's own pan recognizer, so rotation still works.
        GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: _onTap,
          child: knob,
        ),
        const SizedBox(height: 2),
        const ScreenLabel('TIME'),
      ],
    );
  }
}

/// The per-strip DELAY knob, modeled on [_VerbControl] (the plate): turning it
/// cycles the three characters as zones — SLAP (0..⅓) / ECHO (⅓..⅔) /
/// AMBIENT (⅔..1) — and sets the send amount within the current zone, so no
/// separate selector row is needed. Composes the knob position from this
/// strip's [Strip.delayMode] + [Strip.delaySend] and decomposes on change.
class _DelayControl extends StatelessWidget {
  const _DelayControl({
    required this.mix,
    required this.strip,
    required this.enabled,
    required this.onReadout,
    this.width = 46,
  });
  final MixerState mix;
  final Strip strip;
  final bool enabled;
  final void Function(String? text) onReadout;
  final double width;

  static const List<String> _modeNames = ['SLAP', 'ECHO', 'AMB'];
  static const List<String> _modeFull = ['SLAPBACK', 'ECHO', 'AMBIENT'];

  @override
  Widget build(BuildContext context) {
    // Three equal zones; send is the position within the current mode's zone.
    final dial = ((strip.delayMode + strip.delaySend) / 3).clamp(0.0, 1.0);

    String line(int mode, double send) =>
        'DELAY  ${_modeFull[mode]}  ${(send * 100).round()}%';

    Widget knob = RotaryKnob(
      value: dial,
      color: _ledBlue,
      size: 28,
      enabled: enabled,
      onChanged: (v) {
        final x = v.clamp(0.0, 1.0) * 3;
        var mode = x.floor();
        if (mode > 2) mode = 2;
        final send = (x - mode).clamp(0.0, 1.0);
        if (mode != strip.delayMode) mix.setDelayMode(strip, mode);
        mix.setDelaySend(strip, send);
        if (enabled) onReadout(line(mode, send));
      },
    );
    if (enabled) {
      knob = MouseRegion(
        onEnter: (_) => onReadout(line(strip.delayMode, strip.delaySend)),
        onExit: (_) => onReadout(null),
        child: knob,
      );
    }

    return Column(
      children: [
        SizedBox(width: width, child: Center(child: knob)),
        const SizedBox(height: 2),
        ScreenLabel(_modeNames[strip.delayMode]),
      ],
    );
  }
}

/// The short horizontal line joining an EQ band's gain and frequency knobs in
/// SUPER, so the pair reads as one band (same muted ink as the mid bracket).
class _TiePainter extends CustomPainter {
  _TiePainter(this.enabled);

  final bool enabled;

  @override
  void paint(Canvas canvas, Size size) {
    final c = Console.screenprint.withValues(alpha: enabled ? 0.55 : 0.25);
    final y = size.height / 2;
    final line = Paint()
      ..color = c
      ..strokeWidth = 1.2
      ..strokeCap = StrokeCap.round;
    canvas.drawLine(Offset(3, y), Offset(size.width - 3, y), line);
    final dot = Paint()..color = c;
    canvas.drawCircle(Offset(2.5, y), 1.8, dot);
    canvas.drawCircle(Offset(size.width - 2.5, y), 1.8, dot);
  }

  @override
  bool shouldRepaint(_TiePainter old) => old.enabled != enabled;
}

/// The green backlit LCD: song name over a big time readout, like the unit.
class _LcdScreen extends StatelessWidget {
  const _LcdScreen({
    required this.name,
    required this.positionMs,
    required this.durationMs,
    required this.nowPlaying,
    required this.readout,
    required this.note,
  });

  final String name;
  final ValueListenable<double> positionMs;
  final double durationMs;
  final String? nowPlaying;
  final ValueListenable<String?> readout;
  final String? note;

  // Blue backlit STN LCD: pale cyan panel (radial vignette) with dark ink text.
  static const _lcdCenter = Color(0xFFBFE4F2);
  static const _lcdEdge = Color(0xFF83BFD9);
  static const _ink = Color(0xFF0B2233);
  static const _inkDim = Color(0xFF3C5A6E);
  static const _mono = 'Menlo';

  String _fmt(double ms) {
    final d = Duration(milliseconds: ms.round());
    String two(int n) => n.toString().padLeft(2, '0');
    return '${two(d.inHours)}h${two(d.inMinutes % 60)}m${two(d.inSeconds % 60)}s';
  }

  /// Split a readout like "MID NARROW  +3.0 dB" into its name and value halves
  /// (readouts join the two with a double space). No value part → all label.
  static (String, String) _splitReadout(String s) {
    final i = s.indexOf('  ');
    if (i < 0) return (s.toUpperCase(), '');
    return (s.substring(0, i).trim().toUpperCase(), s.substring(i).trim());
  }

  @override
  Widget build(BuildContext context) {
    // Just the cyan STN screen now — the glossy black surround is provided by the
    // mixer's gloss-black top section, which also holds the transport.
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(5),
        gradient: const RadialGradient(
          center: Alignment.center,
          radius: 0.95,
          colors: [_lcdCenter, _lcdEdge],
        ),
        border: Border.all(color: Colors.black, width: 2),
        boxShadow: const [
          BoxShadow(
            color: Color(0xAA000000),
            blurRadius: 4,
            offset: Offset(0, 1),
          ),
        ],
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          // Transport status. The live control value lives in its own large
          // readout zone below now, so knob/LED previews read big.
          Row(
            children: [
              const Icon(Icons.play_arrow, size: 11, color: _inkDim),
              const SizedBox(width: 4),
              Expanded(
                child: Text(
                  (nowPlaying ?? 'READY').toUpperCase(),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    fontFamily: _mono,
                    color: _inkDim,
                    fontSize: 10,
                    letterSpacing: 1,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 4),
          Text(
            name,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: const TextStyle(
              fontFamily: _mono,
              color: _ink,
              fontSize: 13,
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 4),
          ValueListenableBuilder<double>(
            valueListenable: positionMs,
            builder: (context, pos, _) => FittedBox(
              fit: BoxFit.scaleDown,
              alignment: Alignment.centerLeft,
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.end,
                children: [
                  Text(
                    _fmt(pos),
                    style: const TextStyle(
                      fontFamily: _mono,
                      color: _ink,
                      fontSize: 21,
                      fontWeight: FontWeight.w700,
                      height: 1,
                    ),
                  ),
                  const SizedBox(width: 6),
                  Padding(
                    padding: const EdgeInsets.only(bottom: 3),
                    child: Text(
                      '/ ${_fmt(durationMs)}',
                      style: const TextStyle(
                        fontFamily: _mono,
                        color: _inkDim,
                        fontSize: 10,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
          const SizedBox(height: 8),
          Container(height: 1, color: _inkDim.withValues(alpha: 0.35)),
          const SizedBox(height: 6),
          // Prominent readout zone: the live control's name (hint line) and its
          // value, shown large. Reserved height so the panel never jumps.
          SizedBox(
            height: 38,
            child: ValueListenableBuilder<String?>(
              valueListenable: readout,
              builder: (context, value, _) {
                if (value == null) {
                  return const Align(
                    alignment: Alignment.centerLeft,
                    child: Text(
                      '— hover or turn a control —',
                      style: TextStyle(
                        fontFamily: _mono,
                        color: _inkDim,
                        fontSize: 10,
                        letterSpacing: 1,
                      ),
                    ),
                  );
                }
                final (label, detail) = _splitReadout(value);
                return Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    Text(
                      label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontFamily: _mono,
                        color: _inkDim,
                        fontSize: 10,
                        letterSpacing: 1.5,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (detail.isNotEmpty)
                      Text(
                        detail,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          fontFamily: _mono,
                          color: _ink,
                          fontSize: 20,
                          fontWeight: FontWeight.w700,
                          height: 1.1,
                        ),
                      ),
                  ],
                );
              },
            ),
          ),
          if (note != null) ...[
            const SizedBox(height: 4),
            Text(
              note!,
              style: const TextStyle(
                fontFamily: _mono,
                color: Color(0xFF9A5B00),
                fontSize: 9,
                letterSpacing: 1,
              ),
            ),
          ],
        ],
      ),
    );
  }
}

/// A segmented MAIN level meter (green → amber → red), driven by the engine's
/// real output level plus a peak hold.
class _LedMeter extends StatelessWidget {
  const _LedMeter({required this.meter, this.width = 26, this.segments = 18});

  /// (level, peakHold), each 0..1.
  final ValueListenable<(double, double)> meter;
  final double width;
  final int segments;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: width,
      child: ValueListenableBuilder<(double, double)>(
        valueListenable: meter,
        builder: (context, v, _) => CustomPaint(
          size: Size.infinite,
          painter: _MeterPainter(level: v.$1, peak: v.$2, segments: segments),
        ),
      ),
    );
  }
}

class _MeterPainter extends CustomPainter {
  _MeterPainter({
    required this.level,
    required this.peak,
    required this.segments,
  });

  final double level;
  final double peak;
  final int segments;

  @override
  void paint(Canvas canvas, Size size) {
    const gap = 2.0;
    final segH = (size.height - gap * (segments - 1)) / segments;
    final litCount = (level * segments).round();
    final peakIdx = (peak * segments).round();
    for (var i = 0; i < segments; i++) {
      final top = size.height - (i + 1) * segH - i * gap;
      final rect = RRect.fromRectAndRadius(
        Rect.fromLTWH(0, top, size.width, segH),
        const Radius.circular(1.5),
      );
      final frac = i / (segments - 1); // 0 bottom … 1 top
      final color = frac > 0.85
          ? Console.red
          : (frac > 0.6 ? const Color(0xFFE0A82E) : Console.soloLed);
      final lit = i < litCount || i == peakIdx - 1;
      canvas.drawRRect(
        rect,
        Paint()..color = lit ? color : color.withValues(alpha: 0.12),
      );
      if (lit) {
        canvas.drawRRect(
          rect,
          Paint()
            ..color = color.withValues(alpha: 0.5)
            ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 2),
        );
      }
    }
  }

  @override
  bool shouldRepaint(_MeterPainter old) =>
      old.level != level || old.peak != peak;
}
