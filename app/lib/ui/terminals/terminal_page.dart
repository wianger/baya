/// One of the computer's terminals, full screen, made for a phone, drawn
/// by Ghostty's terminal engine (libghostty-vt: the computer's own widths
/// for CJK, emoji and icons).
///
/// It opens for reading: no keyboard over half the screen until asked for
/// (a tap). Pinch to change the text size, which changes the terminal's
/// columns too, so the program on the computer lays itself out for this
/// screen. Dragging scrolls: a full-screen program's own history through
/// its wheel, a shell's scrollback here; a flick keeps going. Hold to read
/// and copy the history as text. Typing goes through a composer by default
/// (the phone's own keyboard, with autocorrect, voice and paste), sent with
/// the send button; "keys" mode types straight into the terminal. When the
/// program waits for an answer, the answers are buttons. The terminal
/// outlives this page and every connection; coming back paints it as it is
/// now.
library;

import 'dart:async';

import 'package:app/data/terminals/herdr_terminals.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/terminals/ghostty_view.dart';
import 'package:app/ui/terminals/keyboard_follow.dart';
import 'package:app/ui/terminals/wheel_driver.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:libghostty/libghostty.dart' as vt;
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:url_launcher/url_launcher.dart';

part 'terminal_controls.dart';
part 'terminal_history_page.dart';

class TerminalPage extends StatefulWidget {
  const TerminalPage({
    super.key,
    required this.repository,
    required this.terminal,
    this.online,
    this.fontSize = 13,
    this.onFontSize,
    this.fixed = false,
  });

  final TerminalsRepository repository;
  final HerdrTerminal terminal;

  /// Whether the computer is reachable now, for the reconnecting note.
  final ValueListenable<bool>? online;

  /// The text size to start at, and where a pinch's result is kept.
  final double fontSize;
  final ValueChanged<double>? onFontSize;

  /// Shown at its own size, which the computer keeps (a pane shown there
  /// too): wider than the phone, it is dragged sideways to see all of it.
  final bool fixed;

  @override
  State<TerminalPage> createState() => _TerminalPageState();
}

const _minFont = 7.0;
const _maxFont = 24.0;

enum _Input { compose, keys }

