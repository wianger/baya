/// A computer's Baya at a glance (`_baya/observability`): agents' plan limits,
/// tokens and cost,
/// the route and its encryption, CPU and memory, and each session's context,
/// laid out as the settings are: labelled groups of rows.
library;

import 'dart:async';

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/data/hosts/hosts.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_group.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/home/viewmodels/home_viewmodel.dart';
import 'package:app/ui/observability/telemetry_sparklines.dart';
import 'package:app/ui/workspaces/session_actions.dart';
import 'package:flutter/material.dart';
import 'package:intl/intl.dart';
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
  Timer? _again;

  @override
  void dispose() {
    _again?.cancel();
    super.dispose();
  }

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

  Future<void> _refresh({bool silent = false, bool force = false}) async {
    if (!mounted) return;
    _again?.cancel();
    final hosts = context.read<Hosts>();
    final host = _resolveHost(hosts);
    if (host == null) return;
    final targetKey = host.key;
    setState(() {
      _hostKey = targetKey;
      if (!silent) _loading = true;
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
        force ? const {'force': true} : const {},
        const Duration(seconds: 10),
      );
      if (!mounted || _hostKey != targetKey) return;
      setState(() {
        _snapshot = data;
        _loading = false;
      });
      // The computer is still reading agents' limits: look again shortly.
      _again?.cancel();
      if (data['quotasPending'] == true) {
        _again = Timer(
          const Duration(seconds: 15),
          () => unawaited(_refresh(silent: true)),
        );
      }
    } catch (e) {
      if (!mounted || _hostKey != targetKey) return;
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
    final l10n = context.l10n;
    final hosts = context.watch<Hosts>();
    final allHosts = hosts.all;
    final selectedHost = _resolveHost(hosts);
    final snap = _snapshot;
    return BayaTintedPage(
      child: Scaffold(
        backgroundColor: BayaTintedPage.ground(context),
        appBar: BayaHeader(
          title: l10n.observabilityTitle,
          subtitle: selectedHost?.host.label ?? l10n.observabilitySubtitle,
          actions: [
            HeaderAction(
              icon: LucideIcons.refreshCw,
              tooltip: l10n.refreshMetrics,
              onPressed: _loading
                  ? null
                  : () => unawaited(_refresh(force: true)),
            ),
          ],
        ).asAppBar(context),
        body: RefreshIndicator(
          onRefresh: () => _refresh(force: true),
          child: Center(
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 560),
              child: ListView(
                padding: const EdgeInsets.fromLTRB(16, 12, 16, 28),
                children: [
                  if (allHosts.length > 1) ...[
                    BayaSectionLabel(l10n.computer),
                    BayaGroup(
                      children: [
                        for (final h in allHosts)
                          BayaRow(
                            icon: LucideIcons.monitor,
                            label: h.host.label,
                            subtitle: h.isOnline ? null : l10n.statusOffline,
                            selected: selectedHost?.key == h.key,
                            onTap: () {
                              setState(() {
                                _hostKey = h.key;
                                _snapshot = null;
                              });
                              unawaited(_refresh());
                            },
                          ),
                      ],
                    ),
                    const SizedBox(height: 20),
                  ],
                  if (_loading && snap == null)
                    const Padding(
                      padding: EdgeInsets.symmetric(vertical: 48),
                      child: Center(
                        child: CircularProgressIndicator(strokeWidth: 2),
                      ),
                    )
                  else if (_error case final error? when snap == null)
                    BayaGroup(
                      children: [
                        BayaRow(icon: LucideIcons.triangleAlert, label: error),
                      ],
                    )
                  else if (snap != null && selectedHost != null) ...[
                    ..._quotas(context, snap),
                    ..._usage(context, snap),
                    ..._transport(context, selectedHost, snap),
                    ..._health(context, snap),
                    ..._sessions(context, selectedHost, snap),
                  ],
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  /// Each agent's plan limits: how much of each window is used, and when it
  /// starts over.
  List<Widget> _quotas(BuildContext context, Map<String, dynamic> snap) {
    final l10n = context.l10n;
    final raw = snap['quotas'];
    final quotas = [
      if (raw is List)
        for (final q in raw)
          if (q is Map) q.cast<String, dynamic>(),
    ];
    final rawStatus = snap['probeStatus'];
    final failedProbes = [
      if (rawStatus is List)
        for (final s in rawStatus)
          if (s is Map && s['status'] == 'failed') s.cast<String, dynamic>(),
    ];
    if (quotas.isEmpty && failedProbes.isEmpty) return const [];
    final locale = Localizations.localeOf(context).toLanguageTag();
    String window(int minutes) => minutes >= 1440 && minutes % 1440 == 0
        ? l10n.quotaWindowDays(minutes ~/ 1440)
        : l10n.quotaWindowHours((minutes / 60).round());
    // What an agent calls a limit, when it names more than its length: a
    // model group (Antigravity), not Claude's "Current session".
    String? named(Object? label) => switch (label) {
      final String l when l.isNotEmpty && !l.startsWith('Current ') => l,
      _ => null,
    };
    String resets(Map<String, dynamic> w) => switch ((
      _asIntOrNull(w['resetsAt']),
      w['resetsText'],
    )) {
      (final int at, _) => l10n.quotaResets(
        DateFormat.MMMd(locale)
            .add_Hm()
            .format(DateTime.fromMillisecondsSinceEpoch(at)),
      ),
      (null, final String text) when text.isNotEmpty => l10n.quotaResets(text),
      _ => '',
    };
    String length(int minutes) => switch (minutes) {
      300 => l10n.quotaFiveHour,
      10080 => l10n.quotaWeek,
      _ => window(minutes),
    };
    return [
      for (final q in quotas) ...[
        BayaSectionLabel(
          '${l10n.usageLimitsTitle} · ${_agentName(q['agent'] as String? ?? '')}',
        ),
        BayaGroup(
          children: [
            // A wallet balance (DeepSeek) instead of, or beside, windows.
            if (q['balance'] case final Map<Object?, Object?> balance)
              _BalanceRow(balance: balance.cast<String, dynamic>()),
            // One row per agent, or per model group: its 5-hour limit
            // beside its weekly one.
            for (final group in _byGroup([
              if (q['windows'] is List)
                for (final w in q['windows'] as List)
                  if (w is Map) w.cast<String, dynamic>(),
            ], named).entries)
              _QuotaRow(
                // The model group, else the plan, else the agent.
                title:
                    group.key ??
                    switch (q['plan']) {
                      final String plan when plan.isNotEmpty =>
                        plan[0].toUpperCase() + plan.substring(1),
                      _ => _agentName(q['agent'] as String? ?? ''),
                    },
                cells: [
                  for (final w in group.value)
                    (
                      label: length(_asInt(w['windowMinutes'])),
                      usedPct: _asInt(w['usedPct']),
                      left: l10n.quotaLeft(
                        100 - _asInt(w['usedPct']).clamp(0, 100),
                      ),
                      resets: resets(w),
                    ),
                ],
              ),
          ],
        ),
        const SizedBox(height: 20),
      ],
      if (failedProbes.isNotEmpty) ...[
        BayaGroup(
          children: [
            for (final fp in failedProbes)
              BayaRow(
                icon: LucideIcons.triangleAlert,
                label: _agentName(fp['agent'] as String? ?? ''),
                subtitle: (fp['error'] as String?) ?? 'probe failed',
              ),
          ],
        ),
        const SizedBox(height: 20),
      ],
    ];
  }

  /// Tokens and cost, then how many sessions are doing what.
  List<Widget> _usage(BuildContext context, Map<String, dynamic> snap) {
    final l10n = context.l10n;
    final usage = _asMap(snap['usage']);
    final active = _asInt(usage['activeSessions']);
    final working = _asInt(usage['workingSessions']);
    final blocked = _asInt(usage['blockedSessions']);
    final highCtx = _asInt(usage['highContextCount']);
    return [
      BayaSectionLabel(l10n.tokenAndCostTitle),
      BayaGroup(
        children: [
          BayaRow(
            icon: LucideIcons.coins,
            label: l10n.activeContextTokens,
            value: _formatTokens(_asInt(usage['totalContextTokens'])),
          ),
          BayaRow(
            icon: LucideIcons.receipt,
            label: l10n.estimatedCostUsd,
            value:
                '\$${_asDouble(usage['totalEstimatedCostUsd']).toStringAsFixed(3)}',
          ),
          BayaRow(
            icon: LucideIcons.layers,
            label: l10n.activeCountPill(active),
            subtitle: [
              l10n.workingCountPill(working),
              if (blocked > 0) l10n.blockedCountPill(blocked),
              if (highCtx > 0) l10n.highContextSessions(highCtx),
            ].join(' · '),
          ),
        ],
      ),
      const SizedBox(height: 20),
    ];
  }

  /// The route to the computer, its encryption and its traffic.
  List<Widget> _transport(
    BuildContext context,
    HostConnection host,
    Map<String, dynamic> snap,
  ) {
    final l10n = context.l10n;
    final net = _asMap(snap['transport']);
    final rtt = host.rttMs ?? _asIntOrNull(net['lastRttMs']);
    return [
      BayaSectionLabel(l10n.transportSecurityTitle),
      BayaGroup(
        children: [
          BayaRow(
            icon: LucideIcons.radio,
            label: host.routeKind,
            subtitle: host.isQuic ? l10n.quicMultiStreamLabel : null,
            value: rtt == null ? null : 'RTT ${rtt}ms',
          ),
          BayaRow(
            icon: LucideIcons.lock,
            label: host.isPostQuantum ? 'Noise_IKpq (ML-KEM-768)' : 'Noise_IK',
            subtitle: l10n.priorityMuxLabel,
          ),
          BayaRow(
            icon: LucideIcons.arrowDownUp,
            label: host.isCompressed
                ? l10n.deflateSavedPct(_asInt(net['compressionSavedPct']))
                : l10n.uncompressedLabel,
            subtitle:
                'TX ${_formatBytes(_asInt(net['bytesSent']))} · '
                'RX ${_formatBytes(_asInt(net['bytesReceived']))}',
            monospaceSubtitle: true,
          ),
        ],
      ),
      const SizedBox(height: 20),
    ];
  }

  /// The computer's CPU, memory, disk, GPU, 10m sparkline, and Baya runtime.
  List<Widget> _health(BuildContext context, Map<String, dynamic> snap) {
    final l10n = context.l10n;
    final h = _asMap(snap['host']);
    final loadRaw = h['loadAvg1m'];
    final loadVal = loadRaw is num ? loadRaw.toDouble() : null;
    final cpuLabel = loadVal == null
        ? 'CPU (${_asInt(h['cpuCount'])} cores)'
        : 'CPU (${_asInt(h['cpuCount'])} cores · load ${loadVal.toStringAsFixed(2)})';
    final disk = _asMap(h['disk']);
    final gpu = _asMap(h['gpu']);
    final rawHistory = snap['history'];
    final history = [
      if (rawHistory is List)
        for (final item in rawHistory)
          if (item is Map) item.cast<String, dynamic>(),
    ];
    return [
      BayaSectionLabel(l10n.hostHealthTitle('${h['hostname'] ?? ''}')),
      BayaGroup(
        children: [
          _GaugeBar(
            icon: LucideIcons.cpu,
            label: cpuLabel,
            pct: _asInt(h['cpuUsagePct']),
          ),
          _GaugeBar(
            icon: LucideIcons.memoryStick,
            label: l10n.memoryUsageLabel(
              _formatBytes(_asInt(h['memoryUsedBytes'])),
              _formatBytes(_asInt(h['memoryTotalBytes'])),
            ),
            pct: _asInt(h['memoryUsedPct']),
          ),
          if (disk.isNotEmpty)
            _GaugeBar(
              icon: LucideIcons.hardDrive,
              label:
                  'Disk (${_formatBytes(_asInt(disk['usedBytes']))} / '
                  '${_formatBytes(_asInt(disk['totalBytes']))})',
              pct: _asInt(disk['usedPct']),
            ),
          if (gpu.isNotEmpty)
            _GaugeBar(
              icon: LucideIcons.monitor,
              label: _gpuLabel(gpu),
              pct: _asInt(gpu['utilPct']),
            ),
          if (history.length >= 2) TelemetrySparklines(points: history),
          BayaRow(
            icon: LucideIcons.server,
            label: 'Baya v${h['version'] as String? ?? ''}',
            subtitle: l10n.hostRuntimeSummary(
              '${h['platform'] ?? ''}/${h['arch'] ?? ''}',
              h['nodeVersion'] as String? ?? '',
              _formatBytes(_asInt(h['processRssBytes'])),
              _formatDuration(_asInt(h['processUptimeSec'])),
            ),
            monospaceSubtitle: true,
          ),
        ],
      ),
      const SizedBox(height: 20),
    ];
  }

  static String _gpuLabel(Map<String, dynamic> gpu) {
    final name = (gpu['name'] as String? ?? 'GPU')
        .replaceFirst(RegExp(r'^NVIDIA\s+GeForce\s+', caseSensitive: false), '')
        .replaceFirst(RegExp(r'^NVIDIA\s+', caseSensitive: false), '');
    final usedMb = _asInt(gpu['memoryUsedMb']);
    final totalMb = _asInt(gpu['memoryTotalMb']);
    final temp = gpu['temperatureC'] is num
        ? ' · ${(gpu['temperatureC'] as num).round()}°C'
        : '';
    if (totalMb > 0) {
      final usedGb = (usedMb / 1024).toStringAsFixed(1);
      final totalGb = (totalMb / 1024).toStringAsFixed(1);
      return '$name · $usedGb/$totalGb GB$temp';
    }
    return '$name$temp';
  }

  /// Each session's context use; a tap opens it.
  List<Widget> _sessions(
    BuildContext context,
    HostConnection host,
    Map<String, dynamic> snap,
  ) {
    final l10n = context.l10n;
    final rawList = _asMap(snap['usage'])['sessions'];
    final sessions = [
      if (rawList is List)
        for (final item in rawList)
          if (item is Map) item.cast<String, dynamic>(),
    ];
    return [
      BayaSectionLabel(l10n.sessionContextTitle(sessions.length)),
      BayaGroup(
        children: [
          if (sessions.isEmpty)
            BayaRow(label: l10n.noActiveHostSessions)
          else
            for (final s in sessions)
              _SessionContextRow(
                data: s,
                onTap: () {
                  final sid = s['sessionId'] as String?;
                  if (sid != null) unawaited(_jumpToSession(host, sid));
                },
              ),
        ],
      ),
    ];
  }
}

/// A session in a [BayaGroup]: a row with its context use as a bar.
class _SessionContextRow extends StatelessWidget {
  const _SessionContextRow({required this.data, required this.onTap});

  final Map<String, dynamic> data;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final agent = data['agent'] as String? ?? '';
    final model = data['model'] as String?;
    final used = _asInt(data['contextUsed']);
    final window = _asInt(data['contextWindow']);
    final pct = _asInt(data['contextPct']);
    final warn = data['highContextWarning'] == true;
    return InkWell(
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 12, 16, 12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Expanded(
                  child: Text(
                    data['title'] as String? ?? 'Session',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.callout,
                      color: colors.text,
                    ),
                  ),
                ),
                const SizedBox(width: 12),
                Text(
                  '\$${_asDouble(data['estimatedCostUsd']).toStringAsFixed(3)}',
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.subhead,
                    color: colors.muted,
                  ),
                ),
              ],
            ),
            const SizedBox(height: 2),
            Text(
              [
                agent,
                if (model != null && model.isNotEmpty) model,
                if (window > 0)
                  '${_formatTokens(used)} / ${_formatTokens(window)} ($pct%)'
                else
                  '${_formatTokens(used)} tokens',
                if (warn) context.l10n.suggestCompact,
              ].join(' · '),
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: context.typo.monoSmall.copyWith(
                fontSize: BayaType.caption,
                color: warn ? colors.warning : colors.muted,
              ),
            ),
            const SizedBox(height: 8),
            _Bar(pct: window > 0 ? pct : 0, warnAt: warn ? 0 : 90),
          ],
        ),
      ),
    );
  }
}

