/// Hold-to-talk, as the chat's composer has it, for any other composer (the
/// terminal's): hold the mic to speak, slide left to cancel, let go to
/// write what was said. [VoiceStrip] shows the recording over the composer.
library;

import 'dart:async';

import 'package:app/l10n/l10n.dart';
import 'package:app/ui/chat/voice/states/voice_input_state.dart';
import 'package:app/ui/chat/voice/viewmodels/voice_input_viewmodel.dart';
import 'package:app/ui/chat/voice/widgets/recording_strip.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons_300.dart';

class VoiceHoldButton extends StatefulWidget {
  const VoiceHoldButton({
    super.key,
    required this.voice,
    required this.onCancelArmed,
    this.disabled = false,
    this.onPermissionDenied,
  });

  final VoiceInputViewModel voice;

  /// The slide passed (or came back from) the cancel distance.
  final ValueChanged<bool> onCancelArmed;
  final bool disabled;
  final VoidCallback? onPermissionDenied;

  /// How far left a slide cancels, as in the chat.
  static const double cancelThreshold = 90;

  @override
  State<VoiceHoldButton> createState() => _VoiceHoldButtonState();
}

class _VoiceHoldButtonState extends State<VoiceHoldButton> {
  final _tooltip = GlobalKey<TooltipState>();
  Timer? _tooltipTimer;
  bool _holding = false;
  bool _armed = false;

  @override
  void dispose() {
    _tooltipTimer?.cancel();
    super.dispose();
  }

  void _arm(bool armed) {
    if (armed == _armed) return;
    _armed = armed;
    widget.onCancelArmed(armed);
  }

  Future<void> _start() async {
    _holding = true;
    _arm(false);
    final voice = widget.voice;
    await voice.startRecording();
    if (!mounted) return;
    // The permission prompt can take the hold: the finger lifted before
    // recording began, so nothing is held any more.
    if (!_holding && voice.state is VoiceRecording) await voice.cancel();
    final s = voice.state;
    if (s is VoiceUnavailable &&
        s.reason == VoiceUnavailableReason.permissionDenied) {
      widget.onPermissionDenied?.call();
    }
  }

  void _end() {
    _holding = false;
    final armed = _armed;
    _arm(false);
    final voice = widget.voice;
    if (voice.state is! VoiceRecording) return;
    unawaited(armed ? voice.cancel() : voice.stopAndTranscribe());
  }

  void _cancel() {
    _holding = false;
    _arm(false);
    final voice = widget.voice;
    if (voice.state is VoiceRecording) {
      unawaited(voice.cancel());
    }
  }

  void _tap() {
    _tooltipTimer?.cancel();
    _tooltip.currentState?.ensureTooltipVisible();
    _tooltipTimer = Timer(const Duration(milliseconds: 1200), () {
      if (mounted) Tooltip.dismissAllToolTips();
    });
  }

  @override
  Widget build(BuildContext context) {
    final s = widget.voice.state;
    if (s is VoiceUnavailable &&
        s.reason == VoiceUnavailableReason.unsupported) {
      return const SizedBox.shrink();
    }
    final colors = context.colors;
    final enabled = !widget.disabled;
    return Semantics(
      button: true,
      label: context.l10n.voiceInput,
      child: Tooltip(
        key: _tooltip,
        message: context.l10n.holdToTalk,
        triggerMode: TooltipTriggerMode.manual,
        child: GestureDetector(
          key: const Key('voice-hold'),
          onTap: enabled ? _tap : null,
          onLongPressStart: enabled ? (_) => unawaited(_start()) : null,
          onLongPressMoveUpdate: enabled
              ? (d) => _arm(
                  d.offsetFromOrigin.dx < -VoiceHoldButton.cancelThreshold,
                )
              : null,
          onLongPressEnd: enabled ? (_) => _end() : null,
          onLongPressCancel: enabled ? _cancel : null,
          child: SizedBox.square(
            dimension: 48,
            child: Center(
              child: Container(
                width: 38,
                height: 38,
                decoration: BoxDecoration(
                  color: colors.inputFill,
                  shape: BoxShape.circle,
                  border: Border.all(color: colors.border, width: .5),
                ),
                child: Icon(
                  LucideIcons300.mic,
                  size: 18,
                  color: enabled ? colors.text : colors.muted,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// What covers a composer while it listens: the recording strip, then the
/// transcribing note; nothing otherwise.
class VoiceStrip extends StatelessWidget {
  const VoiceStrip({super.key, required this.voice, this.cancelArmed = false});

  final VoiceInputViewModel voice;
  final bool cancelArmed;

  @override
  Widget build(BuildContext context) => switch (voice.state) {
    VoiceRecording(:final level, :final elapsed, :final partial) =>
      RecordingStrip(
        level: level,
        elapsed: elapsed,
        maxDuration: voice.maxDuration,
        cancelArmed: cancelArmed,
        partial: partial,
      ),
    VoiceTranscribing() => const TranscribingStrip(),
    _ => const SizedBox.shrink(),
  };
}

/// "Transcribing…" with a spinner, while what was said becomes text.
class TranscribingStrip extends StatelessWidget {
  const TranscribingStrip({super.key});

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Row(
      key: const Key('transcribing-strip'),
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        SizedBox(
          width: 13,
          height: 13,
          child: CircularProgressIndicator(
            strokeWidth: 2,
            color: colors.accent,
          ),
        ),
        const SizedBox(width: 10),
        Text(
          context.l10n.transcribing,
          style: TextStyle(
            fontFamily: kMonoFamily,
            fontSize: BayaType.caption,
            color: colors.muted2,
          ),
        ),
      ],
    );
  }
}
