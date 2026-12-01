/// The opening. Android's launch screen leaves the bird alone in the middle,
/// at this same size; the bird steps aside as the name writes in beside it,
/// large, as Claude's launch shows them; then the two glide onto the home's
/// live brand mark and wordmark (top-aligned above sessions, or centred on an
/// empty home), and the home rises around them.
library;

import 'dart:async';
import 'dart:ui' show lerpDouble;

import 'package:app/ui/core/branding/app_brand.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:flutter/material.dart';

/// Where the home draws its mark and name (session_overview.dart): the
/// sizes, and the gap between them.
const kHomeMarkSize = 64.0;
const kHomeWordmarkSize = 44.0;
const kHomeSessionsWordmarkSize = 34.0;
const kHomeMarkGap = 10.0;
const kHomeHeaderHeight = 68.0;
const kHomeSessionsTopPadding = 4.0;

/// The bird Android's launch screen draws (branding/generate.py SPLASH_SCALE).
const kLaunchMarkSize = 80.0;

class _BayaIntroTarget {
  const _BayaIntroTarget({
    required this.markKey,
    required this.wordmarkKey,
    required this.markSize,
    required this.wordmarkSize,
  });

  final GlobalKey markKey;
  final GlobalKey wordmarkKey;
  final double markSize;
  final double wordmarkSize;
}

class _BayaIntroRegistry {
  final List<_BayaIntroTarget> _targets = [];

  _BayaIntroTarget? get active => _targets.isEmpty ? null : _targets.last;

  void register(_BayaIntroTarget target) {
    if (!_targets.contains(target)) _targets.add(target);
  }

  void unregister(_BayaIntroTarget target) {
    _targets.remove(target);
  }
}

class _BayaIntroScope extends InheritedWidget {
  const _BayaIntroScope({required this.registry, required super.child});

  final _BayaIntroRegistry registry;

  static _BayaIntroRegistry? maybeOf(BuildContext context) =>
      context.getInheritedWidgetOfExactType<_BayaIntroScope>()?.registry;

  @override
  bool updateShouldNotify(_BayaIntroScope oldWidget) =>
      !identical(registry, oldWidget.registry);
}

/// The home screen's stacked bird mark and script wordmark.
///
/// Registers its live laid-out bounds with any enclosing [BayaIntro] so the
/// launch animation glides pixel-for-pixel onto this brand regardless of
/// whether the home is showing sessions (top-aligned), empty/unpaired
/// (centred with action button), or a split tablet layout.
class BayaHomeBrand extends StatefulWidget {
  const BayaHomeBrand({
    super.key,
    this.markSize = kHomeMarkSize,
    this.wordmarkSize = kHomeWordmarkSize,
    this.gap = kHomeMarkGap,
  });

  final double markSize;
  final double wordmarkSize;
  final double gap;

  @override
  State<BayaHomeBrand> createState() => _BayaHomeBrandState();
}

class _BayaHomeBrandState extends State<BayaHomeBrand> {
  final GlobalKey _markKey = GlobalKey();
  final GlobalKey _wordmarkKey = GlobalKey();
  _BayaIntroRegistry? _registry;
  _BayaIntroTarget? _target;

  void _syncRegistration() {
    final nextRegistry = _BayaIntroScope.maybeOf(context);
    if (_registry != null && _target != null) {
      _registry!.unregister(_target!);
    }
    _registry = nextRegistry;
    if (nextRegistry == null) {
      _target = null;
      return;
    }
    final nextTarget = _BayaIntroTarget(
      markKey: _markKey,
      wordmarkKey: _wordmarkKey,
      markSize: widget.markSize,
      wordmarkSize: widget.wordmarkSize,
    );
    _target = nextTarget;
    nextRegistry.register(nextTarget);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _syncRegistration();
  }

