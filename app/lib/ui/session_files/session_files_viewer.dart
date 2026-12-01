part of 'session_files_page.dart';

class _FileView extends StatefulWidget {
  const _FileView({
    required this.file,
    required this.transfer,
    required this.onOpenElsewhere,
    required this.onOpenPath,
    this.highlightLine,
    this.onSaveContent,
  });
  final SessionFileContent file;
  final FileTransfer? transfer;
  final VoidCallback onOpenElsewhere;
  final void Function(String path, String name) onOpenPath;
  final int? highlightLine;
  final Future<SessionFileContent> Function(String content)? onSaveContent;

  @override
  State<_FileView> createState() => _FileViewState();
}

class _FileViewState extends State<_FileView> {
  late bool _rendered = _isMarkdown || _delimiter != null;
  bool _editing = false;
  bool _saving = false;
  String? _saveError;
  late final TextEditingController _editor = TextEditingController(
    text: widget.file.content ?? '',
  );

  @override
  void didUpdateWidget(covariant _FileView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.file.path != widget.file.path ||
        (!_editing && oldWidget.file.content != widget.file.content)) {
      _editing = false;
      _saveError = null;
      _editor.text = widget.file.content ?? '';
    }
  }

  @override
  void dispose() {
    _editor.dispose();
    super.dispose();
  }

  Future<void> _saveEdit() async {
    final save = widget.onSaveContent;
    if (save == null || _saving) return;
    setState(() {
      _saving = true;
      _saveError = null;
    });
    try {
      await save(_editor.text);
      if (!mounted) return;
      setState(() {
        _editing = false;
        _saving = false;
      });
      ScaffoldMessenger.maybeOf(context)
          ?.showSnackBar(SnackBar(content: Text(context.l10n.fileSaved)));
    } catch (error) {
      if (!mounted) return;
      setState(() {
        _saving = false;
        _saveError = '$error';
      });
    }
  }

  bool get _isMarkdown =>
      CodeHighlighter.languageForPath(widget.file.name) == 'markdown';

  /// CSV and TSV show as a table, their source a tap away.
  String? get _delimiter => delimiterFor(widget.file.name);

  @override
  Widget build(BuildContext context) {
    final file = widget.file;
    final content = file.content;
    final text = !file.binary && content != null && content.isNotEmpty
        ? content
        : null;
    final kind = previewKindFor(file.name);
    final transfer = widget.transfer;
    if (kind != null && transfer != null) {
      return Column(
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(14, 4, 14, 10),
            child: _FileHeader(file: file),
          ),
          Expanded(
            child: FilePreview(
              key: ValueKey(file.path),
              path: file.path,
              name: file.name,
              kind: kind,
              transfer: transfer,
              onOpenPath: widget.onOpenPath,
            ),
          ),
        ],
      );
    }
    return CustomScrollView(
      slivers: [
        SliverPadding(
          padding: const EdgeInsets.fromLTRB(14, 4, 14, 10),
          sliver: SliverToBoxAdapter(child: _FileHeader(file: file)),
        ),
        if (file.binary)
          SliverPadding(
            padding: const EdgeInsets.symmetric(horizontal: 14),
            sliver: SliverToBoxAdapter(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  _FileNotice(
                    icon: LucideIcons.fileArchive,
                    title: context.l10n.binaryFile,
                    message: context.l10n.binaryFileHint,
                  ),
                  const SizedBox(height: 12),
                  BayaButton(
                    buttonKey: const Key('session-file-open-elsewhere'),
                    onPressed: widget.onOpenElsewhere,
                    icon: const Icon(LucideIcons.externalLink, size: 18),
                    label: Text(context.l10n.openWithApp),
                    prominent: false,
                  ),
                ],
              ),
            ),
          )
        else if (text == null)
          SliverPadding(
            padding: const EdgeInsets.symmetric(horizontal: 14),
            sliver: SliverToBoxAdapter(
              child: _FileNotice(
                icon: LucideIcons.file,
                title: context.l10n.emptyFile,
                message: context.l10n.noTextContent,
              ),
            ),
          )
        else ...[
          SliverPadding(
            padding: const EdgeInsets.fromLTRB(14, 0, 14, 8),
            sliver: SliverToBoxAdapter(
              child: Row(
                children: [
                  if (_isMarkdown || _delimiter != null)
                    SegmentedButton<bool>(
                      key: const ValueKey('session-file-view'),
                      showSelectedIcon: false,
                      segments: [
                        ButtonSegment(
                          value: true,
                          label: Text(
                            _delimiter != null
                                ? context.l10n.table
                                : context.l10n.preview,
                          ),
                        ),
                        ButtonSegment(
                          value: false,
                          label: Text(context.l10n.source),
                        ),
                      ],
                      selected: {_rendered},
                      onSelectionChanged: (value) =>
                          setState(() => _rendered = value.first),
                    ),
                  const Spacer(),
                  if (!file.truncated && widget.onSaveContent != null) ...[
                    if (_editing) ...[
                      TextButton(
                        key: const Key('file-edit-cancel'),
                        onPressed: _saving
                            ? null
                            : () => setState(() {
                                _editing = false;
                                _saveError = null;
                                _editor.text = file.content ?? '';
                              }),
                        child: Text(context.l10n.cancel),
                      ),
                      const SizedBox(width: 4),
                      FilledButton.icon(
                        key: const Key('file-save-button'),
                        onPressed: _saving ? null : _saveEdit,
                        icon: _saving
                            ? const SizedBox(
                                width: 14,
                                height: 14,
                                child: CircularProgressIndicator(
                                  strokeWidth: 2,
                                ),
                              )
                            : const Icon(LucideIcons.save, size: 15),
                        label: Text(context.l10n.save),
                      ),
                    ] else
                      OutlinedButton.icon(
                        key: const Key('file-edit-toggle'),
                        onPressed: () => setState(() {
                          _editor.text = file.content ?? '';
                          _editing = true;
                          _saveError = null;
                        }),
                        icon: const Icon(LucideIcons.pencil, size: 14),
                        label: Text(context.l10n.edit),
                      ),
                    const SizedBox(width: 6),
                  ],
                  BayaCopyButton(key: const Key('code-copy'), text: text),
                ],
              ),
            ),
          ),
          if (_saveError != null)
            SliverPadding(
              padding: const EdgeInsets.fromLTRB(14, 0, 14, 8),
              sliver: SliverToBoxAdapter(
                child: Text(
                  _saveError!,
                  style: context.typo.sansBody.copyWith(
                    color: context.colors.error,
                    fontSize: BayaType.caption,
                  ),
                ),
              ),
            ),
          if (_editing)
            SliverPadding(
              padding: const EdgeInsets.symmetric(horizontal: 14),
              sliver: SliverToBoxAdapter(
                child: Container(
                  padding: const EdgeInsets.all(12),
                  decoration: BoxDecoration(
                    color: context.colors.codeBg,
                    borderRadius: BorderRadius.circular(BayaRadius.md),
                    border: Border.all(color: context.colors.accent),
                  ),
                  child: TextField(
                    key: const Key('file-editor'),
                    controller: _editor,
                    maxLines: null,
                    minLines: 14,
                    keyboardType: TextInputType.multiline,
                    style: codeTextStyle(context)
                        .copyWith(color: context.colors.text),
                    decoration: const InputDecoration(
                      border: InputBorder.none,
                      enabledBorder: InputBorder.none,
                      focusedBorder: InputBorder.none,
                      isDense: true,
                    ),
                  ),
                ),
              ),
            )
          else if (_delimiter != null && _rendered)
            SliverPadding(
              padding: const EdgeInsets.symmetric(horizontal: 14),
              sliver: SliverToBoxAdapter(
                child: DelimitedTable(
                  key: const ValueKey('session-file-table'),
                  text: text,
                  delimiter: _delimiter!,
                ),
              ),
            )
          else if (_isMarkdown && _rendered)
            SliverPadding(
              padding: const EdgeInsets.symmetric(horizontal: 14),
              sliver: SliverToBoxAdapter(
                child: AgentMarkdown(text, selectable: true),
              ),
            )
          else
            SliverPadding(
              padding: const EdgeInsets.symmetric(horizontal: 14),
              sliver: _CodeLines(
                key: const ValueKey('session-file-content'),
                code: text,
                language: CodeHighlighter.languageForPath(file.name),
                highlightLine: widget.highlightLine,
              ),
            ),
        ],
        if (file.truncated && !file.binary)
          SliverPadding(
            padding: const EdgeInsets.fromLTRB(14, 10, 14, 0),
            sliver: SliverToBoxAdapter(
              child: Text(
                context.l10n.first256Kb,
                style: context.typo.sansBody.copyWith(
                  color: context.colors.warning,
                  fontSize: BayaType.caption,
                ),
              ),
            ),
          ),
        const SliverToBoxAdapter(child: SizedBox(height: 28)),
      ],
    );
  }
}

