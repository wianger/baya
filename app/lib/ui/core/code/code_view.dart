import 'dart:async';

import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/code/highlighter.dart';
import 'package:app/ui/core/code/line_diff.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/copy_button.dart';
import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Highlighted code with an optional title bar, line numbers and a fold for
/// long text. Scrolls sideways rather than wrapping, as editors do.
class CodeBlock extends StatefulWidget {
  const CodeBlock({
    super.key,
    required this.code,
    this.language,
    this.title,
    this.lineNumbers = false,
    this.firstLine = 1,
    this.foldAfter,
    this.header = true,
    this.bare = false,
  });

  final String code;

  /// Without its own background and border, inside another block.
  final bool bare;

  /// A fence name or registered language; unknown ones show plain.
  final String? language;

  /// Shown in the title bar instead of the language (a file name, say).
  final String? title;
  final bool lineNumbers;
  final int firstLine;

  /// Lines shown before "Show all"; null shows everything.
  final int? foldAfter;
  final bool header;

  @override
  State<CodeBlock> createState() => _CodeBlockState();
}

class _CodeBlockState extends State<CodeBlock> {
  bool _unfolded = false;
  bool _wrap = false;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final code = widget.code.endsWith('\n')
        ? widget.code.substring(0, widget.code.length - 1)
        : widget.code;
    final lines = '\n'.allMatches(code).length + 1;
    final fold = widget.foldAfter;
    final folded = !_unfolded && fold != null && lines > fold + 2;
    final shown = folded ? code.split('\n').take(fold).join('\n') : code;
    final style = codeTextStyle(context).copyWith(color: colors.text);
    final label =
        widget.title ??
        (widget.language?.isNotEmpty == true ? widget.language! : null);
    final bodyPadding = EdgeInsets.fromLTRB(
      widget.lineNumbers && !_wrap ? 8 : 12,
      widget.header ? 2 : 10,
      14,
      folded ? 4 : 12,
    );
    return Container(
      width: double.infinity,
      decoration: widget.bare
          ? null
          : BoxDecoration(
              color: colors.codeBg,
              borderRadius: BorderRadius.circular(BayaRadius.md),
              border: Border.all(color: colors.border),
            ),
      clipBehavior: widget.bare ? Clip.none : Clip.antiAlias,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          if (widget.header)
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 4, 4, 0),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      label ?? '',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.typo.monoSmall.copyWith(
                        fontSize: BayaType.caption,
                        color: colors.muted,
                      ),
                    ),
                  ),
                  IconButton(
                    key: const Key('code-wrap-toggle'),
                    tooltip: _wrap
                        ? context.l10n.unwrapLines
                        : context.l10n.wrapLines,
                    onPressed: () => setState(() => _wrap = !_wrap),
                    visualDensity: VisualDensity.compact,
                    iconSize: 16,
                    color: _wrap ? colors.accent : colors.muted,
                    icon: const Icon(LucideIcons.wrapText),
                  ),
                  BayaCopyButton(
                    key: const Key('code-copy'),
                    text: widget.code,
                  ),
                ],
              ),
            ),
          if (_wrap)
            Padding(
              padding: bodyPadding,
              child: HighlightedCode(
                code: shown,
                language: widget.language,
                style: style,
              ),
            )
          else
            SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              padding: bodyPadding,
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (widget.lineNumbers)
                    Padding(
                      padding: const EdgeInsets.only(right: 12),
                      child: Text(
                        [
                          for (
                            var i = 0;
                            i < '\n'.allMatches(shown).length + 1;
                            i++
                          )
                            '${widget.firstLine + i}',
                        ].join('\n'),
                        textAlign: TextAlign.right,
                        style: style.copyWith(
                          color: colors.muted.withValues(alpha: .7),
                        ),
                      ),
                    ),
                  HighlightedCode(
                    code: shown,
                    language: widget.language,
                    style: style,
                  ),
                ],
              ),
            ),
          if (folded)
            InkWell(
              onTap: () => setState(() => _unfolded = true),
              child: Padding(
                padding: const EdgeInsets.fromLTRB(12, 6, 12, 10),
                child: Text(
                  context.l10n.showAllLines(lines),
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.caption,
                    color: colors.muted2,
                    fontWeight: FontWeight.w500,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// One file's change: its path and line counts, then the changed lines with
/// their numbers, highlighted in the file's language. Large diffs compute off
/// the UI thread via [lineDiffAsync].
class DiffView extends StatefulWidget {
  const DiffView({
    super.key,
    required this.path,
    required this.oldText,
    required this.newText,
    this.firstLine = 1,
  });

  final String path;
  final String? oldText;
  final String newText;
  final int firstLine;

  @override
  State<DiffView> createState() => _DiffViewState();
}

class _DiffViewState extends State<DiffView> {
  static const int _inlineDiffChars = 12000;

  List<DiffHunk>? _hunks;
  int _generation = 0;

  @override
  void initState() {
    super.initState();
    _compute();
  }

  @override
  void didUpdateWidget(covariant DiffView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.oldText != widget.oldText ||
        oldWidget.newText != widget.newText ||
        oldWidget.firstLine != widget.firstLine) {
      _compute();
    }
  }

  void _compute() {
    final totalChars = (widget.oldText?.length ?? 0) + widget.newText.length;
    if (totalChars <= _inlineDiffChars) {
      _generation++;
      _hunks = lineDiff(
        widget.oldText,
        widget.newText,
        firstLine: widget.firstLine,
      );
      return;
    }
    final gen = ++_generation;
    unawaited(
      lineDiffAsync(
        widget.oldText,
        widget.newText,
        firstLine: widget.firstLine,
      ).then((computed) {
        if (!mounted || gen != _generation) return;
        setState(() => _hunks = computed);
      }),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final hunks = _hunks;
    final stats = hunks == null ? (added: 0, removed: 0) : diffStats(hunks);
    final language = CodeHighlighter.languageForPath(widget.path);
    return Container(
      width: double.infinity,
      decoration: BoxDecoration(
        color: colors.codeBg,
        borderRadius: BorderRadius.circular(BayaRadius.md),
        border: Border.all(color: colors.border),
      ),
      clipBehavior: Clip.antiAlias,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 4, 4, 2),
            child: Row(
              children: [
                Icon(LucideIcons.fileCode, size: 14, color: colors.muted),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    widget.path,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.typo.monoSmall.copyWith(
                      fontSize: BayaType.caption,
                      color: colors.muted2,
                    ),
                  ),
                ),
                Text(
                  '+${stats.added} ',
                  style: context.typo.monoSmall.copyWith(
                    fontSize: BayaType.caption,
                    color: colors.success,
                  ),
                ),
                Text(
                  '−${stats.removed}',
                  style: context.typo.monoSmall.copyWith(
                    fontSize: BayaType.caption,
                    color: colors.error,
                  ),
                ),
                BayaCopyButton(text: widget.newText),
              ],
            ),
          ),
          Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: hunks == null
                ? const Padding(
                    padding: EdgeInsets.all(16),
                    child: Center(
                      child: SizedBox.square(
                        dimension: 18,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      ),
                    ),
                  )
                : HunkLines(hunks: hunks, language: language),
          ),
        ],
      ),
    );
  }
}

