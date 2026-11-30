/// When an agent in a herdr pane stops for an answer (a permission, a
/// choice), its question is shown above the composer as its TUI asks it,
/// with the keys that answer it: no trip to the terminal for a yes.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:app/ui/terminals/ghostty_view.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Matches CSI sequences and both BEL- and ST-terminated OSC sequences.
final _ansi = RegExp(
  r'\x1B\[[0-9;?]*[ -/]*[@-~]|\x1B\][^\x07\x1B]*(?:\x07|\x1B\\)',
);

/// A TUI's frame: borders and rules around what it asks.
final _frame = RegExp(
  r'^[\s│┃║|╭╮╰╯┌┐└┘├┤┬┴┼─━═╌╍┄┅]+|[\s│┃║|╭╮╰╯┌┐└┘├┤─━═]+$',
);
final _rule = RegExp(r'^[\s─━═╌╍┄┅\-_╭╮╰╯┌┐└┘│┃║]*$');

/// A choice as TUIs list them: `❯ 1. Yes`, `2) No`.
final _choice = RegExp(r'^(?:[❯›>▶●○◯◉*]\s*)?(\d)[.)]\s+(.+)$');

/// A yes/no confirmation prompt like `[y/N]`, `(Y/n)`, `[y/n/a]`.
final _yesNo = RegExp(r'[\[(]\s*[yY]\s*/\s*[nN](?:\s*/\s*[aA])?\s*[\])]');

/// Display cell width for a line (CJK / emoji take 2 columns).
int _displayCells(String line) {
  var n = 0;
  for (final rune in line.replaceAll(_ansi, '').runes) {
    final wide =
        (rune >= 0x1100 && rune <= 0x115F) ||
        (rune >= 0x2E80 && rune <= 0xA4CF) ||
        (rune >= 0xAC00 && rune <= 0xD7A3) ||
        (rune >= 0xF900 && rune <= 0xFAFF) ||
        (rune >= 0xFE30 && rune <= 0xFE4F) ||
        (rune >= 0xFF00 && rune <= 0xFF60) ||
        (rune >= 0xFFE0 && rune <= 0xFFE6) ||
        (rune >= 0x1F300 && rune <= 0x1FAFF);
    n += wide ? 2 : 1;
  }
  return n;
}

/// The question in a screen's text: its last lines, out of their frame.
@visibleForTesting
List<String> questionLines(String screen) {
  final lines = [
    for (final raw
        in screen.replaceAll(_ansi, '').replaceAll('\r', '').split('\n'))
      if (!_rule.hasMatch(raw)) raw.replaceAll(_frame, '').trimRight(),
  ].where((line) => line.trim().isNotEmpty).toList();
  return lines.skip(lines.length > 12 ? lines.length - 12 : 0).toList();
}

/// The numbered choices among [lines], as `(digit, label)`.
@visibleForTesting
List<(String, String)> questionChoices(List<String> lines) => [
  for (final line in lines)
    if (_choice.firstMatch(line.trim()) case final m?)
      (m.group(1)!, m.group(2)!.trim()),
];

/// True when the prompt tail looks like a `[y/N]` or `(Y/n)` confirmation.
@visibleForTesting
bool hasYesNoPrompt(List<String> lines) =>
    lines.reversed.take(4).any(_yesNo.hasMatch);

class PaneQuestionCard extends StatefulWidget {
  const PaneQuestionCard({
    super.key,
    required this.host,
    required this.sessionId,
    required this.onOpenTerminal,
    this.blockedKind,
    this.blockedMessage,
  });

  final HostConnection host;
  final String sessionId;
  final VoidCallback onOpenTerminal;
  final String? blockedKind;
  final String? blockedMessage;

  @override
  State<PaneQuestionCard> createState() => _PaneQuestionCardState();
}

/// Rows of the bottom of the screen the card draws: where a TUI asks.
const _shownRows = 16;

class _PaneQuestionCardState extends State<PaneQuestionCard> {
  List<String> _lines = const [];
  String _screen = '';
  bool _busy = false;
  bool _loaded = false;
  String? _error;
  Timer? _poll;
  final _replyController = TextEditingController();
  bool _showReply = false;

  /// The bottom of the pane's screen, drawn as the TUI draws it: colours,
  /// frames and marks, whatever the question looks like.
  final _view = GhosttyController(onOutput: (_) {});

  @override
  void initState() {
    super.initState();
    unawaited(_read());
    _poll = Timer.periodic(
      const Duration(seconds: 1),
      (_) => unawaited(_read()),
    );
  }

  @override
  void dispose() {
    _poll?.cancel();
    _replyController.dispose();
    _view.dispose();
    super.dispose();
  }