class _FileHeader extends StatelessWidget {
  const _FileHeader({required this.file});
  final SessionFileContent file;

  @override
  Widget build(BuildContext context) {
    return BayaSurface(
      role: BayaSurfaceRole.content,
      radius: 18,
      elevated: false,
      padding: const EdgeInsets.fromLTRB(14, 12, 14, 12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(
                _fileIcon(file.name),
                size: 20,
                color: context.colors.highlight,
              ),
              const SizedBox(width: 9),
              Expanded(
                child: Text(
                  file.path,
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: context.typo.monoSmall,
                ),
              ),
            ],
          ),
          const SizedBox(height: 8),
          Wrap(
            spacing: 7,
            runSpacing: 7,
            children: [
              _MetadataChip(label: formatBytes(file.size)),
              if (file.modifiedAt case final modified?)
                _MetadataChip(label: _formatDate(modified)),
              if (file.truncated)
                _MetadataChip(label: context.l10n.previewTruncated),
            ],
          ),
        ],
      ),
    );
  }
}

/// A file's lines, numbered and wrapped, built only as they scroll into view
/// so a large file opens at once; colour arrives from a background isolate.
class _CodeLines extends StatefulWidget {
  const _CodeLines({
    super.key,
    required this.code,
    required this.language,
    this.highlightLine,
  });

