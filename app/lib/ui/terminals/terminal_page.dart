/// One of the computer's terminals, styled after Herdr mobile and powered by
/// Ghostty's terminal engine (libghostty-vt).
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
import 'package:app/data/preferences/preferences.dart';
import 'package:app/data/terminals/herdr_terminals.dart';
import 'package:app/data/transfer/file_transfer.dart';
import 'package:app/data/voice/speech_service.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/chat/voice/states/voice_input_state.dart';
import 'package:app/ui/chat/voice/viewmodels/voice_input_viewmodel.dart';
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
import 'package:provider/provider.dart';
import 'package:url_launcher/url_launcher.dart';

part 'terminal_controls.dart';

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
const _defaultFont = 13.0;

class _TerminalPageState extends State<TerminalPage>
    with WidgetsBindingObserver, KeyboardFollow {
  late final _ghostty = GhosttyController(
    onOutput: (data) => _stream?.input(data),
    onClipboardCopy: _handleOsc52Copy,
  );
  final GlobalKey _screenKey = GlobalKey();
  final _keysFocus = FocusNode();
  final _findController = TextEditingController();
  final _findFocus = FocusNode();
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
  String? _ended;
  String? _error;
  late double _fontSize = widget.fontSize.clamp(_minFont, _maxFont);

  /// When `_fixed` is true, scales the whole grid to fit the phone viewport.
  bool _fitWidth = false;

  /// Whether the in-terminal search bar is visible.
  bool _finding = false;
  int _findMatches = 0;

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
  List<String>? _localKeyOrder;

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

  Preferences? _maybePrefs(BuildContext context, {bool watch = false}) {
    try {
      return watch ? context.watch<Preferences>() : context.read<Preferences>();
    } catch (_) {
      return null;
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
    _keysFocus
      ..removeListener(_onFocusChanged)
      ..dispose();
    _ghostty
      ..removeListener(_onTerminalChanged)
      ..dispose();
    _findController.dispose();
    _findFocus.dispose();
    super.dispose();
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

  /// Switches to another terminal in this space, preserving current fit mode.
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
            host: widget.host,
            sessionId: widget.sessionId,
            fontSize: _fontSize,
            onFontSize: widget.onFontSize,
            fixed: _fixed,
          ),
          transitionsBuilder: (_, animation, _, child) =>
              FadeTransition(opacity: animation, child: child),
        ),
      ),
    );
  }

  /// Swiping the header left/right cycles sibling terminals like Herdr mobile.
  void _cycleSibling(int delta) {
    if (_siblings.length < 2) return;
    final current = _siblings.indexWhere(
      (t) => t.address == widget.terminal.address,
    );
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
    final bounds = hasSel ? _ghostty.selectionViewportBounds : null;
    final matches = _finding ? _ghostty.countVisibleMatches() : 0;
    if ((back != _scrolledBack ||
            hasSel != _hasSelection ||
            bounds != _selectionBounds ||
            matches != _findMatches) &&
        mounted) {
      setState(() {
        _scrolledBack = back;
        _hasSelection = hasSel;
        _selectionBounds = bounds;
        _findMatches = matches;
      });
    }
  }

  void _toBottom() => _ghostty.toBottom();

  /// Adjusts font size manually (from menu, dock Page 3, or reset) and triggers
  /// immediate grid reflow when adapting to phone width.
  void _setFontSize(double next) {
    final stepped = ((next.clamp(_minFont, _maxFont)) * 2).roundToDouble() / 2;
    if (stepped == _fontSize) return;
    unawaited(HapticFeedback.selectionClick());
    setState(() => _fontSize = stepped);
    widget.onFontSize?.call(stepped);
    if (_fixed) {
      final cell = terminalCellSize(stepped);
      _ghostty.resize(_size.$1, _size.$2, cell.width, cell.height);
      _showPill('${_size.$1} × ${_size.$2} · ${stepped.toStringAsFixed(1)}pt');
    } else {
      _showPill('${stepped.toStringAsFixed(1)} pt');
    }
  }

  /// Switches live between phone-adapted reflow (`fixed: false`) and desktop
  /// observe mode (`fixed: true`), re-attaching the stream cleanly.
  void _setFixedMode(bool fixed) {
    if (_fixed == fixed) return;
    unawaited(HapticFeedback.selectionClick());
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

  /// The view laid out, rotated or zoomed: the first size attaches.
  void _resized(int cols, int rows) {
    if (_fixed) return;
    if (_pinchFrom != null || _grid != null) {
      _showGrid(cols, rows);
    }
    final stream = _stream;
    if (stream != null) {
      stream.resize(cols, rows);
    } else {
      unawaited(_attach(cols, rows));
    }
  }

  void _showGrid(int cols, int rows) =>
      _showPill('$cols × $rows · ${_fontSize.toStringAsFixed(1)}pt');

  Future<void> _attach(int cols, int rows) async {
    if (_attaching || _stream != null || _ended != null) return;
    _attaching = true;
    try {
      final (stream, info) = await widget.repository.attach(
        widget.terminal.address,
        cols: cols,
        rows: rows,
        observe: _fixed,
      );
      if (!mounted) {
        await stream.close();
        return;
      }
      final ic = info.cols;
      final ir = info.rows;
      final hasAuthoritativeSize = ic != null && ir != null && ic > 0 && ir > 0;
      if (hasAuthoritativeSize && (_fixed || ic != cols || ir != rows)) {
        // Resize Ghostty BEFORE draining buffered history bytes so scrollback
        // parses directly at the authoritative PTY geometry without wrap loss.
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
          if (!_fixed && (ic != cols || ir != rows)) {
            _fixed = true;
          }
        }
      });
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      _attaching = false;
    }
  }

  /// Authoritative PTY resize reported by herdr-core: keep Ghostty's grid
  /// strictly aligned with the incoming byte stream to prevent wrap corruption.
  void _sized((int, int) size) {
    if (size == _size && _ghostty.cols == size.$1 && _ghostty.rows == size.$2) {
      return;
    }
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
    if (_keysFocus.hasFocus && MediaQuery.viewInsetsOf(context).bottom > 0) {
      _keysFocus.unfocus();
      unawaited(SystemChannels.textInput.invokeMethod<void>('TextInput.hide'));
    } else {
      _keysFocus.requestFocus();
      unawaited(SystemChannels.textInput.invokeMethod<void>('TextInput.show'));
    }
  }

  /// Toggles the floating inverted-T directional pad popover (`photo-182250`).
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
  /// (`photo-182244`).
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

  /// Opens the `…` overflow menu with Zoom (`A−`/`A+`/`Reset`), Phone-Fit vs
  /// Computer-Size toggle, Find, Customize Key Bar, History, New, and Close.
  Future<void> _openMenu() async {
    unawaited(HapticFeedback.selectionClick());
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      backgroundColor: Colors.transparent,
      builder: (sheetContext) => StatefulBuilder(
        builder: (context, setSheetState) => _HerdrMenuSheet(
          fontSize: _fontSize,
          cols: _ghostty.cols,
          rows: _ghostty.rows,
          fixed: _fixed,
          fitWidth: _fitWidth,
          onZoomOut: () {
            _setFontSize(_fontSize - 1);
            setSheetState(() {});
          },
          onZoomIn: () {
            _setFontSize(_fontSize + 1);
            setSheetState(() {});
          },
          onZoomReset: () {
            _setFontSize(_defaultFont);
            setSheetState(() {});
          },
          onToggleFixed: (fixed) {
            Navigator.of(sheetContext).pop();
            _setFixedMode(fixed);
          },
          onToggleFitWidth: () {
            Navigator.of(sheetContext).pop();
            setState(() => _fitWidth = !_fitWidth);
          },
          onFind: () {
            Navigator.of(sheetContext).pop();
            _toggleFind();
          },
          onCustomizeKeyBar: () {
            Navigator.of(sheetContext).pop();
            unawaited(_openCustomizeKeyBar());
          },
          onNewTerminal: () {
            Navigator.of(sheetContext).pop();
            unawaited(_newTerminal());
          },
          onCloseTerminal: () {
            Navigator.of(sheetContext).pop();
            unawaited(_close(_info));
          },
        ),
      ),
    );
  }

  Future<void> _openCustomizeKeyBar() async {
    final prefs = _maybePrefs(context);
    final initial =
        _localKeyOrder ??
        prefs?.terminalKeyBarOrder ??
        Preferences.defaultTerminalKeyBarOrder;
    final next = await showModalBottomSheet<List<String>>(
      context: context,
      isScrollControlled: true,
      backgroundColor: Colors.transparent,
      builder: (_) => _KeyBarCustomizeSheet(initialOrder: initial),
    );
    if (!mounted || next == null) return;
    setState(() => _localKeyOrder = next);
    if (prefs != null) {
      unawaited(prefs.setTerminalKeyBarOrder(next));
    }
  }

  /// Maps a global pointer coordinate to a `(col, row)` cell in `_ghostty`,
  /// clamping to grid edges when [clamp] is true (for dragging selection handles).
  (int, int)? _cellAtGlobal(Offset globalPosition, {bool clamp = false}) {
    final box = _screenKey.currentContext?.findRenderObject() as RenderBox?;
    if (box == null ||
        !box.hasSize ||
        _ghostty.cols <= 0 ||
        _ghostty.rows <= 0) {
      return null;
    }
    final local = box.globalToLocal(globalPosition);
    if (!clamp &&
        (local.dx < 0 ||
            local.dy < 0 ||
            local.dx > box.size.width ||
            local.dy > box.size.height)) {
      return null;
    }
    final cell = terminalCellSize(_fontSize);
    final rawCol = ((local.dx - kTerminalHorizontalInset) / cell.width).floor();
    final rawRow = (local.dy / cell.height).floor();
    if (clamp) {
      return (
        rawCol.clamp(0, _ghostty.cols - 1),
        rawRow.clamp(0, _ghostty.rows - 1),
      );
    }
    if (rawCol < 0 ||
        rawRow < 0 ||
        rawCol >= _ghostty.cols ||
        rawRow >= _ghostty.rows) {
      return null;
    }
    return (rawCol, rawRow);
  }

  /// Computes the offset of the terminal screen canvas inside the viewport Stack
  /// (accounts for horizontal scroll offset in fixed-width mode).
  Offset _screenOffsetInStack() {
    final stackBox = _stackKey.currentContext?.findRenderObject() as RenderBox?;
    final screenBox =
        _screenKey.currentContext?.findRenderObject() as RenderBox?;
    if (stackBox == null ||
        screenBox == null ||
        !stackBox.hasSize ||
        !screenBox.hasSize) {
      return Offset.zero;
    }
    return screenBox.localToGlobal(Offset.zero, ancestor: stackBox);
  }

  /// A tap on the terminal clears selection, reveals a tapped link if present,
  /// or brings up the keyboard for direct typing.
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
    _keysFocus.requestFocus();
    unawaited(SystemChannels.textInput.invokeMethod<void>('TextInput.show'));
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
    final host = widget.host;
    final localPort = localPreviewPort(raw);
    if (host != null && localPort != null) {
      try {
        final proxied = await openWebPreview(
          host,
          localPort,
          initialPath: uri.path.isNotEmpty
              ? '${uri.path}${uri.hasQuery ? '?${uri.query}' : ''}'
              : null,
        );
        if (proxied != null) {
          if (mounted) {
            await Navigator.of(context).push(
              MaterialPageRoute<void>(
                builder: (_) => WebPreviewPage(
                  host: host,
                  port: localPort,
                  url: proxied,
                  sessionId: widget.sessionId,
                ),
              ),
            );
          }
          return;
        }
      } catch (_) {
        // Fall through to opening the raw link if proxy setup fails.
      }
    }
    await launchUrl(uri, mode: LaunchMode.externalApplication);
  }

  // ── touch: tap, hold, drag, pinch ─────────────────────────────────────

  final _pointers = <int, Offset>{};
  double? _pinchStart;

  double get _spread {
    final points = _pointers.values.take(2).toList();
    return (points[0] - points[1]).distance;
  }

  (Offset, Duration)? _touch;
  Timer? _hold;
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
      _hold = Timer(const Duration(milliseconds: 500), () {
        _touch = null;
        unawaited(HapticFeedback.mediumImpact());
        final cell = _cellAtGlobal(global);
        if (cell != null) {
          _ghostty.selectWordAt(cell.$1, cell.$2);
          _draggingSelection = true;
          _selectionDragAnchor = cell;
          _lastDragCell = cell;
        }
      });
    }
    if (_pointers.length == 2) {
      _hold?.cancel();
      _draggingSelection = false;
      _selectionDragAnchor = null;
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
    if (_draggingSelection && _pointers.length == 1) {
      final anchor = _selectionDragAnchor;
      final cell = _cellAtGlobal(event.position, clamp: true);
      if (anchor != null && cell != null && cell != _lastDragCell) {
        _lastDragCell = cell;
        unawaited(HapticFeedback.selectionClick());
        _ghostty.setSelectionRange(anchor.$1, anchor.$2, cell.$1, cell.$2);
      }
      return;
    }
    final start = _pinchStart;
    final from = _pinchFrom;
    if (_pointers.length == 2 && start != null && from != null && start > 8) {
      final size = (from * _spread / start).clamp(_minFont, _maxFont);
      final stepped = (size * 2).roundToDouble() / 2;
      if (stepped != _fontSize) setState(() => _fontSize = stepped);
      return;
    }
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
    if (_pointers.isEmpty) {
      _wheel.release();
      _draggingSelection = false;
      _selectionDragAnchor = null;
      _lastDragCell = null;
    }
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

  void _turn(int turns) {
    if (!_ghostty.altScreen) {
      _ghostty.scroll(-turns);
      return;
    }
    final up = turns > 0;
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
            _HerdrTerminalHeader(
              title: info.label,
              subtitle: _headerSubtitle,
              status: info.status?.state,
              online: widget.online?.value ?? true,
              onBack: () => Navigator.of(context).maybePop(),
              onOpenMenu: _openMenu,
              onNewTerminal: () => unawaited(_newTerminal()),
              onSwipePrev: () => _cycleSibling(-1),
              onSwipeNext: () => _cycleSibling(1),
            ),
            _Notice(online: widget.online, ended: _ended, error: _error),
            if (_siblings.isNotEmpty)
              _Tabs(
                terminals: _siblings,
                current: widget.terminal.address,
                onPick: _switchTo,
                onClose: (terminal) => unawaited(_close(terminal)),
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

                  // Anchor the floating Copy popup directly above the selected
                  // text (flipping below when near the top of the viewport) and
                  // horizontally aligned with the selection center.
                  const barHeight = 36.0;
                  const barEstWidth = 224.0;
                  const handleClearance = 30.0;
                  final preferredTop = topEdgeY - barHeight - 10;
                  final barTop = bounds == null
                      ? 10.0
                      : preferredTop >= 8
                      ? preferredTop
                      : (endBottomY + handleClearance).clamp(
                          8.0,
                          (stackH - barHeight - 12).clamp(8.0, stackH),
                        );
                  final selCenterX = bounds == null
                      ? stackW / 2
                      : bounds.startRow == bounds.endRow
                      ? (startX + endX) / 2
                      : stackW / 2;
                  final maxBarLeft = (stackW - barEstWidth - 12).clamp(
                    12.0,
                    stackW,
                  );
                  final barLeft = (selCenterX - barEstWidth / 2).clamp(
                    12.0,
                    maxBarLeft,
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
                      // In-place selection actions anchored next to the selection.
                      if (_hasSelection)
                        Positioned(
                          top: barTop,
                          left: barLeft,
                          child: _SelectionBar(
                            onCopy: _copySelection,
                            onSelectAll: _ghostty.selectAll,
                            onClear: _ghostty.clearSelection,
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
                            child: _HerdrArrowPopover(onArrow: _key),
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
                _HerdrInlineComposer(
                  host: widget.host,
                  sessionId: widget.sessionId,
                  onSend: (text) {
                    _sendComposed(text);
                    if (mounted) setState(() => _composeOpen = false);
                  },
                ),
              _HerdrFloatingDock(
                keyOrder:
                    _localKeyOrder ??
                    _maybePrefs(context, watch: true)?.terminalKeyBarOrder ??
                    Preferences.defaultTerminalKeyBarOrder,
                ctrl: _ctrl,
                alt: _alt,
                dpadOpen: _dpadOpen,
                composeOpen: _composeOpen,
                keyboardActive: _keyboardFocused,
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
                onZoomOut: () => _setFontSize(_fontSize - 1),
                onZoomIn: () => _setFontSize(_fontSize + 1),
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
