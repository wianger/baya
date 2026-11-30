/// Host observability & Token/Cost dashboard backed by `_baya/observability`.
///
/// Visualizes CPU / RAM / uptime, transport RTT / PQ / Deflate savings,
/// aggregate Token usage + estimated USD cost, and per-session context
/// pressure bars with ≥80% warnings.
library;

import 'dart:async';

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/data/hosts/hosts.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:app/ui/home/viewmodels/home_viewmodel.dart';
import 'package:app/ui/workspaces/session_actions.dart';
import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:provider/provider.dart';

Future<void> openObservabilityPage(
  BuildContext context, {
  String? initialHostKey,
}) => Navigator.of(context).push(
  MaterialPageRoute<void>(
    builder: (_) => ObservabilityPage(initialHostKey: initialHostKey),
  ),
);

class ObservabilityPage extends StatefulWidget {
  const ObservabilityPage({super.key, this.initialHostKey});

  final String? initialHostKey;

  @override
  State<ObservabilityPage> createState() => _ObservabilityPageState();
}

class _ObservabilityPageState extends State<ObservabilityPage> {
  String? _hostKey;
  Map<String, dynamic>? _snapshot;
  bool _loading = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _hostKey = widget.initialHostKey;
    WidgetsBinding.instance.addPostFrameCallback((_) => unawaited(_refresh()));
  }

  HostConnection? _resolveHost(Hosts hosts) {
    final all = hosts.all;
    if (all.isEmpty) return null;
    if (_hostKey != null) {
      final match = hosts.byKey(_hostKey);
      if (match != null) return match;
    }
    return all.where((h) => h.isOnline).firstOrNull ?? all.first;
  }

  Future<void> _refresh() async {
    if (!mounted) return;
    final hosts = context.read<Hosts>();
    final host = _resolveHost(hosts);
    if (host == null) return;
    setState(() {
      _hostKey = host.key;
      _loading = true;
      _error = null;
    });
    if (!host.isOnline) {
      setState(() {
        _loading = false;
        _snapshot = null;
        _error = context.l10n.hostOfflineNotice(host.host.label);
      });
      return;
    }
    try {
      await host.measureRtt();
      final data = await host.call(
        '_baya/observability',
        const {},
        const Duration(seconds: 10),
      );
      if (!mounted) return;
      setState(() {
        _snapshot = data;
        _loading = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _loading = false;
        _error = '$e';
      });
    }
  }

  Future<void> _jumpToSession(HostConnection host, String sessionId) async {
    final vm = context.read<HomeViewModel>();
    await vm.selectDevice(host.key);
    if (!mounted) return;
    final item = vm.allItems
        .where((i) => i.peer.remoteEpk == host.key && i.sessionId == sessionId)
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
    final selectedHost = _resolveHost(hosts);

    final l10n = context.l10n;
    return Scaffold(
      backgroundColor: colors.bg,
      appBar: BayaHeader(
        title: l10n.observabilityTitle,
        subtitle: selectedHost?.host.label ?? l10n.observabilitySubtitle,
        actions: [
          HeaderAction(
            icon: LucideIcons.refreshCw,
            tooltip: l10n.refreshMetrics,
            onPressed: _loading ? null : () => unawaited(_refresh()),
          ),
        ],
      ),
      body: RefreshIndicator(
        onRefresh: _refresh,
        child: ListView(
          padding: const EdgeInsets.fromLTRB(16, 12, 16, 28),
          children: [
            if (allHosts.length > 1) ...[
              SingleChildScrollView(
                scrollDirection: Axis.horizontal,
                child: Row(
                  children: [
                    for (final h in allHosts)
                      Padding(
                        padding: const EdgeInsets.only(right: 8),
                        child: ChoiceChip(
                          label: Text(
                            '${h.host.label}${h.isOnline ? '' : ' (${l10n.statusOffline})'}',
                          ),
                          selected: selectedHost?.key == h.key,
                          onSelected: (_) {
                            setState(() {
                              _hostKey = h.key;
                              _snapshot = null;
                            });
                            unawaited(_refresh());
                          },
                        ),
                      ),
                  ],
                ),
              ),
              const SizedBox(height: 12),
            ],
            if (_loading && _snapshot == null)
              const Padding(
                padding: EdgeInsets.symmetric(vertical: 48),
                child: Center(child: CircularProgressIndicator(strokeWidth: 2)),
              )
            else if (_error != null && _snapshot == null)
              BayaSurface(
                padding: const EdgeInsets.all(18),
                child: Text(
                  _error!,
                  style: typo.sansBody.copyWith(color: colors.warning),
                ),
              )
            else if (_snapshot != null && selectedHost != null) ...[
              _buildUsageSummaryCard(context, _snapshot!),
              const SizedBox(height: 12),
              _buildTransportCard(context, selectedHost, _snapshot!),
              const SizedBox(height: 12),
              _buildHostHealthCard(context, _snapshot!),
              const SizedBox(height: 16),
              _buildSessionCostList(context, selectedHost, _snapshot!),
            ],
          ],
        ),
      ),
    );
  }

  Widget _buildUsageSummaryCard(
    BuildContext context,
    Map<String, dynamic> snap,
  ) {
    final colors = context.colors;
    final usage = _asMap(snap['usage']);
    final active = _asInt(usage['activeSessions']);
    final working = _asInt(usage['workingSessions']);
    final blocked = _asInt(usage['blockedSessions']);
    final tokens = _asInt(usage['totalContextTokens']);
    final cost = _asDouble(usage['totalEstimatedCostUsd']);
    final highCtx = _asInt(usage['highContextCount']);

    final l10n = context.l10n;
    return BayaSurface(
      padding: const EdgeInsets.all(16),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(LucideIcons.coins, size: 16, color: colors.accent),
              const SizedBox(width: 6),
              Text(
                l10n.tokenAndCostTitle,
                style: context.typo.sansBody.copyWith(
                  fontWeight: FontWeight.w600,
                  color: colors.text,
                ),
              ),
              const Spacer(),
              if (highCtx > 0)
                _Pill(
                  label: l10n.highContextSessions(highCtx),
                  color: colors.warning,
                ),
            ],
          ),
          const SizedBox(height: 14),
          Row(
            children: [
              Expanded(
                child: _KpiMetric(
                  label: l10n.activeContextTokens,
                  value: _formatTokens(tokens),
                  color: colors.text,
                ),
              ),
              Expanded(
                child: _KpiMetric(
                  label: l10n.estimatedCostUsd,
                  value: '\$${cost.toStringAsFixed(3)}',
                  color: colors.accent,
                ),
              ),
            ],
          ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            children: [
              _Pill(label: l10n.activeCountPill(active), color: colors.muted),
              _Pill(
                label: l10n.workingCountPill(working),
                color: colors.working,
              ),
              if (blocked > 0)
                _Pill(
                  label: l10n.blockedCountPill(blocked),
                  color: colors.warning,
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildTransportCard(
    BuildContext context,
    HostConnection host,
    Map<String, dynamic> snap,
  ) {
    final colors = context.colors;
    final l10n = context.l10n;
    final net = _asMap(snap['transport']);
    final rtt = host.rttMs ?? _asIntOrNull(net['lastRttMs']);
    final savedPct = _asInt(net['compressionSavedPct']);
    final txBytes = _asInt(net['bytesSent']);
    final rxBytes = _asInt(net['bytesReceived']);

    return BayaSurface(
      padding: const EdgeInsets.all(16),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(LucideIcons.radio, size: 16, color: colors.success),
              const SizedBox(width: 6),
              Text(
                l10n.transportSecurityTitle,
                style: context.typo.sansBody.copyWith(
                  fontWeight: FontWeight.w600,
                  color: colors.text,
                ),
              ),
            ],
          ),
          const SizedBox(height: 10),
          Wrap(
            spacing: 6,
            runSpacing: 6,
            children: [
              _Pill(label: host.routeKind, color: colors.accent),
              if (host.isQuic)
                _Pill(label: l10n.quicMultiStreamLabel, color: colors.success),
              if (rtt != null)
                _Pill(
                  label: 'RTT ${rtt}ms',
                  color: rtt < 80
                      ? colors.success
                      : rtt < 250
                      ? colors.warning
                      : colors.error,
                ),
              _Pill(
                label: host.isPostQuantum
                    ? 'Noise_IKpq (ML-KEM-768)'
                    : 'Noise_IK',
                color: host.isPostQuantum ? colors.success : colors.muted,
              ),
              _Pill(
                label: host.isCompressed
                    ? l10n.deflateSavedPct(savedPct)
                    : l10n.uncompressedLabel,
                color: host.isCompressed ? colors.accent : colors.muted,
              ),
              _Pill(label: l10n.priorityMuxLabel, color: colors.muted),
            ],
          ),
          const SizedBox(height: 10),
          Text(
            'Host TX ${_formatBytes(txBytes)} · RX ${_formatBytes(rxBytes)}',
            style: context.typo.monoSmall.copyWith(
              fontSize: 11.5,
              color: colors.muted,
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildHostHealthCard(BuildContext context, Map<String, dynamic> snap) {
    final colors = context.colors;
    final l10n = context.l10n;
    final h = _asMap(snap['host']);
    final cpuPct = _asInt(h['cpuUsagePct']);
    final memPct = _asInt(h['memoryUsedPct']);
    final memUsed = _asInt(h['memoryUsedBytes']);
    final memTotal = _asInt(h['memoryTotalBytes']);
    final rss = _asInt(h['processRssBytes']);
    final cpuCount = _asInt(h['cpuCount']);
    final load1m = _asDouble(h['loadAvg1m']);
    final uptimeSec = _asInt(h['processUptimeSec']);
    final version = h['version'] as String? ?? '';
    final nodeVer = h['nodeVersion'] as String? ?? '';
    final osLabel = '${h['platform'] ?? ''}/${h['arch'] ?? ''}';

    return BayaSurface(
      padding: const EdgeInsets.all(16),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(LucideIcons.cpu, size: 16, color: colors.accent),
              const SizedBox(width: 6),
              Expanded(
                child: Text(
                  l10n.hostHealthTitle('${h['hostname'] ?? ''}'),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: context.typo.sansBody.copyWith(
                    fontWeight: FontWeight.w600,
                    color: colors.text,
                  ),
                ),
              ),
              Text(
                'v$version',
                style: context.typo.monoSmall.copyWith(
                  fontSize: 11.5,
                  color: colors.muted,
                ),
              ),
            ],
          ),
          const SizedBox(height: 12),
          _GaugeBar(
            label: 'CPU ($cpuCount cores · load ${load1m.toStringAsFixed(2)})',
            pct: cpuPct,
          ),
          const SizedBox(height: 10),
          _GaugeBar(
            label: l10n.memoryUsageLabel(
              _formatBytes(memUsed),
              _formatBytes(memTotal),
            ),
            pct: memPct,
          ),
          const SizedBox(height: 10),
          Text(
            l10n.hostRuntimeSummary(
              osLabel,
              nodeVer,
              _formatBytes(rss),
              _formatDuration(uptimeSec),
            ),
            style: context.typo.monoSmall.copyWith(
              fontSize: 11.5,
              color: colors.muted,
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildSessionCostList(
    BuildContext context,
    HostConnection host,
    Map<String, dynamic> snap,
  ) {
    final colors = context.colors;
    final l10n = context.l10n;
    final usage = _asMap(snap['usage']);
    final rawList = usage['sessions'];
    final sessions = [
      if (rawList is List)
        for (final item in rawList)
          if (item is Map) item.cast<String, dynamic>(),
    ];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Padding(
          padding: const EdgeInsets.only(left: 4, bottom: 8),
          child: Text(
            l10n.sessionContextTitle(sessions.length),
            style: context.typo.sansBody.copyWith(
              fontSize: 13,
              fontWeight: FontWeight.w600,
              color: colors.text,
            ),
          ),
        ),
        if (sessions.isEmpty)
          BayaSurface(
            radius: 14,
            padding: const EdgeInsets.all(14),
            child: Text(
              l10n.noActiveHostSessions,
              style: context.typo.sansBody.copyWith(color: colors.muted),
            ),
          )
        else
          for (final s in sessions)
            Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: _SessionTelemetryRow(
                data: s,
                onTap: () {
                  final sid = s['sessionId'] as String?;
                  if (sid != null) unawaited(_jumpToSession(host, sid));
                },
              ),
            ),
      ],
    );
  }
}

class _SessionTelemetryRow extends StatelessWidget {
  const _SessionTelemetryRow({required this.data, required this.onTap});

  final Map<String, dynamic> data;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final title = data['title'] as String? ?? 'Session';
    final agent = data['agent'] as String? ?? '';
    final model = data['model'] as String?;
    final used = _asInt(data['contextUsed']);
    final window = _asInt(data['contextWindow']);
    final pct = _asInt(data['contextPct']);
    final warn = data['highContextWarning'] == true;
    final cost = _asDouble(data['estimatedCostUsd']);
    final barColor = pct >= 90
        ? colors.error
        : warn
        ? colors.warning
        : colors.accent;

    return BayaSurface(
      radius: 14,
      padding: const EdgeInsets.all(14),
      child: InkWell(
        onTap: onTap,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Expanded(
                  child: Text(
                    title,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.typo.sansBody.copyWith(
                      fontWeight: FontWeight.w600,
                      color: colors.text,
                    ),
                  ),
                ),
                const SizedBox(width: 8),
                Text(
                  '\$${cost.toStringAsFixed(3)}',
                  style: context.typo.monoSmall.copyWith(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: colors.accent,
                  ),
                ),
              ],
            ),
            const SizedBox(height: 4),
            Text(
              '$agent${model != null && model.isNotEmpty ? ' · $model' : ''}',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: context.typo.monoSmall.copyWith(
                fontSize: 11.5,
                color: colors.muted,
              ),
            ),
            const SizedBox(height: 8),
            ClipRRect(
              borderRadius: BorderRadius.circular(4),
              child: LinearProgressIndicator(
                value: window > 0 ? (pct / 100).clamp(0.0, 1.0) : 0,
                minHeight: 6,
                backgroundColor: colors.border.withValues(alpha: 0.4),
                valueColor: AlwaysStoppedAnimation(barColor),
              ),
            ),
            const SizedBox(height: 4),
            Row(
              children: [
                Text(
                  window > 0
                      ? '${_formatTokens(used)} / ${_formatTokens(window)} ($pct%)'
                      : '${_formatTokens(used)} tokens',
                  style: context.typo.monoSmall.copyWith(
                    fontSize: 11,
                    color: warn ? colors.warning : colors.muted,
                  ),
                ),
                const Spacer(),
                if (warn)
                  Text(
                    context.l10n.suggestCompact,
                    style: context.typo.sansBody.copyWith(
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                      color: colors.warning,
                    ),
                  ),
              ],
            ),
          ],
        ),
      ),
    );
  }
}

