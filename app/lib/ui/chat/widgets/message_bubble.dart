import 'dart:async';

import 'package:app/acp/acp.dart';
import 'package:app/data/voice/read_aloud_controller.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/chat/widgets/agent_markdown.dart';
import 'package:app/ui/chat/widgets/image_bubble.dart';
import 'package:app/ui/chat/widgets/message_menu.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

// ---------------------------------------------------------------------------
// UserBubble — right-aligned dark card
// ---------------------------------------------------------------------------

class UserBubble extends StatelessWidget {
  final UserMsg message;

  /// Puts this message back in the composer; null hides the actions.
  final VoidCallback? onEdit;

  /// Queued behind a turn: stop that turn so this goes now.
  final VoidCallback? onSendNow;

  /// It failed to send: send it again (null while that can't be done).
  final VoidCallback? onRetry;
  const UserBubble(
    this.message, {
    super.key,
    this.onEdit,
    this.onSendNow,
    this.onRetry,
  });

  @override
  Widget build(BuildContext context) {
    // Pending = sent, not started yet (in transit or queued behind a turn).
    final isPending = message.status == UserMsgStatus.pending;
    final failed = message.status == UserMsgStatus.failed;
    final unconfirmed = message.status == UserMsgStatus.unconfirmed;
    // When an image is attached the bubble becomes an ImageBubble
    // (thumbnail + caption); otherwise the existing text card.
    final images = message.images;
    final colors = context.colors;
    final typo = context.typo;
    return BayaReveal(
      offset: 7,
      child: Align(
        alignment: Alignment.centerRight,
        child: ConstrainedBox(
          // At most four fifths of the width, as DeepSeek sets its bubbles.
          constraints: BoxConstraints(
            maxWidth: MediaQuery.sizeOf(context).width * .8,
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.end,
            children: [
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (failed || (unconfirmed && onRetry != null))
                    Padding(
                      padding: const EdgeInsets.only(right: 4),
                      child: IconButton(
                        key: ValueKey('retry-${message.id}'),
                        tooltip: context.l10n.retrySend,
                        onPressed: onRetry,
                        visualDensity: VisualDensity.compact,
                        icon: Icon(
                          LucideIcons.rotateCw,
                          size: 18,
                          color: onRetry == null ? colors.muted : colors.error,
                        ),
                      ),
                    ),
                  Flexible(
                    child: AnimatedOpacity(
                      opacity: isPending ? 0.64 : 1,
                      duration: BayaMotion.fast,
                      curve: BayaMotion.enter,
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.end,
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          if (images.isNotEmpty)
                            Padding(
                              padding: EdgeInsets.only(
                                bottom: message.text.trim().isNotEmpty ? 6 : 0,
                              ),
                              child: UserImageThumbStrip(
                                images: images,
                                caption: message.text,
                              ),
                            ),
                          if (message.text.trim().isNotEmpty || images.isEmpty)
                            BayaSurface(
                              role: BayaSurfaceRole.user,
                              // DeepSeek's bubble: round, its last corner tucked.
                              borderRadius: const BorderRadius.only(
                                topLeft: Radius.circular(22),
                                topRight: Radius.circular(22),
                                bottomLeft: Radius.circular(22),
                                bottomRight: Radius.circular(6),
                              ),
                              child: Padding(
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 14,
                                  vertical: 10,
                                ),
                                // Selectable so the user can copy their own message.
                                child: SelectableText(
                                  message.text,
                                  style: typo.sansBody.copyWith(
                                    color: colors.onUserBubble,
                                    height: 1.45,
                                  ),
                                ),
                              ),
                            ),
                        ],
                      ),
                    ),
                  ),
                ],
              ),
              if (failed || unconfirmed)
                Padding(
                  padding: const EdgeInsets.only(top: 5, right: 5),
                  child: Text(
                    unconfirmed
                        ? context.l10n.sendUnconfirmed
                        : context.l10n.sendFailed,
                    style: typo.sansBody.copyWith(
                      color: colors.error,
                      fontSize: BayaType.caption,
                    ),
                  ),
                ),
              if (message.status == UserMsgStatus.confirmed && onEdit != null)
                _UserActions(text: message.text, onEdit: onEdit!),
              if (isPending)
                Padding(
                  padding: const EdgeInsets.only(top: 5, right: 5),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      SizedBox(
                        width: 11,
                        height: 11,
                        child: CircularProgressIndicator(
                          color: colors.muted,
                          strokeWidth: 1.2,
                        ),
                      ),
                      const SizedBox(width: 6),
                      Text(
                        context.l10n.queued,
                        style: typo.sansBody.copyWith(
                          color: colors.muted,
                          fontSize: BayaType.caption,
                        ),
                      ),
                      if (onSendNow case final now?) ...[
                        const SizedBox(width: 8),
                        TextButton(
                          key: ValueKey('send-now-${message.id}'),
                          onPressed: now,
                          style: TextButton.styleFrom(
                            minimumSize: const Size(0, 28),
                            padding: const EdgeInsets.symmetric(horizontal: 8),
                            visualDensity: VisualDensity.compact,
                            textStyle: typo.sansBody.copyWith(
                              fontSize: BayaType.caption,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                          child: Text(context.l10n.sendNow),
                        ),
                      ],
                    ],
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Copy and edit under a sent message, as quiet as the assistant's row.
class _UserActions extends StatefulWidget {
  const _UserActions({required this.text, required this.onEdit});

  final String text;
  final VoidCallback onEdit;

  @override
  State<_UserActions> createState() => _UserActionsState();
}

class _UserActionsState extends State<_UserActions> {
  bool _copied = false;
  Timer? _reset;

  @override
  void dispose() {
    _reset?.cancel();
    super.dispose();
  }

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: widget.text));
    if (!mounted) return;
    setState(() => _copied = true);
    _reset?.cancel();
    _reset = Timer(const Duration(seconds: 2), () {
      if (mounted) setState(() => _copied = false);
    });
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    Widget button({
      required Key key,
      required String tooltip,
      required IconData icon,
      required VoidCallback onPressed,
      Color? tint,
    }) => IconButton(
      key: key,
      tooltip: tooltip,
      onPressed: onPressed,
      constraints: const BoxConstraints.tightFor(width: 40, height: 40),
      padding: EdgeInsets.zero,
      icon: Icon(icon, size: 16, color: tint ?? colors.muted2),
    );
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (widget.text.isNotEmpty)
          button(
            key: const Key('user-copy'),
            tooltip: _copied ? context.l10n.copied : context.l10n.copy,
            icon: _copied ? LucideIcons.check : LucideIcons.copy,
            tint: _copied ? colors.accent : null,
            onPressed: _copy,
          ),
        button(
          key: const Key('user-edit'),
          tooltip: context.l10n.editAndResend,
          icon: LucideIcons.pencil,
          onPressed: widget.onEdit,
        ),
      ],
    );
  }
}