/// A measure in a [BayaGroup]: a row's icon and label, its percentage, and
/// a bar.
class _GaugeBar extends StatelessWidget {
  const _GaugeBar({required this.icon, required this.label, required this.pct});

  final IconData icon;
  final String label;
  final int pct;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final clamped = pct.clamp(0, 100);
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 12, 16, 12),
      child: Row(
        children: [
          Icon(icon, size: 20, color: colors.text),
          const SizedBox(width: 16),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    Expanded(
                      child: Text(
                        label,
                        maxLines: 2,
                        overflow: TextOverflow.ellipsis,
                        style: context.typo.sansBody.copyWith(
                          fontSize: BayaType.callout,
                          color: colors.text,
                        ),
                      ),
                    ),
                    Text(
                      '$clamped%',
                      style: context.typo.sansBody.copyWith(
                        fontSize: BayaType.subhead,
                        color: colors.muted,
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                _Bar(pct: clamped, warnAt: 65),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

/// A percentage as a thin bar: the text colour, the warning colour from
/// [warnAt], the error colour from 85.
class _Bar extends StatelessWidget {
  const _Bar({required this.pct, required this.warnAt});

  final int pct;
  final int warnAt;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final clamped = pct.clamp(0, 100);
    final color = clamped >= 85
        ? colors.error
        : clamped >= warnAt
        ? colors.warning
        : colors.text;
    return ClipRRect(
      borderRadius: BorderRadius.circular(BayaRadius.pill),
      child: LinearProgressIndicator(
        value: clamped / 100,
        minHeight: 4,
        backgroundColor: colors.border,
        valueColor: AlwaysStoppedAnimation(color),
      ),
    );
  }
}

/// An agent's limit windows by model group (null: the agent's only one),
/// in their order, shortest window first within each.
Map<String?, List<Map<String, dynamic>>> _byGroup(
  List<Map<String, dynamic>> windows,
  String? Function(Object?) named,
) {
  final groups = <String?, List<Map<String, dynamic>>>{};
  for (final w in windows) {
    groups.putIfAbsent(named(w['label']), () => []).add(w);
  }
  for (final list in groups.values) {
    list.sort(
      (a, b) =>
          _asInt(a['windowMinutes']).compareTo(_asInt(b['windowMinutes'])),
    );
  }
  return groups;
}

/// A wallet balance (DeepSeek): the amount left, whether it can be spent,
/// and the granted/topped-up halves when the agent reports them.
class _BalanceRow extends StatelessWidget {
  const _BalanceRow({required this.balance});

  final Map<String, dynamic> balance;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final currency = balance['currency'] as String? ?? 'CNY';
    final total = balance['total'] as String? ?? '';
    final granted = balance['granted'] as String?;
    final toppedUp = balance['toppedUp'] as String?;
    final available = balance['available'] == true;
    final symbol = switch (currency) {
      'USD' => r'$',
      'CNY' => '¥',
      _ => '$currency ',
    };
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 12, 16, 12),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(LucideIcons.wallet, size: 18, color: colors.muted),
          const SizedBox(width: 12),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  l10n.quotaBalance,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.callout,
                    color: colors.text,
                  ),
                ),
                const SizedBox(height: 4),
                Wrap(
                  spacing: 8,
                  runSpacing: 2,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Text(
                      '$symbol$total',
                      style: context.typo.sansBody.copyWith(
                        fontSize: BayaType.title,
                        color: colors.text,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    Text(
                      available
                          ? l10n.quotaBalanceAvailable
                          : l10n.quotaBalanceUnavailable,
                      style: context.typo.sansBody.copyWith(
                        fontSize: BayaType.footnote,
                        color: available ? colors.success : colors.error,
                      ),
                    ),
                  ],
                ),
                if (granted != null || toppedUp != null) ...[
                  const SizedBox(height: 3),
                  Text(
                    l10n.quotaBalanceDetail(
                      currency,
                      granted ?? '—',
                      toppedUp ?? '—',
                    ),
                    style: context.typo.sansBody.copyWith(
                      fontSize: BayaType.caption,
                      color: colors.muted,
                    ),
                  ),
                ],
              ],
            ),
          ),
        ],
      ),
    );
  }
}

