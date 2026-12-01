import 'dart:async';

import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/code/code_view.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_notice.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:flutter/material.dart';
import 'package:gpt_markdown/custom_widgets/unordered_ordered_list.dart';
import 'package:gpt_markdown/gpt_markdown.dart';
import 'package:url_launcher/url_launcher.dart';

/// Renders the agent's Markdown reply (GFM + code) themed to the
/// app's dark/mono look. Links open in the system browser (url_launcher);
/// code blocks get a copy button. Tolerant of partial markdown so it can also
/// drive the live streaming bubble.
class AgentMarkdown extends StatefulWidget {
  const AgentMarkdown(
    this.data, {
    super.key,
    this.selectable = false,
    this.streaming = false,
    this.fontSize = 16,
    this.color,
  });

  final String data;
  final double fontSize;

  /// Prose colour; the theme's text colour when null.
  final Color? color;

  /// Wrap in a [SelectionArea] so prose/code can be selected + copied. Off for
  /// the streaming bubble (content changes every frame).
  final bool selectable;

  /// True while tokens are still arriving: closes unclosed trailing inline and
  /// fenced markers so partial syntax never flashes raw punctuation.
  final bool streaming;

  @override
  State<AgentMarkdown> createState() => _AgentMarkdownState();

  static Future<void> _openLink(BuildContext context, String url) async {
    final uri = Uri.tryParse(url);
    if (uri == null) return;
    try {
      final ok = await launchUrl(uri, mode: LaunchMode.externalApplication);
      if (ok || !context.mounted) return;
      await showBayaNotice(
        context,
        title: context.l10n.couldNotOpenLink,
        message: url,
      );
    } catch (_) {
      if (!context.mounted) return;
      await showBayaNotice(
        context,
        title: context.l10n.couldNotOpenLink,
        message: url,
      );
    }
  }
}

class _AgentMarkdownState extends State<AgentMarkdown> {
  String _cachedData = '';
  List<String> _cachedBlocks = const [];

  /// Frozen prefix of completed blocks paired with its raw prefix in
  /// [_cachedData] so streaming chunks only rescan the trailing active tail.
  List<String> _frozenBlocks = const [];
  String _frozenPrefix = '';

