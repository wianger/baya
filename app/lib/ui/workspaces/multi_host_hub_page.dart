/// Unified multi-host session aggregator and live host health switcher.
///
/// Displays every paired host (WSL, Windows, macOS, Linux) with live online
/// status, active route (`LAN` / `Tailnet` / `Tunnel`), RTT, PQ/Deflate
/// transport badges, pending offline outbox count, and a unified session list
/// across all hosts for 1-tap switching.
library;

import 'dart:async';

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/data/hosts/hosts.dart';
import 'package:app/data/hosts/offline_outbox.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:app/ui/home/viewmodels/home_viewmodel.dart';
import 'package:app/ui/observability/observability_page.dart';
import 'package:app/ui/workspaces/session_actions.dart';
import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:provider/provider.dart';

Future<void> openMultiHostHub(BuildContext context) => Navigator.of(context)
    .push(MaterialPageRoute<void>(builder: (_) => const MultiHostHubPage()));

class MultiHostHubPage extends StatefulWidget {
  const MultiHostHubPage({super.key});

  @override
  State<MultiHostHubPage> createState() => _MultiHostHubPageState();
}

enum _StatusFilter { all, working, blocked }

class _MultiHostHubPageState extends State<MultiHostHubPage> {
  String? _selectedHostKey;
  _StatusFilter _filter = _StatusFilter.all;

  @override
  void initState() {
    super.initState();
    unawaited(OfflineOutbox.instance.ensureLoaded());
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      for (final h in context.read<Hosts>().all) {
        if (h.isOnline) unawaited(h.measureRtt());
      }
    });
  }

  Future<void> _openSession(HostedSession entry) async {
    final vm = context.read<HomeViewModel>();
    await vm.selectDevice(entry.hostKey);
    if (!mounted) return;
    final item = vm.allItems
        .where(
          (i) =>
              i.peer.remoteEpk == entry.hostKey &&
              i.sessionId == entry.sessionId,
        )
        .firstOrNull;
    if (item != null) {
      Navigator.of(context).pop();
      await openSession(context, item);
    }
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final typo = context.typo;
    final hosts = context.watch<Hosts>();
    final allHosts = hosts.all;
    final onlineCount = allHosts.where((h) => h.isOnline).length;
    final sessions =
        hosts.sessions.where((entry) {
          if (_selectedHostKey != null && entry.hostKey != _selectedHostKey) {
            return false;
          }
          return switch (_filter) {
            _StatusFilter.all => true,
            _StatusFilter.working => entry.session.working,
            _StatusFilter.blocked => entry.session.waitingForAnswer,
          };
        }).toList()..sort((a, b) {
          int rank(HostedSession s) => s.session.waitingForAnswer
              ? 0
              : s.session.working
              ? 1
              : 2;
          final r = rank(a).compareTo(rank(b));
          if (r != 0) return r;
          return (b.session.updatedAt ?? DateTime(0)).compareTo(
            a.session.updatedAt ?? DateTime(0),
          );
        });

    final l10n = context.l10n;
    return Scaffold(
      backgroundColor: colors.bg,
      appBar: BayaHeader(
        title: l10n.multiHostHub,
        subtitle: l10n.multiHostSummary(
          onlineCount,
          allHosts.length,
          sessions.length,
        ),
        actions: [
          HeaderAction(
            icon: LucideIcons.gauge,
            tooltip: l10n.observabilityTitle,
            onPressed: () => unawaited(openObservabilityPage(context)),
          ),
          HeaderAction(
            icon: LucideIcons.refreshCw,
            tooltip: l10n.refreshAllHosts,
            onPressed: () {
              hosts.reconnectAll();
              for (final h in allHosts) {
                if (h.isOnline) {
                  unawaited(h.refreshSessions());
                  unawaited(h.measureRtt());
                  unawaited(h.flushOutbox());
                }
              }
            },
          ),
        ],
      ),
      body: ListenableBuilder(
        listenable: OfflineOutbox.instance,
        builder: (context, _) => ListView(
          padding: const EdgeInsets.fromLTRB(16, 12, 16, 28),
          children: [
            // Paired host cards
            SizedBox(
              height: 112,
              child: ListView.separated(
                scrollDirection: Axis.horizontal,
                itemCount: allHosts.length + 1,
                separatorBuilder: (_, _) => const SizedBox(width: 10),
                itemBuilder: (context, index) {
                  if (index == 0) {
                    final selected = _selectedHostKey == null;
                    return _AllHostsCard(
                      totalHosts: allHosts.length,
                      onlineHosts: onlineCount,
                      totalSessions: hosts.sessions.length,
                      outboxCount: OfflineOutbox.instance.all.length,
                      selected: selected,
                      onTap: () => setState(() => _selectedHostKey = null),
                    );
                  }
                  final h = allHosts[index - 1];
                  return _HostCard(
                    host: h,
                    selected: _selectedHostKey == h.key,
                    onTap: () => setState(
                      () => _selectedHostKey = _selectedHostKey == h.key
                          ? null
                          : h.key,
                    ),
                  );
                },
              ),
            ),
            const SizedBox(height: 14),
            // Activity filter pills
            Row(
              children: [
                _FilterChip(
                  label: l10n.filterAll,
                  selected: _filter == _StatusFilter.all,
                  onTap: () => setState(() => _filter = _StatusFilter.all),
                ),
                const SizedBox(width: 8),
                _FilterChip(
                  label: l10n.filterWorking,
                  selected: _filter == _StatusFilter.working,
                  onTap: () => setState(() => _filter = _StatusFilter.working),
                ),
                const SizedBox(width: 8),
                _FilterChip(
                  label: l10n.filterBlocked,
                  selected: _filter == _StatusFilter.blocked,
                  onTap: () => setState(() => _filter = _StatusFilter.blocked),
                ),
              ],
            ),
            const SizedBox(height: 14),
            if (sessions.isEmpty)
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 48),
                child: Center(
                  child: Text(
                    l10n.noMatchingSessions,
                    style: typo.sansBody.copyWith(color: colors.muted),
                  ),
                ),
              )
            else
              for (final entry in sessions)
                Padding(
                  padding: const EdgeInsets.only(bottom: 8),
                  child: _UnifiedSessionCard(
                    entry: entry,
                    outboxCount: OfflineOutbox.instance.countForSession(
                      entry.hostKey,
                      entry.sessionId,
                    ),
                    onTap: () => unawaited(_openSession(entry)),
                  ),
                ),
          ],
        ),
      ),
    );
  }
}