/// One agent's (or model group's) limits side by side: each window's share
/// left, a bar of what's used, and when it resets.
class _QuotaRow extends StatelessWidget {
  const _QuotaRow({required this.title, required this.cells});

  final String title;
  final List<({String label, int usedPct, String left, String resets})> cells;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 12, 16, 12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(
            title,
            style: context.typo.sansBody.copyWith(
              fontSize: BayaType.callout,
              color: colors.text,
            ),
          ),
          const SizedBox(height: 8),
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              for (final (i, cell) in cells.indexed) ...[
                if (i > 0) const SizedBox(width: 16),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Row(
                        children: [
                          Expanded(
                            child: Text(
                              cell.label,
                              style: context.typo.sansBody.copyWith(
                                fontSize: BayaType.footnote,
                                color: colors.muted,
                              ),
                            ),
                          ),
                          Text(
                            cell.left,
                            style: context.typo.sansBody.copyWith(
                              fontSize: BayaType.footnote,
                              color: colors.text,
                            ),
                          ),
                        ],
                      ),
                      const SizedBox(height: 6),
                      _Bar(pct: cell.usedPct, warnAt: 65),
                      if (cell.resets.isNotEmpty)
                        Padding(
                          padding: const EdgeInsets.only(top: 4),
                          child: Text(
                            cell.resets,
                            maxLines: 2,
                            overflow: TextOverflow.ellipsis,
                            style: context.typo.sansBody.copyWith(
                              fontSize: BayaType.caption,
                              color: colors.muted,
                            ),
                          ),
                        ),
                    ],
                  ),
                ),
              ],
            ],
          ),
        ],
      ),
    );
  }
}

/// An agent as people call it.
String _agentName(String agent) => switch (agent) {
  'claude' => 'Claude Code',
  'codex' => 'Codex',
  'agy' => 'Antigravity',
  'dsh' => 'DeepSeek',
  _ => agent,
};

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
