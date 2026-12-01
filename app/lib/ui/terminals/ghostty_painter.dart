part of 'ghostty_view.dart';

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

    // A new text size, theme, scroll offset, grid size or selection
    // invalidates cached row pictures so scrolled viewports never show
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
    rows.reset(state);
    var y = 0;
    while (rows.next()) {
      while (pictures.length <= y) {
        pictures.add(null);
      }
      if (full || rows.dirty || pictures[y] == null) {
        pictures[y]?.dispose();
        pictures[y] = _recordRow(defaultFg, defaultBg, palette);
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
  ) {
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);

    // Pass 1: collect cell descriptors so we can merge contiguous backgrounds
    // (eliminating hairline subpixel seams).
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

    // Paint merged background rectangles (slight +0.35 overlap prevents DPR gaps).
    final bgPaint = Paint();
    for (final run in bgRuns) {
      bgPaint.color = Color(run.color);
      canvas.drawRect(
        Rect.fromLTRB(run.left, 0, run.right + 0.35, metrics.height + 0.35),
        bgPaint,
      );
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
