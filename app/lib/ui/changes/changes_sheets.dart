part of 'changes_page.dart';

/// Manages Git worktrees for the current repository directly from mobile:
/// list active worktrees, create a new isolated worktree, or remove Baya-
/// managed worktrees.
class _WorktreesSheet extends StatefulWidget {
  const _WorktreesSheet({required this.session});
  final SessionController session;

  @override
  State<_WorktreesSheet> createState() => _WorktreesSheetState();
}

class _WorktreesSheetState extends State<_WorktreesSheet> {
  late Future<Map<String, dynamic>> _future = widget.session.gitWorktrees();
  final _name = TextEditingController();
  bool _busy = false;
  String? _error;

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  void _reload() => setState(() {
    _error = null;
    _future = widget.session.gitWorktrees();
  });

  Future<void> _create() async {
    final name = _name.text.trim();
    if (name.isEmpty || _busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await widget.session.createWorktree(name);
      _name.clear();
      if (mounted) _reload();
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _remove(String path) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await widget.session.removeWorktree(path);
      if (mounted) _reload();
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  String? _existingSessionFor(String path) {
    final norm = path.replaceAll(RegExp(r'[/\\]+$'), '');
    for (final s in widget.session.host.sessions) {
      if (s.cwd.replaceAll(RegExp(r'[/\\]+$'), '') == norm) {
        return s.sessionId;
      }
    }
    return null;
  }

  void _openExisting(String sessionId, String title) {
    try {
      context.read<SessionSelection>().select(
        widget.session.host.key,
        sessionId,
        title,
        widget.session.host.host.label,
        widget.session.host.isOnline,
      );
    } catch (_) {
      // Tests without SessionSelection provider still receive the popped id.
    }
    Navigator.of(context).pop(sessionId);
  }

  Future<void> _startSession(String path, String title) async {
    final existing = _existingSessionFor(path);
    if (existing != null && existing != widget.session.sessionId) {
      _openExisting(existing, title);
      return;
    }
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final sessionId = await widget.session.startSessionInFolder(
        path,
        title: title,
      );
      if (!mounted) return;
      if (sessionId != null) {
        try {
          context.read<SessionSelection>().select(
            widget.session.host.key,
            sessionId,
            title,
            widget.session.host.host.label,
            widget.session.host.isOnline,
          );
        } catch (_) {
          // Tests without SessionSelection provider still receive the result.
        }
        Navigator.of(context).pop(sessionId);
      }
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      if (mounted) setState(() => _busy = false);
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
        FutureBuilder<Map<String, dynamic>>(
          future: _future,
          builder: (context, snapshot) {
            if (snapshot.connectionState != ConnectionState.done) {
              return const Padding(
                padding: EdgeInsets.symmetric(vertical: 24),
                child: Center(child: CircularProgressIndicator(strokeWidth: 2)),
              );
            }
            if (snapshot.hasError) {
              return Padding(
                padding: const EdgeInsets.symmetric(vertical: 16),
                child: Text(
                  '${snapshot.error}',
                  style: TextStyle(color: colors.error),
                ),
              );
            }
            final items = (snapshot.data?['worktrees'] as List? ?? const [])
                .cast<Map<String, dynamic>>();
            if (items.isEmpty) {
              return Padding(
                padding: const EdgeInsets.symmetric(vertical: 16),
                child: Text(
                  l10n.noWorktrees,
                  style: TextStyle(color: colors.muted),
                ),
              );
            }
            return ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 280),
              child: SingleChildScrollView(
                child: BayaGroup(
                  children: [
                    for (var i = 0; i < items.length; i++)
                      _WorktreeRow(
                        index: i,
                        item: items[i],
                        busy: _busy,
                        hasExistingSession:
                            _existingSessionFor('${items[i]['path']}') != null,
                        onStartSession: (title) =>
                            _startSession('${items[i]['path']}', title),
                        onRemove: () => _remove('${items[i]['path']}'),
                      ),
                  ],
                ),
              ),
            );
          },
        ),
        if (_error != null) ...[
          const SizedBox(height: 8),
          Text(
            _error!,
            style: context.typo.sansBody.copyWith(
              fontSize: BayaType.caption,
              color: colors.error,
            ),
          ),
        ],
        const SizedBox(height: 14),
        Row(
          children: [
            Expanded(
              child: TextField(
                key: const Key('worktree-name'),
                controller: _name,
                enabled: !_busy,
                onChanged: (_) => setState(() {}),
                onSubmitted: (_) => _create(),
                decoration: InputDecoration(hintText: l10n.newWorktreeHint),
              ),
            ),
            const SizedBox(width: 8),
            FilledButton(
              key: const Key('worktree-create'),
              onPressed: !_busy && _name.text.trim().isNotEmpty
                  ? _create
                  : null,
              child: _busy ? const _Spinner() : Text(l10n.createWorktree),
            ),
          ],
        ),
      ],
    );
  }
}