  List<String> _resolveBlocks(String data, bool streaming) {
    if (identical(data, _cachedData) || data == _cachedData) {
      return _cachedBlocks;
    }
    if (streaming &&
        _frozenPrefix.isNotEmpty &&
        data.startsWith(_frozenPrefix) &&
        !data.contains('\n[')) {
      final tailRaw = data.substring(_frozenPrefix.length);
      final tailBlocks = splitMarkdownBlocks(separateTables(tailRaw));
      final merged = <String>[..._frozenBlocks, ...tailBlocks];
      _cachedData = data;
      _cachedBlocks = merged;
      if (tailBlocks.length > 1) {
        final newlyFrozen = tailBlocks.sublist(0, tailBlocks.length - 1);
        final lastTail = tailBlocks.last;
        final cut = data.lastIndexOf(lastTail);
        if (cut > _frozenPrefix.length) {
          _frozenBlocks = [..._frozenBlocks, ...newlyFrozen];
          _frozenPrefix = data.substring(0, cut);
        }
      }
      return merged;
    }
    final blocks = splitMarkdownBlocks(separateTables(data));
    _cachedData = data;
    _cachedBlocks = blocks;
    if (streaming && blocks.length > 1 && !data.contains('\n[')) {
      final lastTail = blocks.last;
      final cut = data.lastIndexOf(lastTail);
      if (cut > 0) {
        _frozenBlocks = blocks.sublist(0, blocks.length - 1);
        _frozenPrefix = data.substring(0, cut);
      } else {
        _frozenBlocks = const [];
        _frozenPrefix = '';
      }
    } else {
      _frozenBlocks = const [];
      _frozenPrefix = '';
    }
    return blocks;
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final typo = context.typo;
    final base = typo.reading.copyWith(
      fontSize: widget.fontSize,
      // Room for Chinese, whose lines read best looser than Latin's.
      height: 1.65,
      letterSpacing: -0.11,
      color: widget.color,
    );
    // A calm reading rhythm: sans-serif prose, tight display headings and
    // generous line height. Heading scale stays restrained on a phone.
    final mdTheme = GptMarkdownThemeData(
      brightness: Theme.of(context).brightness,
      highlightColor: colors.selection,
      linkColor: colors.accent,
      linkHoverColor: colors.accent,
      hrLineColor: colors.border,
      hrLineThickness: .5,
      hrLinePadding: const EdgeInsets.symmetric(vertical: 16),
      autoAddDividerLineAfterH1: false,
      h1: base.copyWith(
        fontSize: 24,
        fontWeight: FontWeight.w700,
        height: 1.2,
        letterSpacing: -0.55,
      ),
      h2: base.copyWith(
        fontSize: BayaType.headline,
        fontWeight: FontWeight.w700,
        height: 1.22,
        letterSpacing: -0.4,
      ),
      h3: base.copyWith(
        fontSize: BayaType.headline,
        fontWeight: FontWeight.w600,
        height: 1.28,
        letterSpacing: -0.28,
      ),
      h4: base.copyWith(
        fontSize: BayaType.callout,
        fontWeight: FontWeight.w600,
        height: 1.32,
        letterSpacing: -0.2,
      ),
      h5: base.copyWith(
        fontSize: BayaType.body,
        fontWeight: FontWeight.w600,
        height: 1.35,
        letterSpacing: -0.15,
      ),
      h6: base.copyWith(
        fontSize: BayaType.subhead,
        fontWeight: FontWeight.w600,
        height: 1.4,
        color: colors.muted2,
      ),
    );
    final blocks = _resolveBlocks(widget.data, widget.streaming);
    final useBlocks =
        blocks.length > 1 && (widget.streaming || widget.data.length >= 1600);

    Widget body;
    if (!useBlocks) {
      body = _MarkdownPiece(
        raw: widget.data,
        streaming: widget.streaming,
        base: base,
      );
    } else {
      body = Column(
        key: const Key('agent-markdown-blocks'),
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          for (var i = 0; i < blocks.length; i++)
            Padding(
              padding: EdgeInsets.only(bottom: i < blocks.length - 1 ? 8 : 0),
              child: i < blocks.length - 1
                  ? _FrozenMarkdownBlock(
                      key: ValueKey('md-block-$i'),
                      raw: blocks[i],
                      base: base,
                      themeKey: _themeSignature(
                        colors,
                        Theme.of(context).brightness,
                      ),
                    )
                  : _MarkdownPiece(
                      key: ValueKey('md-tail-$i'),
                      raw: blocks[i],
                      streaming: widget.streaming,
                      base: base,
                    ),
            ),
        ],
      );
    }

    final themed = GptMarkdownTheme(gptThemeData: mdTheme, child: body);
    return widget.selectable ? SelectionArea(child: themed) : themed;
  }

  static int _themeSignature(AppColors colors, Brightness brightness) =>
      Object.hash(
        brightness,
        colors.text.toARGB32(),
        colors.muted2.toARGB32(),
        colors.accent.toARGB32(),
        colors.codeBg.toARGB32(),
        colors.border.toARGB32(),
      );
}

/// Renders one Markdown slice (either a completed frozen block or the active
/// streaming tail).
class _MarkdownPiece extends StatelessWidget {
  const _MarkdownPiece({
    super.key,
    required this.raw,
    required this.streaming,
    required this.base,
  });

