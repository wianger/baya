import 'dart:async';
import 'dart:io';

import 'package:app/config/dependencies.dart';
import 'package:app/data/agents/agent_notifier.dart';
import 'package:app/data/device/device_name.dart';
import 'package:app/data/hosts/hosts.dart';
import 'package:app/data/launcher/launcher.dart';
import 'package:app/data/preferences/preferences.dart';
import 'package:app/data/transport/native_crypto.dart';
import 'package:app/l10n/l10n.dart';
import 'package:app/pairing/backed_up_identity_store.dart';
import 'package:app/routing/adaptive.dart';
import 'package:app/routing/app_router.dart';
import 'package:app/ui/core/branding/app_brand.dart';
import 'package:app/ui/core/branding/baya_intro.dart';
import 'package:app/ui/core/themes/app_font_licenses.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/liquid_morph.dart';
import 'package:app/ui/update/states/update_banner_state.dart';
import 'package:app/ui/update/update_prompt.dart';
import 'package:app/ui/update/viewmodels/update_banner_viewmodel.dart';
import 'package:app_links/app_links.dart';
import 'package:flutter/material.dart';
import 'package:go_router/go_router.dart';
import 'package:provider/provider.dart';

/// `flutter test` runs without the opening animation.
final bool _underTest = Platform.environment.containsKey('FLUTTER_TEST');

void main() async {
  WidgetsFlutterBinding.ensureInitialized();
  BayaNativeCryptography.install();
  registerAppFontLicenses();
  // Before any host connects, so each one learns what to call this phone.
  await deviceName();
  await setupDependencies();
  runApp(const BayaApp());
}

class BayaApp extends StatefulWidget {
  const BayaApp({super.key});

  @override
  State<BayaApp> createState() => _BayaAppState();
}

class _BayaAppState extends State<BayaApp> with WidgetsBindingObserver {
  late final GoRouter _router = buildRouter(
    services.storage,
    services.hosts,
    services.prefs,
    services.ownerBridge,
  );
  late final ThemeData _lightTheme = buildLightTheme();
  late final ThemeData _darkTheme = buildDarkTheme();

  StreamSubscription<Uri>? _links;

