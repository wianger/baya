/// A session's terminal when its agent runs in a tab of herdr's TUI: that
/// pane's screen, exactly as herdr shows it on the computer, drawn cell by
/// cell at its own size and dragged sideways when wider than the phone.
/// Dragging up and down turns the program's wheel (full-screen agents keep
/// their own history); pinch sizes the text; a tap brings the keyboard up
/// for the line typed into the pane.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/data/preferences/preferences.dart';
import 'package:app/data/terminals/herdr_terminals.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/terminals/ghostty_view.dart';
import 'package:app/ui/terminals/keyboard_follow.dart';
import 'package:app/ui/terminals/session_terminal.dart';
import 'package:app/ui/terminals/terminal_page.dart';
import 'package:app/ui/terminals/wheel_driver.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:provider/provider.dart';

class PaneScreenPage extends StatefulWidget {
  const PaneScreenPage({
    super.key,
    required this.host,
    required this.sessionId,
    required this.title,
  });

  final HostConnection host;
  final String sessionId;
  final String title;

  @override
  State<PaneScreenPage> createState() => _PaneScreenPageState();
}

final _ansi = RegExp(
  r'\x1B\[[0-9;?]*[ -/]*[@-~]|\x1B\][^\x07\x1B]*(?:\x07|\x1B\\)',
);

/// Cells a line takes: wide characters (CJK, emoji) take two.
int _cells(String line) {
  var n = 0;
  for (final rune in line.replaceAll(_ansi, '').runes) {
    final wide =
        (rune >= 0x1100 && rune <= 0x115F) ||
        (rune >= 0x2E80 && rune <= 0xA4CF) ||
        (rune >= 0xAC00 && rune <= 0xD7A3) ||
        (rune >= 0xF900 && rune <= 0xFAFF) ||
        (rune >= 0xFE30 && rune <= 0xFE4F) ||
        (rune >= 0xFF00 && rune <= 0xFF60) ||
        (rune >= 0xFFE0 && rune <= 0xFFE6) ||
        (rune >= 0x1F300 && rune <= 0x1FAFF);
    n += wide ? 2 : 1;
  }
  return n;
}