  final String raw;
  final bool streaming;
  final TextStyle base;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final prepared = streaming ? remendStreamingMarkdown(raw) : raw;
    return GptMarkdown(
      spaceCjk(separateTables(linkLocalhost(prepared))),
      style: base,
      onLinkTap: (url, _) => AgentMarkdown._openLink(context, url),
      // A chip that takes its own room in the line, so the words around
      // it keep their spaces.
      inlineCodeBuilder: (context, code, style, codeStyle) =>
          baselineWidgetSpan(_inlineCodeChip(context, code)),
      blockQuoteBuilder: (context, content, style) =>
          _QuoteCard(edge: colors.accent, child: content),
      // GitHub's `> [!WARNING]`: the same card, titled, its edge in the
      // colour of what it says.
      alertBuilder: (context, alert) => _QuoteCard(
        edge: switch (alert.type) {
          MarkdownAlertType.note => colors.accent,
          MarkdownAlertType.tip => colors.success,
          MarkdownAlertType.important => colors.working,
          MarkdownAlertType.warning => colors.warning,
          MarkdownAlertType.caution => colors.error,
        },
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            DefaultTextStyle.merge(
              style: const TextStyle(fontWeight: FontWeight.w600),
              child: IconTheme.merge(
                data: IconThemeData(
                  size: 16,
                  color: switch (alert.type) {
                    MarkdownAlertType.note => colors.accent,
                    MarkdownAlertType.tip => colors.success,
                    MarkdownAlertType.important => colors.working,
                    MarkdownAlertType.warning => colors.warning,
                    MarkdownAlertType.caution => colors.error,
                  },
                ),
                child: alert.title,
              ),
            ),
            const SizedBox(height: 4),
            alert.content,
          ],
        ),
      ),
      // Fenced ``` blocks — dark card + copy button.
      codeBuilder: (context, name, code, closed) => Padding(
        padding: const EdgeInsets.symmetric(vertical: 8),
        // Highlight once the block freezes or streaming ends: in the active
        // streaming tail, remendStreamingMarkdown closes open fences visually,
        // so suppress highlighting until frozen to avoid per-token re-highlight.
        child: CodeBlock(
          code: code,
          language: !streaming && closed ? name : null,
          title: (!streaming && closed) || name.isEmpty ? null : name,
          foldAfter: 40,
        ),
      ),
      // The package defaults to generous list indents. A transcript
      // style keeps bullets compact and aligns their text with the prose.
      unOrderedListBuilder: (context, child, config) => UnorderedListView(
        spacing: 5,
        padding: 8,
        bulletSize: 3.5,
        bulletColor: colors.accent,
        child: child,
      ),
      orderedListBuilder: (context, no, child, config) => OrderedListView(
        no: no,
        spacing: 5,
        padding: 3,
        style: base.copyWith(
          fontSize: BayaType.subhead,
          height: 1.45,
          fontWeight: FontWeight.w600,
          color: colors.muted2,
        ),
        child: child,
      ),
      tableBuilder: (context, rows, style, config) =>
          _MarkdownTable(rows: rows, style: style),
    );
  }
}

/// Memoizes a completed Markdown block inside a [RepaintBoundary] so streaming
/// tokens appended to the tail block never re-parse or re-highlight finished
/// paragraphs, tables, or fenced code blocks.
class _FrozenMarkdownBlock extends StatefulWidget {
  const _FrozenMarkdownBlock({
    super.key,
    required this.raw,
    required this.base,
    required this.themeKey,
  });

  final String raw;
  final TextStyle base;
  final int themeKey;

  @override
  State<_FrozenMarkdownBlock> createState() => _FrozenMarkdownBlockState();
}

class _FrozenMarkdownBlockState extends State<_FrozenMarkdownBlock> {
  Widget? _cached;

  @override
  void didUpdateWidget(covariant _FrozenMarkdownBlock oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.raw != widget.raw ||
        oldWidget.base != widget.base ||
        oldWidget.themeKey != widget.themeKey) {
      _cached = null;
    }
  }

  @override
  Widget build(BuildContext context) {
    return _cached ??= RepaintBoundary(
      child: _MarkdownPiece(
        raw: widget.raw,
        streaming: false,
        base: widget.base,
      ),
    );
  }
}

