/// The terminal engine: Ghostty's libghostty-vt keeps the screen
/// (parsing, scrollback, modes), and this view paints it.
///
/// Painting follows the research notes: rows the engine reports unchanged
/// are replayed from a recorded picture, so an idle or slowly changing
/// screen costs almost nothing; each glyph is laid out once per style and
/// cached; and every glyph is placed in its cells and squeezed to fit them,
/// so Nerd Font icons and wide characters line up as on the computer.
library;

import 'dart:async';
import 'dart:collection';
import 'dart:math' as math;
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:app/ui/core/themes/themes.dart';
import 'package:flutter/material.dart';
import 'package:flutter/scheduler.dart';
import 'package:libghostty/libghostty.dart' as vt;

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

/// The engine, fed bytes from the computer; answers it writes (cursor
/// reports, device attributes) go to [onOutput].
class GhosttyController extends ChangeNotifier {
  GhosttyController({required this.onOutput, int scrollback = 10000}) {
    terminal
      ..scrollbackMaxLines = scrollback
      ..onWritePty = (data) => onOutput(String.fromCharCodes(data));
  }

  final void Function(String) onOutput;
  final vt.Terminal terminal = vt.Terminal(cols: 80, rows: 24);
  final stats = TerminalStats();
  bool _scheduled = false;
  Timer? _syncWatchdog;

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

