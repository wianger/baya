/// What an agent asks through its hook (Claude Code's), answered here as it
/// asks it: leave for a tool (once, for good, or not), or its questions,
/// each with its options, one or several picked, or the person's own words.
library;

import 'dart:async';
import 'dart:convert';

import 'package:app/acp/acp.dart';
import 'package:app/data/hosts/host_connection.dart';
import 'package:app/l10n/l10n.dart';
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
  });

  final HostConnection host;
  final AgentQuestion question;
  final String agentName;

  @override
  State<AgentQuestionCard> createState() => _AgentQuestionCardState();
}

class _AgentQuestionCardState extends State<AgentQuestionCard> {
  /// Per question: the labels picked.
  final _picked = <String, Set<String>>{};

  /// Per question: the person's own words, when they chose to write.
  final _own = <String, TextEditingController>{};
  bool _sending = false;
  String? _error;

  @override
  void dispose() {
    for (final c in _own.values) {
      c.dispose();
    }
    super.dispose();
  }

  Future<void> _send(Map<String, Object> answer) async {
    unawaited(HapticFeedback.selectionClick());
    setState(() {
      _sending = true;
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
          _sending = false;
          _error = '$error';
        });
      }
    }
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
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
      child: BayaSurface(
        key: const Key('agent-question'),
        role: BayaSurfaceRole.floating,
        radius: 28,
        padding: const EdgeInsets.fromLTRB(16, 14, 16, 12),
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.sizeOf(context).height * .6,
          ),
          child: SingleChildScrollView(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              mainAxisSize: MainAxisSize.min,
              children: [
                Row(
                  children: [
                    Icon(
                      q.isPermission
                          ? LucideIcons.shieldQuestionMark
                          : LucideIcons.messageCircleQuestionMark,
                      size: 18,
                      color: colors.warning,
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        q.isPermission
                            ? l10n.agentAsksPermission(widget.agentName, q.tool)
                            : l10n.agentAsksQuestion(widget.agentName),
                        style: context.typo.sansBody.copyWith(
                          fontSize: BayaType.subhead,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 10),
                if (q.isPermission)
                  ..._permission(context)
                else
                  ..._questions(context),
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
              ],
            ),
          ),
        ),
      ),
    );
  }

  /// What it would do, then once, for good, or not.
  List<Widget> _permission(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final input = widget.question.input;
    final what = switch (input) {
      {'command': final String command} => command,
      {'file_path': final String path} => path,
      {'url': final String url} => url,
      _ => const JsonEncoder.withIndent('  ').convert(input),
    };
    final note = switch (input) {
      {'description': final String d} when d.trim().isNotEmpty => d.trim(),
      _ => null,
    };
    Widget button(
      String label,
      String decision, {
      bool primary = false,
    }) => Padding(
      padding: const EdgeInsets.only(top: 6),
      child: primary
          ? FilledButton(
              key: Key('question-$decision'),
              onPressed: _sending ? null : () => _send({'decision': decision}),
              child: Text(label),
            )
          : OutlinedButton(
              key: Key('question-$decision'),
              onPressed: _sending ? null : () => _send({'decision': decision}),
              child: Text(label),
            ),
    );
    return [
      if (note != null)
        Padding(
          padding: const EdgeInsets.only(bottom: 6),
          child: Text(
            note,
            style: context.typo.sansBody.copyWith(
              fontSize: BayaType.footnote,
              color: colors.muted2,
            ),
          ),
        ),
      Container(
        constraints: const BoxConstraints(maxHeight: 180),
        padding: const EdgeInsets.all(10),
        decoration: BoxDecoration(
          color: colors.codeBg,
          border: Border.all(color: colors.border),
          borderRadius: BorderRadius.circular(12),
        ),
        child: SingleChildScrollView(
          child: SelectableText(
            what,
            key: const Key('question-what'),
            style: codeTextStyle(
              context,
              size: 12,
            ).copyWith(color: colors.text),
          ),
        ),
      ),
      const SizedBox(height: 4),
      button(l10n.allowOnce, 'allow', primary: true),
      if (widget.question.always) button(l10n.allowAlways, 'always'),
      button(l10n.decline, 'deny'),
    ];
  }

  /// Each question, its options as rows to pick, and a line for own words.
  List<Widget> _questions(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final answers = _answers;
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
      FilledButton(
        key: const Key('question-submit'),
        onPressed: _sending || answers == null
            ? null
            : () => _send({'answers': answers}),
        child: Text(l10n.submitAnswers),
      ),
    ];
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