final _refLinkDef = RegExp(r'^\s{0,3}\[[^\]]+\]:\s+\S', multiLine: true);

/// Splits [markdown] into independent top-level blocks (paragraphs, fenced
/// code blocks, tables, headings, lists, blockquotes) so completed prefix
/// blocks can be memoized while only the trailing block updates during
/// streaming.
///
/// Falls back to a single block if the document defines reference-style links
/// (`[id]: https://...`) whose targets must stay visible across blocks.
@visibleForTesting
List<String> splitMarkdownBlocks(String markdown) {
  if (markdown.isEmpty) return const [''];
  if (_refLinkDef.hasMatch(markdown)) return [markdown];

  final lines = markdown.split('\n');
  final blocks = <String>[];
  final current = <String>[];
  String? openFence;

  void flush() {
    if (current.isEmpty) return;
    final text = current.join('\n').trim();
    if (text.isNotEmpty) blocks.add(text);
    current.clear();
  }

  for (var i = 0; i < lines.length; i++) {
    final line = lines[i];
    final fenceMatch = _fenceOpen.firstMatch(line);
    if (fenceMatch != null) {
      final token = fenceMatch.group(1)!;
      if (openFence == null) {
        // Isolate a new fenced block from any preceding prose.
        flush();
        openFence = token;
        current.add(line);
        continue;
      } else if (token[0] == openFence[0] &&
          token.length >= openFence.length &&
          line.trim().length == token.length) {
        current.add(line);
        openFence = null;
        flush();
        continue;
      }
    }

    if (openFence != null) {
      current.add(line);
      continue;
    }

    if (line.trim().isEmpty) {
      // Keep indented loose-list continuations attached to their list item.
      String? nextNonEmpty;
      for (var j = i + 1; j < lines.length; j++) {
        if (lines[j].trim().isNotEmpty) {
          nextNonEmpty = lines[j];
          break;
        }
      }
      if (current.isNotEmpty &&
          nextNonEmpty != null &&
          RegExp(r'^ {2,}\S').hasMatch(nextNonEmpty)) {
        current.add(line);
      } else {
        flush();
      }
      continue;
    }

    current.add(line);
  }
  flush();

  return blocks.isEmpty ? [markdown] : blocks;
}

final _bareLocal = RegExp(
  r'(^|\s|(?<!\])\()(https?://(?:localhost|\[::1\])(?::\d+)?(?:[/?#][^\s<>`]*)?)',
  multiLine: true,
);

/// GFM links bare URLs only on a domain with a dot, so the agent's
/// `http://localhost:5173` would stay text: put it in `<>`, outside code.
@visibleForTesting
String linkLocalhost(String markdown) {
  if (!markdown.contains('://localhost') && !markdown.contains('://[::1]')) {
    return markdown;
  }
  final out = StringBuffer();
  var fence = false;
  for (final (i, line) in markdown.split('\n').indexed) {
    if (i > 0) out.write('\n');
    if (RegExp(r'^\s{0,3}(```|~~~)').hasMatch(line)) fence = !fence;
    if (fence || line.startsWith('    ')) {
      out.write(line);
      continue;
    }
    // Odd parts sit between backticks: code, left alone.
    for (final (j, part) in line.split('`').indexed) {
      if (j > 0) out.write('`');
      out.write(
        j.isOdd
            ? part
            : part.replaceAllMapped(_bareLocal, (m) {
                var url = m[2]!;
                // Sentence punctuation after a URL is not part of it.
                final tail = RegExp(r'[.,;:!?)]+$').firstMatch(url)?[0] ?? '';
                url = url.substring(0, url.length - tail.length);
                return '${m[1]}<$url>$tail';
              }),
      );
    }
  }
  return out.toString();
}