  final String code;
  final String? language;
  final int? highlightLine;

  @override
  State<_CodeLines> createState() => _CodeLinesState();
}

class _CodeLinesState extends State<_CodeLines> {
  late List<List<Token>> _lines = _plain();

  List<List<Token>> _plain() => [
    for (final line in widget.code.split('\n')) [(line, null)],
  ];

  @override
  void initState() {
    super.initState();
    final language = CodeHighlighter.resolve(widget.language);
    if (language == null) return;
    final cached = CodeHighlighter.cachedTokens(widget.code, language);
    if (cached != null) {
      _lines = tokenLines(cached);
      return;
    }
    unawaited(
      CodeHighlighter.tokensLater(widget.code, language).then((tokens) {
        if (mounted) setState(() => _lines = tokenLines(tokens));
      }),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final style = codeTextStyle(context, size: 12).copyWith(color: colors.text);
    final numberStyle = style.copyWith(
      color: colors.muted.withValues(alpha: .7),
    );
    final brightness = Theme.of(context).brightness;
    final gutter = '${_lines.length}'.length * 7.5 + 8;
    return DecoratedSliver(
      decoration: BoxDecoration(
        color: colors.codeBg,
        borderRadius: BorderRadius.circular(BayaRadius.md),
      ),
      sliver: SliverPadding(
        padding: const EdgeInsets.symmetric(vertical: 10),
        sliver: SliverList.builder(
          itemCount: _lines.length,
          itemBuilder: (context, index) {
            final lineNo = index + 1;
            final highlighted = widget.highlightLine == lineNo;
            return Container(
              color: highlighted
                  ? colors.accent.withValues(alpha: 0.18)
                  : Colors.transparent,
              padding: const EdgeInsets.only(right: 12),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  SizedBox(
                    width: gutter,
                    child: Text(
                      '$lineNo',
                      textAlign: TextAlign.right,
                      style: highlighted
                          ? numberStyle.copyWith(
                              color: colors.accent,
                              fontWeight: FontWeight.w700,
                            )
                          : numberStyle,
                    ),
                  ),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Text.rich(
                      CodeHighlighter.spans(_lines[index], style, brightness),
                    ),
                  ),
                ],
              ),
            );
          },
        ),
      ),
    );
  }
}

