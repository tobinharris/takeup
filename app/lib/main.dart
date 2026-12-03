import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'app_settings.dart';
import 'mixer/console_page.dart';
import 'src/rust/api/device.dart';
import 'src/rust/api/rename.dart';
import 'src/rust/api/scan.dart';
import 'src/rust/api/settings.dart';
import 'src/rust/frb_generated.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  runApp(const TascamApp());
}

/// How the song list is ordered.
enum _SortMode {
  recent('Most recent'),
  name('Name (A–Z)'),
  status('Needs attention');

  const _SortMode(this.label);
  final String label;
}

/// "Needs attention" first: unresolved states float above tidy ones.
int _statusRank(SongStatusDto s) => switch (s) {
      SongStatusDto_Ambiguous() => 0,
      SongStatusDto_Dual() => 1,
      SongStatusDto_NeedsRename() => 2,
      SongStatusDto_Empty() => 3,
      SongStatusDto_Ok() => 4,
    };

/// Compact "worked on" label from a Unix-seconds mtime (0 = unknown).
String _relativeTime(int unixSeconds) {
  if (unixSeconds <= 0) return 'date unknown';
  final then = DateTime.fromMillisecondsSinceEpoch(unixSeconds * 1000);
  final d = DateTime.now().difference(then);
  if (d.inDays >= 365) return '${d.inDays ~/ 365}y ago';
  if (d.inDays >= 30) return '${d.inDays ~/ 30}mo ago';
  if (d.inDays >= 1) return '${d.inDays}d ago';
  if (d.inHours >= 1) return '${d.inHours}h ago';
  if (d.inMinutes >= 1) return '${d.inMinutes}m ago';
  return 'just now';
}

const List<String> _monthAbbr = [
  'Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', //
  'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'
];

/// An absolute record-date label from a timestamp folder name
/// (`YYYY-MM-DD_HH-MM-SS`, as Tapelet names its sessions), e.g.
/// "15 Jan 2025, 16:25". Null if the basename isn't such a timestamp.
String? _folderRecordLabel(String folder) {
  final base = folder.split('/').where((p) => p.isNotEmpty).last;
  final m = RegExp(r'^(\d{4})-(\d{2})-(\d{2})_(\d{2})-(\d{2})')
      .firstMatch(base);
  if (m == null) return null;
  final mon = int.parse(m.group(2)!);
  if (mon < 1 || mon > 12) return null;
  final day = int.parse(m.group(3)!);
  return '$day ${_monthAbbr[mon - 1]} ${m.group(1)}, ${m.group(4)}:${m.group(5)}';
}

/// Song length as `m:ss` (or `h:mm:ss` past an hour), or null when unknown
/// (0 = no recorded track / unreadable header).
String? _formatDuration(double secs) {
  if (secs <= 0 || !secs.isFinite) return null;
  final total = secs.round();
  final h = total ~/ 3600;
  final m = (total % 3600) ~/ 60;
  final s = total % 60;
  final ss = s.toString().padLeft(2, '0');
  if (h > 0) return '$h:${m.toString().padLeft(2, '0')}:$ss';
  return '$m:$ss';
}

/// The Model 12/16/24 only displays songs whose folder name it could have
/// produced itself — names up to 11 characters. Longer names (which the device
/// can't type on its RENAME screen) are silently skipped by the device's song
/// scanner, so a perfectly valid rename on the computer makes the song vanish
/// on the hardware. We don't block it (the filesystem is happy), but we warn.
const int kDeviceNameMaxLen = 11;

/// Length as the device counts it (characters, not UTF-16 code units).
int deviceNameLen(String s) => s.trim().runes.length;

/// True when a name would be hidden on the device for being too long.
bool nameTooLongForDevice(String s) => deviceNameLen(s) > kDeviceNameMaxLen;

/// Muted amber — a caution ("heads-up"), distinct from the error/attention
/// reds and oranges used by [_StatusWarning].
const Color _cautionColor = Color(0xFFB8860B);

class TascamApp extends StatelessWidget {
  const TascamApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Takeup',
      debugShowCheckedModeBanner: false,
      // `.AppleSystemUIFont` resolves to San Francisco (the macOS system UI
      // font), so our type matches native apps instead of Flutter's bundled
      // Roboto (which reads a touch bigger/heavier).
      //
      // Dark-only: the console is a hand-painted dark panel, so a light app
      // chrome around it just looks broken. Force dark regardless of the system
      // Appearance setting.
      themeMode: ThemeMode.dark,
      theme: ThemeData(
        colorSchemeSeed: const Color(0xFF3A6EA5),
        brightness: Brightness.dark,
        useMaterial3: true,
        fontFamily: '.AppleSystemUIFont',
      ),
      darkTheme: ThemeData(
        colorSchemeSeed: const Color(0xFF3A6EA5),
        brightness: Brightness.dark,
        useMaterial3: true,
        fontFamily: '.AppleSystemUIFont',
      ),
      home: const SongBrowser(),
    );
  }
}

class SongBrowser extends StatefulWidget {
  const SongBrowser({super.key});

  @override
  State<SongBrowser> createState() => _SongBrowserState();
}

class _SongBrowserState extends State<SongBrowser> {
  final _rootController = TextEditingController(text: '/Volumes/TASCAM_M/MTR');
  final _searchController = TextEditingController();
  Future<List<SongDto>>? _future;
  bool _canUndo = false;
  bool _canRedo = false;
  String _query = '';
  _SortMode _sort = _SortMode.recent;
  SongDto? _selected; // the song open in the detail pane
  // Stable identity for the open console, set when a song is explicitly opened.
  // It is NOT the live folder: a rename changes _selected.folder but keeps this
  // key, so the console updates in place (adopts the new path) instead of being
  // torn down and reloaded. Picking a different song resets it.
  String? _openKey;
  bool _cardOnline = false;
  int? _songCount;
  List<SongDto> _songs = const []; // latest scan, for New-song templating
  Timer? _cardWatch;
  bool _autoColorLabels = true; // per-card: tint strip labels by instrument (default on)

  // Device switcher: every known recorder currently connected, and the one open.
  List<DeviceInfoDto> _devices = const [];
  DeviceInfoDto? _device;
  String? _preferredRoot; // last-opened songs root, to re-select on launch

  @override
  void initState() {
    super.initState();
    _startup();
    // Poll so the switcher + online indicator follow devices being plugged in
    // or removed (and the card going offline).
    _cardWatch = Timer.periodic(const Duration(seconds: 3), (_) {
      _refreshCardStatus();
      _refreshDevices();
    });
  }

  /// Load the last-used device, detect what's connected, and open one.
  Future<void> _startup() async {
    _preferredRoot = await loadLastSongsRoot();
    await _refreshDevices();
    _refreshCardStatus();
    _loadCardSettings();
    _scan();
  }