class _GaugeBar extends StatelessWidget {
  const _GaugeBar({required this.label, required this.pct});

  final String label;
  final int pct;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final clamped = pct.clamp(0, 100);
    final barColor = clamped >= 85
        ? colors.error
        : clamped >= 65
        ? colors.warning
        : colors.success;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Expanded(
              child: Text(
                label,
                style: context.typo.sansBody.copyWith(
                  fontSize: 12.5,
                  color: colors.text,
                ),
              ),
            ),
            Text(
              '$clamped%',
              style: context.typo.monoSmall.copyWith(
                fontSize: 12,
                fontWeight: FontWeight.w600,
                color: barColor,
              ),
            ),
          ],
        ),
        const SizedBox(height: 6),
        ClipRRect(
          borderRadius: BorderRadius.circular(4),
          child: LinearProgressIndicator(
            value: clamped / 100,
            minHeight: 6,
            backgroundColor: colors.border.withValues(alpha: 0.4),
            valueColor: AlwaysStoppedAnimation(barColor),
          ),
        ),
      ],
    );
  }
}

class _KpiMetric extends StatelessWidget {
  const _KpiMetric({
    required this.label,
    required this.value,
    required this.color,
  });

  final String label;
  final String value;
  final Color color;

  @override
  Widget build(BuildContext context) => Column(
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [
      Text(
        value,
        style: context.typo.monoSmall.copyWith(
          fontSize: 20,
          fontWeight: FontWeight.w700,
          color: color,
        ),
      ),
      const SizedBox(height: 2),
      Text(
        label,
        style: context.typo.sansBody.copyWith(
          fontSize: 11.5,
          color: context.colors.muted,
        ),
      ),
    ],
  );
}

