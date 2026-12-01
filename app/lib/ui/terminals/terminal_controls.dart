part of 'terminal_page.dart';

/// How the terminal is sized on the phone.
enum _SizeMode {
  /// Reflowed to the phone's width.
  phone,

  /// The computer's columns and rows, panned sideways.
  computer,

  /// The computer's columns and rows, scaled to the phone's width.
  fitted,
}

/// Terminal top bar matching `ChatPage`'s floating header style: back on the
/// left, the swipeable title in the middle, and on the right a new terminal
/// and how it's sized (a tap moves to the next way).
class _TerminalHeader extends StatelessWidget {
  const _TerminalHeader({
    required this.title,
    required this.subtitle,
    this.status,
    this.online = true,
    required this.onBack,
    required this.size,
    required this.onCycleSize,
    required this.onNewTerminal,
    required this.onSwipePrev,
    required this.onSwipeNext,
  });

  final String title;
  final String subtitle;
  final String? status;
  final bool online;
  final VoidCallback onBack;
  final _SizeMode size;
  final VoidCallback onCycleSize;
  final VoidCallback onNewTerminal;
  final VoidCallback onSwipePrev;
  final VoidCallback onSwipeNext;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final waiting = status == 'blocked';
    final working = status == 'working';
    final statusColor = waiting || !online
        ? colors.warning
        : working
        ? colors.working
        : colors.success;

    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onHorizontalDragEnd: (details) {
        final v = details.primaryVelocity ?? 0;
        if (v < -220) {
          onSwipeNext();
        } else if (v > 220) {
          onSwipePrev();
        }
      },
      child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 8, 12, 4),
        child: SizedBox(
          height: 58,
          child: Row(
            children: [
              BayaCircleButton(
                key: const Key('terminal-back'),
                tooltip: MaterialLocalizations.of(context).backButtonTooltip,
                onPressed: onBack,
                icon: LucideIcons.chevronLeft,
              ),
              const SizedBox(width: 10),
              Expanded(
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  child: Column(
                    mainAxisAlignment: MainAxisAlignment.center,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Row(
                        children: [
                          Flexible(
                            child: Text(
                              title,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: context.typo.sansBody.copyWith(
                                fontSize: BayaType.callout,
                                fontWeight: FontWeight.w500,
                                color: colors.text,
                                height: 1.15,
                              ),
                            ),
                          ),
                          if (waiting || working || !online) ...[
                            const SizedBox(width: 8),
                            Container(
                              width: 6,
                              height: 6,
                              decoration: BoxDecoration(
                                shape: BoxShape.circle,
                                color: statusColor,
                              ),
                            ),
                          ],
                        ],
                      ),
                      if (subtitle.isNotEmpty)
                        Padding(
                          padding: const EdgeInsets.only(top: 1),
                          child: Text(
                            subtitle,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: context.typo.sansBody.copyWith(
                              fontSize: BayaType.caption,
                              color: colors.muted,
                              height: 1.2,
                            ),
                          ),
                        ),
                    ],
                  ),
                ),
              ),
              const SizedBox(width: 8),
              BayaCircleButton(
                key: const Key('terminal-new'),
                tooltip: l10n.newTerminalHere,
                onPressed: onNewTerminal,
                icon: LucideIcons.plus,
              ),
              const SizedBox(width: 8),
              BayaCircleButton(
                key: const Key('terminal-size'),
                tooltip: switch (size) {
                  _SizeMode.phone => l10n.adaptToPhone,
                  _SizeMode.computer => l10n.computerSize,
                  _SizeMode.fitted =>
                    '${l10n.computerSize} · ${l10n.fitToWidth}',
                },
                onPressed: onCycleSize,
                icon: switch (size) {
                  _SizeMode.phone => LucideIcons.smartphone,
                  _SizeMode.computer => LucideIcons.monitor,
                  _SizeMode.fitted => LucideIcons.monitorSmartphone,
                },
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// The terminals of one place (a space, a folder) as horizontal pill tabs:
/// switch with one tap, close with the inline `X` button.
class _Tabs extends StatelessWidget {
  const _Tabs({
    required this.terminals,
    required this.current,
    required this.onPick,
    required this.onClose,
  });

  final List<HerdrTerminal> terminals;
  final String current;
  final ValueChanged<HerdrTerminal> onPick;
  final ValueChanged<HerdrTerminal> onClose;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      height: 44,
      child: ListView(
        key: const Key('terminal-tabs'),
        scrollDirection: Axis.horizontal,
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
        children: [
          for (final terminal in terminals)
            Padding(
              padding: const EdgeInsets.only(right: 6),
              child: _Tab(
                terminal: terminal,
                selected: terminal.address == current,
                onPick: () => onPick(terminal),
                onClose: () => onClose(terminal),
              ),
            ),
        ],
      ),
    );
  }
}