  /// Re-detect connected devices. Keeps the current selection if it's still
  /// present; otherwise auto-selects the last-used device, else the first found.
  Future<void> _refreshDevices() async {
    List<DeviceInfoDto> list;
    try {
      list = await listDevices();
    } catch (_) {
      return; // leave the current state; try again on the next poll
    }
    if (!mounted) return;
    setState(() => _devices = list);

    final cur = _device;
    final stillPresent =
        cur != null && list.any((d) => d.songsRoot == cur.songsRoot);
    if (stillPresent) return;

    DeviceInfoDto? pick;
    if (_preferredRoot != null) {
      for (final d in list) {
        if (d.songsRoot == _preferredRoot) {
          pick = d;
          break;
        }
      }
    }
    pick ??= list.isEmpty ? null : list.first;
    if (pick != null) {
      _selectDevice(pick);
    } else if (cur != null) {
      setState(() => _device = null);
    }
  }

  /// Open a device: point the scanner at its songs root, remember it, re-scan.
  void _selectDevice(DeviceInfoDto d) {
    if (_device?.songsRoot == d.songsRoot) return;
    setState(() {
      _device = d;
      _rootController.text = d.songsRoot;
      _selected = null; // close any open console from the previous device
    });
    _preferredRoot = d.songsRoot;
    saveLastSongsRoot(d.songsRoot);
    _loadCardSettings();
    _refreshCardStatus();
    _scan();
  }

  String get _cardPath => _rootController.text.trim();
  bool get _hasCardFolder => _cardPath.isNotEmpty;

  /// The open device wears the light OP-1 Field skin (matches its console and
  /// the light header). Drives the song list's light mode.
  bool get _isOp1 => _device?.themeId == 'op1f';

  void _refreshCardStatus() {
    final online = _hasCardFolder && Directory(_cardPath).existsSync();
    if (online != _cardOnline && mounted) {
      setState(() => _cardOnline = online);
    }
  }

  /// Load the current card's saved preferences (e.g. auto-colour labels).
  Future<void> _loadCardSettings() async {
    final s = await loadCardSettings(_cardPath);
    if (mounted) setState(() => _autoColorLabels = s.autoColorLabels);
  }

  void _scan() {
    _refreshCardStatus();
    final f = scanSongs(root: _cardPath);
    setState(() {
      _future = f;
    });
    f.then((list) {
      if (mounted) {
        setState(() {
          _songCount = list.length;
          final prev = _songs;
          _songs = list;
          // Keep the open console pointed at the live SongDto. Normally the
          // folder is unchanged, so we just refresh by folder match. After a
          // rename/undo/redo the open song's folder moved: exactly one folder
          // vanishes and one appears, so adopt that single new folder. _openKey
          // stays put, so the console adopts the new path without reloading.
          final sel = _selected;
          if (sel != null) {
            SongDto? match;
            for (final s in list) {
              if (s.folder == sel.folder) {
                match = s;
                break;
              }
            }
            if (match == null) {
              final before = prev.map((s) => s.folder).toSet();
              final appeared =
                  list.where((s) => !before.contains(s.folder)).toList();
              if (appeared.length == 1) match = appeared.first;
            }
            if (match != null && match.folder != sel.folder) _selected = match;
          }
        });
      }
    }).catchError((_) {
      if (mounted) setState(() => _songCount = null);
    });
  }