  void write(Uint8List bytes) {
    final watch = Stopwatch()..start();
    terminal.write(bytes);
    stats.wrote(bytes.length, watch.elapsed);
    // Honor DEC 2026 synchronized output: defer painting until the program
    // finishes its atomic frame (with a 120 ms safety cap).
    if (syncOutput) {
      _syncWatchdog ??= Timer(const Duration(milliseconds: 120), () {
        _syncWatchdog = null;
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
    _repaint();
  }

  /// Lines scrolled back from the newest, as far as this view knows.
  int get scrolledBack => _back;
  int _back = 0;

  /// Scrolls the view [lines] up (negative) or down.
  void scroll(int lines) {
    if (lines == 0) return;
    terminal.scrollViewport(lines);
    _back = math.max(0, _back - lines);
    _repaint();
  }

  void toBottom() {
    terminal.scrollToBottom();
    _back = 0;
    _repaint();
  }

  /// A fresh screen: the computer paints it again after a reconnect.
  void reset() {
    _syncWatchdog?.cancel();
    _syncWatchdog = null;
    terminal.reset();
    _back = 0;
    _repaint();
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
          if (cells.wide == vt.CellWidth.spacerTail) continue;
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

  bool _disposed = false;
  (double, int, int)? _rowCacheKey;
  final List<ui.Picture?> _rowPictures = [];

  /// Prepares the per-row Picture cache for the given cell width and theme
  /// colors, disposing stale GPU pictures whenever metrics or theme change.
  bool _prepareRowCache(double width, int fg, int bg) {
    final key = (width, fg, bg);
    if (_rowCacheKey == key) return false;
    _clearRowPictures();
    _rowCacheKey = key;
    return true;
  }

  void _clearRowPictures() {
    for (final picture in _rowPictures) {
      picture?.dispose();
    }
    _rowPictures.clear();
    _rowCacheKey = null;
  }

  /// At most one paint per frame, however many writes came in.
  void _repaint() {
    if (_scheduled || _disposed) return;
    _scheduled = true;
    SchedulerBinding.instance.scheduleFrameCallback((_) {
      _scheduled = false;
      if (!_disposed) notifyListeners();
    });
    SchedulerBinding.instance.scheduleFrame();
  }

  @override
  void dispose() {
    _disposed = true;
    _syncWatchdog?.cancel();
    _syncWatchdog = null;
    _clearRowPictures();
    terminal.dispose();
    stats.dispose();
    super.dispose();
  }
}

class GhosttyView extends StatefulWidget {
  const GhosttyView({
    super.key,
    required this.controller,
    required this.fontSize,
    required this.onResize,
    this.fixed = false,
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
    final metrics = _CellMetrics.of(widget.fontSize);
    if (widget.fixed) {
      final c = widget.controller;
      return RepaintBoundary(
        child: CustomPaint(
          size: Size(12 + c.cols * metrics.width, c.rows * metrics.height),
          painter: _GhosttyPainter(
            controller: c,
            state: _state,
            rows: _rows,
            cells: _cells,
            metrics: metrics,
            foreground: colors.text,
            background: colors.bg,
            cursor: colors.text,
          ),
        ),
      );
    }
    return LayoutBuilder(
      builder: (context, constraints) {
        final cols = math.max(
          10,
          ((constraints.maxWidth - 12) / metrics.width).floor(),
        );
        final rows = math.max(
          4,
          (constraints.maxHeight / metrics.height).floor(),
        );
        if (cols != widget.controller.cols || rows != widget.controller.rows) {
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
  }) : super(repaint: controller);

  final GhosttyController controller;
  final vt.RenderState state;
  final vt.RowIterator rows;
  final vt.CellIterator cells;
  final _CellMetrics metrics;
  final Color foreground;
  final Color background;
  final Color cursor;

  /// Laid-out glyphs by text and style.
  static final _glyphs = <(String, int, bool, bool, double), ui.Paragraph>{};

  @override
  void paint(Canvas canvas, Size size) {
    final watch = Stopwatch()..start();
    final dirty = state.update(controller.terminal);
    // A new text size or theme color draws every row again.
    final stale = controller._prepareRowCache(
      metrics.width,
      foreground.toARGB32(),
      background.toARGB32(),
    );
    final pictures = controller._rowPictures;
    final full = stale || dirty == vt.DirtyState.full;
    rows.reset(state);
    var y = 0;
    while (rows.next()) {
      while (pictures.length <= y) {
        pictures.add(null);
      }
      if (full || rows.dirty || pictures[y] == null) {
        pictures[y]?.dispose();
        pictures[y] = _recordRow();
        rows.dirty = false;
      }
      canvas.drawPicture(pictures[y]!);
      canvas.translate(0, metrics.height);
      y++;
    }
    canvas.translate(0, -metrics.height * y);
    state.dirty = vt.DirtyState.clean;
    final at = state.cursor;
    if (at.visible && at.viewportHasValue) {
      canvas.drawRect(
        Rect.fromLTWH(
          6 + at.viewportX * metrics.width,
          at.viewportY * metrics.height,
          metrics.width,
          metrics.height,
        ),
        Paint()..color = cursor.withValues(alpha: .55),
      );
    }
    controller.stats.painted(watch.elapsed);
  }

  ui.Picture _recordRow() {
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);
    cells.reset(rows);
    while (cells.next()) {
      if (cells.wide == vt.CellWidth.spacerTail) continue;
      final span = cells.wide == vt.CellWidth.wide ? 2 : 1;
      final x = 6 + cells.col * metrics.width;
      final width = metrics.width * span;
      final style = cells.style;
      var fg = cells.foregroundArgb;
      var bg = cells.backgroundArgb;
      if (style.inverse) (fg, bg) = (bg ?? background.toARGB32(), fg);
      if (bg != null) {
        canvas.drawRect(
          Rect.fromLTWH(x, 0, width, metrics.height),
          Paint()..color = Color(bg),
        );
      }
      if (!cells.hasText || style.invisible) continue;
      final color = fg ?? foreground.toARGB32();
      final glyph = _glyph(cells.content, color, style.bold, style.italic);
      // Into its cells: squeezed when the font draws it wider.
      final natural = glyph.maxIntrinsicWidth;
      canvas.save();
      canvas.translate(x, 0);
      if (natural > width + .5) canvas.scale(width / natural, 1);
      canvas.drawParagraph(glyph, Offset.zero);
      canvas.restore();
    }
    return recorder.endRecording();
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
      old.foreground != foreground ||
      old.background != background;
}