class _Pill extends StatelessWidget {
  const _Pill({required this.label, required this.color});

  final String label;
  final Color color;

  @override
  Widget build(BuildContext context) => Container(
    padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
    decoration: BoxDecoration(
      color: color.withValues(alpha: 0.14),
      borderRadius: BorderRadius.circular(8),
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

Map<String, dynamic> _asMap(Object? raw) =>
    raw is Map ? raw.cast<String, dynamic>() : const {};

int _asInt(Object? raw) => (raw as num?)?.toInt() ?? 0;

int? _asIntOrNull(Object? raw) => (raw as num?)?.toInt();

double _asDouble(Object? raw) => (raw as num?)?.toDouble() ?? 0;

String _formatTokens(int n) {
  if (n >= 1000000) return '${(n / 1000000).toStringAsFixed(2)}M';
  if (n >= 1000) return '${(n / 1000).toStringAsFixed(1)}K';
  return '$n';
}

String _formatBytes(int bytes) {
  if (bytes >= 1024 * 1024 * 1024) {
    return '${(bytes / (1024 * 1024 * 1024)).toStringAsFixed(1)} GB';
  }
  if (bytes >= 1024 * 1024) {
    return '${(bytes / (1024 * 1024)).toStringAsFixed(1)} MB';
  }
  if (bytes >= 1024) return '${(bytes / 1024).toStringAsFixed(1)} KB';
  return '$bytes B';
}

String _formatDuration(int seconds) {
  final h = seconds ~/ 3600;
  final m = (seconds % 3600) ~/ 60;
  if (h > 0) return '${h}h ${m}m';
  return '${m}m';
}