  /// Create a new, empty song on the card (e.g. "References") by cloning an
  /// existing song's song.sys + an empty track template. Reversible via ⌘Z.
  Future<void> _createSong() async {
    if (!_cardOnline) {
      _showError('Insert the card first.');
      return;
    }
    // Cloning needs an existing song to copy song.sys + an empty slot from.
    final templates = [
      ?_selected,
      ..._songs,
    ].where((s) => s.status is! SongStatusDto_Ambiguous).toList();
    if (templates.isEmpty) {
      _showError('Create needs an existing song on the card to clone from.');
      return;
    }

    final nameCtrl = TextEditingController(text: 'References');
    final existing = _songs.map((s) => s.name.toLowerCase()).toSet();
    String? liveError() {
      final n = nameCtrl.text.trim();
      if (n.isEmpty) return 'Enter a name';
      if (n.characters.length > 11) {
        return 'Max 11 characters — the Model 12 hides longer names';
      }
      if (existing.contains(n.toLowerCase())) {
        return 'A song called "$n" already exists';
      }
      return null;
    }

    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setLocal) {
          final err = liveError();
          return AlertDialog(
            title: const Text('New song'),
            content: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text(
                    'Creates an empty song the Model 12 can open, cloned from '
                    'an existing song on the card.'),
                const SizedBox(height: 12),
                TextField(
                  controller: nameCtrl,
                  autofocus: true,
                  onChanged: (_) => setLocal(() {}),
                  onSubmitted: (_) {
                    if (liveError() == null) Navigator.pop(ctx, true);
                  },
                  decoration: InputDecoration(
                    labelText: 'Song name',
                    errorText: err,
                    counterText: '${nameCtrl.text.characters.length}/11',
                  ),
                ),
              ],
            ),
            actions: [
              TextButton(
                  onPressed: () => Navigator.pop(ctx, false),
                  child: const Text('Cancel')),
              FilledButton(
                  onPressed: err == null ? () => Navigator.pop(ctx, true) : null,
                  child: const Text('Create')),
            ],
          );
        },
      ),
    );
    if (ok != true) return;

    final name = nameCtrl.text.trim();
    // Backstop validation in the core's own rules (illegal chars, etc.).
    final coreErr = await validateSongName(name: name);
    if (coreErr != null) {
      _showError(coreErr);
      return;
    }

    // Try each candidate template until one has an empty slot to clone; the
    // core validates before mutating, so a failed attempt changes nothing.
    String? created;
    Object? lastErr;
    for (final t in templates) {
      try {
        created = await applyCreateSong(
            mtr: _cardPath, name: name, templateSong: t.folder);
        break;
      } catch (e) {
        lastErr = e;
      }
    }
    if (created == null) {
      _showError('Could not create "$name": ${lastErr ?? 'no suitable template song'}');
      return;
    }
    _scan();
    await _refreshHistory();
    if (mounted) {
      _showToast('Created "$name"',
          action: SnackBarAction(label: 'Undo', onPressed: _undo));
    }
  }

  /// Settings sheet: set the SD card's MTR folder (the "volume") and its
  /// per-card preferences.
  Future<void> _openSettings() async {
    final field = TextEditingController(text: _rootController.text);
    bool autoColor = _autoColorLabels;
    final saved = await showDialog<bool>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setLocal) => AlertDialog(
          title: const Text('SD card settings'),
          content: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              const Text('Path to the card\'s MTR folder (where songs live). '
                  'On macOS this is usually under /Volumes.'),
              const SizedBox(height: 12),
              TextField(
                controller: field,
                autofocus: true,
                decoration: const InputDecoration(
                  labelText: 'MTR folder',
                  hintText: '/Volumes/TASCAM_M/MTR',
                  isDense: true,
                  border: OutlineInputBorder(),
                ),
                onSubmitted: (_) => Navigator.pop(ctx, true),
              ),
              const SizedBox(height: 8),
              CheckboxListTile(
                value: autoColor,
                onChanged: (v) => setLocal(() => autoColor = v ?? false),
                controlAffinity: ListTileControlAffinity.leading,
                contentPadding: EdgeInsets.zero,
                dense: true,
                title: const Text('Auto-colour track labels'),
                subtitle: const Text(
                    'Tint strip labels by instrument — guitars green, bass '
                    'blue, drums red, vocals gold, and so on.'),
              ),
            ],
          ),
          actions: [
            TextButton(
                onPressed: () => Navigator.pop(ctx, false),
                child: const Text('Cancel')),
            FilledButton(
                onPressed: () => Navigator.pop(ctx, true),
                child: const Text('Save & scan')),
          ],
        ),
      ),
    );
    if (saved == true) {
      _rootController.text = field.text.trim();
      setState(() => _autoColorLabels = autoColor);
      await saveCardSettings(_cardPath, CardSettings(autoColorLabels: autoColor));
      _scan();
    }
    field.dispose();
  }

  Future<void> _refreshHistory() async {
    final u = await canUndo();
    final r = await canRedo();
    if (mounted) setState(() => (_canUndo = u, _canRedo = r));
  }

  /// Show a transient toast. Floating and tucked over the 340px song-list pane
  /// (bottom-left) in the wide two-pane layout, so it clears the console's
  /// bottom-row controls — strip labels, move handles, and the master LOUDNESS
  /// knob — instead of a full-width bar covering them. In the narrow
  /// single-pane layout there's no side pane, so it's just modestly inset.
  void _showToast(String message, {SnackBarAction? action, Color? background}) {
    if (!mounted) return;
    final width = MediaQuery.of(context).size.width;
    final wide = width >= 720;
    // Right inset leaves a ~324px toast over the list pane (0..340) when wide.
    final rightInset = wide ? (width - 340).clamp(16.0, double.infinity) : 16.0;
    ScaffoldMessenger.of(context)
      ..clearSnackBars()
      ..showSnackBar(SnackBar(
        behavior: SnackBarBehavior.floating,
        margin: EdgeInsets.only(left: 16, right: rightInset, bottom: 12),
        content: Text(message),
        action: action,
        backgroundColor: background,
      ));
  }

  /// Called after a song is renamed: re-scan and refresh undo/redo state.
  Future<void> _onApplied(String message) async {
    _scan();
    await _refreshHistory();
    if (!mounted) return;
    _showToast(message, action: SnackBarAction(label: 'Undo', onPressed: _undo));
  }

  Future<void> _undo() async {
    try {
      final name = await undoRename();
      _scan();
      await _refreshHistory();
      if (mounted && name != null) _showToast('Reverted "$name"');
    } catch (e) {
      _showError('$e');
    }
  }

  Future<void> _redo() async {
    try {
      final name = await redoRename();
      _scan();
      await _refreshHistory();
      if (mounted && name != null) _showToast('Redid "$name"');
    } catch (e) {
      _showError('$e');
    }
  }

  void _showError(String message) {
    _showToast(message, background: Theme.of(context).colorScheme.error);
  }

  @override
  void dispose() {
    _cardWatch?.cancel();
    _rootController.dispose();
    _searchController.dispose();
    super.dispose();
  }

  /// Apply the current search filter and sort to a freshly scanned list.
  List<SongDto> _applyView(List<SongDto> songs) {
    final q = _query.trim().toLowerCase();
    final out = q.isEmpty
        ? List<SongDto>.of(songs)
        : songs.where((s) => s.name.toLowerCase().contains(q)).toList();
    out.sort(switch (_sort) {
      _SortMode.recent => (a, b) => b.mtime.compareTo(a.mtime),
      _SortMode.name => (a, b) =>
          a.name.toLowerCase().compareTo(b.name.toLowerCase()),
      _SortMode.status => (a, b) {
          final r = _statusRank(a.status).compareTo(_statusRank(b.status));
          return r != 0 ? r : b.mtime.compareTo(a.mtime);
        },
    });
    return out;
  }

  @override
  Widget build(BuildContext context) {
    return PlatformMenuBar(
      // Undo/Redo live in the native Edit menu now (⌘Z / ⇧⌘Z), freeing the
      // in-window toolbar space the AppBar used to take.
      menus: [
        PlatformMenu(
          label: 'Takeup',
          menus: const [
            PlatformProvidedMenuItem(type: PlatformProvidedMenuItemType.about),
            PlatformProvidedMenuItem(type: PlatformProvidedMenuItemType.quit),
          ],
        ),
        PlatformMenu(
          label: 'Edit',
          menus: [
            PlatformMenuItem(
              label: 'Undo',
              shortcut:
                  const SingleActivator(LogicalKeyboardKey.keyZ, meta: true),
              onSelected: _canUndo ? () { _undo(); } : null,
            ),
            PlatformMenuItem(
              label: 'Redo',
              shortcut: const SingleActivator(LogicalKeyboardKey.keyZ,
                  meta: true, shift: true),
              onSelected: _canRedo ? () { _redo(); } : null,
            ),
          ],
        ),
      ],
      child: Scaffold(
        body: Column(
        children: [
          _DeviceHeader(
            device: _device,
            devices: _devices,
            online: _cardOnline,
            cardPath: _cardPath,
            songCount: _cardOnline ? _songCount : null,
            onSettings: _openSettings,
            onSelectDevice: _selectDevice,
          ),
          const Divider(height: 1),
          Expanded(
            child: LayoutBuilder(
              builder: (context, c) {
                final wide = c.maxWidth >= 720;
                if (!wide) {
                  return _selected == null
                      ? _listPane()
                      : _detailPane(narrow: true);
                }
                return Row(
                  children: [
                    SizedBox(width: 340, child: _listPane()),
                    const VerticalDivider(width: 1),
                    Expanded(child: _detailPane(narrow: false)),
                  ],
                );
              },
            ),
          ),
        ],
      ),
      ),
    );
  }

  /// Master: search/sort toolbar over the song list.
  Widget _listPane() {
    final pane = Column(
      children: [
        _Toolbar(
          controller: _searchController,
          onQueryChanged: (q) => setState(() => _query = q),
          sort: _sort,
          onSortChanged: (s) => setState(() => _sort = s),
          onNewSong: _cardOnline ? _createSong : null,
        ),
        const Divider(height: 1),
        Expanded(child: _buildList()),
      ],
    );
    if (!_isOp1) return pane;
    // OP-1 Field is a light instrument — run the list in light mode to match its
    // console and header. The toolbar and rows read their colours from the
    // ColorScheme, so a scoped light Theme flips them; the Material paints the
    // light surface behind them (the app Scaffold itself stays dark).
    final light = ThemeData(
      colorSchemeSeed: const Color(0xFF3A6EA5),
      brightness: Brightness.light,
      useMaterial3: true,
      fontFamily: '.AppleSystemUIFont',
    );
    return Theme(
      data: light,
      child: Material(color: light.colorScheme.surface, child: pane),
    );
  }

  /// The card's "References" song (name is "References", optionally prefixed
  /// with underscores to pin it to the top), if one exists.
  SongDto? get _referencesSong {
    for (final s in _songs) {
      if (s.name.toLowerCase().replaceAll(RegExp(r'^_+'), '') == 'references') {
        return s;
      }
    }
    return null;
  }

  /// Detail: the selected song's console, or a prompt when nothing's selected.
  Widget _detailPane({required bool narrow}) {
    final sel = _selected;
    if (sel == null) return const _DetailEmpty();
    final ref = _referencesSong;
    return ConsolePane(
      key: ValueKey(_openKey ?? sel.folder),
      song: sel,
      onApplied: _onApplied,
      onClose: narrow ? () => setState(() => _selected = null) : null,
      autoColorLabels: _autoColorLabels,
      // Offer the References audition box, unless you're viewing References.
      references: (ref != null && ref.folder != sel.folder) ? ref : null,
    );
  }

  Widget _buildList() {
    return FutureBuilder<List<SongDto>>(
      future: _future,
      builder: (context, snap) {
        if (snap.connectionState == ConnectionState.waiting) {
          return const Center(child: CircularProgressIndicator());
        }
        if (snap.hasError) {
          return _ErrorState(message: '${snap.error}', onRetry: _scan);
        }
        final all = snap.data ?? const <SongDto>[];
        if (all.isEmpty) {
          return const Center(child: Text('No songs found in this folder.'));
        }
        final songs = _applyView(all);
        if (songs.isEmpty) {
          return Center(
            child: Text('No songs match "${_query.trim()}".'),
          );
        }
        return ListView.separated(
          itemCount: songs.length,
          // Inset the rule to line up with the row text (16px left padding)
          // rather than running to the pane's edge.
          separatorBuilder: (_, _) => const Divider(height: 1, indent: 16),
          itemBuilder: (_, i) => _SongRow(
            key: ValueKey(songs[i].folder),
            song: songs[i],
            deviceHasNameLimit: _device?.deviceId == 'tascam',
            canRename: true,
            isTapelet: _device?.deviceId == 'tapelet',
            recordDateFromFolder: _device?.deviceId == 'tapelet',
            // Every *other* song's name (from the full list, not the filtered
            // view), lower-cased — exFAT is case-insensitive, so this mirrors
            // what the card treats as a collision.
            existingNames: {
              for (final s in all)
                if (s.folder != songs[i].folder) s.name.toLowerCase()
            },
            selected: songs[i].folder == _selected?.folder,
            onSelect: () => setState(() {
              _selected = songs[i];
              _openKey = songs[i].folder; // fresh console for a different song
            }),
            onApplied: _onApplied,
            onError: _showError,
          ),
        );
      },
    );
  }
}