  /// The bottom of the pane's screen: where a TUI asks.
  Future<void> _read() async {
    if (_busy || !widget.host.isOnline) return;
    _busy = true;
    try {
      final result = await widget.host.call('_baya/pane_screen', {
        'sessionId': widget.sessionId,
      });
      final text = result['text'] as String? ?? '';
      if (!mounted) return;
      if (text == _screen && _loaded) return;
      _screen = text;
      _loaded = true;
      final rows = text.replaceAll('\r\n', '\n').split('\n');
      while (rows.isNotEmpty &&
          rows.last.replaceAll(_ansi, '').trim().isEmpty) {
        rows.removeLast();
      }
      final bottom = rows.skip(math.max(0, rows.length - _shownRows)).toList();
      final cols = math.max(24, bottom.map(_displayCells).fold(0, math.max));
      _view
        ..reset()
        ..resize(cols, math.max(1, bottom.length), 8, 16)
        ..write(
          Uint8List.fromList(
            utf8.encode('\x1b[H\x1b[2J${bottom.join('\r\n')}'),
          ),
        );
      setState(() => _lines = questionLines(text));
    } catch (_) {
      // Shown again on the next read.
    } finally {
      _busy = false;
    }
  }

  Future<void> _answer({String? text, List<String> keys = const []}) async {
    unawaited(HapticFeedback.selectionClick());
    if (_error != null) setState(() => _error = null);
    try {
      await widget.host.call('_baya/pane_input', {
        'sessionId': widget.sessionId,
        'text': ?text,
        if (keys.isNotEmpty) 'keys': keys,
      });
      unawaited(Future<void>.delayed(const Duration(milliseconds: 250), _read));
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    }
  }

