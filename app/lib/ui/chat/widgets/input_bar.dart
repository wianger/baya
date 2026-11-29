import 'dart:async';
import 'dart:math' as math;

import 'package:app/data/images/image_picker_service.dart';
import 'package:app/domain/entities/agent_command.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/chat/attachment/states/attachment_state.dart';
import 'package:app/ui/chat/attachment/viewmodels/attachment_viewmodel.dart';
import 'package:app/ui/chat/voice/states/voice_input_state.dart';
import 'package:app/ui/chat/voice/viewmodels/voice_input_viewmodel.dart';
import 'package:app/ui/chat/voice/widgets/recording_strip.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:lucide_icons_flutter/lucide_icons_300.dart';

// InputBar — bottom message composer.
// - Disabled (grayed) when offline.
// - While the agent works, an empty composer shows Stop; typed text queues a
//   follow-up the computer sends when the turn ends.
// - The quiet model/thinking control stays available beside the
//   attach button while a draft or image is present.
// - When [voice] is provided, the mic becomes hold-to-talk:
//   long-press starts recording (a WhatsApp-style RecordingStrip replaces
//   the row), slide left past the threshold cancels, release transcribes
//   and drops the text into the (empty) field for manual review/send. The
//   recognizer never auto-sends.

/// One-shot UI hint the composer asks the host page to handle in Settings.
/// The lightweight hold-to-talk nudge stays local to the composer.
enum VoiceHint {
  /// Mic / speech permission was denied — guide to system Settings (#10).
  permissionDenied,
}

const _voiceTooltipDuration = Duration(milliseconds: 1200);

class InputBar extends StatefulWidget {
  final bool disabled; // offline or no peer
  final bool streaming; // show cancel instead of send
  final void Function(String text) onSend;
  final VoidCallback? onCancel;
  final VoidCallback? onOpenQuickActions;

  /// Slash-command palette selection. `id` is a built-in action; `raw` keeps
  /// the full `/text` so the host can forward unknown commands to the agent.
  final void Function(String id, String raw)? onSlashCommand;
  final VoidCallback? onSlashOpen;
  final List<AgentCommand> agentCommands;
  final bool agentCommandsLoading;
  final String? agentCommandsError;

  final VoidCallback? onStartAudio;
  final String agentLabel;
  final String modelLabel;

  /// Voice-input ViewModel. When null the mic calls [onStartAudio].
  final VoiceInputViewModel? voice;

  /// Surfaces actionable voice hints to the host page.
  final void Function(VoiceHint hint)? onVoiceHint;

  /// Image-attachment ViewModel (preview state + model vision).
  /// Null in tests / when attachments aren't wired.
  final AttachmentViewModel? attachment;

  /// Open the Camera/Gallery sheet. Null disables the attach
  /// button (offline/streaming); vision/has-image gating is internal.
  final VoidCallback? onOpenAttach;

  /// Sent messages that replace the draft, to edit and send again.
  final Stream<UserMsg>? drafts;

  /// An `@` typed at the start of a word: picks files of the session to
  /// send along. True when one was picked, and the `@` gives way to it.
  final Future<bool> Function()? onMention;

  const InputBar({
    super.key,
    required this.onSend,
    this.onCancel,
    this.onOpenQuickActions,
    this.onSlashCommand,
    this.onSlashOpen,
    this.agentCommands = const [],
    this.agentCommandsLoading = false,
    this.agentCommandsError,
    this.onStartAudio,
    this.agentLabel = 'your agent',
    this.modelLabel = 'Session',
    this.voice,
    this.onVoiceHint,
    this.attachment,
    this.onOpenAttach,
    this.drafts,
    this.onMention,
    this.disabled = false,
    this.streaming = false,
  });

  @override
  State<InputBar> createState() => _InputBarState();
}