class _WorktreeRow extends StatelessWidget {
  const _WorktreeRow({
    required this.index,
    required this.item,
    required this.busy,
    this.hasExistingSession = false,
    required this.onStartSession,
    required this.onRemove,
  });

  final int index;
  final Map<String, dynamic> item;
  final bool busy;
  final bool hasExistingSession;
  final ValueChanged<String> onStartSession;
  final VoidCallback onRemove;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final path = '${item['path'] ?? ''}';
    final branch = item['branch'] as String?;
    final head = '${item['head'] ?? ''}';
    final shortHead = head.length > 7 ? head.substring(0, 7) : head;
    final current = item['current'] == true;
    final managed = item['managed'] == true;
    final title = branch != null && branch.isNotEmpty
        ? branch
        : (shortHead.isNotEmpty ? shortHead : path.split('/').last);

    return BayaRow(
      key: ValueKey('worktree-$index'),
      icon: LucideIcons.gitBranch,
      label: title,
      subtitle: path,
      monospaceSubtitle: true,
      trailing: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (current)
            _WorktreeBadge(text: l10n.worktreeCurrent, color: colors.accent)
          else if (managed)
            _WorktreeBadge(text: l10n.worktreeManaged, color: colors.muted2),
          IconButton(
            key: ValueKey('worktree-new-session-$index'),
            tooltip: hasExistingSession
                ? l10n.openWorktreeSession
                : l10n.startWorktreeSession,
            onPressed: busy ? null : () => onStartSession(title),
            icon: Icon(
              hasExistingSession
                  ? LucideIcons.messageSquare
                  : LucideIcons.messageSquarePlus,
              size: 17,
              color: colors.accent,
            ),
          ),
          if (managed && !current)
            IconButton(
              key: ValueKey('worktree-remove-$index'),
              tooltip: l10n.delete,
              onPressed: busy ? null : onRemove,
              icon: Icon(LucideIcons.trash2, size: 17, color: colors.error),
            ),
        ],
      ),
    );
  }
}

/// Interactive sheet for switching/creating Git branches, saving/popping
/// stashes, and browsing recent commits.
class _GitBranchesSheet extends StatefulWidget {
  const _GitBranchesSheet({required this.session});
  final SessionController session;

  @override
  State<_GitBranchesSheet> createState() => _GitBranchesSheetState();
}

class _GitBranchesSheetState extends State<_GitBranchesSheet> {
  int _tab = 0; // 0 = branches, 1 = stash, 2 = history
  final _newBranch = TextEditingController();
  late Future<
    (Map<String, dynamic>, Map<String, dynamic>, Map<String, dynamic>)
  >
  _data = _load();
  bool _busy = false;
  String? _error;

  @override
  void dispose() {
    _newBranch.dispose();
    super.dispose();
  }

  Future<(Map<String, dynamic>, Map<String, dynamic>, Map<String, dynamic>)>
  _load() async {
    final results = await Future.wait([
      widget.session.gitBranches(),
      widget.session.gitStash('list'),
      widget.session.gitLog(),
    ]);
    return (results[0], results[1], results[2]);
  }

  void _reload() => setState(() {
    _error = null;
    _data = _load();
  });