/// A quote: a quiet card with an edge in [edge], as the transcript's other
/// surfaces.
class _QuoteCard extends StatelessWidget {
  const _QuoteCard({required this.edge, required this.child});

  final Color edge;
  final Widget child;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 8),
    child: BayaSurface(
      role: BayaSurfaceRole.content,
      radius: 13,
      elevated: false,
      emphasized: true,
      child: Container(
        width: double.infinity,
        padding: const EdgeInsets.fromLTRB(13, 10, 13, 10),
        decoration: BoxDecoration(
          border: Border(
            left: BorderSide(color: edge.withValues(alpha: 0.55), width: 2.5),
          ),
        ),
        child: child,
      ),
    ),
  );
}

Widget _inlineCodeChip(BuildContext context, String code) {
  final colors = context.colors;
  final typo = context.typo;
  return DecoratedBox(
    decoration: BoxDecoration(
      color: colors.selection,
      borderRadius: BorderRadius.circular(BayaRadius.xs),
    ),
    child: Padding(
      padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1.5),
      child: Text(
        code,
        style: typo.mono.copyWith(
          fontSize: BayaType.caption,
          height: 1.35,
          color: colors.accent,
          letterSpacing: -0.1,
        ),
      ),
    ),
  );
}

class _MarkdownTable extends StatelessWidget {
  const _MarkdownTable({required this.rows, required this.style});

