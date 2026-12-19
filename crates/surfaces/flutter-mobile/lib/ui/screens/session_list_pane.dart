import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../../connected/models.dart';
import '../theme.dart';
import 'server_switcher_sheet.dart';
import 'settings_sheet.dart';

/// Session history drawer (mobile) / persistent sidebar (tablet/foldable)
/// following Section 4.3.
class SessionListPane extends StatefulWidget {
  const SessionListPane({
    super.key,
    required this.controller,
    required this.onSessionSelected,
    this.onNewChat,
    this.isDrawer = false,
  });

  final AppController controller;
  final ValueChanged<String> onSessionSelected;
  final VoidCallback? onNewChat;
  final bool isDrawer;

  @override
  State<SessionListPane> createState() => _SessionListPaneState();
}

class _SessionListPaneState extends State<SessionListPane> {
  final TextEditingController _searchController = TextEditingController();
  bool _searching = false;

  @override
  void initState() {
    super.initState();
    _searchController.text = widget.controller.searchQuery;
  }

  @override
  void dispose() {
    _searchController.dispose();
    super.dispose();
  }

  String _dateGroupLabel(int updatedAtMs, DateTime now) {
    if (updatedAtMs <= 0) return 'Earlier';
    final dt = DateTime.fromMillisecondsSinceEpoch(updatedAtMs).toLocal();
    final today = DateTime(now.year, now.month, now.day);
    final itemDay = DateTime(dt.year, dt.month, dt.day);
    final diff = today.difference(itemDay).inDays;
    if (diff <= 0) return 'Today';
    if (diff == 1) return 'Yesterday';
    if (diff < 7) return 'Last 7 days';
    final m = dt.month.toString().padLeft(2, '0');
    final d = dt.day.toString().padLeft(2, '0');
    return dt.year == now.year ? '$m-$d' : '${dt.year}-$m-$d';
  }

  List<_HistoryEntry> _buildGroupedEntries(List<NativeSession> sessions) {
    final q = widget.controller.searchQuery.trim();
    if (q.isNotEmpty) {
      return [for (final s in sessions) _HistoryEntry.session(s)];
    }

    final pinned = widget.controller.pinnedSessionIds;
    final now = DateTime.now();
    final entries = <_HistoryEntry>[];
    String? currentGroup;

    for (final s in sessions) {
      final group = pinned.contains(s.id) ? 'Pinned' : _dateGroupLabel(s.updatedAtMs, now);
      if (group != currentGroup) {
        currentGroup = group;
        entries.add(_HistoryEntry.header(group));
      }
      entries.add(_HistoryEntry.session(s));
    }
    return entries;
  }