/// Header: the Model 12 with its card status and a settings button.
class _DeviceHeader extends StatelessWidget {
  const _DeviceHeader({
    required this.device,
    required this.devices,
    required this.online,
    required this.cardPath,
    required this.songCount,
    required this.onSettings,
    required this.onSelectDevice,
  });

  final DeviceInfoDto? device;
  final List<DeviceInfoDto> devices;
  final bool online;
  final String cardPath;
  final int? songCount;
  final VoidCallback onSettings;
  final void Function(DeviceInfoDto) onSelectDevice;

  bool get _isOp1 => device?.themeId == 'op1f';
  String get _title => device?.deviceName ?? 'No device detected';
  String get _connection => device?.connection ?? 'SD Card Inserted';

  /// Friendly location: the device label, else the volume label under
  /// /Volumes, else the raw path.
  String get _location {
    if (device != null && device!.label.isNotEmpty) return device!.label;
    const vol = '/Volumes/';
    if (cardPath.startsWith(vol)) {
      final rest = cardPath.substring(vol.length);
      final label = rest.split('/').first;
      if (label.isNotEmpty) return label;
    }
    return cardPath;
  }

  String get _countSuffix => songCount == null
      ? ''
      : ' · ${songCount == 1 ? '1 song' : '$songCount songs'}';

  @override
  Widget build(BuildContext context) =>
      _isOp1 ? _op1Header(context) : _tascamHeader(context);

  // ---- TASCAM / default (dark studio hero) --------------------------------

