/// What an agent asks through its hook (Claude Code's), answered here as it
/// asks it: leave for a tool (once, for good, or not), or its questions,
/// each with its options, one or several picked, or the person's own words.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:app/acp/acp.dart';
import 'package:app/data/hosts/host_connection.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/code/code_view.dart';
import 'package:app/ui/core/code/highlighter.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

class AgentQuestionCard extends StatefulWidget {
  const AgentQuestionCard({
    super.key,
    required this.host,
    required this.question,
    required this.agentName,
    this.onOpenTerminal,
  });

  final HostConnection host;
  final AgentQuestion question;
  final String agentName;
  final VoidCallback? onOpenTerminal;

  @override
  State<AgentQuestionCard> createState() => _AgentQuestionCardState();
}

class _AgentQuestionCardState extends State<AgentQuestionCard> {
  /// Per question: the labels picked.
  final _picked = <String, Set<String>>{};

  /// Per question: the person's own words, when they chose to write.
  final _own = <String, TextEditingController>{};
  String? _sendingAction;
  String? _error;
  Timer? _countdownTimer;

  bool get _sending => _sendingAction != null;

  @override
  void initState() {
    super.initState();
    _syncCountdown();
  }

  @override
  void didUpdateWidget(covariant AgentQuestionCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.question.id != widget.question.id) {
      _sendingAction = null;
      _error = null;
    }
    if (oldWidget.question.expiresAt != widget.question.expiresAt) {
      _syncCountdown();
    }
  }

  void _syncCountdown() {
    _countdownTimer?.cancel();
    _countdownTimer = null;
    if (widget.question.expiresAt != null) {
      _countdownTimer = Timer.periodic(const Duration(seconds: 1), (_) {
        if (mounted) setState(() {});
      });
    }
  }

  @override
  void dispose() {
    _countdownTimer?.cancel();
    for (final c in _own.values) {
      c.dispose();
    }
    super.dispose();
  }

  int? get _remainingSeconds {
    final expiresAt = widget.question.expiresAt;
    if (expiresAt == null) return null;
    final ms = expiresAt - DateTime.now().millisecondsSinceEpoch;
    return math.max(0, (ms / 1000).ceil());
  }

  Future<void> _send(Map<String, Object> answer, String actionKey) async {
    unawaited(HapticFeedback.selectionClick());
    setState(() {
      _sendingAction = actionKey;
      _error = null;
    });
    try {
      await widget.host.call('_baya/question_answer', {
        'id': widget.question.id,
        'answer': answer,
      });
    } catch (error) {
      if (mounted) {
        setState(() {
          _sendingAction = null;
          _error = '$error';
        });
      }
    }
  }

  Future<void> _deferToTerminal() async {
    await _send({'decision': 'defer'}, 'defer');
    if (mounted) widget.onOpenTerminal?.call();
  }

  /// Each question's answer as AskUserQuestion takes it: its label, labels
  /// joined ", ", or the person's own words; null until each has one.
  Map<String, String>? get _answers {
    final out = <String, String>{};
    for (final q in widget.question.questions) {
      final own = _own[q.question]?.text.trim() ?? '';
      final picked = _picked[q.question] ?? const <String>{};
      final words = [
        for (final o in q.options)
          if (picked.contains(o.label)) o.label,
        if (own.isNotEmpty) own,
      ];
      if (words.isEmpty) return null;
      out[q.question] = words.join(', ');
    }
    return out;
  }

  void _pick(AskedQuestion q, String label) {
    setState(() {
      final picked = _picked.putIfAbsent(q.question, () => <String>{});
      if (q.multiSelect) {
        if (!picked.remove(label)) picked.add(label);
      } else {
        picked
          ..clear()
          ..add(label);
        _own[q.question]?.clear();
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final q = widget.question;
    final media = MediaQuery.of(context);
    // Keep the card well clear of the top bar even when the soft keyboard opens.
    final availableHeight =
        media.size.height - media.viewInsets.bottom - media.padding.top - 110;
    final maxHeight = availableHeight.clamp(200.0, 520.0);
    final remaining = _remainingSeconds;

    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
      child: BayaSurface(
        key: const Key('agent-question'),
        role: BayaSurfaceRole.floating,
        radius: 24,
        padding: const EdgeInsets.fromLTRB(18, 14, 18, 14),
        child: ConstrainedBox(
          constraints: BoxConstraints(maxHeight: maxHeight),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              // Clean eyebrow row with queue/timer badges and defer-to-terminal action.
              Row(
                children: [
                  Expanded(
                    child: Text(
                      (q.isPermission
                              ? l10n.waitingForApproval
                              : l10n.agentAsksQuestion(widget.agentName))
                          .toUpperCase(),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.typo.sansBody.copyWith(
                        fontSize: 11,
                        fontWeight: FontWeight.w600,
                        letterSpacing: 0.9,
                        color: colors.muted2,
                      ),
                    ),
                  ),
                  if (q.pendingCount > 1)
                    Padding(
                      padding: const EdgeInsets.only(left: 6),
                      child: _HeaderBadge(
                        key: const Key('question-queue-badge'),
                        label: '1/${q.pendingCount}',
                        color: colors.warning,
                      ),
                    ),
                  if (remaining != null)
                    Padding(
                      padding: const EdgeInsets.only(left: 6),
                      child: _HeaderBadge(
                        key: const Key('question-countdown'),
                        label: '${remaining}s',
                        color: remaining <= 20 ? colors.error : colors.muted2,
                      ),
                    ),
                  if (widget.onOpenTerminal != null)
                    IconButton(
                      key: const Key('question-defer'),
                      tooltip: l10n.answerInTerminal,
                      onPressed: _sending ? null : _deferToTerminal,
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
              if (q.isPermission)
                Padding(
                  padding: const EdgeInsets.only(top: 2),
                  child: Text(
                    _permissionKindLabel(q.tool),
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.title,
                      fontWeight: FontWeight.w700,
                      color: colors.text,
                      height: 1.25,
                    ),
                  ),
                ),
              const SizedBox(height: 8),
              // Scrollable body (details / diff / code / question options).
              Flexible(
                child: SingleChildScrollView(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      if (q.isPermission)
                        ..._permissionBody(context)
                      else
                        ..._questionsBody(context),
                    ],
                  ),
                ),
              ),
              if (_error case final error?)
                Padding(
                  padding: const EdgeInsets.only(top: 8),
                  child: Text(
                    error,
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.caption,
                      color: colors.error,
                    ),
                  ),
                ),
              // Pinned action footer so buttons never scroll out of view.
              const SizedBox(height: 10),
              if (q.isPermission)
                _permissionFooter(context)
              else
                _questionsFooter(context),
            ],
          ),
        ),
      ),
    );
  }

  /// Rich preview of what the tool wants to do (diff for Edit, code for Write/Bash,
  /// structured fields for search/fetch/MCP).
  List<Widget> _permissionBody(BuildContext context) {
    final colors = context.colors;
    final tool = widget.question.tool;
    final input = widget.question.input;
    final note = switch (input) {
      {'description': final String d} when d.trim().isNotEmpty => d.trim(),
      {'prompt': final String p} when p.trim().isNotEmpty => p.trim(),
      _ => null,
    };

    Widget preview;
    if (tool == 'Edit' &&
        input['file_path'] is String &&
        input['new_string'] is String) {
      final path = input['file_path'] as String;
      final oldStr = input['old_string'] as String? ?? '';
      final newStr = input['new_string'] as String;
      preview = KeyedSubtree(
        key: const Key('question-what'),
        child: DiffView(path: path, oldText: oldStr, newText: newStr),
      );
    } else if (tool == 'MultiEdit' &&
        input['file_path'] is String &&
        input['edits'] is List) {
      final path = input['file_path'] as String;
      final edits = (input['edits'] as List).whereType<Map<Object?, Object?>>();
      preview = Column(
        key: const Key('question-what'),
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          for (final edit in edits.take(4))
            Padding(
              padding: const EdgeInsets.only(bottom: 6),
              child: DiffView(
                path: path,
                oldText: edit['old_string'] as String? ?? '',
                newText: edit['new_string'] as String? ?? '',
              ),
            ),
        ],
      );
    } else if (tool == 'Write' &&
        input['file_path'] is String &&
        input['content'] is String) {
      final path = input['file_path'] as String;
      final content = input['content'] as String;
      preview = KeyedSubtree(
        key: const Key('question-what'),
        child: CodeBlock(
          code: content,
          language: CodeHighlighter.languageForPath(path),
          title: path,
          foldAfter: 12,
        ),
      );
    } else if (input case {'command': final String command}) {
      preview = Container(
        padding: const EdgeInsets.all(10),
        decoration: BoxDecoration(
          color: colors.codeBg,
          border: Border.all(color: colors.border),
          borderRadius: BorderRadius.circular(12),
        ),
        child: SelectableText(
          command,
          key: const Key('question-what'),
          style: codeTextStyle(context).copyWith(color: colors.text),
        ),
      );
    } else if (input case {'file_path': final String path}) {
      preview = _monoBox(context, path);
    } else if (input case {'url': final String url}) {
      preview = _monoBox(context, url);
    } else if (input.isNotEmpty) {
      preview = _structuredFields(context, input);
    } else {
      preview = _monoBox(context, tool);
    }

    return [
      if (note != null)
        Padding(
          padding: const EdgeInsets.only(bottom: 8),
          child: Text(
            note,
            style: context.typo.sansBody.copyWith(
              fontSize: BayaType.footnote,
              color: colors.muted2,
            ),
          ),
        ),
      preview,
      if (widget.question.always &&
          widget.question.alwaysSummary != null &&
          widget.question.alwaysSummary!.isNotEmpty)
        Padding(
          padding: const EdgeInsets.only(top: 8),
          child: Row(
            children: [
              Icon(LucideIcons.shieldCheck, size: 13, color: colors.muted2),
              const SizedBox(width: 6),
              Expanded(
                child: Text(
                  widget.question.alwaysSummary!,
                  key: const Key('question-always-scope'),
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: context.typo.monoSmall.copyWith(
                    fontSize: 11,
                    color: colors.muted2,
                  ),
                ),
              ),
            ],
          ),
        ),
    ];
  }

  Widget _monoBox(BuildContext context, String text) {
    final colors = context.colors;
    return Container(
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: colors.codeBg,
        border: Border.all(color: colors.border),
        borderRadius: BorderRadius.circular(12),
      ),
      child: SelectableText(
        text,
        key: const Key('question-what'),
        style: codeTextStyle(context, size: 12).copyWith(color: colors.text),
      ),
    );
  }

  Widget _structuredFields(BuildContext context, Map<String, dynamic> input) {
    final colors = context.colors;
    final entries = input.entries.where((e) => e.key != 'description').toList();
    if (entries.isEmpty) {
      return _monoBox(
        context,
        const JsonEncoder.withIndent('  ').convert(input),
      );
    }
    return Container(
      key: const Key('question-what'),
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: colors.codeBg,
        border: Border.all(color: colors.border),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          for (final entry in entries.take(6))
            Padding(
              padding: const EdgeInsets.only(bottom: 4),
              child: RichText(
                text: TextSpan(
                  style: codeTextStyle(context, size: 12),
                  children: [
                    TextSpan(
                      text: '${entry.key}: ',
                      style: TextStyle(
                        color: colors.muted2,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    TextSpan(
                      text: entry.value is String
                          ? entry.value as String
                          : jsonEncode(entry.value),
                      style: TextStyle(color: colors.text),
                    ),
                  ],
                ),
              ),
            ),
        ],
      ),
    );
  }

  Widget _buttonChild(String label, String actionKey, {Color? spinnerColor}) {
    if (_sendingAction != actionKey) return Text(label);
    return Row(
      mainAxisSize: MainAxisSize.min,
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        SizedBox.square(
          dimension: 14,
          child: CircularProgressIndicator(
            strokeWidth: 1.8,
            color: spinnerColor,
          ),
        ),
        const SizedBox(width: 8),
        Flexible(child: Text(label, overflow: TextOverflow.ellipsis)),
      ],
    );
  }

  String _permissionKindLabel(String tool) {
    final lower = tool.toLowerCase();
    if (lower == 'bash' ||
        lower == 'shell' ||
        lower == 'execute' ||
        lower == 'run_command') {
      return 'command';
    }
    if (lower == 'edit' || lower == 'multiedit') return 'edit';
    if (lower == 'write') return 'write';
    return tool.isEmpty ? 'tool' : tool;
  }

  Widget _permissionFooter(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        SizedBox(
          width: double.infinity,
          height: 46,
          child: FilledButton(
            key: const Key('question-allow'),
            onPressed: _sending
                ? null
                : () => _send({'decision': 'allow'}, 'allow'),
            style: FilledButton.styleFrom(
              backgroundColor: colors.accent,
              foregroundColor: Colors.white,
              shape: const StadiumBorder(),
            ),
            child: _buttonChild(
              l10n.allowOnce,
              'allow',
              spinnerColor: Colors.white,
            ),
          ),
        ),
        if (widget.question.always)
          Padding(
            padding: const EdgeInsets.only(top: 6),
            child: SizedBox(
              width: double.infinity,
              height: 42,
              child: TextButton(
                key: const Key('question-always'),
                onPressed: _sending
                    ? null
                    : () => _send({'decision': 'always'}, 'always'),
                style: TextButton.styleFrom(
                  foregroundColor: colors.text,
                  shape: const StadiumBorder(),
                ),
                child: _buttonChild(
                  l10n.allowAlways,
                  'always',
                  spinnerColor: colors.text,
                ),
              ),
            ),
          ),
        Padding(
          padding: const EdgeInsets.only(top: 6),
          child: SizedBox(
            width: double.infinity,
            height: 46,
            child: FilledButton(
              key: const Key('question-deny'),
              onPressed: _sending
                  ? null
                  : () => _send({'decision': 'deny'}, 'deny'),
              style: FilledButton.styleFrom(
                backgroundColor: colors.error.withValues(alpha: 0.16),
                foregroundColor: colors.error,
                elevation: 0,
                shape: const StadiumBorder(),
              ),
              child: _buttonChild(
                l10n.decline,
                'deny',
                spinnerColor: colors.error,
              ),
            ),
          ),
        ),
      ],
    );
  }

  /// Each question, its options as rows to pick, and a line for own words.
  List<Widget> _questionsBody(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    return [
      for (final q in widget.question.questions) ...[
        if (q.header.isNotEmpty)
          Text(
            q.header.toUpperCase(),
            style: context.typo.sansBody.copyWith(
              fontSize: BayaType.caption,
              fontWeight: FontWeight.w600,
              color: colors.muted,
            ),
          ),
        Padding(
          padding: const EdgeInsets.only(top: 2, bottom: 6),
          child: Text(q.question, style: context.typo.sansBody),
        ),
        for (final o in q.options)
          _Option(
            key: Key('question-option-${q.question}-${o.label}'),
            label: o.label,
            description: o.description,
            multi: q.multiSelect,
            picked: _picked[q.question]?.contains(o.label) ?? false,
            onTap: _sending ? null : () => _pick(q, o.label),
          ),
        Padding(
          padding: const EdgeInsets.only(top: 2, bottom: 12),
          child: TextField(
            key: Key('question-own-${q.question}'),
            controller: _own.putIfAbsent(q.question, TextEditingController.new),
            enabled: !_sending,
            minLines: 1,
            maxLines: 3,
            onChanged: (text) => setState(() {
              // Own words stand in for a single pick.
              if (!q.multiSelect && text.trim().isNotEmpty) {
                _picked[q.question]?.clear();
              }
            }),
            decoration: InputDecoration(
              isDense: true,
              hintText: l10n.questionOwnAnswer,
            ),
          ),
        ),
      ],
    ];
  }

  Widget _questionsFooter(BuildContext context) {
    final l10n = context.l10n;
    final answers = _answers;
    return FilledButton(
      key: const Key('question-submit'),
      onPressed: _sending || answers == null
          ? null
          : () => _send({'answers': answers}, 'submit'),
      child: _buttonChild(l10n.submitAnswers, 'submit'),
    );
  }
}

