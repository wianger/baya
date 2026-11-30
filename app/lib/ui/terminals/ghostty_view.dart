/// The terminal engine: Ghostty's libghostty-vt keeps the screen
/// (parsing, scrollback, modes, selection, palette), and this view paints it.
///
/// Painting records unchanged rows as cached `ui.Picture`s, merges adjacent
/// cell backgrounds to avoid subpixel seams, renders box-drawing and block
/// elements procedurally to exact cell bounds (no row-gap seams), draws full
/// SGR styles (bold, italic, faint, inverse, underline styles, strikethrough,
/// overline), honors native cursor shapes, and squeezes wide/Nerd-Font glyphs
/// into their wcwidth cell span.
library;

import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/terminals/kitty_png_decoder.dart';
import 'package:flutter/material.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:libghostty/libghostty.dart' as vt;

/// Horizontal padding on the left/right edges of the terminal canvas.
const double kTerminalHorizontalInset = 6;

/// How fast the engine took the bytes and how long a frame took to paint,
/// for comparing engines on the phone.
class TerminalStats extends ChangeNotifier {
  int _bytes = 0;
  Duration _writing = Duration.zero;
  final _frames = ListQueue<int>();

  /// Megabytes the parser took per second of its own time.
  double get mbPerSecond => _writing == Duration.zero
      ? 0
      : _bytes / 1e6 / (_writing.inMicroseconds / 1e6);

  /// The slowest of the last 120 frames' paint, in milliseconds (p95).
  double get paintP95 {
    if (_frames.isEmpty) return 0;
    final sorted = _frames.toList()..sort();
    return sorted[(sorted.length * .95).floor().clamp(0, sorted.length - 1)] /
        1000;
  }

  void wrote(int bytes, Duration took) {
    _bytes += bytes;
    _writing += took;
    notifyListeners();
  }

  void painted(Duration took) {
    _frames.addLast(took.inMicroseconds);
    while (_frames.length > 120) {
      _frames.removeFirst();
    }
  }

  @override
  String toString() =>
      '${mbPerSecond.toStringAsFixed(1)} MB/s · '
      'p95 ${paintP95.toStringAsFixed(1)} ms';
}

/// Converts a Flutter [Color] into a libghostty [vt.RgbColor].
vt.RgbColor _toVtRgb(Color color) => vt.RgbColor(
  (color.r * 255).round().clamp(0, 255),
  (color.g * 255).round().clamp(0, 255),
  (color.b * 255).round().clamp(0, 255),
);

/// Desktop terminal color overrides (for example synced from Ghostty's
/// `~/.config/ghostty/config` via `_baya/terminal_theme`).
@immutable
class TerminalThemeOverride {
  const TerminalThemeOverride({
    this.foreground,
    this.background,
    this.cursor,
    this.palette = const {},
  });

  final Color? foreground;
  final Color? background;
  final Color? cursor;
  final Map<int, Color> palette;

  bool get isEmpty =>
      foreground == null &&
      background == null &&
      cursor == null &&
      palette.isEmpty;

  static Color? _parseHex(Object? raw) {
    if (raw is! String) return null;
    final clean = raw.trim().replaceFirst('#', '');
    if (clean.length != 6) return null;
    final value = int.tryParse(clean, radix: 16);
    if (value == null) return null;
    return Color(0xFF000000 | value);
  }

  static TerminalThemeOverride? fromJson(Map<String, dynamic> json) {
    final fg = _parseHex(json['foreground']);
    final bg = _parseHex(json['background']);
    final cur = _parseHex(json['cursor']);
    final palette = <int, Color>{};
    final rawPalette = json['palette'];
    if (rawPalette is Map) {
      for (final entry in rawPalette.entries) {
        final idx = int.tryParse('${entry.key}');
        final color = _parseHex(entry.value);
        if (idx != null && idx >= 0 && idx < 256 && color != null) {
          palette[idx] = color;
        }
      }
    }
    final parsed = TerminalThemeOverride(
      foreground: fg,
      background: bg,
      cursor: cur,
      palette: Map.unmodifiable(palette),
    );
    return parsed.isEmpty ? null : parsed;
  }

  @override
  int get hashCode => Object.hash(
    foreground?.toARGB32(),
    background?.toARGB32(),
    cursor?.toARGB32(),
    Object.hashAll(
      palette.entries.map((e) => Object.hash(e.key, e.value.toARGB32())),
    ),
  );

  @override
  bool operator ==(Object other) {
    if (other is! TerminalThemeOverride) return false;
    if (foreground != other.foreground ||
        background != other.background ||
        cursor != other.cursor ||
        palette.length != other.palette.length) {
      return false;
    }
    for (final entry in palette.entries) {
      if (other.palette[entry.key] != entry.value) return false;
    }
    return true;
  }
}

/// Normalized viewport cell coordinates for an active terminal text selection.
typedef SelectionViewportBounds = ({
  int startCol,
  int startRow,
  int endCol,
  int endRow,
});

/// Measured monospace cell size for [fontSize].
({double width, double height}) terminalCellSize(double fontSize) {
  final metrics = _CellMetrics.of(fontSize);
  return (width: metrics.width, height: metrics.height);
}

final _plainUrlPattern = RegExp(r'https?://[^\s<>\[\]()"`\x27]+');

/// The engine, fed bytes from the computer; answers it writes (cursor
/// reports, device attributes, color scheme replies) go to [onOutput].
class GhosttyController extends ChangeNotifier {
  GhosttyController({
    required this.onOutput,
    int? scrollback,
    this.onClipboardCopy,
  }) {
    installKittyPngDecoder();
    // Retain full session history without byte/line pruning on long agent runs.
    terminal.scrollbackMaxLines = scrollback;
    terminal.scrollbackMaxBytes = 64 * 1024 * 1024;
    terminal.kittyImageStorageLimit = 32 * 1024 * 1024;
    terminal.onWritePty = (data) =>
        onOutput(utf8.decode(data, allowMalformed: true));
    terminal.onColorScheme = () =>
        _isDark ? vt.ColorScheme.dark : vt.ColorScheme.light;
    terminal.onXtversion = () => 'baya';
    terminal.onRenderHold = _handleRenderHold;
    terminal.onClipboardWrite = _handleClipboardWrite;
  }

  final void Function(String) onOutput;
  final void Function(String text)? onClipboardCopy;
  final vt.Terminal terminal = vt.Terminal(cols: 80, rows: 24);
  final vt.KeyEncoder _keyEncoder = vt.KeyEncoder();
  final vt.KeyEvent _keyEvent = vt.KeyEvent();
  final stats = TerminalStats();
  bool _scheduled = false;
  bool _renderHeld = false;
  Timer? _syncWatchdog;
  bool _isDark = true;
  int _themeKey = 0;
  TerminalThemeOverride? _themeOverride;
  String _searchQuery = '';
  int _cacheEpoch = 0;
  final Map<int, ({int generation, ui.Image image})> _kittyImages = {};
  final Set<int> _kittyDecoding = {};
  List<vt.KittyPlacement> _kittyPlacements = const [];