  Widget _tascamHeader(BuildContext context) {
    final cs = Theme.of(context).colorScheme;
    const headerText = Colors.white;
    final hasDevice = device != null;
    return SizedBox(
      height: 132,
      child: Stack(
        fit: StackFit.expand,
        children: [
          Image.asset('assets/hero_bg.jpg',
              fit: BoxFit.cover, alignment: Alignment.center),
          const DecoratedBox(
            decoration: BoxDecoration(
              gradient: LinearGradient(
                begin: Alignment.centerLeft,
                end: Alignment.centerRight,
                colors: [Color(0xD90B0F14), Color(0x730B0F14)],
              ),
            ),
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 12, 8, 12),
            child: Row(
              children: [
                Stack(
                  clipBehavior: Clip.none,
                  children: [
                    Container(
                      decoration: BoxDecoration(
                        borderRadius: BorderRadius.circular(8),
                        boxShadow: const [
                          BoxShadow(
                              color: Color(0x99000000),
                              blurRadius: 14,
                              offset: Offset(0, 5)),
                        ],
                      ),
                      child: ClipRRect(
                        borderRadius: BorderRadius.circular(8),
                        // Tapelet has no device photo — show a cassette glyph;
                        // other devices show their hero image.
                        child: device?.deviceId == 'tapelet'
                            ? const _TapeletGlyph()
                            : Image.asset('assets/model12_device.png',
                                height: 104, fit: BoxFit.contain),
                      ),
                    ),
                    if (!hasDevice)
                      Positioned(
                        top: -4,
                        right: -4,
                        child: Container(
                          padding: const EdgeInsets.all(4),
                          decoration: BoxDecoration(
                            color: cs.error,
                            shape: BoxShape.circle,
                            border: Border.all(color: Colors.white, width: 2),
                          ),
                          child: Icon(Icons.priority_high,
                              size: 12, color: cs.onError),
                        ),
                      ),
                  ],
                ),
                const SizedBox(width: 16),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(_title,
                          style: Theme.of(context)
                              .textTheme
                              .titleLarge
                              ?.copyWith(
                                fontWeight: FontWeight.w700,
                                color: headerText,
                                shadows: const [
                                  Shadow(blurRadius: 4, color: Colors.black54)
                                ],
                              )),
                      const SizedBox(height: 6),
                      _statusLine(context),
                    ],
                  ),
                ),
                _controls(context, iconColor: headerText, dark: true),
              ],
            ),
          ),
        ],
      ),
    );
  }

  // ---- OP-1 Field (light, brushed aluminium) ------------------------------

  Widget _op1Header(BuildContext context) {
    const panelText = Color(0xFF2A2C2F);
    return Container(
      height: 132,
      decoration: const BoxDecoration(
        // Brushed-aluminium master panel: a cool vertical grey gradient with a
        // bright top edge.
        gradient: LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [
            Color(0xFFEDEEF0),
            Color(0xFFCFD2D6),
            Color(0xFFBCC0C5),
          ],
          stops: [0.0, 0.55, 1.0],
        ),
        border: Border(bottom: BorderSide(color: Color(0x33000000))),
      ),
      padding: const EdgeInsets.fromLTRB(16, 12, 8, 12),
      child: Row(
        children: [
          // The OP-1's coloured keys, as a little motif.
          Column(
            mainAxisAlignment: MainAxisAlignment.center,
            children: const [
              Row(children: [
                _Op1Key(Color(0xFF1A1A1A)),
                SizedBox(width: 6),
                _Op1Key(Color(0xFF6B4A2B)),
                SizedBox(width: 6),
                _Op1Key(Color(0xFF8C9196)),
                SizedBox(width: 6),
                _Op1Key(Color(0xFFC63B2F)),
              ]),
            ],
          ),
          const SizedBox(width: 16),
          // Black LCD with white text.
          Expanded(
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              decoration: BoxDecoration(
                color: const Color(0xFF0A0B0C),
                borderRadius: BorderRadius.circular(6),
                border: Border.all(color: const Color(0xFF3A3D40)),
                boxShadow: const [
                  BoxShadow(
                      color: Color(0x40000000),
                      blurRadius: 6,
                      offset: Offset(0, 2)),
                ],
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(_title,
                      style: const TextStyle(
                        color: Colors.white,
                        fontWeight: FontWeight.w700,
                        fontSize: 18,
                        letterSpacing: 0.5,
                      )),
                  const SizedBox(height: 4),
                  _op1StatusLine(),
                ],
              ),
            ),
          ),
          const SizedBox(width: 8),
          _controls(context, iconColor: panelText, dark: false),
        ],
      ),
    );
  }

  Widget _op1StatusLine() {
    final (dot, text) = online
        ? (const Color(0xFF4ADE80), '$_connection · $_location$_countSuffix')
        : (const Color(0xFFF59E0B), 'Disconnected · $_location');
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Icon(Icons.circle, size: 9, color: dot),
        const SizedBox(width: 6),
        Flexible(
          child: Text(text,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(color: Color(0xFFCBD1D6), fontSize: 12)),
        ),
      ],
    );
  }

  // ---- shared controls (device picker + settings) -------------------------

  Widget _controls(BuildContext context, {required Color iconColor, required bool dark}) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (devices.isNotEmpty) _devicePicker(context, iconColor: iconColor, dark: dark),
        IconButton(
          tooltip: 'Set folder manually',
          icon: Icon(Icons.settings_outlined, color: iconColor),
          onPressed: onSettings,
        ),
      ],
    );
  }

  Widget _devicePicker(BuildContext context, {required Color iconColor, required bool dark}) {
    return PopupMenuButton<DeviceInfoDto>(
      tooltip: 'Switch device',
      onSelected: onSelectDevice,
      itemBuilder: (ctx) => [
        for (final d in devices)
          PopupMenuItem<DeviceInfoDto>(
            value: d,
            child: Row(
              children: [
                Icon(
                  d.songsRoot == device?.songsRoot
                      ? Icons.radio_button_checked
                      : Icons.radio_button_unchecked,
                  size: 18,
                ),
                const SizedBox(width: 10),
                Flexible(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(d.deviceName),
                      Text(d.label,
                          style: Theme.of(ctx).textTheme.bodySmall?.copyWith(
                              color: Theme.of(ctx).hintColor)),
                    ],
                  ),
                ),
              ],
            ),
          ),
      ],
      child: Container(
        margin: const EdgeInsets.only(right: 4),
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
        decoration: BoxDecoration(
          color: dark ? const Color(0x33FFFFFF) : const Color(0x14000000),
          borderRadius: BorderRadius.circular(16),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Text(devices.length == 1 ? '1 device' : '${devices.length} devices',
                style: TextStyle(color: iconColor, fontSize: 12)),
            Icon(Icons.arrow_drop_down, color: iconColor, size: 20),
          ],
        ),
      ),
    );
  }

  Widget _statusLine(BuildContext context) {
    final cs = Theme.of(context).colorScheme;
    final style =
        Theme.of(context).textTheme.bodySmall?.copyWith(color: Colors.white);

    if (device == null) {
      return _Pill(
        color: cs.error,
        icon: Icons.sd_card_alert,
        label: 'No device detected — connect one or set a folder',
      );
    }
    if (!online) {
      return _Pill(
        color: Colors.orange,
        icon: Icons.cloud_off,
        label: 'Not connected — offline ($_location)',
      );
    }
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Icon(Icons.circle, size: 10, color: Colors.green.shade400),
        const SizedBox(width: 6),
        Flexible(
          child: Text('$_connection · $_location$_countSuffix',
              overflow: TextOverflow.ellipsis, style: style),
        ),
      ],
    );
  }
}

/// A single coloured OP-1-style key in the header motif.
class _Op1Key extends StatelessWidget {
  const _Op1Key(this.color);
  final Color color;
  @override
  Widget build(BuildContext context) => Container(
        width: 20,
        height: 20,
        decoration: BoxDecoration(
          color: color,
          borderRadius: BorderRadius.circular(5),
          boxShadow: const [
            BoxShadow(color: Color(0x33000000), blurRadius: 2, offset: Offset(0, 1)),
          ],
        ),
      );
}

/// Small coloured status pill (card missing / offline).
class _Pill extends StatelessWidget {
  const _Pill({required this.color, required this.icon, required this.label});

  final Color color;
  final IconData icon;
  final String label;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: color.withValues(alpha: 0.5)),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(icon, size: 14, color: color),
          const SizedBox(width: 6),
          Flexible(
            child: Text(label,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(color: color, fontWeight: FontWeight.w500)),
          ),
        ],
      ),
    );
  }
}

/// Search box + sort selector sitting above the song list.
class _Toolbar extends StatelessWidget {
  const _Toolbar({
    required this.controller,
    required this.onQueryChanged,
    required this.sort,
    required this.onSortChanged,
    this.onNewSong,
  });

  final TextEditingController controller;
  final ValueChanged<String> onQueryChanged;
  final _SortMode sort;
  final ValueChanged<_SortMode> onSortChanged;
  /// Create a new song; null disables the button (no card online).
  final VoidCallback? onNewSong;