  @override
  void didUpdateWidget(covariant BayaHomeBrand oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.markSize != widget.markSize ||
        oldWidget.wordmarkSize != widget.wordmarkSize) {
      _syncRegistration();
    }
  }

  @override
  void dispose() {
    if (_registry != null && _target != null) {
      _registry!.unregister(_target!);
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        KeyedSubtree(
          key: _markKey,
          child: AppMark(size: widget.markSize),
        ),
        SizedBox(height: widget.gap),
        KeyedSubtree(
          key: _wordmarkKey,
          child: Text(
            kAppName,
            key: const Key('overview-wordmark'),
            style: brandDisplayTextStyle(
              fontSize: widget.wordmarkSize,
              color: colors.text,
            ),
          ),
        ),
      ],
    );
  }
}

class BayaIntro extends StatefulWidget {
  const BayaIntro({super.key, required this.child, this.enabled = true});

  final Widget child;

  /// Off in tests.
  final bool enabled;

  @override
  State<BayaIntro> createState() => _BayaIntroState();
}

class _BayaIntroState extends State<BayaIntro> with TickerProviderStateMixin {
  final _BayaIntroRegistry _registry = _BayaIntroRegistry();
  final GlobalKey _overlayKey = GlobalKey();

  /// The bird steps aside and the name writes in.
  late final _enter = AnimationController(
    vsync: this,
    animationBehavior: AnimationBehavior.preserve,
    duration: const Duration(milliseconds: 520),
  );

  /// Row → home target position.
  late final _move = AnimationController(
    vsync: this,
    animationBehavior: AnimationBehavior.preserve,
    duration: const Duration(milliseconds: 620),
  );

  /// The cover lifts off the home.
  late final _lift = AnimationController(
    vsync: this,
    animationBehavior: AnimationBehavior.preserve,
    duration: const Duration(milliseconds: 320),
  );
  bool _done = false;
  bool _started = false;

  @override
  void initState() {
    super.initState();
    if (!widget.enabled) {
      _done = true;
    }
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    if (_done || _started) return;
    _started = true;
    if (MediaQuery.disableAnimationsOf(context)) {
      _done = true;
      return;
    }
    // Once, as the app launches: coming back to it is not a launch.
    unawaited(_run());
  }

  Future<void> _run() async {
    // The first frames repeat the launch screen exactly: no jump.
    await Future<void>.delayed(const Duration(milliseconds: 120));
    if (!mounted) return;
    await _enter.forward();
    await Future<void>.delayed(const Duration(milliseconds: 280));
    if (!mounted) return;
    await _move.forward();
    if (!mounted) return;
    await _lift.forward();
    if (mounted) setState(() => _done = true);
  }

  @override
  void dispose() {
    _enter.dispose();
    _move.dispose();
    _lift.dispose();
    super.dispose();
  }

  ({Offset markCenter, Offset wordCenter, double markSize, double wordSize})
  _resolveTarget(MediaQueryData media) {
    final overlayBox =
        _overlayKey.currentContext?.findRenderObject() as RenderBox?;
    final target = _registry.active;
    if (overlayBox != null &&
        overlayBox.hasSize &&
        overlayBox.attached &&
        target != null) {
      final markBox =
          target.markKey.currentContext?.findRenderObject() as RenderBox?;
      final wordBox =
          target.wordmarkKey.currentContext?.findRenderObject() as RenderBox?;
      if (markBox != null &&
          markBox.hasSize &&
          markBox.attached &&
          wordBox != null &&
          wordBox.hasSize &&
          wordBox.attached) {
        final markCenter = overlayBox.globalToLocal(
          markBox.localToGlobal(markBox.size.center(Offset.zero)),
        );
        final wordCenter = overlayBox.globalToLocal(
          wordBox.localToGlobal(wordBox.size.center(Offset.zero)),
        );
        return (
          markCenter: markCenter,
          wordCenter: wordCenter,
          markSize: target.markSize,
          wordSize: target.wordmarkSize,
        );
      }
    }

    // Fallback when the home brand has not mounted yet (e.g. HomeLoading or
    // isolated tests): match _SessionsHome's top-aligned header layout.
    final size = media.size;
    final targetStyle = brandDisplayTextStyle(
      fontSize: kHomeSessionsWordmarkSize,
      color: Colors.transparent,
    );
    final targetText = TextPainter(
      text: TextSpan(text: kAppName, style: targetStyle),
      textDirection: TextDirection.ltr,
      textScaler: media.textScaler,
    )..layout();
    final targetWordHeight = targetText.height;
    targetText.dispose();
    final top = media.padding.top + kHomeHeaderHeight + kHomeSessionsTopPadding;
    return (
      markCenter: Offset(size.width / 2, top + kHomeMarkSize / 2),
      wordCenter: Offset(
        size.width / 2,
        top + kHomeMarkSize + kHomeMarkGap + targetWordHeight / 2,
      ),
      markSize: kHomeMarkSize,
      wordSize: kHomeSessionsWordmarkSize,
    );
  }

