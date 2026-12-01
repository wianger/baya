part of 'remote_screen_page.dart';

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