class _MetadataChip extends StatelessWidget {
  const _MetadataChip({required this.label});
  final String label;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
      decoration: BoxDecoration(
        color: context.colors.modelBadgeBg,
        borderRadius: BorderRadius.circular(BayaRadius.pill),
        border: Border.all(color: context.colors.modelBadgeBorder),
      ),
      child: Text(
        label,
        style: context.typo.sansBody.copyWith(
          color: context.colors.muted2,
          fontSize: BayaType.caption,
        ),
      ),
    );
  }
}

class _FileNotice extends StatelessWidget {
  const _FileNotice({
    required this.icon,
    required this.title,
    required this.message,
  });

  final IconData icon;
  final String title;
  final String message;

  @override
  Widget build(BuildContext context) {
    return BayaSurface(
      role: BayaSurfaceRole.content,
      radius: 18,
      elevated: false,
      padding: const EdgeInsets.all(16),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(icon, size: 22, color: context.colors.muted2),
          const SizedBox(width: 12),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  title,
                  style: context.typo.sansBody.copyWith(
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const SizedBox(height: 4),
                Text(
                  message,
                  style: context.typo.sansBody.copyWith(
                    color: context.colors.muted,
                    fontSize: BayaType.caption,
                  ),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _ErrorView extends StatelessWidget {
  const _ErrorView({required this.message, required this.onRetry});
  final String message;
  final Future<void> Function() onRetry;

  @override
  Widget build(BuildContext context) {
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(28),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(LucideIcons.folderX, size: 34, color: context.colors.error),
            const SizedBox(height: 14),
            Text(
              message,
              textAlign: TextAlign.center,
              style: context.typo.sansBody.copyWith(
                color: context.colors.muted2,
                fontSize: BayaType.footnote,
              ),
            ),
            const SizedBox(height: 16),
            BayaButton(
              onPressed: onRetry,
              icon: const Icon(LucideIcons.refreshCw, size: 18),
              label: Text(context.l10n.tryAgain),
              prominent: false,
            ),
          ],
        ),
      ),
    );
  }
}

String _baseName(String path) {
  final normalized = path.replaceAll('\\', '/').replaceAll(RegExp(r'/+$'), '');
  final index = normalized.lastIndexOf('/');
  return index < 0 ? normalized : normalized.substring(index + 1);
}

String _relativePath(String root, String path) {
  final normalizedRoot = root
      .replaceAll('\\', '/')
      .replaceAll(RegExp(r'/+$'), '');
  final normalizedPath = path.replaceAll('\\', '/');
  if (normalizedPath == normalizedRoot) return _baseName(root);
  if (normalizedPath.startsWith('$normalizedRoot/')) {
    return normalizedPath.substring(normalizedRoot.length + 1);
  }
  return normalizedPath;
}

IconData _fileIcon(String name) {
  final lower = name.toLowerCase();
  if (RegExp(r'\.(png|jpe?g|gif|webp|svg|ico)$').hasMatch(lower)) {
    return LucideIcons.image;
  }
  if (RegExp(r'\.(md|mdx|txt|rst)$').hasMatch(lower)) {
    return LucideIcons.fileText;
  }
  if (RegExp(r'\.(dart|js|ts|tsx|jsx|py|go|rs|java|kt|swift|sh|ps1)$')
      .hasMatch(lower)) {
    return LucideIcons.code;
  }
  return LucideIcons.file;
}

String _entryMetadata(SessionFileEntry entry) {
  final pieces = <String>[];
  if (entry.size case final size?) pieces.add(formatBytes(size));
  if (entry.modifiedAt case final modified?) pieces.add(_formatDate(modified));
  return pieces.isEmpty ? appL10n.file : pieces.join('  ·  ');
}

String _formatDate(DateTime value) {
  final local = value.toLocal();
  String two(int number) => number.toString().padLeft(2, '0');
  return '${local.year}-${two(local.month)}-${two(local.day)} '
      '${two(local.hour)}:${two(local.minute)}';
}

/// Workspace-wide file name (`rg --files` / `git ls-files`) and full-text code
/// search (`rg --json` / `git grep`) with direct jump to file & line.
class _WorkspaceSearchSheet extends StatefulWidget {
  const _WorkspaceSearchSheet({required this.vm, required this.onPickFile});

