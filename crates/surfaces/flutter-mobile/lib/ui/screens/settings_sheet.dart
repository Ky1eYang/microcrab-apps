import 'package:material_ui/material_ui.dart';

import '../../auth/tls_pin.dart';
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

  Future<void> _showTlsPinDialog(BuildContext context) async {
    final active = controller.activeProfile;
    if (active == null) return;
    final ctrl = TextEditingController(
      text: active.pinnedCertSha256 != null
          ? formatCertFingerprint(active.pinnedCertSha256!)
          : '',
    );
    String? errorText;
    final result = await showDialog<({bool save, String? pin})>(
      context: context,
      builder: (ctx) => StatefulBuilder(
        builder: (ctx, setState) => AlertDialog(
          title: const Text('TLS Certificate Pin'),
          content: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text(
                'Optional SHA-256 fingerprint of the leaf certificate for ${active.baseUri.host}. Leave empty to require platform CA trust.',
                style: const TextStyle(fontSize: 13),
              ),
              const SizedBox(height: 12),
              TextField(
                key: const Key('settings-tls-pin-field'),
                controller: ctrl,
                autocorrect: false,
                maxLines: 3,
                minLines: 1,
                style: const TextStyle(fontFamily: 'monospace', fontSize: 12),
                decoration: InputDecoration(
                  hintText: 'AA:BB:CC:... (64 hex chars)',
                  errorText: errorText,
                ),
              ),
            ],
          ),
          actions: [
            if (active.pinnedCertSha256 != null)
              TextButton(
                key: const Key('settings-tls-pin-clear'),
                onPressed: () => Navigator.of(ctx).pop((save: true, pin: null)),
                child: const Text('Clear pin'),
              ),
            TextButton(
              onPressed: () => Navigator.of(ctx).pop(),
              child: const Text('Cancel'),
            ),
            FilledButton(
              key: const Key('settings-tls-pin-save'),
              onPressed: () {
                final raw = ctrl.text.trim();
                if (raw.isEmpty) {
                  Navigator.of(ctx).pop((save: true, pin: null));
                  return;
                }
                final normalized = normalizeCertFingerprint(raw);
                if (normalized == null) {
                  setState(() {
                    errorText = 'Enter a valid 64-hex SHA-256 fingerprint';
                  });
                  return;
                }
                Navigator.of(ctx).pop((save: true, pin: normalized));
              },
              child: const Text('Save'),
            ),
          ],
        ),
      ),
    );
    ctrl.dispose();
    if (result != null && result.save) {
      await controller.updateActiveServerTlsPin(result.pin);
    }
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);

    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final mode = controller.themeMode;
        final activePin = controller.activeProfile?.pinnedCertSha256;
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
              if (controller.activeProfile != null)
                ListTile(
                  key: const Key('settings-tls-pin-tile'),
                  contentPadding: EdgeInsets.zero,
                  leading: Icon(Icons.verified_user_outlined, size: 20, color: t.inkPrimary),
                  title: Text(
                    'TLS certificate pin',
                    style: TextStyle(fontSize: 15, color: t.inkPrimary),
                  ),
                  subtitle: Text(
                    activePin != null
                        ? '${activePin.substring(0, 12).toUpperCase()}… (pinned)'
                        : 'Platform CA trust',
                    style: TextStyle(fontSize: 12, color: t.inkSecondary),
                  ),
                  trailing: Icon(Icons.chevron_right, size: 18, color: t.inkTertiary),
                  onTap: () => _showTlsPinDialog(context),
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
