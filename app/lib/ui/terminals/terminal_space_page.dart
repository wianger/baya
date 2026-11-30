part of 'terminal_page.dart';

/// Result returned when closing [TerminalSpacePage].
sealed class _SpaceAction {
  const _SpaceAction();
}

final class _SpaceSelect extends _SpaceAction {
  const _SpaceSelect(this.terminal);
  final HerdrTerminal terminal;
}

final class _SpaceCreate extends _SpaceAction {
  const _SpaceCreate();
}

/// Herdr mobile's Space / Panes Overview screen (`photo-173041.jpg`):
///
/// - Circular `<` Back and `…` header buttons framing the space name.
/// - Numbered tab pill bar (`1`, `2 ⌄`, `3`, `4`, `+`).
/// - Live terminal preview card(s) with crisp blue border on the active pane.
/// - Dashed `+ Terminal` card to spawn a new terminal in this space.
class TerminalSpacePage extends StatefulWidget {
  const TerminalSpacePage({
    super.key,
    required this.title,
    required this.repository,
    required this.terminals,
    required this.activeAddress,
    required this.activeController,
    required this.onCloseTerminal,
  });

  final String title;
  final TerminalsRepository repository;
  final List<HerdrTerminal> terminals;
  final String activeAddress;
  final GhosttyController activeController;
  final Future<void> Function(HerdrTerminal terminal) onCloseTerminal;

  @override
  State<TerminalSpacePage> createState() => _TerminalSpacePageState();
}

class _TerminalSpacePageState extends State<TerminalSpacePage> {
  late List<HerdrTerminal> _terminals = [...widget.terminals];
  late String _selected = widget.activeAddress;
  final Map<String, GhosttyController> _previews = {};
  final TextEditingController _searchController = TextEditingController();
  bool _searching = false;
  String _query = '';

  @override
  void initState() {
    super.initState();
    _loadPreview(_selected);
  }

  @override
  void dispose() {
    _searchController.dispose();
    for (final ctrl in _previews.values) {
      ctrl.dispose();
    }
    super.dispose();
  }

  List<HerdrTerminal> get _filteredTerminals {
    final q = _query.trim().toLowerCase();
    if (q.isEmpty) return _terminals;
    return [
      for (final t in _terminals)
        if (t.label.toLowerCase().contains(q) ||
            (t.program ?? '').toLowerCase().contains(q) ||
            t.folder.toLowerCase().contains(q) ||
            t.address.toLowerCase().contains(q))
          t,
    ];
  }

  void _loadPreview(String address) {
    if (address == widget.activeAddress || _previews.containsKey(address)) {
      return;
    }
    final ctrl = GhosttyController(onOutput: (_) {});
    _previews[address] = ctrl;
    unawaited(
      widget.repository
          .read(address, lines: 40)
          .then((text) {
            if (!mounted || !_previews.containsKey(address)) return;
            final lines = text.replaceAll('\r\n', '\n').split('\n');
            final tail = lines.length > 32
                ? lines.sublist(lines.length - 32)
                : lines;
            ctrl.write(Uint8List.fromList(utf8.encode(tail.join('\r\n'))));
          })
          .catchError((_) {}),
    );
  }

