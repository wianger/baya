part of 'terminal_page.dart';

/// Herdr mobile's signature blue accent (crisp royal blue in light mode,
/// luminous sky blue in dark mode).
Color _herdrBlue(BuildContext context) =>
    Theme.of(context).brightness == Brightness.dark
    ? const Color(0xFF60A5FA)
    : const Color(0xFF3B6FE8);

/// Terminal top bar matching `ChatPage`'s floating header style:
/// floating `BayaCircleButton` on the left, left-aligned swipeable title +
/// status dot + subtle subtitle in the middle, and ONLY a floating `+` circle
/// button on the right to spawn a new terminal.
class _HerdrTerminalHeader extends StatelessWidget {
  const _HerdrTerminalHeader({
    required this.title,
    required this.subtitle,
    this.status,
    this.online = true,
    required this.onBack,
    required this.onOpenMenu,
    required this.onNewTerminal,
    required this.onSwipePrev,
    required this.onSwipeNext,
  });

  final String title;
  final String subtitle;
  final String? status;
  final bool online;
  final VoidCallback onBack;
  final VoidCallback onOpenMenu;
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
                  onTap: onOpenMenu,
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
                              fontSize: 11.5,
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
                key: const Key('terminal-more'),
                tooltip: l10n.more,
                onPressed: onOpenMenu,
                icon: LucideIcons.ellipsis,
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

/// Herdr mobile's signature twin floating glass pills at the bottom of the
/// terminal (`photo-173045.jpg`):
///
/// - **Left pill**: 3-page swipeable key bar with `• · ·` page dots
///   - Page 1: `esc` `ctrl` `alt` `tab` `⇧tab` `✥` (4-way arrow drag pad)
///   - Page 2: `←` `↑` `↓` `→` `^C` `^D` `home` `end`
///   - Page 3: `A−` `A+` `/` `-` `|` `~` `*` `$`
/// - **Right pill**: `↵` (blue Enter) | `⌨` (raw keyboard) | `📝` (Compose sheet)
class _HerdrFloatingDock extends StatefulWidget {
  const _HerdrFloatingDock({
    this.keyOrder = Preferences.defaultTerminalKeyBarOrder,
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
    required this.onZoomOut,
    required this.onZoomIn,
    required this.onEnter,
    required this.onToggleKeyboard,
    required this.onOpenCompose,
  });

  final List<String> keyOrder;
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
  final VoidCallback onZoomOut;
  final VoidCallback onZoomIn;
  final VoidCallback onEnter;
  final VoidCallback onToggleKeyboard;
  final VoidCallback onOpenCompose;