class _AllHostsCard extends StatelessWidget {
  const _AllHostsCard({
    required this.totalHosts,
    required this.onlineHosts,
    required this.totalSessions,
    required this.outboxCount,
    required this.selected,
    required this.onTap,
  });

  final int totalHosts;
  final int onlineHosts;
  final int totalSessions;
  final int outboxCount;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return InkWell(
      borderRadius: BorderRadius.circular(16),
      onTap: onTap,
      child: Container(
        width: 146,
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          color: selected
              ? colors.accent.withValues(alpha: 0.14)
              : colors.surface,
          borderRadius: BorderRadius.circular(16),
          border: Border.all(
            color: selected ? colors.accent : colors.border,
            width: selected ? 1.5 : 1,
          ),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Icon(LucideIcons.layers, size: 15, color: colors.accent),
                const SizedBox(width: 6),
                Text(
                  context.l10n.allHostsLabel,
                  style: context.typo.sansBody.copyWith(
                    fontWeight: FontWeight.w600,
                    color: colors.text,
                  ),
                ),
              ],
            ),
            const Spacer(),
            Text(
              context.l10n.hostsOnlineRatio(onlineHosts, totalHosts),
              style: context.typo.monoSmall.copyWith(
                fontSize: 12,
                color: colors.success,
              ),
            ),
            const SizedBox(height: 2),
            Text(
              '${context.l10n.sessionsCountShort(totalSessions)}${outboxCount > 0 ? ' · ${context.l10n.offlineQueuedCount(outboxCount)}' : ''}',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: context.typo.sansBody.copyWith(
                fontSize: 11.5,
                color: colors.muted,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _HostCard extends StatelessWidget {
  const _HostCard({
    required this.host,
    required this.selected,
    required this.onTap,
  });

  final HostConnection host;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final online = host.isOnline;
    final outbox = host.pendingOutboxCount;
    return InkWell(
      borderRadius: BorderRadius.circular(16),
      onTap: onTap,
      child: Container(
        width: 186,
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          color: selected
              ? colors.accent.withValues(alpha: 0.14)
              : colors.surface,
          borderRadius: BorderRadius.circular(16),
          border: Border.all(
            color: selected ? colors.accent : colors.border,
            width: selected ? 1.5 : 1,
          ),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Container(
                  width: 8,
                  height: 8,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: online ? colors.success : colors.warning,
                  ),
                ),
                const SizedBox(width: 6),
                Expanded(
                  child: Text(
                    host.host.label,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.typo.sansBody.copyWith(
                      fontWeight: FontWeight.w600,
                      color: colors.text,
                    ),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 6),
            Wrap(
              spacing: 4,
              runSpacing: 4,
              children: [
                _MiniTag(
                  label: online ? host.routeKind : context.l10n.statusOffline,
                  color: online ? colors.accent : colors.warning,
                ),
                if (online && host.rttMs != null)
                  _MiniTag(label: '${host.rttMs}ms', color: colors.success),
                if (online && host.isPostQuantum)
                  _MiniTag(label: 'PQ', color: colors.accent),
                if (online && host.isCompressed)
                  _MiniTag(label: 'Zlib', color: colors.muted),
              ],
            ),
            const Spacer(),
            Text(
              '${context.l10n.sessionsCountShort(host.sessions.length)}${outbox > 0 ? ' · ${context.l10n.offlineQueuedCount(outbox)}' : ''}',
              style: context.typo.sansBody.copyWith(
                fontSize: 11.5,
                color: colors.muted,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _MiniTag extends StatelessWidget {
  const _MiniTag({required this.label, required this.color});

  final String label;
  final Color color;

  @override
  Widget build(BuildContext context) => Container(
    padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
    decoration: BoxDecoration(
      color: color.withValues(alpha: 0.14),
      borderRadius: BorderRadius.circular(6),
    ),
    child: Text(
      label,
      style: context.typo.monoSmall.copyWith(
        fontSize: 10.5,
        fontWeight: FontWeight.w600,
        color: color,
      ),
    ),
  );
}

class _FilterChip extends StatelessWidget {
  const _FilterChip({
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return ChoiceChip(
      label: Text(label),
      selected: selected,
      onSelected: (_) => onTap(),
      selectedColor: colors.accent.withValues(alpha: 0.18),
      labelStyle: context.typo.sansBody.copyWith(
        fontSize: 12.5,
        fontWeight: selected ? FontWeight.w600 : FontWeight.w500,
        color: selected ? colors.accent : colors.text,
      ),
    );
  }
}

class _UnifiedSessionCard extends StatelessWidget {
  const _UnifiedSessionCard({
    required this.entry,
    required this.outboxCount,
    required this.onTap,
  });

  final HostedSession entry;
  final int outboxCount;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final s = entry.session;
    final statusColor = s.waitingForAnswer
        ? colors.warning
        : s.working
        ? colors.working
        : entry.live
        ? colors.success
        : colors.muted;
    final l10n = context.l10n;
    final statusText = s.waitingForAnswer
        ? l10n.statusBlocked
        : s.working
        ? l10n.statusWorking
        : entry.live
        ? l10n.statusReady
        : l10n.statusOffline;
    return BayaSurface(
      radius: 14,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 12),
      child: InkWell(
        onTap: onTap,
        child: Row(
          children: [
            Container(
              width: 8,
              height: 8,
              decoration: BoxDecoration(
                shape: BoxShape.circle,
                color: statusColor,
              ),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    s.title.isNotEmpty ? s.title : s.sessionId,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.typo.sansBody.copyWith(
                      fontWeight: FontWeight.w600,
                      color: colors.text,
                    ),
                  ),
                  const SizedBox(height: 4),
                  Wrap(
                    spacing: 6,
                    runSpacing: 4,
                    children: [
                      _MiniTag(
                        label: entry.host.host.label,
                        color: colors.accent,
                      ),
                      if (s.agentName.isNotEmpty)
                        _MiniTag(label: s.agentName, color: colors.muted),
                      if (s.paneWorkspace != null &&
                          s.paneWorkspace!.isNotEmpty)
                        _MiniTag(label: s.paneWorkspace!, color: colors.muted),
                      if (outboxCount > 0)
                        _MiniTag(
                          label: l10n.offlineQueuedCount(outboxCount),
                          color: colors.warning,
                        ),
                    ],
                  ),
                ],
              ),
            ),
            const SizedBox(width: 8),
            Text(
              statusText,
              style: context.typo.sansBody.copyWith(
                fontSize: 11.5,
                fontWeight: FontWeight.w600,
                color: statusColor,
              ),
            ),
          ],
        ),
      ),
    );
  }
}
