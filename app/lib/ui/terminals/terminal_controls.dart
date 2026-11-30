part of 'terminal_page.dart';

/// Herdr mobile's signature blue accent (crisp royal blue in light mode,
/// luminous sky blue in dark mode).
Color _herdrBlue(BuildContext context) =>
    Theme.of(context).brightness == Brightness.dark
    ? const Color(0xFF60A5FA)
    : const Color(0xFF3B6FE8);

/// Minimal centered Herdr terminal header (`photo-173045.jpg`):
/// `[Inbox]    title / subtitle (swipeable)    [◫ N] [...]`.
class _HerdrTerminalHeader extends StatelessWidget {
  const _HerdrTerminalHeader({
    required this.title,
    required this.subtitle,
    required this.paneCount,
    required this.onBack,
    required this.onOpenSpaces,
    required this.onOpenMenu,
    required this.onSwipePrev,
    required this.onSwipeNext,
  });

  final String title;
  final String subtitle;
  final int paneCount;
  final VoidCallback onBack;
  final VoidCallback onOpenSpaces;
  final VoidCallback onOpenMenu;
  final VoidCallback onSwipePrev;
  final VoidCallback onSwipeNext;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final blue = _herdrBlue(context);
    final l10n = context.l10n;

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
      child: Container(
        height: 54,
        padding: const EdgeInsets.symmetric(horizontal: 10),
        color: colors.bg,
        child: Row(
          children: [
            IconButton(
              key: const Key('terminal-back'),
              tooltip: MaterialLocalizations.of(context).backButtonTooltip,
              onPressed: onBack,
              icon: Icon(LucideIcons.inbox, size: 22, color: blue),
            ),
            Expanded(
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: onOpenSpaces,
                child: Column(
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    Text(
                      title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      textAlign: TextAlign.center,
                      style: context.typo.sansBody.copyWith(
                        fontSize: 16.5,
                        fontWeight: FontWeight.w600,
                        color: colors.text,
                        height: 1.15,
                      ),
                    ),
                    if (subtitle.isNotEmpty)
                      Text(
                        subtitle,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        textAlign: TextAlign.center,
                        style: context.typo.sansBody.copyWith(
                          fontSize: 12,
                          color: colors.muted,
                          height: 1.2,
                        ),
                      ),
                  ],
                ),
              ),
            ),
            const SizedBox(width: 6),
            Tooltip(
              message: l10n.spacesOverview,
              child: Material(
                key: const Key('terminal-spaces-pill'),
                color: blue.withValues(alpha: 0.14),
                shape: const StadiumBorder(),
                clipBehavior: Clip.antiAlias,
                child: InkWell(
                  onTap: onOpenSpaces,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 11,
                      vertical: 6,
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(LucideIcons.layers, size: 15, color: blue),
                        const SizedBox(width: 5),
                        Text(
                          '$paneCount',
                          style: context.typo.sansBody.copyWith(
                            fontSize: 13.5,
                            fontWeight: FontWeight.w600,
                            color: blue,
                            height: 1,
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
            IconButton(
              key: const Key('terminal-more'),
              tooltip: l10n.textSize,
              onPressed: onOpenMenu,
              icon: Icon(LucideIcons.ellipsis, size: 22, color: blue),
            ),
          ],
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
    required this.ctrl,
    required this.alt,
    required this.keyboardActive,
    required this.onCtrl,
    required this.onAlt,
    required this.onKey,
    required this.onShiftTab,
    required this.onText,
    required this.onZoomOut,
    required this.onZoomIn,
    required this.onEnter,
    required this.onToggleKeyboard,
    required this.onOpenCompose,
  });

  final bool ctrl;
  final bool alt;
  final bool keyboardActive;
  final VoidCallback onCtrl;
  final VoidCallback onAlt;
  final ValueChanged<_Key> onKey;
  final VoidCallback onShiftTab;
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

  void _jumpToPage(int index) {
    unawaited(HapticFeedback.selectionClick());
    unawaited(
      _pages.animateToPage(
        index,
        duration: BayaMotion.fast,
        curve: Curves.easeOutCubic,
      ),
    );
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
                      // Page 1: exact match to Herdr mobile screenshot.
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
                          onArrow: widget.onKey,
                          onTap: () => _jumpToPage(1),
                        ),
                      ]),
                      // Page 2: Arrows + common Ctrl shortcuts + Home/End.
                      _pageRow([
                        _keyButton(
                          context,
                          '←',
                          icon: LucideIcons.arrowLeft,
                          semanticsLabel: 'Left arrow',
                          onTap: () => widget.onKey(_Key.left),
                        ),
                        _keyButton(
                          context,
                          '↑',
                          icon: LucideIcons.arrowUp,
                          semanticsLabel: 'Up arrow',
                          onTap: () => widget.onKey(_Key.up),
                        ),
                        _keyButton(
                          context,
                          '↓',
                          icon: LucideIcons.arrowDown,
                          semanticsLabel: 'Down arrow',
                          onTap: () => widget.onKey(_Key.down),
                        ),
                        _keyButton(
                          context,
                          '→',
                          icon: LucideIcons.arrowRight,
                          semanticsLabel: 'Right arrow',
                          onTap: () => widget.onKey(_Key.right),
                        ),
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
                          semanticsLabel: 'Ctrl+D',
                          onTap: () => widget.onText('\x04'),
                        ),
                      ]),
                      // Page 3: Manual font zoom (A− / A+) + shell symbols.
                      _pageRow([
                        _keyButton(
                          context,
                          'A−',
                          id: const Key('terminal-dock-zoom-out'),
                          semanticsLabel: 'Zoom out',
                          onTap: widget.onZoomOut,
                        ),
                        _keyButton(
                          context,
                          'A+',
                          id: const Key('terminal-dock-zoom-in'),
                          semanticsLabel: 'Zoom in',
                          onTap: widget.onZoomIn,
                        ),
                        for (final symbol in const ['/', '-', '|', '~', r'$'])
                          _keyButton(
                            context,
                            symbol,
                            onTap: () => widget.onText(symbol),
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
          // Right Pill: Enter (blue) | Raw Keyboard | Compose sheet.
          Container(
            height: 50,
            padding: const EdgeInsets.symmetric(horizontal: 6),
            decoration: _pillDecoration(context),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                IconButton(
                  key: const Key('terminal-send-enter'),
                  tooltip: l10n.enterKey,
                  visualDensity: VisualDensity.compact,
                  onPressed: widget.onEnter,
                  icon: Icon(LucideIcons.cornerDownLeft, size: 19, color: blue),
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
                IconButton(
                  key: const Key('terminal-compose-open'),
                  tooltip: l10n.composeReply,
                  visualDensity: VisualDensity.compact,
                  onPressed: widget.onOpenCompose,
                  icon: Icon(
                    LucideIcons.squarePen,
                    size: 18,
                    color: colors.text,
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

/// Herdr's 4-way cross (`✥`) arrow trackpad button: dragging sends arrow keys
/// smoothly; a quick tap jumps to Page 2 where individual arrows live.
class _ArrowDpad extends StatefulWidget {
  const _ArrowDpad({required this.onArrow, required this.onTap});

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
        child: Icon(LucideIcons.move, size: 17, color: colors.text),
      ),
    );
  }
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
    required this.onHistory,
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
  final VoidCallback onHistory;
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
              dense: true,
              shape: RoundedRectangleBorder(
                borderRadius: BorderRadius.circular(12),
              ),
              leading: Icon(LucideIcons.history, size: 19, color: colors.text),
              title: Text(l10n.earlierOutput),
              onTap: onHistory,
            ),
            ListTile(
              key: const Key('terminal-new'),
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

/// Herdr-style Compose modal sheet: multiline editor with Paste, Voice
/// Dictation (when SpeechService is available), and Photo upload (uploads to
/// computer and inserts remote path into the input).
class _HerdrComposeSheet extends StatefulWidget {
  const _HerdrComposeSheet({this.speech, this.host, this.sessionId});

  final SpeechService? speech;
  final HostConnection? host;
  final String? sessionId;

  @override
  State<_HerdrComposeSheet> createState() => _HerdrComposeSheetState();
}

class _HerdrComposeSheetState extends State<_HerdrComposeSheet> {
  final _controller = TextEditingController();
  final _focus = FocusNode();
  bool _recording = false;
  bool _uploading = false;
  String? _status;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _focus.requestFocus();
    });
  }

  @override
  void dispose() {
    if (_recording) unawaited(widget.speech?.cancel());
    _controller.dispose();
    _focus.dispose();
    super.dispose();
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

  Future<void> _toggleVoice() async {
    final speech = widget.speech;
    if (speech == null) return;
    if (_recording) {
      final heard = await speech.stop();
      if (!mounted) return;
      setState(() {
        _recording = false;
        _status = null;
      });
      if (heard.isNotEmpty) {
        final sep =
            _controller.text.isNotEmpty && !_controller.text.endsWith(' ')
            ? ' '
            : '';
        _controller.text = '${_controller.text}$sep$heard';
        _controller.selection = TextSelection.collapsed(
          offset: _controller.text.length,
        );
      }
      return;
    }
    final avail = await speech.init();
    if (!mounted) return;
    if (avail case SpeechReady(:final localeId)) {
      setState(() {
        _recording = true;
        _status = context.l10n.transcribing;
      });
      await speech.start(
        localeId: localeId,
        maxDuration: const Duration(minutes: 2),
      );
    }
  }

  Future<void> _attachPhoto() async {
    final host = widget.host;
    final sessionId = widget.sessionId;
    if (host == null || sessionId == null || _uploading) return;
    final picked = await ImagePicker().pickImage(source: ImageSource.gallery);
    if (picked == null || !mounted) return;
    setState(() => _uploading = true);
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

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final blue = _herdrBlue(context);
    final bottomInset = MediaQuery.viewInsetsOf(context).bottom;

    return Padding(
      padding: EdgeInsets.only(bottom: bottomInset),
      child: Container(
        decoration: BoxDecoration(
          color: colors.surface,
          borderRadius: const BorderRadius.vertical(top: Radius.circular(22)),
        ),
        padding: EdgeInsets.fromLTRB(
          16,
          10,
          16,
          14 + MediaQuery.paddingOf(context).bottom,
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Center(
              child: Container(
                width: 36,
                height: 4,
                margin: const EdgeInsets.only(bottom: 10),
                decoration: BoxDecoration(
                  color: colors.border,
                  borderRadius: BorderRadius.circular(2),
                ),
              ),
            ),
            TextField(
              key: const Key('terminal-compose'),
              controller: _controller,
              focusNode: _focus,
              minLines: 2,
              maxLines: 6,
              keyboardType: TextInputType.multiline,
              textInputAction: TextInputAction.newline,
              style: context.typo.sansBody.copyWith(fontSize: BayaType.body),
              decoration: InputDecoration(
                hintText: l10n.terminalComposeHint,
                filled: true,
                fillColor: colors.inputFill,
                contentPadding: const EdgeInsets.all(14),
                border: OutlineInputBorder(
                  borderRadius: BorderRadius.circular(16),
                  borderSide: BorderSide.none,
                ),
              ),
            ),
            if (_status != null)
              Padding(
                padding: const EdgeInsets.only(top: 6),
                child: Text(
                  _status!,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.caption,
                    color: _recording ? blue : colors.muted2,
                  ),
                ),
              ),
            const SizedBox(height: 10),
            Row(
              children: [
                TextButton.icon(
                  onPressed: _paste,
                  icon: const Icon(LucideIcons.clipboardPaste, size: 16),
                  label: Text(l10n.paste),
                ),
                if (widget.speech != null)
                  IconButton(
                    tooltip: l10n.voiceInput,
                    onPressed: _toggleVoice,
                    icon: Icon(
                      _recording ? LucideIcons.square : LucideIcons.mic,
                      size: 19,
                      color: _recording ? colors.error : colors.text,
                    ),
                  ),
                if (widget.host != null && widget.sessionId != null)
                  IconButton(
                    tooltip: l10n.attachPhoto,
                    onPressed: _uploading ? null : _attachPhoto,
                    icon: _uploading
                        ? const SizedBox(
                            width: 16,
                            height: 16,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        : Icon(LucideIcons.image, size: 19, color: colors.text),
                  ),
                const Spacer(),
                FilledButton.icon(
                  key: const Key('terminal-send'),
                  style: FilledButton.styleFrom(
                    backgroundColor: blue,
                    foregroundColor: Colors.white,
                    shape: const StadiumBorder(),
                  ),
                  onPressed: () => Navigator.of(context).pop(_controller.text),
                  icon: const Icon(LucideIcons.cornerDownLeft, size: 16),
                  label: Text(l10n.sendMessage),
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
          enableSuggestions: false,
          keyboardType: TextInputType.visiblePassword,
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

/// Floating pill bar shown when text is selected in place on the terminal.
class _SelectionBar extends StatelessWidget {
  const _SelectionBar({
    required this.onCopy,
    required this.onSelectAll,
    required this.onHistory,
    required this.onClear,
  });

  final VoidCallback onCopy;
  final VoidCallback onSelectAll;
  final VoidCallback onHistory;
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
          action(
            key: const Key('terminal-selection-history'),
            icon: LucideIcons.history,
            label: l10n.earlierOutput,
            onTap: onHistory,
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