// ---------------------------------------------------------------------------
// CompactionBubble — centered system card
// ---------------------------------------------------------------------------

/// A system card: the agent compacted its context, with its summary.
class CompactionBubble extends StatelessWidget {
  final CompactionMsg message;
  const CompactionBubble(this.message, {super.key});

  @override
  Widget build(BuildContext context) {
    final summary = message.summary;
    final colors = context.colors;
    return BayaReveal(
      offset: 5,
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 420),
          child: BayaSurface(
            role: BayaSurfaceRole.content,
            radius: 15,
            elevated: false,
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    message.done
                        ? Icon(
                            LucideIcons.check,
                            size: 14,
                            color: colors.success,
                          )
                        : SizedBox.square(
                            dimension: 12,
                            child: CircularProgressIndicator(
                              strokeWidth: 1.4,
                              color: colors.muted,
                            ),
                          ),
                    const SizedBox(width: 7),
                    Expanded(
                      child: Text(
                        message.done
                            ? context.l10n.contextCompacted
                            : context.l10n.compacting,
                        style: context.typo.sansBody.copyWith(
                          fontSize: BayaType.footnote,
                          color: colors.text,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                  ],
                ),
                if (summary.isNotEmpty) ...[
                  const SizedBox(height: 7),
                  Text(
                    summary,
                    maxLines: 8,
                    overflow: TextOverflow.ellipsis,
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.footnote,
                      height: 1.45,
                      color: colors.muted2,
                    ),
                  ),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}

// ---------------------------------------------------------------------------
// NoticeBubble / PlanCard — what the agent or Baya wants the user to know
// ---------------------------------------------------------------------------

class NoticeBubble extends StatelessWidget {
  final NoticeMsg message;
  const NoticeBubble(this.message, {super.key});

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final (icon, tint) = switch (message.severity) {
      'error' => (LucideIcons.circleAlert, colors.error),
      'warning' => (LucideIcons.triangleAlert, colors.warning),
      _ => (LucideIcons.info, colors.muted2),
    };
    return BayaReveal(
      offset: 5,
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 420),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 8),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Padding(
                  padding: const EdgeInsets.only(top: 2),
                  child: Icon(icon, size: 14, color: tint),
                ),
                const SizedBox(width: 7),
                Flexible(
                  child: SelectableText(
                    message.text,
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.footnote,
                      height: 1.4,
                      color: tint,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class PlanCard extends StatelessWidget {
  final PlanMsg message;
  const PlanCard(this.message, {super.key});

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return BayaReveal(
      offset: 5,
      child: BayaSurface(
        role: BayaSurfaceRole.content,
        radius: 18,
        elevated: false,
        padding: const EdgeInsets.fromLTRB(14, 11, 14, 11),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              context.l10n.plan,
              style: context.typo.sansBody.copyWith(
                fontSize: BayaType.footnote,
                fontWeight: FontWeight.w600,
                color: colors.text,
              ),
            ),
            const SizedBox(height: 6),
            for (final entry in message.entries)
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 3),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Padding(
                      padding: const EdgeInsets.only(top: 2),
                      child: Icon(
                        switch (entry.status) {
                          PlanStatus.completed => LucideIcons.circleCheck,
                          PlanStatus.inProgress => LucideIcons.circleDot,
                          PlanStatus.pending => LucideIcons.circle,
                        },
                        size: 14,
                        color: switch (entry.status) {
                          PlanStatus.completed => colors.success,
                          PlanStatus.inProgress => colors.working,
                          PlanStatus.pending => colors.muted,
                        },
                      ),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        entry.content,
                        style: context.typo.sansBody.copyWith(
                          fontSize: BayaType.footnote,
                          height: 1.4,
                          color: entry.status == PlanStatus.completed
                              ? colors.muted
                              : colors.text,
                          decoration: entry.status == PlanStatus.completed
                              ? TextDecoration.lineThrough
                              : null,
                        ),
                      ),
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

// ---------------------------------------------------------------------------
// AssistantBubble — left-aligned monospace text
// ---------------------------------------------------------------------------

class AssistantBubble extends StatefulWidget {
  final AssistantMsg message;
  final bool showCopy;
  final bool streaming;

  /// Selected words to ask about in the composer.
  final ValueChanged<String>? onAsk;

  const AssistantBubble(
    this.message, {
    super.key,
    this.showCopy = true,
    this.streaming = false,
    this.onAsk,
  });

  @override
  State<AssistantBubble> createState() => _AssistantBubbleState();
}

class _AssistantBubbleState extends State<AssistantBubble> {
  /// What the finger has selected now.
  String _selected = '';

  @override
  Widget build(BuildContext context) {
    final message = widget.message;
    final l10n = context.l10n;
    // Agent output is rendered as Markdown (GFM + code blocks), spanning the
    // FULL content width (the message list already pads 16px on each side).
    // While streaming, skip SelectionArea so rapid chunks don't rebuild the
    // selection tree every frame; once settled, holding selects with a toolbar
    // to ask about, copy or read aloud.
    final content = AgentMarkdown(message.text, streaming: widget.streaming);
    return BayaReveal(
      offset: 9,
      child: SizedBox(
        width: double.infinity,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (widget.streaming)
              content
            else
              SelectionArea(
                key: const Key('assistant-select'),
                onSelectionChanged: (content) => _selected =
                    (content?.plainText ?? '').replaceAll('\u2005', ''),
                contextMenuBuilder: (context, state) {
                  void done() => state.hideToolbar();
                  return AdaptiveTextSelectionToolbar.buttonItems(
                    anchors: state.contextMenuAnchors,
                    buttonItems: [
                      if (widget.onAsk != null)
                        ContextMenuButtonItem(
                          label: l10n.askAboutSelection,
                          onPressed: () {
                            final words = _selected;
                            done();
                            state.clearSelection();
                            widget.onAsk!(words);
                          },
                        ),
                      ContextMenuButtonItem(
                        label: l10n.copy,
                        onPressed: () {
                          unawaited(
                            Clipboard.setData(ClipboardData(text: _selected)),
                          );
                          done();
                          state.clearSelection();
                        },
                      ),
                      ContextMenuButtonItem(
                        label: l10n.readAloud,
                        onPressed: () {
                          final text = speechText(_selected);
                          done();
                          if (text.isEmpty) return;
                          unawaited(
                            ReadAloudController.instance.toggle(
                              owner: message,
                              text: text,
                              language: speechLanguage(text),
                            ),
                          );
                        },
                      ),
                    ],
                  );
                },
                child: content,
              ),
            if (widget.showCopy) ...[
              const SizedBox(height: 8),
              _CopyRow(text: message.text),
            ],
          ],
        ),
      ),
    );
  }
}

/// Compact action row shown under the final assistant segment of a turn.
///
/// Claude's mobile transcript keeps these controls quiet and icon-led. The
/// label remains available to screen readers and tooltips, while the visual
/// footprint stays small enough not to interrupt the reading rhythm.
class _CopyRow extends StatefulWidget {
  const _CopyRow({required this.text});

  final String text;

  @override
  State<_CopyRow> createState() => _CopyRowState();
}

class _CopyRowState extends State<_CopyRow> {
  bool _copied = false;
  Timer? _reset;

  @override
  void dispose() {
    _reset?.cancel();
    super.dispose();
  }

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: widget.text));
    if (!mounted) return;
    setState(() => _copied = true);
    _reset?.cancel();
    _reset = Timer(const Duration(seconds: 2), () {
      if (mounted) setState(() => _copied = false);
    });
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final tint = _copied ? colors.accent : colors.muted2;
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Material(
          color: Colors.transparent,
          shape: const CircleBorder(),
          clipBehavior: Clip.antiAlias,
          child: IconButton(
            key: const Key('assistant-copy'),
            tooltip: _copied ? context.l10n.copied : context.l10n.copy,
            onPressed: _copy,
            constraints: const BoxConstraints.tightFor(width: 48, height: 48),
            padding: EdgeInsets.zero,
            icon: AnimatedSwitcher(
              duration: BayaMotion.fast,
              switchInCurve: BayaMotion.enter,
              switchOutCurve: BayaMotion.exit,
              transitionBuilder: (child, animation) => FadeTransition(
                opacity: animation,
                child: ScaleTransition(scale: animation, child: child),
              ),
              child: Icon(
                _copied ? LucideIcons.check : LucideIcons.copy,
                key: ValueKey(_copied),
                size: 16,
                color: tint,
              ),
            ),
          ),
        ),
        _ReadAloudButton(text: widget.text),
      ],
    );
  }
}

