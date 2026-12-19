import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../theme.dart';

/// Settings bottom sheet: Appearance (System / Light / Dark), Server management,
/// Sign out, and About (Section 3.1 & 6.1).
Future<void> showSettingsSheet(
  BuildContext context, {
  required AppController controller,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (ctx) => _SettingsSheetBody(controller: controller),
  );
}

class _SettingsSheetBody extends StatelessWidget {
  const _SettingsSheetBody({required this.controller});

  final AppController controller;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);

    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final mode = controller.themeMode;
        return Padding(
          padding: const EdgeInsets.fromLTRB(20, 12, 20, 24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Center(
                child: Container(
                  width: 36,
                  height: 4,
                  margin: const EdgeInsets.only(bottom: 16),
                  decoration: BoxDecoration(
                    color: t.hairlineStrong,
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
              ),
              Text(
                'Settings',
                style: TextStyle(
                  fontSize: 17,
                  fontWeight: FontWeight.w600,
                  color: t.inkPrimary,
                ),
              ),
              const SizedBox(height: 16),
              Text(
                'Appearance',
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: FontWeight.w500,
                  color: t.inkSecondary,
                ),
              ),
              const SizedBox(height: 8),
              _ThemeOption(
                key: const Key('theme-option-system'),
                label: 'Follow system',
                selected: mode == ThemeMode.system,
                onTap: () => controller.setThemeMode(ThemeMode.system),
              ),
              _ThemeOption(
                key: const Key('theme-option-light'),
                label: 'Light',
                selected: mode == ThemeMode.light,
                onTap: () => controller.setThemeMode(ThemeMode.light),
              ),
              _ThemeOption(
                key: const Key('theme-option-dark'),
                label: 'Dark',
                selected: mode == ThemeMode.dark,
                onTap: () => controller.setThemeMode(ThemeMode.dark),
              ),
              const SizedBox(height: 12),
              Divider(height: 1, color: t.hairline),
              ListTile(
                contentPadding: EdgeInsets.zero,
                leading: Icon(Icons.dns_outlined, size: 20, color: t.inkPrimary),
                title: Text(
                  'Manage servers',
                  style: TextStyle(fontSize: 15, color: t.inkPrimary),
                ),
                trailing: Icon(Icons.chevron_right, size: 18, color: t.inkTertiary),
                onTap: () {
                  Navigator.of(context).pop();
                  controller.openServerSwitcher();
                },
              ),
              ListTile(
                key: const Key('settings-logout-button'),
                contentPadding: EdgeInsets.zero,
                leading: Icon(Icons.logout, size: 20, color: t.danger),
                title: Text(
                  controller.isNoAuthMode ? 'Disconnect' : 'Sign out',
                  style: TextStyle(fontSize: 15, color: t.danger),
                ),
                onTap: () {
                  Navigator.of(context).pop();
                  controller.logout();
                },
              ),
              Divider(height: 1, color: t.hairline),
              const SizedBox(height: 12),
              Row(
                mainAxisAlignment: MainAxisAlignment.spaceBetween,
                children: [
                  Text(
                    'MicroCrab Mobile',
                    style: TextStyle(fontSize: 13, color: t.inkSecondary),
                  ),
                  Text(
                    'v$kAppVersion',
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontFamilyFallback: kMonoFontFallback,
                      fontSize: 12,
                      color: t.inkTertiary,
                    ),
                  ),
                ],
              ),
            ],
          ),
        );
      },
    );
  }
}

class _ThemeOption extends StatelessWidget {
  const _ThemeOption({
    super.key,
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(McRadius.sm),
      child: Container(
        height: 44,
        padding: const EdgeInsets.symmetric(horizontal: 10),
        decoration: BoxDecoration(
          color: selected ? t.surfacePressed : Colors.transparent,
          borderRadius: BorderRadius.circular(McRadius.sm),
        ),
        child: Row(
          children: [
            Icon(
              selected ? Icons.radio_button_checked : Icons.radio_button_off,
              size: 18,
              color: selected ? t.inkPrimary : t.inkTertiary,
            ),
            const SizedBox(width: 10),
            Text(
              label,
              style: TextStyle(
                fontSize: 15,
                color: t.inkPrimary,
                fontWeight: selected ? FontWeight.w500 : FontWeight.w400,
              ),
            ),
          ],
        ),
      ),
    );
  }
}