  TerminalThemeOverride? get themeOverride => _themeOverride;

  void setThemeOverride(TerminalThemeOverride? override) {
    if (_themeOverride == override) return;
    _themeOverride = override;
    _themeKey = 0;
    _cacheEpoch++;
    _repaint();
  }

  int get cols => _cols;
  int get rows => _rows;
  int _cols = 80;
  int _rows = 24;

  /// Native terminal modes read directly from libghostty-vt's C state.
  bool get altScreen => terminal.activeScreen == vt.TerminalScreen.alternate;
  bool get bracketedPaste =>
      terminal.modeGet(const vt.TerminalMode.bracketedPaste());
  bool get cursorKeys => terminal.modeGet(const vt.TerminalMode.cursorKeys());
  bool get mouseTracking => terminal.isMouseTracking;
  bool get sgrMouse => terminal.modeGet(const vt.TerminalMode.sgrMouse());
  bool get syncOutput => terminal.modeGet(const vt.TerminalMode.syncOutput());

  /// Current case-insensitive search highlight query.
  String get searchQuery => _searchQuery;
  set searchQuery(String value) {
    final trimmed = value.trim();
    if (trimmed == _searchQuery) return;
    _searchQuery = trimmed;
    _cacheEpoch++;
    _repaint();
  }

  bool get hasSelection => terminal.selection != null;

  String? get selectedText =>
      terminal.formatSelection(unwrap: true, trim: true);

  /// Normalized viewport cell coordinates `(startCol, startRow, endCol, endRow)`
  /// for the active selection, or `null` if no selection is visible.
  SelectionViewportBounds? get selectionViewportBounds {
    final sel = terminal.selection;
    if (sel == null || _cols <= 0 || _rows <= 0) return null;
    try {
      final ordered = sel.ordered(vt.SelectionOrder.forward);
      final start = ordered.start.positionIn(vt.PointTag.viewport);
      final end = ordered.end.positionIn(vt.PointTag.viewport);
      if (start == null && end == null) return null;
      final sCol = (start?.col ?? 0).clamp(0, _cols - 1);
      final sRow = (start?.row ?? 0).clamp(0, _rows - 1);
      final eCol = (end?.col ?? (_cols - 1)).clamp(0, _cols - 1);
      final eRow = (end?.row ?? (_rows - 1)).clamp(0, _rows - 1);
      return (startCol: sCol, startRow: sRow, endCol: eCol, endRow: eRow);
    } catch (_) {
      return null;
    }
  }

  /// Configures libghostty's default colors and harmonious 256-color palette
  /// for the active theme so ANSI 16-color output stays legible in both dark
  /// and light modes.
  void applyTheme({
    required Color foreground,
    required Color background,
    required Color cursor,
    required bool dark,
  }) {
    final effectiveFg = _themeOverride?.foreground ?? foreground;
    final effectiveBg = _themeOverride?.background ?? background;
    final effectiveCur = _themeOverride?.cursor ?? cursor;
    final key = Object.hash(
      effectiveFg.toARGB32(),
      effectiveBg.toARGB32(),
      effectiveCur.toARGB32(),
      dark,
      _themeOverride,
    );
    if (key == _themeKey) return;
    final brightnessChanged = _themeKey != 0 && _isDark != dark;
    _themeKey = key;
    _isDark = dark;
    final fg = _toVtRgb(effectiveFg);
    final bg = _toVtRgb(effectiveBg);
    final cur = _toVtRgb(effectiveCur);
    final palette = List<vt.RgbColor>.of(
      vt.generateColorPalette(background: bg, foreground: fg),
    );
    final overrides = _themeOverride?.palette;
    if (overrides != null && overrides.isNotEmpty) {
      for (final entry in overrides.entries) {
        if (entry.key >= 0 && entry.key < palette.length) {
          palette[entry.key] = _toVtRgb(entry.value);
        }
      }
    }
    terminal
      ..foreground = fg
      ..background = bg
      ..cursorColor = cur
      ..palette = palette;
    _cacheEpoch++;
    if (brightnessChanged &&
        terminal.modeGet(const vt.TerminalMode.colorSchemeReport())) {
      final reply = (dark ? vt.ColorScheme.dark : vt.ColorScheme.light)
          .encode();
      onOutput(reply);
    }
  }

  void _handleRenderHold(bool held) {
    _renderHeld = held;
    if (held) {
      _syncWatchdog ??= Timer(const Duration(milliseconds: 120), () {
        _syncWatchdog = null;
        _renderHeld = false;
        _repaint();
      });
    } else {
      _syncWatchdog?.cancel();
      _syncWatchdog = null;
      _repaint();
    }
  }

  vt.ClipboardWriteResult _handleClipboardWrite(vt.ClipboardWrite write) {
    if (write.contents.isEmpty) return vt.ClipboardWriteResult.success;
    final preferred = write.contents.firstWhere(
      (c) => c.mime.startsWith('text/plain') && c.data.isNotEmpty,
      orElse: () => write.contents.first,
    );
    if (preferred.data.isEmpty) return vt.ClipboardWriteResult.unsupported;
    final text = utf8.decode(preferred.data, allowMalformed: true);
    if (onClipboardCopy != null) {
      onClipboardCopy!(text);
    } else {
      unawaited(Clipboard.setData(ClipboardData(text: text)));
    }
    return vt.ClipboardWriteResult.success;
  }

  /// Encodes a key press using libghostty's stateful KeyEncoder (synced with
  /// DECCKM, DECBKM, modifyOtherKeys, and Kitty keyboard protocol flags).
  String encodeKey(
    vt.Key key, {
    bool ctrl = false,
    bool alt = false,
    bool shift = false,
    String? text,
  }) {
    var mods = const vt.Mods.none();
    if (ctrl) mods = mods | const vt.Mods.ctrl();
    if (alt) mods = mods | const vt.Mods.alt();
    if (shift) mods = mods | const vt.Mods.shift();
    _keyEncoder.sync(terminal);
    _keyEvent
      ..action = vt.KeyAction.press
      ..key = key
      ..mods = mods
      ..consumedMods = const vt.Mods.none()
      ..composing = false
      ..unshiftedCodepoint = 0
      ..utf8 = text;
    return _keyEncoder.encode(_keyEvent);
  }

  /// Encodes pasted text safely for the terminal's current bracketed-paste
  /// mode, stripping control-byte / escape-sequence injection payloads.
  String encodePaste(String text) {
    final encoded = vt.pasteEncode(text, bracketed: bracketedPaste);
    return utf8.decode(encoded, allowMalformed: true);
  }

  void write(Uint8List bytes) {
    final watch = Stopwatch()..start();
    terminal.write(bytes);
    stats.wrote(bytes.length, watch.elapsed);
    // Honor DEC 2026 synchronized output: defer painting until the program
    // finishes its atomic frame (with a 120 ms safety cap).
    if (_renderHeld || syncOutput) {
      _syncWatchdog ??= Timer(const Duration(milliseconds: 120), () {
        _syncWatchdog = null;
        _renderHeld = false;
        _repaint();
      });
      return;
    }
    _syncWatchdog?.cancel();
    _syncWatchdog = null;
    _repaint();
  }

