import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../responsive.dart';
import 'chat_pane.dart';
import 'session_list_pane.dart';

/// Adaptive workspace layout:
/// - Compact phone: single pane switching between SessionListPane and ChatPane
/// - Wide tablet / unfolded: master-detail split pane
/// - Foldable book posture: split pane aligned around vertical hinge bounds
class WorkspaceShell extends StatelessWidget {
  const WorkspaceShell({
    super.key,
    required this.controller,
  });

  final AppController controller;

  @override
  Widget build(BuildContext context) {
    final metrics = ResponsiveMetrics.of(context);

    if (metrics.isSplitPane) {
      return Scaffold(
        key: const Key('split-workspace-shell'),
        body: Row(
          children: [
            SizedBox(
              width: metrics.leftPaneWidth ?? 320,
              child: SessionListPane(
                controller: controller,
                onSessionSelected: (id) => controller.selectSession(id),
              ),
            ),
            if (metrics.hingeWidth > 0)
              SizedBox(width: metrics.hingeWidth)
            else
              const VerticalDivider(width: 1),
            Expanded(
              child: ChatPane(
                key: ValueKey('split-chat-${controller.selectedSessionId}'),
                controller: controller,
              ),
            ),
          ],
        ),
      );
    }

    // Compact phone layout: show chat when a session is selected, else session list.
    if (controller.selectedSessionId != null) {
      return ChatPane(
        key: const Key('compact-chat-pane'),
        controller: controller,
        showBackButton: true,
        onBack: () => controller.selectSession(null),
      );
    }

    return SessionListPane(
      key: const Key('compact-session-list'),
      controller: controller,
      onSessionSelected: (id) => controller.selectSession(id),
    );
  }
}