class _TerminalPageState extends State<TerminalPage>
    with WidgetsBindingObserver, KeyboardFollow {
  late final _ghostty = GhosttyController(
    onOutput: (data) => _stream?.input(data),
    onClipboardCopy: _handleOsc52Copy,
  );
  final GlobalKey _screenKey = GlobalKey();
  final _keysFocus = FocusNode();
  final _line = TextEditingController();
  final _lineFocus = FocusNode();
  final _findController = TextEditingController();
  final _findFocus = FocusNode();
  late HerdrTerminal _info = widget.terminal;
  TerminalStream? _stream;
  StreamSubscription<void>? _bytes;
  StreamSubscription<void>? _resets;
  StreamSubscription<void>? _sizes;
  StreamSubscription<void>? _changes;

  /// A fixed terminal's size on the computer.
  late (int, int) _size = (
    widget.terminal.cols ?? 80,
    widget.terminal.rows ?? 24,
  );

  bool _attaching = false;
  String? _ended;
  String? _error;
  late double _fontSize = widget.fontSize.clamp(_minFont, _maxFont);
  _Input _input = _Input.compose;

  /// For `fixed: true` desktop panes, scale the whole grid to fit the phone
  /// viewport instead of panning horizontally at 1:1 size.
  bool _fitWidth = false;

  /// Whether the in-terminal search bar is visible.
  bool _finding = false;
  int _findMatches = 0;

  /// Active link tapped in the terminal (OSC 8 or plain URL).
  String? _activeLink;

  /// Scrolled back from the newest output: the way back down shows.
  bool _scrolledBack = false;
  bool _hasSelection = false;

  /// While pinching or showing transient status pills (e.g. OSC 52 copied).
  double? _pinchFrom;
  String? _grid;
  Timer? _gridHide;

  // One-shot modifiers from the key bar, for the next key typed.
  bool _ctrl = false;
  bool _alt = false;

  @override
  void initState() {
    super.initState();
    followKeyboard();
    _ghostty.addListener(_onTerminalChanged);
    // Its status (waiting for an answer, working) as hc reports it.
    _changes = widget.repository.changes.listen((_) => _refresh());
    // The terminals beside it, for the tabs.
    unawaited(_refresh());
    // At its own size: no layout to wait for.
    if (widget.fixed) {
      final cell = terminalCellSize(_fontSize);
      _ghostty.resize(_size.$1, _size.$2, cell.width, cell.height);
      unawaited(_attach(_size.$1, _size.$2));
    }
  }

  @override
  void dispose() {
    stopFollowingKeyboard();
    unawaited(_bytes?.cancel());
    unawaited(_resets?.cancel());
    unawaited(_sizes?.cancel());
    unawaited(_changes?.cancel());
    unawaited(_stream?.close());
    _gridHide?.cancel();
    _hold?.cancel();
    _wheel.dispose();
    _ghostty
      ..removeListener(_onTerminalChanged)
      ..dispose();
    _keysFocus.dispose();
    _line.dispose();
    _lineFocus.dispose();
    _findController.dispose();
    _findFocus.dispose();
    super.dispose();
  }

  void _handleOsc52Copy(String text) {
    unawaited(Clipboard.setData(ClipboardData(text: text)));
    if (!mounted) return;
    _showPill(context.l10n.copied);
  }

  void _showPill(String text) {
    _gridHide?.cancel();
    setState(() => _grid = text);
    _gridHide = Timer(const Duration(milliseconds: 900), () {
      if (mounted) setState(() => _grid = null);
    });
  }

  /// The terminals beside this one: its herdr-app space's, else its
  /// folder's (the agent's and the shells opened next to it).
  List<HerdrTerminal> _siblings = const [];

  bool _besides(HerdrTerminal other) {
    if (!other.live) return false;
    final space = _info.labels['herdr.space'];
    if (space != null) return other.labels['herdr.space'] == space;
    return other.folder == _info.folder;
  }

  Future<void> _refresh() async {
    try {
      final list = await widget.repository.list();
      if (!mounted) return;
      final now = list.terminals.where(
        (t) => t.address == widget.terminal.address,
      );
      setState(() {
        if (now.isNotEmpty) _info = now.first;
        _siblings = list.terminals.where(_besides).toList()
          ..sort(
            (a, b) =>
                (a.created ?? DateTime(0)).compareTo(b.created ?? DateTime(0)),
          );
      });
    } catch (_) {
      // Offline: the status shows again once it is back.
    }
  }

  /// Another terminal of the same place, in this page's stead.
  void _switchTo(HerdrTerminal terminal) {
    if (terminal.address == widget.terminal.address) return;
    unawaited(HapticFeedback.selectionClick());
    unawaited(
      Navigator.of(context).pushReplacement(
        PageRouteBuilder<void>(
          transitionDuration: BayaMotion.fast,
          pageBuilder: (_, _, _) => TerminalPage(
            repository: widget.repository,
            terminal: terminal,
            online: widget.online,
            fontSize: _fontSize,
            onFontSize: widget.onFontSize,
            // Every terminal at the computer's size, whichever it was
            // reached from.
            fixed: true,
          ),
          transitionsBuilder: (_, animation, _, child) =>
              FadeTransition(opacity: animation, child: child),
        ),
      ),
    );
  }

  /// Ends [terminal]; closing the one in view shows a neighbour, or leaves.
  Future<void> _close(HerdrTerminal terminal) async {
    unawaited(HapticFeedback.lightImpact());
    final index = _siblings.indexWhere((t) => t.address == terminal.address);
    try {
      await widget.repository.end(terminal.address);
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
      return;
    }
    if (!mounted) return;
    if (terminal.address != widget.terminal.address) {
      setState(() {
        _siblings = [
          for (final t in _siblings)
            if (t.address != terminal.address) t,
        ];
      });
      return;
    }
    final rest = [
      for (final t in _siblings)
        if (t.address != terminal.address) t,
    ];
    if (rest.isEmpty) {
      Navigator.of(context).pop();
    } else {
      _switchTo(rest[index.clamp(0, rest.length - 1)]);
    }
  }

  void _onTerminalChanged() {
    final back = _ghostty.scrolledBack > 0;
    final hasSel = _ghostty.hasSelection;
    final matches = _finding ? _ghostty.countVisibleMatches() : 0;
    if ((back != _scrolledBack ||
            hasSel != _hasSelection ||
            matches != _findMatches) &&
        mounted) {
      setState(() {
        _scrolledBack = back;
        _hasSelection = hasSel;
        _findMatches = matches;
      });
    }
  }

  void _toBottom() => _ghostty.toBottom();

  /// The view laid out, rotated or zoomed: the first size attaches.
  void _resized(int cols, int rows) {
    // Its size is the computer's.
    if (widget.fixed) return;
    if (_pinchFrom != null) _showGrid(cols, rows);
    final stream = _stream;
    if (stream != null) {
      stream.resize(cols, rows);
    } else {
      unawaited(_attach(cols, rows));
    }
  }

  void _showGrid(int cols, int rows) => _showPill('$cols × $rows');

  Future<void> _attach(int cols, int rows) async {
    if (_attaching || _stream != null || _ended != null) return;
    _attaching = true;
    try {
      final (stream, info) = await widget.repository.attach(
        widget.terminal.address,
        cols: cols,
        rows: rows,
        observe: widget.fixed,
      );
      if (!mounted) {
        await stream.close();
        return;
      }
      _stream = stream;
      _bytes = stream.bytes.listen(_ghostty.write);
      _resets = stream.resets.listen((_) => _ghostty.reset());
      _sizes = stream.sizes.listen(_sized);
      unawaited(
        stream.ended.then((reason) {
          if (mounted) setState(() => _ended = reason);
        }),
      );
      setState(() {
        _info = info;
        _error = null;
      });
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      _attaching = false;
    }
  }

  /// A fixed terminal resized on the computer.
  void _sized((int, int) size) {
    if (size == _size) return;
    setState(() => _size = size);
    final cell = terminalCellSize(_fontSize);
    _ghostty.resize(size.$1, size.$2, cell.width, cell.height);
  }

  /// Text typed straight into the terminal, with the key bar's one-shot
  /// Ctrl or Alt on its first character.
  void _output(String data) {
    var out = data;
    if (_ctrl && out.length == 1) {
      final code = out.toLowerCase().codeUnitAt(0);
      if (code >= 0x61 && code <= 0x7a) {
        out = String.fromCharCode(code - 0x60);
      } else if (code >= 0x5b && code <= 0x5f) {
        out = String.fromCharCode(code - 0x40);
      } else if (code == 0x20) {
        out = '\x00';
      }
    }
    if (_alt) out = '\x1b$out';
    if (_ctrl || _alt) setState(() => _ctrl = _alt = false);
    _stream?.input(out);
    _toBottom();
  }

  void _key(_Key key, {bool shift = false}) {
    unawaited(HapticFeedback.selectionClick());
    final ctrl = _ctrl;
    final alt = _alt;
    if (_ctrl || _alt) setState(() => _ctrl = _alt = false);
    final encoded = _ghostty.encodeKey(
      key.vtKey,
      ctrl: ctrl,
      alt: alt,
      shift: shift,
    );
    _stream?.input(
      encoded.isNotEmpty
          ? encoded
          : key.sequence(alt: alt, application: _ghostty.cursorKeys),
    );
    _toBottom();
  }

  void _send(String text) {
    unawaited(HapticFeedback.selectionClick());
    _stream?.input(text);
    _toBottom();
  }

  /// The composer's line, encoded safely for bracketed paste, then Enter.
  void _submit() {
    final text = _line.text;
    unawaited(HapticFeedback.lightImpact());
    if (text.isNotEmpty) {
      _stream?.input(_ghostty.encodePaste(text));
    }
    _stream?.input('\r');
    _line.clear();
    _toBottom();
  }

  /// Maps a global pointer coordinate to a `(col, row)` cell in `_ghostty`,
  /// accounting for padding and any `FittedBox` scaling.
  (int, int)? _cellAtGlobal(Offset globalPosition) {
    final box = _screenKey.currentContext?.findRenderObject() as RenderBox?;
    if (box == null || !box.hasSize) return null;
    final local = box.globalToLocal(globalPosition);
    if (local.dx < 0 ||
        local.dy < 0 ||
        local.dx > box.size.width ||
        local.dy > box.size.height) {
      return null;
    }
    final cell = terminalCellSize(_fontSize);
    final col = ((local.dx - kTerminalHorizontalInset) / cell.width).floor();
    final row = (local.dy / cell.height).floor();
    if (col < 0 || row < 0 || col >= _ghostty.cols || row >= _ghostty.rows) {
      return null;
    }
    return (col, row);
  }

  /// A tap on the terminal clears selection, reveals a tapped link if present,
  /// or brings up the keyboard for typing.
  void _tapped(Offset globalPosition) {
    if (_ghostty.hasSelection) {
      _ghostty.clearSelection();
      return;
    }
    final cell = _cellAtGlobal(globalPosition);
    if (cell != null) {
      final uri = _ghostty.hyperlinkAt(cell.$1, cell.$2);
      if (uri != null && uri.isNotEmpty) {
        final parsed = Uri.tryParse(uri);
        if (parsed != null &&
            (parsed.scheme == 'http' || parsed.scheme == 'https')) {
          setState(() => _activeLink = uri);
          return;
        }
      }
    }
    if (_activeLink != null) setState(() => _activeLink = null);
    if (_ended != null) return;
    final focus = _input == _Input.compose ? _lineFocus : _keysFocus;
    // Already its field's (the keyboard put away by hand): show it again.
    if (focus.hasFocus || _input == _Input.keys) {
      unawaited(SystemChannels.textInput.invokeMethod<void>('TextInput.show'));
    }
    focus.requestFocus();
  }

  Future<void> _copySelection() async {
    final text = _ghostty.selectedText;
    if (text != null && text.isNotEmpty) {
      await Clipboard.setData(ClipboardData(text: text));
      unawaited(HapticFeedback.selectionClick());
      if (mounted) _showPill(context.l10n.copied);
    }
    _ghostty.clearSelection();
  }

  void _toggleFind() {
    unawaited(HapticFeedback.selectionClick());
    setState(() {
      _finding = !_finding;
      if (!_finding) {
        _findController.clear();
        _ghostty.searchQuery = '';
        _findMatches = 0;
      }
    });
    if (_finding) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _findFocus.requestFocus();
      });
    }
  }

  void _onFindChanged(String query) {
    _ghostty.searchQuery = query;
    setState(() => _findMatches = _ghostty.countVisibleMatches());
  }

  Future<void> _openActiveLink() async {
    final raw = _activeLink;
    if (raw == null) return;
    final uri = Uri.tryParse(raw);
    setState(() => _activeLink = null);
    if (uri == null) return;
    await launchUrl(uri, mode: LaunchMode.externalApplication);
  }

  void _toggleInput() {
    unawaited(HapticFeedback.selectionClick());
    setState(() {
      _input = _input == _Input.compose ? _Input.keys : _Input.compose;
    });
    // Once the view has rebuilt for the new mode.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      (_input == _Input.keys ? _keysFocus : _lineFocus).requestFocus();
    });
  }

  // ── touch: tap, hold, drag, pinch ─────────────────────────────────────

  final _pointers = <int, Offset>{};
  double? _pinchStart;

  double get _spread {
    final points = _pointers.values.take(2).toList();
    return (points[0] - points[1]).distance;
  }

  /// Where and when a one-finger touch began, to tell a tap from a drag.
  (Offset, Duration)? _touch;

  /// Holding still opens the history as text, to select and copy.
  Timer? _hold;

  /// A drag turns the program's wheel (a full-screen program keeps its own
  /// history) or scrolls the scrollback here, flicks included.
  late final _wheel = WheelDriver(onTurns: _turn);

  void _down(PointerDownEvent event) {
    _wheel.stop();
    _pointers[event.pointer] = event.localPosition;
    _touch = _pointers.length == 1
        ? (event.localPosition, event.timeStamp)
        : null;
    _hold?.cancel();
    if (_pointers.length == 1) {
      final global = event.position;
      _hold = Timer(const Duration(milliseconds: 550), () {
        _touch = null;
        unawaited(HapticFeedback.mediumImpact());
        final cell = _cellAtGlobal(global);
        if (cell != null && _ghostty.selectWordAt(cell.$1, cell.$2)) {
          return;
        }
        unawaited(_openHistory());
      });
    }
    if (_pointers.length == 2) {
      _hold?.cancel();
      _pinchStart = _spread;
      _pinchFrom = _fontSize;
    }
  }

  void _move(PointerMoveEvent event) {
    if (!_pointers.containsKey(event.pointer)) return;
    _pointers[event.pointer] = event.localPosition;
    final touch = _touch;
    if (touch != null && (event.localPosition - touch.$1).distance > 12) {
      _hold?.cancel();
    }
    final start = _pinchStart;
    final from = _pinchFrom;
    if (_pointers.length == 2 && start != null && from != null && start > 8) {
      final size = (from * _spread / start).clamp(_minFont, _maxFont);
      // Half-point steps: each one changes the grid, so not every frame.
      final stepped = (size * 2).roundToDouble() / 2;
      if (stepped != _fontSize) setState(() => _fontSize = stepped);
      return;
    }
    // One finger, mostly up or down (sideways sees a wide terminal).
    if (_pointers.length != 1 || event.delta.dy.abs() < event.delta.dx.abs()) {
      return;
    }
    dragDown(event.delta.dy);
    _wheel
      ..line = _fontSize * 1.25
      ..drag(event.delta.dy, event.timeStamp);
  }

  void _up(PointerEvent event) {
    _pointers.remove(event.pointer);
    _hold?.cancel();
    if (_pointers.isEmpty) _wheel.release();
    final touch = _touch;
    _touch = null;
    if (event is PointerUpEvent &&
        touch != null &&
        _pointers.isEmpty &&
        (event.localPosition - touch.$1).distance < 12 &&
        event.timeStamp - touch.$2 < const Duration(milliseconds: 350)) {
      _tapped(event.position);
    }
    if (_pointers.length < 2 && _pinchFrom != null) {
      if (_fontSize != _pinchFrom) {
        unawaited(HapticFeedback.selectionClick());
        widget.onFontSize?.call(_fontSize);
      }
      _pinchFrom = null;
      _pinchStart = null;
    }
  }

  /// [turns] of the wheel, up when positive: to a full-screen program, or
  /// this view's scrollback on the main screen.
  void _turn(int turns) {
    if (!_ghostty.altScreen) {
      _ghostty.scroll(-turns);
      return;
    }
    final up = turns > 0;
    // The middle of the screen, 1-based, where the program's main view is.
    final x = _ghostty.cols ~/ 2 + 1;
    final y = _ghostty.rows ~/ 2 + 1;
    final button = up ? 64 : 65;
    final one = !_ghostty.mouseTracking
        ? (up ? '\x1b[A' : '\x1b[B')
        : _ghostty.sgrMouse
        ? '\x1b[<$button;$x;${y}M'
        : '\x1b[M${String.fromCharCodes([32 + button, 32 + x, 32 + y])}';
    _stream?.input(one * turns.abs());
  }

  /// A shell beside this terminal: its folder, its herdr-app space, at the
  /// size the computer gives it.
  Future<void> _newTerminal() async {
    final info = _info;
    try {
      final terminal = await widget.repository.run(
        cwd: info.programCwd ?? info.cwd,
        space: info.labels['herdr.space'],
      );
      if (!mounted) return;
      // Among the tabs, in this page's stead: back still leads to the chat.
      _switchTo(terminal);
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    }
  }

  Future<void> _openHistory() => Navigator.of(context).push(
    MaterialPageRoute<void>(
      builder: (_) => TerminalHistoryPage(
        title: _info.label,
        load: () => widget.repository.read(widget.terminal.address),
        fontSize: _fontSize,
      ),
    ),
  );

  /// A fixed terminal at its own size: either scaled cleanly to fit the phone
  /// viewport (overview) or shown 1:1 and dragged sideways.
  Widget _fit(Widget view) {
    if (!widget.fixed) return view;
    if (_fitWidth) {
      return SizedBox.expand(
        key: const Key('terminal-fit-box'),
        child: FittedBox(alignment: Alignment.topCenter, child: view),
      );
    }
    return SingleChildScrollView(
      key: const Key('terminal-sideways'),
      scrollDirection: Axis.horizontal,
      child: SingleChildScrollView(
        physics: const NeverScrollableScrollPhysics(),
        reverse: true,
        child: view,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final info = _info;
    final live = _ended == null;
    return Scaffold(
      backgroundColor: colors.bg,
      appBar: BayaHeader(
        title: info.label,
        subtitle: '${info.address} · ${info.folder}',
        monoSubtitle: true,
        actions: [
          if (widget.fixed)
            HeaderAction(
              key: const Key('terminal-fit-width'),
              icon: _fitWidth ? LucideIcons.maximize2 : LucideIcons.minimize2,
              tooltip: _fitWidth ? l10n.actualSize : l10n.fitToWidth,
              onPressed: () {
                unawaited(HapticFeedback.selectionClick());
                setState(() => _fitWidth = !_fitWidth);
              },
            ),
          HeaderAction(
            key: const Key('terminal-find-toggle'),
            icon: LucideIcons.search,
            tooltip: l10n.findInTerminal,
            onPressed: _toggleFind,
          ),
          HeaderAction(
            key: const Key('terminal-new'),
            icon: LucideIcons.squarePlus,
            tooltip: l10n.newTerminalHere,
            onPressed: _newTerminal,
          ),
        ],
      ),
      body: SafeArea(
        top: false,
        child: Column(
          children: [
            _Notice(online: widget.online, ended: _ended, error: _error),
            if (_siblings.isNotEmpty)
              _Tabs(
                terminals: _siblings,
                current: widget.terminal.address,
                onPick: _switchTo,
                onClose: _close,
              ),
            if (_finding)
              _FindBar(
                controller: _findController,
                focusNode: _findFocus,
                matches: _findMatches,
                onChanged: _onFindChanged,
                onClose: _toggleFind,
              ),
            Expanded(
              child: Stack(
                children: [
                  Listener(
                    onPointerDown: _down,
                    onPointerMove: _move,
                    onPointerUp: _up,
                    onPointerCancel: _up,
                    child: _fit(
                      KeyedSubtree(
                        key: _screenKey,
                        child: GhosttyView(
                          key: const Key('terminal-screen'),
                          controller: _ghostty,
                          fontSize: _fontSize,
                          fixed: widget.fixed,
                          onResize: _resized,
                        ),
                      ),
                    ),
                  ),
                  // Keys mode: what the phone's keyboard types goes in.
                  if (live && _input == _Input.keys)
                    _RawKeys(focus: _keysFocus, onText: _output, onKey: _key),
                  // In-place selection actions: Copy, Select All, Full History.
                  if (_hasSelection)
                    Positioned(
                      top: 10,
                      left: 12,
                      right: 12,
                      child: Center(
                        child: _SelectionBar(
                          onCopy: _copySelection,
                          onSelectAll: _ghostty.selectAll,
                          onHistory: () {
                            _ghostty.clearSelection();
                            unawaited(_openHistory());
                          },
                          onClear: _ghostty.clearSelection,
                        ),
                      ),
                    ),
                  // Tapped hyperlink pill: open in browser or copy.
                  if (_activeLink != null)
                    Positioned(
                      left: 12,
                      right: 12,
                      bottom: 12,
                      child: _LinkBar(
                        uri: _activeLink!,
                        onOpen: _openActiveLink,
                        onCopy: () {
                          final uri = _activeLink!;
                          setState(() => _activeLink = null);
                          unawaited(
                            Clipboard.setData(ClipboardData(text: uri)),
                          );
                          _showPill(l10n.copied);
                        },
                        onClose: () => setState(() => _activeLink = null),
                      ),
                    ),
                  // The grid while pinching: the program's new size.
                  Positioned(
                    top: 12,
                    left: 0,
                    right: 0,
                    child: IgnorePointer(
                      child: Center(
                        child: AnimatedOpacity(
                          opacity: _grid == null ? 0 : 1,
                          duration: BayaMotion.fast,
                          child: _Pill(
                            key: const Key('terminal-grid'),
                            text: _grid ?? '',
                          ),
                        ),
                      ),
                    ),
                  ),
                  // Back in the scrollback: further back is the whole
                  // history as text, on its own page.
                  if (!_hasSelection)
                    Positioned(
                      top: 10,
                      left: 0,
                      right: 0,
                      child: Center(
                        child: AnimatedScale(
                          scale: _scrolledBack ? 1 : 0,
                          duration: BayaMotion.standard,
                          curve: BayaMotion.spring,
                          child: ActionChip(
                            key: const Key('terminal-earlier'),
                            avatar: const Icon(LucideIcons.history, size: 16),
                            label: Text(l10n.earlierOutput),
                            onPressed: _openHistory,
                            shape: const StadiumBorder(),
                          ),
                        ),
                      ),
                    ),
                  Positioned(
                    right: 14,
                    bottom: _activeLink != null ? 64 : 12,
                    child: AnimatedScale(
                      scale: _scrolledBack ? 1 : 0,
                      duration: BayaMotion.standard,
                      curve: BayaMotion.spring,
                      child: FloatingActionButton.small(
                        key: const Key('terminal-to-bottom'),
                        heroTag: null,
                        tooltip: l10n.jumpToLatest,
                        elevation: 0,
                        backgroundColor: colors.text,
                        foregroundColor: colors.bg,
                        onPressed: _toBottom,
                        child: const Icon(LucideIcons.arrowDown, size: 18),
                      ),
                    ),
                  ),
                ],
              ),
            ),
            if (live) ...[
              AnimatedSize(
                duration: BayaMotion.standard,
                curve: BayaMotion.enter,
                child: info.needsYou
                    ? _Answers(status: info.status!, onAnswer: _send)
                    : const SizedBox(width: double.infinity),
              ),
              _KeyBar(
                ctrl: _ctrl,
                alt: _alt,
                onCtrl: () {
                  final next = !_ctrl;
                  final switched = next && _input == _Input.compose;
                  setState(() {
                    _ctrl = next;
                    if (switched) _input = _Input.keys;
                  });
                  if (switched) {
                    WidgetsBinding.instance.addPostFrameCallback((_) {
                      if (mounted) _keysFocus.requestFocus();
                    });
                  }
                },
                onAlt: () {
                  final next = !_alt;
                  final switched = next && _input == _Input.compose;
                  setState(() {
                    _alt = next;
                    if (switched) _input = _Input.keys;
                  });
                  if (switched) {
                    WidgetsBinding.instance.addPostFrameCallback((_) {
                      if (mounted) _keysFocus.requestFocus();
                    });
                  }
                },
                onKey: _key,
                onShiftTab: () => _key(_Key.tab, shift: true),
                onText: _send,
              ),
              _Composer(
                mode: _input,
                controller: _line,
                focus: _lineFocus,
                onSubmit: _submit,
                onToggle: _toggleInput,
              ),
            ],
          ],
        ),
      ),
    );
  }
}
