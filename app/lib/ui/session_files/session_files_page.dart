import 'dart:async';

import 'package:app/data/hosts/hosts.dart';
import 'package:app/data/transfer/file_transfer.dart';
import 'package:app/domain/session_files/session_files_repository.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/routing/adaptive.dart';
import 'package:app/ui/chat/widgets/agent_markdown.dart';
import 'package:app/ui/core/code/code_view.dart';
import 'package:app/ui/core/code/highlighter.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:app/ui/core/widgets/copy_button.dart';
import 'package:app/ui/session_files/file_preview.dart';
import 'package:app/ui/session_files/states/session_files_state.dart';
import 'package:app/ui/session_files/viewmodels/session_files_viewmodel.dart';
import 'package:app/ui/transfer/transfer_flow.dart';
import 'package:flutter/material.dart';
import 'package:go_router/go_router.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:provider/provider.dart';

part 'session_files_viewer.dart';

class SessionFilesPage extends StatefulWidget {
  const SessionFilesPage({super.key});

  @override
  State<SessionFilesPage> createState() => _SessionFilesPageState();
}

class _SessionFilesPageState extends State<SessionFilesPage> {
  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) unawaited(context.read<SessionFilesViewModel>().load());
    });
  }

  @override
  Widget build(BuildContext context) {
    final vm = context.watch<SessionFilesViewModel>();
    final state = vm.state;
    final showingFile = state is SessionFilesFile;
    return PopScope(
      canPop: !showingFile,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop && showingFile) vm.closeFile();
      },
      child: Scaffold(
        backgroundColor: context.colors.bg,
        body: BayaBackdrop(
          child: SafeArea(
            child: Column(
              children: [
                _FilesHeader(
                  state: state,
                  showHidden: vm.showHidden,
                  onBack: () {
                    if (showingFile) {
                      vm.closeFile();
                    } else {
                      context.pop();
                    }
                  },
                  onRefresh: vm.refresh,
                  onSearch: showingFile ? null : () => _openSearch(vm),
                  onToggleHidden: showingFile ? null : vm.toggleHidden,
                  onUpload: state is SessionFilesDirectory
                      ? () => _upload(vm, state.directory.path)
                      : null,
                  onSave: state is SessionFilesFile
                      ? () => _save(state.file)
                      : null,
                ),
                if (state is SessionFilesLoading && state.previous != null)
                  const LinearProgressIndicator(minHeight: 2),
                Expanded(
                  child: BayaReveal(
                    offset: 5,
                    child: _buildBody(context, vm, state),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  /// Files between the phone and this session's folder, or null offline.
  FileTransfer? _transfer() {
    final selected = context.read<SessionSelection>().current;
    final host = context.read<Hosts>().byKey(selected?.hostKey);
    if (selected == null || host == null) return null;
    return FileTransfer(HostTransferLink(host, selected.sessionId));
  }

  Future<void> _upload(SessionFilesViewModel vm, String dir) async {
    final transfer = _transfer();
    if (transfer == null) return;
    final sent = await uploadFromPhone(context, transfer, dir: dir);
    if (sent.isEmpty || !mounted) return;
    ScaffoldMessenger.maybeOf(context)?.showSnackBar(
      SnackBar(content: Text(context.l10n.uploadedHere(sent.length))),
    );
    await vm.refresh();
  }

  Future<void> _save(SessionFileContent file) async {
    final transfer = _transfer();
    if (transfer == null) return;
    await saveToPhone(context, transfer, path: file.path, name: file.name);
  }

  Future<void> _openSearch(SessionFilesViewModel vm) async {
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      useSafeArea: true,
      backgroundColor: context.colors.surface,
      shape: const RoundedRectangleBorder(
        borderRadius: BorderRadius.vertical(top: Radius.circular(24)),
      ),
      builder: (_) => _WorkspaceSearchSheet(
        vm: vm,
        onPickFile: (path, name, {int? line}) {
          Navigator.of(context).pop();
          unawaited(
            vm.openFile(
              SessionFileEntry(
                name: name,
                path: path,
                kind: SessionFileKind.file,
              ),
              line: line,
            ),
          );
        },
      ),
    );
  }

  Widget _buildBody(
    BuildContext context,
    SessionFilesViewModel vm,
    SessionFilesState state,
  ) {
    if (state is SessionFilesLoading) {
      final previous = state.previous;
      if (previous == null) {
        return const Center(
          child: SizedBox.square(
            dimension: 26,
            child: CircularProgressIndicator(strokeWidth: 2),
          ),
        );
      }
      return _DirectoryView(
        directory: previous,
        busy: true,
        onOpenDirectory: (path) => vm.browse(path: path),
        onOpenFile: vm.openFile,
      );
    }
    if (state is SessionFilesDirectory) {
      return _DirectoryView(
        directory: state.directory,
        onOpenDirectory: (path) => vm.browse(path: path),
        onOpenFile: vm.openFile,
      );
    }
    if (state is SessionFilesFile) {
      return _FileView(
        file: state.file,
        highlightLine: vm.highlightLine,
        transfer: previewKindFor(state.file.name) == null ? null : _transfer(),
        onOpenElsewhere: () => _save(state.file),
        onOpenPath: (path, name) => vm.openFile(
          SessionFileEntry(name: name, path: path, kind: SessionFileKind.file),
        ),
        onSaveContent: (updated) => vm.saveFile(state.file, updated),
      );
    }
    final error = state as SessionFilesError;
    return _ErrorView(
      message: error.message,
      onRetry: error.previous == null
          ? vm.load
          : () => vm.browse(path: error.previous!.path),
    );
  }
}

class _FilesHeader extends StatelessWidget {
  const _FilesHeader({
    required this.state,
    required this.showHidden,
    required this.onBack,
    required this.onRefresh,
    required this.onToggleHidden,
    this.onSearch,
    this.onUpload,
    this.onSave,
  });

  final SessionFilesState state;
  final VoidCallback? onSearch;
  final VoidCallback? onUpload;
  final VoidCallback? onSave;
  final bool showHidden;
  final VoidCallback onBack;
  final Future<void> Function() onRefresh;
  final Future<void> Function()? onToggleHidden;

  @override
  Widget build(BuildContext context) {
    final (title, subtitle) = switch (state) {
      SessionFilesDirectory(:final directory) => (
        _baseName(directory.root),
        directory.path == directory.root
            ? context.l10n.sessionWorkspace
            : _relativePath(directory.root, directory.path),
      ),
      SessionFilesFile(:final file) => (
        file.name,
        context.l10n.readOnlyFilePreview,
      ),
      SessionFilesError(:final previous) => (
        previous == null ? context.l10n.sessionFiles : _baseName(previous.root),
        previous == null
            ? context.l10n.sessionFolder
            : _relativePath(previous.root, previous.path),
      ),
      SessionFilesLoading(:final previous) => (
        previous == null ? context.l10n.sessionFiles : _baseName(previous.root),
        previous == null
            ? context.l10n.sessionFolder
            : _relativePath(previous.root, previous.path),
      ),
    };
    return BayaHeader(
      title: title,
      subtitle: subtitle,
      monoSubtitle: true,
      onLeading: onBack,
      leadingTooltip: state is SessionFilesFile
          ? context.l10n.backToDirectory
          : context.l10n.backToSession,
      actions: [
        if (onSearch != null)
          HeaderAction(
            key: const ValueKey('session-files-search'),
            icon: LucideIcons.search,
            tooltip: context.l10n.search,
            onPressed: onSearch,
          ),
        if (onUpload != null)
          HeaderAction(
            key: const ValueKey('session-files-upload'),
            icon: LucideIcons.upload,
            tooltip: context.l10n.uploadFromPhone,
            onPressed: state is SessionFilesLoading ? null : onUpload,
          ),
        if (onSave != null)
          HeaderAction(
            key: const ValueKey('session-files-save'),
            icon: LucideIcons.download,
            tooltip: context.l10n.saveToPhone,
            onPressed: onSave,
          ),
        if (onToggleHidden != null)
          HeaderAction(
            icon: showHidden ? LucideIcons.eyeOff : LucideIcons.eye,
            tooltip: showHidden
                ? context.l10n.hideHiddenFiles
                : context.l10n.showHiddenFiles,
            onPressed: onToggleHidden,
          ),
        HeaderAction(
          icon: LucideIcons.refreshCw,
          tooltip: context.l10n.refresh,
          onPressed: state is SessionFilesLoading ? null : onRefresh,
        ),
      ],
    );
  }
}

class _DirectoryView extends StatelessWidget {
  const _DirectoryView({
    required this.directory,
    required this.onOpenDirectory,
    required this.onOpenFile,
    this.busy = false,
  });

  final SessionDirectoryListing directory;
  final ValueChanged<String> onOpenDirectory;
  final ValueChanged<SessionFileEntry> onOpenFile;
  final bool busy;

  @override
  Widget build(BuildContext context) {
    return ListView(
      padding: const EdgeInsets.fromLTRB(14, 4, 14, 28),
      children: [
        _Breadcrumbs(
          root: directory.root,
          path: directory.path,
          onOpen: busy ? null : onOpenDirectory,
        ),
        const SizedBox(height: 10),
        if (directory.parent != null)
          _FileRow(
            key: const ValueKey('session-files-parent'),
            icon: LucideIcons.cornerLeftUp,
            title: context.l10n.parentDirectory,
            subtitle: directory.parent!,
            onTap: busy ? null : () => onOpenDirectory(directory.parent!),
          ),
        if (directory.entries.isEmpty)
          Padding(
            padding: const EdgeInsets.only(top: 52),
            child: Column(
              children: [
                Icon(
                  LucideIcons.folderSearch,
                  size: 30,
                  color: context.colors.muted,
                ),
                const SizedBox(height: 12),
                Text(
                  context.l10n.noFilesHere,
                  style: context.typo.sansBody.copyWith(
                    color: context.colors.muted,
                  ),
                ),
              ],
            ),
          )
        else
          BayaSurface(
            role: BayaSurfaceRole.content,
            radius: 18,
            elevated: false,
            child: Column(
              children: [
                for (var i = 0; i < directory.entries.length; i++) ...[
                  if (i > 0)
                    Divider(
                      height: 1,
                      indent: 44,
                      color: context.colors.border,
                    ),
                  _entryRow(context, directory.entries[i]),
                ],
              ],
            ),
          ),
        if (directory.truncated)
          Padding(
            padding: const EdgeInsets.only(top: 8),
            child: Text(
              context.l10n.first500Entries,
              style: context.typo.sansBody.copyWith(
                color: context.colors.muted,
                fontSize: BayaType.caption,
              ),
            ),
          ),
      ],
    );
  }
}

extension on _DirectoryView {
  Widget _entryRow(BuildContext context, SessionFileEntry entry) {
    final folder = entry.kind == SessionFileKind.directory;
    return _FileRow(
      key: ValueKey('session-file-${entry.path}'),
      icon: folder ? LucideIcons.folder : _fileIcon(entry.name),
      iconColor: folder ? context.colors.highlight : context.colors.muted2,
      title: entry.name,
      subtitle: folder ? context.l10n.directory : _entryMetadata(entry),
      trailing: folder ? LucideIcons.chevronRight : null,
      onTap: busy
          ? null
          : () => folder ? onOpenDirectory(entry.path) : onOpenFile(entry),
    );
  }
}

/// Where the listing is, from the session's folder down; each part opens.
class _Breadcrumbs extends StatelessWidget {
  const _Breadcrumbs({
    required this.root,
    required this.path,
    required this.onOpen,
  });

  final String root;
  final String path;
  final ValueChanged<String>? onOpen;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final separator = root.contains('\\') ? '\\' : '/';
    final relative = _relativePath(root, path);
    final parts = relative == _baseName(root)
        ? <String>[]
        : relative.split('/').where((part) => part.isNotEmpty).toList();
    final crumbs = <(String, String)>[
      (_baseName(root), root),
      for (var i = 0; i < parts.length; i++)
        (
          parts[i],
          [
            root.replaceAll(RegExp(r'[\\/]+$'), ''),
            ...parts.take(i + 1),
          ].join(separator),
        ),
    ];
    return SingleChildScrollView(
      key: const ValueKey('session-files-breadcrumbs'),
      scrollDirection: Axis.horizontal,
      reverse: true,
      child: Row(
        children: [
          for (var i = 0; i < crumbs.length; i++) ...[
            if (i > 0)
              Icon(LucideIcons.chevronRight, size: 14, color: colors.muted),
            TextButton(
              style: TextButton.styleFrom(
                minimumSize: const Size(0, 36),
                padding: const EdgeInsets.symmetric(horizontal: 8),
                foregroundColor: i == crumbs.length - 1
                    ? colors.text
                    : colors.muted2,
              ),
              onPressed: i == crumbs.length - 1 || onOpen == null
                  ? null
                  : () => onOpen!(crumbs[i].$2),
              child: Text(
                crumbs[i].$1,
                style: context.typo.sansBody.copyWith(
                  fontSize: BayaType.subhead,
                  fontWeight: i == crumbs.length - 1
                      ? FontWeight.w600
                      : FontWeight.w500,
                  color: i == crumbs.length - 1 ? colors.text : colors.muted2,
                ),
              ),
            ),
          ],
        ],
      ),
    );
  }
}

class _FileRow extends StatelessWidget {
  const _FileRow({
    super.key,
    required this.icon,
    required this.title,
    required this.subtitle,
    required this.onTap,
    this.iconColor,
    this.trailing,
  });

  final IconData icon;
  final String title;
  final String subtitle;
  final VoidCallback? onTap;
  final Color? iconColor;
  final IconData? trailing;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: Colors.transparent,
      child: InkWell(
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 11),
          child: Row(
            children: [
              Icon(icon, size: 20, color: iconColor ?? context.colors.muted2),
              const SizedBox(width: 11),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      title,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.typo.sansBody.copyWith(
                        fontSize: BayaType.subhead,
                        fontWeight: FontWeight.w500,
                      ),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      subtitle,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.typo.monoSmall.copyWith(
                        fontSize: BayaType.caption,
                        color: context.colors.muted,
                      ),
                    ),
                  ],
                ),
              ),
              if (trailing != null)
                Icon(trailing, size: 18, color: context.colors.muted),
            ],
          ),
        ),
      ),
    );
  }
}