  void resize(int cols, int rows, double cellWidth, double cellHeight) {
    if (cols == _cols && rows == _rows) return;
    _cols = cols;
    _rows = rows;
    terminal.resize(
      cols: cols,
      rows: rows,
      cellWidthPx: cellWidth.round(),
      cellHeightPx: cellHeight.round(),
    );
    _cacheEpoch++;
    _repaint();
  }

  /// Current viewport scrollbar metrics from libghostty (`total`, `visible`, `offset`).
  ({int total, int visible, int offset}) get scrollbar {
    final sb = terminal.scrollbar;
    return (total: sb.total, visible: sb.visible, offset: sb.offset);
  }

  /// Lines scrolled back from the newest, read accurately from libghostty's
  /// scrollbar so it never drifts past the actual scrollback buffer.
  int get scrolledBack {
    final sb = terminal.scrollbar;
    return math.max(0, sb.total - sb.visible - sb.offset);
  }

  /// Scrolls the view [lines] up (negative) or down.
  void scroll(int lines) {
    if (lines == 0) return;
    terminal.scrollViewport(lines);
    _cacheEpoch++;
    _repaint();
  }

  /// Jumps the viewport to a normalized scrollback position `ratio` in `[0.0, 1.0]`
  /// (`0.0` = oldest history, `1.0` = live bottom).
  void scrollToRatio(double ratio) {
    final sb = terminal.scrollbar;
    final maxOffset = math.max(0, sb.total - sb.visible);
    if (maxOffset == 0) return;
    final target = (ratio.clamp(0.0, 1.0) * maxOffset).round();
    final delta = target - sb.offset;
    if (delta == 0) return;
    terminal.scrollViewport(delta);
    _cacheEpoch++;
    _repaint();
  }

  void toBottom() {
    terminal.scrollToBottom();
    _cacheEpoch++;
    _repaint();
  }

  /// Selects the word under viewport cell `(col, row)`.
  bool selectWordAt(int col, int row) {
    if (_cols <= 0 || _rows <= 0) return false;
    final clampedCol = col.clamp(0, _cols - 1);
    final clampedRow = row.clamp(0, _rows - 1);
    try {
      final ref = vt.GridRef.at(
        terminal,
        vt.Position(row: clampedRow, col: clampedCol),
        pointTag: vt.PointTag.viewport,
      );
      final sel = terminal.selectWord(ref);
      if (sel == null) return false;
      terminal.selection = sel;
      _cacheEpoch++;
      _repaint();
      return true;
    } catch (_) {
      return false;
    }
  }

  void selectAll() {
    final sel = terminal.selectAll();
    if (sel == null) return;
    terminal.selection = sel;
    _cacheEpoch++;
    _repaint();
  }

  /// Sets an explicit selection spanning viewport cells `(startCol, startRow)`
  /// through `(endCol, endRow)` (order-independent).
  void setSelectionRange(int startCol, int startRow, int endCol, int endRow) {
    if (_cols <= 0 || _rows <= 0) return;
    try {
      final startRef = vt.GridRef.at(
        terminal,
        vt.Position(
          row: startRow.clamp(0, _rows - 1),
          col: startCol.clamp(0, _cols - 1),
        ),
        pointTag: vt.PointTag.viewport,
      );
      final endRef = vt.GridRef.at(
        terminal,
        vt.Position(
          row: endRow.clamp(0, _rows - 1),
          col: endCol.clamp(0, _cols - 1),
        ),
        pointTag: vt.PointTag.viewport,
      );
      terminal.selection = vt.Selection.fromRefs(
        start: startRef,
        end: endRef,
      ).ordered(vt.SelectionOrder.forward);
      _cacheEpoch++;
      _repaint();
    } catch (_) {
      // Ignore out-of-range grid coordinates during rapid resize/scroll.
    }
  }

  /// Moves the logical start handle of the current selection to `(col, row)`.
  void updateSelectionStart(int col, int row) {
    final sel = terminal.selection;
    if (sel == null || _cols <= 0 || _rows <= 0) return;
    try {
      final ordered = sel.ordered(vt.SelectionOrder.forward);
      final nextStart = vt.GridRef.at(
        terminal,
        vt.Position(row: row.clamp(0, _rows - 1), col: col.clamp(0, _cols - 1)),
        pointTag: vt.PointTag.viewport,
      );
      terminal.selection = vt.Selection.fromRefs(
        start: nextStart,
        end: ordered.end,
      ).ordered(vt.SelectionOrder.forward);
      _cacheEpoch++;
      _repaint();
    } catch (_) {}
  }

  /// Moves the logical end handle of the current selection to `(col, row)`.
  void updateSelectionEnd(int col, int row) {
    final sel = terminal.selection;
    if (sel == null || _cols <= 0 || _rows <= 0) return;
    try {
      final ordered = sel.ordered(vt.SelectionOrder.forward);
      final nextEnd = vt.GridRef.at(
        terminal,
        vt.Position(row: row.clamp(0, _rows - 1), col: col.clamp(0, _cols - 1)),
        pointTag: vt.PointTag.viewport,
      );
      terminal.selection = vt.Selection.fromRefs(
        start: ordered.start,
        end: nextEnd,
      ).ordered(vt.SelectionOrder.forward);
      _cacheEpoch++;
      _repaint();
    } catch (_) {}
  }

  void clearSelection() {
    if (terminal.selection == null) return;
    terminal.selection = null;
    _cacheEpoch++;
    _repaint();
  }

  /// Returns an OSC 8 hyperlink URI or plain `http(s)://` URL at viewport cell
  /// `(col, row)`, or `null` if none is there.
  String? hyperlinkAt(int col, int row) {
    if (col < 0 || row < 0 || col >= _cols || row >= _rows) return null;
    try {
      final ref = vt.GridRef.at(
        terminal,
        vt.Position(row: row, col: col),
        pointTag: vt.PointTag.viewport,
      );
      final osc = ref.hyperlinkUri;
      if (osc != null && osc.isNotEmpty) return osc;
    } catch (_) {
      // Out of bounds: fall through to plain-text URL scan.
    }
    final lines = text.split('\n');
    if (row >= lines.length) return null;
    final line = lines[row];
    for (final match in _plainUrlPattern.allMatches(line)) {
      if (col >= match.start && col < match.end) {
        return match.group(0)?.replaceAll(RegExp(r'[.,;:!?]+$'), '');
      }
    }
    return null;
  }

  /// Counts case-insensitive occurrences of [_searchQuery] on the visible grid.
  int countVisibleMatches() {
    if (_searchQuery.isEmpty) return 0;
    final lower = _searchQuery.toLowerCase();
    var count = 0;
    for (final line in text.split('\n')) {
      final hay = line.toLowerCase();
      var from = 0;
      while (true) {
        final idx = hay.indexOf(lower, from);
        if (idx < 0) break;
        count++;
        from = idx + lower.length;
      }
    }
    return count;
  }