/// Diff hunks as numbered lines, added and removed ones tinted, highlighted
/// in [language]; separate hunks are divided by a gap. Large uncached hunks
/// highlight asynchronously off the UI thread.
class HunkLines extends StatefulWidget {
  const HunkLines({super.key, required this.hunks, required this.language});

  final List<DiffHunk> hunks;
  final String? language;

  @override
  State<HunkLines> createState() => _HunkLinesState();
}

class _HunkLinesState extends State<HunkLines> {
  final Map<int, List<List<Token>>> _asyncTokens = {};
  int _generation = 0;

  @override
  void initState() {
    super.initState();
    _primeHighlights();
  }

  @override
  void didUpdateWidget(covariant HunkLines oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(oldWidget.hunks, widget.hunks) ||
        oldWidget.language != widget.language) {
      _asyncTokens.clear();
      _primeHighlights();
    }
  }

  void _primeHighlights() {
    final resolvedLang = CodeHighlighter.resolve(widget.language);
    if (resolvedLang == null) return;
    final gen = ++_generation;
    for (var h = 0; h < widget.hunks.length; h++) {
      final joined = widget.hunks[h].map((l) => l.text).join('\n');
      if (joined.length > CodeHighlighter.maxLength) continue;
      final cached = CodeHighlighter.cachedTokens(joined, resolvedLang);
      if (cached != null) {
        _asyncTokens[h] = tokenLines(cached);
        continue;
      }
      final idx = h;
      unawaited(
        CodeHighlighter.tokensLater(joined, resolvedLang).then((tokens) {
          if (!mounted || gen != _generation) return;
          setState(() => _asyncTokens[idx] = tokenLines(tokens));
        }),
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final style = codeTextStyle(context, size: 12).copyWith(color: colors.text);
    final numberStyle = style.copyWith(
      color: colors.muted.withValues(alpha: .75),
    );
    var widest = 1;
    for (final hunk in widget.hunks) {
      for (final line in hunk) {
        final n = line.newNumber ?? line.oldNumber ?? 0;
        if (n > widest) widest = n;
      }
    }
    final scale = MediaQuery.textScalerOf(context).scale(14) / 14;
    final width = ('$widest'.length * 7.6 + 4) * scale;
    final signWidth = 18.0 * scale;
    final brightness = Theme.of(context).brightness;
    final resolvedLang = CodeHighlighter.resolve(widget.language);
    final rows = <Widget>[];
    for (var h = 0; h < widget.hunks.length; h++) {
      if (h > 0) {
        rows.add(
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 2),
            child: Text('  ⋯', style: numberStyle),
          ),
        );
      }
      final hunk = widget.hunks[h];
      // Highlight small or cached hunks synchronously; large uncached hunks
      // paint plain immediately and fill in when _primeHighlights completes.
      var hunkTokens = _asyncTokens[h];
      if (hunkTokens == null && resolvedLang != null) {
        final joined = hunk.map((l) => l.text).join('\n');
        if (joined.length <= CodeHighlighter.maxLength) {
          final cached = CodeHighlighter.cachedTokens(joined, resolvedLang);
          if (cached != null) {
            hunkTokens = tokenLines(cached);
          }
        }
      }
      for (var i = 0; i < hunk.length; i++) {
        final line = hunk[i];
        final (tint, sign) = switch (line.kind) {
          DiffKind.added => (colors.success.withValues(alpha: .13), '+'),
          DiffKind.removed => (colors.error.withValues(alpha: .13), '−'),
          DiffKind.context => (Colors.transparent, ' '),
        };
        final baseSpan = hunkTokens != null && i < hunkTokens.length
            ? CodeHighlighter.spans(hunkTokens[i], style, brightness)
            : TextSpan(text: line.text, style: style);
        final span = line.spans != null && line.spans!.isNotEmpty
            ? _applyWordSpans(
                baseSpan,
                line.spans!,
                line.kind == DiffKind.added
                    ? colors.success.withValues(alpha: .32)
                    : colors.error.withValues(alpha: .32),
              )
            : baseSpan;
        rows.add(
          ColoredBox(
            color: tint,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                SizedBox(
                  width: width,
                  child: Text(
                    '${line.newNumber ?? line.oldNumber}',
                    textAlign: TextAlign.right,
                    style: numberStyle,
                  ),
                ),
                SizedBox(
                  width: signWidth,
                  child: Text(
                    sign,
                    textAlign: TextAlign.center,
                    style: style.copyWith(
                      color: switch (line.kind) {
                        DiffKind.added => colors.success,
                        DiffKind.removed => colors.error,
                        DiffKind.context => colors.muted,
                      },
                    ),
                  ),
                ),
                Text.rich(span),
                const SizedBox(width: 14),
              ],
            ),
          ),
        );
      }
    }
    return LayoutBuilder(
      builder: (context, constraints) => SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        child: ConstrainedBox(
          constraints: BoxConstraints(minWidth: constraints.maxWidth),
          child: IntrinsicWidth(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: rows,
            ),
          ),
        ),
      ),
    );
  }
}

