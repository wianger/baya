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
import 'package:lucide_icons_flutter/lucide_icons.dart';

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
  );
  final _keysFocus = FocusNode();
  final _line = TextEditingController();
  final _lineFocus = FocusNode();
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

  /// Scrolled back from the newest output: the way back down shows.
  bool _scrolledBack = false;

  /// While pinching: the size it started at, and the grid to show.
  double? _pinchFrom;
  String? _grid;
  Timer? _gridHide;

  // One-shot modifiers from the key bar, for the next key typed.
  bool _ctrl = false;
  bool _alt = false;

  /// What the program asked of the screen, read from its bytes: what a
  /// drag means, how keys and pastes are sent.
  final _modes = ScreenModes();

  @override
  void initState() {
    super.initState();
    followKeyboard();
    _ghostty.addListener(_scrolled);
    // Its status (waiting for an answer, working) as hc reports it.
    _changes = widget.repository.changes.listen((_) => _refresh());
    // The terminals beside it, for the tabs.
    unawaited(_refresh());
    // At its own size: no layout to wait for.
    if (widget.fixed) {
      _ghostty.resize(_size.$1, _size.$2, 8, 16);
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
      ..removeListener(_scrolled)
      ..dispose();
    _keysFocus.dispose();
    _line.dispose();
    _lineFocus.dispose();
    super.dispose();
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

  void _scrolled() {
    final back = _ghostty.scrolledBack > 0;
    if (back != _scrolledBack && mounted) setState(() => _scrolledBack = back);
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

  void _showGrid(int cols, int rows) {
    _gridHide?.cancel();
    setState(() => _grid = '$cols × $rows');
    _gridHide = Timer(const Duration(milliseconds: 900), () {
      if (mounted) setState(() => _grid = null);
    });
  }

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
      _bytes = stream.bytes.listen((bytes) {
        _modes.feed(bytes);
        _ghostty.write(bytes);
      });
      _resets = stream.resets.listen((_) {
        _modes.reset();
        _ghostty.reset();
      });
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
    _ghostty.resize(size.$1, size.$2, 8, 16);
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

  void _key(_Key key) {
    unawaited(HapticFeedback.selectionClick());
    final alt = _alt;
    if (_ctrl || _alt) setState(() => _ctrl = _alt = false);
    _stream?.input(key.sequence(alt: alt, application: _modes.cursorKeys));
    _toBottom();
  }

  void _send(String text) {
    unawaited(HapticFeedback.selectionClick());
    _stream?.input(text);
    _toBottom();
  }

  /// The composer's line, as the program takes a paste, then Enter.
  void _submit() {
    final text = _line.text;
    unawaited(HapticFeedback.lightImpact());
    if (text.isNotEmpty) {
      _stream?.input(_modes.bracketedPaste ? '\x1b[200~$text\x1b[201~' : text);
    }
    _stream?.input('\r');
    _line.clear();
    _toBottom();
  }

  /// A tap on the terminal is for typing: the keyboard comes up, for the
  /// line composed or (keys mode) straight into the terminal.
  void _tapped() {
    if (_ended != null) return;
    final focus = _input == _Input.compose ? _lineFocus : _keysFocus;
    // Already its field's (the keyboard put away by hand): show it again.
    if (focus.hasFocus || _input == _Input.keys) {
      unawaited(SystemChannels.textInput.invokeMethod<void>('TextInput.show'));
    }
    focus.requestFocus();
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
      _hold = Timer(const Duration(milliseconds: 550), () {
        _touch = null;
        unawaited(HapticFeedback.mediumImpact());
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
      _tapped();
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
    if (!_modes.alt) {
      _ghostty.scroll(-turns);
      return;
    }
    final up = turns > 0;
    // The middle of the screen, 1-based, where the program's main view is.
    final x = _ghostty.cols ~/ 2 + 1;
    final y = _ghostty.rows ~/ 2 + 1;
    final button = up ? 64 : 65;
    final one = !_modes.mouse
        ? (up ? '\x1b[A' : '\x1b[B')
        : _modes.sgr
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

  /// A fixed terminal at its own size: wider than the phone, it is dragged
  /// sideways; taller, its bottom (where an agent asks) shows.
  Widget _fit(Widget view) {
    if (!widget.fixed) return view;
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
            Expanded(
              child: Stack(
                children: [
                  Listener(
                    onPointerDown: _down,
                    onPointerMove: _move,
                    onPointerUp: _up,
                    onPointerCancel: _up,
                    child: _fit(
                      GhosttyView(
                        key: const Key('terminal-screen'),
                        controller: _ghostty,
                        fontSize: _fontSize,
                        fixed: widget.fixed,
                        onResize: _resized,
                      ),
                    ),
                  ),
                  // Keys mode: what the phone's keyboard types goes in.
                  if (live && _input == _Input.keys)
                    _RawKeys(focus: _keysFocus, onText: _output, onKey: _key),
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
                    bottom: 12,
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
