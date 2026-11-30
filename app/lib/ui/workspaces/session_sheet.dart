import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/core/widgets/baya_popover.dart';
import 'package:app/ui/core/widgets/baya_sheet.dart';
import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// What a session is and what can be done with it, from the chat's ⋯ and
/// the session list alike. Deleting is confirmed inside the sheet.
Future<void> showSessionSheet(
  BuildContext context, {
  required String title,
  required String agent,
  required String computer,
  required String? folder,
  VoidCallback? onTerminal,
  VoidCallback? onFiles,
  VoidCallback? onChanges,
  VoidCallback? onWebPreview,
  VoidCallback? onTools,
  required VoidCallback onRename,
  required Future<void> Function() onDelete,
}) {
  return showBayaPopover<void>(
    context,
    popoverKey: const Key('session-sheet'),
    title: title,
    subtitle: '$agent · $computer',
    builder: (_) => _SessionSheet(
      title: title,
      agent: agent,
      computer: computer,
      folder: folder,
      onTerminal: onTerminal,
      onFiles: onFiles,
      onChanges: onChanges,
      onWebPreview: onWebPreview,
      onTools: onTools,
      onRename: onRename,
      onDelete: onDelete,
    ),
  );
}

class _SessionSheet extends StatefulWidget {
  const _SessionSheet({
    required this.title,
    required this.agent,
    required this.computer,
    required this.folder,
    required this.onTerminal,
    required this.onFiles,
    required this.onChanges,
    required this.onWebPreview,
    required this.onTools,
    required this.onRename,
    required this.onDelete,
  });

  final String title;
  final String agent;
  final String computer;
  final String? folder;
  final VoidCallback? onTerminal;

  final VoidCallback? onFiles;
  final VoidCallback? onChanges;
  final VoidCallback? onWebPreview;
  final VoidCallback? onTools;
  final VoidCallback onRename;
  final Future<void> Function() onDelete;

  @override
  State<_SessionSheet> createState() => _SessionSheetState();
}

class _SessionSheetState extends State<_SessionSheet> {
  bool _confirming = false;
  bool _deleting = false;
  String? _error;

  void _then(VoidCallback action) {
    Navigator.of(context).pop();
    action();
  }

  Future<void> _delete() async {
    setState(() {
      _deleting = true;
      _error = null;
    });
    try {
      await widget.onDelete();
      if (mounted) Navigator.of(context).pop();
    } catch (error) {
      if (mounted) {
        setState(() {
          _deleting = false;
          _error = '$error';
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (widget.folder case final folder? when folder.isNotEmpty)
          Padding(
            padding: const EdgeInsets.only(bottom: 14),
            child: SelectableText(
              folder,
              maxLines: 2,
              style: context.typo.monoSmall.copyWith(
                fontSize: BayaType.caption,
                color: colors.muted,
              ),
            ),
          ),
        BayaGroup(
          children: [
            if (widget.onTerminal case final terminal?)
              BayaRow(
                key: const ValueKey('session-action-terminal'),
                icon: LucideIcons.squareTerminal,
                label: l10n.sessionTerminal,
                chevron: true,
                onTap: () => _then(terminal),
              ),
            if (widget.onChanges case final changes?)
              BayaRow(
                key: const ValueKey('session-action-changes'),
                icon: LucideIcons.gitCompareArrows,
                label: l10n.changes,
                chevron: true,
                onTap: () => _then(changes),
              ),
            if (widget.onFiles case final files?)
              BayaRow(
                key: const ValueKey('session-action-files'),
                icon: LucideIcons.folderOpen,
                label: l10n.files,
                chevron: true,
                onTap: () => _then(files),
              ),
            if (widget.onWebPreview case final preview?)
              BayaRow(
                key: const ValueKey('session-action-preview'),
                icon: LucideIcons.globe,
                label: l10n.webPreview,
                chevron: true,
                onTap: () => _then(preview),
              ),
            if (widget.onTools case final tools?)
              BayaRow(
                key: const ValueKey('session-action-tools'),
                icon: LucideIcons.wrench,
                label: l10n.agentToolsTitle,
                chevron: true,
                onTap: () => _then(tools),
              ),
            BayaRow(
              key: const ValueKey('session-action-rename'),
              icon: LucideIcons.pencil,
              label: l10n.rename,
              onTap: () => _then(widget.onRename),
            ),
          ],
        ),
        const SizedBox(height: 10),
        AnimatedSize(
          duration: BayaMotion.standard,
          curve: BayaMotion.enter,
          alignment: Alignment.topCenter,
          child: BayaGroup(
            danger: _confirming,
            children: [
              if (!_confirming)
                BayaRow(
                  key: const ValueKey('session-action-delete'),
                  icon: LucideIcons.circleX,
                  label: l10n.deleteSession,
                  destructive: true,
                  onTap: () => setState(() => _confirming = true),
                )
              else
                Padding(
                  key: const Key('session-delete-confirm'),
                  padding: const EdgeInsets.fromLTRB(14, 14, 14, 12),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Text(
                        l10n.deleteSessionBody(widget.title),
                        style: context.typo.sansBody.copyWith(
                          fontSize: BayaType.subhead,
                          height: 1.4,
                        ),
                      ),
                      if (_error case final error?) ...[
                        const SizedBox(height: 8),
                        Text(
                          error,
                          style: context.typo.sansBody.copyWith(
                            fontSize: BayaType.footnote,
                            color: colors.error,
                          ),
                        ),
                      ],
                      const SizedBox(height: 12),
                      Row(
                        children: [
                          Expanded(
                            child: OutlinedButton(
                              onPressed: _deleting
                                  ? null
                                  : () => setState(() => _confirming = false),
                              child: Text(l10n.cancel),
                            ),
                          ),
                          const SizedBox(width: 10),
                          Expanded(
                            child: FilledButton(
                              key: const Key('session-delete-confirm-button'),
                              style: FilledButton.styleFrom(
                                backgroundColor: colors.error,
                                foregroundColor: Theme.of(context)
                                    .colorScheme
                                    .onError,
                              ),
                              onPressed: _deleting ? null : _delete,
                              child: _deleting
                                  ? SizedBox.square(
                                      dimension: 16,
                                      child: CircularProgressIndicator(
                                        strokeWidth: 1.8,
                                        color: Theme.of(context)
                                            .colorScheme
                                            .onError,
                                      ),
                                    )
                                  : Text(l10n.closeSessionConfirm),
                            ),
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
            ],
          ),
        ),
      ],
    );
  }
}