/// Overlays intra-line diff highlight backgrounds onto an existing syntax-
/// highlighted [TextSpan] without losing token foreground colors.
TextSpan _applyWordSpans(
  TextSpan root,
  List<(int, int)> ranges,
  Color highlight,
) {
  final pieces = <(String, TextStyle?)>[];
  void collect(InlineSpan span, TextStyle? inherited) {
    if (span is! TextSpan) return;
    final merged = inherited == null ? span.style : inherited.merge(span.style);
    if (span.text != null && span.text!.isNotEmpty) {
      pieces.add((span.text!, merged));
    }
    if (span.children != null) {
      for (final child in span.children!) {
        collect(child, merged);
      }
    }
  }

  collect(root, null);
  final out = <TextSpan>[];
  var offset = 0;
  for (final (text, pieceStyle) in pieces) {
    final pieceEnd = offset + text.length;
    var cursor = offset;
    for (final (start, end) in ranges) {
      if (end <= cursor) continue;
      if (start >= pieceEnd) break;
      final s = start < cursor ? cursor : start;
      final e = end > pieceEnd ? pieceEnd : end;
      if (s > cursor) {
        out.add(
          TextSpan(
            text: text.substring(cursor - offset, s - offset),
            style: pieceStyle,
          ),
        );
      }
      out.add(
        TextSpan(
          text: text.substring(s - offset, e - offset),
          style: (pieceStyle ?? const TextStyle()).copyWith(
            backgroundColor: highlight,
          ),
        ),
      );
      cursor = e;
    }
    if (cursor < pieceEnd) {
      out.add(
        TextSpan(text: text.substring(cursor - offset), style: pieceStyle),
      );
    }
    offset = pieceEnd;
  }
  return TextSpan(style: root.style, children: out);
}