class _ReadAloudButton extends StatefulWidget {
  const _ReadAloudButton({required this.text});

  final String text;

  @override
  State<_ReadAloudButton> createState() => _ReadAloudButtonState();
}

class _ReadAloudButtonState extends State<_ReadAloudButton> {
  Future<void> _toggle() async {
    final text = speechText(widget.text);
    if (text.isEmpty) return;
    await ReadAloudController.instance.toggle(
      owner: this,
      text: text,
      language: speechLanguage(text),
    );
  }

  @override
  void dispose() {
    unawaited(ReadAloudController.instance.stopFor(this));
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final readAloud = ReadAloudController.instance;
    return ListenableBuilder(
      listenable: readAloud,
      builder: (context, _) {
        final speaking = readAloud.isSpeakingFor(this);
        return Material(
          color: Colors.transparent,
          shape: const CircleBorder(),
          clipBehavior: Clip.antiAlias,
          child: IconButton(
            key: const Key('assistant-speak'),
            tooltip: speaking
                ? context.l10n.stopReading
                : context.l10n.readAloud,
            onPressed: _toggle,
            constraints: const BoxConstraints.tightFor(width: 48, height: 48),
            padding: EdgeInsets.zero,
            icon: AnimatedSwitcher(
              duration: BayaMotion.fast,
              switchInCurve: BayaMotion.enter,
              switchOutCurve: BayaMotion.exit,
              child: Icon(
                speaking ? LucideIcons.volumeX : LucideIcons.volume2,
                key: ValueKey(speaking),
                size: 16,
                color: speaking ? colors.accent : colors.muted2,
              ),
            ),
          ),
        );
      },
    );
  }
}
