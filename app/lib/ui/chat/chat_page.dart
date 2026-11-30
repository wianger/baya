import 'dart:async';

import 'package:app/data/hosts/hosts.dart';
import 'package:app/data/hosts/offline_outbox.dart';
import 'package:app/data/hosts/session_controller.dart';
import 'package:app/data/preferences/preferences.dart';
import 'package:app/domain/entities/agent_command.dart';
import 'package:app/domain/session_state.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/routing/adaptive.dart';
import 'package:app/ui/changes/changes_page.dart';
import 'package:app/ui/chat/attachment/states/attachment_state.dart';
import 'package:app/ui/chat/attachment/viewmodels/attachment_viewmodel.dart';
import 'package:app/ui/chat/chat_message_list.dart';
import 'package:app/ui/chat/voice/viewmodels/voice_input_viewmodel.dart';
import 'package:app/ui/chat/widgets/agent_question_card.dart';
import 'package:app/ui/chat/widgets/agent_tools_sheet.dart';
import 'package:app/ui/chat/widgets/attach_sheet.dart';
import 'package:app/ui/chat/widgets/context_usage_button.dart';
import 'package:app/ui/chat/widgets/file_picker_sheet.dart';
import 'package:app/ui/chat/widgets/input_bar.dart';
import 'package:app/ui/chat/widgets/pane_question_card.dart';
import 'package:app/ui/chat/widgets/session_settings_sheet.dart';
import 'package:app/ui/core/branding/app_brand.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/core/widgets/baya_notice.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:app/ui/home/viewmodels/home_viewmodel.dart';
import 'package:app/ui/preview/web_preview_sheet.dart';
import 'package:app/ui/terminals/session_terminal.dart';
import 'package:app/ui/transfer/transfer_flow.dart';
import 'package:app/ui/workspaces/session_dialogs.dart';
import 'package:app/ui/workspaces/session_sheet.dart';
import 'package:app/ui/workspaces/session_shell.dart';
import 'package:app/ui/workspaces/workspace_navigation.dart';
import 'package:app_settings/app_settings.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:go_router/go_router.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:provider/provider.dart';

export 'package:app/ui/chat/chat_message_list.dart';

class ChatPage extends StatelessWidget {
  /// What the list already knew (title, computer, connected), so the header
  /// renders right away while the session loads.
  final String? initialTitle;
  final String? initialDevice;
  final bool initialOnline;

  /// `false` when the chat is the tablet's detail pane (nothing to pop to).
  final bool showBack;

  const ChatPage({
    super.key,
    this.initialTitle,
    this.initialDevice,
    this.initialOnline = false,
    this.showBack = true,
  });

