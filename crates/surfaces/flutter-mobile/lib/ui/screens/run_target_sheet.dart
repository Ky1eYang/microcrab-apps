import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../../connected/models.dart';
import '../theme.dart';

/// Bottom sheet for choosing Run Target (Chat Only / Remote Host Project),
/// Agent, and Mode (Section 4.5).
///
/// - On the draft-first home screen: Run Target, Agent, and Mode are all selectable.
/// - On an existing session: Run Target and Agent are read-only (server fixes them
///   at session creation); Mode can be switched via `PUT /api/v1/sessions/{id}/mode`.
Future<void> showRunTargetSheet(
  BuildContext context, {
  required AppController controller,
  NativeSession? activeSession,
}) {
  return showModalBottomSheet<void>(
    context: context,
    isScrollControlled: true,
    useSafeArea: true,
    builder: (ctx) => _RunTargetSheetBody(
      controller: controller,
      activeSession: activeSession,
    ),
  );
}

class _RunTargetSheetBody extends StatelessWidget {
  const _RunTargetSheetBody({
    required this.controller,
    this.activeSession,
  });

  final AppController controller;
  final NativeSession? activeSession;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final isExisting = activeSession != null;

    return ListenableBuilder(
      listenable: controller,
      builder: (context, _) {
        final draft = controller.draftTarget;
        final currentProjectId = isExisting ? activeSession!.projectId : draft.projectId;
        final catalog = currentProjectId != null
            ? controller.cachedProjectCatalog(currentProjectId)
            : null;
        final agents = catalog?.items ?? const <AgentCatalogItem>[];
        final currentAgent = isExisting ? activeSession!.agent : draft.agent;
        final currentMode = isExisting ? activeSession!.mode : draft.mode;

        AgentCatalogItem? selectedAgentItem;
        if (agents.isNotEmpty) {
          selectedAgentItem = agents.firstWhere(
            (a) => a.name == currentAgent,
            orElse: () => agents.first,
          );
        }
        final modes = selectedAgentItem?.mainModes ?? const <String>[];

        return ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: MediaQuery.of(context).size.height * 0.78,
          ),
          child: SingleChildScrollView(
            padding: const EdgeInsets.fromLTRB(20, 12, 20, 24),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              mainAxisSize: MainAxisSize.min,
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
                  'Run target',
                  style: TextStyle(
                    fontSize: 16,
                    fontWeight: FontWeight.w600,
                    color: t.inkPrimary,
                  ),
                ),
                if (isExisting) ...[
                  const SizedBox(height: 4),
                  Text(
                    'Run target is fixed when a chat is created. Start a new chat to switch.',
                    style: TextStyle(fontSize: 12, color: t.inkSecondary),
                  ),
                ],
                const SizedBox(height: 10),
                if (controller.canCreateAndroidSandbox ||
                    (isExisting && currentProjectId == null))
                  _TargetOptionRow(
                    selected: currentProjectId == null,
                    enabled: !isExisting && controller.canCreateAndroidSandbox,
                    title: isExisting && activeSession!.isBrowserSandbox
                        ? 'Browser Sandbox'
                        : 'Android Sandbox',
                    subtitle: isExisting && activeSession!.isBrowserSandbox
                        ? 'Browser-hosted sandbox conversation'
                        : 'Runs inside the isolated Android L2 sandbox service',
                    onTap: () {
                      controller.setDraftTarget(
                        draft.copyWith(
                          clearProject: true,
                          clearAgent: true,
                          clearMode: true,
                          clearComponent: true,
                        ),
                      );
                      Navigator.of(context).pop();
                    },
                  ),
                for (final project in controller.projects)
                  _TargetOptionRow(
                    selected: currentProjectId == project.id,
                    enabled: !isExisting,
                    title: project.name,
                    subtitle: project.root,
                    subtitleMonospace: true,
                    trailing: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        StatusDot(
                          color: project.hostConnected ? t.success : t.warning,
                          size: 6,
                        ),
                        const SizedBox(width: 5),
                        Text(
                          project.hostConnected ? 'Online' : 'Offline',
                          style: TextStyle(
                            fontSize: 12,
                            color: project.hostConnected ? t.success : t.warning,
                          ),
                        ),
                      ],
                    ),
                    onTap: () {
                      controller.setDraftTarget(
                        draft.copyWith(
                          projectId: project.id,
                          clearAgent: true,
                          clearMode: true,
                          clearComponent: true,
                        ),
                      );
                      Navigator.of(context).pop();
                    },
                  ),
                if (agents.isNotEmpty) ...[
                  const SizedBox(height: 12),
                  Divider(height: 1, color: t.hairline),
                  const SizedBox(height: 14),
                  Text(
                    'Agent',
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w600,
                      color: t.inkPrimary,
                    ),
                  ),
                  const SizedBox(height: 8),
                  for (final item in agents)
                    _TargetOptionRow(
                      selected: (currentAgent ?? selectedAgentItem?.name) == item.name,
                      enabled: !isExisting,
                      title: item.name,
                      onTap: () {
                        controller.setDraftTarget(
                          draft.copyWith(
                            agent: item.name,
                            component: item.component,
                            mode: item.mainModes.isNotEmpty ? item.mainModes.first : null,
                          ),
                        );
                      },
                    ),
                ],
                if (modes.isNotEmpty) ...[
                  const SizedBox(height: 12),
                  Text(
                    'Mode',
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w600,
                      color: t.inkPrimary,
                    ),
                  ),
                  const SizedBox(height: 8),
                  Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    children: [
                      for (final mode in modes)
                        InkWell(
                          onTap: () {
                            if (isExisting) {
                              controller.setSessionMode(activeSession!.id, mode);
                              Navigator.of(context).pop();
                            } else {
                              controller.setDraftTarget(draft.copyWith(mode: mode));
                            }
                          },
                          borderRadius: BorderRadius.circular(McRadius.pill),
                          child: Container(
                            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
                            decoration: BoxDecoration(
                              color: currentMode == mode ? t.surfacePressed : Colors.transparent,
                              borderRadius: BorderRadius.circular(McRadius.pill),
                              border: Border.all(
                                color: currentMode == mode ? t.hairlineStrong : t.hairline,
                              ),
                            ),
                            child: Text(
                              mode,
                              style: TextStyle(
                                fontSize: 13,
                                fontWeight: currentMode == mode ? FontWeight.w600 : FontWeight.w400,
                                color: currentMode == mode ? t.inkPrimary : t.inkSecondary,
                              ),
                            ),
                          ),
                        ),
                    ],
                  ),
                ],
              ],
            ),
          ),
        );
      },
    );
  }
}