  /// A fresh screen: the computer paints it again after a reconnect.
  void reset() {
    _syncWatchdog?.cancel();
    _syncWatchdog = null;
    _renderHeld = false;
    _clearKittyImages();
    terminal.reset();
    _cacheEpoch++;
    _repaint();
  }

  void _clearKittyImages() {
    for (final entry in _kittyImages.values) {
      entry.image.dispose();
    }
    _kittyImages.clear();
    _kittyDecoding.clear();
    _kittyPlacements = const [];
  }

  /// Snapshots visible Kitty graphics placements and asynchronously decodes any
  /// new/updated raw pixel buffers into cached GPU `ui.Image`s.
  void _syncKittyImages() {
    vt.KittyGraphics? kitty;
    try {
      kitty = vt.KittyGraphics.of(terminal);
    } catch (_) {
      return;
    }
    if (kitty == null || kitty.generation == 0) {
      if (_kittyImages.isNotEmpty || _kittyPlacements.isNotEmpty) {
        _clearKittyImages();
      }
      return;
    }
    final placements = kitty.placements();
    _kittyPlacements = placements;
    if (placements.isEmpty) {
      if (_kittyImages.isNotEmpty) _clearKittyImages();
      return;
    }
    final activeIds = <int>{};
    for (final p in placements) {
      activeIds.add(p.imageId);
      if (p.isVirtual || !p.renderInfo.viewportVisible) continue;
      final img = kitty.image(p.imageId);
      if (img == null) continue;
      final width = img.width;
      final height = img.height;
      final gen = img.generation;
      if (width <= 0 || height <= 0) continue;
      final cached = _kittyImages[p.imageId];
      if (cached != null && cached.generation == gen) continue;
      if (!_kittyDecoding.add(p.imageId)) continue;
      final rgba = _copyImageToRgba(img, width, height);
      if (rgba == null) {
        _kittyDecoding.remove(p.imageId);
        continue;
      }
      final imageId = p.imageId;
      ui.decodeImageFromPixels(rgba, width, height, ui.PixelFormat.rgba8888, (
        decoded,
      ) {
        _kittyDecoding.remove(imageId);
        if (_disposed) {
          decoded.dispose();
          return;
        }
        _kittyImages[imageId]?.image.dispose();
        _kittyImages[imageId] = (generation: gen, image: decoded);
        _repaint();
      });
    }
    final staleIds = _kittyImages.keys
        .where((id) => !activeIds.contains(id))
        .toList();
    for (final id in staleIds) {
      _kittyImages.remove(id)?.image.dispose();
    }
  }

  static Uint8List? _copyImageToRgba(
    vt.KittyImage image,
    int width,
    int height,
  ) {
    final pixels = width * height;
    if (pixels <= 0 || pixels > 16 * 1024 * 1024) return null;
    try {
      switch (image.format) {
        case vt.KittyImageFormat.rgba:
          final out = Uint8List(pixels * 4);
          image.copyPixelDataInto(out);
          return out;
        case vt.KittyImageFormat.rgb:
          final src = Uint8List(pixels * 3);
          image.copyPixelDataInto(src);
          final out = Uint8List(pixels * 4);
          for (var i = 0, j = 0; i < src.length; i += 3, j += 4) {
            out[j] = src[i];
            out[j + 1] = src[i + 1];
            out[j + 2] = src[i + 2];
            out[j + 3] = 255;
          }
          return out;
        case vt.KittyImageFormat.grayAlpha:
          final src = Uint8List(pixels * 2);
          image.copyPixelDataInto(src);
          final out = Uint8List(pixels * 4);
          for (var i = 0, j = 0; i < src.length; i += 2, j += 4) {
            final g = src[i];
            out[j] = g;
            out[j + 1] = g;
            out[j + 2] = g;
            out[j + 3] = src[i + 1];
          }
          return out;
        case vt.KittyImageFormat.gray:
          final src = Uint8List(pixels);
          image.copyPixelDataInto(src);
          final out = Uint8List(pixels * 4);
          for (var i = 0, j = 0; i < src.length; i++, j += 4) {
            final g = src[i];
            out[j] = g;
            out[j + 1] = g;
            out[j + 2] = g;
            out[j + 3] = 255;
          }
          return out;
        case vt.KittyImageFormat.png:
          return null;
      }
    } catch (_) {
      return null;
    }
  }

  /// The screen as text, a line per row (what a reader or a test sees).
  String get text {
    final state = vt.RenderState();
    final rows = vt.RowIterator();
    final cells = vt.CellIterator();
    try {
      state.update(terminal);
      rows.reset(state);
      final lines = <String>[];
      while (rows.next()) {
        cells.reset(rows);
        final line = StringBuffer();
        while (cells.next()) {
          if (cells.wide == vt.CellWidth.spacerTail ||
              cells.wide == vt.CellWidth.spacerHead) {
            continue;
          }
          line.write(cells.hasText ? cells.content : ' ');
        }
        lines.add(line.toString().trimRight());
      }
      return lines.join('\n');
    } finally {
      cells.dispose();
      rows.dispose();
      state.dispose();
    }
  }

  /// Recorded row pictures owned by this controller so they are disposed
  /// cleanly when the terminal closes or its metrics/theme change.
  final List<ui.Picture?> _rowPictures = [];
  double? _cachedCellWidth;
  int? _cachedFg;
  int? _cachedBg;
  int? _cachedScrollOffset;
  int? _cachedScrollTotal;
  int? _cachedCols;
  int? _cachedRows;
  int? _cachedStateId;
  int _cachedEpoch = -1;

  bool _prepareRowCache(
    double cellWidth,
    int fg,
    int bg,
    int scrollOffset,
    int scrollTotal,
    int cols,
    int rows,
    int stateId,
  ) {
    final stale =
        _cachedCellWidth != cellWidth ||
        _cachedFg != fg ||
        _cachedBg != bg ||
        _cachedScrollOffset != scrollOffset ||
        _cachedScrollTotal != scrollTotal ||
        _cachedCols != cols ||
        _cachedRows != rows ||
        _cachedStateId != stateId ||
        _cachedEpoch != _cacheEpoch;
    if (stale) {
      _clearRowPictures();
      _cachedCellWidth = cellWidth;
      _cachedFg = fg;
      _cachedBg = bg;
      _cachedScrollOffset = scrollOffset;
      _cachedScrollTotal = scrollTotal;
      _cachedCols = cols;
      _cachedRows = rows;
      _cachedStateId = stateId;
      _cachedEpoch = _cacheEpoch;
    }
    return stale;
  }

  void _trimRowPictures(int count) {
    while (_rowPictures.length > count) {
      _rowPictures.removeLast()?.dispose();
    }
  }

  void _clearRowPictures() {
    for (final picture in _rowPictures) {
      picture?.dispose();
    }
    _rowPictures.clear();
  }

  /// At most one paint per vsync: a burst of frames coalesces into one.
  void _repaint() {
    if (_scheduled) return;
    _scheduled = true;
    final scheduler = SchedulerBinding.instance;
    if (scheduler.schedulerPhase == SchedulerPhase.idle) {
      scheduler.scheduleFrame();
    }
    scheduler.addPostFrameCallback((_) {
      _scheduled = false;
      if (!_disposed) notifyListeners();
    });
  }

