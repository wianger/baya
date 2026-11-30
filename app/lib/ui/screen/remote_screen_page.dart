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

class _RemoteScreenPageState extends State<RemoteScreenPage> {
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
  void dispose() {
    _toastHide?.cancel();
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
    _session.input({
      'k': key,
      'mods': [...mods, ..._mods],
    });
    _clearMods();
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
    final stream = streamFor(
      ScreenQuality.native,
      _refresh,
      displaySize: _displaySize,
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

/// Connecting, or why it ended, over a dark screen.
class _Status extends StatelessWidget {
  const _Status({
    required this.label,
    required this.session,
    required this.onBack,
  });

  final String label;
  final RemoteScreenSession session;
  final VoidCallback onBack;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final ended = session.state == ScreenState.ended;
    return ColoredBox(
      color: Colors.black,
      child: Center(
        child: Padding(
          padding: const EdgeInsets.all(32),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (ended)
                const Icon(
                  LucideIcons.monitorOff,
                  color: Colors.white70,
                  size: 30,
                )
              else
                const SizedBox.square(
                  dimension: 26,
                  child: CircularProgressIndicator(
                    strokeWidth: 1.8,
                    color: Colors.white,
                  ),
                ),
              const SizedBox(height: 18),
              Text(
                ended
                    ? l10n.remoteControlEnded
                    : l10n.remoteControlConnecting(label),
                key: const Key('remote-screen-status'),
                textAlign: TextAlign.center,
                style: const TextStyle(
                  color: Colors.white,
                  fontSize: BayaType.callout,
                ),
              ),
              if (!ended && session.stage == 'install') ...[
                const SizedBox(height: 8),
                Text(
                  l10n.remoteControlInstalling,
                  key: const Key('remote-screen-installing'),
                  textAlign: TextAlign.center,
                  style: const TextStyle(
                    color: Colors.white60,
                    fontSize: BayaType.footnote,
                  ),
                ),
              ],
              if (!ended && session.stage == 'pair') ...[
                const SizedBox(height: 8),
                Text(
                  l10n.remoteControlPairing,
                  key: const Key('remote-screen-pairing'),
                  textAlign: TextAlign.center,
                  style: const TextStyle(
                    color: Colors.white60,
                    fontSize: BayaType.footnote,
                  ),
                ),
              ],
              if (ended && session.reason != null) ...[
                const SizedBox(height: 8),
                Text(
                  switch (session.reason) {
                    'not_installed' => l10n.remoteControlNotInstalled,
                    'not_running' => l10n.remoteControlNotRunning,
                    'foreign_account' => l10n.remoteControlForeignAccount,
                    'not_windows' => l10n.remoteControlNotWindows,
                    final other => other!,
                  },
                  textAlign: TextAlign.center,
                  style: const TextStyle(
                    color: Colors.white60,
                    fontSize: BayaType.footnote,
                  ),
                ),
              ],
              if (ended) ...[
                const SizedBox(height: 18),
                OutlinedButton(
                  style: OutlinedButton.styleFrom(
                    foregroundColor: Colors.white,
                    side: const BorderSide(color: Colors.white38),
                  ),
                  onPressed: onBack,
                  child: Text(l10n.close),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

sealed class _StreamOption {
  const _StreamOption();
}

final class _QualityOption extends _StreamOption {
  const _QualityOption(this.quality);
  final ScreenQuality quality;
}

final class _CodecOption extends _StreamOption {
  const _CodecOption(this.codec);
  final ScreenCodec codec;
}

/// A small floating bar: pointer mode, keyboard, stats, quality/codec, fit,
/// close, and how fast the link is.
class _Toolbar extends StatelessWidget {
  const _Toolbar({
    required this.label,
    required this.session,
    required this.mode,
    required this.keyboard,
    required this.muted,
    required this.statsOn,
    required this.quality,
    required this.codec,
    required this.zoomed,
    required this.onMode,
    required this.onKeyboard,
    required this.onMute,
    this.onVirtualDisplay,
    required this.onPushClipboard,
    required this.onPullClipboard,
    required this.onStats,
    required this.onQuality,
    required this.onCodec,
    required this.onFit,
    required this.onCollapse,
    required this.onClose,
  });

  final String label;
  final RemoteScreenSession session;
  final PointerMode mode;
  final bool keyboard;
  final bool muted;
  final bool statsOn;
  final ScreenQuality quality;
  final ScreenCodec codec;
  final bool zoomed;
  final VoidCallback onMode;
  final VoidCallback onKeyboard;
  final VoidCallback onMute;
  final VoidCallback? onVirtualDisplay;
  final VoidCallback onPushClipboard;
  final VoidCallback onPullClipboard;
  final VoidCallback onStats;
  final ValueChanged<ScreenQuality> onQuality;
  final ValueChanged<ScreenCodec> onCodec;
  final VoidCallback onFit;
  final VoidCallback onCollapse;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    Widget button(
      IconData icon,
      String tooltip,
      VoidCallback onTap, {
      bool on = false,
      Key? key,
    }) => IconButton(
      key: key,
      tooltip: tooltip,
      onPressed: onTap,
      style: IconButton.styleFrom(
        backgroundColor: on ? Colors.white : Colors.transparent,
        foregroundColor: on ? Colors.black : Colors.white,
        minimumSize: const Size(40, 40),
      ),
      icon: Icon(icon, size: 20),
    );
    return ConstrainedBox(
      constraints: BoxConstraints(
        maxWidth: math.max(240, MediaQuery.sizeOf(context).width - 16),
      ),
      child: DecoratedBox(
        decoration: ShapeDecoration(
          color: Colors.black.withValues(alpha: .62),
          shape: StadiumBorder(
            side: BorderSide(color: Colors.white.withValues(alpha: .14)),
          ),
        ),
        child: SingleChildScrollView(
          scrollDirection: Axis.horizontal,
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              button(
                LucideIcons.x,
                l10n.close,
                onClose,
                key: const Key('remote-screen-close'),
              ),
              if (session.poor)
                Tooltip(
                  message: l10n.poorConnection,
                  child: Semantics(
                    label: l10n.poorConnection,
                    child: const Padding(
                      padding: EdgeInsets.symmetric(horizontal: 6),
                      child: Icon(
                        LucideIcons.wifiLow,
                        key: Key('remote-screen-poor'),
                        size: 18,
                        color: Colors.white70,
                      ),
                    ),
                  ),
                ),
              button(
                mode == PointerMode.touchpad
                    ? LucideIcons.squareMousePointer
                    : LucideIcons.pointer,
                mode == PointerMode.touchpad
                    ? l10n.pointerTouchpad
                    : l10n.pointerDirect,
                onMode,
                key: const Key('remote-screen-mode'),
              ),
              button(
                LucideIcons.keyboard,
                l10n.keyboard,
                onKeyboard,
                on: keyboard,
                key: const Key('remote-screen-keyboard'),
              ),
              button(
                muted ? LucideIcons.volumeX : LucideIcons.volume2,
                muted ? l10n.unmuteAudio : l10n.muteAudio,
                onMute,
                on: muted,
                key: const Key('remote-screen-mute'),
              ),
              if (onVirtualDisplay != null)
                button(
                  LucideIcons.monitorSmartphone,
                  l10n.apolloVirtualDisplay,
                  onVirtualDisplay!,
                  on: session.virtualDisplayEnabled,
                  key: const Key('remote-screen-virtual-display'),
                ),
              PopupMenuButton<String>(
                key: const Key('remote-screen-clipboard'),
                tooltip: l10n.clipboardSync,
                icon: const Icon(
                  LucideIcons.clipboard,
                  size: 19,
                  color: Colors.white,
                ),
                onSelected: (action) {
                  if (action == 'push') {
                    onPushClipboard();
                  } else if (action == 'pull') {
                    onPullClipboard();
                  }
                },
                itemBuilder: (_) => [
                  PopupMenuItem(
                    value: 'push',
                    child: Text(l10n.sendClipboardToPc),
                  ),
                  PopupMenuItem(
                    value: 'pull',
                    child: Text(l10n.copyClipboardFromPc),
                  ),
                ],
              ),
              button(
                LucideIcons.activity,
                l10n.streamStats,
                onStats,
                on: statsOn,
                key: const Key('remote-screen-stats-toggle'),
              ),
              AnimatedSize(
                duration: BayaMotion.fast,
                child: zoomed
                    ? button(LucideIcons.minimize, l10n.fitScreen, onFit)
                    : const SizedBox.shrink(),
              ),
              PopupMenuButton<_StreamOption>(
                key: const Key('remote-screen-quality-menu'),
                tooltip: l10n.quality,
                icon: const Icon(
                  LucideIcons.gauge,
                  size: 20,
                  color: Colors.white,
                ),
                onSelected: (option) {
                  switch (option) {
                    case _QualityOption(:final quality):
                      onQuality(quality);
                    case _CodecOption(:final codec):
                      onCodec(codec);
                  }
                },
                itemBuilder: (_) => [
                  CheckedPopupMenuItem(
                    value: const _QualityOption(ScreenQuality.native),
                    checked: quality == ScreenQuality.native,
                    child: Text(l10n.qualityNative),
                  ),
                  CheckedPopupMenuItem(
                    value: const _QualityOption(ScreenQuality.best),
                    checked: quality == ScreenQuality.best,
                    child: Text(l10n.qualityBest),
                  ),
                  CheckedPopupMenuItem(
                    value: const _QualityOption(ScreenQuality.balanced),
                    checked: quality == ScreenQuality.balanced,
                    child: Text(l10n.qualityBalanced),
                  ),
                  CheckedPopupMenuItem(
                    value: const _QualityOption(ScreenQuality.saver),
                    checked: quality == ScreenQuality.saver,
                    child: Text(l10n.qualitySaver),
                  ),
                  const PopupMenuDivider(),
                  CheckedPopupMenuItem(
                    value: const _CodecOption(ScreenCodec.auto),
                    checked: codec == ScreenCodec.auto,
                    child: Text(l10n.codecAuto),
                  ),
                  CheckedPopupMenuItem(
                    value: const _CodecOption(ScreenCodec.hevc),
                    checked: codec == ScreenCodec.hevc,
                    child: Text(l10n.codecHevc),
                  ),
                  CheckedPopupMenuItem(
                    value: const _CodecOption(ScreenCodec.av1),
                    checked: codec == ScreenCodec.av1,
                    child: Text(l10n.codecAv1),
                  ),
                  CheckedPopupMenuItem(
                    value: const _CodecOption(ScreenCodec.h264),
                    checked: codec == ScreenCodec.h264,
                    child: Text(l10n.codecH264),
                  ),
                ],
              ),
              button(
                LucideIcons.chevronUp,
                l10n.hideToolbar,
                onCollapse,
                key: const Key('remote-screen-collapse-toolbar'),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// What a desktop needs that a phone keyboard lacks.
class _Keys extends StatelessWidget {
  const _Keys({
    required this.ctrl,
    required this.alt,
    required this.shift,
    required this.onCtrl,
    required this.onAlt,
    required this.onShift,
    required this.onKey,
  });

  final bool ctrl;
  final bool alt;
  final bool shift;
  final VoidCallback onCtrl;
  final VoidCallback onAlt;
  final VoidCallback onShift;
  final void Function(String key, {List<String> mods}) onKey;

  @override
  Widget build(BuildContext context) {
    Widget key(
      String label,
      VoidCallback onTap, {
      bool on = false,
      String? semanticsLabel,
      Key? id,
    }) {
      final spoken = semanticsLabel ?? label;
      return Padding(
        padding: const EdgeInsets.symmetric(horizontal: 2.5),
        child: Semantics(
          button: true,
          toggled: on ? true : null,
          label: spoken,
          excludeSemantics: true,
          child: Tooltip(
            message: spoken,
            child: Material(
              color: on ? Colors.white : Colors.white.withValues(alpha: .12),
              shape: const StadiumBorder(),
              child: InkWell(
                key: id,
                customBorder: const StadiumBorder(),
                onTap: onTap,
                child: Container(
                  constraints: const BoxConstraints(minWidth: 44),
                  height: 36,
                  alignment: Alignment.center,
                  padding: const EdgeInsets.symmetric(horizontal: 10),
                  child: Text(
                    label,
                    style: context.typo.monoSmall.copyWith(
                      fontSize: BayaType.footnote,
                      fontWeight: FontWeight.w600,
                      color: on ? Colors.black : Colors.white,
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      );
    }

    return ColoredBox(
      color: Colors.black.withValues(alpha: .82),
      child: SizedBox(
        height: 48,
        child: ListView(
          key: const Key('remote-screen-keys'),
          scrollDirection: Axis.horizontal,
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 6),
          children: [
            key('esc', () => onKey('escape')),
            key('ctrl', onCtrl, on: ctrl, id: const Key('remote-key-ctrl')),
            key('alt', onAlt, on: alt),
            key('shift', onShift, on: shift),
            key('tab', () => onKey('tab')),
            key('win', () => onKey('win')),
            key('del', () => onKey('delete')),
            key('←', () => onKey('left'), semanticsLabel: 'Left arrow'),
            key('↑', () => onKey('up'), semanticsLabel: 'Up arrow'),
            key('↓', () => onKey('down'), semanticsLabel: 'Down arrow'),
            key('→', () => onKey('right'), semanticsLabel: 'Right arrow'),
            key(
              '⌃C',
              () => onKey('c', mods: const ['ctrl']),
              semanticsLabel: 'Ctrl+C',
              id: const Key('remote-key-copy'),
            ),
            key(
              '⌃V',
              () => onKey('v', mods: const ['ctrl']),
              semanticsLabel: 'Ctrl+V',
            ),
            key(
              '⌃Z',
              () => onKey('z', mods: const ['ctrl']),
              semanticsLabel: 'Ctrl+Z',
            ),
            key(
              'alt⇥',
              () => onKey('tab', mods: const ['alt']),
              semanticsLabel: 'Alt+Tab',
            ),
            key('home', () => onKey('home')),
            key('end', () => onKey('end')),
            for (var i = 1; i <= 12; i++) key('F$i', () => onKey('f$i')),
          ],
        ),
      ),
    );
  }
}
