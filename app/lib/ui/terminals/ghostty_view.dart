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

part 'ghostty_painter.dart';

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