  bool _disposed = false;

  @override
  void dispose() {
    _disposed = true;
    _syncWatchdog?.cancel();
    _clearKittyImages();
    _clearRowPictures();
    _keyEvent.dispose();
    _keyEncoder.dispose();
    terminal.dispose();
    stats.dispose();
    super.dispose();
  }
}

/// Paints [controller]'s screen; when [fixed] is false, sizes the grid to
/// fit the view and reports each change through [onResize].
class GhosttyView extends StatefulWidget {
  const GhosttyView({
    super.key,
    required this.controller,
    required this.fontSize,
    this.fixed = false,
    required this.onResize,
  });

  final GhosttyController controller;
  final double fontSize;

  /// Draws the controller's own grid at its natural size (a herdr pane's
  /// screen, sized on the computer) instead of fitting a grid to the view.
  final bool fixed;

  /// The grid this view holds, once laid out and whenever it changes.
  final void Function(int cols, int rows) onResize;

  @override
  State<GhosttyView> createState() => _GhosttyViewState();
}

class _GhosttyViewState extends State<GhosttyView> {
  final _state = vt.RenderState();
  final _rows = vt.RowIterator();
  final _cells = vt.CellIterator();
  bool _forceReport = false;

  @override
  void didUpdateWidget(covariant GhosttyView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.fixed && !widget.fixed) {
      _forceReport = true;
    }
  }

  @override
  void dispose() {
    _cells.dispose();
    _rows.dispose();
    _state.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final dark = Theme.of(context).brightness == Brightness.dark;
    widget.controller.applyTheme(
      foreground: colors.text,
      background: colors.bg,
      cursor: colors.text,
      dark: dark,
    );
    final metrics = _CellMetrics.of(widget.fontSize);
    if (widget.fixed) {
      final c = widget.controller;
      return RepaintBoundary(
        child: CustomPaint(
          size: Size(
            kTerminalHorizontalInset * 2 + c.cols * metrics.width,
            c.rows * metrics.height,
          ),
          painter: _GhosttyPainter(
            controller: c,
            state: _state,
            rows: _rows,
            cells: _cells,
            metrics: metrics,
            foreground: colors.text,
            background: colors.bg,
            cursor: colors.text,
            selectionColor: colors.accent.withValues(alpha: .28),
            matchColor: colors.warning.withValues(alpha: .36),
          ),
        ),
      );
    }
    return LayoutBuilder(
      builder: (context, constraints) {
        final cols = math.max(
          10,
          ((constraints.maxWidth - kTerminalHorizontalInset * 2) /
                  metrics.width)
              .floor(),
        );
        final rows = math.max(
          4,
          (constraints.maxHeight / metrics.height).floor(),
        );
        if (_forceReport ||
            cols != widget.controller.cols ||
            rows != widget.controller.rows) {
          _forceReport = false;
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (!mounted) return;
            widget.controller.resize(cols, rows, metrics.width, metrics.height);
            widget.onResize(cols, rows);
          });
        }
        // Drags are the page's: they turn the program's wheel, or scroll
        // this view's history.
        return RepaintBoundary(
          child: CustomPaint(
            size: Size(constraints.maxWidth, constraints.maxHeight),
            painter: _GhosttyPainter(
              controller: widget.controller,
              state: _state,
              rows: _rows,
              cells: _cells,
              metrics: metrics,
              foreground: colors.text,
              background: colors.bg,
              cursor: colors.text,
              selectionColor: colors.accent.withValues(alpha: .28),
              matchColor: colors.warning.withValues(alpha: .36),
            ),
          ),
        );
      },
    );
  }
}

/// A cell's size, from the mono face at a font size.
class _CellMetrics {
  const _CellMetrics(this.width, this.height, this.style);

  static final _cache = <double, _CellMetrics>{};

  factory _CellMetrics.of(double fontSize) {
    final cached = _cache[fontSize];
    if (cached != null) return cached;
    final style = TextStyle(
      fontFamily: kMonoFamily,
      // Icons from Nerd Fonts, CJK, emoji, then the symbol blocks TUIs
      // draw with (Claude Code's ⏵⏵ mode marks, arrows, boxes).
      fontFamilyFallback: const [
        'Symbols Nerd Font Mono',
        // Bundled: Claude Code's ⏵⏵, ❯, ● and the like.
        'Noto Sans Symbols 2',
        'Noto Sans Mono CJK SC',
        'Noto Color Emoji',
      ],
      fontSize: fontSize,
      height: 1.2,
    );
    final probe = TextPainter(
      text: TextSpan(text: 'M', style: style),
      textDirection: TextDirection.ltr,
    )..layout();
    final metrics = _CellMetrics(probe.width, probe.height, style);
    probe.dispose();
    if (_cache.length >= 16) _cache.remove(_cache.keys.first);
    return _cache[fontSize] = metrics;
  }

  final double width;
  final double height;
  final TextStyle style;
}

class _GhosttyPainter extends CustomPainter {
  _GhosttyPainter({
    required this.controller,
    required this.state,
    required this.rows,
    required this.cells,
    required this.metrics,
    required this.foreground,
    required this.background,
    required this.cursor,
    required this.selectionColor,
    required this.matchColor,
  }) : super(repaint: controller);

  final GhosttyController controller;
  final vt.RenderState state;
  final vt.RowIterator rows;
  final vt.CellIterator cells;
  final _CellMetrics metrics;
  final Color foreground;
  final Color background;
  final Color cursor;
  final Color selectionColor;
  final Color matchColor;

  /// Laid-out glyphs by text and style.
  static final _glyphs = <(String, int, bool, bool, double), ui.Paragraph>{};

  int _resolveCellColor(
    vt.CellColor? color,
    List<vt.RgbColor> palette,
    int fallback,
  ) => switch (color) {
    vt.RgbColor() => color.toArgb32,
    vt.PaletteColor(:final index) when index >= 0 && index < palette.length =>
      palette[index].toArgb32,
    _ => fallback,
  };