  @override
  State<_HerdrFloatingDock> createState() => _HerdrFloatingDockState();
}

class _HerdrFloatingDockState extends State<_HerdrFloatingDock> {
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
      color: dark
          ? colors.surface.withValues(alpha: 0.96)
          : Colors.white.withValues(alpha: 0.96),
      borderRadius: BorderRadius.circular(25),
      border: Border.all(
        color: dark ? colors.border : Colors.black.withValues(alpha: 0.08),
      ),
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
    final blue = _herdrBlue(context);
    final fg = active ? Colors.white : colors.text;
    return Semantics(
      button: true,
      toggled: active ? true : null,
      label: semanticsLabel ?? label,
      excludeSemantics: true,
      child: Material(
        color: active ? blue : Colors.transparent,
        shape: const StadiumBorder(),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          key: id,
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 6),
            child: icon != null
                ? Icon(icon, size: 17, color: fg)
                : Text(
                    label,
                    style: context.typo.monoSmall.copyWith(
                      fontSize: 13.5,
                      fontWeight: FontWeight.w500,
                      color: fg,
                      height: 1,
                    ),
                  ),
          ),
        ),
      ),
    );
  }

  Widget _pageRow(List<Widget> children) => Padding(
    padding: const EdgeInsets.fromLTRB(10, 0, 10, 5),
    child: Row(
      mainAxisAlignment: MainAxisAlignment.spaceEvenly,
      children: children,
    ),
  );

  Widget _buildKeyById(BuildContext context, String id) => switch (id) {
    'esc' => _keyButton(context, 'esc', onTap: () => widget.onKey(_Key.escape)),
    'ctrl' => _keyButton(
      context,
      'ctrl',
      id: const Key('terminal-key-ctrl'),
      active: widget.ctrl,
      onTap: widget.onCtrl,
    ),
    'alt' => _keyButton(
      context,
      'alt',
      active: widget.alt,
      onTap: widget.onAlt,
    ),
    'tab' => _keyButton(context, 'tab', onTap: () => widget.onKey(_Key.tab)),
    'shift_tab' => _keyButton(
      context,
      '⇧tab',
      id: const Key('terminal-key-shift-tab'),
      semanticsLabel: 'Shift+Tab',
      onTap: widget.onShiftTab,
    ),
    'dpad' => _ArrowDpad(
      active: widget.dpadOpen,
      onArrow: widget.onKey,
      onTap: widget.onToggleDpad,
    ),
    'ctrl_c' => _keyButton(
      context,
      '^C',
      semanticsLabel: 'Ctrl+C',
      onTap: () => widget.onText('\x03'),
    ),
    'ctrl_d' => _keyButton(
      context,
      '^D',
      semanticsLabel: 'Ctrl+D',
      onTap: () => widget.onText('\x04'),
    ),
    'zoom_out' => _keyButton(
      context,
      'A−',
      semanticsLabel: 'Zoom out',
      onTap: widget.onZoomOut,
    ),
    'zoom_in' => _keyButton(
      context,
      'A+',
      semanticsLabel: 'Zoom in',
      onTap: widget.onZoomIn,
    ),
    'slash' => _keyButton(context, '/', onTap: () => widget.onText('/')),
    'dash' => _keyButton(context, '-', onTap: () => widget.onText('-')),
    'pipe' => _keyButton(context, '|', onTap: () => widget.onText('|')),
    'tilde' => _keyButton(context, '~', onTap: () => widget.onText('~')),
    _ => _keyButton(context, id, onTap: () => widget.onText(id)),
  };

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final blue = _herdrBlue(context);
    final l10n = context.l10n;

    return Padding(
      key: const Key('terminal-keys'),
      padding: const EdgeInsets.fromLTRB(12, 4, 12, 10),
      child: Row(
        children: [
          // Left Pill: 3-page swipeable key bar + 3-dot page indicator.
          Expanded(
            child: Container(
              height: 50,
              decoration: _pillDecoration(context),
              clipBehavior: Clip.antiAlias,
              child: Stack(
                children: [
                  PageView(
                    key: const Key('terminal-key-pager'),
                    controller: _pages,
                    onPageChanged: (index) => setState(() => _page = index),
                    children: [
                      // Page 1: customizable key bar (defaults to exact Herdr layout).
                      _pageRow([
                        for (final id in widget.keyOrder.take(6))
                          _buildKeyById(context, id),
                      ]),
                      // Page 2: exact match to Herdr mobile (`photo-193550`):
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
                      // Page 3: exact match to Herdr mobile (`photo-193553`):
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
                      color: blue,
                    ),
                  ),
                Material(
                  color: widget.keyboardActive
                      ? blue.withValues(alpha: 0.14)
                      : Colors.transparent,
                  shape: const CircleBorder(),
                  clipBehavior: Clip.antiAlias,
                  child: IconButton(
                    key: const Key('terminal-keyboard-toggle'),
                    tooltip: l10n.typeIntoTerminal,
                    visualDensity: VisualDensity.compact,
                    onPressed: widget.onToggleKeyboard,
                    icon: Icon(
                      LucideIcons.keyboard,
                      size: 19,
                      color: widget.keyboardActive ? blue : colors.text,
                    ),
                  ),
                ),
                Material(
                  color: widget.composeOpen
                      ? blue.withValues(alpha: 0.14)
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
                      color: widget.composeOpen ? blue : colors.text,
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
/// directional pad popover (`photo-182250`); dragging sends arrows directly.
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
    final blue = _herdrBlue(context);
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
          color: widget.active ? blue : colors.text,
        ),
      ),
    );
  }
}

/// Herdr mobile's floating inverted-T directional pad popover (`photo-182250`):
/// white rounded card with a bottom speech-bubble pointer and four pale-blue
/// stadium pills (`^`, `<`, `v`, `>`) supporting tap and press-hold repeat.
class _HerdrArrowPopover extends StatelessWidget {
  const _HerdrArrowPopover({required this.onArrow});

  final ValueChanged<_Key> onArrow;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final dark = Theme.of(context).brightness == Brightness.dark;
    final cardColor = dark ? colors.surface : Colors.white;
    final borderColor = dark
        ? colors.border
        : Colors.black.withValues(alpha: 0.08);

    return Column(
      key: const Key('terminal-dpad-popover'),
      mainAxisSize: MainAxisSize.min,
      children: [
        Container(
          padding: const EdgeInsets.all(14),
          decoration: BoxDecoration(
            color: cardColor,
            borderRadius: BorderRadius.circular(24),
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
    final blue = _herdrBlue(context);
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
            color: blue.withValues(alpha: bgAlpha),
            shape: const StadiumBorder(),
          ),
          alignment: Alignment.center,
          child: Icon(widget.icon, size: 22, color: blue),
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

/// Overflow menu sheet (`…` in the top-right): manual font zoom (`A−`/`A+`/
/// `Reset`), phone-fit vs computer-size toggle, search, history, new, close.
class _HerdrMenuSheet extends StatelessWidget {
  const _HerdrMenuSheet({
    required this.fontSize,
    required this.cols,
    required this.rows,
    required this.fixed,
    required this.fitWidth,
    required this.onZoomOut,
    required this.onZoomIn,
    required this.onZoomReset,
    required this.onToggleFixed,
    required this.onToggleFitWidth,
    required this.onFind,
    required this.onCustomizeKeyBar,
    required this.onNewTerminal,
    required this.onCloseTerminal,
  });

  final double fontSize;
  final int cols;
  final int rows;
  final bool fixed;
  final bool fitWidth;
  final VoidCallback onZoomOut;
  final VoidCallback onZoomIn;
  final VoidCallback onZoomReset;
  final ValueChanged<bool> onToggleFixed;
  final VoidCallback onToggleFitWidth;
  final VoidCallback onFind;
  final VoidCallback onCustomizeKeyBar;
  final VoidCallback onNewTerminal;
  final VoidCallback onCloseTerminal;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final blue = _herdrBlue(context);

    return Material(
      color: colors.surface,
      borderRadius: const BorderRadius.vertical(top: Radius.circular(22)),
      clipBehavior: Clip.antiAlias,
      child: SingleChildScrollView(
        padding: EdgeInsets.fromLTRB(
          16,
          10,
          16,
          16 + MediaQuery.paddingOf(context).bottom,
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Container(
              width: 36,
              height: 4,
              margin: const EdgeInsets.only(bottom: 14),
              decoration: BoxDecoration(
                color: colors.border,
                borderRadius: BorderRadius.circular(2),
              ),
            ),
            // Manual text size / zoom row.
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              decoration: BoxDecoration(
                color: colors.inputFill,
                borderRadius: BorderRadius.circular(14),
              ),
              child: Row(
                children: [
                  Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        l10n.textSize,
                        style: context.typo.sansBody.copyWith(
                          fontSize: BayaType.footnote,
                          fontWeight: FontWeight.w600,
                          color: colors.text,
                        ),
                      ),
                      Text(
                        '${fontSize.toStringAsFixed(1)} pt · $cols × $rows',
                        style: context.typo.monoSmall.copyWith(
                          fontSize: 11.5,
                          color: colors.muted2,
                        ),
                      ),
                    ],
                  ),
                  const Spacer(),
                  OutlinedButton(
                    key: const Key('terminal-zoom-out'),
                    style: OutlinedButton.styleFrom(
                      minimumSize: const Size(44, 36),
                      padding: const EdgeInsets.symmetric(horizontal: 10),
                    ),
                    onPressed: onZoomOut,
                    child: const Text('A−'),
                  ),
                  const SizedBox(width: 6),
                  OutlinedButton(
                    key: const Key('terminal-zoom-in'),
                    style: OutlinedButton.styleFrom(
                      minimumSize: const Size(44, 36),
                      padding: const EdgeInsets.symmetric(horizontal: 10),
                    ),
                    onPressed: onZoomIn,
                    child: const Text('A+'),
                  ),
                  const SizedBox(width: 6),
                  TextButton(
                    key: const Key('terminal-zoom-reset'),
                    style: TextButton.styleFrom(
                      minimumSize: const Size(44, 36),
                      padding: const EdgeInsets.symmetric(horizontal: 8),
                    ),
                    onPressed: onZoomReset,
                    child: Text(l10n.resetSize, style: TextStyle(color: blue)),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 10),
            // Adapt to phone size vs Keep computer size.
            ListTile(
              key: const Key('terminal-toggle-adapt'),
              dense: true,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(12),
              ),
              leading: Icon(
                fixed ? LucideIcons.smartphone : LucideIcons.monitor,
                size: 19,
                color: blue,
              ),
              title: Text(fixed ? l10n.adaptToPhone : l10n.computerSize),
              subtitle: Text(
                fixed
                    ? '$cols × $rows (${l10n.computerSize})'
                    : '$cols × $rows (${l10n.adaptToPhone})',
                style: context.typo.monoSmall.copyWith(
                  fontSize: 11.5,
                  color: colors.muted,
                ),
              ),
              onTap: () => onToggleFixed(!fixed),
            ),
            if (fixed)
              ListTile(
                key: const Key('terminal-fit-width'),
                dense: true,
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(12),
                ),
                leading: Icon(
                  fitWidth ? LucideIcons.maximize2 : LucideIcons.minimize2,
                  size: 19,
                  color: colors.text,
                ),
                title: Text(fitWidth ? l10n.actualSize : l10n.fitToWidth),
                onTap: onToggleFitWidth,
              ),
            ListTile(
              key: const Key('terminal-find-toggle'),
              dense: true,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(12),
              ),
              leading: Icon(LucideIcons.search, size: 19, color: colors.text),
              title: Text(l10n.findInTerminal),
              onTap: onFind,
            ),
            ListTile(
              key: const Key('terminal-customize-keys'),
              dense: true,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(12),
              ),
              leading: Icon(LucideIcons.keyboard, size: 19, color: colors.text),
              title: Text(l10n.customizeKeyBar),
              onTap: onCustomizeKeyBar,
            ),
            ListTile(
              key: const Key('terminal-menu-new'),
              dense: true,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(12),
              ),
              leading: Icon(LucideIcons.squarePlus, size: 19, color: blue),
              title: Text(l10n.newTerminalHere),
              onTap: onNewTerminal,
            ),
            ListTile(
              key: const Key('terminal-close-current'),
              dense: true,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(12),
              ),
              leading: Icon(LucideIcons.trash2, size: 19, color: colors.error),
              title: Text(l10n.delete, style: TextStyle(color: colors.error)),
              onTap: onCloseTerminal,
            ),
          ],
        ),
      ),
    );
  }
}

