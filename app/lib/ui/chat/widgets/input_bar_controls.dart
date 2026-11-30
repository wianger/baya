part of 'input_bar.dart';

/// Compact Stop affordance shown beside Send while a follow-up is typed.
class _InlineStopButton extends StatelessWidget {
  const _InlineStopButton({required this.onTap});

  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return IconButton(
      key: const Key('input-bar-inline-stop'),
      tooltip: context.l10n.stopResponse,
      onPressed: onTap,
      style: IconButton.styleFrom(
        backgroundColor: colors.text,
        foregroundColor: colors.bg,
        fixedSize: const Size(38, 38),
        minimumSize: const Size(48, 48),
        padding: EdgeInsets.zero,
        tapTargetSize: MaterialTapTargetSize.padded,
      ),
      icon: const Icon(LucideIcons.square, size: 14),
    );
  }
}

/// The attach (paperclip) button. Always visible; greyed + inert
/// when [enabled] is false (offline/streaming, a text-only model #9, or an
/// image is already attached).
class _AttachButton extends StatelessWidget {
  const _AttachButton({required this.enabled, required this.onTap});

  final bool enabled;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final fill = enabled
        ? colors.selection
        : colors.surface.withValues(alpha: 0.44);
    // A 34 px circle with a 48 × 48 touch area.
    return IconButton(
      key: const Key('input-bar-attach'),
      tooltip: context.l10n.attachImage,
      onPressed: enabled ? onTap : null,
      style: IconButton.styleFrom(
        backgroundColor: fill,
        disabledBackgroundColor: fill,
        fixedSize: const Size(34, 34),
        minimumSize: const Size(34, 34),
        padding: EdgeInsets.zero,
        tapTargetSize: MaterialTapTargetSize.padded,
      ),
      iconSize: 18,
      icon: Icon(
        LucideIcons.plus,
        color: enabled ? colors.accent : colors.muted.withValues(alpha: 0.35),
      ),
    );
  }
}

/// The composer's photos: a row of thumbnails, each with an "X" to drop
/// it before sending.
class _AttachmentPreviews extends StatelessWidget {
  const _AttachmentPreviews({required this.images, required this.onRemove});

  final List<PickedImage> images;
  final ValueChanged<int> onRemove;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      key: const Key('attach-preview'),
      height: 94,
      child: ListView.builder(
        scrollDirection: Axis.horizontal,
        padding: const EdgeInsets.only(left: 4, top: 6, bottom: 10),
        itemCount: images.length,
        itemBuilder: (context, i) => _AttachmentPreview(
          // By the bytes: removing one keeps the others' thumbnails.
          key: ObjectKey(images[i]),
          index: i,
          image: images[i],
          onRemove: () => onRemove(i),
        ),
      ),
    );
  }
}

class _AttachmentPreview extends StatelessWidget {
  const _AttachmentPreview({
    super.key,
    required this.index,
    required this.image,
    required this.onRemove,
  });