  @override
  void paint(Canvas canvas, Size size) {
    final watch = Stopwatch()..start();
    final dirty = state.update(controller.terminal);
    final termColors = state.colors;
    final defaultFg = termColors.foreground.toArgb32;
    final defaultBg = termColors.background.toArgb32;
    final palette = termColors.palette;

    // Paint viewport background if OSC 11 or desktop theme changed it from the scaffold bg.
    if (defaultBg != background.toARGB32()) {
      canvas.drawRect(Offset.zero & size, Paint()..color = Color(defaultBg));
    }

    controller._syncKittyImages();
    _paintKittyLayer(canvas, size, belowText: true);

    // A new text size, theme, scroll offset, grid size, selection, or search
    // query invalidates cached row pictures so scrolled viewports never show
    // stale or repeated rows.
    final sb = controller.scrollbar;
    final stale = controller._prepareRowCache(
      metrics.width,
      defaultFg,
      defaultBg,
      sb.offset,
      sb.total,
      controller.cols,
      controller.rows,
      identityHashCode(state),
    );
    final pictures = controller._rowPictures;
    final full =
        stale || dirty == vt.DirtyState.full || controller.scrolledBack > 0;
    final queryLower = controller.searchQuery.toLowerCase();
    rows.reset(state);
    var y = 0;
    while (rows.next()) {
      while (pictures.length <= y) {
        pictures.add(null);
      }
      if (full || rows.dirty || pictures[y] == null) {
        pictures[y]?.dispose();
        pictures[y] = _recordRow(defaultFg, defaultBg, palette, queryLower);
        rows.dirty = false;
      }
      canvas.drawPicture(pictures[y]!);
      canvas.translate(0, metrics.height);
      y++;
    }
    controller._trimRowPictures(y);
    canvas.translate(0, -metrics.height * y);
    state.dirty = vt.DirtyState.clean;
    _paintKittyLayer(canvas, size, belowText: false);
    _paintCursor(canvas, termColors.cursor?.toArgb32 ?? cursor.toARGB32());
    controller.stats.painted(watch.elapsed);
  }

  void _paintKittyLayer(Canvas canvas, Size size, {required bool belowText}) {
    final placements = controller._kittyPlacements;
    if (placements.isEmpty) return;
    final matching = <vt.KittyPlacement>[
      for (final p in placements)
        if (!p.isVirtual &&
            p.renderInfo.viewportVisible &&
            (p.z < 0) == belowText &&
            controller._kittyImages.containsKey(p.imageId))
          p,
    ];
    if (matching.isEmpty) return;
    matching.sort((a, b) => a.z.compareTo(b.z));
    final paint = Paint()..filterQuality = FilterQuality.medium;
    canvas.save();
    canvas.clipRect(Offset.zero & size);
    for (final p in matching) {
      final entry = controller._kittyImages[p.imageId];
      if (entry == null) continue;
      final image = entry.image;
      final info = p.renderInfo;
      final srcW = info.sourceWidth > 0
          ? info.sourceWidth.toDouble()
          : image.width.toDouble();
      final srcH = info.sourceHeight > 0
          ? info.sourceHeight.toDouble()
          : image.height.toDouble();
      final src = Rect.fromLTWH(
        info.sourceX.toDouble().clamp(0, image.width.toDouble()),
        info.sourceY.toDouble().clamp(0, image.height.toDouble()),
        srcW.clamp(1, image.width.toDouble()),
        srcH.clamp(1, image.height.toDouble()),
      );
      final dstW = info.gridCols > 0
          ? info.gridCols * metrics.width
          : info.pixelWidth.toDouble();
      final dstH = info.gridRows > 0
          ? info.gridRows * metrics.height
          : info.pixelHeight.toDouble();
      if (dstW <= 0 || dstH <= 0) continue;
      final dst = Rect.fromLTWH(
        kTerminalHorizontalInset +
            info.viewportCol * metrics.width +
            p.xOffset.toDouble(),
        info.viewportRow * metrics.height + p.yOffset.toDouble(),
        dstW,
        dstH,
      );
      canvas.drawImageRect(image, src, dst, paint);
    }
    canvas.restore();
  }

  void _paintCursor(Canvas canvas, int cursorArgb) {
    final at = state.cursor;
    if (!at.visible || !at.viewportHasValue) return;
    final x = kTerminalHorizontalInset + at.viewportX * metrics.width;
    final y = at.viewportY * metrics.height;
    final w = metrics.width;
    final h = metrics.height;
    final c = Color(cursorArgb);
    switch (at.visualStyle) {
      case vt.CursorShape.bar:
        canvas.drawRect(
          Rect.fromLTWH(x, y + 1, 2.0, math.max(2, h - 2)),
          Paint()..color = c,
        );
      case vt.CursorShape.underline:
        canvas.drawRect(
          Rect.fromLTWH(x, y + h - 2.2, w, 2.0),
          Paint()..color = c,
        );
      case vt.CursorShape.blockHollow:
        canvas.drawRect(
          Rect.fromLTWH(x + 0.75, y + 0.75, w - 1.5, h - 1.5),
          Paint()
            ..color = c
            ..style = PaintingStyle.stroke
            ..strokeWidth = 1.5,
        );
      case vt.CursorShape.block:
        canvas.drawRect(
          Rect.fromLTWH(x, y, w, h),
          Paint()..color = c.withValues(alpha: .55),
        );
    }
  }

  ui.Picture _recordRow(
    int defaultFg,
    int defaultBg,
    List<vt.RgbColor> palette,
    String queryLower,
  ) {
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);
    final rowBuf = queryLower.isNotEmpty ? StringBuffer() : null;
    final matchCols = <int>{};

    // Pass 1: collect cell descriptors so we can merge contiguous backgrounds
    // (eliminating hairline subpixel seams) and run search matching on the row.
    final bgRuns = <({double left, double right, int color})>[];
    final selectedCols = <({double left, double right})>[];
    final drawCells =
        <
          ({
            int col,
            double x,
            double width,
            int fg,
            int codepoint,
            String text,
            bool hasText,
            vt.Style style,
            bool hasHyperlink,
          })
        >[];

    cells.reset(rows);
    while (cells.next()) {
      if (cells.wide == vt.CellWidth.spacerTail ||
          cells.wide == vt.CellWidth.spacerHead) {
        continue;
      }
      final span = cells.wide == vt.CellWidth.wide ? 2 : 1;
      final x = kTerminalHorizontalInset + cells.col * metrics.width;
      final width = metrics.width * span;
      final style = cells.style;
      var fg = cells.foregroundArgb;
      var bg = cells.backgroundArgb;
      if (style.inverse) {
        // Properly invert default foreground onto background as well.
        (fg, bg) = (bg ?? defaultBg, fg ?? defaultFg);
      }
      if (bg != null) {
        if (bgRuns.isNotEmpty &&
            bgRuns.last.color == bg &&
            (bgRuns.last.right - x).abs() < 0.5) {
          final prev = bgRuns.removeLast();
          bgRuns.add((left: prev.left, right: x + width, color: bg));
        } else {
          bgRuns.add((left: x, right: x + width, color: bg));
        }
      }
      if (cells.isSelected) {
        selectedCols.add((left: x, right: x + width));
      }
      var fgColor = fg ?? defaultFg;
      if (style.faint) {
        fgColor = Color(fgColor).withValues(alpha: .56).toARGB32();
      }
      final hasText = cells.hasText && !style.invisible;
      final text = hasText ? cells.content : '';
      if (rowBuf != null) {
        rowBuf.write(hasText ? text : ' ');
      }
      if (hasText ||
          style.underline != vt.UnderlineStyle.none ||
          style.strikethrough ||
          style.overline ||
          cells.hasHyperlink) {
        drawCells.add((
          col: cells.col,
          x: x,
          width: width,
          fg: fgColor,
          codepoint: hasText ? cells.codepoint : 0,
          text: text,
          hasText: hasText,
          style: style,
          hasHyperlink: cells.hasHyperlink,
        ));
      }
    }