  final List<CustomTableRow> rows;
  final TextStyle style;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final columns = rows.isEmpty ? 0 : rows.first.fields.length;
    if (columns == 0) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 10),
      child: SizedBox(
        width: double.infinity,
        child: BayaSurface(
          role: BayaSurfaceRole.content,
          radius: 14,
          elevated: false,
          child: LayoutBuilder(
            builder: (context, constraints) => _SideScroll(
              child: ConstrainedBox(
                constraints: BoxConstraints(
                  minWidth: constraints.hasBoundedWidth
                      ? constraints.maxWidth
                      : 0,
                ),
                child: Table(
                  defaultColumnWidth: const IntrinsicColumnWidth(),
                  border: TableBorder(
                    horizontalInside: BorderSide(
                      color: colors.border,
                      width: 0.5,
                    ),
                  ),
                  children: [
                    for (final row in rows)
                      TableRow(
                        decoration: BoxDecoration(
                          color: row.isHeader
                              ? colors.codeBg.withValues(alpha: 0.52)
                              : null,
                        ),
                        children: [
                          // A long cell wraps inside a column of at most
                          // 300 instead of stretching the whole table.
                          for (final field in row.fields)
                            Container(
                              constraints: const BoxConstraints(maxWidth: 300),
                              padding: const EdgeInsets.symmetric(
                                horizontal: 12,
                                vertical: 10,
                              ),
                              // Each cell keeps its own Markdown: code,
                              // bold, links.
                              child: GptMarkdown(
                                field.data.trim(),
                                textAlign: field.alignment,
                                onLinkTap: (url, _) =>
                                    AgentMarkdown._openLink(context, url),
                                inlineCodeBuilder:
                                    (context, code, style, codeStyle) =>
                                        baselineWidgetSpan(
                                          _inlineCodeChip(context, code),
                                        ),
                                style: style.copyWith(
                                  fontSize: BayaType.footnote,
                                  height: 1.4,
                                  fontWeight: row.isHeader
                                      ? FontWeight.w600
                                      : FontWeight.w400,
                                  color: row.isHeader
                                      ? colors.text
                                      : colors.muted2,
                                ),
                              ),
                            ),
                        ],
                      ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

final _tableDivider = RegExp(r'^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)+\|?\s*$');
final _fence = RegExp(r'^\s*(```|~~~)');

/// Agents often write a table straight under a line of text, or text
/// straight under a table. Markdown needs a blank line there, so one is
/// put in (never inside a code block).
String separateTables(String markdown) {
  if (!markdown.contains('|')) return markdown;
  final lines = markdown.split('\n');
  final out = <String>[];
  var inFence = false;
  var inTable = false;
  for (var i = 0; i < lines.length; i++) {
    final line = lines[i];
    if (_fence.hasMatch(line)) inFence = !inFence;
    if (inFence) {
      inTable = false;
      out.add(line);
      continue;
    }
    final startsTable =
        line.contains('|') &&
        i + 1 < lines.length &&
        _tableDivider.hasMatch(lines[i + 1]);
    if (startsTable && !inTable) {
      if (out.isNotEmpty && out.last.trim().isNotEmpty) out.add('');
      inTable = true;
    } else if (inTable && !line.contains('|')) {
      if (line.trim().isNotEmpty) out.add('');
      inTable = false;
    }
    out.add(line);
  }
  return out.join('\n');
}

final _cjkThenLatin = RegExp('([㐀-䶿一-鿿豈-﫿])([A-Za-z0-9])');
final _latinThenCjk = RegExp('([A-Za-z0-9%])([㐀-䶿一-鿿豈-﫿])');
final _protectedUrl = RegExp(
  r'\]\([^)\s]+\)|<https?://[^>]+>|https?://[^\s)\]>]+',
);

String _spaceProse(String segment) {
  final out = StringBuffer();
  var cursor = 0;
  for (final match in _protectedUrl.allMatches(segment)) {
    if (match.start > cursor) {
      out.write(
        segment
            .substring(cursor, match.start)
            .replaceAllMapped(_cjkThenLatin, (m) => '${m[1]} ${m[2]}')
            .replaceAllMapped(_latinThenCjk, (m) => '${m[1]} ${m[2]}'),
      );
    }
    out.write(match.group(0));
    cursor = match.end;
  }
  if (cursor < segment.length) {
    out.write(
      segment
          .substring(cursor)
          .replaceAllMapped(_cjkThenLatin, (m) => '${m[1]} ${m[2]}')
          .replaceAllMapped(_latinThenCjk, (m) => '${m[1]} ${m[2]}'),
    );
  }
  return out.toString();
}

/// A quarter-em space (U+2005) between Chinese and Latin letters or
/// digits, as Chinese typesetting asks (W3C clreq) and CSS `text-autospace`
/// does on the web. Never inside code, URLs, nor where a space already is.
String spaceCjk(String markdown) {
  if (!RegExp('[㐀-鿿]').hasMatch(markdown)) return markdown;
  final out = StringBuffer();
  var inFence = false;
  final lines = markdown.split('\n');
  for (var i = 0; i < lines.length; i++) {
    final line = lines[i];
    if (_fence.hasMatch(line)) inFence = !inFence;
    if (inFence || _fence.hasMatch(line)) {
      out.write(line);
    } else {
      // Odd pieces between backticks are inline code: left alone.
      final pieces = line.split('`');
      for (var j = 0; j < pieces.length; j++) {
        if (j > 0) out.write('`');
        out.write(j.isOdd ? pieces[j] : _spaceProse(pieces[j]));
      }
    }
    if (i < lines.length - 1) out.write('\n');
  }
  return out.toString();
}

final _fenceOpen = RegExp(r'^\s*(`{3,}|~{3,})');

/// Closes unclosed trailing Markdown delimiters during live streaming so
/// partial bold, italic, strikethrough, inline code, links, or fenced blocks
/// render cleanly instead of flashing raw markers.
String remendStreamingMarkdown(String markdown) {
  if (markdown.isEmpty) return markdown;
  final lines = markdown.split('\n');
  String? openFence;
  var lastBlockBreak = 0;
  var offset = 0;
  for (var i = 0; i < lines.length; i++) {
    final line = lines[i];
    final m = _fenceOpen.firstMatch(line);
    if (m != null) {
      final token = m.group(1)!;
      if (openFence == null) {
        openFence = token;
      } else if (token[0] == openFence[0] &&
          token.length >= openFence.length &&
          line.trim().length == token.length) {
        openFence = null;
        lastBlockBreak = offset + line.length + 1;
      }
    } else if (openFence == null && line.trim().isEmpty) {
      lastBlockBreak = offset + line.length + 1;
    }
    offset += line.length + 1;
  }

  if (openFence != null) {
    final suffix = markdown.endsWith('\n') ? openFence : '\n$openFence';
    return '$markdown$suffix';
  }

  final tailStart = lastBlockBreak.clamp(0, markdown.length);
  final tail = markdown.substring(tailStart);
  if (tail.isEmpty) return markdown;

  // Scan the trailing paragraph for unclosed inline tokens.
  var inCode = false;
  var bold = false;
  var strike = false;
  var italic = false;
  for (var i = 0; i < tail.length; i++) {
    final ch = tail[i];
    if (ch == r'\' && i + 1 < tail.length) {
      i++;
      continue;
    }
    if (ch == '`') {
      inCode = !inCode;
      continue;
    }
    if (inCode) continue;
    if (ch == '*' && i + 1 < tail.length && tail[i + 1] == '*') {
      bold = !bold;
      i++;
      continue;
    }
    if (ch == '~' && i + 1 < tail.length && tail[i + 1] == '~') {
      strike = !strike;
      i++;
      continue;
    }
    if (ch == '*') {
      // Ignore unordered list markers (`* item`) at line start.
      final atLineStart = i == 0 || tail[i - 1] == '\n';
      final followedBySpace = i + 1 < tail.length && tail[i + 1] == ' ';
      if (atLineStart && followedBySpace) continue;
      italic = !italic;
    }
  }

  final buf = StringBuffer(markdown);
  if (inCode) {
    buf.write('`');
  } else {
    // Incomplete trailing markdown link: `[label](https://...`
    if (RegExp(r'\[[^\]\n]+\]\([^\s)\n]*$').hasMatch(tail)) {
      buf.write(')');
    }
    if (italic) buf.write('*');
    if (strike) buf.write('~~');
    if (bold) buf.write('**');
  }
  return buf.toString();
}

/// A table wider than the screen scrolls sideways; its edge fades while
/// more of it is off to that side, so it reads as scrollable.
class _SideScroll extends StatefulWidget {
  const _SideScroll({required this.child});

  final Widget child;

  @override
  State<_SideScroll> createState() => _SideScrollState();
}

class _SideScrollState extends State<_SideScroll> {
  final _controller = ScrollController();
  bool _before = false;
  bool _after = false;

  @override
  void initState() {
    super.initState();
    _controller.addListener(_update);
    WidgetsBinding.instance.addPostFrameCallback((_) => _update());
  }

  void _update() {
    if (!mounted || !_controller.hasClients) return;
    final p = _controller.position;
    final before = p.pixels > p.minScrollExtent + 1;
    final after = p.pixels < p.maxScrollExtent - 1;
    if (before != _before || after != _after) {
      setState(() {
        _before = before;
        _after = after;
      });
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final scroll = NotificationListener<ScrollMetricsNotification>(
      onNotification: (_) {
        _update();
        return false;
      },
      child: SingleChildScrollView(
        controller: _controller,
        scrollDirection: Axis.horizontal,
        child: widget.child,
      ),
    );
    if (!_before && !_after) return scroll;
    return ShaderMask(
      blendMode: BlendMode.dstIn,
      shaderCallback: (bounds) => LinearGradient(
        colors: [
          _before ? Colors.transparent : Colors.black,
          Colors.black,
          Colors.black,
          _after ? Colors.transparent : Colors.black,
        ],
        stops: const [0, .06, .9, 1],
      ).createShader(bounds),
      child: scroll,
    );
  }
}
