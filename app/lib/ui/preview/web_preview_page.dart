import 'dart:async';
import 'dart:convert';

import 'package:app/data/hosts/host_connection.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_sheet.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:url_launcher/url_launcher.dart';

/// A JS console error/warning or HTTP error captured from the embedded WebView.
@immutable
class WebPreviewConsoleEntry {
  const WebPreviewConsoleEntry({
    required this.level,
    required this.message,
    this.source = '',
    this.line = 0,
  });

  final String level;
  final String message;
  final String source;
  final int line;

  String formatLine() {
    final loc = source.isNotEmpty
        ? (line > 0 ? ' ($source:$line)' : ' ($source)')
        : '';
    return '[${level.toUpperCase()}] $message$loc';
  }
}

/// Embedded in-app Web Preview page backed by Android's native `WebView`
/// PlatformView (`dev.wianger.baya/web_preview`). Captures console/HTTP errors,
/// toggles Mobile/Desktop viewport, and can send console errors or a PNG
/// screenshot directly back to the active Agent session.
class WebPreviewPage extends StatefulWidget {
  const WebPreviewPage({
    super.key,
    required this.host,
    required this.port,
    required this.url,
    this.sessionId,
  });

  final HostConnection host;
  final int port;
  final Uri url;
  final String? sessionId;

  @override
  State<WebPreviewPage> createState() => _WebPreviewPageState();
}

class _WebPreviewPageState extends State<WebPreviewPage> {
  static const _viewType = 'dev.wianger.baya/web_preview';
  MethodChannel? _channel;
  String _title = '';
  bool _canGoBack = false;
  bool _desktopMode = false;
  bool _sending = false;
  final List<WebPreviewConsoleEntry> _logs = [];

  @override
  void dispose() {
    _channel?.setMethodCallHandler(null);
    super.dispose();
  }

  void _onPlatformViewCreated(int viewId) {
    final ch = MethodChannel('${_viewType}_$viewId');
    _channel = ch;
    ch.setMethodCallHandler((call) async {
      if (!mounted) return;
      final args =
          (call.arguments as Map?)?.cast<String, dynamic>() ?? const {};
      switch (call.method) {
        case 'console':
          setState(() {
            _logs.add(
              WebPreviewConsoleEntry(
                level: '${args['level'] ?? 'error'}',
                message: '${args['message'] ?? ''}',
                source: '${args['source'] ?? ''}',
                line: (args['line'] as num?)?.toInt() ?? 0,
              ),
            );
            if (_logs.length > 200) _logs.removeAt(0);
          });
        case 'title':
          setState(() => _title = '${args['title'] ?? ''}');
        case 'pageFinished':
          setState(() => _canGoBack = args['canGoBack'] == true);
      }
    });
  }

  Future<void> _toggleDesktopMode() async {
    final next = !_desktopMode;
    setState(() => _desktopMode = next);
    await _channel?.invokeMethod<void>('setDesktopMode', {'desktop': next});
  }

  Future<void> _sendErrorsToAgent() async {
    final sid = widget.sessionId;
    if (sid == null || _logs.isEmpty || _sending) return;
    setState(() => _sending = true);
    try {
      final summary = _logs.take(40).map((e) => e.formatLine()).join('\n');
      await widget.host.call('session/prompt', {
        'sessionId': sid,
        'prompt': [
          {
            'type': 'text',
            'text':
                'Web preview (localhost:${widget.port}) captured ${_logs.length} console/HTTP error(s):\n\n```\n$summary\n```\n\nPlease diagnose and fix.',
          },
        ],
      });
      if (!mounted) return;
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(
        SnackBar(content: Text(context.l10n.webPreviewSentToAgent)),
      );
    } catch (error) {
      if (!mounted) return;
      ScaffoldMessenger.maybeOf(context)
          ?.showSnackBar(SnackBar(content: Text('$error')));
    } finally {
      if (mounted) setState(() => _sending = false);
    }
  }

  Future<void> _sendScreenshotToAgent() async {
    final sid = widget.sessionId;
    final ch = _channel;
    if (sid == null || ch == null || _sending) return;
    setState(() => _sending = true);
    try {
      final raw = await ch.invokeMethod<Uint8List>('captureScreenshot');
      if (raw == null || raw.isEmpty) {
        throw StateError('Could not capture preview screenshot.');
      }
      final errBlock = _logs.isEmpty
          ? ''
          : '\n\nRecent console errors:\n```\n${_logs.take(15).map((e) => e.formatLine()).join('\n')}\n```';
      await widget.host.call('session/prompt', {
        'sessionId': sid,
        'prompt': [
          {
            'type': 'text',
            'text':
                'Screenshot from web preview (localhost:${widget.port}):$errBlock',
          },
          {'type': 'image', 'mimeType': 'image/png', 'data': base64Encode(raw)},
        ],
      });
      if (!mounted) return;
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(
        SnackBar(content: Text(context.l10n.webPreviewSentToAgent)),
      );
    } catch (error) {
      if (!mounted) return;
      ScaffoldMessenger.maybeOf(context)
          ?.showSnackBar(SnackBar(content: Text('$error')));
    } finally {
      if (mounted) setState(() => _sending = false);
    }
  }