  Future<void> _run(Future<void> Function() action) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await action();
      if (mounted) _reload();
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      if (mounted) setState(() => _busy = false);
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
        SegmentedButton<int>(
          key: const Key('git-tools-tabs'),
          segments: [
            ButtonSegment(value: 0, label: Text(l10n.gitTabBranches)),
            ButtonSegment(value: 1, label: Text(l10n.gitTabStash)),
            ButtonSegment(value: 2, label: Text(l10n.gitTabHistory)),
          ],
          selected: {_tab},
          onSelectionChanged: (s) => setState(() => _tab = s.first),
        ),
        const SizedBox(height: 12),
        FutureBuilder(
          future: _data,
          builder: (context, snapshot) {
            if (snapshot.connectionState != ConnectionState.done) {
              return const Padding(
                padding: EdgeInsets.symmetric(vertical: 24),
                child: Center(child: CircularProgressIndicator(strokeWidth: 2)),
              );
            }
            if (snapshot.hasError) {
              return Padding(
                padding: const EdgeInsets.symmetric(vertical: 16),
                child: Text(
                  '${snapshot.error}',
                  style: TextStyle(color: colors.error),
                ),
              );
            }
            final (branchData, stashData, logData) = snapshot.data!;
            if (_tab == 0) {
              final branches = (branchData['branches'] as List? ?? const [])
                  .cast<Map<String, dynamic>>();
              return Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      Expanded(
                        child: OutlinedButton.icon(
                          key: const Key('git-fetch-btn'),
                          onPressed: _busy
                              ? null
                              : () => _run(() => widget.session.gitFetch()),
                          icon: const Icon(LucideIcons.downloadCloud, size: 15),
                          label: Text(l10n.gitFetch),
                        ),
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: OutlinedButton.icon(
                          key: const Key('git-pull-btn'),
                          onPressed: _busy
                              ? null
                              : () => _run(() => widget.session.gitPull()),
                          icon: const Icon(
                            LucideIcons.gitPullRequestArrow,
                            size: 15,
                          ),
                          label: Text(l10n.gitPull),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 10),
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxHeight: 240),
                    child: SingleChildScrollView(
                      child: BayaGroup(
                        children: [
                          for (final b in branches)
                            BayaRow(
                              key: ValueKey('branch-${b['name']}'),
                              icon: b['current'] == true
                                  ? LucideIcons.check
                                  : LucideIcons.gitBranch,
                              label: '${b['name']}',
                              subtitle: b['upstream'] as String?,
                              monospaceSubtitle: true,
                              onTap: _busy || b['current'] == true
                                  ? null
                                  : () => _run(
                                      () => widget.session.gitCheckout(
                                        '${b['name']}',
                                      ),
                                    ),
                            ),
                        ],
                      ),
                    ),
                  ),
                  const SizedBox(height: 12),
                  Row(
                    children: [
                      Expanded(
                        child: TextField(
                          key: const Key('new-branch-name'),
                          controller: _newBranch,
                          enabled: !_busy,
                          onChanged: (_) => setState(() {}),
                          decoration: InputDecoration(
                            hintText: l10n.newBranchHint,
                          ),
                        ),
                      ),
                      const SizedBox(width: 8),
                      FilledButton(
                        key: const Key('new-branch-create'),
                        onPressed: !_busy && _newBranch.text.trim().isNotEmpty
                            ? () => _run(() async {
                                final name = _newBranch.text.trim();
                                await widget.session.gitCheckout(
                                  name,
                                  create: true,
                                );
                                _newBranch.clear();
                              })
                            : null,
                        child: Text(l10n.createWorktree),
                      ),
                    ],
                  ),
                ],
              );
            }
            if (_tab == 1) {
              final stashes = (stashData['stashes'] as List? ?? const [])
                  .cast<Map<String, dynamic>>();
              return Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      Expanded(
                        child: FilledButton.icon(
                          key: const Key('git-stash-push'),
                          onPressed: _busy
                              ? null
                              : () =>
                                    _run(() => widget.session.gitStash('push')),
                          icon: const Icon(LucideIcons.archive, size: 16),
                          label: Text(l10n.gitStashSave),
                        ),
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: OutlinedButton.icon(
                          key: const Key('git-stash-pop'),
                          onPressed: _busy || stashes.isEmpty
                              ? null
                              : () =>
                                    _run(() => widget.session.gitStash('pop')),
                          icon: const Icon(
                            LucideIcons.archiveRestore,
                            size: 16,
                          ),
                          label: Text(l10n.gitStashPop),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 10),
                  if (stashes.isEmpty)
                    Padding(
                      padding: const EdgeInsets.symmetric(vertical: 12),
                      child: Text(
                        l10n.gitNoStashes,
                        style: TextStyle(color: colors.muted),
                      ),
                    )
                  else
                    ConstrainedBox(
                      constraints: const BoxConstraints(maxHeight: 220),
                      child: SingleChildScrollView(
                        child: BayaGroup(
                          children: [
                            for (final s in stashes)
                              BayaRow(
                                icon: LucideIcons.archive,
                                label: '${s['message']}',
                                subtitle: '${s['ref']}',
                                monospaceSubtitle: true,
                              ),
                          ],
                        ),
                      ),
                    ),
                ],
              );
            }
            final commits = (logData['commits'] as List? ?? const [])
                .cast<Map<String, dynamic>>();
            if (commits.isEmpty) {
              return Padding(
                padding: const EdgeInsets.symmetric(vertical: 16),
                child: Text(
                  l10n.noChanges,
                  style: TextStyle(color: colors.muted),
                ),
              );
            }
            return ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 280),
              child: SingleChildScrollView(
                child: BayaGroup(
                  children: [
                    for (final c in commits)
                      BayaRow(
                        key: ValueKey('commit-${c['hash']}'),
                        icon: LucideIcons.gitCommitHorizontal,
                        label: '${c['subject']}',
                        subtitle:
                            '${c['hash']} · ${c['author']} · ${c['relative']}',
                        monospaceSubtitle: true,
                        chevron: true,
                        onTap: () => unawaited(
                          showBayaSheet<void>(
                            context,
                            title: '${c['hash']} · ${c['subject']}',
                            builder: (_) => _CommitDiffSheet(
                              session: widget.session,
                              hash: '${c['hash']}',
                            ),
                          ),
                        ),
                      ),
                  ],
                ),
              ),
            );
          },
        ),
        if (_error != null) ...[
          const SizedBox(height: 8),
          Text(
            _error!,
            style: context.typo.sansBody.copyWith(
              fontSize: BayaType.caption,
              color: colors.error,
            ),
          ),
        ],
      ],
    );
  }
}