  final int index;
  final PickedImage image;
  final VoidCallback onRemove;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: 84,
      child: Stack(
        clipBehavior: Clip.none,
        children: [
          ClipRRect(
            borderRadius: BorderRadius.circular(BayaRadius.md),
            child: Image.memory(
              image.bytes,
              width: 72,
              height: 72,
              fit: BoxFit.cover,
              gaplessPlayback: true,
            ),
          ),
          Positioned(
            top: -12,
            right: 0,
            child: Semantics(
              button: true,
              label: context.l10n.removeAttachment,
              child: Tooltip(
                message: context.l10n.removeAttachment,
                child: GestureDetector(
                  key: Key('attach-remove-$index'),
                  behavior: HitTestBehavior.opaque,
                  onTap: onRemove,
                  child: Padding(
                    padding: const EdgeInsets.all(8),
                    child: Container(
                      decoration: BoxDecoration(
                        color: Colors.black.withValues(alpha: 0.75),
                        shape: BoxShape.circle,
                        border: Border.all(color: context.colors.border),
                      ),
                      padding: const EdgeInsets.all(3),
                      child: const Icon(
                        LucideIcons.x,
                        size: 14,
                        color: Colors.white,
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _TranscribingStrip extends StatelessWidget {
  const _TranscribingStrip();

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

class _QuickActionsButton extends StatefulWidget {
  const _QuickActionsButton({
    required this.show,
    required this.onPressed,
    required this.label,
  });

  final bool show;
  final VoidCallback? onPressed;
  final String label;

  @override
  State<_QuickActionsButton> createState() => _QuickActionsButtonState();
}

class _QuickActionsButtonState extends State<_QuickActionsButton>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;
  late final Animation<double> _sizeFactor;
  late final Animation<double> _fade;

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(
      vsync: this,
      duration: BayaMotion.emphasized,
      value: widget.show ? 1.0 : 0.0,
    );
    // Timeline (forward = appear): first grow [0.0–0.5], then fade in [0.5–1.0].
    // On reverse (disappear) the order flips → fade out first, then shrink.
    _sizeFactor = CurvedAnimation(
      parent: _controller,
      curve: const Interval(0.0, 0.5, curve: BayaMotion.enter),
    );
    _fade = CurvedAnimation(
      parent: _controller,
      curve: const Interval(0.5, 1.0, curve: BayaMotion.enter),
    );
  }

  @override
  void didUpdateWidget(covariant _QuickActionsButton old) {
    super.didUpdateWidget(old);
    if (widget.show == old.show) return;
    if (widget.show) {
      _controller.forward();
    } else {
      _controller.reverse();
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return SizeTransition(
      sizeFactor: _sizeFactor,
      axis: Axis.horizontal,
      // -1.0 = start (centerLeft) — `alignment:` only exists on Flutter
      // ≥3.44 and breaks the 3.41 CI toolchain; drop the ignore once CI
      // moves to ≥3.44.
      // ignore: deprecated_member_use
      axisAlignment: -1.0,
      child: FadeTransition(
        opacity: _fade,
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 220),
          // The chip looks compact; its touch area is a full 48 tall.
          child: InkWell(
            key: const Key('input-bar-quick-actions'),
            onTap: widget.onPressed,
            customBorder: const StadiumBorder(),
            child: ConstrainedBox(
              constraints: const BoxConstraints(minHeight: 48),
              child: Center(
                widthFactor: 1,
                child: DecoratedBox(
                  // Claude's model chip: a grey pill, the name in full.
                  decoration: ShapeDecoration(
                    color: context.colors.selection,
                    shape: const StadiumBorder(),
                  ),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 16,
                      vertical: 9,
                    ),
                    child: Text(
                      widget.label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.typo.sansBody.copyWith(
                        fontSize: BayaType.subhead,
                        color: context.colors.text,
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

enum _ComposerMode { sendAudio, sendText, cancel }

class _ComposerActionButton extends StatelessWidget {
  const _ComposerActionButton({
    super.key,
    this.tooltipKey,
    this.audioOnly = false,
    required this.streaming,
    required this.hasContent,
    required this.disabled,
    required this.onSendText,
    required this.onCancel,
    required this.onStartAudio,
    required this.voiceEnabled,
    required this.voiceUnsupported,
    required this.onVoiceLongPressStart,
    required this.onVoiceLongPressMoveUpdate,
    required this.onVoiceLongPressEnd,
    required this.onVoiceTap,
  });

  final bool streaming;
  final bool audioOnly;
  final Key? tooltipKey;

  /// Text typed OR an image attached → the button is "send" (decision #6).
  final bool hasContent;
  final bool disabled;
  final VoidCallback onSendText;
  final VoidCallback? onCancel;
  final VoidCallback? onStartAudio;

  // Voice wiring.
  final bool voiceEnabled;
  final bool voiceUnsupported;
  final VoidCallback onVoiceLongPressStart;
  final void Function(LongPressMoveUpdateDetails) onVoiceLongPressMoveUpdate;
  final VoidCallback onVoiceLongPressEnd;
  final VoidCallback onVoiceTap;

  _ComposerMode get _mode {
    if (audioOnly) return _ComposerMode.sendAudio;
    if (streaming && !hasContent) return _ComposerMode.cancel;
    return _ComposerMode.sendText;
  }

  IconData get _icon {
    switch (_mode) {
      case _ComposerMode.cancel:
        return LucideIcons300.square;
      case _ComposerMode.sendText:
        return LucideIcons300.arrowUp;
      case _ComposerMode.sendAudio:
        return LucideIcons300.mic;
    }
  }

  VoidCallback? _resolveTap() {
    switch (_mode) {
      case _ComposerMode.cancel:
        return onCancel;
      case _ComposerMode.sendText:
        return disabled || !hasContent ? null : onSendText;
      case _ComposerMode.sendAudio:
        return disabled ? null : onStartAudio;
    }
  }

  @override
  Widget build(BuildContext context) {
    // Decision #9 edge — no on-device recognition anywhere: hide the mic so
    // the empty field shows just the attach placeholder (dictate via keyboard).
    if (_mode == _ComposerMode.sendAudio && voiceUnsupported) {
      return const SizedBox.shrink();
    }

    final label = _mode == _ComposerMode.sendAudio
        ? context.l10n.voiceInput
        : _mode == _ComposerMode.cancel
        ? context.l10n.stopResponse
        : context.l10n.sendMessage;
    final voiceMode = _mode == _ComposerMode.sendAudio && voiceEnabled;
    return Semantics(
      button: true,
      label: label,
      enabled: _resolveTap() != null,
      child: Tooltip(
        key: tooltipKey,
        message: voiceMode ? context.l10n.holdToTalk : label,
        triggerMode: voiceMode
            ? TooltipTriggerMode.manual
            : TooltipTriggerMode.longPress,
        showDuration: voiceMode ? _voiceTooltipDuration : null,
        child: GestureDetector(
          key: _mode == _ComposerMode.sendAudio
              ? const Key('input-bar-voice')
              : const Key('input-bar-action'),
          onTap: voiceMode ? (disabled ? null : onVoiceTap) : _resolveTap(),
          onLongPressStart: voiceMode && !disabled
              ? (_) => onVoiceLongPressStart()
              : null,
          onLongPressMoveUpdate: voiceMode && !disabled
              ? onVoiceLongPressMoveUpdate
              : null,
          onLongPressEnd: voiceMode && !disabled
              ? (_) => onVoiceLongPressEnd()
              : null,
          child: _button(context),
        ),
      ),
    );
  }

  Widget _button(BuildContext context) {
    final colors = context.colors;
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    final visualEnabled =
        !disabled && (_mode != _ComposerMode.sendText || hasContent);
    final isVoice = _mode == _ComposerMode.sendAudio;
    final background = !visualEnabled
        ? colors.inputFill
        : isVoice
        ? colors.inputFill
        : colors.text;
    final foreground = !visualEnabled
        ? colors.muted
        : isVoice
        ? colors.text
        : colors.bg;
    return AnimatedContainer(
      duration: reduceMotion ? Duration.zero : BayaMotion.standard,
      curve: BayaMotion.enter,
      // 48 × 48 to touch around the 38 px circle.
      width: 48,
      height: 48,
      child: Center(
        child: AnimatedContainer(
          duration: reduceMotion ? Duration.zero : BayaMotion.standard,
          curve: BayaMotion.enter,
          // Both actions share one 38px circle so the pair reads as a set
          // instead of a small mic next to a large square send.
          width: 38,
          height: 38,
          decoration: BoxDecoration(
            color: background,
            shape: BoxShape.circle,
            border: Border.all(
              // Keep a hairline on the quiet states so the mic and the
              // (disabled) send read as a matching pair of circle buttons.
              color: visualEnabled
                  ? (isVoice ? colors.border : Colors.transparent)
                  : colors.border,
              width: 0.5,
            ),
          ),
          child: AnimatedSwitcher(
            duration: reduceMotion ? Duration.zero : BayaMotion.fast,
            switchInCurve: BayaMotion.enter,
            switchOutCurve: BayaMotion.exit,
            transitionBuilder: (child, anim) => reduceMotion
                ? child
                : FadeTransition(
                    opacity: anim,
                    child: ScaleTransition(
                      scale: Tween<double>(begin: .82, end: 1).animate(anim),
                      child: child,
                    ),
                  ),
            child: Icon(
              _icon,
              key: ValueKey(_mode),
              color: foreground,
              // Lucide 300 matches the hairline weight used by native mobile
              // composer controls without making the glyph visually weak.
              size: 18,
            ),
          ),
        ),
      ),
    );
  }
}

class _SlashCommand {
  const _SlashCommand(this.id, this.label, this.hint, this.icon);
  final String id;
  final String label;
  final String hint;
  final IconData icon;
}

class _SlashPalette extends StatelessWidget {
  const _SlashPalette({
    required this.query,
    required this.agentCommands,
    required this.loading,
    required this.error,
    required this.onSelected,
  });

  final String query;
  final List<AgentCommand> agentCommands;
  final bool loading;
  final String? error;
  final void Function(String id, String raw) onSelected;

  List<_SlashCommand> _commands(BuildContext context) {
    final l10n = context.l10n;
    return [
      _SlashCommand('new', l10n.newSession, '/new', LucideIcons.squarePen),
      _SlashCommand(
        'workspace',
        l10n.newWorkspace,
        '/workspace',
        LucideIcons.folderPlus,
      ),
      _SlashCommand(
        'attach',
        l10n.attachImage,
        '/attach',
        LucideIcons.paperclip,
      ),
      _SlashCommand(
        'settings',
        l10n.settings,
        '/settings',
        LucideIcons.settings2,
      ),
      _SlashCommand('pair', l10n.pairComputer, '/pair', LucideIcons.scanLine),
      _SlashCommand('about', l10n.about, '/about', LucideIcons.info),
    ];
  }

  @override
  Widget build(BuildContext context) {
    final normalized = query.trim().toLowerCase();
    final matches = _commands(context)
        .where(
          (c) =>
              normalized.isEmpty ||
              c.id.startsWith(normalized) ||
              c.label.toLowerCase().contains(normalized),
        )
        .toList();
    // Best first: the name itself, then names that start with it, contain
    // it, and only then descriptions that mention it.
    int rank(AgentCommand command) {
      final name = command.name.toLowerCase();
      if (normalized.isEmpty) return 0;
      if (name == normalized) return 0;
      if (name.startsWith(normalized)) return 1;
      if (name.contains(normalized)) return 2;
      if (command.description.toLowerCase().contains(normalized)) return 3;
      return -1;
    }

    final agentMatches = [
      for (final (i, command) in agentCommands.indexed)
        if (rank(command) >= 0) (rank(command), i, command),
    ]..sort((a, b) => a.$1 != b.$1 ? a.$1 - b.$1 : a.$2 - b.$2);
    final colors = context.colors;
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxHeight: 268),
        child: BayaSurface(
          key: const Key('slash-command-palette'),
          role: BayaSurfaceRole.overlay,
          radius: 18,
          elevated: false,
          child: Material(
            type: MaterialType.transparency,
            child: ListView(
              shrinkWrap: true,
              padding: const EdgeInsets.symmetric(vertical: 6),
              children: [
                for (final command in matches)
                  ListTile(
                    dense: true,
                    leading: Icon(command.icon, size: 18, color: colors.muted2),
                    title: Text(
                      command.label,
                      style: const TextStyle(fontSize: BayaType.subhead),
                    ),
                    subtitle: Text(
                      command.hint,
                      style: context.typo.monoSmall.copyWith(
                        color: colors.muted,
                      ),
                    ),
                    onTap: () => onSelected(command.id, command.hint),
                  ),
                if (agentMatches.isNotEmpty) ...[
                  Padding(
                    padding: const EdgeInsets.fromLTRB(16, 10, 16, 4),
                    child: Text(
                      context.l10n.agentCommandsSkills,
                      style: context.typo.sansBody.copyWith(
                        color: colors.muted,
                        fontSize: BayaType.caption,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                  for (final (_, _, command) in agentMatches)
                    ListTile(
                      dense: true,
                      leading: Icon(
                        command.source == 'skill'
                            ? LucideIcons.sparkles
                            : LucideIcons.terminal,
                        size: 18,
                        color: colors.accent,
                      ),
                      title: Text(
                        '/${command.name}',
                        style: const TextStyle(fontSize: BayaType.subhead),
                      ),
                      subtitle: Text(
                        command.description.isEmpty
                            ? _sourceLabel(command.source)
                            : '${_sourceLabel(command.source)} · ${command.description}',
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                        style: context.typo.sansBody.copyWith(
                          color: colors.muted,
                          fontSize: BayaType.caption,
                        ),
                      ),
                      onTap: () => onSelected('agent', '/${command.name}'),
                    ),
                ] else if (loading)
                  const Padding(
                    padding: EdgeInsets.fromLTRB(16, 12, 16, 12),
                    child: Center(
                      child: SizedBox.square(
                        dimension: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      ),
                    ),
                  )
                else if (error != null)
                  Padding(
                    padding: const EdgeInsets.fromLTRB(16, 10, 16, 10),
                    child: Text(
                      error!,
                      style: context.typo.sansBody.copyWith(
                        color: colors.error,
                        fontSize: BayaType.caption,
                      ),
                    ),
                  ),
                ...[
                  Divider(height: 1, color: colors.border),
                  ListTile(
                    dense: true,
                    leading: Icon(
                      LucideIcons.terminal,
                      size: 18,
                      color: colors.accent,
                    ),
                    title: Text(
                      normalized.isEmpty
                          ? context.l10n.sendSlashCommand
                          : context.l10n.sendCommandToAgent(normalized),
                      style: const TextStyle(fontSize: BayaType.footnote),
                    ),
                    onTap: () => onSelected('agent', '/$normalized'),
                  ),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }

  static String _sourceLabel(String source) => switch (source) {
    'skill' => appL10n.skill,
    'prompt' => appL10n.prompt,
    _ => appL10n.agentCommand,
  };
}

/// One row of replies over the composer, scrolling sideways when they
/// don't fit.
