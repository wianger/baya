import 'package:app/domain/value_objects/font_scale.dart';
import 'package:app/l10n/l10n.dart';

export 'package:app/domain/value_objects/font_scale.dart';

extension AppFontScaleL10n on AppFontScale {
  String localizedLabel(AppLocalizations l10n) => switch (this) {
    AppFontScale.small => l10n.fontSmall,
    AppFontScale.standard => l10n.fontDefault,
    AppFontScale.large => l10n.fontLarge,
    AppFontScale.extraLarge => l10n.fontExtraLarge,
  };
}