  void _openConsoleSheet() {
    unawaited(
      showBayaSheet<void>(
        context,
        title: context.l10n.webPreviewConsole(_logs.length),
        builder: (_) => SizedBox(
          height: MediaQuery.sizeOf(context).height * 0.5,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              if (widget.sessionId != null && _logs.isNotEmpty) ...[
                FilledButton.icon(
                  key: const Key('preview-send-errors'),
                  onPressed: _sending
                      ? null
                      : () {
                          Navigator.of(context).pop();
                          unawaited(_sendErrorsToAgent());
                        },
                  icon: const Icon(LucideIcons.send, size: 15),
                  label: Text(context.l10n.webPreviewSendErrors),
                ),
                const SizedBox(height: 10),
              ],
              Expanded(
                child: _logs.isEmpty
                    ? Center(
                        child: Text(
                          context.l10n.webPreviewNoErrors,
                          style: TextStyle(color: context.colors.muted),
                        ),
                      )
                    : ListView.separated(
                        itemCount: _logs.length,
                        separatorBuilder: (_, _) =>
                            Divider(height: 1, color: context.colors.border),
                        itemBuilder: (_, i) {
                          final entry = _logs[i];
                          return Padding(
                            padding: const EdgeInsets.symmetric(vertical: 6),
                            child: Text(
                              entry.formatLine(),
                              style: context.typo.monoSmall.copyWith(
                                fontSize: BayaType.caption,
                                color: entry.level == 'error'
                                    ? context.colors.error
                                    : context.colors.warning,
                              ),
                            ),
                          );
                        },
                      ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final l10n = context.l10n;
    final isAndroid = defaultTargetPlatform == TargetPlatform.android;
    final hasSession = widget.sessionId != null;

    return Scaffold(
      backgroundColor: colors.bg,
      appBar: AppBar(
        backgroundColor: colors.bg,
        elevation: 0,
        titleSpacing: 0,
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              _title.isNotEmpty ? _title : 'localhost:${widget.port}',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: context.typo.sansBody.copyWith(
                fontWeight: FontWeight.w600,
                fontSize: BayaType.body,
              ),
            ),
            Text(
              'localhost:${widget.port}',
              style: context.typo.monoSmall.copyWith(
                fontSize: BayaType.caption,
                color: colors.muted,
              ),
            ),
          ],
        ),
        actions: [
          if (_canGoBack)
            IconButton(
              tooltip: MaterialLocalizations.of(context).backButtonTooltip,
              onPressed: () =>
                  unawaited(_channel?.invokeMethod<void>('goBack')),
              icon: const Icon(LucideIcons.chevronLeft, size: 19),
            ),
          IconButton(
            key: const Key('preview-reload'),
            tooltip: l10n.refresh,
            onPressed: () => unawaited(_channel?.invokeMethod<void>('reload')),
            icon: const Icon(LucideIcons.refreshCw, size: 18),
          ),
          IconButton(
            key: const Key('preview-viewport-toggle'),
            tooltip: _desktopMode
                ? l10n.webPreviewMobileViewport
                : l10n.webPreviewDesktopViewport,
            onPressed: _toggleDesktopMode,
            icon: Icon(
              _desktopMode ? LucideIcons.monitor : LucideIcons.smartphone,
              size: 18,
            ),
          ),
          IconButton(
            key: const Key('preview-console-button'),
            tooltip: l10n.webPreviewConsole(_logs.length),
            onPressed: _openConsoleSheet,
            icon: Badge(
              isLabelVisible: _logs.isNotEmpty,
              label: Text('${_logs.length}'),
              backgroundColor: colors.error,
              child: const Icon(LucideIcons.bug, size: 18),
            ),
          ),
          if (hasSession && isAndroid)
            IconButton(
              key: const Key('preview-send-screenshot'),
              tooltip: l10n.webPreviewSendScreenshot,
              onPressed: _sending ? null : _sendScreenshotToAgent,
              icon: _sending
                  ? const SizedBox(
                      width: 16,
                      height: 16,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : const Icon(LucideIcons.camera, size: 18),
            ),
          IconButton(
            key: const Key('preview-external-browser'),
            tooltip: l10n.openInBrowser,
            onPressed: () => unawaited(
              launchUrl(widget.url, mode: LaunchMode.externalApplication),
            ),
            icon: const Icon(LucideIcons.externalLink, size: 18),
          ),
        ],
      ),
      body: isAndroid
          ? AndroidView(
              key: const Key('preview-android-webview'),
              viewType: _viewType,
              creationParams: <String, Object?>{'url': widget.url.toString()},
              creationParamsCodec: const StandardMessageCodec(),
              onPlatformViewCreated: _onPlatformViewCreated,
            )
          : Center(
              child: Padding(
                padding: const EdgeInsets.all(24),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Icon(LucideIcons.globe, size: 40, color: colors.muted),
                    const SizedBox(height: 12),
                    Text(
                      widget.url.toString(),
                      textAlign: TextAlign.center,
                      style: context.typo.monoSmall,
                    ),
                    const SizedBox(height: 16),
                    FilledButton.icon(
                      onPressed: () => unawaited(
                        launchUrl(
                          widget.url,
                          mode: LaunchMode.externalApplication,
                        ),
                      ),
                      icon: const Icon(LucideIcons.externalLink, size: 16),
                      label: Text(l10n.openInBrowser),
                    ),
                  ],
                ),
              ),
            ),
    );
  }
}