class _PaneScreenPageState extends State<PaneScreenPage>
    with WidgetsBindingObserver, KeyboardFollow {
  late final _screen = GhosttyController(onOutput: (_) {});
  final _line = TextEditingController();
  final _lineFocus = FocusNode();
  double _font = 13;
  bool _fontLoaded = false;
  bool _fitWidth = false;

  // One finger: a tap, or a drag that turns the wheel. Two: a pinch.
  final _pointers = <int, Offset>{};
  (Offset, Duration)? _touch;
  late final _wheel = WheelDriver(
    onTurns: _turn,
    every: const Duration(milliseconds: 80),
  );
  double? _pinchStart;
  double? _pinchFrom;
  Timer? _poll;
  String _last = '';
  List<String> _lastLines = const [];
  int _lastCols = 0;
  int _idlePolls = 0;
  String? _error;
  bool _busy = false;

  @override
  void initState() {
    super.initState();
    followKeyboard();
    unawaited(_refresh());
  }

  void _schedulePoll([Duration? override]) {
    _poll?.cancel();
    if (!mounted) return;
    final delay =
        override ??
        switch (_idlePolls) {
          <= 1 => const Duration(milliseconds: 400),
          <= 4 => const Duration(milliseconds: 700),
          _ => const Duration(milliseconds: 1200),
        };
    _poll = Timer(delay, () => unawaited(_refresh()));
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (_fontLoaded) return;
    _fontLoaded = true;
    final saved = context.read<Preferences?>()?.terminalFontSize;
    if (saved != null) _font = saved;
  }

  @override
  void dispose() {
    stopFollowingKeyboard();
    _poll?.cancel();
    _wheel.dispose();
    _screen.dispose();
    _line.dispose();
    _lineFocus.dispose();
    super.dispose();
  }

  Future<void> _refresh() async {
    if (_busy) return;
    _busy = true;
    try {
      final result = await widget.host.call('_baya/pane_screen', {
        'sessionId': widget.sessionId,
      });
      final text = result['text'] as String? ?? '';
      if (!mounted) return;
      if (text == _last) {
        _idlePolls++;
        return;
      }
      _idlePolls = 0;
      _last = text;
      final lines = text.replaceAll('\r\n', '\n').split('\n');
      final cols = math.max(20, lines.map(_cells).fold(0, math.max));
      if (_lastLines.isNotEmpty &&
          cols == _lastCols &&
          lines.length == _lastLines.length) {
        // Incremental row update: only rewrite lines that actually changed so
        // Ghostty keeps its dirty-row Picture cache hot for unchanged rows.
        final patch = StringBuffer();
        for (var i = 0; i < lines.length; i++) {
          if (lines[i] != _lastLines[i]) {
            patch.write('\x1b[${i + 1};1H\x1b[2K\x1b[0m${lines[i]}');
          }
        }
        if (patch.isNotEmpty) {
          _screen.write(Uint8List.fromList(utf8.encode(patch.toString())));
        }
      } else {
        final cell = terminalCellSize(_font);
        _screen
          ..reset()
          ..resize(cols, math.max(1, lines.length), cell.width, cell.height)
          ..write(
            Uint8List.fromList(
              utf8.encode('\x1b[H\x1b[2J${lines.join('\r\n')}'),
            ),
          );
      }
      _lastLines = lines;
      _lastCols = cols;
      setState(() => _error = null);
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      _busy = false;
      _schedulePoll();
    }
  }

  Future<void> _input({
    String? text,
    List<String> keys = const [],
    bool haptic = true,
  }) async {
    if (haptic) unawaited(HapticFeedback.selectionClick());
    try {
      await widget.host.call('_baya/pane_input', {
        'sessionId': widget.sessionId,
        'text': ?text,
        if (keys.isNotEmpty) 'keys': keys,
      });
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    }
    _idlePolls = 0;
    _schedulePoll(const Duration(milliseconds: 150));
  }

  double get _spread {
    final points = _pointers.values.take(2).toList();
    return (points[0] - points[1]).distance;
  }

  void _down(PointerDownEvent event) {
    _wheel.stop();
    _pointers[event.pointer] = event.localPosition;
    _touch = _pointers.length == 1
        ? (event.localPosition, event.timeStamp)
        : null;
    if (_pointers.length == 2) {
      _pinchStart = _spread;
      _pinchFrom = _font;
    }
  }

  void _move(PointerMoveEvent event) {
    if (!_pointers.containsKey(event.pointer)) return;
    _pointers[event.pointer] = event.localPosition;
    final start = _pinchStart;
    final from = _pinchFrom;
    if (_pointers.length == 2 && start != null && from != null && start > 8) {
      final size = (from * _spread / start).clamp(7.0, 24.0);
      final stepped = (size * 2).roundToDouble() / 2;
      if (stepped != _font) setState(() => _font = stepped);
      return;
    }
    // Mostly sideways is seeing the rest of a wide screen.
    if (_pointers.length != 1 || event.delta.dy.abs() < event.delta.dx.abs()) {
      return;
    }
    dragDown(event.delta.dy);
    _wheel
      ..line = _font * 1.25
      ..drag(event.delta.dy, event.timeStamp);
  }

  /// [turns] of the program's wheel (up when positive), in one trip to herdr.
  void _turn(int turns) {
    final x = _screen.cols ~/ 2 + 1;
    final y = _screen.rows ~/ 2 + 1;
    final one = '\x1b[<${turns > 0 ? 64 : 65};$x;${y}M';
    unawaited(_input(text: one * turns.abs(), haptic: false));
  }

  void _up(PointerEvent event) {
    _pointers.remove(event.pointer);
    if (_pointers.length < 2) {
      if (_pinchStart != null) {
        final prefs = context.read<Preferences?>();
        if (prefs != null) unawaited(prefs.setTerminalFontSize(_font));
      }
      _pinchStart = null;
      _pinchFrom = null;
    }
    final touch = _touch;
    _touch = null;
    if (event is PointerUpEvent &&
        touch != null &&
        _pointers.isEmpty &&
        (event.localPosition - touch.$1).distance < 12 &&
        event.timeStamp - touch.$2 < const Duration(milliseconds: 350)) {
      if (_lineFocus.hasFocus) {
        unawaited(
          SystemChannels.textInput.invokeMethod<void>('TextInput.show'),
        );
      }
      _lineFocus.requestFocus();
    }
    if (_pointers.isEmpty) _wheel.release();
  }

  /// Its agent moves into herdr-core (the herdr-app window's terminals),
  /// resuming the same conversation: streamed live at the computer's size,
  /// with the shells beside it, as on every computer.
  Future<void> _moveToWindow() async {
    final navigator = Navigator.of(context);
    setState(() => _error = null);
    try {
      await widget.host.call('_baya/session_to_window', {
        'sessionId': widget.sessionId,
      }, const Duration(seconds: 60));
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
      return;
    }
    if (!mounted) return;
    navigator.pop();
    unawaited(
      openSessionTerminal(
        navigator.context,
        host: widget.host,
        sessionId: widget.sessionId,
        title: widget.title,
      ),
    );
  }

  /// A shell in the session's folder, beside its agent.
  Future<void> _newTerminal() async {
    final repository = TerminalsRepository(HostTerminalLink(widget.host));
    try {
      final terminal = await repository.run(fromSession: widget.sessionId);
      if (!mounted) return;
      final prefs = context.read<Preferences?>();
      await Navigator.of(context).push(
        MaterialPageRoute<void>(
          builder: (_) => TerminalPage(
            repository: repository,
            terminal: terminal,
            host: widget.host,
            sessionId: widget.sessionId,
            fontSize: prefs?.terminalFontSize ?? 13,
            onFontSize: prefs == null
                ? null
                : (size) => unawaited(prefs.setTerminalFontSize(size)),
          ),
        ),
      );
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    }
  }

  void _submit() {
    final text = _line.text;
    _line.clear();
    unawaited(_input(text: text.isEmpty ? null : text, keys: ['enter']));
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    Widget key(String label, VoidCallback onTap, {String? semanticsLabel}) =>
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 3),
          child: Semantics(
            button: true,
            label: semanticsLabel ?? label,
            excludeSemantics: semanticsLabel != null,
            child: ActionChip(
              label: Text(label),
              onPressed: onTap,
              shape: const StadiumBorder(),
              labelStyle: context.typo.monoSmall.copyWith(
                fontSize: BayaType.footnote,
              ),
            ),
          ),
        );
    return Scaffold(
      backgroundColor: colors.bg,
      appBar: BayaHeader(
        title: widget.title,
        subtitle: l10n.paneScreenHint,
        actions: [
          HeaderAction(
            key: const Key('pane-fit-width'),
            icon: _fitWidth ? LucideIcons.maximize2 : LucideIcons.minimize2,
            tooltip: _fitWidth ? l10n.actualSize : l10n.fitToWidth,
            onPressed: () {
              unawaited(HapticFeedback.selectionClick());
              setState(() => _fitWidth = !_fitWidth);
            },
          ),
          HeaderAction(
            key: const Key('pane-to-window'),
            icon: LucideIcons.appWindow,
            tooltip: l10n.moveToHerdrApp,
            onPressed: _moveToWindow,
          ),
          HeaderAction(
            key: const Key('pane-new-terminal'),
            icon: LucideIcons.squarePlus,
            tooltip: l10n.newTerminalHere,
            onPressed: _newTerminal,
          ),
        ],
      ).asAppBar(context),
      body: SafeArea(
        top: false,
        child: Column(
          children: [
            if (_error != null)
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 0, 16, 8),
                child: Text(
                  _error!,
                  style: TextStyle(
                    color: colors.error,
                    fontSize: BayaType.caption,
                  ),
                ),
              ),
            // The pane at its own size (dragged sideways) or scaled to fit.
            Expanded(
              child: Listener(
                onPointerDown: _down,
                onPointerMove: _move,
                onPointerUp: _up,
                onPointerCancel: _up,
                child: _fitWidth
                    ? SizedBox.expand(
                        key: const Key('pane-screen-fit-box'),
                        child: FittedBox(
                          alignment: Alignment.topCenter,
                          child: GhosttyView(
                            key: const Key('pane-screen'),
                            controller: _screen,
                            fontSize: _font,
                            fixed: true,
                            onResize: (_, _) {},
                          ),
                        ),
                      )
                    : SingleChildScrollView(
                        key: const Key('pane-screen-sideways'),
                        scrollDirection: Axis.horizontal,
                        // Up and down is the program's wheel, not this view.
                        child: SingleChildScrollView(
                          physics: const NeverScrollableScrollPhysics(),
                          reverse: true,
                          child: GhosttyView(
                            key: const Key('pane-screen'),
                            controller: _screen,
                            fontSize: _font,
                            fixed: true,
                            onResize: (_, _) {},
                          ),
                        ),
                      ),
              ),
            ),
            SizedBox(
              height: 44,
              child: ListView(
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.symmetric(horizontal: 10),
                children: [
                  key('esc', () => _input(keys: ['esc'])),
                  key(
                    '⏎',
                    () => _input(keys: ['enter']),
                    semanticsLabel: 'Enter',
                  ),
                  key(
                    '↑',
                    () => _input(keys: ['up']),
                    semanticsLabel: 'Up arrow',
                  ),
                  key(
                    '↓',
                    () => _input(keys: ['down']),
                    semanticsLabel: 'Down arrow',
                  ),
                  key(
                    '←',
                    () => _input(keys: ['left']),
                    semanticsLabel: 'Left arrow',
                  ),
                  key(
                    '→',
                    () => _input(keys: ['right']),
                    semanticsLabel: 'Right arrow',
                  ),
                  key('tab', () => _input(keys: ['tab'])),
                  key('1', () => _input(text: '1')),
                  key('2', () => _input(text: '2')),
                  key('3', () => _input(text: '3')),
                  key(
                    '^C',
                    () => _input(keys: ['ctrl+c']),
                    semanticsLabel: 'Ctrl+C',
                  ),
                ],
              ),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 6, 12, 10),
              child: Row(
                children: [
                  Expanded(
                    child: TextField(
                      key: const Key('pane-screen-input'),
                      controller: _line,
                      focusNode: _lineFocus,
                      // Enter is a new line; the send button sends.
                      minLines: 1,
                      maxLines: 4,
                      keyboardType: TextInputType.multiline,
                      textInputAction: TextInputAction.newline,
                      decoration: InputDecoration(
                        hintText: l10n.paneScreenType,
                      ),
                    ),
                  ),
                  const SizedBox(width: 8),
                  IconButton.filled(
                    tooltip: l10n.sendMessage,
                    onPressed: _submit,
                    icon: const Icon(LucideIcons.cornerDownLeft, size: 18),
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
