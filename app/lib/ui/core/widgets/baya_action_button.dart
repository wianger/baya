/// One full-width answer to an agent: the same button wherever an agent
/// waits on the person (its own question card, or a pane's prompt).
library;

import 'package:app/ui/core/themes/themes.dart';
import 'package:flutter/material.dart';

/// How strongly a choice is offered.
enum BayaActionTone {
  /// The choice to make: filled.
  primary,

  /// A broader yes: plain text.
  secondary,

  /// A no: tinted with the error colour.
  danger,

  /// Any other choice: outlined.
  neutral,
}

class BayaActionButton extends StatelessWidget {
  const BayaActionButton({
    super.key,
    required this.label,
    required this.tone,
    required this.onPressed,
    this.busy = false,
  });

  final String label;
  final BayaActionTone tone;

  /// Null while it can't be pressed (another answer is on its way).
  final VoidCallback? onPressed;

  /// This answer is on its way: a spinner beside its label.
  final bool busy;

  static const double height = 46;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final (background, foreground) = switch (tone) {
      BayaActionTone.primary => (colors.accent, colors.onAccent),
      BayaActionTone.danger => (
        colors.error.withValues(alpha: .16),
        colors.error,
      ),
      BayaActionTone.secondary ||
      BayaActionTone.neutral => (Colors.transparent, colors.text),
    };
    final style = ButtonStyle(
      backgroundColor: WidgetStateProperty.resolveWith(
        (states) => states.contains(WidgetState.disabled)
            ? background.withValues(alpha: background.a * .5)
            : background,
      ),
      foregroundColor: WidgetStatePropertyAll(foreground),
      elevation: const WidgetStatePropertyAll(0),
      shape: const WidgetStatePropertyAll(StadiumBorder()),
      side: WidgetStatePropertyAll(
        tone == BayaActionTone.neutral
            ? BorderSide(color: colors.border)
            : BorderSide.none,
      ),
      padding: const WidgetStatePropertyAll(
        EdgeInsets.symmetric(horizontal: 18),
      ),
    );
    final text = Text(
      label,
      maxLines: busy ? 1 : 2,
      overflow: TextOverflow.ellipsis,
      textAlign: TextAlign.center,
      style: context.typo.sansBody.copyWith(
        fontSize: BayaType.subhead,
        fontWeight: FontWeight.w600,
        color: foreground,
      ),
    );
    return SizedBox(
      width: double.infinity,
      height: height,
      child: TextButton(
        onPressed: onPressed,
        style: style,
        child: busy
            ? Row(
                mainAxisSize: MainAxisSize.min,
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  SizedBox.square(
                    dimension: 14,
                    child: CircularProgressIndicator(
                      strokeWidth: 1.8,
                      color: foreground,
                    ),
                  ),
                  const SizedBox(width: 8),
                  Flexible(child: text),
                ],
              )
            : text,
      ),
    );
  }
}
