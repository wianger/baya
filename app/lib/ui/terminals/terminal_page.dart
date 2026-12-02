/// One of the computer's terminals, drawn by Ghostty's terminal engine
/// (libghostty-vt).
///
/// Opens cleanly adapted to the phone's width so lines reflow naturally at any
/// zoom level (pinch or tap A−/A+ to resize text and columns together). Users
/// can also toggle "Keep computer size" (observe mode) from the `…` menu.
///
/// The Chat-matched header swipes left/right to switch panes, keeps a pure `+`
/// button on top-right, and displays horizontal pill tabs with inline close.
/// At the bottom sit Herdr's floating twin pills: a 3-page swipeable key bar
/// (with 4-way arrow popover) on the left, and Enter / Keyboard / Compose
/// (borderless cursor-only editor with paste, voice dictation, and photo upload)
/// on the right.
library;

import 'dart:async';
import 'dart:io';

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/data/terminals/herdr_terminals.dart';
import 'package:app/data/transfer/file_transfer.dart';
import 'package:app/data/voice/speech_service.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/chat/voice/states/voice_input_state.dart';
import 'package:app/ui/chat/voice/viewmodels/voice_input_viewmodel.dart';
import 'package:app/ui/chat/voice/widgets/voice_hold_button.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/preview/web_preview_page.dart';
import 'package:app/ui/preview/web_preview_sheet.dart';
import 'package:app/ui/terminals/ghostty_view.dart';
import 'package:app/ui/terminals/keyboard_follow.dart';
import 'package:app/ui/terminals/wheel_driver.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:image_picker/image_picker.dart';
import 'package:libghostty/libghostty.dart' as vt;
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:lucide_icons_flutter/lucide_icons_300.dart';
import 'package:provider/provider.dart';
import 'package:url_launcher/url_launcher.dart';

part 'terminal_compose.dart';
part 'terminal_controls.dart';
part 'terminal_gestures.dart';
part 'terminal_overlays.dart';

class TerminalPage extends StatefulWidget {
  const TerminalPage({
    super.key,
    required this.repository,
    required this.terminal,
    this.online,
    this.host,
    this.sessionId,
    this.fontSize = 13,
    this.onFontSize,
    this.fixed = false,
  });

  final TerminalsRepository repository;
  final HerdrTerminal terminal;

  /// Whether the computer is reachable now, for the reconnecting note.
  final ValueListenable<bool>? online;

  /// Optional host connection & session ID for subtitle host label and
  /// uploading photos from the Compose sheet straight into the terminal.
  final HostConnection? host;
  final String? sessionId;

  /// The text size to start at, and where pinch / zoom changes are saved.
  final double fontSize;
  final ValueChanged<double>? onFontSize;

  /// Starts in computer-size observe mode when true; defaults to false so the
  /// terminal adapts and reflows to the phone's screen width.
  final bool fixed;

  @override
  State<TerminalPage> createState() => _TerminalPageState();
}

const _minFont = 7.0;
const _maxFont = 24.0;