/// One terminal pill tab: icon, name, divider, and inline close button.
class _Tab extends StatelessWidget {
  const _Tab({
    required this.terminal,
    required this.selected,
    required this.onPick,
    required this.onClose,
  });

  final HerdrTerminal terminal;
  final bool selected;
  final VoidCallback onPick;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Material(
      key: ValueKey('terminal-tab-${terminal.address}'),
      color: selected ? colors.accent.withValues(alpha: .14) : colors.inputFill,
      shape: StadiumBorder(
        side: BorderSide(
          color: selected ? colors.accent.withValues(alpha: .6) : colors.border,
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onPick,
        child: Padding(
          padding: const EdgeInsets.only(left: 10),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                terminal.status?.app != null
                    ? LucideIcons.bot
                    : LucideIcons.squareTerminal,
                size: 14,
                color: colors.muted2,
              ),
              const SizedBox(width: 6),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 160),
                child: Text(
                  terminal.label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.footnote,
                    color: colors.text,
                    height: 1,
                  ),
                ),
              ),
              const SizedBox(width: 6),
              Container(width: 1, height: 16, color: colors.border),
              InkResponse(
                key: ValueKey('terminal-tab-close-${terminal.address}'),
                onTap: onClose,
                radius: 18,
                child: Semantics(
                  button: true,
                  label: context.l10n.closeTerminal(terminal.label),
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(6, 4, 10, 4),
                    child: Icon(LucideIcons.x, size: 16, color: colors.text),
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Twin floating glass pills at the bottom of the terminal:
///
/// - **Left pill**: 3-page swipeable key bar with `• · ·` page dots
///   - Page 1: `esc` `ctrl` `alt` `tab` `⇧tab` `✥` (4-way arrow drag pad)
///   - Page 2: `^C` `^D` `^Z` `^L` `|` `~`
///   - Page 3: `/` `-` `home` `end` `pgup` `pgdn`
/// - **Right pill**: `↵` (accent Enter) | `⌨` (raw keyboard) | `📝` (Compose sheet)
class _TerminalFloatingDock extends StatefulWidget {
  const _TerminalFloatingDock({
    required this.ctrl,
    required this.alt,
    this.dpadOpen = false,
    this.composeOpen = false,
    required this.keyboardActive,
    required this.onCtrl,
    required this.onAlt,
    required this.onKey,
    required this.onShiftTab,
    required this.onToggleDpad,
    required this.onText,
    required this.onEnter,
    required this.onToggleKeyboard,
    required this.onOpenCompose,
  });

  final bool ctrl;
  final bool alt;
  final bool dpadOpen;
  final bool composeOpen;
  final bool keyboardActive;
  final VoidCallback onCtrl;
  final VoidCallback onAlt;
  final ValueChanged<_Key> onKey;
  final VoidCallback onShiftTab;
  final VoidCallback onToggleDpad;
  final ValueChanged<String> onText;
  final VoidCallback onEnter;
  final VoidCallback onToggleKeyboard;
  final VoidCallback onOpenCompose;

  @override
  State<_TerminalFloatingDock> createState() => _TerminalFloatingDockState();
}

class _TerminalFloatingDockState extends State<_TerminalFloatingDock> {
  final _pages = PageController();
  int _page = 0;

  @override
  void dispose() {
    _pages.dispose();
    super.dispose();
  }

  BoxDecoration _pillDecoration(BuildContext context) {
    final colors = context.colors;
    final dark = Theme.of(context).brightness == Brightness.dark;
    return BoxDecoration(
      color: (dark ? colors.surface : colors.bg).withValues(alpha: 0.96),
      borderRadius: BorderRadius.circular(BayaRadius.xl),
      border: Border.all(color: colors.border),
      boxShadow: [
        BoxShadow(
          color: Colors.black.withValues(alpha: dark ? 0.35 : 0.08),
          blurRadius: 14,
          offset: const Offset(0, 4),
        ),
      ],
    );
  }

  Widget _keyButton(
    BuildContext context,
    String label, {
    required VoidCallback onTap,
    bool active = false,
    IconData? icon,
    Key? id,
    String? semanticsLabel,
  }) {
    final colors = context.colors;
    final accent = context.colors.accent;
    final fg = active ? colors.onAccent : colors.text;
    return Semantics(
      button: true,
      toggled: active ? true : null,
      label: semanticsLabel ?? label,
      excludeSemantics: true,
      child: Material(
        color: active ? accent : Colors.transparent,
        shape: const StadiumBorder(),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          key: id,
          onTap: onTap,
          child: SizedBox(
            height: 44,
            child: Center(
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 2),
                child: icon != null
                    ? Icon(icon, size: 17, color: fg)
                    : FittedBox(
                        fit: BoxFit.scaleDown,
                        child: Text(
                          label,
                          maxLines: 1,
                          style: context.typo.monoSmall.copyWith(
                            fontSize: BayaType.footnote,
                            fontWeight: FontWeight.w500,
                            color: fg,
                            height: 1,
                          ),
                        ),
                      ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _pageRow(List<Widget> children) => Padding(
    padding: const EdgeInsets.fromLTRB(6, 0, 6, 8),
    child: Row(
      children: [for (final child in children) Expanded(child: child)],
    ),
  );

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final accent = context.colors.accent;
    final l10n = context.l10n;

    return Padding(
      key: const Key('terminal-keys'),
      padding: const EdgeInsets.fromLTRB(12, 4, 12, 10),
      child: Row(
        children: [
          // Left Pill: 3-page swipeable key bar + 3-dot page indicator.
          Expanded(
            child: Container(
              height: 54,
              decoration: _pillDecoration(context),
              clipBehavior: Clip.antiAlias,
              child: Stack(
                children: [
                  PageView(
                    key: const Key('terminal-key-pager'),
                    controller: _pages,
                    onPageChanged: (index) => setState(() => _page = index),
                    children: [
                      // Page 1: esc ctrl alt tab ⇧tab ✥
                      _pageRow([
                        _keyButton(
                          context,
                          'esc',
                          onTap: () => widget.onKey(_Key.escape),
                        ),
                        _keyButton(
                          context,
                          'ctrl',
                          id: const Key('terminal-key-ctrl'),
                          active: widget.ctrl,
                          onTap: widget.onCtrl,
                        ),
                        _keyButton(
                          context,
                          'alt',
                          active: widget.alt,
                          onTap: widget.onAlt,
                        ),
                        _keyButton(
                          context,
                          'tab',
                          onTap: () => widget.onKey(_Key.tab),
                        ),
                        _keyButton(
                          context,
                          '⇧tab',
                          id: const Key('terminal-key-shift-tab'),
                          semanticsLabel: 'Shift+Tab',
                          onTap: widget.onShiftTab,
                        ),
                        _ArrowDpad(
                          active: widget.dpadOpen,
                          onArrow: widget.onKey,
                          onTap: widget.onToggleDpad,
                        ),
                      ]),
                      // Page 2:
                      // ^C  ^D  ^Z  ^L  |  ~
                      _pageRow([
                        _keyButton(
                          context,
                          '^C',
                          id: const Key('terminal-key-interrupt'),
                          semanticsLabel: 'Ctrl+C',
                          onTap: () => widget.onText('\x03'),
                        ),
                        _keyButton(
                          context,
                          '^D',
                          id: const Key('terminal-key-eof'),
                          semanticsLabel: 'Ctrl+D',
                          onTap: () => widget.onText('\x04'),
                        ),
                        _keyButton(
                          context,
                          '^Z',
                          id: const Key('terminal-key-suspend'),
                          semanticsLabel: 'Ctrl+Z',
                          onTap: () => widget.onText('\x1a'),
                        ),
                        _keyButton(
                          context,
                          '^L',
                          id: const Key('terminal-key-clear'),
                          semanticsLabel: 'Ctrl+L',
                          onTap: () => widget.onText('\x0c'),
                        ),
                        _keyButton(
                          context,
                          '|',
                          onTap: () => widget.onText('|'),
                        ),
                        _keyButton(
                          context,
                          '~',
                          onTap: () => widget.onText('~'),
                        ),
                      ]),
                      // Page 3:
                      // /  -  home  end  pgup  pgdn
                      _pageRow([
                        _keyButton(
                          context,
                          '/',
                          onTap: () => widget.onText('/'),
                        ),
                        _keyButton(
                          context,
                          '-',
                          onTap: () => widget.onText('-'),
                        ),
                        _keyButton(
                          context,
                          'home',
                          id: const Key('terminal-key-home'),
                          onTap: () => widget.onKey(_Key.home),
                        ),
                        _keyButton(
                          context,
                          'end',
                          id: const Key('terminal-key-end'),
                          onTap: () => widget.onKey(_Key.end),
                        ),
                        _keyButton(
                          context,
                          'pgup',
                          id: const Key('terminal-key-pgup'),
                          semanticsLabel: 'Page Up',
                          onTap: () => widget.onKey(_Key.pageUp),
                        ),
                        _keyButton(
                          context,
                          'pgdn',
                          id: const Key('terminal-key-pgdn'),
                          semanticsLabel: 'Page Down',
                          onTap: () => widget.onKey(_Key.pageDown),
                        ),
                      ]),
                    ],
                  ),
                  // 3-dot page indicator centered at the bottom of the left pill.
                  Positioned(
                    left: 0,
                    right: 0,
                    bottom: 4,
                    child: IgnorePointer(
                      child: Row(
                        mainAxisAlignment: MainAxisAlignment.center,
                        children: [
                          for (var i = 0; i < 3; i++)
                            Container(
                              width: i == _page ? 4.5 : 3.5,
                              height: i == _page ? 4.5 : 3.5,
                              margin: const EdgeInsets.symmetric(
                                horizontal: 2.5,
                              ),
                              decoration: BoxDecoration(
                                shape: BoxShape.circle,
                                color: i == _page
                                    ? colors.text
                                    : colors.muted.withValues(alpha: 0.45),
                              ),
                            ),
                        ],
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
          const SizedBox(width: 10),
          // Right Pill: Enter (hidden while inline Compose owns Enter) | Keyboard | Compose.
          Container(
            height: 50,
            padding: const EdgeInsets.symmetric(horizontal: 6),
            decoration: _pillDecoration(context),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (!widget.composeOpen)
                  IconButton(
                    key: const Key('terminal-send-enter'),
                    tooltip: l10n.enterKey,
                    visualDensity: VisualDensity.compact,
                    onPressed: widget.onEnter,
                    icon: Icon(
                      LucideIcons.cornerDownLeft,
                      size: 19,
                      color: accent,
                    ),
                  ),
                // Brings the keyboard up; while it's up, puts it away.
                IconButton(
                  key: const Key('terminal-keyboard-toggle'),
                  tooltip: widget.keyboardActive
                      ? l10n.hideKeyboard
                      : l10n.typeIntoTerminal,
                  visualDensity: VisualDensity.compact,
                  onPressed: widget.onToggleKeyboard,
                  icon: Icon(
                    widget.keyboardActive
                        ? LucideIcons.keyboardOff
                        : LucideIcons.keyboard,
                    size: 19,
                    color: colors.text,
                  ),
                ),
                Material(
                  color: widget.composeOpen
                      ? accent.withValues(alpha: 0.14)
                      : Colors.transparent,
                  shape: const CircleBorder(),
                  clipBehavior: Clip.antiAlias,
                  child: IconButton(
                    key: const Key('terminal-compose-open'),
                    tooltip: l10n.composeReply,
                    visualDensity: VisualDensity.compact,
                    onPressed: widget.onOpenCompose,
                    icon: Icon(
                      LucideIcons.squarePen,
                      size: 18,
                      color: widget.composeOpen ? accent : colors.text,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

/// Herdr's 4-way cross (`✥`) button: tapping toggles the floating inverted-T
/// directional pad popover; dragging sends arrows directly.
class _ArrowDpad extends StatefulWidget {
  const _ArrowDpad({
    this.active = false,
    required this.onArrow,
    required this.onTap,
  });

  final bool active;
  final ValueChanged<_Key> onArrow;
  final VoidCallback onTap;

  @override
  State<_ArrowDpad> createState() => _ArrowDpadState();
}

class _ArrowDpadState extends State<_ArrowDpad> {
  Offset _acc = Offset.zero;
  bool _dragged = false;
  static const _step = 18.0;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final accent = context.colors.accent;
    return GestureDetector(
      key: const Key('terminal-dpad'),
      behavior: HitTestBehavior.opaque,
      onTap: widget.onTap,
      onPanStart: (_) {
        _acc = Offset.zero;
        _dragged = false;
      },
      onPanUpdate: (details) {
        _acc += details.delta;
        if (_acc.dx.abs() >= _step && _acc.dx.abs() >= _acc.dy.abs()) {
          _dragged = true;
          widget.onArrow(_acc.dx > 0 ? _Key.right : _Key.left);
          _acc = Offset.zero;
        } else if (_acc.dy.abs() >= _step && _acc.dy.abs() > _acc.dx.abs()) {
          _dragged = true;
          widget.onArrow(_acc.dy > 0 ? _Key.down : _Key.up);
          _acc = Offset.zero;
        }
      },
      onPanEnd: (_) {
        if (!_dragged) widget.onTap();
        _acc = Offset.zero;
      },
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 6),
        child: Icon(
          LucideIcons.move,
          size: 18,
          color: widget.active ? accent : colors.text,
        ),
      ),
    );
  }
}

/// Floating inverted-T directional pad popover:
/// white rounded card with a bottom speech-bubble pointer and four pale-accent
/// stadium pills (`^`, `<`, `v`, `>`) supporting tap and press-hold repeat.
class _TerminalArrowPopover extends StatelessWidget {
  const _TerminalArrowPopover({required this.onArrow});

  final ValueChanged<_Key> onArrow;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final dark = Theme.of(context).brightness == Brightness.dark;
    final cardColor = dark ? colors.surface : colors.bg;
    final borderColor = colors.border;

    return Column(
      key: const Key('terminal-dpad-popover'),
      mainAxisSize: MainAxisSize.min,
      children: [
        Container(
          padding: const EdgeInsets.all(14),
          decoration: BoxDecoration(
            color: cardColor,
            borderRadius: BorderRadius.circular(BayaRadius.xl),
            border: Border.all(color: borderColor),
            boxShadow: [
              BoxShadow(
                color: Colors.black.withValues(alpha: dark ? 0.42 : 0.14),
                blurRadius: 22,
                offset: const Offset(0, 8),
              ),
            ],
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              _DpadPillButton(
                key: const Key('terminal-dpad-up'),
                icon: LucideIcons.chevronUp,
                semanticsLabel: 'Up arrow',
                onFire: () => onArrow(_Key.up),
              ),
              const SizedBox(height: 10),
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  _DpadPillButton(
                    key: const Key('terminal-dpad-left'),
                    icon: LucideIcons.chevronLeft,
                    semanticsLabel: 'Left arrow',
                    onFire: () => onArrow(_Key.left),
                  ),
                  const SizedBox(width: 10),
                  _DpadPillButton(
                    key: const Key('terminal-dpad-down'),
                    icon: LucideIcons.chevronDown,
                    semanticsLabel: 'Down arrow',
                    onFire: () => onArrow(_Key.down),
                  ),
                  const SizedBox(width: 10),
                  _DpadPillButton(
                    key: const Key('terminal-dpad-right'),
                    icon: LucideIcons.chevronRight,
                    semanticsLabel: 'Right arrow',
                    onFire: () => onArrow(_Key.right),
                  ),
                ],
              ),
            ],
          ),
        ),
        CustomPaint(
          size: const Size(20, 10),
          painter: _DownPointerPainter(fill: cardColor, border: borderColor),
        ),
      ],
    );
  }
}

class _DpadPillButton extends StatefulWidget {
  const _DpadPillButton({
    super.key,
    required this.icon,
    required this.semanticsLabel,
    required this.onFire,
  });

  final IconData icon;
  final String semanticsLabel;
  final VoidCallback onFire;

  @override
  State<_DpadPillButton> createState() => _DpadPillButtonState();
}

class _DpadPillButtonState extends State<_DpadPillButton> {
  Timer? _delay;
  Timer? _repeat;
  bool _pressed = false;

  void _start() {
    setState(() => _pressed = true);
    widget.onFire();
    _delay?.cancel();
    _repeat?.cancel();
    _delay = Timer(const Duration(milliseconds: 320), () {
      _repeat = Timer.periodic(
        const Duration(milliseconds: 95),
        (_) => widget.onFire(),
      );
    });
  }

  void _stop() {
    _delay?.cancel();
    _repeat?.cancel();
    _delay = null;
    _repeat = null;
    if (_pressed && mounted) setState(() => _pressed = false);
  }

  @override
  void dispose() {
    _delay?.cancel();
    _repeat?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final dark = Theme.of(context).brightness == Brightness.dark;
    final accent = context.colors.accent;
    final bgAlpha = _pressed ? (dark ? 0.36 : 0.26) : (dark ? 0.20 : 0.14);

    return Semantics(
      button: true,
      label: widget.semanticsLabel,
      excludeSemantics: true,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: (_) => _start(),
        onTapUp: (_) => _stop(),
        onTapCancel: _stop,
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 80),
          width: 72,
          height: 46,
          decoration: ShapeDecoration(
            color: accent.withValues(alpha: bgAlpha),
            shape: const StadiumBorder(),
          ),
          alignment: Alignment.center,
          child: Icon(widget.icon, size: 22, color: accent),
        ),
      ),
    );
  }
}

class _DownPointerPainter extends CustomPainter {
  const _DownPointerPainter({required this.fill, required this.border});

  final Color fill;
  final Color border;

  @override
  void paint(Canvas canvas, Size size) {
    final path = Path()
      ..moveTo(0, 0)
      ..lineTo(size.width / 2, size.height)
      ..lineTo(size.width, 0)
      ..close();
    canvas.drawPath(path, Paint()..color = fill);
    final edge = Path()
      ..moveTo(0, 0)
      ..lineTo(size.width / 2, size.height)
      ..lineTo(size.width, 0);
    canvas.drawPath(
      edge,
      Paint()
        ..color = border
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1,
    );
  }

  @override
  bool shouldRepaint(_DownPointerPainter old) =>
      old.fill != fill || old.border != border;
}
