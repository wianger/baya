import 'package:app/ui/core/themes/app_colors.dart';
import 'package:flutter/material.dart';

/// Inter for the interface (as DeepSeek uses it) and JetBrains Mono for
/// code; scripts Inter lacks (Chinese among them) fall back to the system
/// face.
const String kSansFamily = 'Inter';
const String kMonoFamily = 'JetBrains Mono';

/// Code shows every character as typed: no ligatures or contextual
/// alternates merging `--`, `->` or `!=`.
const _literal = [
  FontFeature.disable('liga'),
  FontFeature.disable('calt'),
  FontFeature.disable('dlig'),
];

/// System fallback handles CJK and other scripts.
const List<String>? kFontFallback = null;

/// The Baya wordmark's script face (OFL, bundled).
const kWordmarkFamily = 'Pinyon Script';

/// The Baya wordmark, set in Pinyon Script.
TextStyle brandDisplayTextStyle({
  required double fontSize,
  FontWeight fontWeight = FontWeight.w400,
  Color? color,
}) {
  return TextStyle(
    fontFamily: kWordmarkFamily,
    fontSize: fontSize,
    fontWeight: fontWeight,
    color: color,
    letterSpacing: .2,
    height: 1.2,
  );
}

/// Typographic styles for the app, themed per brightness (colors baked in so
/// the common case — `context.typo.mono` — is correct without a `.copyWith`).
///
/// This is the SINGLE source of truth for text styles. Widgets read
/// `context.typo.<style>` and `.copyWith(...)` only for one-off size/weight
/// tweaks — never re-declaring `fontFamily`.
///
/// Registered on [ThemeData.extensions]; resolve via
/// `Theme.of(context).extension<AppTypography>()`.
@immutable
class AppTypography extends ThemeExtension<AppTypography> {
  const AppTypography({
    required this.mono,
    required this.monoSmall,
    required this.sansBody,
  });

  /// Primary monospace style (chat code, terminal chrome). Was `kMonoStyle`.
  final TextStyle mono;

  /// Small monospace style for paths and compact technical values.
  final TextStyle monoSmall;

  /// Sans body text. Was `kSansBody`.
  final TextStyle sansBody;

  /// Agent replies: 16 on 28, as DeepSeek sets its answers.
  TextStyle get reading => sansBody.copyWith(
    fontFamily: kSansFamily,
    fontSize: 16,
    height: 28 / 16,
    letterSpacing: -0.1,
  );

  /// Reasoning and other secondary prose: 14 on 24.
  TextStyle get readingSmall => reading.copyWith(fontSize: 14, height: 24 / 14);

  /// Top-bar titles: 17, semibold.
  TextStyle get title => sansBody.copyWith(
    fontSize: 17,
    height: 24 / 17,
    fontWeight: FontWeight.w600,
  );

  /// The empty state's greeting: 22, semibold.
  TextStyle get greeting => sansBody.copyWith(
    fontSize: 22,
    height: 30 / 22,
    fontWeight: FontWeight.w600,
    letterSpacing: -0.3,
  );

  /// Build the style set for a given color palette so text colors track the
  /// active theme. [monoColor] is the resting mono text color (was the
  /// hardcoded `0xFFE6E6E6` in dark).
  factory AppTypography.fromColors(AppColors c, {required Color monoColor}) {
    return AppTypography(
      mono: TextStyle(
        fontFamily: kMonoFamily,
        fontSize: 13,
        color: monoColor,
        height: 22 / 13,
        letterSpacing: 0,
        fontFeatures: _literal,
      ),
      monoSmall: TextStyle(
        fontFamily: kMonoFamily,
        fontSize: 12.0,
        color: c.muted2,
        height: 1.4,
        fontFeatures: _literal,
      ),
      sansBody: TextStyle(
        fontFamily: kSansFamily,
        fontSize: 15.0,
        color: c.text,
        height: 1.55,
        letterSpacing: -0.1,
      ),
    );
  }

  static final AppTypography dark = AppTypography.fromColors(
    AppColors.dark,
    monoColor: AppColors.dark.text,
  );

  static final AppTypography light = AppTypography.fromColors(
    AppColors.light,
    monoColor: AppColors.light.text,
  );

  @override
  AppTypography copyWith({
    TextStyle? mono,
    TextStyle? monoSmall,
    TextStyle? sansBody,
  }) {
    return AppTypography(
      mono: mono ?? this.mono,
      monoSmall: monoSmall ?? this.monoSmall,
      sansBody: sansBody ?? this.sansBody,
    );
  }

  @override
  AppTypography lerp(ThemeExtension<AppTypography>? other, double t) {
    if (other is! AppTypography) return this;
    return AppTypography(
      mono: TextStyle.lerp(mono, other.mono, t)!,
      monoSmall: TextStyle.lerp(monoSmall, other.monoSmall, t)!,
      sansBody: TextStyle.lerp(sansBody, other.sansBody, t)!,
    );
  }
}

/// The app's only text sizes. Every `fontSize` in the UI is one of these, so
/// the same kind of text is the same size on every screen.
abstract final class BayaType {
  /// Badges, timestamps, small print.
  static const double caption = 12;

  /// Secondary lines: subtitles, hints, metadata, code.
  static const double footnote = 13;

  /// Labels and compact rows.
  static const double subhead = 14;

  /// Body text and list rows.
  static const double body = 15;

  /// Inputs, composer and menu items.
  static const double callout = 16;

  /// Page and sheet titles.
  static const double title = 17;

  /// Large headings.
  static const double headline = 20;

  /// A screen's one big figure or title.
  static const double display = 28;
}

/// The app's only corner radii, small to large.
abstract final class BayaRadius {
  /// Chips, swatches, small marks.
  static const double xs = 4;

  /// Badges and compact controls.
  static const double sm = 8;

  /// Boxes inside a card: code, fields, option rows.
  static const double md = 12;

  /// Cards and grouped rows.
  static const double lg = 16;

  /// Large cards and sheets' inner panels.
  static const double xl = 24;

  /// Floating panels: dialogs, notices, the composer, asking cards.
  static const double panel = 28;

  /// Fully rounded ends.
  static const double pill = 999;
}
