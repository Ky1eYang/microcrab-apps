import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../theme.dart';

/// Bottom sheet for switching servers or opening full server management (Section 4.4).
Future<void> showServerSwitcherSheet(
  BuildContext context, {
  required AppController controller,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (ctx) => _ServerSwitcherSheetBody(controller: controller),
  );
}

class _ServerSwitcherSheetBody extends StatelessWidget {
  const _ServerSwitcherSheetBody({required this.controller});

  final AppController controller;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);

    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final activeId = controller.activeProfile?.id;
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
                'Switch server',
                style: TextStyle(
                  fontSize: 17,
                  fontWeight: FontWeight.w600,
                  color: t.inkPrimary,
                ),
              ),
              const SizedBox(height: 12),
              for (var i = 0; i < controller.profiles.length; i++) ...[
                if (i > 0) Divider(height: 1, color: t.hairline),
                _ServerProfileRow(
                  label: controller.profiles[i].label,
                  url: controller.profiles[i].serverUrl,
                  isActive: controller.profiles[i].id == activeId,
                  statusText: controller.profiles[i].id == activeId
                      ? (controller.isNoAuthMode
                          ? 'LAN · No sign-in'
                          : 'Signed in')
                      : null,
                  onTap: () {
                    Navigator.of(context).pop();
                    if (controller.profiles[i].id != activeId) {
                      controller.selectServerProfile(controller.profiles[i]);
                    }
                  },
                ),
              ],
              const SizedBox(height: 8),
              Divider(height: 1, color: t.hairline),
              ListTile(
                contentPadding: EdgeInsets.zero,
                leading: Icon(Icons.add, size: 20, color: t.inkPrimary),
                title: Text(
                  'Add or manage servers',
                  style: TextStyle(fontSize: 15, color: t.inkPrimary),
                ),
                onTap: () {
                  Navigator.of(context).pop();
                  controller.openServerSwitcher();
                },
              ),
              if (!controller.isNoAuthMode)
                ListTile(
                  key: const Key('sheet-logout-button'),
                  contentPadding: EdgeInsets.zero,
                  leading: Icon(Icons.logout, size: 20, color: t.danger),
                  title: Text(
                    'Sign out',
                    style: TextStyle(fontSize: 15, color: t.danger),
                  ),
                  onTap: () {
                    Navigator.of(context).pop();
                    controller.logout();
                  },
                ),
            ],
          ),
        );
      },
    );
  }
}

class _ServerProfileRow extends StatelessWidget {
  const _ServerProfileRow({
    required this.label,
    required this.url,
    required this.isActive,
    this.statusText,
    required this.onTap,
  });

  final String label;
  final String url;
  final bool isActive;
  final String? statusText;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return InkWell(
      onTap: onTap,
      borderRadius: BorderRadius.circular(McRadius.sm),
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 12),
        child: Row(
          children: [
            Icon(Icons.dns_outlined, size: 20, color: t.inkSecondary),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    label,
                    style: TextStyle(
                      fontSize: 15,
                      fontWeight: FontWeight.w500,
                      color: t.inkPrimary,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    statusText != null ? '$url · $statusText' : url,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontFamilyFallback: kMonoFontFallback,
                      fontSize: 12,
                      color: t.inkSecondary,
                    ),
                  ),
                ],
              ),
            ),
            if (isActive) Icon(Icons.check, size: 18, color: t.inkPrimary),
          ],
        ),
      ),
    );
  }
}