  @override
  Widget build(BuildContext context) {
    final cs = Theme.of(context).colorScheme;
    // Native-style search field: a subtle fill, no border until focused, then a
    // highlighted ring — like the macOS search box.
    OutlineInputBorder border(Color c, [double w = 1]) => OutlineInputBorder(
          borderRadius: BorderRadius.circular(8),
          borderSide: w == 0 ? BorderSide.none : BorderSide(color: c, width: w),
        );
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 8),
      child: Row(
        children: [
          Expanded(
            child: TextField(
              controller: controller,
              onChanged: onQueryChanged,
              decoration: InputDecoration(
                hintText: 'Search songs',
                prefixIcon: const Icon(Icons.search, size: 18),
                isDense: true,
                filled: true,
                fillColor: cs.surfaceContainerHighest,
                contentPadding:
                    const EdgeInsets.symmetric(vertical: 8, horizontal: 10),
                border: border(cs.outline, 0),
                enabledBorder: border(cs.outline, 0),
                focusedBorder: border(cs.primary, 2),
                suffixIcon: controller.text.isEmpty
                    ? null
                    : IconButton(
                        icon: const Icon(Icons.clear, size: 18),
                        tooltip: 'Clear',
                        onPressed: () {
                          controller.clear();
                          onQueryChanged('');
                        },
                      ),
              ),
            ),
          ),
          const SizedBox(width: 8),
          // New song: clone an empty song (e.g. References) onto the card.
          IconButton(
            tooltip: 'New song',
            icon: const Icon(Icons.add),
            onPressed: onNewSong,
          ),
          const SizedBox(width: 4),
          // Sort: icon only; the options appear on tap (current one checked).
          PopupMenuButton<_SortMode>(
            tooltip: 'Sort',
            icon: const Icon(Icons.sort),
            position: PopupMenuPosition.under,
            initialValue: sort,
            onSelected: onSortChanged,
            itemBuilder: (context) => [
              for (final m in _SortMode.values)
                CheckedPopupMenuItem(
                  value: m,
                  checked: m == sort,
                  child: Text(m.label),
                ),
            ],
          ),
        ],
      ),
    );
  }
}

/// A small cassette-tape glyph standing in for Tapelet's (absent) device photo
/// in the header, sized to match the hero image.
class _TapeletGlyph extends StatelessWidget {
  const _TapeletGlyph();

  @override
  Widget build(BuildContext context) {
    Widget reel() => Container(
          width: 26,
          height: 26,
          decoration: BoxDecoration(
            color: const Color(0xFF2A2E35),
            shape: BoxShape.circle,
            border: Border.all(color: const Color(0xFF5A6472), width: 3),
          ),
          child: Center(
            child: Container(
              width: 6,
              height: 6,
              decoration: const BoxDecoration(
                  color: Color(0xFF8A94A2), shape: BoxShape.circle),
            ),
          ),
        );
    return Container(
      width: 150,
      height: 104,
      color: const Color(0xFF14171C),
      padding: const EdgeInsets.fromLTRB(14, 16, 14, 12),
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: [
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
            decoration: BoxDecoration(
              color: const Color(0xFF1E2229),
              borderRadius: BorderRadius.circular(7),
              border: Border.all(color: const Color(0xFF39404A)),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                reel(),
                Container(
                  width: 26,
                  height: 10,
                  margin: const EdgeInsets.symmetric(horizontal: 8),
                  decoration: BoxDecoration(
                    color: const Color(0xFF0E1013),
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
                reel(),
              ],
            ),
          ),
          const SizedBox(height: 9),
          const Text(
            'TAPELET',
            style: TextStyle(
              color: Color(0xFF8A94A2),
              fontSize: 10,
              fontWeight: FontWeight.w700,
              letterSpacing: 2.2,
            ),
          ),
        ],
      ),
    );
  }
}

/// One editable song row: rename in place with live preview + confirm.
class _SongRow extends StatefulWidget {
  const _SongRow({
    super.key,
    required this.song,
    required this.existingNames,
    required this.deviceHasNameLimit,
    required this.selected,
    required this.onSelect,
    required this.onApplied,
    required this.onError,
    this.canRename = true,
    this.isTapelet = false,
    this.recordDateFromFolder = false,
  });

  final SongDto song;

  /// Tapelet session: a rename writes the session's `nameOverride` (in its
  /// `session_metadata.json`) rather than moving the timestamp folder, and names
  /// are freeform (no device-name validation, and duplicate names are expected —
  /// different takes of the same song). Tweaks the rename flow accordingly.
  final bool isTapelet;

  /// Whether to show the session's record date (parsed from a timestamp folder
  /// name) instead of the filesystem mtime. True for Tapelet, whose folders are
  /// named `YYYY-MM-DD_HH-MM-SS` — this tells apart the many sessions that share
  /// a song name (different takes of the same song).
  final bool recordDateFromFolder;

  /// Whether this device allows a rename-in-place. Always true now (Tapelet
  /// renames write the session's `nameOverride`; see [isTapelet]).
  final bool canRename;

  /// Lower-cased names of all other songs, for a dupe-name pre-check.
  final Set<String> existingNames;

  /// Whether the connected device has the Model 12's on-device name-length
  /// limit. False for the OP-1 Field (no confirmed limit), so its tapes don't
  /// get the misleading "hidden on the Model 12" caution.
  final bool deviceHasNameLimit;
  final bool selected;
  final VoidCallback onSelect;
  final Future<void> Function(String message) onApplied;
  final void Function(String message) onError;

  @override
  State<_SongRow> createState() => _SongRowState();
}

class _SongRowState extends State<_SongRow> {
  late final TextEditingController _name =
      TextEditingController(text: widget.song.name);
  final FocusNode _nameFocus = FocusNode();
  Timer? _debounce;
  RenamePlanDto? _plan;
  String? _nameError;
  bool _busy = false;
  // First line of the song's notes (from the card's notes.txt sidecar), shown
  // as a preview under the name. Loaded lazily per row so a big card doesn't
  // stall the list — an empty/absent note just leaves this null.
  String? _notePreview;

  String get _folder => widget.song.folder;
  bool get _isOk => widget.song.status is SongStatusDto_Ok;

  @override
  void initState() {
    super.initState();
    // Surface a pending fix immediately for songs that aren't already correct.
    if (!_isOk) _preview();
    _loadNotePreview();
  }

  /// Read the song's notes sidecar off the card (a cheap single-file read — no
  /// fingerprint/scan) and keep its first non-empty line as a preview.
  Future<void> _loadNotePreview() async {
    try {
      final raw = await readSongNote(folder: _folder);
      if (!mounted || raw == null) return;
      final line = raw
          .split('\n')
          .map((l) => l.trim())
          .firstWhere((l) => l.isNotEmpty, orElse: () => '');
      if (line.isNotEmpty) setState(() => _notePreview = line);
    } catch (_) {
      // No readable note — leave the preview blank.
    }
  }

  @override
  void dispose() {
    _debounce?.cancel();
    _name.dispose();
    _nameFocus.dispose();
    super.dispose();
  }

  void _onChanged(String _) {
    setState(() {}); // reflect the ✓/✕ affordances as you type
    _debounce?.cancel();
    _debounce = Timer(const Duration(milliseconds: 350), _preview);
  }