  /// Newer releases, told about once the app is past boot and onboarding.
  late final UpdateBannerViewModel _updates = services
      .viewModel<UpdateBannerViewModel>();
  bool _prompting = false;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    // Includes the link that cold-started the app.
    _links = AppLinks().uriLinkStream.listen(_openLink);
    _updates.addListener(_onUpdate);
    _router.routerDelegate.addListener(_checkWhenSettled);
    services.agentWatch.start();
    _opened = services.agentNotifier.opened.listen(_openSession);
    unawaited(
      services.agentNotifier.takeLaunch().then((ref) {
        if (ref != null) _openSession(ref);
      }),
    );
    services.shortcuts.start();
    _shared = services.launcher.shared.listen(_receive);
    unawaited(
      services.launcher.takeLaunchText().then((text) {
        if (text != null) _receive(text);
      }),
    );
  }

  StreamSubscription<SessionRef>? _opened;
  StreamSubscription<String>? _shared;

  /// Text shared from another app waits on the overview for a session.
  void _receive(String text) {
    services.sharedDraft.offer(text);
    _whenReady(() {
      services.selection.clear();
      _router.go('/home');
    });
  }

  /// Runs [action] once the app is past boot and knows its computers.
  void _whenReady(VoidCallback action) {
    if (!_busy && services.hosts.loaded) return action();
    void check() {
      if (_busy || !services.hosts.loaded) return;
      _router.routerDelegate.removeListener(check);
      services.hosts.removeListener(check);
      action();
    }

    _router.routerDelegate.addListener(check);
    services.hosts.addListener(check);
  }

  /// A notification was tapped: show its session once the app is past boot.
  void _openSession(SessionRef ref) {
    void open() {
      final hosted = services.hosts.find(ref.host, ref.session);
      if (hosted == null) return _router.go('/home');
      final prefs = services.prefs;
      unawaited(
        prefs.setSelectedWorkspace(prefs.workspaceOf(ref.host, hosted.session)),
      );
      final title = hosted.session.title;
      final device = hosted.host.host.label;
      services.selection.select(
        ref.host,
        ref.session,
        title,
        device,
        hosted.live,
      );
      _router.go(
        '/chat',
        extra: {'title': title, 'device': device, 'online': hosted.live},
      );
    }

    _whenReady(open);
  }

  String get _path => _router.routerDelegate.currentConfiguration.uri.path;

  /// Where an update prompt would interrupt: boot, onboarding, pairing.
  bool get _busy => const ['/boot', '/onboarding', '/pair'].contains(_path);

  void _checkWhenSettled() {
    if (_busy) return;
    _router.routerDelegate.removeListener(_checkWhenSettled);
    unawaited(_updates.check());
    // A release found while pairing or onboarding waits until it is done.
    _onUpdate();
  }

  void _onUpdate() {
    final state = _updates.state;
    if (state is! UpdateBannerVisible || _prompting) return;
    if (_busy) {
      _router.routerDelegate.removeListener(_checkWhenSettled);
      _router.routerDelegate.addListener(_checkWhenSettled);
      return;
    }
    final context = _router.routerDelegate.navigatorKey.currentContext;
    if (context == null) return;
    _prompting = true;
    unawaited(
      showUpdatePrompt(
        context,
        _updates,
        state.info,
      ).whenComplete(() => _prompting = false),
    );
  }

  /// Back in the foreground: reconnect now instead of waiting out a backoff.
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    // Inactive is the shade pulled down over the app: still in front.
    services.agentWatch.foreground =
        state == AppLifecycleState.resumed ||
        state == AppLifecycleState.inactive;
    if (state != AppLifecycleState.resumed) return;
    services.hosts.reconnectAll();
    // Android keeps the app alive in the background, so opening it is
    // mostly a resume: look again unless we just did.
    if (!_busy) unawaited(_updates.check(after: const Duration(minutes: 10)));
  }

  /// `baya://pair?…` opens pairing with the code already filled in. A link
  /// that arrives during boot waits until the router has left /boot.
  void _openLink(Uri uri) {
    if (uri.scheme != 'baya' || uri.host != 'pair') return;
    String path() => _router.routerDelegate.currentConfiguration.uri.path;
    void open() => _router.push('/pair', extra: uri.toString());
    if (path() != '/boot') return open();
    void whenBooted() {
      if (path() == '/boot') return;
      _router.routerDelegate.removeListener(whenBooted);
      open();
    }

    _router.routerDelegate.addListener(whenBooted);
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    unawaited(_links?.cancel());
    unawaited(_opened?.cancel());
    unawaited(_shared?.cancel());
    _updates.removeListener(_onUpdate);
    _router.routerDelegate.removeListener(_checkWhenSettled);
    _updates.dispose();
    _router.dispose();
    disposeDependencies();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return MultiProvider(
      providers: [
        ChangeNotifierProvider<Preferences>.value(value: services.prefs),
        ChangeNotifierProvider<SessionSelection>.value(
          value: services.selection,
        ),
        ChangeNotifierProvider<BackedUpOwnerIdentityStore>.value(
          value: services.identityStore,
        ),
        ChangeNotifierProvider<Hosts>.value(value: services.hosts),
        Provider<AgentNotifier>.value(value: services.agentNotifier),
        ChangeNotifierProvider<SharedDraft>.value(value: services.sharedDraft),
      ],
      // Only rebuild MaterialApp when locale, theme mode or font scale
      // actually change — unrelated preference writes (e.g. markSeen) must
      // not rebuild the whole app tree.
      child:
          Selector<
            Preferences,
            ({String? language, ThemeMode themeMode, AppFontScale fontScale})
          >(
            selector: (_, prefs) => (
              language: prefs.language,
              themeMode: prefs.themeMode,
              fontScale: prefs.fontScale,
            ),
            builder: (context, pref, _) => MaterialApp.router(
              title: kAppName,
              locale: appLocale = pref.language == null
                  ? null
                  : Locale(pref.language!),
              theme: _lightTheme,
              darkTheme: _darkTheme,
              themeMode: pref.themeMode,
              routerConfig: _router,
              localizationsDelegates: AppLocalizations.localizationsDelegates,
              supportedLocales: AppLocalizations.supportedLocales,
              debugShowCheckedModeBanner: false,
              // Combine the platform accessibility text scaler with the
              // in-app text size choice so system large-text settings stay
              // respected without unbounded layout overflow.
              builder: (context, child) {
                final media = MediaQuery.of(context);
                final systemFactor = media.textScaler.scale(16) / 16;
                final combined = (systemFactor * pref.fontScale.factor).clamp(
                  0.85,
                  2.2,
                );
                return MediaQuery(
                  data: media.copyWith(textScaler: TextScaler.linear(combined)),
                  child: BayaTapOrigin.track(
                    BayaIntro(
                      enabled: !_underTest,
                      child: child ?? const SizedBox.shrink(),
                    ),
                  ),
                );
              },
            ),
          ),
    );
  }
}