class _TerminalPageState extends State<TerminalPage>
    with WidgetsBindingObserver, KeyboardFollow {
  late final _ghostty = GhosttyController(
    onOutput: (data) => _stream?.input(data),
    onClipboardCopy: _handleOsc52Copy,
  );
  final GlobalKey _screenKey = GlobalKey();
  final _keysFocus = FocusNode();
  late HerdrTerminal _info = widget.terminal;
  TerminalStream? _stream;
  StreamSubscription<void>? _bytes;
  StreamSubscription<void>? _resets;
  StreamSubscription<void>? _sizes;
  StreamSubscription<void>? _changes;

  /// Whether we currently observe the computer's fixed size (`true`) or adapt
  /// dynamically to the phone viewport (`false`).
  late bool _fixed = widget.fixed;

  /// A fixed terminal's size on the computer.
  late (int, int) _size = (
    widget.terminal.cols ?? 80,
    widget.terminal.rows ?? 24,
  );

  bool _attaching = false;
  int _attachEpoch = 0;
  Timer? _resizeDebounce;
  (int, int)? _pendingResize;
  String? _ended;
  String? _error;
  late double _fontSize = widget.fontSize.clamp(_minFont, _maxFont);

  /// When `_fixed` is true, scales the whole grid to fit the phone viewport.
  bool _fitWidth = false;

  /// Active link tapped in the terminal (OSC 8 or plain URL).
  String? _activeLink;

  /// Scrolled back from the newest output: the way back down shows.
  bool _scrolledBack = false;
  bool _hasSelection = false;
  SelectionViewportBounds? _selectionBounds;
  bool _draggingSelection = false;
  (int, int)? _selectionDragAnchor;
  (int, int)? _lastDragCell;
  final GlobalKey _stackKey = GlobalKey();
  bool _keyboardFocused = false;

  /// Floating status pill (grid dimensions while zooming, or OSC 52 copied).
  double? _pinchFrom;
  String? _grid;
  Timer? _gridHide;

  // One-shot modifiers from the floating key pill, for the next key typed.
  bool _ctrl = false;
  bool _alt = false;
  bool _dpadOpen = false;
  bool _composeOpen = false;

  @override
  void initState() {
    super.initState();
    followKeyboard();
    _keysFocus.addListener(_onFocusChanged);
    _ghostty.addListener(_onTerminalChanged);
    _changes = widget.repository.changes.listen((_) => _refresh());
    unawaited(_refresh());
    unawaited(_loadDesktopTheme());
    if (_fixed) {
      final cell = terminalCellSize(_fontSize);
      _ghostty.resize(_size.$1, _size.$2, cell.width, cell.height);
      unawaited(_attach(_size.$1, _size.$2));
    }
  }

  Future<void> _loadDesktopTheme() async {
    final host = widget.host;
    if (host == null) return;
    try {
      final result = await host.call(
        '_baya/terminal_theme',
        const <String, Object?>{},
      );
      if (!mounted) return;
      if (result['theme'] is Map) {
        final raw = Map<String, dynamic>.from(result['theme'] as Map);
        final override = TerminalThemeOverride.fromJson(raw);
        if (override != null) {
          _ghostty.setThemeOverride(override);
        }
      }
    } catch (_) {
      // Older host or no desktop Ghostty theme config — fall back to app theme.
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
    _resizeDebounce?.cancel();
    _gridHide?.cancel();
    _hold?.cancel();
    _wheel.dispose();
    _keysFocus
      ..removeListener(_onFocusChanged)
      ..dispose();
    _ghostty
      ..removeListener(_onTerminalChanged)
      ..dispose();
    super.dispose();
  }

  /// The keyboard came up or went: the dock's keyboard key follows. The
  /// phone's own measure, since a page this one sits in may take the
  /// keyboard's room out of [MediaQuery].
  @override
  void didChangeMetrics() {
    final was = keyboardUp;
    super.didChangeMetrics();
    if (mounted && keyboardUp != was) setState(() {});
  }

  void _onFocusChanged() {
    if (_keyboardFocused != _keysFocus.hasFocus && mounted) {
      setState(() => _keyboardFocused = _keysFocus.hasFocus);
    }
  }

  void _handleOsc52Copy(String text) {
    unawaited(Clipboard.setData(ClipboardData(text: text)));
    if (!mounted) return;
    _showPill(context.l10n.copied);
  }

  void _showPill(String text) {
    _gridHide?.cancel();
    setState(() => _grid = text);
    _gridHide = Timer(const Duration(milliseconds: 950), () {
      if (mounted) setState(() => _grid = null);
    });
  }

  /// The terminals beside this one: its herdr-app space's, else its folder's.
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
      final currentAddr = _info.address;
      final now = list.terminals.where((t) => t.address == currentAddr);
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

  void _detachCurrentStream() {
    _attachEpoch++;
    _attaching = false;
    _resizeDebounce?.cancel();
    _resizeDebounce = null;
    _pendingResize = null;
    final old = _stream;
    final oldBytes = _bytes;
    final oldResets = _resets;
    final oldSizes = _sizes;
    _stream = null;
    _bytes = null;
    _resets = null;
    _sizes = null;
    unawaited(oldBytes?.cancel());
    unawaited(oldResets?.cancel());
    unawaited(oldSizes?.cancel());
    unawaited(old?.close());
  }

  /// Switches to another terminal in-place, preserving the sibling tab bar and
  /// outer `HostTerminal` online notifier while cleanly detaching the previous
  /// stream before attaching the target terminal.
  void _switchTo(HerdrTerminal terminal) {
    if (terminal.address == _info.address) return;
    unawaited(HapticFeedback.selectionClick());
    _detachCurrentStream();
    _ghostty.reset();
    final nextSize = (terminal.cols ?? 80, terminal.rows ?? 24);
    setState(() {
      _info = terminal;
      _size = nextSize;
      _ended = null;
      _error = null;
      _activeLink = null;
      _dpadOpen = false;
      _composeOpen = false;
      _scrolledBack = false;
      _hasSelection = false;
      _selectionBounds = null;
    });
    if (_fixed) {
      final cell = terminalCellSize(_fontSize);
      _ghostty.resize(nextSize.$1, nextSize.$2, cell.width, cell.height);
      unawaited(_attach(nextSize.$1, nextSize.$2));
    } else {
      unawaited(_attach(_ghostty.cols, _ghostty.rows));
    }
    unawaited(_refresh());
  }

  /// Swiping the header left/right cycles sibling terminals.
  void _cycleSibling(int delta) {
    if (_siblings.length < 2) return;
    final current = _siblings.indexWhere((t) => t.address == _info.address);
    if (current < 0) return;
    final next = (current + delta) % _siblings.length;
    _switchTo(_siblings[next]);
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
    if (terminal.address != _info.address) {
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
      setState(() => _siblings = rest);
      _switchTo(rest[index.clamp(0, rest.length - 1)]);
    }
  }

  void _onTerminalChanged() {
    final back = _ghostty.scrolledBack > 0;
    final hasSel = _ghostty.hasSelection;
    final bounds = hasSel ? _ghostty.selectionViewportBounds : null;
    if ((back != _scrolledBack ||
            hasSel != _hasSelection ||
            bounds != _selectionBounds) &&
        mounted) {
      setState(() {
        _scrolledBack = back;
        _hasSelection = hasSel;
        _selectionBounds = bounds;
      });
    }
  }

  void _toBottom() => _ghostty.toBottom();

  /// Switches live between phone-adapted reflow (`fixed: false`) and desktop
  /// observe mode (`fixed: true`), re-attaching the stream cleanly.
  void _setFixedMode(bool fixed) {
    if (_fixed == fixed) return;
    unawaited(HapticFeedback.selectionClick());
    _detachCurrentStream();
    _ghostty.reset();
    setState(() {
      _fixed = fixed;
      _fitWidth = false;
      _ended = null;
      _error = null;
    });
    if (fixed) {
      final cell = terminalCellSize(_fontSize);
      _ghostty.resize(_size.$1, _size.$2, cell.width, cell.height);
      unawaited(_attach(_size.$1, _size.$2));
    }
  }

  void _flushPendingResize() {
    _resizeDebounce?.cancel();
    _resizeDebounce = null;
    final pending = _pendingResize;
    _pendingResize = null;
    if (pending != null && !_fixed) {
      _stream?.resize(pending.$1, pending.$2);
    }
  }

  /// The view laid out, rotated or zoomed: the first size attaches.
  void _resized(int cols, int rows) {
    if (_fixed) return;
    if (_pinchFrom != null || _grid != null) {
      _showGrid(cols, rows);
    }
    final stream = _stream;
    if (stream != null) {
      // Defer remote PTY resize while actively pinching so rapid font steps
      // do not flood herdr-core with redraw storms and saturate mobile UDP.
      if (_pinchFrom != null) {
        _pendingResize = (cols, rows);
        return;
      }
      _pendingResize = (cols, rows);
      _resizeDebounce?.cancel();
      _resizeDebounce = Timer(
        const Duration(milliseconds: 100),
        _flushPendingResize,
      );
    } else {
      unawaited(_attach(cols, rows));
    }
  }

  void _showGrid(int cols, int rows) =>
      _showPill('$cols × $rows · ${_fontSize.toStringAsFixed(1)}pt');

  Future<void> _attach(int cols, int rows) async {
    if (_attaching || _stream != null || _ended != null) return;
    _attaching = true;
    final epoch = _attachEpoch;
    final targetAddress = _info.address;
    try {
      final (stream, info) = await widget.repository.attach(
        targetAddress,
        cols: cols,
        rows: rows,
        observe: _fixed,
      );
      if (!mounted || epoch != _attachEpoch) {
        await stream.close();
        return;
      }
      final ic = info.cols;
      final ir = info.rows;
      final hasAuthoritativeSize = ic != null && ir != null && ic > 0 && ir > 0;
      if (_fixed && hasAuthoritativeSize) {
        // In computer-size observe mode, resize Ghostty BEFORE draining
        // buffered history bytes so scrollback parses at desktop geometry.
        final cell = terminalCellSize(_fontSize);
        _ghostty.resize(ic, ir, cell.width, cell.height);
      }
      _stream = stream;
      _bytes = stream.bytes.listen(_ghostty.write);
      _resets = stream.resets.listen((_) => _ghostty.reset());
      _sizes = stream.sizes.listen(_sized);
      unawaited(
        stream.ended.then((reason) {
          if (mounted && _stream == stream) setState(() => _ended = reason);
        }),
      );
      setState(() {
        _info = info;
        _error = null;
        if (hasAuthoritativeSize) {
          _size = (ic, ir);
        }
      });
    } catch (error) {
      if (mounted && epoch == _attachEpoch) setState(() => _error = '$error');
    } finally {
      if (epoch == _attachEpoch) _attaching = false;
    }
  }

  /// Authoritative PTY resize reported by herdr-core: update desktop grid size
  /// and keep Ghostty aligned when observing the computer's fixed dimensions.
  void _sized((int, int) size) {
    if (size == _size &&
        (!_fixed || (_ghostty.cols == size.$1 && _ghostty.rows == size.$2))) {
      return;
    }
    setState(() => _size = size);
    if (_fixed) {
      final cell = terminalCellSize(_fontSize);
      _ghostty.resize(size.$1, size.$2, cell.width, cell.height);
    }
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

  void _sendComposed(String text) {
    unawaited(HapticFeedback.lightImpact());
    if (text.isNotEmpty) {
      _stream?.input(_ghostty.encodePaste(text));
    }
    _stream?.input('\r');
    _toBottom();
  }

  /// Shows or dismisses the soft keyboard for direct raw typing.
  void _toggleKeyboard() {
    if (_ended != null) return;
    unawaited(HapticFeedback.selectionClick());
    if (_dpadOpen || _composeOpen) {
      setState(() {
        _dpadOpen = false;
        _composeOpen = false;
      });
    }
    if (_keysFocus.hasFocus && keyboardUp) {
      _keysFocus.unfocus();
      unawaited(SystemChannels.textInput.invokeMethod<void>('TextInput.hide'));
    } else {
      _keysFocus.requestFocus();
      unawaited(SystemChannels.textInput.invokeMethod<void>('TextInput.show'));
    }
  }

  /// Toggles the floating inverted-T directional pad popover.
  void _toggleDpad() {
    if (_ended != null) return;
    unawaited(HapticFeedback.selectionClick());
    setState(() {
      _dpadOpen = !_dpadOpen;
      if (_dpadOpen) {
        _composeOpen = false;
        _keysFocus.unfocus();
      }
    });
  }

  /// Toggles the Herdr inline Compose card directly above the floating pills
  ///.
  void _toggleCompose() {
    if (_ended != null) return;
    unawaited(HapticFeedback.selectionClick());
    setState(() {
      _composeOpen = !_composeOpen;
      if (_composeOpen) {
        _dpadOpen = false;
        _keysFocus.unfocus();
      }
    });
  }

  /// The next way to size it: the phone's width, the computer's size, the
  /// computer's size fitted to the phone's width, and round again.
  void _cycleSize() {
    if (!_fixed) {
      _setFixedMode(true);
    } else if (!_fitWidth) {
      unawaited(HapticFeedback.selectionClick());
      setState(() => _fitWidth = true);
    } else {
      _setFixedMode(false);
    }
  }

  /// Helper for `part` extensions (`terminal_gestures.dart`) to call `setState`.
  void _mutate(VoidCallback fn) => setState(fn);

  // ── touch state (methods live in terminal_gestures.dart) ──────────────

  final _pointers = <int, Offset>{};
  double? _pinchStart;
  (Offset, Duration)? _touch;
  Timer? _hold;
  late final _wheel = WheelDriver(onTurns: _turn);

  Future<void> _newTerminal() async {
    final info = _info;
    try {
      final terminal = await widget.repository.run(
        cwd: info.programCwd ?? info.cwd,
        space: info.labels['herdr.space'],
      );
      if (!mounted) return;
      _switchTo(terminal);
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    }
  }

  String get _headerSubtitle {
    final hostName = widget.host?.host.name ?? '';
    final parts = <String>[
      if (_info.folder.isNotEmpty) _info.folder,
      if (hostName.isNotEmpty) hostName,
      _info.address,
    ];
    return parts.join(' · ');
  }

  /// Fixed desktop terminal: either scaled to fit width or panned sideways.
  Widget _fit(Widget view) {
    if (!_fixed) return view;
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
      body: SafeArea(
        child: Column(
          children: [
            _TerminalHeader(
              title: info.label,
              subtitle: _headerSubtitle,
              status: info.status?.state,
              online: widget.online?.value ?? true,
              onBack: () => Navigator.of(context).maybePop(),
              size: !_fixed
                  ? _SizeMode.phone
                  : _fitWidth
                  ? _SizeMode.fitted
                  : _SizeMode.computer,
              onCycleSize: _cycleSize,
              onNewTerminal: () => unawaited(_newTerminal()),
              onSwipePrev: () => _cycleSibling(-1),
              onSwipeNext: () => _cycleSibling(1),
            ),
            _Notice(online: widget.online, ended: _ended, error: _error),
            if (_siblings.isNotEmpty)
              _Tabs(
                terminals: _siblings,
                current: _info.address,
                onPick: _switchTo,
                onClose: (terminal) => unawaited(_close(terminal)),
              ),
            Expanded(
              child: LayoutBuilder(
                builder: (context, constraints) {
                  final stackW = constraints.maxWidth;
                  final stackH = constraints.maxHeight;
                  final cell = terminalCellSize(_fontSize);
                  final bounds = _selectionBounds;
                  final origin = _hasSelection
                      ? _screenOffsetInStack()
                      : Offset.zero;
                  final startX = bounds != null
                      ? origin.dx +
                            kTerminalHorizontalInset +
                            bounds.startCol * cell.width
                      : 0.0;
                  final startBottomY = bounds != null
                      ? origin.dy + (bounds.startRow + 1) * cell.height
                      : 0.0;
                  final endX = bounds != null
                      ? origin.dx +
                            kTerminalHorizontalInset +
                            (bounds.endCol + 1) * cell.width
                      : 0.0;
                  final endBottomY = bounds != null
                      ? origin.dy + (bounds.endRow + 1) * cell.height
                      : 0.0;
                  final topEdgeY = bounds != null
                      ? origin.dy + bounds.startRow * cell.height
                      : 10.0;

                  // The same toolbar as a chat's selection: above the
                  // selection, below its end handle where there's no room.
                  final selCenterX = bounds == null
                      ? stackW / 2
                      : bounds.startRow == bounds.endRow
                      ? (startX + endX) / 2
                      : stackW / 2;
                  final anchors = TextSelectionToolbarAnchors(
                    primaryAnchor: Offset(selCenterX, topEdgeY),
                    secondaryAnchor: Offset(selCenterX, endBottomY + 30),
                  );

                  return Stack(
                    key: _stackKey,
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
                              fixed: _fixed,
                              onResize: _resized,
                            ),
                          ),
                        ),
                      ),
                      // Direct typing into the terminal whenever the terminal is live.
                      if (live)
                        _RawKeys(
                          focus: _keysFocus,
                          onText: _output,
                          onKey: _key,
                        ),
                      // Draggable teardrop start & end selection handles.
                      if (_hasSelection && bounds != null) ...[
                        Positioned(
                          left: (startX - 28).clamp(-8.0, stackW - 36),
                          top: (startBottomY - 6).clamp(0.0, stackH - 44),
                          child: _SelectionHandle(
                            key: const Key('terminal-selection-handle-start'),
                            isStart: true,
                            onDrag: (globalPos) {
                              final target = _cellAtGlobal(
                                Offset(
                                  globalPos.dx,
                                  globalPos.dy - cell.height * 0.65,
                                ),
                                clamp: true,
                              );
                              if (target != null && target != _lastDragCell) {
                                _lastDragCell = target;
                                unawaited(HapticFeedback.selectionClick());
                                _ghostty.updateSelectionStart(
                                  target.$1,
                                  target.$2,
                                );
                              }
                            },
                            onDragEnd: () => _lastDragCell = null,
                          ),
                        ),
                        Positioned(
                          left: (endX - 16).clamp(-8.0, stackW - 36),
                          top: (endBottomY - 6).clamp(0.0, stackH - 44),
                          child: _SelectionHandle(
                            key: const Key('terminal-selection-handle-end'),
                            isStart: false,
                            onDrag: (globalPos) {
                              final target = _cellAtGlobal(
                                Offset(
                                  globalPos.dx,
                                  globalPos.dy - cell.height * 0.65,
                                ),
                                clamp: true,
                              );
                              if (target != null && target != _lastDragCell) {
                                _lastDragCell = target;
                                unawaited(HapticFeedback.selectionClick());
                                _ghostty.updateSelectionEnd(
                                  target.$1,
                                  target.$2,
                                );
                              }
                            },
                            onDragEnd: () => _lastDragCell = null,
                          ),
                        ),
                      ],
                      // Copy and select all, as a chat's selection offers.
                      if (_hasSelection)
                        Positioned.fill(
                          child: AdaptiveTextSelectionToolbar.buttonItems(
                            key: const Key('terminal-selection-bar'),
                            anchors: anchors,
                            buttonItems: [
                              ContextMenuButtonItem(
                                label: l10n.copy,
                                onPressed: () => unawaited(_copySelection()),
                              ),
                              ContextMenuButtonItem(
                                label: l10n.selectAll,
                                onPressed: _ghostty.selectAll,
                              ),
                            ],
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
                      // Grid size / zoom / OSC 52 pill.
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
                      // Draggable right-edge history scrollbar for fast navigation across 20,000 lines.
                      Positioned(
                        top: 8,
                        right: 2,
                        bottom: 8,
                        child: _TerminalScrollbar(
                          controller: _ghostty,
                          onScrubbing: (label) {
                            if (label != null) {
                              _showPill(label);
                            }
                          },
                        ),
                      ),
                      Positioned(
                        right: 22,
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
                      // Floating inverted-T directional pad popover above ✥.
                      if (live && _dpadOpen) ...[
                        Positioned.fill(
                          child: GestureDetector(
                            behavior: HitTestBehavior.translucent,
                            onTap: () => setState(() => _dpadOpen = false),
                            child: const SizedBox.expand(),
                          ),
                        ),
                        Positioned(
                          left: 0,
                          right: 0,
                          bottom: 4,
                          child: Center(
                            child: _TerminalArrowPopover(onArrow: _key),
                          ),
                        ),
                      ],
                    ],
                  );
                },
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
              if (_composeOpen)
                _TerminalInlineComposer(
                  host: widget.host,
                  sessionId: widget.sessionId,
                  onSend: (text) {
                    _sendComposed(text);
                    if (mounted) setState(() => _composeOpen = false);
                  },
                ),
              _TerminalFloatingDock(
                ctrl: _ctrl,
                alt: _alt,
                dpadOpen: _dpadOpen,
                composeOpen: _composeOpen,
                // Up on screen, not only focused.
                keyboardActive: _keyboardFocused && keyboardUp,
                onCtrl: () {
                  unawaited(HapticFeedback.selectionClick());
                  setState(() => _ctrl = !_ctrl);
                  if (_ctrl) _keysFocus.requestFocus();
                },
                onAlt: () {
                  unawaited(HapticFeedback.selectionClick());
                  setState(() => _alt = !_alt);
                  if (_alt) _keysFocus.requestFocus();
                },
                onKey: _key,
                onShiftTab: () => _key(_Key.tab, shift: true),
                onToggleDpad: _toggleDpad,
                onText: _send,
                onEnter: () => _key(_Key.enter),
                onToggleKeyboard: _toggleKeyboard,
                onOpenCompose: _toggleCompose,
              ),
            ],
          ],
        ),
      ),
    );
  }
}