/// Drag-and-drop sheet allowing users to reorder and pick up to 6 keys for
/// Page 1 of the floating terminal key bar.
class _KeyBarCustomizeSheet extends StatefulWidget {
  const _KeyBarCustomizeSheet({required this.initialOrder});

  final List<String> initialOrder;

  @override
  State<_KeyBarCustomizeSheet> createState() => _KeyBarCustomizeSheetState();
}

class _KeyBarCustomizeSheetState extends State<_KeyBarCustomizeSheet> {
  late List<String> _active = List<String>.of(widget.initialOrder.take(6));

  static String _labelFor(String id) => switch (id) {
    'esc' => 'esc',
    'ctrl' => 'ctrl',
    'alt' => 'alt',
    'tab' => 'tab',
    'shift_tab' => '⇧tab',
    'dpad' => '✥ Arrows',
    'ctrl_c' => '^C',
    'ctrl_d' => '^D',
    'zoom_out' => 'A−',
    'zoom_in' => 'A+',
    'slash' => '/',
    'dash' => '-',
    'pipe' => '|',
    'tilde' => '~',
    _ => id,
  };

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final blue = _herdrBlue(context);
    final available = [
      for (final id in Preferences.allTerminalKeyBarIds)
        if (!_active.contains(id)) id,
    ];