/// Selectable code in colour. Long code shows plain for the moment it takes a
/// background isolate to colour it; results are cached.
class HighlightedCode extends StatefulWidget {
  const HighlightedCode({
    super.key,
    required this.code,
    required this.language,
    required this.style,
  });

  final String code;
  final String? language;
  final TextStyle style;

  @override
  State<HighlightedCode> createState() => _HighlightedCodeState();
}

class _HighlightedCodeState extends State<HighlightedCode> {
  List<Token>? _tokens;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void didUpdateWidget(HighlightedCode old) {
    super.didUpdateWidget(old);
    if (old.code != widget.code || old.language != widget.language) _load();
  }

  void _load() {
    final language = CodeHighlighter.resolve(widget.language);
    _tokens = CodeHighlighter.cachedTokens(widget.code, language);
    if (_tokens != null || language == null) return;
    final code = widget.code;
    unawaited(
      CodeHighlighter.tokensLater(code, language).then((tokens) {
        if (mounted && widget.code == code) setState(() => _tokens = tokens);
      }),
    );
  }

  @override
  Widget build(BuildContext context) {
    final tokens = _tokens;
    return SelectableText.rich(
      tokens == null
          ? TextSpan(text: widget.code, style: widget.style)
          : CodeHighlighter.spans(
              tokens,
              widget.style,
              Theme.of(context).brightness,
            ),
    );
  }
}

/// [tokens] cut into lines, each line its own runs.
List<List<Token>> tokenLines(List<Token> tokens) {
  final lines = <List<Token>>[[]];
  for (final (text, scope) in tokens) {
    final parts = text.split('\n');
    for (var i = 0; i < parts.length; i++) {
      if (i > 0) lines.add([]);
      if (parts[i].isNotEmpty) lines.last.add((parts[i], scope));
    }
  }
  return lines;
}
