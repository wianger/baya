/// When an agent in a herdr pane stops for an answer (a permission, a
/// choice), its TUI prompt is parsed into a clean native approval/question
/// card with one-tap full-width actions. Users can optionally reveal the raw
/// terminal preview or jump to the full terminal if needed.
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

/// A numbered choice as TUIs list them: `❯ 1. Yes`, `2) No`.
final _choice = RegExp(r'^(?:[❯›>▶●○◯◉*]\s*)?(\d)[.)]\s+(.+)$');

/// A cursor-selected unnumbered TUI menu item: `❯ Allow once`, `▶ Yes`.
final _selectedMarker = RegExp(r'^([❯›▶●◉])\s+(.+)$');

/// An unselected bullet TUI menu item: `○ No`, `◯ Decline`.
final _unselectedBullet = RegExp(r'^[○◯]\s+(.+)$');

/// A yes/no confirmation prompt like `[y/N]`, `(Y/n)`, `[y/n/a]`.
final _yesNo = RegExp(r'[\[(]\s*[yY]\s*/\s*[nN](?:\s*/\s*[aA])?\s*[\])]');
final _yesNoAlways = RegExp(r'[\[(]\s*[yY]\s*/\s*[nN]\s*/\s*[aA]\s*[\])]');

/// Footer navigation hints commonly printed below TUI menus.
final _tuiHint = RegExp(
  r'^(?:use\s+[↑↓←→/]|press\s+|esc\s+to|enter\s+to|tab\s+to|↑/↓|↑↓|←/→|\(esc|type\s+to\s+filter|ctrl\+|shift\+)',
  caseSensitive: false,
);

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
  return lines.skip(lines.length > 16 ? lines.length - 16 : 0).toList();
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

enum PaneActionTone { primary, secondary, danger, neutral }

class PaneChoiceAction {
  const PaneChoiceAction({
    required this.id,
    required this.label,
    required this.tone,
    this.text,
    this.keys = const [],
  });

  final String id;
  final String label;
  final PaneActionTone tone;
  final String? text;
  final List<String> keys;
}

class ParsedPanePrompt {
  const ParsedPanePrompt({
    required this.isApproval,
    required this.kindLabel,
    required this.detail,
    required this.actions,
  });

  final bool isApproval;
  final String kindLabel;
  final String detail;
  final List<PaneChoiceAction> actions;

  bool get hasStructured =>
      actions.isNotEmpty || detail.isNotEmpty || kindLabel.isNotEmpty;
}

final _dangerLabel = RegExp(
  r'\b(no|deny|decline|reject|cancel|abort|block|skip|stop)\b|拒绝|取消|不同意|否',
  caseSensitive: false,
);
final _secondaryLabel = RegExp(
  r"\b(session|always|don't ask|forever|remember|workspace|all\s+future|this\s+project|auto)\b|本会话|始终|不再询问|总是",
  caseSensitive: false,
);
final _primaryLabel = RegExp(
  r'\b(yes|allow|approve|run|confirm|accept|proceed|continue|ok|once)\b|允许|同意|确认|执行|继续',
  caseSensitive: false,
);

PaneActionTone _classifyTone(String label, {required bool hasPrimary}) {
  if (_dangerLabel.hasMatch(label)) return PaneActionTone.danger;
  if (_secondaryLabel.hasMatch(label)) return PaneActionTone.secondary;
  if (!hasPrimary && _primaryLabel.hasMatch(label)) {
    return PaneActionTone.primary;
  }
  return PaneActionTone.neutral;
}