    if (rowBuf != null && queryLower.isNotEmpty) {
      final line = rowBuf.toString().toLowerCase();
      var from = 0;
      while (true) {
        final idx = line.indexOf(queryLower, from);
        if (idx < 0) break;
        for (var c = idx; c < idx + queryLower.length; c++) {
          matchCols.add(c);
        }
        from = idx + queryLower.length;
      }
    }

    // Paint merged background rectangles (slight +0.35 overlap prevents DPR gaps).
    final bgPaint = Paint();
    for (final run in bgRuns) {
      bgPaint.color = Color(run.color);
      canvas.drawRect(
        Rect.fromLTRB(run.left, 0, run.right + 0.35, metrics.height + 0.35),
        bgPaint,
      );
    }

    // Paint search match highlights.
    if (matchCols.isNotEmpty) {
      final mPaint = Paint()..color = matchColor;
      for (final col in matchCols) {
        final x = kTerminalHorizontalInset + col * metrics.width;
        canvas.drawRect(
          Rect.fromLTWH(x, 0, metrics.width, metrics.height),
          mPaint,
        );
      }
    }

    // Paint selection highlights.
    if (selectedCols.isNotEmpty) {
      final sPaint = Paint()..color = selectionColor;
      for (final sel in selectedCols) {
        canvas.drawRect(
          Rect.fromLTRB(sel.left, 0, sel.right + 0.35, metrics.height),
          sPaint,
        );
      }
    }

    // Pass 2: paint glyphs, procedural box-drawing/block elements, and text decorations.
    for (final cell in drawCells) {
      if (cell.hasText) {
        if (!_drawProceduralBoxOrBlock(
          canvas,
          cell.codepoint,
          cell.x,
          cell.width,
          metrics.height,
          Color(cell.fg),
        )) {
          final glyph = _glyph(
            cell.text,
            cell.fg,
            cell.style.bold,
            cell.style.italic,
          );
          final natural = glyph.maxIntrinsicWidth;
          canvas.save();
          canvas.translate(cell.x, 0);
          if (natural > cell.width + .5) {
            canvas.scale(cell.width / natural, 1);
          }
          canvas.drawParagraph(glyph, Offset.zero);
          canvas.restore();
        }
      }

      final underline = cell.style.underline;
      if (underline != vt.UnderlineStyle.none || cell.hasHyperlink) {
        final ulColor = cell.style.underlineColor != null
            ? _resolveCellColor(cell.style.underlineColor, palette, cell.fg)
            : cell.fg;
        _drawUnderline(
          canvas,
          cell.x,
          cell.width,
          metrics.height,
          Color(ulColor),
          underline != vt.UnderlineStyle.none
              ? underline
              : vt.UnderlineStyle.dotted,
        );
      }
      if (cell.style.strikethrough) {
        final yMid = metrics.height * 0.52;
        canvas.drawLine(
          Offset(cell.x, yMid),
          Offset(cell.x + cell.width, yMid),
          Paint()
            ..color = Color(cell.fg)
            ..strokeWidth = 1.0,
        );
      }
      if (cell.style.overline) {
        canvas.drawLine(
          Offset(cell.x, 0.8),
          Offset(cell.x + cell.width, 0.8),
          Paint()
            ..color = Color(cell.fg)
            ..strokeWidth = 1.0,
        );
      }
    }

