/// The home: the menu in the corner, the mark and its name in the middle.
library;

import 'dart:async';

import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/branding/app_brand.dart';
import 'package:app/ui/core/branding/baya_intro.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_group.dart';
import 'package:app/ui/core/widgets/baya_header.dart';
import 'package:app/ui/home/states/home_state.dart';
import 'package:app/ui/home/viewmodels/home_viewmodel.dart';
import 'package:app/ui/workspaces/session_actions.dart';
import 'package:app/ui/workspaces/session_shell.dart';
import 'package:app/ui/workspaces/widgets/session_row.dart';
import 'package:flutter/material.dart';
import 'package:go_router/go_router.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:provider/provider.dart';

class SessionWelcome extends StatelessWidget {
  const SessionWelcome({super.key});

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final menu = SessionShell.menuOf(context);
    final vm = context.watch<HomeViewModel>();
    final home = vm.state;
    // Restored identity with no pairing yet: the mark alone is a dead end.
    final noPeer = home is HomeNoPeer;
    final items = home is HomeList ? vm.allItems : const <HomeItem>[];
    return Scaffold(
      backgroundColor: colors.bg,
      body: SafeArea(
        child: Column(
          children: [
            SizedBox(
              height: 68,
              child: Row(
                children: [
                  const SizedBox(width: 16),
                  if (menu != null)
                    BayaCircleButton(
                      key: const Key('overview-menu'),
                      icon: LucideIcons.textAlignStart,
                      tooltip: context.l10n.openNavigation,
                      onPressed: menu,
                    ),
                ],
              ),
            ),
            Expanded(
              child: home is HomeLoading
                  ? const Center(
                      child: SizedBox.square(
                        dimension: 22,
                        child: CircularProgressIndicator(strokeWidth: 1.8),
                      ),
                    )
                  : noPeer
                  ? Center(
                      child: SingleChildScrollView(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 24,
                          vertical: 16,
                        ),
                        child: Column(
                          key: const Key('workspace-overview'),
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            const AppMark(size: kHomeMarkSize),
                            const SizedBox(height: kHomeMarkGap),
                            Text(
                              kAppName,
                              key: const Key('overview-wordmark'),
                              style: brandDisplayTextStyle(
                                fontSize: kHomeWordmarkSize,
                                color: colors.text,
                              ),
                            ),
                            const SizedBox(height: 20),
                            Text(
                              context.l10n.pairToGetStarted,
                              textAlign: TextAlign.center,
                              style: context.typo.sansBody.copyWith(
                                fontSize: BayaType.subhead,
                                color: colors.muted,
                              ),
                            ),
                            const SizedBox(height: 14),
                            FilledButton(
                              key: const Key('overview-pair'),
                              onPressed: () => context.push('/pair'),
                              child: Text(context.l10n.pairComputer),
                            ),
                          ],
                        ),
                      ),
                    )
                  : items.isEmpty
                  ? _EmptyHome(colors: colors)
                  : _SessionsHome(vm: vm, items: items),
            ),
          ],
        ),
      ),
    );
  }
}

/// Nothing to show yet, but the computer is paired: one clear next step.
class _EmptyHome extends StatelessWidget {
  const _EmptyHome({required this.colors});

  final AppColors colors;

  @override
  Widget build(BuildContext context) {
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.symmetric(horizontal: 24, vertical: 16),
        child: Column(
          key: const Key('workspace-overview'),
          mainAxisSize: MainAxisSize.min,
          children: [
            const AppMark(size: kHomeMarkSize),
            const SizedBox(height: kHomeMarkGap),
            Text(
              kAppName,
              key: const Key('overview-wordmark'),
              style: brandDisplayTextStyle(
                fontSize: kHomeWordmarkSize,
                color: colors.text,
              ),
            ),
            const SizedBox(height: 18),
            Text(
              context.l10n.noSessionsYet,
              textAlign: TextAlign.center,
              style: context.typo.sansBody.copyWith(
                fontSize: BayaType.subhead,
                color: colors.muted,
              ),
            ),
            const SizedBox(height: 14),
            FilledButton.icon(
              key: const Key('overview-new-session'),
              onPressed: () => context.push('/new-session'),
              icon: const Icon(LucideIcons.plus, size: 18),
              label: Text(context.l10n.newSession),
            ),
          ],
        ),
      ),
    );
  }
}

/// The phone's home: what waits for you, what works, then recent sessions.
/// The drawer keeps devices, workspaces and the long list.
class _SessionsHome extends StatelessWidget {
  const _SessionsHome({required this.vm, required this.items});

  final HomeViewModel vm;
  final List<HomeItem> items;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final waiting = <HomeItem>[];
    final working = <HomeItem>[];
    final recent = <HomeItem>[];
    for (final item in items) {
      if (item.session.waitingForAnswer) {
        waiting.add(item);
      } else if (vm.isRoomWorking(item.peer.remoteEpk, item.sessionId)) {
        working.add(item);
      } else {
        recent.add(item);
      }
    }
    recent.sort((a, b) {
      final at = a.session.updatedAt;
      final bt = b.session.updatedAt;
      if (at == null && bt == null) return 0;
      if (at == null) return 1;
      if (bt == null) return -1;
      return bt.compareTo(at);
    });
    return ListView(
      key: const Key('workspace-overview'),
      padding: const EdgeInsets.fromLTRB(20, 4, 20, 28),
      children: [
        Center(
          child: Column(
            children: [
              const AppMark(size: 64),
              const SizedBox(height: 10),
              Text(
                kAppName,
                key: const Key('overview-wordmark'),
                style: brandDisplayTextStyle(fontSize: 34, color: colors.text),
              ),
            ],
          ),
        ),
        const SizedBox(height: 24),
        if (waiting.isNotEmpty) ...[
          BayaSectionLabel(context.l10n.paneWaitingForAnswer),
          BayaGroup(
            children: [
              for (final item in waiting.take(3))
                SessionRow(
                  vm: vm,
                  item: item,
                  onOpen: () => unawaited(openSession(context, item)),
                ),
            ],
          ),
          const SizedBox(height: 16),
        ],
        if (working.isNotEmpty) ...[
          BayaSectionLabel(context.l10n.sessionsWorking),
          BayaGroup(
            children: [
              for (final item in working.take(3))
                SessionRow(
                  vm: vm,
                  item: item,
                  onOpen: () => unawaited(openSession(context, item)),
                ),
            ],
          ),
          const SizedBox(height: 16),
        ],
        if (recent.isNotEmpty) ...[
          BayaSectionLabel(context.l10n.recent),
          BayaGroup(
            children: [
              for (final item in recent.take(5))
                SessionRow(
                  vm: vm,
                  item: item,
                  onOpen: () => unawaited(openSession(context, item)),
                ),
            ],
          ),
        ],
        const SizedBox(height: 20),
        Center(
          child: OutlinedButton.icon(
            key: const Key('overview-new-session'),
            onPressed: () => context.push('/new-session'),
            icon: const Icon(LucideIcons.plus, size: 18),
            label: Text(context.l10n.newSession),
          ),
        ),
      ],
    );
  }
}