String _inferKind(
  String heading,
  String detail, {
  String? blockedKind,
  String? blockedMessage,
}) {
  final probe = '$heading $detail ${blockedMessage ?? ''}'.toLowerCase();
  if (RegExp(r'\b(command|bash|shell|exec|run\s+cmd|terminal)\b')
          .hasMatch(probe) ||
      RegExp(
        r'^\s*(npm|pnpm|yarn|bun|git|cargo|flutter|dart|python|node|sh|bash|rm|mv|cp|mkdir|curl|docker|kubectl|make)\b',
      ).hasMatch(detail.trim())) {
    return 'command';
  }
  if (RegExp(r'\b(edit|patch|modify|replace|diff)\b').hasMatch(probe)) {
    return 'edit';
  }
  if (RegExp(r'\b(write|create\s+file|overwrite|save)\b').hasMatch(probe)) {
    return 'write';
  }
  if (RegExp(r'\b(mcp|tool|fetch|web|read)\b').hasMatch(probe)) {
    return 'tool';
  }
  if (heading.isNotEmpty) return heading;
  if (blockedMessage != null && blockedMessage.trim().isNotEmpty) {
    return blockedMessage.trim();
  }
  if (blockedKind == 'permission') return 'command';
  return '';
}

/// Parses a raw herdr pane TUI screen into a structured native prompt card
/// (category title, command/detail text, and one-tap actions).
@visibleForTesting
ParsedPanePrompt parsePanePrompt(
  String screen, {
  String? blockedKind,
  String? blockedMessage,
}) {
  final lines = questionLines(screen);
  final numbered = questionChoices(lines);
  final actions = <PaneChoiceAction>[];
  final choiceLineIndexes = <int>{};

  if (numbered.isNotEmpty) {
    var hasPrimary = false;
    for (var i = 0; i < lines.length; i++) {
      final m = _choice.firstMatch(lines[i].trim());
      if (m == null) continue;
      choiceLineIndexes.add(i);
      final digit = m.group(1)!;
      final label = m.group(2)!.trim();
      final tone = _classifyTone(label, hasPrimary: hasPrimary);
      if (tone == PaneActionTone.primary) hasPrimary = true;
      actions.add(
        PaneChoiceAction(id: digit, label: label, tone: tone, text: digit),
      );
    }
  } else if (hasYesNoPrompt(lines)) {
    final hasAlways = lines.reversed.take(4).any(_yesNoAlways.hasMatch);
    actions.add(
      const PaneChoiceAction(
        id: 'y',
        label: 'Allow once',
        tone: PaneActionTone.primary,
        text: 'y\n',
      ),
    );
    if (hasAlways) {
      actions.add(
        const PaneChoiceAction(
          id: 'a',
          label: 'Allow session',
          tone: PaneActionTone.secondary,
          text: 'a\n',
        ),
      );
    }
    actions.add(
      const PaneChoiceAction(
        id: 'n',
        label: 'Decline',
        tone: PaneActionTone.danger,
        text: 'n\n',
      ),
    );
  } else {
    // Detect unnumbered cursor-selected TUI menus (e.g. `❯ Allow once` /
    // `  Allow for session` / `  Decline`).
    final selectedIdx = lines.lastIndexWhere(
      (l) => _selectedMarker.hasMatch(l.trim()),
    );
    if (selectedIdx >= 0) {
      final menuEntries = <(int, String)>[];
      // Scan upward from selectedIdx for adjacent short options.
      for (var i = selectedIdx - 1; i >= math.max(0, selectedIdx - 5); i--) {
        final t = lines[i].trim();
        if (_tuiHint.hasMatch(t) ||
            t.length > 64 ||
            t.endsWith('?') ||
            t.endsWith(':')) {
          break;
        }
        final bullet = _unselectedBullet.firstMatch(t);
        if (bullet != null) {
          menuEntries.insert(0, (i, bullet.group(1)!.trim()));
        } else if (_primaryLabel.hasMatch(t) ||
            _secondaryLabel.hasMatch(t) ||
            _dangerLabel.hasMatch(t)) {
          menuEntries.insert(0, (i, t));
        } else {
          break;
        }
      }
      final selMatch = _selectedMarker.firstMatch(lines[selectedIdx].trim())!;
      final selMenuPos = menuEntries.length;
      menuEntries.add((selectedIdx, selMatch.group(2)!.trim()));
      // Scan downward from selectedIdx for sibling options.
      for (
        var i = selectedIdx + 1;
        i < math.min(lines.length, selectedIdx + 6);
        i++
      ) {
        final t = lines[i].trim();
        if (_tuiHint.hasMatch(t) || t.length > 64) break;
        final bullet = _unselectedBullet.firstMatch(t);
        if (bullet != null) {
          menuEntries.add((i, bullet.group(1)!.trim()));
        } else if (t.isNotEmpty) {
          menuEntries.add((i, t));
        }
      }
      if (menuEntries.length >= 2) {
        var hasPrimary = false;
        for (var idx = 0; idx < menuEntries.length; idx++) {
          final (lineIdx, label) = menuEntries[idx];
          choiceLineIndexes.add(lineIdx);
          final delta = idx - selMenuPos;
          final keys = <String>[
            if (delta > 0) ...List.filled(delta, 'down'),
            if (delta < 0) ...List.filled(-delta, 'up'),
            'enter',
          ];
          final tone = _classifyTone(label, hasPrimary: hasPrimary);
          if (tone == PaneActionTone.primary) hasPrimary = true;
          actions.add(
            PaneChoiceAction(
              id: 'opt-$idx',
              label: label,
              tone: tone,
              keys: keys,
            ),
          );
        }
      }
    }
  }

  // Remaining non-choice, non-hint lines form the prompt heading & detail.
  final bodyLines = <String>[];
  for (var i = 0; i < lines.length; i++) {
    if (choiceLineIndexes.contains(i)) continue;
    final trimmed = lines[i].trim();
    if (trimmed.isEmpty || _tuiHint.hasMatch(trimmed)) continue;
    bodyLines.add(trimmed);
  }

  var heading = '';
  var detail = '';
  if (bodyLines.length == 1) {
    detail = bodyLines.first;
  } else if (bodyLines.length >= 2) {
    heading = bodyLines.first;
    detail = bodyLines.skip(1).join('\n');
  } else if (blockedMessage != null && blockedMessage.trim().isNotEmpty) {
    detail = blockedMessage.trim();
  }

  final isApproval =
      blockedKind == 'permission' ||
      actions.any(
        (a) =>
            a.tone == PaneActionTone.primary || a.tone == PaneActionTone.danger,
      ) ||
      RegExp(
        r'\b(approve|approval|allow|permission|run\s+this\s+command|overwrite)\b',
        caseSensitive: false,
      ).hasMatch('$heading $detail ${blockedMessage ?? ''}');

  final kindLabel = _inferKind(
    heading,
    detail,
    blockedKind: blockedKind,
    blockedMessage: blockedMessage,
  );
  // Avoid duplicating identical heading and detail lines.
  final cleanDetail = detail == kindLabel ? '' : detail;

  return ParsedPanePrompt(
    isApproval: isApproval,
    kindLabel: kindLabel,
    detail: cleanDetail,
    actions: actions,
  );
}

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

