/// A page's text fields follow the phone's keyboard: put away (its hide
/// key, the back gesture), the field lets go of focus, so the next tap
/// brings the keyboard up again; a drag down over the page puts it away.
library;

import 'dart:math' as math;

import 'package:flutter/widgets.dart';

mixin KeyboardFollow<T extends StatefulWidget>
    on State<T>, WidgetsBindingObserver {
  double _keyboard = 0;
  double _peak = 0;

  void followKeyboard() => WidgetsBinding.instance.addObserver(this);

  void stopFollowingKeyboard() => WidgetsBinding.instance.removeObserver(this);

  /// The keyboard is up now.
  bool get keyboardUp => _keyboard > 0;

  /// A drag down over the page: the keyboard goes, as in a chat.
  void dragDown(double dy) {
    if (dy > 2 && keyboardUp) FocusManager.instance.primaryFocus?.unfocus();
  }

  @override
  void didChangeMetrics() {
    if (!mounted) return;
    final keyboard = View.of(context).viewInsets.bottom;
    final closing = keyboard < _keyboard && keyboard < _peak * .85;
    _keyboard = keyboard;
    _peak = keyboard == 0 ? 0 : math.max(_peak, keyboard);
    if (closing) FocusManager.instance.primaryFocus?.unfocus();
  }
}