    return Material(
      key: const Key('terminal-keybar-sheet'),
      color: colors.surface,
      borderRadius: const BorderRadius.vertical(top: Radius.circular(22)),
      clipBehavior: Clip.antiAlias,
      child: SafeArea(
        top: false,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 10, 16, 14),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Center(
                child: Container(
                  width: 36,
                  height: 4,
                  margin: const EdgeInsets.only(bottom: 12),
                  decoration: BoxDecoration(
                    color: colors.border,
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
              ),
              Row(
                children: [
                  Expanded(
                    child: Text(
                      l10n.customizeKeyBar,
                      style: context.typo.sansBody.copyWith(
                        fontSize: 16,
                        fontWeight: FontWeight.w700,
                        color: colors.text,
                      ),
                    ),
                  ),
                  TextButton(
                    key: const Key('terminal-keybar-reset'),
                    onPressed: () => setState(
                      () => _active = List<String>.of(
                        Preferences.defaultTerminalKeyBarOrder,
                      ),
                    ),
                    child: Text(l10n.resetSize, style: TextStyle(color: blue)),
                  ),
                ],
              ),
              ConstrainedBox(
                constraints: const BoxConstraints(maxHeight: 280),
                child: ReorderableListView.builder(
                  shrinkWrap: true,
                  itemCount: _active.length,
                  onReorderItem: (oldIndex, newIndex) {
                    setState(() {
                      final moved = _active.removeAt(oldIndex);
                      _active.insert(newIndex, moved);
                    });
                  },
                  itemBuilder: (context, index) {
                    final id = _active[index];
                    return ListTile(
                      key: ValueKey('keybar-item-$id'),
                      dense: true,
                      leading: Icon(
                        LucideIcons.gripVertical,
                        size: 16,
                        color: colors.muted,
                      ),
                      title: Text(
                        _labelFor(id),
                        style: context.typo.monoSmall.copyWith(
                          color: colors.text,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      trailing: _active.length > 1
                          ? IconButton(
                              icon: Icon(
                                LucideIcons.minusCircle,
                                size: 17,
                                color: colors.muted2,
                              ),
                              onPressed: () =>
                                  setState(() => _active.removeAt(index)),
                            )
                          : null,
                    );
                  },
                ),
              ),
              if (available.isNotEmpty) ...[
                const SizedBox(height: 8),
                Wrap(
                  spacing: 6,
                  runSpacing: 6,
                  children: [
                    for (final id in available)
                      ActionChip(
                        key: ValueKey('keybar-add-$id'),
                        label: Text(
                          '+ ${_labelFor(id)}',
                          style: context.typo.monoSmall,
                        ),
                        onPressed: _active.length >= 6
                            ? null
                            : () => setState(() => _active.add(id)),
                      ),
                  ],
                ),
              ],
              const SizedBox(height: 12),
              FilledButton(
                key: const Key('terminal-keybar-save'),
                style: FilledButton.styleFrom(
                  backgroundColor: blue,
                  foregroundColor: Colors.white,
                  shape: const StadiumBorder(),
                ),
                onPressed: () => Navigator.of(context).pop(_active),
                child: Text(l10n.done),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Herdr-style inline Compose card positioned directly above the twin floating
/// pills (`photo-182244`): borderless multiline editor, Paste & Paperclip on
/// bottom-left, solid blue circular Enter/Send button on bottom-right.
class _HerdrInlineComposer extends StatefulWidget {
  const _HerdrInlineComposer({this.host, this.sessionId, required this.onSend});

  final HostConnection? host;
  final String? sessionId;
  final ValueChanged<String> onSend;

  @override
  State<_HerdrInlineComposer> createState() => _HerdrInlineComposerState();
}

class _HerdrInlineComposerState extends State<_HerdrInlineComposer> {
  final _controller = TextEditingController();
  final _focus = FocusNode();
  bool _uploading = false;
  String? _status;
  VoiceInputViewModel? _voice;
  VoiceInputViewModel? _ownedVoice;
  StreamSubscription<String>? _voiceSub;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _focus.requestFocus();
    });
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    VoiceInputViewModel? next;
    try {
      next = context.read<VoiceInputViewModel>();
    } catch (_) {
      // TerminalPage is pushed on the root Navigator outside `/chat`, so create
      // a self-owned VoiceInputViewModel when no ancestor provides one.
      _ownedVoice ??= VoiceInputViewModel(SpeechToTextService());
      next = _ownedVoice;
    }
    if (!identical(next, _voice)) {
      unawaited(_voiceSub?.cancel());
      _voice = next;
      _voiceSub = _voice?.transcripts.listen(_insertAtCursor);
    }
  }

  @override
  void dispose() {
    unawaited(_voiceSub?.cancel());
    if (_voice?.state is VoiceRecording) {
      unawaited(_voice!.cancel());
    }
    _ownedVoice?.dispose();
    _controller.dispose();
    _focus.dispose();
    super.dispose();
  }

  void _insertAtCursor(String text) {
    final clean = text.trim();
    if (clean.isEmpty || !mounted) return;
    final sel = _controller.selection;
    final current = _controller.text;
    final insertAt = sel.isValid ? sel.start : current.length;
    final endAt = sel.isValid ? sel.end : current.length;
    final prefix = insertAt > 0 && !current.substring(0, insertAt).endsWith(' ')
        ? ' '
        : '';
    final inserted = '$prefix$clean';
    final next = current.replaceRange(insertAt, endAt, inserted);
    _controller.value = TextEditingValue(
      text: next,
      selection: TextSelection.collapsed(offset: insertAt + inserted.length),
    );
  }

  Future<void> _toggleVoice() async {
    final voice = _voice;
    if (voice == null) return;
    unawaited(HapticFeedback.selectionClick());
    if (voice.state is VoiceRecording) {
      await voice.stopAndTranscribe();
    } else if (voice.state is! VoiceTranscribing) {
      await voice.startRecording();
      if (!mounted) return;
      final s = voice.state;
      if (s is VoiceUnavailable) {
        setState(() {
          _status = s.reason == VoiceUnavailableReason.permissionDenied
              ? context.l10n.microphoneAccessOff
              : context.l10n.enableMicrophoneInSettings;
        });
      } else {
        setState(() => _status = null);
      }
    }
  }

  Future<void> _paste() async {
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text;
    if (text == null || text.isEmpty || !mounted) return;
    final sel = _controller.selection;
    final current = _controller.text;
    final insertAt = sel.isValid ? sel.start : current.length;
    final endAt = sel.isValid ? sel.end : current.length;
    final next = current.replaceRange(insertAt, endAt, text);
    _controller.value = TextEditingValue(
      text: next,
      selection: TextSelection.collapsed(offset: insertAt + text.length),
    );
  }

  Future<void> _attachPhoto() async {
    final host = widget.host;
    final sessionId = widget.sessionId;
    if (host == null || sessionId == null || _uploading) return;
    final picked = await ImagePicker().pickImage(source: ImageSource.gallery);
    if (picked == null || !mounted) return;
    setState(() {
      _uploading = true;
      _status = null;
    });
    try {
      final file = File(picked.path);
      final size = await file.length();
      final transfer = FileTransfer(HostTransferLink(host, sessionId));
      final uploaded = await transfer.upload(
        PhoneFile(name: picked.name, size: size, read: file.openRead),
      );
      if (!mounted) return;
      final sep = _controller.text.isNotEmpty && !_controller.text.endsWith(' ')
          ? ' '
          : '';
      _controller.text = '${_controller.text}$sep${uploaded.path}';
      _controller.selection = TextSelection.collapsed(
        offset: _controller.text.length,
      );
    } catch (error) {
      if (mounted) setState(() => _status = '$error');
    } finally {
      if (mounted) setState(() => _uploading = false);
    }
  }

  void _submit() {
    final text = _controller.text;
    _controller.clear();
    widget.onSend(text);
  }

  @override
  Widget build(BuildContext context) {
    final voice = _voice;
    if (voice == null) return _buildComposer(context, null);
    return ListenableBuilder(
      listenable: voice,
      builder: (context, _) => _buildComposer(context, voice),
    );
  }

  Widget _buildComposer(BuildContext context, VoiceInputViewModel? voice) {
    final colors = context.colors;
    final dark = Theme.of(context).brightness == Brightness.dark;
    final l10n = context.l10n;
    final blue = _herdrBlue(context);
    final canAttach = widget.host != null && widget.sessionId != null;
    final voiceState = voice?.state;
    final recording = voiceState is VoiceRecording;
    final transcribing = voiceState is VoiceTranscribing;
    final partial = voiceState is VoiceRecording
        ? voiceState.partial.trim()
        : '';
    final elapsedSec = voiceState is VoiceRecording
        ? voiceState.elapsed.inSeconds
        : 0;
    final timerLabel =
        '${(elapsedSec ~/ 60).toString().padLeft(2, '0')}:${(elapsedSec % 60).toString().padLeft(2, '0')}';

    return Padding(
      key: const Key('terminal-inline-composer'),
      padding: const EdgeInsets.fromLTRB(12, 4, 12, 4),
      child: Container(
        decoration: BoxDecoration(
          color: colors.surface.withValues(alpha: dark ? 0.98 : 0.99),
          borderRadius: BorderRadius.circular(24),
          border: Border.all(
            color: recording
                ? colors.error.withValues(alpha: 0.6)
                : colors.border,
          ),
          boxShadow: [
            BoxShadow(
              color: Colors.black.withValues(alpha: dark ? 0.35 : 0.08),
              blurRadius: 16,
              offset: const Offset(0, 4),
            ),
          ],
        ),
        padding: const EdgeInsets.fromLTRB(14, 10, 10, 10),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            TextField(
              key: const Key('terminal-compose'),
              controller: _controller,
              focusNode: _focus,
              minLines: 1,
              maxLines: 5,
              showCursor: true,
              cursorColor: blue,
              keyboardType: TextInputType.multiline,
              textInputAction: TextInputAction.newline,
              style: context.typo.sansBody.copyWith(
                fontSize: 15.5,
                color: colors.text,
              ),
              decoration: const InputDecoration(
                filled: false,
                fillColor: Colors.transparent,
                border: InputBorder.none,
                enabledBorder: InputBorder.none,
                focusedBorder: InputBorder.none,
                disabledBorder: InputBorder.none,
                errorBorder: InputBorder.none,
                focusedErrorBorder: InputBorder.none,
                isDense: true,
                contentPadding: EdgeInsets.fromLTRB(2, 4, 4, 8),
              ),
            ),
            if (recording)
              Padding(
                padding: const EdgeInsets.only(bottom: 6),
                child: Container(
                  key: const Key('terminal-compose-voice-preview'),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 6,
                  ),
                  decoration: BoxDecoration(
                    color: colors.error.withValues(alpha: 0.08),
                    borderRadius: BorderRadius.circular(12),
                  ),
                  child: Row(
                    children: [
                      Container(
                        width: 8,
                        height: 8,
                        decoration: BoxDecoration(
                          shape: BoxShape.circle,
                          color: colors.error,
                        ),
                      ),
                      const SizedBox(width: 8),
                      Text(
                        timerLabel,
                        style: TextStyle(
                          fontFamily: kMonoFamily,
                          fontSize: BayaType.caption,
                          color: colors.error,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          partial.isNotEmpty ? partial : l10n.voiceInput,
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                          style: context.typo.sansBody.copyWith(
                            fontSize: BayaType.caption,
                            color: partial.isNotEmpty
                                ? colors.text
                                : colors.muted2,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            if (_status != null)
              Padding(
                padding: const EdgeInsets.only(bottom: 6),
                child: Text(
                  _status!,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.caption,
                    color: colors.muted2,
                  ),
                ),
              ),
            Row(
              children: [
                IconButton(
                  key: const Key('terminal-compose-paste'),
                  tooltip: l10n.paste,
                  visualDensity: VisualDensity.compact,
                  onPressed: _paste,
                  icon: Icon(
                    LucideIcons.clipboardPaste,
                    size: 20,
                    color: colors.muted2,
                  ),
                ),
                if (canAttach)
                  IconButton(
                    key: const Key('terminal-compose-attach'),
                    tooltip: l10n.attachPhoto,
                    visualDensity: VisualDensity.compact,
                    onPressed: _uploading ? null : _attachPhoto,
                    icon: _uploading
                        ? const SizedBox(
                            width: 16,
                            height: 16,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        : Icon(
                            LucideIcons.paperclip,
                            size: 19,
                            color: colors.muted2,
                          ),
                  ),
                if (voice != null)
                  IconButton(
                    key: const Key('terminal-compose-voice'),
                    tooltip: l10n.voiceInput,
                    visualDensity: VisualDensity.compact,
                    onPressed: transcribing
                        ? null
                        : () => unawaited(_toggleVoice()),
                    icon: transcribing
                        ? const SizedBox(
                            width: 16,
                            height: 16,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        : Icon(
                            recording ? LucideIcons.square : LucideIcons.mic,
                            size: 19,
                            color: recording ? colors.error : colors.muted2,
                          ),
                  ),
                const Spacer(),
                Material(
                  key: const Key('terminal-send'),
                  color: blue,
                  shape: const CircleBorder(),
                  clipBehavior: Clip.antiAlias,
                  child: InkWell(
                    onTap: _submit,
                    child: const SizedBox(
                      width: 42,
                      height: 42,
                      child: Icon(
                        LucideIcons.cornerDownLeft,
                        size: 19,
                        color: Colors.white,
                      ),
                    ),
                  ),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

/// Direct raw keyboard input into the terminal: an invisible field holds a
/// marker the soft keyboard edits, forwarding typed characters and hardware
/// keys straight into the PTY.
class _RawKeys extends StatefulWidget {
  const _RawKeys({
    required this.focus,
    required this.onText,
    required this.onKey,
  });

  final FocusNode focus;
  final ValueChanged<String> onText;
  final ValueChanged<_Key> onKey;

  @override
  State<_RawKeys> createState() => _RawKeysState();
}

class _RawKeysState extends State<_RawKeys> {
  static const _marker = '  ';
  final _field = TextEditingController(text: _marker);

  @override
  void dispose() {
    _field.dispose();
    super.dispose();
  }

  void _changed(String value) {
    if (_field.value.composing.isValid && !_field.value.composing.isCollapsed) {
      return;
    }
    if (value.length < _marker.length) {
      for (var i = value.length; i < _marker.length; i++) {
        widget.onKey(_Key.backspace);
      }
    } else if (value.length > _marker.length) {
      final typed = value.substring(_marker.length).replaceAll('\n', '\r');
      widget.onText(typed);
    }
    _field.value = const TextEditingValue(
      text: _marker,
      selection: TextSelection.collapsed(offset: _marker.length),
    );
  }

  KeyEventResult _hardware(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    final key = switch (event.logicalKey) {
      LogicalKeyboardKey.escape => _Key.escape,
      LogicalKeyboardKey.tab => _Key.tab,
      LogicalKeyboardKey.enter || LogicalKeyboardKey.numpadEnter => _Key.enter,
      LogicalKeyboardKey.backspace => _Key.backspace,
      LogicalKeyboardKey.arrowUp => _Key.up,
      LogicalKeyboardKey.arrowDown => _Key.down,
      LogicalKeyboardKey.arrowLeft => _Key.left,
      LogicalKeyboardKey.arrowRight => _Key.right,
      LogicalKeyboardKey.home => _Key.home,
      LogicalKeyboardKey.end => _Key.end,
      LogicalKeyboardKey.pageUp => _Key.pageUp,
      LogicalKeyboardKey.pageDown => _Key.pageDown,
      LogicalKeyboardKey.delete => _Key.delete,
      _ => null,
    };
    if (key == null) {
      final char = event.character;
      if (HardwareKeyboard.instance.isControlPressed &&
          char != null &&
          char.length == 1) {
        final code = char.toLowerCase().codeUnitAt(0);
        if (code >= 0x61 && code <= 0x7a) {
          widget.onText(String.fromCharCode(code - 0x60));
          return KeyEventResult.handled;
        }
      }
      return KeyEventResult.ignored;
    }
    widget.onKey(key);
    return KeyEventResult.handled;
  }

  @override
  Widget build(BuildContext context) => Positioned(
    left: 0,
    bottom: 0,
    width: 1,
    height: 1,
    child: Opacity(
      opacity: 0,
      child: Focus(
        onKeyEvent: _hardware,
        skipTraversal: true,
        child: TextField(
          key: const Key('terminal-raw-keys'),
          controller: _field,
          focusNode: widget.focus,
          autocorrect: false,
          keyboardType: TextInputType.text,
          maxLines: null,
          onChanged: _changed,
        ),
      ),
    ),
  );
}

/// When the program waits: what it asks, and answers as buttons.
class _Answers extends StatelessWidget {
  const _Answers({required this.status, required this.onAnswer});

  final TerminalStatus status;
  final ValueChanged<String> onAnswer;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final answers = <(String, String, Key)>[
      ('1', '1', const Key('terminal-answer-1')),
      ('2', '2', const Key('terminal-answer-2')),
      ('3', '3', const Key('terminal-answer-3')),
      ('y', 'y', const Key('terminal-answer-y')),
      ('n', 'n', const Key('terminal-answer-n')),
      (l10n.enterKey, '\r', const Key('terminal-answer-enter')),
    ];
    return Container(
      key: const Key('terminal-answers'),
      width: double.infinity,
      padding: const EdgeInsets.fromLTRB(12, 10, 12, 8),
      decoration: BoxDecoration(
        color: colors.surface,
        border: Border(top: BorderSide(color: colors.border)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(
                LucideIcons.messageCircleQuestionMark,
                size: 16,
                color: colors.text,
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  status.message ?? l10n.terminalStateBlocked,
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.footnote,
                    fontWeight: FontWeight.w600,
                    color: colors.text,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(height: 8),
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: Row(
              children: [
                for (final (label, keys, key) in answers)
                  Padding(
                    padding: const EdgeInsets.only(right: 6),
                    child: OutlinedButton(
                      key: key,
                      style: OutlinedButton.styleFrom(
                        minimumSize: const Size(46, 40),
                        padding: const EdgeInsets.symmetric(horizontal: 14),
                        textStyle: context.typo.mono.copyWith(
                          fontSize: BayaType.subhead,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      onPressed: () => onAnswer(keys),
                      child: Text(label),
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

class _Pill extends StatelessWidget {
  const _Pill({super.key, required this.text});
  final String text;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return DecoratedBox(
      decoration: ShapeDecoration(
        color: colors.text,
        shape: const StadiumBorder(),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
        child: Text(
          text,
          style: context.typo.monoSmall.copyWith(
            fontSize: BayaType.caption,
            fontWeight: FontWeight.w600,
            color: colors.bg,
          ),
        ),
      ),
    );
  }
}

/// Above the screen: reconnecting, ended, or why it would not open.
class _Notice extends StatelessWidget {
  const _Notice({required this.online, required this.ended, this.error});

  final ValueListenable<bool>? online;
  final String? ended;
  final String? error;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return ValueListenableBuilder<bool>(
      valueListenable: online ?? const _Always(),
      builder: (context, isOnline, _) {
        final text =
            error ??
            (ended != null
                ? l10n.terminalEnded(ended!)
                : (isOnline ? null : l10n.terminalReconnecting));
        return AnimatedSize(
          duration: BayaMotion.standard,
          curve: BayaMotion.enter,
          alignment: Alignment.topCenter,
          child: text == null
              ? const SizedBox(width: double.infinity)
              : Container(
                  key: const Key('terminal-notice'),
                  width: double.infinity,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 16,
                    vertical: 8,
                  ),
                  color: context.colors.inputFill,
                  child: Text(
                    text,
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.footnote,
                      color: error != null
                          ? context.colors.error
                          : context.colors.muted2,
                    ),
                  ),
                ),
        );
      },
    );
  }
}

class _Always implements ValueListenable<bool> {
  const _Always();
  @override
  bool get value => true;
  @override
  void addListener(VoidCallback listener) {}
  @override
  void removeListener(VoidCallback listener) {}
}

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

/// Compact search bar anchored above the terminal screen.
class _FindBar extends StatelessWidget {
  const _FindBar({
    required this.controller,
    required this.focusNode,
    required this.matches,
    required this.onChanged,
    required this.onClose,
  });

  final TextEditingController controller;
  final FocusNode focusNode;
  final int matches;
  final ValueChanged<String> onChanged;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final hasQuery = controller.text.trim().isNotEmpty;
    return Container(
      key: const Key('terminal-find-bar'),
      padding: const EdgeInsets.fromLTRB(12, 6, 8, 6),
      decoration: BoxDecoration(
        color: colors.surface,
        border: Border(bottom: BorderSide(color: colors.border)),
      ),
      child: Row(
        children: [
          Icon(LucideIcons.search, size: 15, color: colors.muted),
          const SizedBox(width: 8),
          Expanded(
            child: TextField(
              key: const Key('terminal-find-input'),
              controller: controller,
              focusNode: focusNode,
              onChanged: onChanged,
              style: context.typo.monoSmall.copyWith(
                fontSize: BayaType.footnote,
                color: colors.text,
              ),
              decoration: InputDecoration(
                isDense: true,
                border: InputBorder.none,
                hintText: l10n.findInTerminal,
                hintStyle: context.typo.sansBody.copyWith(
                  fontSize: BayaType.footnote,
                  color: colors.muted,
                ),
                contentPadding: const EdgeInsets.symmetric(vertical: 6),
              ),
            ),
          ),
          if (hasQuery)
            Padding(
              padding: const EdgeInsets.only(right: 4),
              child: Text(
                matches > 0 ? '$matches' : l10n.noMatches,
                key: const Key('terminal-find-count'),
                style: context.typo.monoSmall.copyWith(
                  fontSize: BayaType.caption,
                  color: matches > 0 ? _herdrBlue(context) : colors.muted,
                ),
              ),
            ),
          IconButton(
            key: const Key('terminal-find-close'),
            visualDensity: VisualDensity.compact,
            icon: Icon(LucideIcons.x, size: 16, color: colors.muted2),
            onPressed: onClose,
          ),
        ],
      ),
    );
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
    final blue = _herdrBlue(context);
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
                color: blue,
                borderRadius: BorderRadius.only(
                  topLeft: Radius.circular(isStart ? 10 : 2),
                  topRight: Radius.circular(isStart ? 2 : 10),
                  bottomLeft: const Radius.circular(10),
                  bottomRight: const Radius.circular(10),
                ),
                border: Border.all(color: Colors.white, width: 1.5),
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
class _SelectionBar extends StatelessWidget {
  const _SelectionBar({
    required this.onCopy,
    required this.onSelectAll,
    required this.onClear,
  });

  final VoidCallback onCopy;
  final VoidCallback onSelectAll;
  final VoidCallback onClear;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final blue = _herdrBlue(context);
    Widget action({
      required Key key,
      required IconData icon,
      required String label,
      required VoidCallback onTap,
      bool primary = false,
    }) => InkWell(
      key: key,
      onTap: onTap,
      borderRadius: BorderRadius.circular(18),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(icon, size: 14, color: primary ? blue : colors.text),
            const SizedBox(width: 5),
            Text(
              label,
              style: context.typo.sansBody.copyWith(
                fontSize: BayaType.caption,
                fontWeight: primary ? FontWeight.w600 : FontWeight.w500,
                color: primary ? blue : colors.text,
              ),
            ),
          ],
        ),
      ),
    );

    return Material(
      key: const Key('terminal-selection-bar'),
      color: colors.surface,
      elevation: 4,
      shape: StadiumBorder(side: BorderSide(color: colors.border)),
      clipBehavior: Clip.antiAlias,
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          action(
            key: const Key('terminal-selection-copy'),
            icon: LucideIcons.copy,
            label: l10n.copySelection,
            onTap: onCopy,
            primary: true,
          ),
          Container(width: 1, height: 18, color: colors.border),
          action(
            key: const Key('terminal-selection-all'),
            icon: LucideIcons.textSelect,
            label: l10n.selectAll,
            onTap: onSelectAll,
          ),
          Container(width: 1, height: 18, color: colors.border),
          InkWell(
            key: const Key('terminal-selection-clear'),
            onTap: onClear,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
              child: Icon(LucideIcons.x, size: 14, color: colors.muted2),
            ),
          ),
        ],
      ),
    );
  }
}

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
    final blue = _herdrBlue(context);
    return Material(
      key: const Key('terminal-link-pill'),
      color: colors.surface,
      elevation: 4,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(14),
        side: BorderSide(color: colors.border),
      ),
      child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 8, 6, 8),
        child: Row(
          children: [
            Icon(LucideIcons.link, size: 14, color: blue),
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
              child: Text(l10n.openLink, style: TextStyle(color: blue)),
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
                          borderRadius: BorderRadius.circular(999),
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