class _HeaderBadge extends StatelessWidget {
  const _HeaderBadge({super.key, required this.label, required this.color});

  final String label;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
      decoration: BoxDecoration(
        color: color.withValues(alpha: .14),
        borderRadius: BorderRadius.circular(99),
      ),
      child: Text(
        label,
        style: context.typo.monoSmall.copyWith(
          fontSize: 11,
          fontWeight: FontWeight.w600,
          color: color,
        ),
      ),
    );
  }
}

class _Option extends StatelessWidget {
  const _Option({
    super.key,
    required this.label,
    required this.description,
    required this.multi,
    required this.picked,
    required this.onTap,
  });

  final String label;
  final String description;
  final bool multi;
  final bool picked;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Padding(
      padding: const EdgeInsets.only(bottom: 6),
      child: Material(
        color: picked ? colors.accent.withValues(alpha: .12) : colors.inputFill,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(14),
          side: BorderSide(
            color: picked ? colors.accent.withValues(alpha: .6) : colors.border,
          ),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.fromLTRB(10, 10, 12, 10),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Icon(
                  multi
                      ? (picked ? LucideIcons.squareCheck : LucideIcons.square)
                      : (picked ? LucideIcons.circleDot : LucideIcons.circle),
                  size: 18,
                  color: picked ? colors.accent : colors.muted2,
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        label,
                        style: context.typo.sansBody.copyWith(
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      if (description.isNotEmpty && description != label)
                        Text(
                          description,
                          style: context.typo.sansBody.copyWith(
                            fontSize: BayaType.footnote,
                            color: colors.muted2,
                          ),
                        ),
                    ],
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}
