import 'package:app/l10n/l10n.dart';
import 'package:app/ui/core/branding/app_brand.dart';
import 'package:app/ui/core/themes/themes.dart';
import 'package:app/ui/core/widgets/baya_motion.dart';
import 'package:app/ui/core/widgets/baya_surface.dart';
import 'package:flutter/material.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

/// Onboarding step 1 — welcome. Deliberately static.
class WelcomeStep extends StatelessWidget {
  final VoidCallback onNext;
  const WelcomeStep({super.key, required this.onNext});

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return BayaReveal(
      offset: 12,
      child: SingleChildScrollView(
        padding: const EdgeInsets.symmetric(horizontal: 28, vertical: 24),
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 520),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                const Center(child: AppMark(size: 104)),
                const SizedBox(height: 24),
                Text(
                  kAppName,
                  textAlign: TextAlign.center,
                  style: brandDisplayTextStyle(
                    fontSize: 48,
                    color: colors.text,
                  ),
                ),
                const SizedBox(height: 4),
                Text(
                  context.l10n.aboutTagline,
                  textAlign: TextAlign.center,
                  style: context.typo.sansBody.copyWith(
                    fontSize: BayaType.callout,
                    fontWeight: FontWeight.w500,
                    color: colors.muted2,
                  ),
                ),
                const SizedBox(height: 28),
                BayaSurface(
                  radius: 26,
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(18, 16, 18, 16),
                    child: Column(
                      children: [
                        _FeatureRow(
                          icon: LucideIcons.scanQrCode,
                          title: context.l10n.pairSecurely,
                          subtitle: context.l10n.pairSecurelyHint,
                        ),
                        const SizedBox(height: 15),
                        _FeatureRow(
                          icon: LucideIcons.layoutDashboard,
                          title: context.l10n.keepWorkspaces,
                          subtitle: context.l10n.keepWorkspacesHint,
                        ),
                        const SizedBox(height: 15),
                        _FeatureRow(
                          icon: LucideIcons.messageSquareText,
                          title: context.l10n.continueAnywhere,
                          subtitle: context.l10n.continueAnywhereHint,
                        ),
                      ],
                    ),
                  ),
                ),
                const SizedBox(height: 26),
                BayaButton(
                  onPressed: onNext,
                  label: Text(context.l10n.getStarted),
                  minimumSize: const Size.fromHeight(52),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class _FeatureRow extends StatelessWidget {
  const _FeatureRow({
    required this.icon,
    required this.title,
    required this.subtitle,
  });

  final IconData icon;
  final String title;
  final String subtitle;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    return Row(
      children: [
        Container(
          width: 40,
          height: 40,
          decoration: BoxDecoration(
            color: colors.selection,
            borderRadius: BorderRadius.circular(BayaRadius.md),
          ),
          child: Icon(icon, size: 20, color: colors.accent),
        ),
        const SizedBox(width: 13),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                title,
                style: context.typo.sansBody.copyWith(
                  fontSize: BayaType.subhead,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 2),
              Text(
                subtitle,
                style: context.typo.sansBody.copyWith(
                  fontSize: BayaType.caption,
                  height: 1.35,
                  color: colors.muted,
                ),
              ),
            ],
          ),
        ),
      ],
    );
  }
}
