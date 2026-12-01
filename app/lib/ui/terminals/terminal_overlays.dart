part of 'terminal_page.dart';

/// The keys a phone keyboard lacks, as the key bar and keys mode send them.
enum _Key {
  escape,
  tab,
  enter,
  backspace,
  up,
  down,
  right,
  left,
  home,
  end,
  pageUp,
  pageDown,
  delete;

  vt.Key get vtKey => switch (this) {
    escape => vt.Key.escape,
    tab => vt.Key.tab,
    enter => vt.Key.enter,
    backspace => vt.Key.backspace,
    up => vt.Key.arrowUp,
    down => vt.Key.arrowDown,
    right => vt.Key.arrowRight,
    left => vt.Key.arrowLeft,
    home => vt.Key.home,
    end => vt.Key.end,
    pageUp => vt.Key.pageUp,
    pageDown => vt.Key.pageDown,
    delete => vt.Key.delete,
  };

  String sequence({required bool alt, bool application = false}) {
    final arrow = application ? '\x1bO' : '\x1b[';
    final out = switch (this) {
      escape => '\x1b',
      tab => '\t',
      enter => '\r',
      backspace => '\x7f',
      up => '${arrow}A',
      down => '${arrow}B',
      right => '${arrow}C',
      left => '${arrow}D',
      home => '${arrow}H',
      end => '${arrow}F',
      pageUp => '\x1b[5~',
      pageDown => '\x1b[6~',
      delete => '\x1b[3~',
    };
    return alt ? '\x1b$out' : out;
  }
}

/// Draggable teardrop selection handle anchored under the start or end cell of
/// an active terminal text selection.
class _SelectionHandle extends StatelessWidget {
  const _SelectionHandle({
    super.key,
    required this.isStart,
    required this.onDrag,
    required this.onDragEnd,
  });

  final bool isStart;
  final ValueChanged<Offset> onDrag;
  final VoidCallback onDragEnd;