  /// Esc / ✕: abandon the edit and restore the baseline (which re-surfaces a
  /// pending track-name fix for songs that aren't already Ok).
  void _cancelEdit() {
    _debounce?.cancel();
    _name.text = widget.song.name;
    FocusScope.of(context).unfocus();
    _preview();
  }

  Future<void> _preview() async {
    final name = _name.text.trim();
    // Tapelet names are freeform (stored as `nameOverride`), and duplicate
    // names are expected — different takes of the same song — so skip the
    // device-name validation and the dupe-name pre-check.
    if (!widget.isTapelet) {
      final err = await validateSongName(name: name);
      if (!mounted) return;
      if (err != null) {
        setState(() {
          _nameError = err;
          _plan = null;
        });
        return;
      }
      // Reject a collision with another song up front (the core refuses it too,
      // but with a raw path error) so the feedback is friendly and inline.
      if (widget.existingNames.contains(name.toLowerCase())) {
        setState(() {
          _nameError = 'A song called "$name" already exists';
          _plan = null;
        });
        return;
      }
    }
    try {
      final plan = await previewRename(folder: _folder, newName: name);
      if (mounted) {
        setState(() {
          _nameError = null;
          _plan = plan;
        });
      }
    } catch (e) {
      if (mounted) {
        setState(() {
          _nameError = null;
          _plan = null;
        });
      }
      widget.onError('$e');
    }
  }

  Future<void> _confirmAndApply() async {
    final plan = _plan;
    if (plan == null || plan.noop) return;
    final name = _name.text.trim();
    final isRename = plan.folderChange != null;

    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(isRename ? 'Rename song?' : 'Fix track names?'),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(plan.summary),
            if (plan.folderChange != null) ...[
              const SizedBox(height: 12),
              // Tapelet reuses folderChange to carry the display-name change,
              // but nothing on disk is renamed — so call it "Name", not "Folder".
              Text(
                  '${widget.isTapelet ? 'Name' : 'Folder'}: '
                  '${plan.folderChange!.from}  →  ${plan.folderChange!.to}'),
            ],
            if (plan.renames.isNotEmpty) ...[
              const SizedBox(height: 12),
              Text('First track: ${plan.renames.first.from}  →  ${plan.renames.first.to}',
                  style: Theme.of(ctx).textTheme.bodySmall),
            ],
            if (widget.deviceHasNameLimit && nameTooLongForDevice(name)) ...[
              const SizedBox(height: 12),
              Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  const Icon(Icons.phonelink_erase_outlined,
                      color: _cautionColor, size: 18),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      'This name is ${deviceNameLen(name)} characters. The '
                      'Model 12 only shows names up to $kDeviceNameMaxLen, so '
                      'this song won\'t appear on the device (it stays fine on '
                      'your computer).',
                      style: const TextStyle(color: _cautionColor, fontSize: 13),
                    ),
                  ),
                ],
              ),
            ],
            const SizedBox(height: 12),
            // Tapelet renames aren't on the undo stack (just rename again);
            // every other device's rename is.
            Text(
                widget.isTapelet
                    ? 'You can change it again any time.'
                    : 'This is reversible with Undo.',
                style: const TextStyle(fontStyle: FontStyle.italic)),
          ],
        ),
        actions: [
          TextButton(
              onPressed: () => Navigator.pop(ctx, false),
              child: const Text('Cancel')),
          FilledButton(
              onPressed: () => Navigator.pop(ctx, true),
              child: Text(isRename ? 'Rename' : 'Fix')),
        ],
      ),
    );
    if (ok != true) return;

    setState(() => _busy = true);
    try {
      await applyRename(folder: _folder, newName: name);
      await widget.onApplied(
          isRename ? 'Renamed to "$name"' : 'Fixed track names for "$name"');
    } catch (e) {
      widget.onError('$e');
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final plan = _plan;
    final changed = _name.text.trim() != widget.song.name;
    final hasChange = _nameError == null && plan != null && !plan.noop;

    final cs = Theme.of(context).colorScheme;

    final tooLong = widget.deviceHasNameLimit && nameTooLongForDevice(_name.text);

    // Subtitle: validation error, device-length caution, preview summary — else
    // the note preview (track count + modified time now live in the top-right
    // meta block, since the device caps names at 11 chars, leaving room). The
    // caution is non-blocking but outranks the change summary — being hidden on
    // the device matters more than the file edit.
    final Widget subtitle;
    if (_nameError != null) {
      subtitle = Text(_nameError!,
          style: TextStyle(fontSize: 12, color: cs.error));
    } else if (tooLong) {
      subtitle = Text(
          '${deviceNameLen(_name.text)} chars — the Model 12 shows names up to '
          '$kDeviceNameMaxLen, so this song will be hidden on the device.',
          style: const TextStyle(fontSize: 12, color: _cautionColor));
    } else if (hasChange) {
      subtitle = Text(plan.summary,
          style: TextStyle(fontSize: 12, color: cs.primary));
    } else if (_notePreview != null) {
      subtitle = Row(
        children: [
          Padding(
            padding: const EdgeInsets.only(right: 5),
            child: Icon(Icons.sticky_note_2_outlined,
                size: 13, color: cs.onSurfaceVariant.withValues(alpha: 0.7)),
          ),
          Expanded(
            child: Text(
              _notePreview!,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                fontSize: 12,
                fontStyle: FontStyle.italic,
                color: cs.onSurfaceVariant,
              ),
            ),
          ),
        ],
      );
    } else {
      subtitle = const SizedBox.shrink();
    }

    return Material(
      color: widget.selected
          ? cs.primaryContainer.withValues(alpha: 0.5)
          : Colors.transparent,
      child: InkWell(
        onTap: widget.onSelect,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.center,
            children: [
              Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    Expanded(
                      // Tapelet names are read-only (stored in the session's
                      // JSON, not the folder); every other device edits in place.
                      child: widget.canRename
                          ? CallbackShortcuts(
                              bindings: {
                                const SingleActivator(LogicalKeyboardKey.escape):
                                    _cancelEdit,
                              },
                              child: TextField(
                                controller: _name,
                                focusNode: _nameFocus,
                                onChanged: _onChanged,
                                onSubmitted: (_) => _confirmAndApply(),
                                decoration: const InputDecoration(
                                  isDense: true,
                                  border: InputBorder.none,
                                  contentPadding: EdgeInsets.zero,
                                ),
                                style: const TextStyle(
                                    fontSize: 14, fontWeight: FontWeight.w500),
                              ),
                            )
                          : Text(
                              widget.song.name,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: const TextStyle(
                                  fontSize: 14, fontWeight: FontWeight.w500),
                            ),
                    ),
                    if (widget.canRename)
                      _rowActions(changed: changed, hasChange: hasChange),
                    // Track count + modified time, moved to the top-right now
                    // that names are short; hidden while the row is being edited
                    // (the ✕/✓ actions occupy this spot instead).
                    if (!_busy && !changed && !hasChange) _metaBlock(cs),
                  ],
                ),
                const SizedBox(height: 2),
                subtitle,
              ],
            ),
          ),
              // Subtle heads-up when the *saved* name is too long to appear on
              // the hardware (independent of the rename/attention status).
              if (widget.deviceHasNameLimit &&
                  nameTooLongForDevice(widget.song.name))
                const _DeviceNameCaution(),
              _StatusWarning(
                status: widget.song.status,
                onFix: _onWarningTapped,
              ),
            ],
          ),
        ),
      ),
    );
  }

  /// Tapping the warning triangle: auto-fixable statuses apply their pending
  /// rename; an ambiguous name can't be guessed, so we just focus the field
  /// for a manual edit. (Ok shows no triangle; Empty's is non-interactive.)
  void _onWarningTapped() {
    switch (widget.song.status) {
      case SongStatusDto_NeedsRename():
      case SongStatusDto_Dual():
        if (_plan != null && !_plan!.noop) {
          _confirmAndApply();
        } else {
          _nameFocus.requestFocus();
        }
      case SongStatusDto_Ambiguous():
        _nameFocus.requestFocus();
      case SongStatusDto_Ok():
      case SongStatusDto_Empty():
        break;
    }
  }

  /// Compact right-aligned meta: recorded/total tracks over duration · modified.
  /// Lives at the top-right of a settled row.
  Widget _metaBlock(ColorScheme cs) {
    final dur = _formatDuration(widget.song.durationSecs);
    // Tapelet: the folder name is the record timestamp, so show that absolutely
    // (distinguishing takes that share a song name); otherwise the mtime.
    final folderDate =
        widget.recordDateFromFolder ? _folderRecordLabel(widget.song.folder) : null;
    final timeLabel = folderDate ?? _relativeTime(widget.song.mtime);
    return Padding(
      padding: const EdgeInsets.only(left: 10),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.end,
        children: [
          Text(
            '${widget.song.recordedCount}/${widget.song.trackCount} tracks',
            style: TextStyle(fontSize: 11, color: cs.onSurfaceVariant),
          ),
          const SizedBox(height: 1),
          Text(
            '${dur == null ? '' : '$dur · '}$timeLabel',
            style: TextStyle(
              fontSize: 10,
              color: cs.onSurfaceVariant.withValues(alpha: 0.75),
            ),
          ),
        ],
      ),
    );
  }

  /// Inline ✕ / ✓ beside the title — shown only when something is actionable:
  /// ✕ when the name's been edited (discard / Esc), ✓ when there's a pending
  /// rename or track-name fix to apply. Settled rows show nothing.
  Widget _rowActions({required bool changed, required bool hasChange}) {
    if (_busy) {
      return const Padding(
        padding: EdgeInsets.symmetric(horizontal: 12),
        child: SizedBox(
            width: 18, height: 18, child: CircularProgressIndicator(strokeWidth: 2)),
      );
    }
    if (!changed && !hasChange) return const SizedBox.shrink();
    final primary = Theme.of(context).colorScheme.primary;
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (changed)
          IconButton(
            tooltip: 'Cancel (Esc)',
            visualDensity: VisualDensity.compact,
            icon: const Icon(Icons.close),
            onPressed: _cancelEdit,
          ),
        if (hasChange)
          IconButton(
            tooltip: changed ? 'Rename' : 'Fix track names',
            visualDensity: VisualDensity.compact,
            icon: Icon(Icons.check, color: primary),
            onPressed: _confirmAndApply,
          ),
      ],
    );
  }
}