  Future<void> _sendReply() async {
    final text = _replyController.text.trim();
    if (text.isEmpty) return;
    _replyController.clear();
    await _answer(text: '$text\n');
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final choices = questionChoices(_lines);
    final yesNo = choices.isEmpty && hasYesNoPrompt(_lines);
    final media = MediaQuery.of(context);
    final maxHeight =
        (media.size.height - media.viewInsets.bottom - media.padding.top - 110)
            .clamp(200.0, 500.0);

    Widget answer(
      String label,
      VoidCallback onTap, {
      Key? key,
      bool primary = false,
      bool danger = false,
    }) => Padding(
      padding: const EdgeInsets.only(right: 6),
      child: primary
          ? FilledButton(
              key: key,
              onPressed: onTap,
              style: FilledButton.styleFrom(
                minimumSize: const Size(44, 38),
                padding: const EdgeInsets.symmetric(horizontal: 14),
                shape: const StadiumBorder(),
              ),
              child: Text(label),
            )
          : OutlinedButton(
              key: key,
              onPressed: onTap,
              style: OutlinedButton.styleFrom(
                foregroundColor: danger ? colors.error : null,
                side: danger
                    ? BorderSide(color: colors.error.withValues(alpha: .45))
                    : null,
                minimumSize: const Size(44, 38),
                padding: const EdgeInsets.symmetric(horizontal: 14),
                shape: const StadiumBorder(),
              ),
              child: Text(label),
            ),
    );

    final subtitle = widget.blockedMessage?.trim();
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
      child: BayaSurface(
        key: const Key('pane-question'),
        role: BayaSurfaceRole.floating,
        radius: 26,
        padding: const EdgeInsets.fromLTRB(16, 14, 12, 12),
        child: ConstrainedBox(
          constraints: BoxConstraints(maxHeight: maxHeight),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  Container(
                    width: 28,
                    height: 28,
                    decoration: BoxDecoration(
                      color: colors.warning.withValues(alpha: .14),
                      borderRadius: BorderRadius.circular(10),
                    ),
                    child: Icon(
                      widget.blockedKind == 'permission'
                          ? LucideIcons.shieldQuestionMark
                          : LucideIcons.messageCircleQuestionMark,
                      size: 16,
                      color: colors.warning,
                    ),
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          widget.blockedKind == 'permission'
                              ? l10n.waitingForApproval
                              : l10n.paneWaitingForAnswer,
                          style: context.typo.sansBody.copyWith(
                            fontSize: BayaType.subhead,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        if (subtitle != null && subtitle.isNotEmpty)
                          Text(
                            subtitle,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: context.typo.sansBody.copyWith(
                              fontSize: BayaType.caption,
                              color: colors.muted2,
                            ),
                          ),
                      ],
                    ),
                  ),
                  IconButton(
                    tooltip: l10n.keyboard,
                    onPressed: () => setState(() => _showReply = !_showReply),
                    visualDensity: VisualDensity.compact,
                    icon: Icon(
                      LucideIcons.keyboard,
                      size: 18,
                      color: _showReply ? colors.text : colors.muted2,
                    ),
                  ),
                  IconButton(
                    tooltip: l10n.sessionTerminal,
                    onPressed: widget.onOpenTerminal,
                    visualDensity: VisualDensity.compact,
                    icon: Icon(
                      LucideIcons.squareTerminal,
                      size: 18,
                      color: colors.muted2,
                    ),
                  ),
                ],
              ),
              Flexible(
                child: SingleChildScrollView(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      if (!_loaded)
                        Padding(
                          padding: const EdgeInsets.symmetric(vertical: 14),
                          child: Center(
                            child: SizedBox.square(
                              dimension: 18,
                              child: CircularProgressIndicator(
                                strokeWidth: 1.8,
                                color: colors.muted,
                              ),
                            ),
                          ),
                        )
                      else if (_screen.isNotEmpty)
                        Container(
                          key: const Key('pane-question-text'),
                          margin: const EdgeInsets.only(top: 8, bottom: 10),
                          constraints: const BoxConstraints(maxHeight: 210),
                          padding: const EdgeInsets.all(8),
                          clipBehavior: Clip.antiAlias,
                          decoration: BoxDecoration(
                            color: colors.bg,
                            border: Border.all(color: colors.border),
                            borderRadius: BorderRadius.circular(14),
                          ),
                          // Legible fixed-size terminal viewport with horizontal
                          // scroll so wide desktop panes stay readable.
                          child: SingleChildScrollView(
                            scrollDirection: Axis.horizontal,
                            child: SingleChildScrollView(
                              reverse: true,
                              child: GhosttyView(
                                controller: _view,
                                fontSize: 11.5,
                                fixed: true,
                                onResize: (_, _) {},
                              ),
                            ),
                          ),
                        ),
                      // Its choices as it numbers them, each a tap.
                      for (final (digit, label) in choices)
                        Padding(
                          padding: const EdgeInsets.only(bottom: 6),
                          child: OutlinedButton(
                            key: Key('pane-choice-$digit'),
                            onPressed: () => _answer(text: digit),
                            style: OutlinedButton.styleFrom(
                              alignment: Alignment.centerLeft,
                              padding: const EdgeInsets.symmetric(
                                horizontal: 14,
                                vertical: 10,
                              ),
                              shape: RoundedRectangleBorder(
                                borderRadius: BorderRadius.circular(14),
                              ),
                            ),
                            child: Text(
                              '$digit. $label',
                              maxLines: 2,
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        ),
                    ],
                  ),
                ),
              ),
              if (_error case final error?)
                Padding(
                  padding: const EdgeInsets.only(bottom: 6),
                  child: Text(
                    error,
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.caption,
                      color: colors.error,
                    ),
                  ),
                ),
              if (_showReply)
                Padding(
                  padding: const EdgeInsets.only(bottom: 8),
                  child: Row(
                    children: [
                      Expanded(
                        child: TextField(
                          key: const Key('pane-reply-input'),
                          controller: _replyController,
                          textInputAction: TextInputAction.send,
                          onSubmitted: (_) => unawaited(_sendReply()),
                          decoration: InputDecoration(
                            isDense: true,
                            hintText: l10n.typeReplyHint,
                          ),
                        ),
                      ),
                      const SizedBox(width: 6),
                      IconButton.filled(
                        key: const Key('pane-reply-send'),
                        onPressed: () => unawaited(_sendReply()),
                        icon: const Icon(LucideIcons.arrowUp, size: 16),
                      ),
                    ],
                  ),
                ),
              SingleChildScrollView(
                scrollDirection: Axis.horizontal,
                child: Row(
                  children: [
                    if (yesNo) ...[
                      answer(
                        'y',
                        () => _answer(text: 'y\n'),
                        key: const Key('pane-answer-y'),
                        primary: true,
                      ),
                      answer(
                        'n',
                        () => _answer(text: 'n\n'),
                        key: const Key('pane-answer-n'),
                        danger: true,
                      ),
                    ] else if (choices.isEmpty) ...[
                      answer(
                        '1',
                        () => _answer(text: '1'),
                        key: const Key('pane-answer-1'),
                      ),
                      answer('2', () => _answer(text: '2')),
                      answer('3', () => _answer(text: '3')),
                    ],
                    answer('⏎', () => _answer(keys: ['enter'])),
                    answer('esc', () => _answer(keys: ['esc'])),
                    answer('↑', () => _answer(keys: ['up'])),
                    answer('↓', () => _answer(keys: ['down'])),
                    answer('tab', () => _answer(keys: ['tab'])),
                    answer('space', () => _answer(keys: ['space'])),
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