class _CommitDiffSheet extends StatefulWidget {
  const _CommitDiffSheet({required this.session, required this.hash});

  final SessionController session;
  final String hash;

  @override
  State<_CommitDiffSheet> createState() => _CommitDiffSheetState();
}

class _CommitDiffSheetState extends State<_CommitDiffSheet> {
  late final Future<Map<String, dynamic>> _diff = widget.session.gitCommitDiff(
    widget.hash,
  );

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return FutureBuilder<Map<String, dynamic>>(
      future: _diff,
      builder: (context, snapshot) {
        if (snapshot.connectionState != ConnectionState.done) {
          return const Padding(
            padding: EdgeInsets.symmetric(vertical: 28),
            child: Center(child: CircularProgressIndicator(strokeWidth: 2)),
          );
        }
        if (snapshot.hasError) {
          return Padding(
            padding: const EdgeInsets.symmetric(vertical: 16),
            child: Text(
              '${snapshot.error}',
              style: TextStyle(color: colors.error),
            ),
          );
        }
        final data = snapshot.data!;
        final stat = '${data['stat'] ?? ''}';
        final patch = '${data['diff'] ?? ''}';
        final lines = patch.split('\n');
        return SizedBox(
          height: MediaQuery.sizeOf(context).height * 0.65,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                '${data['author'] ?? ''} · ${data['relative'] ?? ''}',
                style: context.typo.monoSmall.copyWith(color: colors.muted2),
              ),
              if (stat.isNotEmpty) ...[
                const SizedBox(height: 8),
                Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(
                    color: colors.codeBg,
                    borderRadius: BorderRadius.circular(BayaRadius.md),
                  ),
                  child: Text(
                    stat,
                    style: context.typo.monoSmall.copyWith(
                      fontSize: BayaType.caption,
                    ),
                  ),
                ),
              ],
              const SizedBox(height: 10),
              Expanded(
                child: Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(
                    color: colors.codeBg,
                    borderRadius: BorderRadius.circular(BayaRadius.md),
                  ),
                  child: ListView.builder(
                    itemCount: lines.length,
                    itemBuilder: (_, i) {
                      final line = lines[i];
                      final color =
                          line.startsWith('+') && !line.startsWith('+++')
                          ? colors.success
                          : line.startsWith('-') && !line.startsWith('---')
                          ? colors.error
                          : line.startsWith('@@')
                          ? colors.accent
                          : colors.text;
                      return Text(
                        line,
                        style: context.typo.monoSmall.copyWith(
                          fontSize: BayaType.caption,
                          color: color,
                        ),
                      );
                    },
                  ),
                ),
              ),
            ],
          ),
        );
      },
    );
  }
}

class _WorktreeBadge extends StatelessWidget {
  const _WorktreeBadge({required this.text, required this.color});

  final String text;
  final Color color;

  @override
  Widget build(BuildContext context) => Container(
    padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
    decoration: BoxDecoration(
      color: color.withValues(alpha: 0.14),
      borderRadius: BorderRadius.circular(BayaRadius.pill),
    ),
    child: Text(
      text,
      style: context.typo.sansBody.copyWith(
        fontSize: BayaType.caption,
        fontWeight: FontWeight.w600,
        color: color,
      ),
    ),
  );
}