class _InputBarState extends State<InputBar>
    with WidgetsBindingObserver, SingleTickerProviderStateMixin {
  /// 0: one line; 1: the card with its tools.
  late final _openness = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: 320),
    reverseDuration: const Duration(milliseconds: 260),
  );

  /// How far left the press must slide to arm slide-to-cancel (logical px).
  static const double _cancelThreshold = 90;

  final _controller = TextEditingController();
  // Owns the field's focus so we can intercept hardware Enter on its OWN
  // node (the primary/leaf focus). An ancestor Focus runs too late: the
  // FocusManager dispatches leaf→root, so the field's multiline newline
  // handling would consume Enter before an ancestor ever sees it.
  late final FocusNode _focusNode = FocusNode(onKeyEvent: _onComposerKey);
  bool _empty = true;
  bool _focused = false;

  /// Keeps the text field (and the keyboard) as the composer opens from
  /// its one-line pill into the card.
  final GlobalKey<State<StatefulWidget>> _fieldKey = GlobalKey();
  String? _slashQuery;
  bool _cancelArmed = false;
  // True while the hold-to-talk gesture is active. Lets `_beginVoice` tell
  // whether the user is still holding once `startRecording` resolves — if not
  // (the permission prompt ended the hold), the recording is discarded.
  bool _holding = false;
  StreamSubscription<String>? _transcriptSub;
  StreamSubscription<UserMsg>? _draftSub;
  final _voiceTooltipKey = GlobalKey<TooltipState>();
  Timer? _voiceTooltipTimer;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _controller.addListener(_onTextChange);
    _focusNode.addListener(_onFocusChange);
    _subscribeTranscripts();
    _draftSub = widget.drafts?.listen(_onDraft);
  }

  void _onDraft(UserMsg message) {
    if (!mounted) return;
    if (message.id == askDraftId) {
      final next = '${message.text}${_controller.text}';
      _controller.value = TextEditingValue(
        text: next,
        selection: TextSelection.collapsed(offset: next.length),
      );
      _focusNode.requestFocus();
      return;
    }
    final text = message.text;
    widget.attachment?.restore(message.images);
    _controller.value = TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: text.length),
    );
    _focusNode.requestFocus();
  }

  void _onFocusChange() {
    if (!mounted || _focused == _focusNode.hasFocus) return;
    setState(() => _focused = _focusNode.hasFocus);
  }

  @override
  void didUpdateWidget(InputBar old) {
    super.didUpdateWidget(old);
    if (!identical(old.voice, widget.voice)) {
      unawaited(_transcriptSub?.cancel());
      _subscribeTranscripts();
    }
    if (!identical(old.drafts, widget.drafts)) {
      unawaited(_draftSub?.cancel());
      _draftSub = widget.drafts?.listen(_onDraft);
    }
  }

  void _subscribeTranscripts() {
    _transcriptSub = widget.voice?.transcripts.listen(_onTranscript);
  }

  void _onTranscript(String text) {
    if (!mounted || text.isEmpty) return; // empty → no-op (#12)
    // Voice stays available while typing: append the transcript after any
    // existing draft instead of replacing the user's work.
    final existing = _controller.text.trimRight();
    final next = existing.isEmpty ? text : '$existing $text';
    _controller.text = next;
    _controller.selection = TextSelection.collapsed(offset: next.length);
  }

  String _lastText = '';

  /// Whether the edit just made typed one `@` that starts a word.
  bool _typedMention(TextEditingValue value) {
    final before = _lastText;
    _lastText = value.text;
    final at = value.selection.baseOffset;
    if (!value.selection.isCollapsed || !value.composing.isCollapsed) {
      return false;
    }
    return value.text.length == before.length + 1 &&
        at >= 1 &&
        value.text[at - 1] == '@' &&
        (at == 1 || RegExp(r'\s').hasMatch(value.text[at - 2]));
  }

  Future<void> _mention(int at) async {
    final picked = await widget.onMention?.call() ?? false;
    if (!mounted) return;
    final text = _controller.text;
    if (picked && at < text.length && text[at] == '@') {
      _controller.value = TextEditingValue(
        text: text.replaceRange(at, at + 1, ''),
        selection: TextSelection.collapsed(offset: at),
      );
    }
    _focusNode.requestFocus();
  }

  void _onTextChange() {
    final text = _controller.text;
    if (widget.onMention != null && _typedMention(_controller.value)) {
      unawaited(_mention(_controller.selection.baseOffset - 1));
    }
    final next = text.trim().isEmpty;
    final trimmed = text.trimLeft();
    final slash = trimmed.startsWith('/') && !trimmed.contains(' ')
        ? trimmed.substring(1).toLowerCase()
        : null;
    final enteredSlash = slash != null && _slashQuery == null;
    if (next == _empty && slash == _slashQuery) return;
    setState(() {
      _empty = next;
      _slashQuery = slash;
    });
    if (enteredSlash) widget.onSlashOpen?.call();
  }

  @override
  void dispose() {
    _openness.dispose();
    WidgetsBinding.instance.removeObserver(this);
    unawaited(_transcriptSub?.cancel());
    unawaited(_draftSub?.cancel());
    _voiceTooltipTimer?.cancel();
    _controller.removeListener(_onTextChange);
    _focusNode.removeListener(_onFocusChange);
    _controller.dispose();
    _focusNode.dispose();
    super.dispose();
  }

  void _submit() {
    if (widget.disabled) return;
    final text = _controller.text.trim();
    // An attached image makes an empty-caption send valid.
    final hasImage = widget.attachment?.hasImage ?? false;
    if (text.isEmpty && !hasImage) return;
    _controller.clear();
    unawaited(HapticFeedback.lightImpact());
    widget.onSend(text);
  }

  /// Enter is a new line, from any keyboard (many phone keyboards send it
  /// as a key press): only the send button sends, or Ctrl/⌘+Enter on a
  /// hardware keyboard.
  KeyEventResult _onComposerKey(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent) return KeyEventResult.ignored;
    final isEnter =
        event.logicalKey == LogicalKeyboardKey.enter ||
        event.logicalKey == LogicalKeyboardKey.numpadEnter;
    if (!isEnter) return KeyEventResult.ignored;
    // Don't intercept while disabled, or mid-IME-composition (a CJK
    // candidate is confirmed with Enter, not sent) — let the field/IME deal.
    if (widget.disabled || !_controller.value.composing.isCollapsed) {
      return KeyEventResult.ignored;
    }
    final keys = HardwareKeyboard.instance;
    if (keys.isControlPressed || keys.isMetaPressed) {
      _submit();
      return KeyEventResult.handled;
    }
    _insertNewlineAtCursor();
    return KeyEventResult.handled;
  }

  /// Replaces the current selection (or inserts at the caret) with a newline
  /// and leaves the caret right after it.
  void _insertNewlineAtCursor() {
    final value = _controller.value;
    final sel = value.selection;
    if (!sel.isValid) {
      final text = '${value.text}\n';
      _controller.value = TextEditingValue(
        text: text,
        selection: TextSelection.collapsed(offset: text.length),
      );
      return;
    }
    final text = '${sel.textBefore(value.text)}\n${sel.textAfter(value.text)}';
    _controller.value = TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: sel.start + 1),
    );
  }

  // --- voice gesture ---------------------------------------------------------

  void _onVoiceStart() {
    _holding = true;
    if (_cancelArmed) setState(() => _cancelArmed = false);
    unawaited(_beginVoice());
  }

  Future<void> _beginVoice() async {
    final voice = widget.voice;
    if (voice == null) return;
    await voice.startRecording();
    if (!mounted) return;
    // Bug fix: on first use the OS permission prompt steals the hold — the
    // finger lifts to tap "Allow", so the press ends BEFORE recording actually
    // begins (state isn't VoiceRecording yet, so the release no-ops). When
    // `startRecording` then resolves and starts, the composer was left stuck
    // "recording" with no finger down. If the gesture is already over by the
    // time we get here, discard that phantom recording.
    if (!_holding && voice.state is VoiceRecording) {
      await voice.cancel();
      if (!mounted) return;
    }
    final s = voice.state;
    if (s is VoiceUnavailable &&
        s.reason == VoiceUnavailableReason.permissionDenied) {
      widget.onVoiceHint?.call(VoiceHint.permissionDenied);
    }
  }

  void _onVoiceMove(LongPressMoveUpdateDetails details) {
    if (widget.voice?.state is! VoiceRecording) return;
    final armed = details.offsetFromOrigin.dx < -_cancelThreshold;
    if (armed != _cancelArmed) setState(() => _cancelArmed = armed);
  }

  void _onVoiceEnd() {
    _holding = false;
    final voice = widget.voice;
    final armed = _cancelArmed;
    if (_cancelArmed) setState(() => _cancelArmed = false);
    if (voice == null || voice.state is! VoiceRecording) return;
    if (armed) {
      unawaited(voice.cancel());
    } else {
      // Transcript arrives via voice.transcripts → _onTranscript, the same
      // path the 60s cap uses — release never populates the field directly.
      unawaited(voice.stopAndTranscribe());
    }
  }

  void _onVoiceTap() {
    _voiceTooltipTimer?.cancel();
    _voiceTooltipKey.currentState?.ensureTooltipVisible();
    _voiceTooltipTimer = Timer(_voiceTooltipDuration, () {
      if (mounted) Tooltip.dismissAllToolTips();
    });
  }

  /// The keyboard's height last frame, and its full height this time up.
  double _keyboard = 0;
  double _keyboardPeak = 0;

  /// The keyboard is going away (its own hide key, the back gesture) while
  /// the field kept focus: let go as soon as it starts down, so the
  /// composer folds back to a line together with it, not after it.
  /// Read from the window: the Scaffold hides the inset from its body.
  @override
  void didChangeMetrics() {
    if (!mounted) return;
    final keyboard = View.of(context).viewInsets.bottom;
    final closing = keyboard < _keyboard && keyboard < _keyboardPeak * .85;
    _keyboard = keyboard;
    _keyboardPeak = keyboard == 0 ? 0 : math.max(_keyboardPeak, keyboard);
    if (closing && _focusNode.hasFocus) _focusNode.unfocus();
  }

  @override
  Widget build(BuildContext context) {
    final listenables = <Listenable>[
      if (widget.voice != null) widget.voice!,
      if (widget.attachment != null) widget.attachment!,
    ];
    if (listenables.isEmpty) return _composer(context);
    // Rebuild on every voice/attachment emit (tick / level / availability /
    // pick) so the strip + preview animate even when no ancestor watches them.
    return ListenableBuilder(
      listenable: Listenable.merge(listenables),
      builder: (context, _) => _composer(context),
    );
  }

  Widget _composer(BuildContext context) {
    final colors = context.colors;
    final voiceState = widget.voice?.state;
    final attachState = widget.attachment?.state;
    final canInteract = !widget.disabled;
    final hasQuickActions = widget.onOpenQuickActions != null;
    final recording = voiceState is VoiceRecording;
    final transcribing = voiceState is VoiceTranscribing;
    final showStrip = recording || transcribing;
    final voiceUnsupported =
        voiceState is VoiceUnavailable &&
        voiceState.reason == VoiceUnavailableReason.unsupported;

    // Attachment.
    final hasImage = attachState is AttachmentAttached;
    final hasContent = !_empty || hasImage;
    final attachEnabled =
        // Files and photos join a queued follow-up as well.
        widget.onOpenAttach != null &&
        canInteract &&
        !showStrip &&
        (widget.attachment?.canAddImage ?? true);

    // Keep the model/thinking entry point reachable for the whole session.
    // A stale or slow working signal must not make the available catalogue
    // look empty by removing its only entry point.
    final showQuickActions = canInteract && !showStrip && hasQuickActions;

    // During a working turn with typed content, the main action queues a follow-up;
    // keep a compact Stop affordance beside it so cancellation remains reachable.
    final showInlineStop =
        widget.streaming &&
        hasContent &&
        canInteract &&
        !showStrip &&
        widget.onCancel != null;

    // Claude's composer: one pill line while idle, a card with its tools
    // under the text once it is in use.
    final open =
        _focused || !_empty || hasImage || (_slashQuery != null && canInteract);

    final textField = TextField(
      key: _fieldKey,
      focusNode: _focusNode,
      controller: _controller,
      enabled: canInteract,
      minLines: 1,
      maxLines: 6,
      keyboardType: TextInputType.multiline,
      textInputAction: TextInputAction.newline,
      style: context.typo.sansBody.copyWith(fontSize: BayaType.callout),
      cursorColor: colors.accent,
      decoration: const InputDecoration(
        filled: false,
        border: InputBorder.none,
        enabledBorder: InputBorder.none,
        disabledBorder: InputBorder.none,
        focusedBorder: InputBorder.none,
        contentPadding: EdgeInsets.symmetric(horizontal: 4, vertical: 10),
      ),
    );
    // The voice and send buttons end both forms of the composer.
    // [owner]: the copy that holds the voice tooltip's key; while the
    // composer opens or closes both rows show the buttons for a moment.
    List<Widget> trailingFor({required bool owner}) => <Widget>[
      // Voice writes a queued follow-up too.
      if (!voiceUnsupported &&
          (widget.voice != null || widget.onStartAudio != null)) ...[
        _ComposerActionButton(
          key: const ValueKey('voice-action'),
          tooltipKey: owner ? _voiceTooltipKey : null,
          audioOnly: true,
          streaming: false,
          hasContent: false,
          disabled: widget.disabled,
          onSendText: _submit,
          onCancel: null,
          onStartAudio: widget.onStartAudio,
          voiceEnabled: widget.voice != null,
          voiceUnsupported: voiceUnsupported,
          onVoiceLongPressStart: _onVoiceStart,
          onVoiceLongPressMoveUpdate: _onVoiceMove,
          onVoiceLongPressEnd: _onVoiceEnd,
          onVoiceTap: _onVoiceTap,
        ),
        const SizedBox(width: 12),
      ],
      _ComposerActionButton(
        key: const ValueKey('message-action'),
        streaming: widget.streaming,
        hasContent: hasContent,
        disabled: widget.disabled,
        onSendText: _submit,
        onCancel: widget.onCancel,
        onStartAudio: widget.onStartAudio,
        voiceEnabled: widget.voice != null,
        voiceUnsupported: voiceUnsupported,
        onVoiceLongPressStart: _onVoiceStart,
        onVoiceLongPressMoveUpdate: _onVoiceMove,
        onVoiceLongPressEnd: _onVoiceEnd,
        onVoiceTap: _onVoiceTap,
      ),
      if (showInlineStop) ...[
        const SizedBox(width: 12),
        _InlineStopButton(onTap: widget.onCancel!),
      ],
    ];

    final attach = _AttachButton(
      enabled: attachEnabled,
      onTap: widget.onOpenAttach,
    );
    Widget toolRowFor({required bool owner}) => Row(
      children: [
        attach,
        const SizedBox(width: 10),
        Expanded(
          child: Align(
            alignment: Alignment.centerLeft,
            child: _QuickActionsButton(
              show: showQuickActions,
              onPressed: widget.onOpenQuickActions,
              label: widget.modelLabel,
            ),
          ),
        ),
        const SizedBox(width: 12),
        ...trailingFor(owner: owner),
      ],
    );
    // The field never changes place in the tree: idle, the buttons sit at
    // its sides; in use they fold away and the row under it grows in, so
    // the field just widens.
    // One motion for the whole change, on one curve: the buttons beside
    // the field fold away as it widens, and the row under it grows in;
    // back the same way when it closes.
    final reduceMotion = MediaQuery.disableAnimationsOf(context);
    if (reduceMotion) {
      final target = open ? 1.0 : 0.0;
      if (_openness.value != target) _openness.value = target;
    } else if (open) {
      if (_openness.status != AnimationStatus.completed &&
          _openness.status != AnimationStatus.forward) {
        _openness.forward();
      }
    } else if (_openness.status != AnimationStatus.dismissed &&
        _openness.status != AnimationStatus.reverse) {
      _openness.reverse();
    }
    double fold(double t) => Curves.easeInOutCubic.transform(t);
    Widget side(double t, Alignment from, Widget child) => t >= 1
        ? const SizedBox.shrink()
        : ClipRect(
            child: Align(
              alignment: from,
              widthFactor: 1 - t,
              child: Opacity(opacity: 1 - t, child: child),
            ),
          );
    final fieldRow = AnimatedBuilder(
      animation: _openness,
      builder: (_, field) {
        final t = fold(_openness.value);
        return Row(
          children: [
            side(
              t,
              Alignment.centerRight,
              Padding(padding: const EdgeInsets.only(right: 8), child: attach),
            ),
            Expanded(child: field!),
            side(
              t,
              Alignment.centerLeft,
              Row(
                mainAxisSize: MainAxisSize.min,
                children: trailingFor(owner: t < .5),
              ),
            ),
          ],
        );
      },
      child: textField,
    );
    final tools = AnimatedBuilder(
      animation: _openness,
      builder: (_, _) {
        final t = fold(_openness.value);
        final row = toolRowFor(owner: t >= .5);
        if (t <= 0) return const SizedBox(width: double.infinity);
        return ClipRect(
          child: Align(
            alignment: Alignment.topCenter,
            heightFactor: t,
            child: Opacity(
              opacity: t,
              child: Padding(
                padding: const EdgeInsets.only(top: 6),
                child: row,
              ),
            ),
          ),
        );
      },
    );

    final surface = Padding(
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 12),
      // Claude's composer: floating, white, very round.
      child: BayaSurface(
        role: BayaSurfaceRole.floating,
        radius: 28,
        emphasized: _focused,
        child: Stack(
          children: [
            AnimatedBuilder(
              animation: _openness,
              builder: (_, child) => Padding(
                padding: EdgeInsets.lerp(
                  const EdgeInsets.fromLTRB(8, 7, 8, 7),
                  const EdgeInsets.fromLTRB(14, 12, 10, 9),
                  fold(_openness.value),
                )!,
                child: child,
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  if (_slashQuery != null && canInteract && !showStrip)
                    _SlashPalette(
                      query: _slashQuery!,
                      agentCommands: widget.agentCommands,
                      loading: widget.agentCommandsLoading,
                      error: widget.agentCommandsError,
                      onSelected: (id, raw) {
                        _controller.clear();
                        widget.onSlashCommand?.call(id, raw);
                      },
                    ),
                  if (hasImage)
                    _AttachmentPreviews(
                      images: attachState.images,
                      onRemove: widget.attachment!.removeImage,
                    ),
                  fieldRow,
                  tools,
                ],
              ),
            ),
            if (showStrip)
              Positioned.fill(
                child: IgnorePointer(
                  child: BayaSurface(
                    role: BayaSurfaceRole.content,
                    radius: 26,
                    elevated: false,
                    child: Center(
                      child: recording
                          ? RecordingStrip(
                              level: voiceState.level,
                              elapsed: voiceState.elapsed,
                              maxDuration:
                                  widget.voice?.maxDuration ??
                                  const Duration(seconds: 60),
                              cancelArmed: _cancelArmed,
                            )
                          : const _TranscribingStrip(),
                    ),
                  ),
                ),
              ),
          ],
        ),
      ),
    );

    return surface;
  }
}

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
            borderRadius: BorderRadius.circular(10),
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