/// Rows of the bottom of the screen the card draws when raw terminal view is shown.
const _shownRows = 16;

class _PaneQuestionCardState extends State<PaneQuestionCard> {
  String _screen = '';
  bool _busy = false;
  bool _loaded = false;
  String? _sendingId;
  String? _error;
  Timer? _poll;
  final _replyController = TextEditingController();
  bool _showReply = false;
  bool _showRawTerminal = false;

  /// Optional raw terminal preview, only shown when toggled on or unparseable.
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

  /// Reads the bottom of the pane's screen to parse the agent's active prompt.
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
      setState(() {
        _sendingId = null;
      });
    } catch (_) {
      // Shown again on the next read.
    } finally {
      _busy = false;
    }
  }

  Future<void> _answer({
    String? text,
    List<String> keys = const [],
    String? actionId,
  }) async {
    unawaited(HapticFeedback.selectionClick());
    setState(() {
      _sendingId = actionId;
      _error = null;
    });
    try {
      await widget.host.call('_baya/pane_input', {
        'sessionId': widget.sessionId,
        'text': ?text,
        if (keys.isNotEmpty) 'keys': keys,
      });
      unawaited(Future<void>.delayed(const Duration(milliseconds: 250), _read));
    } catch (error) {
      if (mounted) {
        setState(() {
          _sendingId = null;
          _error = '$error';
        });
      }
    }
  }

  Future<void> _sendReply() async {
    final text = _replyController.text.trim();
    if (text.isEmpty) return;
    _replyController.clear();
    await _answer(text: '$text\n', actionId: 'reply');
  }

  Widget _buildActionButton(
    BuildContext context,
    PaneChoiceAction action, {
    required Key key,
  }) {
    final colors = context.colors;
    final typo = context.typo;
    final isBusy = _sendingId != null;
    final isThisSending = _sendingId == action.id;
    final onTap = isBusy
        ? null
        : () => _answer(
            text: action.text,
            keys: action.keys,
            actionId: action.id,
          );

    Widget labelChild(Color textColor) {
      if (!isThisSending) {
        return Text(
          action.label,
          maxLines: 2,
          overflow: TextOverflow.ellipsis,
          textAlign: TextAlign.center,
          style: typo.sansBody.copyWith(
            fontSize: BayaType.subhead,
            fontWeight: FontWeight.w600,
            color: textColor,
          ),
        );
      }
      return Row(
        mainAxisSize: MainAxisSize.min,
        mainAxisAlignment: MainAxisAlignment.center,
        children: [
          SizedBox.square(
            dimension: 14,
            child: CircularProgressIndicator(
              strokeWidth: 1.8,
              color: textColor,
            ),
          ),
          const SizedBox(width: 8),
          Flexible(
            child: Text(
              action.label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: typo.sansBody.copyWith(
                fontSize: BayaType.subhead,
                fontWeight: FontWeight.w600,
                color: textColor,
              ),
            ),
          ),
        ],
      );
    }

    switch (action.tone) {
      case PaneActionTone.primary:
        return SizedBox(
          width: double.infinity,
          height: 46,
          child: FilledButton(
            key: key,
            onPressed: onTap,
            style: FilledButton.styleFrom(
              backgroundColor: colors.accent,
              foregroundColor: Colors.white,
              shape: const StadiumBorder(),
              padding: const EdgeInsets.symmetric(horizontal: 18),
            ),
            child: labelChild(Colors.white),
          ),
        );
      case PaneActionTone.secondary:
        return SizedBox(
          width: double.infinity,
          height: 42,
          child: TextButton(
            key: key,
            onPressed: onTap,
            style: TextButton.styleFrom(
              foregroundColor: colors.text,
              shape: const StadiumBorder(),
              padding: const EdgeInsets.symmetric(horizontal: 16),
            ),
            child: labelChild(colors.text),
          ),
        );
      case PaneActionTone.danger:
        return SizedBox(
          width: double.infinity,
          height: 46,
          child: FilledButton(
            key: key,
            onPressed: onTap,
            style: FilledButton.styleFrom(
              backgroundColor: colors.error.withValues(alpha: 0.16),
              foregroundColor: colors.error,
              elevation: 0,
              shape: const StadiumBorder(),
              padding: const EdgeInsets.symmetric(horizontal: 18),
            ),
            child: labelChild(colors.error),
          ),
        );
      case PaneActionTone.neutral:
        return SizedBox(
          width: double.infinity,
          height: 44,
          child: OutlinedButton(
            key: key,
            onPressed: onTap,
            style: OutlinedButton.styleFrom(
              foregroundColor: colors.text,
              side: BorderSide(color: colors.border),
              shape: const StadiumBorder(),
              padding: const EdgeInsets.symmetric(horizontal: 16),
            ),
            child: labelChild(colors.text),
          ),
        );
    }
  }

  Widget _keyChip(
    BuildContext context,
    String label,
    VoidCallback onTap, {
    Key? key,
  }) {
    return Padding(
      padding: const EdgeInsets.only(right: 6),
      child: OutlinedButton(
        key: key,
        onPressed: onTap,
        style: OutlinedButton.styleFrom(
          minimumSize: const Size(42, 34),
          padding: const EdgeInsets.symmetric(horizontal: 12),
          shape: const StadiumBorder(),
        ),
        child: Text(label),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final typo = context.typo;
    final l10n = context.l10n;
    final parsed = parsePanePrompt(
      _screen,
      blockedKind: widget.blockedKind,
      blockedMessage: widget.blockedMessage,
    );
    final showTerminal =
        _showRawTerminal ||
        (_loaded && !parsed.hasStructured && _screen.isNotEmpty);
    final media = MediaQuery.of(context);
    final maxHeight =
        (media.size.height - media.viewInsets.bottom - media.padding.top - 110)
            .clamp(220.0, 520.0);

    final eyebrow = parsed.isApproval
        ? l10n.waitingForApproval.toUpperCase()
        : l10n.paneWaitingForAnswer.toUpperCase();

    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
      child: BayaSurface(
        key: const Key('pane-question'),
        role: BayaSurfaceRole.floating,
        radius: 24,
        padding: const EdgeInsets.fromLTRB(18, 14, 14, 14),
        child: ConstrainedBox(
          constraints: BoxConstraints(maxHeight: maxHeight),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              // Clean eyebrow row with subtle utility toggles.
              Row(
                children: [
                  Expanded(
                    child: Text(
                      eyebrow,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: typo.sansBody.copyWith(
                        fontSize: 11,
                        fontWeight: FontWeight.w600,
                        letterSpacing: 0.9,
                        color: colors.muted2,
                      ),
                    ),
                  ),
                  if (_screen.isNotEmpty)
                    IconButton(
                      key: const Key('pane-toggle-terminal'),
                      tooltip: l10n.sessionTerminal,
                      onPressed: () =>
                          setState(() => _showRawTerminal = !_showRawTerminal),
                      visualDensity: VisualDensity.compact,
                      constraints: const BoxConstraints.tightFor(
                        width: 32,
                        height: 32,
                      ),
                      padding: EdgeInsets.zero,
                      icon: Icon(
                        LucideIcons.terminal,
                        size: 16,
                        color: _showRawTerminal ? colors.accent : colors.muted2,
                      ),
                    ),
                  IconButton(
                    key: const Key('pane-toggle-reply'),
                    tooltip: l10n.keyboard,
                    onPressed: () => setState(() => _showReply = !_showReply),
                    visualDensity: VisualDensity.compact,
                    constraints: const BoxConstraints.tightFor(
                      width: 32,
                      height: 32,
                    ),
                    padding: EdgeInsets.zero,
                    icon: Icon(
                      LucideIcons.keyboard,
                      size: 16,
                      color: _showReply ? colors.accent : colors.muted2,
                    ),
                  ),
                  IconButton(
                    key: const Key('pane-open-terminal'),
                    tooltip: l10n.answerInTerminal,
                    onPressed: widget.onOpenTerminal,
                    visualDensity: VisualDensity.compact,
                    constraints: const BoxConstraints.tightFor(
                      width: 32,
                      height: 32,
                    ),
                    padding: EdgeInsets.zero,
                    icon: Icon(
                      LucideIcons.squareTerminal,
                      size: 16,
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
                          padding: const EdgeInsets.symmetric(vertical: 16),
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
                      else ...[
                        if (parsed.kindLabel.isNotEmpty)
                          Padding(
                            padding: const EdgeInsets.only(top: 2, right: 4),
                            child: Text(
                              parsed.kindLabel,
                              key: const Key('pane-prompt-title'),
                              style: typo.sansBody.copyWith(
                                fontSize: BayaType.title,
                                fontWeight: FontWeight.w700,
                                color: colors.text,
                                height: 1.25,
                              ),
                            ),
                          ),
                        if (parsed.detail.isNotEmpty)
                          Padding(
                            padding: const EdgeInsets.only(
                              top: 6,
                              bottom: 12,
                              right: 4,
                            ),
                            child: SelectableText(
                              parsed.detail,
                              key: const Key('pane-prompt-detail'),
                              style: typo.monoSmall.copyWith(
                                fontSize: 13.5,
                                color: colors.muted2,
                                height: 1.45,
                              ),
                            ),
                          )
                        else
                          const SizedBox(height: 10),
                        if (showTerminal)
                          Container(
                            key: const Key('pane-question-text'),
                            margin: const EdgeInsets.only(bottom: 12, right: 4),
                            constraints: const BoxConstraints(maxHeight: 190),
                            padding: const EdgeInsets.all(8),
                            clipBehavior: Clip.antiAlias,
                            decoration: BoxDecoration(
                              color: colors.bg,
                              border: Border.all(color: colors.border),
                              borderRadius: BorderRadius.circular(14),
                            ),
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
                        if (parsed.actions.isNotEmpty)
                          Padding(
                            padding: const EdgeInsets.only(right: 4),
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.stretch,
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                for (final (i, action)
                                    in parsed.actions.indexed)
                                  Padding(
                                    padding: EdgeInsets.only(
                                      top: i == 0 ? 0 : 8,
                                    ),
                                    child: _buildActionButton(
                                      context,
                                      action,
                                      key: Key('pane-choice-${action.id}'),
                                    ),
                                  ),
                              ],
                            ),
                          )
                        else if (parsed.isApproval)
                          Padding(
                            padding: const EdgeInsets.only(right: 4),
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.stretch,
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                _buildActionButton(
                                  context,
                                  PaneChoiceAction(
                                    id: 'allow',
                                    label: l10n.allowOnce,
                                    tone: PaneActionTone.primary,
                                    keys: const ['enter'],
                                  ),
                                  key: const Key('pane-choice-allow'),
                                ),
                                const SizedBox(height: 8),
                                _buildActionButton(
                                  context,
                                  PaneChoiceAction(
                                    id: 'decline',
                                    label: l10n.decline,
                                    tone: PaneActionTone.danger,
                                    keys: const ['esc'],
                                  ),
                                  key: const Key('pane-choice-decline'),
                                ),
                              ],
                            ),
                          ),
                      ],
                    ],
                  ),
                ),
              ),
              if (_error case final error?)
                Padding(
                  padding: const EdgeInsets.only(top: 8, right: 4),
                  child: Text(
                    error,
                    style: typo.sansBody.copyWith(
                      fontSize: BayaType.caption,
                      color: colors.error,
                    ),
                  ),
                ),
              if (_showReply)
                Padding(
                  padding: const EdgeInsets.only(top: 10, right: 4),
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
              if (showTerminal)
                Padding(
                  padding: const EdgeInsets.only(top: 10),
                  child: SingleChildScrollView(
                    scrollDirection: Axis.horizontal,
                    child: Row(
                      children: [
                        _keyChip(context, '⏎', () => _answer(keys: ['enter'])),
                        _keyChip(context, 'esc', () => _answer(keys: ['esc'])),
                        _keyChip(context, '↑', () => _answer(keys: ['up'])),
                        _keyChip(context, '↓', () => _answer(keys: ['down'])),
                        _keyChip(context, 'tab', () => _answer(keys: ['tab'])),
                        _keyChip(
                          context,
                          'space',
                          () => _answer(keys: ['space']),
                        ),
                      ],
                    ),
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}
