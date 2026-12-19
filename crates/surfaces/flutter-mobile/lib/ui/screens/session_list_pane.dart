import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../../connected/models.dart';
import '../theme.dart';
import 'error_banner.dart';

/// Left-hand master pane (tablet/foldable) or primary screen (phone) listing
/// server-owned Chat Only CTA, Remote Host projects, and pinned/recent sessions.
class SessionListPane extends StatelessWidget {
  const SessionListPane({
    super.key,
    required this.controller,
    required this.onSessionSelected,
  });

  final AppController controller;
  final ValueChanged<String> onSessionSelected;

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final sessions = controller.filteredSessions;
    final pinned = sessions.where((s) => controller.pinnedSessionIds.contains(s.id)).toList();
    final others = sessions.where((s) => !controller.pinnedSessionIds.contains(s.id)).toList();

    return Scaffold(
      appBar: AppBar(
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              controller.activeProfile?.label ?? 'Microcrab',
              style: const TextStyle(fontWeight: FontWeight.w700, fontSize: 16),
            ),
            if (controller.identity != null)
              Text(
                controller.identity!.displayName,
                style: Theme.of(context).textTheme.bodySmall?.copyWith(
                      color: tokens.inkSecondary,
                    ),
              ),
          ],
        ),
        actions: [
          IconButton(
            key: const Key('switch-server-button'),
            tooltip: 'Switch server',
            icon: const Icon(Icons.dns_outlined),
            onPressed: controller.openServerSwitcher,
          ),
          IconButton(
            tooltip: 'Refresh',
            icon: const Icon(Icons.refresh),
            onPressed: controller.busy ? null : controller.refreshWorkspace,
          ),
          IconButton(
            key: const Key('logout-button'),
            tooltip: 'Sign out',
            icon: const Icon(Icons.logout),
            onPressed: controller.logout,
          ),
        ],
      ),
      body: Column(
        children: [
          ControllerErrorBanner(controller: controller),
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 8, 12, 8),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                TextField(
                  key: const Key('session-search-field'),
                  onChanged: controller.setSearchQuery,
                  decoration: const InputDecoration(
                    hintText: 'Search sessions...',
                    prefixIcon: Icon(Icons.search, size: 18),
                    isDense: true,
                  ),
                ),
                const SizedBox(height: 10),
                FilledButton.icon(
                  key: const Key('new-chat-only-button'),
                  onPressed: (controller.busy || controller.creatingSession)
                      ? null
                      : () async {
                          final created = await controller.createChatOnlySession();
                          if (created != null) {
                            onSessionSelected(created.id);
                          }
                        },
                  icon: controller.creatingSession
                      ? const SizedBox(
                          key: Key('new-chat-only-spinner'),
                          width: 16,
                          height: 16,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : const Icon(Icons.chat_bubble_outline, size: 18),
                  label: Text(controller.creatingSession ? 'Creating...' : 'New Chat Only'),
                ),
              ],
            ),
          ),
          const Divider(height: 1),
          Expanded(
            child: ListView(
              padding: const EdgeInsets.all(12),
              children: [
                if (controller.projects.isNotEmpty) ...[
                  _SectionHeader(title: 'Remote Host Projects (${controller.projects.length})'),
                  const SizedBox(height: 6),
                  for (final project in controller.projects) ...[
                    _ProjectTile(
                      project: project,
                      onNewSession: () async {
                        final created = await controller.createProjectSession(project.id);
                        if (created != null) {
                          onSessionSelected(created.id);
                        }
                      },
                    ),
                    const SizedBox(height: 6),
                  ],
                  const SizedBox(height: 10),
                ],
                if (pinned.isNotEmpty) ...[
                  _SectionHeader(title: 'Pinned (${pinned.length})'),
                  const SizedBox(height: 6),
                  for (final s in pinned) ...[
                    _SessionTile(
                      session: s,
                      selected: controller.selectedSessionId == s.id,
                      pinned: true,
                      hasDraft: controller.draftForSession(s.id).isNotEmpty,
                      onTap: () => onSessionSelected(s.id),
                      onTogglePin: () => controller.togglePinSession(s.id),
                    ),
                    const SizedBox(height: 6),
                  ],
                  const SizedBox(height: 10),
                ],
                _SectionHeader(title: 'Sessions (${others.length})'),
                const SizedBox(height: 6),
                if (others.isEmpty && pinned.isEmpty)
                  Padding(
                    padding: const EdgeInsets.symmetric(vertical: 24),
                    child: Center(
                      child: Text(
                        controller.searchQuery.isEmpty
                            ? 'No sessions yet. Start a Chat Only session above.'
                            : 'No matching sessions.',
                        style: TextStyle(color: tokens.inkSecondary),
                      ),
                    ),
                  )
                else
                  for (final s in others) ...[
                    _SessionTile(
                      session: s,
                      selected: controller.selectedSessionId == s.id,
                      pinned: false,
                      hasDraft: controller.draftForSession(s.id).isNotEmpty,
                      onTap: () => onSessionSelected(s.id),
                      onTogglePin: () => controller.togglePinSession(s.id),
                    ),
                    const SizedBox(height: 6),
                  ],
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _SectionHeader extends StatelessWidget {
  const _SectionHeader({required this.title});

  final String title;

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    return Text(
      title.toUpperCase(),
      style: TextStyle(
        fontSize: 11,
        fontWeight: FontWeight.w700,
        letterSpacing: 0.6,
        color: tokens.inkSecondary,
      ),
    );
  }
}

class _ProjectTile extends StatelessWidget {
  const _ProjectTile({
    required this.project,
    required this.onNewSession,
  });

  final NativeProject project;
  final VoidCallback onNewSession;

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    return Card(
      child: ListTile(
        dense: true,
        leading: Icon(
          Icons.folder_outlined,
          color: project.hostConnected ? tokens.accent : tokens.inkSecondary,
        ),
        title: Text(project.name, style: const TextStyle(fontWeight: FontWeight.w600)),
        subtitle: Text(
          project.hostConnected ? 'Host online' : 'Host offline',
          style: TextStyle(
            fontSize: 12,
            color: project.hostConnected ? tokens.success : tokens.inkSecondary,
          ),
        ),
        trailing: IconButton(
          tooltip: 'New session in ${project.name}',
          icon: const Icon(Icons.add_circle_outline),
          onPressed: onNewSession,
        ),
      ),
    );
  }
}

class _SessionTile extends StatelessWidget {
  const _SessionTile({
    required this.session,
    required this.selected,
    required this.pinned,
    required this.hasDraft,
    required this.onTap,
    required this.onTogglePin,
  });

  final NativeSession session;
  final bool selected;
  final bool pinned;
  final bool hasDraft;
  final VoidCallback onTap;
  final VoidCallback onTogglePin;

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final statusColor = session.isRunning
        ? tokens.accent
        : (session.status == 'faulted' ? tokens.danger : tokens.inkSecondary);

    return Card(
      key: ValueKey('session-tile-${session.id}'),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(10),
        side: BorderSide(
          color: selected ? tokens.accent : tokens.border,
          width: selected ? 1.5 : 1,
        ),
      ),
      child: InkWell(
        borderRadius: BorderRadius.circular(10),
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
          child: Row(
            children: [
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      session.displayTitle,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontWeight: FontWeight.w600),
                    ),
                    const SizedBox(height: 6),
                    Wrap(
                      spacing: 6,
                      runSpacing: 4,
                      children: [
                        StatusBadge(
                          label: session.isChatOnly ? 'Chat Only' : 'Project',
                          color: session.isChatOnly ? tokens.accent : tokens.inkSecondary,
                        ),
                        StatusBadge(label: session.status, color: statusColor),
                        if (hasDraft)
                          StatusBadge(label: 'Draft', color: tokens.warning),
                      ],
                    ),
                  ],
                ),
              ),
              IconButton(
                key: ValueKey('pin-session-${session.id}'),
                tooltip: pinned ? 'Unpin session' : 'Pin session',
                icon: Icon(
                  pinned ? Icons.push_pin : Icons.push_pin_outlined,
                  size: 18,
                  color: pinned ? tokens.accent : tokens.inkSecondary,
                ),
                onPressed: onTogglePin,
              ),
            ],
          ),
        ),
      ),
    );
  }
}