class _TargetOptionRow extends StatelessWidget {
  const _TargetOptionRow({
    required this.selected,
    required this.enabled,
    required this.title,
    this.subtitle,
    this.subtitleMonospace = false,
    this.trailing,
    this.onTap,
  });

  final bool selected;
  final bool enabled;
  final String title;
  final String? subtitle;
  final bool subtitleMonospace;
  final Widget? trailing;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return InkWell(
      onTap: enabled ? onTap : null,
      borderRadius: BorderRadius.circular(McRadius.sm),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
        margin: const EdgeInsets.only(bottom: 4),
        decoration: BoxDecoration(
          color: selected ? t.surfacePressed : Colors.transparent,
          borderRadius: BorderRadius.circular(McRadius.sm),
        ),
        child: Row(
          children: [
            Icon(
              selected ? Icons.radio_button_checked : Icons.radio_button_off,
              size: 18,
              color: selected ? t.inkPrimary : (enabled ? t.inkTertiary : t.inkDisabled),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    title,
                    style: TextStyle(
                      fontSize: 15,
                      fontWeight: selected ? FontWeight.w500 : FontWeight.w400,
                      color: enabled || selected ? t.inkPrimary : t.inkSecondary,
                    ),
                  ),
                  if (subtitle != null && subtitle!.isNotEmpty) ...[
                    const SizedBox(height: 2),
                    Text(
                      subtitle!,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontFamily: subtitleMonospace ? 'monospace' : null,
                        fontFamilyFallback: subtitleMonospace ? kMonoFontFallback : null,
                        fontSize: 12,
                        color: t.inkSecondary,
                      ),
                    ),
                  ],
                ],
              ),
            ),
            if (trailing != null) ...[
              const SizedBox(width: 8),
              trailing!,
            ],
          ],
        ),
      ),
    );
  }
}