  @override
  Widget build(BuildContext context) {
    final accent = context.colors.accent;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onPanUpdate: (details) => onDrag(details.globalPosition),
      onPanEnd: (_) => onDragEnd(),
      onPanCancel: onDragEnd,
      child: SizedBox(
        width: 44,
        height: 44,
        child: Align(
          alignment: isStart ? Alignment.topRight : Alignment.topLeft,
          child: Padding(
            padding: EdgeInsets.only(
              top: 6,
              right: isStart ? 6 : 0,
              left: isStart ? 0 : 6,
            ),
            child: Container(
              width: 20,
              height: 20,
              decoration: BoxDecoration(
                color: accent,
                borderRadius: BorderRadius.only(
                  topLeft: Radius.circular(isStart ? 10 : 2),
                  topRight: Radius.circular(isStart ? 2 : 10),
                  bottomLeft: const Radius.circular(10),
                  bottomRight: const Radius.circular(10),
                ),
                border: Border.all(color: context.colors.onAccent, width: 1.5),
                boxShadow: [
                  BoxShadow(
                    color: Colors.black.withValues(alpha: 0.28),
                    blurRadius: 6,
                    offset: const Offset(0, 2),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Floating pill bar shown when text is selected in place on the terminal.
/// Floating pill bar shown when the user taps an OSC 8 or plain URL in the grid.
class _LinkBar extends StatelessWidget {
  const _LinkBar({
    required this.uri,
    required this.onOpen,
    required this.onCopy,
    required this.onClose,
  });

  final String uri;
  final VoidCallback onOpen;
  final VoidCallback onCopy;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final accent = context.colors.accent;
    return Material(
      key: const Key('terminal-link-pill'),
      color: colors.surface,
      elevation: 4,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(BayaRadius.md),
        side: BorderSide(color: colors.border),
      ),
      child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 8, 6, 8),
        child: Row(
          children: [
            Icon(LucideIcons.link, size: 14, color: accent),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                uri,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: context.typo.monoSmall.copyWith(
                  fontSize: BayaType.caption,
                  color: colors.text,
                ),
              ),
            ),
            const SizedBox(width: 6),
            TextButton(
              key: const Key('terminal-link-open'),
              style: TextButton.styleFrom(
                visualDensity: VisualDensity.compact,
                padding: const EdgeInsets.symmetric(horizontal: 8),
              ),
              onPressed: onOpen,
              child: Text(l10n.openLink, style: TextStyle(color: accent)),
            ),
            IconButton(
              key: const Key('terminal-link-copy'),
              visualDensity: VisualDensity.compact,
              icon: Icon(LucideIcons.copy, size: 14, color: colors.muted2),
              tooltip: l10n.copy,
              onPressed: onCopy,
            ),
            IconButton(
              key: const Key('terminal-link-close'),
              visualDensity: VisualDensity.compact,
              icon: Icon(LucideIcons.x, size: 14, color: colors.muted2),
              onPressed: onClose,
            ),
          ],
        ),
      ),
    );
  }
}

/// The private modes a program set that change what a drag means: the
/// alternate screen (a full-screen program), mouse reporting, SGR codes.
@visibleForTesting
class ScreenModes {
  bool alt = false;
  bool mouse = false;
  bool sgr = false;

  /// Arrows in application mode (DECCKM).
  bool cursorKeys = false;

  /// Pastes wrapped so the program takes them as one (2004).
  bool bracketedPaste = false;

  static final _set = RegExp(r'\x1b\[\?([\d;]+)([hl])');
  String _tail = '';

  void reset() {
    alt = false;
    mouse = false;
    sgr = false;
    cursorKeys = false;
    bracketedPaste = false;
    _tail = '';
  }

  void feed(List<int> bytes) {
    final text = _tail + String.fromCharCodes(bytes);
    for (final m in _set.allMatches(text)) {
      final on = m.group(2) == 'h';
      for (final mode in m.group(1)!.split(';')) {
        switch (mode) {
          case '47' || '1047' || '1049':
            alt = on;
          case '9' || '1000' || '1002' || '1003':
            mouse = on;
          case '1006':
            sgr = on;
          case '1':
            cursorKeys = on;
          case '2004':
            bracketedPaste = on;
        }
      }
    }
    final cut = text.lastIndexOf('\x1b');
    _tail = cut >= 0 && text.length - cut < 24 ? text.substring(cut) : '';
  }
}

/// Draggable right-edge scrollback bar for navigating up to 20,000 lines of
/// terminal output without endless swipe flicks.
class _TerminalScrollbar extends StatefulWidget {
  const _TerminalScrollbar({
    required this.controller,
    required this.onScrubbing,
  });

  final GhosttyController controller;
  final ValueChanged<String?> onScrubbing;

  @override
  State<_TerminalScrollbar> createState() => _TerminalScrollbarState();
}

class _TerminalScrollbarState extends State<_TerminalScrollbar> {
  bool _dragging = false;

  void _scrub(double localY, double trackHeight) {
    if (trackHeight <= 0) return;
    final ratio = (localY / trackHeight).clamp(0.0, 1.0);
    widget.controller.scrollToRatio(ratio);
    final sb = widget.controller.scrollbar;
    widget.onScrubbing('${sb.offset + sb.visible} / ${sb.total}');
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return ListenableBuilder(
      listenable: widget.controller,
      builder: (context, _) {
        if (widget.controller.altScreen) return const SizedBox.shrink();
        final sb = widget.controller.scrollbar;
        final maxOffset = sb.total - sb.visible;
        if (maxOffset <= 0 || sb.total <= 0) return const SizedBox.shrink();
        return LayoutBuilder(
          builder: (context, constraints) {
            final trackH = constraints.maxHeight;
            if (trackH <= 24) return const SizedBox.shrink();
            final thumbH = ((sb.visible / sb.total) * trackH).clamp(
              28.0,
              trackH * 0.6,
            );
            final ratio = (sb.offset / maxOffset).clamp(0.0, 1.0);
            final top = ratio * (trackH - thumbH);
            return GestureDetector(
              key: const Key('terminal-scrollbar'),
              behavior: HitTestBehavior.translucent,
              onVerticalDragStart: (d) {
                setState(() => _dragging = true);
                unawaited(HapticFeedback.selectionClick());
                _scrub(d.localPosition.dy, trackH);
              },
              onVerticalDragUpdate: (d) => _scrub(d.localPosition.dy, trackH),
              onVerticalDragEnd: (_) {
                setState(() => _dragging = false);
                widget.onScrubbing(null);
              },
              onVerticalDragCancel: () {
                setState(() => _dragging = false);
                widget.onScrubbing(null);
              },
              child: SizedBox(
                width: 22,
                height: trackH,
                child: Stack(
                  children: [
                    Positioned(
                      top: top,
                      right: 2,
                      child: AnimatedContainer(
                        duration: BayaMotion.fast,
                        width: _dragging ? 7 : 4,
                        height: thumbH,
                        decoration: BoxDecoration(
                          color: _dragging
                              ? colors.text.withValues(alpha: 0.78)
                              : colors.muted2.withValues(alpha: 0.42),
                          borderRadius: BorderRadius.circular(BayaRadius.pill),
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            );
          },
        );
      },
    );
  }
}