    return recorder.endRecording();
  }

  void _drawUnderline(
    Canvas canvas,
    double x,
    double w,
    double h,
    Color color,
    vt.UnderlineStyle style,
  ) {
    final y = h - 1.5;
    final paint = Paint()
      ..color = color
      ..strokeWidth = 1.0
      ..style = PaintingStyle.stroke;
    switch (style) {
      case vt.UnderlineStyle.none:
        return;
      case vt.UnderlineStyle.single:
        canvas.drawLine(Offset(x, y), Offset(x + w, y), paint);
      case vt.UnderlineStyle.double:
        canvas.drawLine(Offset(x, y - 1.6), Offset(x + w, y - 1.6), paint);
        canvas.drawLine(Offset(x, y), Offset(x + w, y), paint);
      case vt.UnderlineStyle.dotted:
        for (var dx = 0.0; dx < w; dx += 3.0) {
          canvas.drawLine(
            Offset(x + dx, y),
            Offset(math.min(x + w, x + dx + 1.2), y),
            paint,
          );
        }
      case vt.UnderlineStyle.dashed:
        canvas.drawLine(Offset(x + 0.5, y), Offset(x + w * 0.65, y), paint);
      case vt.UnderlineStyle.curly:
        final path = Path()..moveTo(x, y);
        final mid = x + w / 2;
        path
          ..quadraticBezierTo(x + w * 0.25, y - 2.0, mid, y)
          ..quadraticBezierTo(x + w * 0.75, y + 2.0, x + w, y);
        canvas.drawPath(path, paint);
    }
  }

  /// Procedurally paints common Unicode box-drawing (`U+2500..U+257F`) and
  /// block elements (`U+2580..U+259F`) to exact cell bounds so TUI borders
  /// and progress bars connect seamlessly with zero row-height gaps.
  bool _drawProceduralBoxOrBlock(
    Canvas canvas,
    int cp,
    double x,
    double w,
    double h,
    Color color,
  ) {
    if (cp < 0x2500 || cp > 0x259F) return false;

    // Block elements U+2580..U+259F
    if (cp >= 0x2580 && cp <= 0x259F) {
      final fill = Paint()..color = color;
      if (cp == 0x2588) {
        // Full block █
        canvas.drawRect(Rect.fromLTWH(x, 0, w + 0.35, h + 0.35), fill);
        return true;
      }
      if (cp == 0x2580) {
        // Upper half ▀
        canvas.drawRect(Rect.fromLTWH(x, 0, w + 0.35, h / 2), fill);
        return true;
      }
      if (cp >= 0x2581 && cp <= 0x2587) {
        // Lower 1/8..7/8 blocks ▁..▇
        final frac = (cp - 0x2580) / 8.0;
        final bh = h * frac;
        canvas.drawRect(Rect.fromLTWH(x, h - bh, w + 0.35, bh + 0.35), fill);
        return true;
      }
      if (cp >= 0x2589 && cp <= 0x258F) {
        // Left 7/8..1/8 blocks ▉..▏
        final frac = (0x2590 - cp) / 8.0;
        canvas.drawRect(Rect.fromLTWH(x, 0, w * frac, h + 0.35), fill);
        return true;
      }
      if (cp == 0x2590) {
        // Right half ▐
        canvas.drawRect(
          Rect.fromLTWH(x + w / 2, 0, w / 2 + 0.35, h + 0.35),
          fill,
        );
        return true;
      }
      if (cp == 0x2591 || cp == 0x2592 || cp == 0x2593) {
        // Light/medium/dark shade ░▒▓
        final alpha = cp == 0x2591 ? 0.25 : (cp == 0x2592 ? 0.5 : 0.75);
        canvas.drawRect(
          Rect.fromLTWH(x, 0, w + 0.35, h + 0.35),
          Paint()..color = color.withValues(alpha: color.a * alpha),
        );
        return true;
      }
      return false;
    }

    // Common light, heavy, rounded, and double box-drawing characters.
    final cx = x + w / 2;
    final cy = h / 2;
    final light = math.max(1.0, (metrics.style.fontSize ?? 13) * 0.085);
    final heavy = light * 1.9;
    Paint stroke(double sw) => Paint()
      ..color = color
      ..strokeWidth = sw
      ..style = PaintingStyle.stroke
      ..strokeCap = StrokeCap.square;

    void segs({
      double up = 0,
      double down = 0,
      double left = 0,
      double right = 0,
    }) {
      if (up > 0) canvas.drawLine(Offset(cx, 0), Offset(cx, cy), stroke(up));
      if (down > 0) {
        canvas.drawLine(Offset(cx, cy), Offset(cx, h), stroke(down));
      }
      if (left > 0) {
        canvas.drawLine(Offset(x, cy), Offset(cx, cy), stroke(left));
      }
      if (right > 0) {
        canvas.drawLine(Offset(cx, cy), Offset(x + w, cy), stroke(right));
      }
    }

    switch (cp) {
      case 0x2500: // ─
        canvas.drawLine(Offset(x, cy), Offset(x + w, cy), stroke(light));
        return true;
      case 0x2501: // ━
        canvas.drawLine(Offset(x, cy), Offset(x + w, cy), stroke(heavy));
        return true;
      case 0x2502: // │
        canvas.drawLine(Offset(cx, 0), Offset(cx, h), stroke(light));
        return true;
      case 0x2503: // ┃
        canvas.drawLine(Offset(cx, 0), Offset(cx, h), stroke(heavy));
        return true;
      case 0x250C: // ┌
        segs(down: light, right: light);
        return true;
      case 0x250F: // ┏
        segs(down: heavy, right: heavy);
        return true;
      case 0x2510: // ┐
        segs(down: light, left: light);
        return true;
      case 0x2513: // ┓
        segs(down: heavy, left: heavy);
        return true;
      case 0x2514: // └
        segs(up: light, right: light);
        return true;
      case 0x2517: // ┗
        segs(up: heavy, right: heavy);
        return true;
      case 0x2518: // ┘
        segs(up: light, left: light);
        return true;
      case 0x251B: // ┛
        segs(up: heavy, left: heavy);
        return true;
      case 0x251C: // ├
        segs(up: light, down: light, right: light);
        return true;
      case 0x2523: // ┣
        segs(up: heavy, down: heavy, right: heavy);
        return true;
      case 0x2524: // ┤
        segs(up: light, down: light, left: light);
        return true;
      case 0x252B: // ┫
        segs(up: heavy, down: heavy, left: heavy);
        return true;
      case 0x252C: // ┬
        segs(left: light, right: light, down: light);
        return true;
      case 0x2533: // ┳
        segs(left: heavy, right: heavy, down: heavy);
        return true;
      case 0x2534: // ┴
        segs(left: light, right: light, up: light);
        return true;
      case 0x253B: // ┻
        segs(left: heavy, right: heavy, up: heavy);
        return true;
      case 0x253C: // ┼
        segs(up: light, down: light, left: light, right: light);
        return true;
      case 0x254B: // ╋
        segs(up: heavy, down: heavy, left: heavy, right: heavy);
        return true;
      case 0x256D: // ╭ rounded top-left
        final r = math.min(w, h) * 0.45;
        final p = Path()
          ..moveTo(cx, h)
          ..lineTo(cx, cy + r)
          ..quadraticBezierTo(cx, cy, cx + r, cy)
          ..lineTo(x + w, cy);
        canvas.drawPath(p, stroke(light));
        return true;
      case 0x256E: // ╮ rounded top-right
        final r = math.min(w, h) * 0.45;
        final p = Path()
          ..moveTo(x, cy)
          ..lineTo(cx - r, cy)
          ..quadraticBezierTo(cx, cy, cx, cy + r)
          ..lineTo(cx, h);
        canvas.drawPath(p, stroke(light));
        return true;
      case 0x256F: // ╯ rounded bottom-right
        final r = math.min(w, h) * 0.45;
        final p = Path()
          ..moveTo(cx, 0)
          ..lineTo(cx, cy - r)
          ..quadraticBezierTo(cx, cy, cx - r, cy)
          ..lineTo(x, cy);
        canvas.drawPath(p, stroke(light));
        return true;
      case 0x2570: // ╰ rounded bottom-left
        final r = math.min(w, h) * 0.45;
        final p = Path()
          ..moveTo(cx, 0)
          ..lineTo(cx, cy - r)
          ..quadraticBezierTo(cx, cy, cx + r, cy)
          ..lineTo(x + w, cy);
        canvas.drawPath(p, stroke(light));
        return true;
      case 0x2550: // ═
        final d = light * 1.4;
        canvas.drawLine(
          Offset(x, cy - d),
          Offset(x + w, cy - d),
          stroke(light),
        );
        canvas.drawLine(
          Offset(x, cy + d),
          Offset(x + w, cy + d),
          stroke(light),
        );
        return true;
      case 0x2551: // ║
        final d = light * 1.4;
        canvas.drawLine(Offset(cx - d, 0), Offset(cx - d, h), stroke(light));
        canvas.drawLine(Offset(cx + d, 0), Offset(cx + d, h), stroke(light));
        return true;
      default:
        return false;
    }
  }

  ui.Paragraph _glyph(String text, int color, bool bold, bool italic) {
    // Shared by every terminal: its size is part of what it is, or a glyph
    // laid out at another page's (or a pinch's) size is drawn here.
    final key = (text, color, bold, italic, metrics.style.fontSize ?? 0);
    final hit = _glyphs.remove(key);
    if (hit != null) return _glyphs[key] = hit;
    final s = metrics.style;
    final builder =
        ui.ParagraphBuilder(
            ui.ParagraphStyle(
              fontFamily: s.fontFamily,
              fontSize: s.fontSize,
              height: s.height,
              maxLines: 1,
            ),
          )
          ..pushStyle(
            ui.TextStyle(
              color: Color(color),
              fontFamily: s.fontFamily,
              fontFamilyFallback: s.fontFamilyFallback,
              fontSize: s.fontSize,
              height: s.height,
              fontWeight: bold ? FontWeight.w700 : FontWeight.w400,
              fontStyle: italic ? FontStyle.italic : FontStyle.normal,
            ),
          )
          ..addText(text);
    final paragraph = builder.build()
      ..layout(const ui.ParagraphConstraints(width: double.infinity));
    _glyphs[key] = paragraph;
    while (_glyphs.length > 4096) {
      _glyphs.remove(_glyphs.keys.first)?.dispose();
    }
    return paragraph;
  }

  @override
  bool shouldRepaint(_GhosttyPainter old) =>
      old.metrics.width != metrics.width ||
      old.metrics.height != metrics.height ||
      old.foreground != foreground ||
      old.background != background ||
      old.cursor != cursor;
}