  @override
  Widget build(BuildContext context) {
    if (_done) return widget.child;
    final colors = context.colors;
    final media = MediaQuery.of(context);
    return _BayaIntroScope(
      registry: _registry,
      child: Stack(
        key: _overlayKey,
        children: [
          widget.child,
          Positioned.fill(
            child: IgnorePointer(
              child: AnimatedBuilder(
                animation: Listenable.merge([_enter, _move, _lift]),
                builder: (context, _) {
                  final enter = Curves.easeOutCubic.transform(_enter.value);
                  final move = Curves.easeInOutCubic.transform(_move.value);
                  final lift = Curves.easeOut.transform(_lift.value);
                  final target = _resolveTarget(media);
                  // Sizes: large in the row, matching the home's live brand at
                  // the end of the glide.
                  final mark = lerpDouble(
                    kLaunchMarkSize,
                    target.markSize,
                    move,
                  )!;
                  final word = lerpDouble(64, target.wordSize, move)!;
                  final style = brandDisplayTextStyle(
                    fontSize: word,
                    color: colors.text,
                  );
                  final text = TextPainter(
                    text: TextSpan(text: kAppName, style: style),
                    textDirection: TextDirection.ltr,
                    textScaler: media.textScaler,
                  )..layout();
                  // Measured, then let go: only the numbers are kept.
                  final wordWidth = text.width;
                  final wordHeight = text.height;
                  text.dispose();
                  final size = media.size;
                  final rowCenter = Offset(size.width / 2, size.height / 2);
                  const rowGap = 14.0;
                  final rowWidth = mark + rowGap + wordWidth;
                  // Mark: alone mid-screen → left of the row → live home mark.
                  final markRow = Offset(
                    lerpDouble(
                      rowCenter.dx,
                      rowCenter.dx - rowWidth / 2 + mark / 2,
                      enter,
                    )!,
                    rowCenter.dy,
                  );
                  final markAt = Offset.lerp(markRow, target.markCenter, move)!;
                  // Name: right of the row → live home wordmark.
                  final wordRow = Offset(
                    rowCenter.dx + rowWidth / 2 - wordWidth / 2,
                    rowCenter.dy,
                  );
                  final wordAt = Offset.lerp(wordRow, target.wordCenter, move)!;
                  // Above the pages, so no Material of theirs: without one the
                  // name would wear Flutter's "missing Material" underline.
                  return Opacity(
                    opacity: 1 - lift,
                    child: Material(
                      type: MaterialType.transparency,
                      child: Stack(
                        key: const Key('baya-intro'),
                        children: [
                          Positioned.fill(child: ColoredBox(color: colors.bg)),
                          Positioned(
                            key: const Key('baya-intro-mark'),
                            left: markAt.dx - mark / 2,
                            top: markAt.dy - mark / 2,
                            child: AppMark(size: mark),
                          ),
                          Positioned(
                            key: const Key('baya-intro-wordmark'),
                            left: wordAt.dx - wordWidth / 2,
                            top: wordAt.dy - wordHeight / 2,
                            // Written in from the bird's side.
                            child: ClipRect(
                              child: Align(
                                alignment: Alignment.centerLeft,
                                widthFactor: Curves.easeOut.transform(enter),
                                child: Opacity(
                                  opacity: enter,
                                  child: Text(kAppName, style: style),
                                ),
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                  );
                },
              ),
            ),
          ),
        ],
      ),
    );
  }
}