/// A subtle, non-interactive caution shown when a song's name is too long for
/// the Model 12 to list it. Deliberately quieter than [_StatusWarning] (smaller,
/// muted amber) — it's a heads-up, not a problem with the files themselves.
class _DeviceNameCaution extends StatelessWidget {
  const _DeviceNameCaution();

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: 'Name longer than $kDeviceNameMaxLen characters — '
          'hidden on the Model 12 (fine on your computer)',
      child: const Padding(
        padding: EdgeInsets.all(8),
        child: Icon(Icons.phonelink_erase_outlined,
            color: _cautionColor, size: 18),
      ),
    );
  }
}

/// A single warning triangle at the end of a row, shown only when a song needs
/// attention — settled (Ok) rows show nothing, cutting the visual noise of a
/// badge on every line. Auto-fixable issues are clickable to fix; the others
/// explain themselves in a tooltip.
class _StatusWarning extends StatelessWidget {
  const _StatusWarning({required this.status, required this.onFix});

  final SongStatusDto status;
  final VoidCallback onFix;

  @override
  Widget build(BuildContext context) {
    // (tooltip, colour, fixable). Ok → no triangle at all.
    final (String tip, Color color, bool fixable) = switch (status) {
      SongStatusDto_Ok() => ('', Colors.transparent, false),
      SongStatusDto_NeedsRename() =>
        ('Needs rename — click to fix', Colors.orange, true),
      SongStatusDto_Dual() =>
        ('Dual-format recording — click to fix', Colors.deepOrange, true),
      SongStatusDto_Ambiguous() =>
        ('Ambiguous name — click to edit', Colors.red, true),
      SongStatusDto_Empty() => ('Empty — no recorded tracks', Colors.grey, false),
    };

    if (status is SongStatusDto_Ok) return const SizedBox.shrink();

    final triangle = Icon(Icons.warning_amber_rounded, color: color, size: 22);

    return Padding(
      padding: const EdgeInsets.only(left: 8),
      child: fixable
          ? IconButton(
              tooltip: tip,
              visualDensity: VisualDensity.compact,
              icon: triangle,
              onPressed: onFix,
            )
          : Tooltip(
              message: tip,
              child: Padding(
                padding: const EdgeInsets.all(8),
                child: triangle,
              ),
            ),
    );
  }
}

/// Shown in the detail pane before a song is picked.
class _DetailEmpty extends StatelessWidget {
  const _DetailEmpty();

  @override
  Widget build(BuildContext context) {
    return Container(
      color: const Color(0xFF17191C),
      alignment: Alignment.center,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Opacity(
            opacity: 0.85,
            child: Image.asset('assets/model12_device.png',
                height: 150, fit: BoxFit.contain),
          ),
          const SizedBox(height: 16),
          Text('Select a song to open the mixer',
              style: Theme.of(context)
                  .textTheme
                  .titleMedium
                  ?.copyWith(color: const Color(0xFF8A9199))),
        ],
      ),
    );
  }
}

class _ErrorState extends StatelessWidget {
  const _ErrorState({required this.message, required this.onRetry});

  final String message;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) {
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(Icons.sd_card_alert_outlined, size: 40),
            const SizedBox(height: 12),
            Text('Could not scan that folder',
                style: Theme.of(context).textTheme.titleMedium),
            const SizedBox(height: 8),
            Text(message, textAlign: TextAlign.center),
            const SizedBox(height: 16),
            OutlinedButton(onPressed: onRetry, child: const Text('Try again')),
          ],
        ),
      ),
    );
  }
}