  Future<void> _showRenameDialog(NativeSession session) async {
    final ctrl = TextEditingController(text: session.displayTitle);
    final next = await showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Rename chat'),
        content: TextField(
          controller: ctrl,
          autofocus: true,
          decoration: const InputDecoration(hintText: 'Chat title'),
          onSubmitted: (v) => Navigator.of(ctx).pop(v),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(ctx).pop(ctrl.text),
            child: const Text('Save'),
          ),
        ],
      ),
    );
    ctrl.dispose();
    if (next != null && next.trim().isNotEmpty) {
      await widget.controller.renameSession(session.id, next.trim());
    }
  }

  Future<void> _confirmArchive(NativeSession session) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Archive chat'),
        content: const Text('Archive this chat? It will be removed from the list.'),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(ctx).pop(false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(ctx).pop(true),
            child: const Text('Archive'),
          ),
        ],
      ),
    );
    if (ok == true) {
      await widget.controller.archiveSession(session.id);
    }
  }

  Future<void> _openItemMenu(NativeSession session) async {
    unawaited(HapticFeedback.selectionClick());
    final isPinned = widget.controller.pinnedSessionIds.contains(session.id);
    final t = McThemeTokens.of(context);
    await showModalBottomSheet<void>(
      context: context,
      builder: (ctx) => SafeArea(
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 16, 16),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              ListTile(
                key: ValueKey('pin-session-${session.id}'),
                leading: Icon(
                  isPinned ? Icons.push_pin_outlined : Icons.push_pin,
                  size: 20,
                  color: t.inkPrimary,
                ),
                title: Text(isPinned ? 'Unpin' : 'Pin'),
                onTap: () {
                  Navigator.of(ctx).pop();
                  widget.controller.togglePinSession(session.id);
                },
              ),
              ListTile(
                leading: Icon(Icons.edit_outlined, size: 20, color: t.inkPrimary),
                title: const Text('Rename'),
                onTap: () {
                  Navigator.of(ctx).pop();
                  _showRenameDialog(session);
                },
              ),
              ListTile(
                leading: Icon(Icons.archive_outlined, size: 20, color: t.danger),
                title: Text('Archive', style: TextStyle(color: t.danger)),
                onTap: () {
                  Navigator.of(ctx).pop();
                  _confirmArchive(session);
                },
              ),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);

    return ListenableBuilder(
      listenable: widget.controller,
      builder: (context, _) {
        final sessions = widget.controller.filteredSessions;
        final entries = _buildGroupedEntries(sessions);
        final profile = widget.controller.activeProfile;
        final authSubtitle = widget.controller.isNoAuthMode
            ? 'LAN · No sign-in'
            : (widget.controller.identity?.displayName != null
                ? 'Signed in · ${widget.controller.identity!.displayName}'
                : 'Signed in');

        return Material(
          color: t.drawer,
          child: SafeArea(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(16, 12, 8, 8),
                  child: _searching
                      ? Row(
                          children: [
                            Expanded(
                              child: TextField(
                                key: const Key('session-search-field'),
                                controller: _searchController,
                                autofocus: true,
                                onChanged: widget.controller.setSearchQuery,
                                style: TextStyle(fontSize: 15, color: t.inkPrimary),
                                decoration: InputDecoration(
                                  hintText: 'Search chats…',
                                  prefixIcon: Icon(Icons.search, size: 18, color: t.inkSecondary),
                                  contentPadding: const EdgeInsets.symmetric(
                                    horizontal: 10,
                                    vertical: 8,
                                  ),
                                ),
                              ),
                            ),
                            TextButton(
                              onPressed: () {
                                _searchController.clear();
                                widget.controller.setSearchQuery('');
                                setState(() => _searching = false);
                              },
                              child: const Text('Cancel'),
                            ),
                          ],
                        )
                      : Row(
                          children: [
                            Expanded(
                              child: Text(
                                'Chats',
                                style: TextStyle(
                                  fontSize: 17,
                                  fontWeight: FontWeight.w600,
                                  color: t.inkPrimary,
                                ),
                              ),
                            ),
                            IconButton(
                              key: const Key('session-search-toggle'),
                              tooltip: 'Search chats',
                              icon: Icon(Icons.search, size: 20, color: t.inkSecondary),
                              onPressed: () => setState(() => _searching = true),
                            ),
                          ],
                        ),
                ),
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                  child: InkWell(
                    key: const Key('new-chat-only-button'),
                    onTap: () {
                      if (widget.onNewChat != null) {
                        widget.onNewChat!();
                      } else {
                        widget.controller.startNewDraftSession();
                      }
                    },
                    borderRadius: BorderRadius.circular(McRadius.sm),
                    child: Container(
                      height: 44,
                      padding: const EdgeInsets.symmetric(horizontal: 10),
                      child: Row(
                        children: [
                          Icon(Icons.edit_square, size: 18, color: t.inkPrimary),
                          const SizedBox(width: 10),
                          Text(
                            'New chat',
                            style: TextStyle(
                              fontSize: 15,
                              fontWeight: FontWeight.w500,
                              color: t.inkPrimary,
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
                const SizedBox(height: 4),
                Expanded(
                  child: RefreshIndicator(
                    onRefresh: widget.controller.refreshWorkspace,
                    child: entries.isEmpty
                        ? ListView(
                            physics: const AlwaysScrollableScrollPhysics(),
                            padding: const EdgeInsets.all(20),
                            children: [
                              Text(
                                widget.controller.searchQuery.trim().isNotEmpty
                                    ? 'No matching chats.'
                                    : 'No chats yet. Start typing to begin.',
                                style: TextStyle(fontSize: 13, color: t.inkSecondary),
                              ),
                            ],
                          )
                        : ListView.builder(
                            padding: const EdgeInsets.only(bottom: 12),
                            itemCount: entries.length,
                            itemBuilder: (context, index) {
                              final entry = entries[index];
                              if (entry.header != null) {
                                return Padding(
                                  padding: const EdgeInsets.fromLTRB(18, 18, 16, 6),
                                  child: Text(
                                    entry.header!,
                                    style: TextStyle(
                                      fontSize: 12,
                                      fontWeight: FontWeight.w500,
                                      color: t.inkSecondary,
                                    ),
                                  ),
                                );
                              }
                              final session = entry.session!;
                              final selected =
                                  session.id == widget.controller.selectedSessionId;
                              final hasDraft =
                                  widget.controller.draftForSession(session.id).trim().isNotEmpty;
                              final project = session.projectId == null
                                  ? null
                                  : widget.controller.projects
                                      .where((p) => p.id == session.projectId)
                                      .firstOrNull;
                              return _SessionHistoryRow(
                                session: session,
                                projectName: project?.name,
                                hostOnline: session.hostConnected ?? project?.hostConnected,
                                selected: selected,
                                hasDraft: hasDraft,
                                onTap: () => widget.onSessionSelected(session.id),
                                onLongPress: () => _openItemMenu(session),
                              );
                            },
                          ),
                  ),
                ),
                Divider(height: 1, color: t.hairline),
                Padding(
                  padding: const EdgeInsets.fromLTRB(12, 8, 8, 4),
                  child: Row(
                    children: [
                      Expanded(
                        child: InkWell(
                          key: const Key('switch-server-button'),
                          onTap: () => showServerSwitcherSheet(
                            context,
                            controller: widget.controller,
                          ),
                          borderRadius: BorderRadius.circular(McRadius.sm),
                          child: Padding(
                            padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 6),
                            child: Row(
                              children: [
                                Icon(Icons.dns_outlined, size: 18, color: t.inkSecondary),
                                const SizedBox(width: 10),
                                Expanded(
                                  child: Column(
                                    crossAxisAlignment: CrossAxisAlignment.start,
                                    mainAxisSize: MainAxisSize.min,
                                    children: [
                                      Text(
                                        profile?.label ?? 'Server',
                                        maxLines: 1,
                                        overflow: TextOverflow.ellipsis,
                                        style: TextStyle(
                                          fontSize: 14,
                                          fontWeight: FontWeight.w500,
                                          color: t.inkPrimary,
                                        ),
                                      ),
                                      Text(
                                        authSubtitle,
                                        maxLines: 1,
                                        overflow: TextOverflow.ellipsis,
                                        style: TextStyle(
                                          fontSize: 12,
                                          color: t.inkSecondary,
                                        ),
                                      ),
                                    ],
                                  ),
                                ),
                              ],
                            ),
                          ),
                        ),
                      ),
                      IconButton(
                        key: const Key('drawer-settings-button'),
                        tooltip: 'Settings',
                        icon: Icon(Icons.settings_outlined, size: 20, color: t.inkSecondary),
                        onPressed: () => showSettingsSheet(
                          context,
                          controller: widget.controller,
                        ),
                      ),
                    ],
                  ),
                ),
                Padding(
                  padding: const EdgeInsets.only(bottom: 8),
                  child: Row(
                    mainAxisAlignment: MainAxisAlignment.center,
                    children: [
                      Container(width: 18, height: 1, color: t.hairline),
                      const SizedBox(width: 8),
                      Text(
                        'v$kAppVersion',
                        style: TextStyle(
                          fontFamily: 'monospace',
                          fontFamilyFallback: kMonoFontFallback,
                          fontSize: 11,
                          color: t.inkTertiary,
                        ),
                      ),
                      const SizedBox(width: 8),
                      Container(width: 18, height: 1, color: t.hairline),
                    ],
                  ),
                ),
              ],
            ),
          ),
        );
      },
    );
  }
}

class _HistoryEntry {
  const _HistoryEntry.header(this.header) : session = null;
  const _HistoryEntry.session(this.session) : header = null;

  final String? header;
  final NativeSession? session;
}

class _SessionHistoryRow extends StatelessWidget {
  const _SessionHistoryRow({
    required this.session,
    this.projectName,
    this.hostOnline,
    required this.selected,
    required this.hasDraft,
    required this.onTap,
    required this.onLongPress,
  });

  final NativeSession session;
  final String? projectName;
  final bool? hostOnline;
  final bool selected;
  final bool hasDraft;
  final VoidCallback onTap;
  final VoidCallback onLongPress;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 1),
      child: InkWell(
        key: ValueKey('session-tile-${session.id}'),
        onTap: onTap,
        onLongPress: onLongPress,
        borderRadius: BorderRadius.circular(McRadius.sm),
        child: Container(
          constraints: const BoxConstraints(minHeight: 46),
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
          decoration: BoxDecoration(
            color: selected ? t.surfacePressed : Colors.transparent,
            borderRadius: BorderRadius.circular(McRadius.sm),
          ),
          child: Row(
            children: [
              Icon(
                session.isChatOnly
                    ? Icons.chat_bubble_outline_rounded
                    : Icons.folder_outlined,
                size: 17,
                color: selected ? t.inkPrimary : t.inkSecondary,
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      session.displayTitle,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 15,
                        fontWeight: selected ? FontWeight.w500 : FontWeight.w400,
                        color: t.inkPrimary,
                      ),
                    ),
                    if (!session.isChatOnly)
                      Padding(
                        padding: const EdgeInsets.only(top: 1),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            StatusDot(
                              color: hostOnline == true ? t.success : t.inkTertiary,
                              size: 5,
                            ),
                            const SizedBox(width: 5),
                            Flexible(
                              child: Text(
                                projectName ?? session.projectId ?? 'Project',
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(
                                  fontSize: 11.5,
                                  color: t.inkSecondary,
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                  ],
                ),
              ),
              if (session.isRunning) ...[
                const SizedBox(width: 8),
                SizedBox(
                  width: 12,
                  height: 12,
                  child: CircularProgressIndicator(
                    strokeWidth: 1.5,
                    color: t.inkSecondary,
                  ),
                ),
              ] else if (session.awaitingInteraction) ...[
                const SizedBox(width: 8),
                StatusDot(color: t.warning, size: 6),
              ] else if (hasDraft) ...[
                const SizedBox(width: 8),
                Text(
                  'Draft',
                  style: TextStyle(fontSize: 12, color: t.inkSecondary),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}
