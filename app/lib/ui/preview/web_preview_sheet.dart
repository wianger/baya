import 'dart:async';

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_sheet.dart';
import 'package:app/ui/preview/web_preview_page.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:url_launcher/url_launcher.dart';

/// Returns the local TCP port if [rawUrl] points to the computer's loopback
/// interface (`localhost`, `127.0.0.1`, `0.0.0.0`, `::1`), else `null`.
int? localPreviewPort(String rawUrl) {
  final uri = Uri.tryParse(rawUrl);
  if (uri == null || (uri.scheme != 'http' && uri.scheme != 'https')) {
    return null;
  }
  final host = uri.host.toLowerCase();
  const localHosts = {'localhost', '127.0.0.1', '0.0.0.0', '::1', '[::1]'};
  if (!localHosts.contains(host)) return null;
  final port = uri.hasPort ? uri.port : (uri.scheme == 'https' ? 443 : 80);
  if (port < 1 || port > 65535) return null;
  return port;
}

/// Opens (or reuses) a Cookie-authenticated HTTP + WebSocket HMR preview proxy
/// on [host] for `127.0.0.1:<port>` and returns its reachable URL.
Future<Uri?> openWebPreview(
  HostConnection host,
  int port, {
  String? initialPath,
}) async {
  final params = <String, Object?>{
    'port': port,
    if (initialPath != null && initialPath.startsWith('/')) 'path': initialPath,
  };
  final result = await host.call('_baya/preview_open', params);
  final rawUrl = result['url'];
  if (rawUrl is String && rawUrl.isNotEmpty) {
    final parsed = Uri.tryParse(rawUrl);
    if (parsed != null && parsed.hasScheme) return parsed;
  }
  final authPath = result['authPath'];
  final direct = host.host.endpoint;
  if (authPath is String && direct.isNotEmpty) {
    final base = direct.replaceFirst(RegExp(r'/direct$'), '');
    return Uri.tryParse('$base/preview/$port$authPath');
  }
  return null;
}

/// Opens the Web Preview manager bottom sheet: quick-launch common dev-server
/// ports (`3000`, `5173`, `8080`, `4321`, `8000`), enter any custom port, or
/// manage active Cookie+HMR preview proxies.
Future<void> showWebPreviewSheet(
  BuildContext context,
  HostConnection host, {
  String? sessionId,
}) => showBayaSheet<void>(
  context,
  title: context.l10n.webPreview,
  builder: (_) => _WebPreviewSheet(host: host, sessionId: sessionId),
);

class _WebPreviewSheet extends StatefulWidget {
  const _WebPreviewSheet({required this.host, this.sessionId});
  final HostConnection host;
  final String? sessionId;

  @override
  State<_WebPreviewSheet> createState() => _WebPreviewSheetState();
}

class _WebPreviewSheetState extends State<_WebPreviewSheet> {
  static const _commonPorts = [3000, 5173, 8080, 4321, 8000];
  final _port = TextEditingController();
  late Future<List<Map<String, dynamic>>> _active = _load();
  bool _busy = false;
  String? _error;

  @override
  void dispose() {
    _port.dispose();
    super.dispose();
  }

  Future<List<Map<String, dynamic>>> _load() async {
    final res = await widget.host.call('_baya/preview_list');
    return (res['previews'] as List? ?? const []).cast<Map<String, dynamic>>();
  }

  void _reload() => setState(() {
    _error = null;
    _active = _load();
  });

  Future<void> _openPort(int port, {bool external = false}) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final uri = await openWebPreview(widget.host, port);
      if (uri == null) {
        throw StateError('Host did not return a reachable preview URL.');
      }
      _port.clear();
      if (!mounted) return;
      if (external) {
        await launchUrl(uri, mode: LaunchMode.externalApplication);
        if (mounted) _reload();
      } else {
        final nav = Navigator.of(context);
        nav.pop();
        await nav.push(
          MaterialPageRoute<void>(
            builder: (_) => WebPreviewPage(
              host: widget.host,
              port: port,
              url: uri,
              sessionId: widget.sessionId,
            ),
          ),
        );
      }
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _closePort(int port) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await widget.host.call('_baya/preview_close', {'port': port});
      if (mounted) _reload();
    } catch (error) {
      if (mounted) setState(() => _error = '$error');
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  int? get _typedPort {
    final p = int.tryParse(_port.text.trim());
    if (p == null || p < 1 || p > 65535) return null;
    return p;
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(
          l10n.webPreviewHint,
          style: context.typo.sansBody.copyWith(
            fontSize: BayaType.footnote,
            color: colors.muted2,
          ),
        ),
        const SizedBox(height: 12),
        Row(
          children: [
            Expanded(
              child: TextField(
                key: const Key('preview-port-input'),
                controller: _port,
                enabled: !_busy,
                keyboardType: TextInputType.number,
                inputFormatters: [FilteringTextInputFormatter.digitsOnly],
                onChanged: (_) => setState(() {}),
                onSubmitted: (_) {
                  final p = _typedPort;
                  if (p != null) unawaited(_openPort(p));
                },
                decoration: InputDecoration(
                  hintText: l10n.webPreviewPortHint,
                  prefixText: 'localhost:',
                ),
              ),
            ),
            const SizedBox(width: 8),
            FilledButton(
              key: const Key('preview-open-button'),
              onPressed: !_busy && _typedPort != null
                  ? () => _openPort(_typedPort!)
                  : null,
              child: Text(l10n.openPreview),
            ),
          ],
        ),
        const SizedBox(height: 10),
        Wrap(
          spacing: 6,
          runSpacing: 6,
          children: [
            for (final port in _commonPorts)
              ActionChip(
                key: ValueKey('preview-quick-$port'),
                label: Text(':$port', style: context.typo.monoSmall),
                onPressed: _busy ? null : () => _openPort(port),
              ),
          ],
        ),
        if (_error != null) ...[
          const SizedBox(height: 8),
          Text(
            _error!,
            style: context.typo.sansBody.copyWith(
              fontSize: BayaType.caption,
              color: colors.error,
            ),
          ),
        ],
        const SizedBox(height: 14),
        FutureBuilder<List<Map<String, dynamic>>>(
          future: _active,
          builder: (context, snapshot) {
            if (snapshot.connectionState != ConnectionState.done) {
              return const Padding(
                padding: EdgeInsets.symmetric(vertical: 14),
                child: Center(child: CircularProgressIndicator(strokeWidth: 2)),
              );
            }
            final items = snapshot.data ?? const [];
            if (items.isEmpty) return const SizedBox.shrink();
            return BayaGroup(
              children: [
                for (final item in items)
                  BayaRow(
                    key: ValueKey('preview-active-${item['targetPort']}'),
                    icon: LucideIcons.globe,
                    label: 'localhost:${item['targetPort']}',
                    subtitle: l10n.webPreviewActive,
                    onTap: _busy
                        ? null
                        : () => _openPort(item['targetPort'] as int),
                    trailing: IconButton(
                      key: ValueKey('preview-close-${item['targetPort']}'),
                      tooltip: l10n.close,
                      onPressed: _busy
                          ? null
                          : () => _closePort(item['targetPort'] as int),
                      icon: Icon(LucideIcons.x, size: 17, color: colors.muted2),
                    ),
                  ),
              ],
            );
          },
        ),
      ],
    );
  }
}