  @override
  Widget build(BuildContext context) {
    final session = context.watch<SessionController>();
    // The agent's prompt capabilities decide whether images can be attached.
    final vision = session.loaded ? session.acceptsImages : null;
    final attachment = context.read<AttachmentViewModel>();
    if (attachment.state.visionSupported != vision) {
      WidgetsBinding.instance.addPostFrameCallback(
        (_) => attachment.setVision(vision),
      );
    }
    return _TurnHaptics(
      session: session,
      child: Scaffold(
        backgroundColor: context.colors.bg,
        body: BayaBackdrop(
          child: SafeArea(
            bottom: false,
            child: ChatFrame(
              topBar: _buildTopBar(context, session),
              revoked: session.host.status.name == 'unpaired'
                  ? _RevokedBanner(onRePair: () => context.go('/pair'))
                  : null,
              body: _buildBody(context, session),
              composer: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  // Its agent asks through its hook: answered as it asks.
                  if (session.online && session.summary?.question != null)
                    AgentQuestionCard(
                      key: ValueKey(
                        'agent-question-${session.summary!.question!.id}',
                      ),
                      host: session.host,
                      question: session.summary!.question!,
                      agentName: session.summary?.agentName ?? '',
                      onOpenTerminal: () => openSessionTerminal(
                        context,
                        host: session.host,
                        sessionId: session.sessionId,
                        title: session.title,
                      ),
                    )
                  // Its agent waits in its herdr pane for an answer.
                  else if (session.online &&
                      session.summary?.waitingForAnswer == true)
                    PaneQuestionCard(
                      key: ValueKey('pane-question-${session.sessionId}'),
                      host: session.host,
                      sessionId: session.sessionId,
                      blockedKind: session.summary?.blockedKind,
                      blockedMessage: session.summary?.blockedMessage,
                      onOpenTerminal: () => openSessionTerminal(
                        context,
                        host: session.host,
                        sessionId: session.sessionId,
                        title: session.title,
                      ),
                    ),
                  if (session.offlineQueue.isNotEmpty)
                    _OfflineOutboxStrip(session: session),
                  if (session.attachedFiles.isNotEmpty)
                    _AttachedFiles(session: session),
                  // Keep the chat composer tucked away while an approval or
                  // question card owns the interaction so users don't type
                  // answers into the wrong field.
                  if (!(session.online &&
                      session.summary?.waitingForAnswer == true))
                    _buildInput(context, session),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildTopBar(BuildContext context, SessionController session) {
    final colors = context.colors;
    final online = session.online || (!session.loaded && initialOnline);
    final working = session.working;
    final waiting = session.online && session.summary?.waitingForAnswer == true;
    final otherWaiting = context.select<Hosts?, bool>(
      (hosts) =>
          hosts?.all.any(
            (h) =>
                h.isOnline &&
                h.sessions.any(
                  (s) =>
                      s.waitingForAnswer &&
                      !(h.key == session.host.key &&
                          s.sessionId == session.sessionId),
                ),
          ) ??
          false,
    );
    final title = session.title.isNotEmpty
        ? session.title
        : initialTitle ?? kAppName;
    final statusColor = waiting
        ? colors.warning
        : working
        ? colors.working
        : online
        ? colors.success
        : colors.warning;
    final status = waiting
        ? context.l10n.waitingForApproval
        : working
        ? context.l10n.statusWorking
        : online
        ? context.l10n.statusReady
        : context.l10n.statusReconnecting;
    final menu = SessionShell.menuOf(context);
    final leadingAction =
        menu ??
        (showBack
            ? () => context.canPop() ? context.pop() : context.go('/home')
            : null);
    return SizedBox(
      key: const ValueKey('chat-floating-header'),
      height: 58,
      // The title takes the room between the controls, so a long one ends
      // in an ellipsis instead of running under them.
      child: Row(
        children: [
          Stack(
            clipBehavior: Clip.none,
            children: [
              BayaCircleButton(
                tooltip: menu != null
                    ? context.l10n.sessions
                    : context.l10n.back,
                onPressed: leadingAction,
                icon: menu != null
                    ? LucideIcons.textAlignStart
                    : LucideIcons.chevronLeft,
              ),
              if (menu != null && otherWaiting)
                Positioned(
                  right: 2,
                  top: 2,
                  child: IgnorePointer(
                    child: Container(
                      key: const Key('chat-other-waiting-dot'),
                      width: 9,
                      height: 9,
                      decoration: BoxDecoration(
                        color: colors.warning,
                        shape: BoxShape.circle,
                        border: Border.all(color: colors.bg, width: 1.5),
                      ),
                    ),
                  ),
                ),
            ],
          ),
          const SizedBox(width: 10),
          // DeepSeek's header: the title beside the menu circle, alone;
          // a dot after it only while waiting, working, or offline.
          Expanded(
            child: Row(
              children: [
                Flexible(
                  child: Semantics(
                    label: '$title, $status',
                    excludeSemantics: true,
                    child: Text(
                      title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.typo.sansBody.copyWith(
                        fontSize: BayaType.callout,
                        fontWeight: FontWeight.w500,
                        color: colors.text,
                      ),
                    ),
                  ),
                ),
                if (waiting || working || !online) ...[
                  const SizedBox(width: 8),
                  Container(
                    key: const Key('chat-status-dot'),
                    width: 6,
                    height: 6,
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: statusColor,
                    ),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(width: 10),
          BayaSurface(
            role: BayaSurfaceRole.floating,
            radius: 26,
            padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                ContextUsageButton(enabled: session.online),
                IconButton(
                  key: const Key('chat-actions'),
                  tooltip: context.l10n.sessionActions,
                  onPressed: () => _openSessionActions(context, session, title),
                  icon: Icon(
                    LucideIcons.ellipsis,
                    size: 20,
                    color: colors.muted2,
                  ),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Future<void> _openSessionActions(
    BuildContext context,
    SessionController session,
    String displayName,
  ) {
    final syncLabel = switch (session.summary?.syncLevel) {
      'live' => context.l10n.syncLevelLive,
      'mirror' => context.l10n.syncLevelMirror,
      'terminal' => context.l10n.syncLevelTerminal,
      _ => null,
    };
    final agentLabel = session.agentName.isEmpty
        ? context.l10n.yourAgent
        : session.agentName;
    return showSessionSheet(
      context,
      title: displayName,
      agent: syncLabel == null ? agentLabel : '$agentLabel ($syncLabel)',
      computer: session.host.host.label,
      folder: session.summary?.cwd,
      onTerminal: session.host.isOnline
          ? () => openSessionTerminal(
              context,
              host: session.host,
              sessionId: session.sessionId,
              title: displayName,
            )
          : null,
      onFiles: () => context.push('/session-files'),
      onChanges: () => openChanges(context, session),
      onWebPreview: session.host.isOnline
          ? () => showWebPreviewSheet(
              context,
              session.host,
              sessionId: session.sessionId,
            )
          : null,
      onTools: session.host.isOnline
          ? () async {
              final picked = await showAgentToolsSheet(context, session);
              if (picked != null && picked.isNotEmpty) {
                session.editAgain(UserMsg(id: askDraftId, text: '$picked '));
              }
            }
          : null,
      onRename: () async {
        final name = await showSessionRenameDialog(
          context,
          currentName: displayName,
        );
        if (name == null || !context.mounted) return;
        try {
          await session.host.call('_baya/rename', {
            'sessionId': session.sessionId,
            'title': name,
          });
        } catch (_) {
          if (context.mounted) {
            await showBayaError(
              context,
              message: context.l10n.couldNotRenameSession,
            );
          }
        }
      },
      onDelete: () async {
        await session.host.call('session/delete', {
          'sessionId': session.sessionId,
        });
        if (!context.mounted) return;
        context.read<SessionSelection>().clear();
        context.go('/home');
      },
    );
  }

  Widget _buildBody(BuildContext context, SessionController session) {
    final hideToolCalls = context.watch<Preferences>().hideToolCalls;
    final messages = session.messages;
    final working = session.working;
    if (messages.isEmpty && !working) {
      if (session.loading) {
        return const Center(
          child: SizedBox.square(
            dimension: 22,
            child: CircularProgressIndicator(strokeWidth: 2),
          ),
        );
      }
      final error = session.error;
      if (error != null) {
        return _EmptyState(
          icon: LucideIcons.circleAlert,
          message: error,
          actionLabel: context.l10n.retry,
          onAction: session.retry,
        );
      }
      return _EmptyState(
        icon: LucideIcons.terminal,
        message: session.online
            ? context.l10n.nothingHere
            : context.l10n.sessionOffline,
      );
    }
    final visible = hideToolCalls
        ? messages.where((m) => m is! ToolEvent).toList()
        : messages;
    return ChatMessageList(
      key: const ValueKey('chat-message-list'),
      messages: visible,
      working: working,
      live: session.loaded && !session.loading,
      onEdit: session.editAgain,
      onAsk: session.askAbout,
      // The agent's TUI takes Esc as "stop", and sends what was queued.
      onSendNow: session.cancel,
      hasOlder: session.hasOlderHistory,
      loadingOlder: session.loadingOlderHistory,
      onLoadOlder: () => unawaited(session.loadOlderHistory()),
    );
  }

  Widget _buildInput(BuildContext context, SessionController session) {
    final online = session.online;
    final commands = session.commands;
    return InputBar(
      key: const ValueKey('chat-floating-composer'),
      agentLabel: session.agentName.isEmpty
          ? context.l10n.yourAgent
          : session.agentName,
      // The picker holds model, thinking and mode; its chip names the first
      // two.
      modelLabel: [
        session.configFor('model')?.current?.name,
        session.configFor('thought_level')?.current?.name,
      ].nonNulls.join(' · ').ifEmpty(context.l10n.settings),
      // Allow typing while temporarily offline so messages queue in the
      // persistent OfflineOutbox and auto-flush idempotently on reconnect.
      disabled: session.host.status.name == 'unpaired',
      streaming: session.working,
      onCancel: session.working ? session.cancel : null,
      onOpenQuickActions: online ? () => showSessionSettings(context) : null,
      onSlashCommand: (id, raw) {
        switch (id) {
          case 'new':
            unawaited(
              openNewSession(
                context,
                workspaceKey: context.read<HomeViewModel>().selectedWorkspace,
              ),
            );
          case 'attach':
            unawaited(
              _openAttach(context, context.read<AttachmentViewModel>()),
            );
          case 'settings':
            unawaited(context.push('/settings'));
          case 'pair':
            unawaited(context.push('/pair'));
          case 'about':
            unawaited(context.push('/about'));
          case 'agent':
            unawaited(session.prompt(raw));
          case 'workspace':
            unawaited(showCreateWorkspace(context));
        }
      },
      agentCommands: [
        for (final command in commands)
          AgentCommand(
            name: command.name,
            source: 'agent',
            description: command.description,
          ),
      ],
      voice: context.read<VoiceInputViewModel>(),
      onVoiceHint: (hint) => _handleVoiceHint(context, hint),
      attachment: context.read<AttachmentViewModel>(),
      onOpenAttach: online
          ? () => _openAttach(context, context.read<AttachmentViewModel>())
          : null,
      drafts: session.drafts,
      onMention: online
          ? () async {
              final before = session.attachedFiles.length;
              await showFilePickerSheet(context, session);
              return session.attachedFiles.length > before;
            }
          : null,
      onSend: (text) {
        final images = context.read<AttachmentViewModel>().takeImagesForSend();
        unawaited(session.prompt(text, images: images));
        // A command (`/usage`, `/status`) answers in the agent's TUI, not
        // its record: the terminal opens to show it.
        if (text.trimLeft().startsWith('/') &&
            (session.summary?.inPane ?? false)) {
          unawaited(
            Future<void>.delayed(const Duration(milliseconds: 400), () async {
              if (!context.mounted) return;
              await openSessionTerminal(
                context,
                host: session.host,
                sessionId: session.sessionId,
                title: session.title,
              );
            }),
          );
        }
      },
    );
  }

  /// Open the Camera/Gallery sheet and drive the picker. Hints deep-link to
  /// Settings after the async pick through the shared notice dialog.
  static Future<void> _openAttach(
    BuildContext context,
    AttachmentViewModel vm,
  ) async {
    final source = await showAttachSheet(
      context,
      images: !vm.state.attachBlockedByVision,
    );
    if (source == null) return;
    if (!context.mounted) return;
    switch (source) {
      case AttachSource.phone:
        final session = context.read<SessionController>();
        final sent = await uploadFromPhone(context, session.transfer);
        for (final file in sent) {
          session.attachFile(file.path, file.name);
        }
        return;
      case AttachSource.file:
        return showFilePickerSheet(context, context.read<SessionController>());
      case AttachSource.camera || AttachSource.gallery:
        break;
    }
    AttachHint? hint;
    final sub = vm.hints.listen((h) => hint = h);
    switch (source) {
      case AttachSource.camera:
        await vm.pickFromCamera();
      case AttachSource.gallery:
        await vm.pickFromGallery();
      case AttachSource.phone || AttachSource.file:
        break;
    }
    await Future<void>.delayed(Duration.zero); // flush the hint microtask
    await sub.cancel();
    if (hint == null || !context.mounted) return;
    await _handleAttachHint(context, hint!);
  }

  static Future<void> _handleAttachHint(
    BuildContext context,
    AttachHint hint,
  ) async {
    switch (hint) {
      case AttachHint.cameraPermissionDenied:
        await showBayaNotice(
          context,
          title: context.l10n.cameraAccessOff,
          message: context.l10n.enableCameraInSettings,
          confirmLabel: context.l10n.openSettings,
          onConfirm: AppSettings.openAppSettings,
        );
      case AttachHint.pickFailed:
        await showBayaNotice(
          context,
          title: context.l10n.attachImageFailed,
          message: context.l10n.tryPickingAgain,
        );
    }
  }

  /// Surfaces actionable voice failures through the shared notice dialog.
  /// The ordinary tap-to-learn gesture stays inside the composer as a
  /// transient tooltip.
  static void _handleVoiceHint(BuildContext context, VoiceHint hint) {
    switch (hint) {
      case VoiceHint.permissionDenied:
        unawaited(
          showBayaNotice(
            context,
            title: context.l10n.microphoneAccessOff,
            message: context.l10n.enableMicrophoneInSettings,
            confirmLabel: context.l10n.openSettings,
            onConfirm: AppSettings.openAppSettings,
          ),
        );
    }
  }
}

class _EmptyState extends StatelessWidget {
  final IconData icon;
  final String message;
  final String? actionLabel;
  final VoidCallback? onAction;

  const _EmptyState({
    required this.icon,
    required this.message,
    this.actionLabel,
    this.onAction,
  });

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return BayaReveal(
      offset: 10,
      child: Center(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            BayaSurface(
              role: BayaSurfaceRole.content,
              radius: 36,
              elevated: false,
              child: SizedBox.square(
                dimension: 72,
                child: Icon(icon, color: colors.muted, size: 30),
              ),
            ),
            const SizedBox(height: 16),
            Text(
              message,
              textAlign: TextAlign.center,
              style: context.typo.sansBody.copyWith(
                color: colors.muted,
                fontSize: BayaType.body,
                fontWeight: FontWeight.w500,
              ),
            ),
            if (actionLabel != null && onAction != null) ...[
              const SizedBox(height: 22),
              BayaButton(onPressed: onAction, label: Text(actionLabel!)),
            ],
          ],
        ),
      ),
    );
  }
}

class _RevokedBanner extends StatelessWidget {
  final VoidCallback onRePair;
  const _RevokedBanner({required this.onRePair});

  @override
  Widget build(BuildContext context) {
    final onError = Theme.of(context).colorScheme.onError;
    return Container(
      width: double.infinity,
      color: context.colors.error,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
      child: Row(
        children: [
          Icon(LucideIcons.unlink, color: onError, size: 16),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              context.l10n.pairingRevoked,
              style: TextStyle(
                fontSize: BayaType.caption,
                color: onError,
                fontWeight: FontWeight.w500,
              ),
            ),
          ),
          Semantics(
            button: true,
            label: context.l10n.rePair,
            child: InkWell(
              onTap: onRePair,
              borderRadius: BorderRadius.circular(BayaRadius.sm),
              child: ConstrainedBox(
                constraints: const BoxConstraints(minHeight: 44, minWidth: 48),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 6,
                  ),
                  child: Center(
                    child: Text(
                      context.l10n.rePair,
                      style: TextStyle(
                        color: onError,
                        fontSize: BayaType.caption,
                        fontWeight: FontWeight.w600,
                        decoration: TextDecoration.underline,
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

/// Files from the computer that go with the next prompt.
class _AttachedFiles extends StatelessWidget {
  const _AttachedFiles({required this.session});
  final SessionController session;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 0, 16, 6),
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 760),
        child: Align(
          alignment: Alignment.centerLeft,
          child: Wrap(
            spacing: 6,
            runSpacing: 6,
            children: [
              for (final file in session.attachedFiles)
                InputChip(
                  key: ValueKey('attached-${file.uri}'),
                  avatar: Icon(
                    LucideIcons.fileText,
                    size: 16,
                    color: colors.muted2,
                  ),
                  label: Text(file.name, style: context.typo.monoSmall),
                  onDeleted: () => session.removeFile(file),
                  deleteIcon: const Icon(LucideIcons.x, size: 14),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

extension on String {
  String ifEmpty(String fallback) => isEmpty ? fallback : this;
}

/// The chat being on screen: what it shows is read (the overview's unread
/// dot goes), and a tap is felt when the agent finishes or starts waiting
/// for an answer, so a glance away from it is enough.
class _TurnHaptics extends StatefulWidget {
  const _TurnHaptics({required this.session, required this.child});

  final SessionController session;
  final Widget child;

  @override
  State<_TurnHaptics> createState() => _TurnHapticsState();
}

class _TurnHapticsState extends State<_TurnHaptics>
    with WidgetsBindingObserver {
  late bool _working = widget.session.working;
  late bool _asking = _asks(widget.session);

  static bool _asks(SessionController s) =>
      s.summary?.waitingForAnswer ?? false;

  @override
  void initState() {
    super.initState();
    widget.session.addListener(_changed);
    WidgetsBinding.instance.addObserver(this);
    WidgetsBinding.instance.addPostFrameCallback((_) => _seen());
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _seen();
  }

  bool get _inFront =>
      WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed;

  /// Only while the app is in front: a chat left open in the background
  /// has not been read.
  void _seen() {
    final summary = widget.session.summary;
    if (!mounted || !_inFront || summary == null) return;
    context.read<Preferences?>()?.markSeen(widget.session.host.key, summary);
  }

  @override
  void didUpdateWidget(_TurnHaptics old) {
    super.didUpdateWidget(old);
    if (identical(old.session, widget.session)) return;
    old.session.removeListener(_changed);
    widget.session.addListener(_changed);
    _working = widget.session.working;
    _asking = _asks(widget.session);
  }

  void _changed() {
    final session = widget.session;
    final asking = _asks(session);
    final finished = _working && !session.working;
    final asked = asking && !_asking;
    _working = session.working;
    _asking = asking;
    _seen();
    if (!_inFront || !session.loaded) return;
    if (asked) {
      unawaited(HapticFeedback.mediumImpact());
    } else if (finished) {
      unawaited(HapticFeedback.lightImpact());
    }
  }

  @override
  void dispose() {
    widget.session.removeListener(_changed);
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.child;
}

class _OfflineOutboxStrip extends StatelessWidget {
  const _OfflineOutboxStrip({required this.session});

  final SessionController session;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final queue = session.offlineQueue;
    if (queue.isEmpty) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 0, 12, 6),
      child: BayaSurface(
        radius: 12,
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        child: Row(
          children: [
            Icon(LucideIcons.cloudOff, size: 15, color: colors.warning),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                context.l10n.offlineOutboxBanner(queue.length),
                style: context.typo.sansBody.copyWith(
                  fontSize: BayaType.caption,
                  color: colors.text,
                ),
              ),
            ),
            if (session.online)
              TextButton(
                onPressed: () => unawaited(session.host.flushOutbox()),
                style: TextButton.styleFrom(
                  padding: const EdgeInsets.symmetric(horizontal: 8),
                  minimumSize: const Size(0, 28),
                ),
                child: Text(context.l10n.sendNow),
              ),
            TextButton(
              onPressed: () => unawaited(
                OfflineOutbox.instance.clearSession(
                  session.host.key,
                  session.sessionId,
                ),
              ),
              style: TextButton.styleFrom(
                padding: const EdgeInsets.symmetric(horizontal: 8),
                minimumSize: const Size(0, 28),
              ),
              child: Text(
                context.l10n.clearAction,
                style: TextStyle(color: colors.muted),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