  Future<void> _close(HerdrTerminal terminal) async {
    await widget.onCloseTerminal(terminal);
    if (!mounted) return;
    if (terminal.address == widget.activeAddress) {
      Navigator.of(context).pop();
      return;
    }
    setState(() {
      _terminals = [
        for (final t in _terminals)
          if (t.address != terminal.address) t,
      ];
      if (_selected == terminal.address && _terminals.isNotEmpty) {
        _selected = _terminals.first.address;
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final dark = Theme.of(context).brightness == Brightness.dark;
    final blue = _herdrBlue(context);
    final l10n = context.l10n;
    final visible = _filteredTerminals;
    final selectedTerminal = visible.isEmpty
        ? null
        : visible.firstWhere(
            (t) => t.address == _selected,
            orElse: () => visible.first,
          );
    final previewController =
        selectedTerminal == null ||
            selectedTerminal.address == widget.activeAddress
        ? widget.activeController
        : (_previews[selectedTerminal.address] ?? widget.activeController);

    Widget roundIconButton({
      required Key key,
      required IconData icon,
      required VoidCallback onTap,
      String? tooltip,
    }) => Tooltip(
      message: tooltip ?? '',
      child: Material(
        key: key,
        color: dark ? colors.surface : Colors.white,
        shape: CircleBorder(
          side: BorderSide(
            color: dark ? colors.border : Colors.black.withValues(alpha: 0.08),
          ),
        ),
        elevation: dark ? 0 : 1,
        shadowColor: Colors.black.withValues(alpha: 0.12),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onTap,
          child: SizedBox(
            width: 42,
            height: 42,
            child: Icon(icon, size: 20, color: blue),
          ),
        ),
      ),
    );

    return Scaffold(
      key: const Key('terminal-space-page'),
      backgroundColor: dark ? colors.bg : const Color(0xFFF3F4F6),
      body: SafeArea(
        child: Column(
          children: [
            // Top bar: circular <, centered space name, circular ...
            Padding(
              padding: const EdgeInsets.fromLTRB(14, 10, 14, 10),
              child: Row(
                children: [
                  roundIconButton(
                    key: const Key('space-back'),
                    icon: LucideIcons.chevronLeft,
                    tooltip: MaterialLocalizations.of(context)
                        .backButtonTooltip,
                    onTap: () => Navigator.of(context).pop(),
                  ),
                  Expanded(
                    child: Text(
                      widget.title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      textAlign: TextAlign.center,
                      style: context.typo.sansBody.copyWith(
                        fontSize: 18,
                        fontWeight: FontWeight.w700,
                        color: colors.text,
                      ),
                    ),
                  ),
                  roundIconButton(
                    key: const Key('space-search-toggle'),
                    icon: _searching ? LucideIcons.x : LucideIcons.search,
                    tooltip: l10n.searchTerminalsHint,
                    onTap: () => setState(() {
                      _searching = !_searching;
                      if (!_searching) {
                        _searchController.clear();
                        _query = '';
                      }
                    }),
                  ),
                  const SizedBox(width: 8),
                  roundIconButton(
                    key: const Key('space-more'),
                    icon: LucideIcons.ellipsis,
                    tooltip: l10n.newTerminalHere,
                    onTap: () =>
                        Navigator.of(context).pop(const _SpaceCreate()),
                  ),
                ],
              ),
            ),
            if (_searching)
              Padding(
                padding: const EdgeInsets.fromLTRB(14, 0, 14, 8),
                child: TextField(
                  key: const Key('space-search'),
                  controller: _searchController,
                  autofocus: true,
                  onChanged: (value) => setState(() => _query = value),
                  style: context.typo.sansBody.copyWith(fontSize: 14),
                  decoration: InputDecoration(
                    hintText: l10n.searchTerminalsHint,
                    prefixIcon: Icon(
                      LucideIcons.search,
                      size: 16,
                      color: colors.muted,
                    ),
                    filled: true,
                    fillColor: dark ? colors.surface : Colors.white,
                    isDense: true,
                    contentPadding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 10,
                    ),
                    border: OutlineInputBorder(
                      borderRadius: BorderRadius.circular(20),
                      borderSide: BorderSide(color: colors.border),
                    ),
                    enabledBorder: OutlineInputBorder(
                      borderRadius: BorderRadius.circular(20),
                      borderSide: BorderSide(color: colors.border),
                    ),
                  ),
                ),
              ),
            // Numbered tab pill strip: 1  [2 v]  3  4  +
            SizedBox(
              height: 44,
              child: ListView(
                key: const Key('terminal-tabs'),
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.symmetric(
                  horizontal: 14,
                  vertical: 4,
                ),
                children: [
                  for (var i = 0; i < visible.length; i++)
                    Padding(
                      padding: const EdgeInsets.only(right: 8),
                      child: _NumberedTabPill(
                        key: ValueKey('terminal-tab-${visible[i].address}'),
                        index: i + 1,
                        selected:
                            visible[i].address == selectedTerminal?.address,
                        onTap: () {
                          unawaited(HapticFeedback.selectionClick());
                          final tapped = visible[i];
                          if (tapped.address == selectedTerminal?.address) {
                            Navigator.of(context).pop(_SpaceSelect(tapped));
                          } else {
                            setState(() => _selected = tapped.address);
                            _loadPreview(tapped.address);
                          }
                        },
                      ),
                    ),
                  Material(
                    key: const Key('space-add-tab'),
                    color: dark
                        ? colors.surface
                        : Colors.black.withValues(alpha: 0.04),
                    shape: CircleBorder(side: BorderSide(color: colors.border)),
                    clipBehavior: Clip.antiAlias,
                    child: InkWell(
                      onTap: () =>
                          Navigator.of(context).pop(const _SpaceCreate()),
                      child: SizedBox(
                        width: 36,
                        height: 36,
                        child: Icon(
                          LucideIcons.plus,
                          size: 17,
                          color: colors.muted2,
                        ),
                      ),
                    ),
                  ),
                ],
              ),
            ),
            // Live terminal preview card + dashed "+ Terminal" card.
            Expanded(
              child: ListView(
                padding: const EdgeInsets.fromLTRB(14, 10, 14, 24),
                children: [
                  if (selectedTerminal != null) ...[
                    _TerminalPreviewCard(
                      terminal: selectedTerminal,
                      controller: previewController,
                      selected: true,
                      onOpen: () =>
                          Navigator.of(context)
                              .pop(_SpaceSelect(selectedTerminal)),
                      onClose: () => unawaited(_close(selectedTerminal)),
                    ),
                    const SizedBox(height: 16),
                  ],
                  _DashedTerminalCard(
                    label: l10n.newTerminalCard,
                    onTap: () =>
                        Navigator.of(context).pop(const _SpaceCreate()),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _NumberedTabPill extends StatelessWidget {
  const _NumberedTabPill({
    super.key,
    required this.index,
    required this.selected,
    required this.onTap,
  });

  final int index;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final dark = Theme.of(context).brightness == Brightness.dark;
    return Material(
      color: selected
          ? (dark ? colors.surface : Colors.white)
          : (dark ? colors.inputFill : Colors.black.withValues(alpha: 0.04)),
      elevation: selected && !dark ? 1.5 : 0,
      shadowColor: Colors.black.withValues(alpha: 0.14),
      shape: selected
          ? StadiumBorder(
              side: BorderSide(
                color: dark
                    ? colors.border
                    : Colors.black.withValues(alpha: 0.08),
              ),
            )
          : CircleBorder(side: BorderSide(color: colors.border)),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
        onTap: onTap,
        child: Container(
          height: 36,
          constraints: BoxConstraints(minWidth: selected ? 54 : 36),
          padding: EdgeInsets.symmetric(horizontal: selected ? 12 : 0),
          alignment: Alignment.center,
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(
                '$index',
                style: context.typo.sansBody.copyWith(
                  fontSize: 13.5,
                  fontWeight: selected ? FontWeight.w700 : FontWeight.w500,
                  color: selected ? colors.text : colors.muted2,
                  height: 1,
                ),
              ),
              if (selected) ...[
                const SizedBox(width: 4),
                Icon(LucideIcons.chevronDown, size: 13, color: colors.text),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _TerminalPreviewCard extends StatelessWidget {
  const _TerminalPreviewCard({
    required this.terminal,
    required this.controller,
    required this.selected,
    required this.onOpen,
    required this.onClose,
  });

  final HerdrTerminal terminal;
  final GhosttyController controller;
  final bool selected;
  final VoidCallback onOpen;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final blue = _herdrBlue(context);
    final l10n = context.l10n;
    final cardHeight = (MediaQuery.sizeOf(context).height * 0.56).clamp(
      300.0,
      520.0,
    );

    return Container(
      height: cardHeight,
      decoration: BoxDecoration(
        color: colors.bg,
        borderRadius: BorderRadius.circular(18),
        border: Border.all(
          color: selected ? blue : colors.border,
          width: selected ? 2 : 1,
        ),
        boxShadow: [
          BoxShadow(
            color: Colors.black.withValues(alpha: 0.05),
            blurRadius: 10,
            offset: const Offset(0, 3),
          ),
        ],
      ),
      clipBehavior: Clip.antiAlias,
      child: Column(
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(14, 10, 6, 4),
            child: Row(
              children: [
                if (terminal.needsYou)
                  Container(
                    width: 7,
                    height: 7,
                    margin: const EdgeInsets.only(right: 6),
                    decoration: BoxDecoration(
                      color: colors.warning,
                      shape: BoxShape.circle,
                    ),
                  ),
                Expanded(
                  child: Text(
                    terminal.label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.typo.sansBody.copyWith(
                      fontSize: 14,
                      fontWeight: FontWeight.w600,
                      color: colors.text,
                    ),
                  ),
                ),
                PopupMenuButton<String>(
                  key: ValueKey('terminal-tab-menu-${terminal.address}'),
                  icon: Icon(
                    LucideIcons.ellipsis,
                    size: 18,
                    color: colors.text,
                  ),
                  onSelected: (value) {
                    if (value == 'close') {
                      onClose();
                    } else if (value == 'open') {
                      onOpen();
                    }
                  },
                  itemBuilder: (context) => [
                    PopupMenuItem(value: 'open', child: Text(terminal.label)),
                    PopupMenuItem(
                      key: ValueKey('terminal-tab-close-${terminal.address}'),
                      value: 'close',
                      child: Text(
                        l10n.closeTerminal(terminal.label),
                        style: TextStyle(color: colors.error),
                      ),
                    ),
                  ],
                ),
              ],
            ),
          ),
          Expanded(
            child: InkWell(
              key: ValueKey('terminal-card-open-${terminal.address}'),
              onTap: onOpen,
              child: IgnorePointer(
                child: Padding(
                  padding: const EdgeInsets.fromLTRB(4, 0, 4, 8),
                  child: GhosttyView(
                    controller: controller,
                    fontSize: 11,
                    onResize: (_, _) {},
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Dashed `+ Terminal` card matching Herdr mobile (`photo-173041.jpg`).
class _DashedTerminalCard extends StatelessWidget {
  const _DashedTerminalCard({required this.label, required this.onTap});

  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final blue = _herdrBlue(context);
    return CustomPaint(
      painter: _DashedRRectPainter(color: colors.border, radius: 16),
      child: Material(
        key: const Key('space-new-terminal'),
        color: Colors.transparent,
        borderRadius: BorderRadius.circular(16),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onTap,
          child: SizedBox(
            height: 78,
            child: Row(
              mainAxisAlignment: MainAxisAlignment.center,
              children: [
                Icon(LucideIcons.plus, size: 18, color: blue),
                const SizedBox(width: 6),
                Text(
                  label,
                  style: context.typo.sansBody.copyWith(
                    fontSize: 15.5,
                    fontWeight: FontWeight.w500,
                    color: blue,
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class _DashedRRectPainter extends CustomPainter {
  const _DashedRRectPainter({required this.color, required this.radius});

  final Color color;
  final double radius;

  @override
  void paint(Canvas canvas, Size size) {
    final paint = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.25;
    final rrect = RRect.fromRectAndRadius(
      Offset.zero & size,
      Radius.circular(radius),
    );
    final path = Path()..addRRect(rrect);
    const dash = 6.0;
    const gap = 5.0;
    for (final metric in path.computeMetrics()) {
      var distance = 0.0;
      while (distance < metric.length) {
        final end = math.min(distance + dash, metric.length);
        canvas.drawPath(metric.extractPath(distance, end), paint);
        distance += dash + gap;
      }
    }
  }

  @override
  bool shouldRepaint(_DashedRRectPainter oldDelegate) =>
      oldDelegate.color != color || oldDelegate.radius != radius;
}
