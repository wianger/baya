part of 'terminal_page.dart';

/// Pointer gestures, cell hit-testing, word-selection drag, hyperlink/WebView
/// launch, pinch-to-zoom, and wheel/alt-screen scrollback for [_TerminalPageState].
extension _TerminalGestures on _TerminalPageState {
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
          _mutate(() => _activeLink = uri);
          return;
        }
      }
    }
    if (_activeLink != null) _mutate(() => _activeLink = null);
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

  Future<void> _openActiveLink() async {
    final raw = _activeLink;
    if (raw == null) return;
    final uri = Uri.tryParse(raw);
    _mutate(() => _activeLink = null);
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
      if (stepped != _fontSize) _mutate(() => _fontSize = stepped);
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
      _flushPendingResize();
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
}