  final SessionFilesViewModel vm;
  final void Function(String path, String name, {int? line}) onPickFile;

  @override
  State<_WorkspaceSearchSheet> createState() => _WorkspaceSearchSheetState();
}

class _WorkspaceSearchSheetState extends State<_WorkspaceSearchSheet> {
  final _query = TextEditingController();
  int _mode = 0; // 0 = files, 1 = code grep
  Timer? _debounce;
  bool _searching = false;
  String? _error;
  List<FileSearchHit> _files = const [];
  List<FileGrepHit> _matches = const [];
  int _seq = 0;

  @override
  void initState() {
    super.initState();
    unawaited(_runSearch());
  }

  @override
  void dispose() {
    _debounce?.cancel();
    _query.dispose();
    super.dispose();
  }

  void _scheduleSearch() {
    _debounce?.cancel();
    _debounce = Timer(const Duration(milliseconds: 220), () {
      if (mounted) unawaited(_runSearch());
    });
  }

  Future<void> _runSearch() async {
    final token = ++_seq;
    final text = _query.text.trim();
    if (_mode == 1 && text.isEmpty) {
      setState(() {
        _searching = false;
        _error = null;
        _matches = const [];
      });
      return;
    }
    setState(() {
      _searching = true;
      _error = null;
    });
    try {
      if (_mode == 0) {
        final hits = await widget.vm.searchFiles(text);
        if (!mounted || token != _seq) return;
        setState(() {
          _files = hits;
          _searching = false;
        });
      } else {
        final hits = await widget.vm.grepFiles(text);
        if (!mounted || token != _seq) return;
        setState(() {
          _matches = hits;
          _searching = false;
        });
      }
    } catch (error) {
      if (!mounted || token != _seq) return;
      setState(() {
        _error = '$error';
        _searching = false;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final bottom = MediaQuery.viewInsetsOf(context).bottom;
    return Padding(
      padding: EdgeInsets.fromLTRB(16, 16, 16, 16 + bottom),
      child: SizedBox(
        height: MediaQuery.sizeOf(context).height * 0.72,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                Expanded(
                  child: SegmentedButton<int>(
                    key: const Key('workspace-search-mode'),
                    segments: [
                      ButtonSegment(value: 0, label: Text(l10n.searchFilesTab)),
                      ButtonSegment(value: 1, label: Text(l10n.searchCodeTab)),
                    ],
                    selected: {_mode},
                    onSelectionChanged: (next) {
                      setState(() => _mode = next.first);
                      unawaited(_runSearch());
                    },
                  ),
                ),
                IconButton(
                  onPressed: () => Navigator.of(context).pop(),
                  icon: const Icon(LucideIcons.x, size: 18),
                ),
              ],
            ),
            const SizedBox(height: 10),
            TextField(
              key: const Key('workspace-search-input'),
              controller: _query,
              autofocus: true,
              onChanged: (_) => _scheduleSearch(),
              onSubmitted: (_) => unawaited(_runSearch()),
              decoration: InputDecoration(
                prefixIcon: const Icon(LucideIcons.search, size: 18),
                hintText: _mode == 0
                    ? l10n.searchFilesHint
                    : l10n.searchCodeHint,
                isDense: true,
                suffixIcon: _searching
                    ? const Padding(
                        padding: EdgeInsets.all(12),
                        child: SizedBox(
                          width: 14,
                          height: 14,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        ),
                      )
                    : (_query.text.isNotEmpty
                          ? IconButton(
                              onPressed: () {
                                _query.clear();
                                unawaited(_runSearch());
                              },
                              icon: const Icon(LucideIcons.x, size: 16),
                            )
                          : null),
              ),
            ),
            const SizedBox(height: 10),
            if (_error != null)
              Padding(
                padding: const EdgeInsets.only(bottom: 8),
                child: Text(
                  _error!,
                  style: context.typo.sansBody.copyWith(
                    color: colors.error,
                    fontSize: BayaType.caption,
                  ),
                ),
              ),
            Expanded(
              child: _mode == 0
                  ? (_files.isEmpty && !_searching
                        ? Center(
                            child: Text(
                              l10n.noSearchResults,
                              style: TextStyle(color: colors.muted),
                            ),
                          )
                        : ListView.separated(
                            itemCount: _files.length,
                            separatorBuilder: (_, _) =>
                                Divider(height: 1, color: colors.border),
                            itemBuilder: (_, i) {
                              final hit = _files[i];
                              return ListTile(
                                key: ValueKey('search-file-$i'),
                                dense: true,
                                leading: Icon(
                                  _fileIcon(hit.name),
                                  size: 18,
                                  color: colors.muted2,
                                ),
                                title: Text(hit.name),
                                subtitle: Text(
                                  hit.relativePath,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: context.typo.monoSmall.copyWith(
                                    color: colors.muted,
                                    fontSize: BayaType.caption,
                                  ),
                                ),
                                onTap: () =>
                                    widget.onPickFile(hit.path, hit.name),
                              );
                            },
                          ))
                  : (_matches.isEmpty && !_searching
                        ? Center(
                            child: Text(
                              _query.text.trim().isEmpty
                                  ? l10n.searchCodeHint
                                  : l10n.noSearchResults,
                              style: TextStyle(color: colors.muted),
                            ),
                          )
                        : ListView.separated(
                            itemCount: _matches.length,
                            separatorBuilder: (_, _) =>
                                Divider(height: 1, color: colors.border),
                            itemBuilder: (_, i) {
                              final hit = _matches[i];
                              return ListTile(
                                key: ValueKey('search-grep-$i'),
                                dense: true,
                                title: Text(
                                  '${hit.relativePath}:${hit.line}',
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: context.typo.monoSmall.copyWith(
                                    fontWeight: FontWeight.w600,
                                  ),
                                ),
                                subtitle: Text(
                                  hit.text.trim(),
                                  maxLines: 2,
                                  overflow: TextOverflow.ellipsis,
                                  style: context.typo.monoSmall.copyWith(
                                    color: colors.muted2,
                                    fontSize: BayaType.caption,
                                  ),
                                ),
                                onTap: () => widget.onPickFile(
                                  hit.path,
                                  _baseName(hit.path),
                                  line: hit.line,
                                ),
                              );
                            },
                          )),
            ),
          ],
        ),
      ),
    );
  }
}
