import 'package:app/ui/core/themes/app_colors.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

double _contrast(Color a, Color b) {
  final la = a.computeLuminance();
  final lb = b.computeLuminance();
  return (la > lb ? (la + .05) / (lb + .05) : (lb + .05) / (la + .05));
}

void main() {
  test('light status colours stay AA on the page and on cards', () {
    final colors = AppColors.light;
    for (final (name, color) in [
      ('success', colors.success),
      ('warning', colors.warning),
      ('working', colors.working),
    ]) {
      expect(
        _contrast(color, colors.bg),
        greaterThanOrEqualTo(4.5),
        reason: '$name on bg',
      );
      expect(
        _contrast(color, colors.surface),
        greaterThanOrEqualTo(4.5),
        reason: '$name on surface',
      );
    }
  });
}
