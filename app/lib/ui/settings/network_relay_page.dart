import 'dart:async';

import 'package:app/data/hosts/hosts.dart';
import 'package:app/data/preferences/preferences.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_group.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:provider/provider.dart';

/// Network routing policy & zero-trust UDP relay fallback settings.
class NetworkRelayPage extends StatefulWidget {
  const NetworkRelayPage({super.key});

  @override
  State<NetworkRelayPage> createState() => _NetworkRelayPageState();
}

class _NetworkRelayPageState extends State<NetworkRelayPage> {
  late final TextEditingController _relayController;

  @override
  void initState() {
    super.initState();
    _relayController = TextEditingController(
      text: context.read<Preferences>().relayUrl,
    );
  }

  @override
  void dispose() {
    _relayController.dispose();
    super.dispose();
  }

  Future<void> _saveRelay() async {
    final prefs = context.read<Preferences>();
    final hosts = context.read<Hosts>();
    await prefs.setRelayUrl(_relayController.text);
    hosts.reconnectAll();
    if (!mounted) return;
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          prefs.relayUrl.isEmpty
              ? 'UDP relay cleared'
              : 'UDP relay saved: ${prefs.relayUrl}',
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final prefs = context.watch<Preferences>();
    final hosts = context.watch<Hosts>();
    final colors = context.colors;
    return Scaffold(
      backgroundColor: colors.bg,
      appBar: const BayaHeader(title: 'Network & Relay').asAppBar(context),
      body: SafeArea(
        child: ListView(
          padding: const EdgeInsets.fromLTRB(16, 8, 16, 32),
          children: [
            const BayaSectionLabel('ROUTING POLICY'),
            BayaGroup(
              children: [
                _modeRow(
                  context,
                  mode: 'auto',
                  title: 'Auto (Recommended)',
                  subtitle:
                      'QUIC LAN/Tailnet → STUN P2P → UDP Relay → WebSocket',
                  selected: prefs.connectionMode == 'auto',
                  onTap: () async {
                    await prefs.setConnectionMode('auto');
                    hosts.reconnectAll();
                  },
                ),
                _modeRow(
                  context,
                  mode: 'direct',
                  title: 'Direct Only',
                  subtitle: 'Never route UDP packets through a relay',
                  selected: prefs.connectionMode == 'direct',
                  onTap: () async {
                    await prefs.setConnectionMode('direct');
                    hosts.reconnectAll();
                  },
                ),
                _modeRow(
                  context,
                  mode: 'relay',
                  title: 'Prefer UDP Relay',
                  subtitle: 'Use zero-trust UDP relay first (Symmetric NAT)',
                  selected: prefs.connectionMode == 'relay',
                  onTap: () async {
                    await prefs.setConnectionMode('relay');
                    hosts.reconnectAll();
                  },
                ),
              ],
            ),
            const SizedBox(height: 20),
            const BayaSectionLabel('ZERO-TRUST UDP RELAY'),
            BayaGroup(
              children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 14, 16, 14),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      TextField(
                        key: const Key('settings-relay-url-input'),
                        controller: _relayController,
                        autocorrect: false,
                        enableSuggestions: false,
                        style: context.typo.mono.copyWith(
                          fontSize: BayaType.subhead,
                        ),
                        decoration: const InputDecoration(
                          labelText: 'Relay server (host:port)',
                          hintText: 'relay.example.com:7482',
                          prefixIcon: Icon(LucideIcons.globe, size: 18),
                          isDense: true,
                        ),
                        onSubmitted: (_) => _saveRelay(),
                      ),
                      const SizedBox(height: 10),
                      Text(
                        'Stateless forwarder (`baya relay`). All traffic remains end-to-end encrypted with Noise_IKpq + ChaCha20-Poly1305.',
                        style: TextStyle(
                          color: colors.muted,
                          fontSize: BayaType.caption,
                        ),
                      ),
                      const SizedBox(height: 12),
                      Row(
                        mainAxisAlignment: MainAxisAlignment.end,
                        children: [
                          if (_relayController.text.isNotEmpty)
                            TextButton(
                              onPressed: () {
                                _relayController.clear();
                                unawaited(_saveRelay());
                              },
                              child: const Text('Clear'),
                            ),
                          const SizedBox(width: 8),
                          FilledButton(
                            key: const Key('settings-relay-save'),
                            onPressed: _saveRelay,
                            child: const Text('Save & Reconnect'),
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
              ],
            ),
            if (hosts.all.isNotEmpty) ...[
              const SizedBox(height: 20),
              const BayaSectionLabel('ACTIVE ROUTES'),
              BayaGroup(
                children: [
                  for (final h in hosts.all)
                    BayaRow(
                      icon: h.isRelayed ? LucideIcons.cloud : LucideIcons.radio,
                      label: h.host.label,
                      subtitle: h.activeEndpoint ?? '',
                      value: h.isOnline ? h.routeKind : 'Offline',
                      monospaceSubtitle: true,
                    ),
                ],
              ),
            ],
          ],
        ),
      ),
    );
  }

  Widget _modeRow(
    BuildContext context, {
    required String mode,
    required String title,
    required String subtitle,
    required bool selected,
    required VoidCallback onTap,
  }) {
    return BayaRow(
      key: Key('network-mode-$mode'),
      icon: selected ? LucideIcons.circleCheck : LucideIcons.circle,
      label: title,
      subtitle: subtitle,
      onTap: onTap,
    );
  }
}
