/// Bottom sheet inspecting workspace slash commands, installed Skills, and
/// configured MCP servers discovered by the host via `_baya/agent_tools`.
library;

import 'dart:async';

import 'package:app/data/hosts/session_controller.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

Future<String?> showAgentToolsSheet(
  BuildContext context,
  SessionController session,
) {
  unawaited(session.refreshAgentTools());
  return showModalBottomSheet<String>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    backgroundColor: Colors.transparent,
    builder: (ctx) => _AgentToolsSheet(session: session),
  );
}

class _AgentToolsSheet extends StatelessWidget {
  const _AgentToolsSheet({required this.session});

  final SessionController session;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final typo = context.typo;
    return ListenableBuilder(
      listenable: session,
      builder: (context, _) {
        final commands = session.commands;
        final skills = session.discoveredSkills;
        final mcpServers = session.mcpServers;
        return DraggableScrollableSheet(
          initialChildSize: 0.72,
          minChildSize: 0.45,
          maxChildSize: 0.92,
          expand: false,
          builder: (context, scroll) => Container(
            decoration: BoxDecoration(
              color: colors.surface,
              borderRadius: const BorderRadius.vertical(
                top: Radius.circular(24),
              ),
              border: Border(
                top: BorderSide(color: colors.border.withValues(alpha: 0.6)),
              ),
            ),
            child: Column(
              children: [
                const SizedBox(height: 10),
                Container(
                  width: 36,
                  height: 4,
                  decoration: BoxDecoration(
                    color: colors.border,
                    borderRadius: BorderRadius.circular(BayaRadius.xs),
                  ),
                ),
                Padding(
                  padding: const EdgeInsets.fromLTRB(20, 14, 12, 8),
                  child: Row(
                    children: [
                      Icon(LucideIcons.wrench, size: 18, color: colors.accent),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          context.l10n.agentToolsTitle,
                          style: typo.sansBody.copyWith(
                            fontSize: BayaType.callout,
                            fontWeight: FontWeight.w600,
                            color: colors.text,
                          ),
                        ),
                      ),
                      IconButton(
                        tooltip: context.l10n.refresh,
                        onPressed: () => unawaited(session.refreshAgentTools()),
                        icon: Icon(
                          LucideIcons.refreshCw,
                          size: 18,
                          color: colors.muted,
                        ),
                      ),
                    ],
                  ),
                ),
                Expanded(
                  child: ListView(
                    controller: scroll,
                    padding: const EdgeInsets.fromLTRB(16, 4, 16, 24),
                    children: [
                      _SectionTitle(
                        title: context.l10n.mcpServersSection(
                          mcpServers.length,
                        ),
                        icon: LucideIcons.plug,
                      ),
                      if (mcpServers.isEmpty)
                        _EmptyNote(text: context.l10n.noMcpServersFound)
                      else
                        for (final server in mcpServers)
                          _McpTile(server: server),
                      const SizedBox(height: 16),
                      _SectionTitle(
                        title: context.l10n.installedSkillsSection(
                          skills.length,
                        ),
                        icon: LucideIcons.sparkles,
                      ),
                      if (skills.isEmpty)
                        _EmptyNote(text: context.l10n.noSkillsFound)
                      else
                        Wrap(
                          spacing: 8,
                          runSpacing: 8,
                          children: [
                            for (final skill in skills)
                              ActionChip(
                                label: Text('/${skill.name}'),
                                tooltip: skill.description,
                                onPressed: () =>
                                    Navigator.of(context).pop('/${skill.name}'),
                              ),
                          ],
                        ),
                      const SizedBox(height: 16),
                      _SectionTitle(
                        title: context.l10n.slashCommandsSection(
                          commands.length,
                        ),
                        icon: LucideIcons.terminal,
                      ),
                      for (final cmd in commands)
                        Padding(
                          padding: const EdgeInsets.only(bottom: 6),
                          child: BayaSurface(
                            radius: 12,
                            padding: const EdgeInsets.symmetric(
                              horizontal: 12,
                              vertical: 10,
                            ),
                            child: InkWell(
                              onTap: () =>
                                  Navigator.of(context).pop('/${cmd.name}'),
                              child: Row(
                                children: [
                                  Text(
                                    '/${cmd.name}',
                                    style: typo.monoSmall.copyWith(
                                      color: colors.accent,
                                      fontWeight: FontWeight.w600,
                                    ),
                                  ),
                                  const SizedBox(width: 10),
                                  Expanded(
                                    child: Text(
                                      cmd.description,
                                      maxLines: 2,
                                      overflow: TextOverflow.ellipsis,
                                      style: typo.sansBody.copyWith(
                                        fontSize: BayaType.caption,
                                        color: colors.muted,
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                    ],
                  ),
                ),
              ],
            ),
          ),
        );
      },
    );
  }
}

class _SectionTitle extends StatelessWidget {
  const _SectionTitle({required this.title, required this.icon});

  final String title;
  final IconData icon;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: Row(
        children: [
          Icon(icon, size: 15, color: colors.muted),
          const SizedBox(width: 6),
          Text(
            title,
            style: context.typo.sansBody.copyWith(
              fontSize: BayaType.footnote,
              fontWeight: FontWeight.w600,
              color: colors.text,
            ),
          ),
        ],
      ),
    );
  }
}

class _EmptyNote extends StatelessWidget {
  const _EmptyNote({required this.text});

  final String text;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 6),
    child: Text(
      text,
      style: context.typo.sansBody.copyWith(
        fontSize: BayaType.caption,
        color: context.colors.muted,
      ),
    ),
  );
}

class _McpTile extends StatelessWidget {
  const _McpTile({required this.server});

  final Map<String, dynamic> server;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final name = server['name'] as String? ?? 'unknown';
    final transport = server['transport'] as String? ?? 'stdio';
    final target = server['target'] as String? ?? '';
    final source = server['source'] as String? ?? '';
    final enabled = server['enabled'] != false;
    return Padding(
      padding: const EdgeInsets.only(bottom: 6),
      child: BayaSurface(
        radius: 12,
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
        child: Row(
          children: [
            Container(
              width: 8,
              height: 8,
              decoration: BoxDecoration(
                shape: BoxShape.circle,
                color: enabled ? colors.success : colors.muted,
              ),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    name,
                    style: context.typo.sansBody.copyWith(
                      fontWeight: FontWeight.w600,
                      color: colors.text,
                    ),
                  ),
                  if (target.isNotEmpty)
                    Text(
                      '$transport · $target${source.isNotEmpty ? ' ($source)' : ''}',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: context.typo.monoSmall.copyWith(
                        fontSize: BayaType.caption,
                        color: colors.muted,
                      ),
                    ),
                ],
              ),
            ),
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
              decoration: BoxDecoration(
                color: (enabled ? colors.success : colors.muted).withValues(
                  alpha: 0.14,
                ),
                borderRadius: BorderRadius.circular(BayaRadius.sm),
              ),
              child: Text(
                enabled
                    ? context.l10n.statusEnabled
                    : context.l10n.statusDisabled,
                style: context.typo.sansBody.copyWith(
                  fontSize: BayaType.caption,
                  fontWeight: FontWeight.w600,
                  color: enabled ? colors.success : colors.muted,
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
