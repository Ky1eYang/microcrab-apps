import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../responsive.dart';
import 'chat_pane.dart';
import 'error_banner.dart';
import 'session_list_pane.dart';

/// Adaptive workspace layout with Android Back-key / gesture PopScope handling:
/// - Compact phone (<600dp): Draft-first ChatPane with left slide-out Drawer (~78% width).
/// - Tablet / Foldable (>=600dp): Persistent collapsible left sidebar (280–320dp) +
///   centered 760dp reading column, preserving vertical hinge bounds.
/// - Back button priority:
///   (a) Flutter Navigator dismisses open dialogs / bottom sheets / menus first.
///   (b) Close open mobile left drawer.
///   (c) On compact mobile, if viewing an active session, return to draft home.
///   (d) At root draft screen, require double-back within 2 seconds with toast
///       ("Press back again to exit") before calling SystemNavigator.pop().
class WorkspaceShell extends StatefulWidget {
  const WorkspaceShell({
    super.key,
    required this.controller,
  });

  final AppController controller;

  @override
  State<WorkspaceShell> createState() => _WorkspaceShellState();
}

class _WorkspaceShellState extends State<WorkspaceShell> {
  final GlobalKey<ScaffoldState> _scaffoldKey = GlobalKey<ScaffoldState>();
  bool _sidebarVisible = true;
  DateTime? _lastBackPressedAt;

  void _handlePopInvoked(bool didPop, ResponsiveMetrics metrics) {
    if (didPop) return;

    // (b) Close open mobile drawer first.
    final scaffoldState = _scaffoldKey.currentState;
    if (scaffoldState != null && scaffoldState.isDrawerOpen) {
      scaffoldState.closeDrawer();
      return;
    }

    // (c) On compact phone, active session -> return to draft home.
    if (!metrics.isSplitPane && widget.controller.selectedSessionId != null) {
      widget.controller.selectSession(null);
      return;
    }

    // (d) At root draft screen: double-back within 2 seconds to exit.
    final now = DateTime.now();
    if (_lastBackPressedAt != null &&
        now.difference(_lastBackPressedAt!) < const Duration(seconds: 2)) {
      _lastBackPressedAt = null;
      SystemNavigator.pop();
      return;
    }
    _lastBackPressedAt = now;
    showMcToast(context, 'Press back again to exit');
  }

  @override
  Widget build(BuildContext context) {
    final metrics = ResponsiveMetrics.of(context);
    final screenWidth = MediaQuery.of(context).size.width;

    if (metrics.isSplitPane) {
      return PopScope(
        canPop: false,
        onPopInvokedWithResult: (didPop, _) => _handlePopInvoked(didPop, metrics),
        child: Scaffold(
          key: const Key('split-workspace-shell'),
          body: Row(
            children: [
              if (_sidebarVisible) ...[
                SizedBox(
                  width: metrics.leftPaneWidth ?? 320,
                  child: SessionListPane(
                    controller: widget.controller,
                    onSessionSelected: (id) => widget.controller.selectSession(id),
                    onNewChat: () => widget.controller.startNewDraftSession(),
                  ),
                ),
                if (metrics.hingeWidth > 0)
                  SizedBox(width: metrics.hingeWidth)
                else
                  const VerticalDivider(width: 1),
              ],
              Expanded(
                child: ChatPane(
                  key: ValueKey('split-chat-${widget.controller.selectedSessionId}'),
                  controller: widget.controller,
                  showSidebarToggle: true,
                  sidebarVisible: _sidebarVisible,
                  onToggleSidebar: () => setState(() => _sidebarVisible = !_sidebarVisible),
                ),
              ),
            ],
          ),
        ),
      );
    }

    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) => _handlePopInvoked(didPop, metrics),
      child: Scaffold(
        key: _scaffoldKey,
        drawerEdgeDragWidth: 36,
        drawer: SizedBox(
          width: ResponsiveMetrics.drawerWidthFor(screenWidth),
          child: Drawer(
            key: const Key('mobile-history-drawer'),
            child: SessionListPane(
              controller: widget.controller,
              isDrawer: true,
              onSessionSelected: (id) {
                Navigator.of(context).pop();
                widget.controller.selectSession(id);
              },
              onNewChat: () {
                Navigator.of(context).pop();
                widget.controller.startNewDraftSession();
              },
            ),
          ),
        ),
        body: ChatPane(
          key: const Key('compact-chat-pane'),
          controller: widget.controller,
          showDrawerButton: true,
          onOpenDrawer: () => _scaffoldKey.currentState?.openDrawer(),
        ),
      ),
    );
  }
}
