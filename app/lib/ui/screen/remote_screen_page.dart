/// A computer's screen, full screen on the phone, to use with touch: as a
/// touchpad or by pointing, pinch to zoom in on small text, a keyboard with
/// the keys a desktop needs. Turn the phone for landscape.
library;

import 'dart:async';
import 'dart:math' as math;

import 'package:app/data/screen/remote_screen.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/screen/screen_gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

part 'remote_screen_chrome.dart';

class RemoteScreenPage extends StatefulWidget {
  const RemoteScreenPage({
    super.key,
    required this.label,
    required this.connect,
  });

  /// The computer's name.
  final String label;

  /// A new session with the computer, not yet started.
  final RemoteScreenSession Function() connect;

  @override
  State<RemoteScreenPage> createState() => _RemoteScreenPageState();
}

/// A blank kept in the hidden field, so a backspace has something to delete.
const _blank = '​';

class _RemoteScreenPageState extends State<RemoteScreenPage>
    with WidgetsBindingObserver {
  late RemoteScreenSession _session = widget.connect();
  late final ScreenGestures _gestures = ScreenGestures(
    send: (message) => _session.input(message),
    toScreen: _toScreen,
    pictureSize: () => _picture.size,
    onZoom: _zoom,
    isZoomed: () => _scale > 1.01,
  );
  final _typing = TextEditingController(text: _blank);
  final _typingFocus = FocusNode();
  ScreenQuality _quality = ScreenQuality.best;
  ScreenCodec _codec = ScreenCodec.auto;
  bool _showStats = false;
  bool _muted = false;
  bool _keyboard = false;
  bool _toolbarCollapsed = false;
  bool _ctrl = false;
  bool _alt = false;
  bool _shift = false;
  String? _toast;
  Timer? _toastHide;
  Timer? _clipPullDelay;
  String? _lastSyncedClipboard;

  /// The picture at zoom 1 (fitted, letterboxed), and how the user zoomed.
  Rect _fitted = Rect.zero;
  double _scale = 1;
  Offset _pan = Offset.zero;

  Rect get _picture => Rect.fromLTWH(
    _fitted.left * _scale + _pan.dx,
    _fitted.top * _scale + _pan.dy,
    _fitted.width * _scale,
    _fitted.height * _scale,
  );

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    unawaited(
      SystemChrome.setEnabledSystemUIMode(SystemUiMode.immersiveSticky),
    );
    unawaited(
      _session.start(
        quality: _quality,
        refresh: _refresh,
        displaySize: _displaySize,
        codec: _codec,
        perfOverlay: _showStats,
        muted: _muted,
      ),
    );
    _session.addListener(_changed);
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed &&
        _session.state == ScreenState.live) {
      unawaited(_autoPushClipboard());
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _toastHide?.cancel();
    _clipPullDelay?.cancel();
    _session.removeListener(_changed);
    _session.dispose();
    _gestures.dispose();
    _typing.dispose();
    _typingFocus.dispose();
    unawaited(SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge));
    super.dispose();
  }

  void _changed() {
    if (mounted) setState(() {});
  }

  Offset? _toScreen(Offset local) {
    final picture = _picture;
    if (picture.isEmpty) return null;
    final x = (local.dx - picture.left) / picture.width;
    final y = (local.dy - picture.top) / picture.height;
    if (x < 0 || y < 0 || x > 1 || y > 1) return null;
    return Offset(x, y);
  }

  void _zoom(double scale, Offset focal, Offset pan) {
    setState(() {
      final next = (_scale * scale).clamp(1.0, 5.0);
      final applied = next / _scale;
      // Keep the point under the fingers under them.
      _pan = focal - (focal - _pan) * applied + pan;
      _scale = next;
      if (_scale == 1) _pan = Offset.zero;
      _clampPan();
    });
  }

  void _clampPan() {
    final size = _viewport;
    if (size == null) return;
    final width = size.width * _scale;
    final height = size.height * _scale;
    _pan = Offset(
      _pan.dx.clamp(size.width - width, 0),
      _pan.dy.clamp(size.height - height, 0),
    );
  }

  Size? _viewport;

  void _layout(Size viewport) {
    _viewport = viewport;
    final video = _videoSize;
    if (video == null) {
      _fitted = Rect.zero;
      return;
    }
    final fit = math.min(
      viewport.width / video.width,
      viewport.height / video.height,
    );
    final size = Size(video.width * fit, video.height * fit);
    _fitted = Rect.fromLTWH(
      (viewport.width - size.width) / 2,
      (viewport.height - size.height) / 2,
      size.width,
      size.height,
    );
  }

  Size? get _videoSize => _session.screenSize;

  /// The phone screen's refresh rate: the stream runs as fast as it shows.
  double get _refresh {
    try {
      return WidgetsBinding
          .instance
          .platformDispatcher
          .displays
          .first
          .refreshRate;
    } catch (_) {
      return 60;
    }
  }

  /// The phone screen's physical pixel size, for 1:1 native streaming.
  Size? get _displaySize {
    try {
      final size =
          WidgetsBinding.instance.platformDispatcher.displays.first.size;
      return size.isEmpty ? null : size;
    } catch (_) {
      return null;
    }
  }

  // ── keyboard ───────────────────────────────────────────────────────────

  void _toggleKeyboard() {
    unawaited(HapticFeedback.selectionClick());
    setState(() => _keyboard = !_keyboard);
    if (_keyboard) {
      _typingFocus.requestFocus();
    } else {
      _typingFocus.unfocus();
    }
  }

  List<String> get _mods => [
    if (_ctrl) 'ctrl',
    if (_alt) 'alt',
    if (_shift) 'shift',
  ];

  void _clearMods() {
    if (_ctrl || _alt || _shift) {
      setState(() => _ctrl = _alt = _shift = false);
    }
  }

  void _key(String key, {List<String> mods = const []}) {
    unawaited(HapticFeedback.selectionClick());
    final allMods = [...mods, ..._mods];
    final hasCtrl = allMods.contains('ctrl');
    if (hasCtrl && key == 'v') {
      unawaited(_pushThenPaste(allMods));
      _clearMods();
      return;
    }
    _session.input({'k': key, 'mods': allMods});
    if (hasCtrl && (key == 'c' || key == 'x')) {
      _clipPullDelay?.cancel();
      _clipPullDelay = Timer(
        const Duration(milliseconds: 280),
        () => unawaited(_autoPullClipboard()),
      );
    }
    _clearMods();
  }

  Future<void> _pushThenPaste(List<String> mods) async {
    await _autoPushClipboard();
    if (!mounted) return;
    _session.input({'k': 'v', 'mods': mods});
  }

  Future<void> _autoPushClipboard() async {
    try {
      final data = await Clipboard.getData(Clipboard.kTextPlain);
      final text = data?.text;
      if (text == null || text.isEmpty || text == _lastSyncedClipboard) return;
      _lastSyncedClipboard = text;
      await _session.pushClipboard(text);
    } catch (_) {
      // Best-effort auto-sync.
    }
  }

  Future<void> _autoPullClipboard() async {
    try {
      final payload = await _session.pullClipboardPayload();
      final text = payload.text;
      if (text == null || text.isEmpty || text == _lastSyncedClipboard) return;
      _lastSyncedClipboard = text;
      await Clipboard.setData(ClipboardData(text: text));
    } catch (_) {
      // Best-effort auto-sync.
    }
  }

  /// The hidden field changed: what was added is typed, a blank that went
  /// missing is a backspace. With a modifier held, a letter is a shortcut.
  void _typed(String value) {
    if (!value.startsWith(_blank)) {
      _key('backspace');
    } else {
      final text = value.substring(_blank.length);
      if (text.isNotEmpty) {
        final lower = text.toLowerCase();
        if (_mods.isNotEmpty &&
            text.length == 1 &&
            RegExp(r'^[a-z0-9]$').hasMatch(lower)) {
          _key(lower);
        } else {
          _session.input({'t': text});
        }
      }
    }
    _typing.value = const TextEditingValue(
      text: _blank,
      selection: TextSelection.collapsed(offset: _blank.length),
    );
  }

  /// Starts over with updated [quality] or [codec]: the computer encodes for it
  /// from the start.
  void _restartStream({ScreenQuality? quality, ScreenCodec? codec}) {
    final nextQuality = quality ?? _quality;
    final nextCodec = codec ?? _codec;
    if (nextQuality == _quality && nextCodec == _codec) return;
    _session
      ..removeListener(_changed)
      ..dispose();
    setState(() {
      _quality = nextQuality;
      _codec = nextCodec;
      _session = widget.connect()..addListener(_changed);
    });
    unawaited(
      _session.start(
        quality: nextQuality,
        refresh: _refresh,
        displaySize: _displaySize,
        codec: nextCodec,
        perfOverlay: _showStats,
        muted: _muted,
      ),
    );
  }

  void _toggleStats() {
    unawaited(HapticFeedback.selectionClick());
    setState(() => _showStats = !_showStats);
    _session.setPerfOverlay(_showStats);
  }

  void _toggleMute() {
    unawaited(HapticFeedback.selectionClick());
    setState(() => _muted = !_muted);
    _session.setMuted(_muted);
  }

  void _showToast(String message) {
    _toastHide?.cancel();
    if (!mounted) return;
    setState(() => _toast = message);
    _toastHide = Timer(const Duration(seconds: 2), () {
      if (mounted) setState(() => _toast = null);
    });
  }

  Future<void> _pushClipboard() async {
    unawaited(HapticFeedback.selectionClick());
    try {
      final image = await RemoteScreenSession.readLocalClipboardImage();
      if (image != null && image.isNotEmpty) {
        await _session.pushClipboardImage(image);
        if (mounted) _showToast(context.l10n.clipboardImageSentToPc);
        return;
      }
      final data = await Clipboard.getData(Clipboard.kTextPlain);
      final text = data?.text;
      if (text == null || text.isEmpty) return;
      await _session.pushClipboard(text);
      if (mounted) _showToast(context.l10n.clipboardSentToPc);
    } catch (_) {
      // Ignore host errors on older hosts.
    }
  }

  Future<void> _pullClipboard() async {
    unawaited(HapticFeedback.selectionClick());
    try {
      final payload = await _session.pullClipboardPayload();
      if (payload.imagePng != null && payload.imagePng!.isNotEmpty) {
        final ok = await RemoteScreenSession.writeLocalClipboardImage(
          payload.imagePng!,
        );
        if (ok && mounted) {
          _showToast(context.l10n.clipboardImageCopiedFromPc);
        }
        return;
      }
      final text = payload.text;
      if (text == null || text.isEmpty) return;
      await Clipboard.setData(ClipboardData(text: text));
      if (mounted) _showToast(context.l10n.clipboardCopiedFromPc);
    } catch (_) {
      // Ignore host errors on older hosts.
    }
  }

  Future<void> _toggleVirtualDisplay() async {
    unawaited(HapticFeedback.selectionClick());
    final next = !_session.virtualDisplayEnabled;
    final view = MediaQuery.sizeOf(context);
    final dpr = MediaQuery.devicePixelRatioOf(context);
    final orientedSize = Size(view.width * dpr, view.height * dpr);
    final stream = streamFor(
      ScreenQuality.native,
      _refresh,
      displaySize: orientedSize.isEmpty ? _displaySize : orientedSize,
      matchOrientation: true,
    );
    final ok = await _session.setVirtualDisplay(
      enabled: next,
      width: stream.width,
      height: stream.height,
      fps: stream.fps,
    );
    if (!mounted) return;
    if (ok) {
      _showToast(
        next
            ? context.l10n.apolloVirtualDisplayOn
            : context.l10n.apolloVirtualDisplayOff,
      );
      if (next && _quality != ScreenQuality.native) {
        _restartStream(quality: ScreenQuality.native);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final session = _session;
    return Scaffold(
      backgroundColor: Colors.black,
      resizeToAvoidBottomInset: true,
      body: Stack(
        children: [
          Positioned.fill(
            child: LayoutBuilder(
              builder: (context, constraints) {
                _layout(constraints.biggest);
                final picture = _picture;
                return Listener(
                  key: const Key('remote-screen-surface'),
                  behavior: HitTestBehavior.opaque,
                  onPointerDown: _gestures.down,
                  onPointerMove: _gestures.move,
                  onPointerUp: _gestures.up,
                  onPointerCancel: _gestures.up,
                  child: Stack(
                    children: [
                      if (!picture.isEmpty)
                        Positioned.fromRect(
                          rect: picture,
                          child: session.texture == null
                              ? const SizedBox.shrink()
                              : Texture(
                                  textureId: session.texture!,
                                  filterQuality: FilterQuality.medium,
                                ),
                        ),
                    ],
                  ),
                );
              },
            ),
          ),
          // Typing goes through a field nobody sees.
          Positioned(
            left: 0,
            bottom: 0,
            width: 1,
            height: 1,
            child: Opacity(
              opacity: 0,
              child: TextField(
                key: const Key('remote-screen-typing'),
                controller: _typing,
                focusNode: _typingFocus,
                autocorrect: false,
                enableSuggestions: false,
                keyboardType: TextInputType.visiblePassword,
                onChanged: _typed,
                onSubmitted: (_) {
                  _key('enter');
                  _typingFocus.requestFocus();
                },
              ),
            ),
          ),
          if (session.state != ScreenState.live)
            Positioned.fill(
              child: _Status(
                label: widget.label,
                session: session,
                onBack: () => Navigator.of(context).maybePop(),
              ),
            ),
          SafeArea(
            child: Align(
              alignment: Alignment.topCenter,
              child: Padding(
                padding: const EdgeInsets.only(top: 6),
                child: _toolbarCollapsed
                    ? DecoratedBox(
                        decoration: ShapeDecoration(
                          color: Colors.black.withValues(alpha: .62),
                          shape: StadiumBorder(
                            side: BorderSide(
                              color: Colors.white.withValues(alpha: .14),
                            ),
                          ),
                        ),
                        child: IconButton(
                          key: const Key('remote-screen-expand-toolbar'),
                          tooltip: context.l10n.showToolbar,
                          onPressed: () =>
                              setState(() => _toolbarCollapsed = false),
                          style: IconButton.styleFrom(
                            foregroundColor: Colors.white,
                            minimumSize: const Size(44, 32),
                            padding: const EdgeInsets.symmetric(horizontal: 10),
                          ),
                          icon: const Icon(LucideIcons.chevronDown, size: 18),
                        ),
                      )
                    : _Toolbar(
                        label: widget.label,
                        session: session,
                        mode: _gestures.mode,
                        keyboard: _keyboard,
                        muted: _muted,
                        statsOn: _showStats,
                        quality: _quality,
                        codec: _codec,
                        zoomed: _scale > 1,
                        onMode: () {
                          unawaited(HapticFeedback.selectionClick());
                          setState(() {
                            _gestures.mode =
                                _gestures.mode == PointerMode.touchpad
                                ? PointerMode.direct
                                : PointerMode.touchpad;
                          });
                        },
                        onKeyboard: _toggleKeyboard,
                        onMute: _toggleMute,
                        onVirtualDisplay: session.virtualDisplaySupported
                            ? () => unawaited(_toggleVirtualDisplay())
                            : null,
                        onPushClipboard: () => unawaited(_pushClipboard()),
                        onPullClipboard: () => unawaited(_pullClipboard()),
                        onStats: _toggleStats,
                        onQuality: (q) => _restartStream(quality: q),
                        onCodec: (c) => _restartStream(codec: c),
                        onFit: () => setState(() {
                          _scale = 1;
                          _pan = Offset.zero;
                        }),
                        onCollapse: () =>
                            setState(() => _toolbarCollapsed = true),
                        onClose: () => Navigator.of(context).maybePop(),
                      ),
              ),
            ),
          ),
          if (session.poor &&
              session.state == ScreenState.live &&
              _quality != ScreenQuality.saver)
            SafeArea(
              child: Align(
                alignment: Alignment.topCenter,
                child: Padding(
                  padding: const EdgeInsets.only(top: 58),
                  child: Material(
                    color: Colors.black.withValues(alpha: .74),
                    shape: StadiumBorder(
                      side: BorderSide(
                        color: Colors.amber.withValues(alpha: .45),
                      ),
                    ),
                    clipBehavior: Clip.antiAlias,
                    child: InkWell(
                      key: const Key('remote-screen-fast-downgrade'),
                      onTap: () => _restartStream(quality: ScreenQuality.saver),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 6,
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            const Icon(
                              LucideIcons.wifiLow,
                              size: 15,
                              color: Colors.amber,
                            ),
                            const SizedBox(width: 6),
                            Text(
                              context.l10n.poorConnectionDowngrade,
                              style: context.typo.sansBody.copyWith(
                                fontSize: BayaType.caption,
                                fontWeight: FontWeight.w600,
                                color: Colors.white,
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          if (_toast != null)
            SafeArea(
              child: Align(
                alignment: Alignment.topCenter,
                child: Padding(
                  padding: EdgeInsets.only(top: session.poor ? 96 : 58),
                  child: IgnorePointer(
                    child: DecoratedBox(
                      key: const Key('remote-screen-toast'),
                      decoration: ShapeDecoration(
                        color: Colors.black.withValues(alpha: .76),
                        shape: StadiumBorder(
                          side: BorderSide(
                            color: Colors.white.withValues(alpha: .16),
                          ),
                        ),
                      ),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 6,
                        ),
                        child: Text(
                          _toast!,
                          style: context.typo.sansBody.copyWith(
                            fontSize: BayaType.caption,
                            color: Colors.white,
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          if (_showStats && session.state == ScreenState.live)
            Positioned(
              left: 12,
              bottom: _keyboard ? 56 : 12,
              child: IgnorePointer(
                child: SafeArea(
                  top: false,
                  child: DecoratedBox(
                    key: const Key('remote-screen-stats-hud'),
                    decoration: BoxDecoration(
                      color: Colors.black.withValues(alpha: .72),
                      borderRadius: BorderRadius.circular(BayaRadius.sm),
                      border: Border.all(
                        color: Colors.white.withValues(alpha: .16),
                      ),
                    ),
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 6,
                      ),
                      child: Text(
                        session.stats?.trim().isNotEmpty == true
                            ? session.stats!.trim()
                            : '…',
                        style: context.typo.monoSmall.copyWith(
                          color: Colors.white.withValues(alpha: .92),
                          fontSize: BayaType.caption,
                          height: 1.3,
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          if (_keyboard)
            Positioned(
              left: 0,
              right: 0,
              bottom: 0,
              child: _Keys(
                ctrl: _ctrl,
                alt: _alt,
                shift: _shift,
                onCtrl: () => setState(() => _ctrl = !_ctrl),
                onAlt: () => setState(() => _alt = !_alt),
                onShift: () => setState(() => _shift = !_shift),
                onKey: _key,
              ),
            ),
        ],
      ),
    );
  }
}
