import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../responsive.dart';
import '../theme.dart';
import 'chat_pane.dart';
import 'error_banner.dart';
import 'session_list_pane.dart';
import 'trace_inspector.dart';

/// Adaptive workspace layout with Android Back-key / gesture PopScope handling
/// (v0.6.22 Sections 1 & 3.3):
/// - compact (<600dp): Draft-first ChatPane + overlay left Drawer.
/// - mediumOverlay (600–759dp flat): Full-width ChatPane, sidebar collapsed by
///   default, top-left toggle opens overlay Drawer (no composer squeeze).
/// - mediumPinned (760–839dp flat) & expanded (>=840dp flat): Persistent
///   collapsible left sidebar (<=32% width, max 280/320dp) + centered 760dp
///   reading column; remembers user pinned preference via CredentialStore.
/// - bookHinge (postureHalfOpened vertical fold/hinge with >=280dp per side):
///   Left pane = hinge.bounds.left, empty hinge gap, right pane = ChatPane
///   (compact composer when right pane <420dp).
/// - Trace Inspector: <760dp / bookHinge opens BottomSheet; >=760dp flat opens
///   right-side 360–400dp panel (auto-collapsing left sidebar on 760–1199dp).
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
  DateTime? _lastBackPressedAt;

  // Right-side Trace Inspector state (used on >=760dp flat screens).
  bool _sideInspectorOpen = false;
  TraceTurnKey? _inspectorInitialTurn;
  String? _lastSessionId;

  @override
  void initState() {
    super.initState();
    _lastSessionId = widget.controller.selectedSessionId;
    widget.controller.addListener(_onControllerChanged);
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onControllerChanged);
    super.dispose();
  }

  void _onControllerChanged() {
    final currentId = widget.controller.selectedSessionId;
    if (currentId != _lastSessionId) {
      _lastSessionId = currentId;
      if (_sideInspectorOpen) {
        setState(() {
          _sideInspectorOpen = false;
          _inspectorInitialTurn = null;
        });
      }
    }
  }

  void _openTraceInspector(
    ResponsiveMetrics metrics,
    double screenWidth, {
    TraceTurnKey? initialTurn,
  }) {
    final sessionId = widget.controller.selectedSessionId;
    if (sessionId == null) return;

    if (!metrics.usesSideInspector) {
      showTraceInspectorSheet(
        context,
        controller: widget.controller,
        sessionId: sessionId,
        initialTurn: initialTurn,
      );
      return;
    }

    setState(() {
      if (!_sideInspectorOpen &&
          !metrics.canCoexistInspectorAndSidebar(screenWidth) &&
          widget.controller.sidebarPinned) {
      }
      _sideInspectorOpen = true;
      _inspectorInitialTurn = initialTurn;
    });
  }

  void _closeSideInspector() {
    if (!_sideInspectorOpen) return;
    setState(() {
      _sideInspectorOpen = false;
      _inspectorInitialTurn = null;
    });
  }

  void _toggleSidebar(ResponsiveMetrics metrics, double screenWidth) {
    if (metrics.usesOverlayDrawer) {
      _scaffoldKey.currentState?.openDrawer();
      return;
    }
    if (!metrics.remembersSidebarPin) return;

    final isTemporarilyHidden = _sideInspectorOpen &&
        !metrics.canCoexistInspectorAndSidebar(screenWidth);
    if (isTemporarilyHidden) {
      // Expanding sidebar while Inspector is open on 760–1199dp closes Inspector.
      setState(() {
        _sideInspectorOpen = false;
        _inspectorInitialTurn = null;
      });
      widget.controller.setSidebarPinned(true);
      return;
    }

    widget.controller.setSidebarPinned(!widget.controller.sidebarPinned);
  }

  void _handlePopInvoked(bool didPop, ResponsiveMetrics metrics) {
    if (didPop) return;

    // (b1) Close right-side Trace Inspector first if open.
    if (_sideInspectorOpen) {
      _closeSideInspector();
      return;
    }

    // (b2) Close open overlay drawer.
    final scaffoldState = _scaffoldKey.currentState;
    if (scaffoldState != null && scaffoldState.isDrawerOpen) {
      scaffoldState.closeDrawer();
      return;
    }

    // (c) On compact phone, active session -> return to draft home.
    if (metrics.posture == LayoutPosture.compact &&
        widget.controller.selectedSessionId != null) {
      widget.controller.selectSession(null);
      return;
    }

    // (d) At root screen: double-back within 2 seconds to exit.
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
    return AnimatedBuilder(
      animation: widget.controller,
      builder: (context, _) {
        final metrics = ResponsiveMetrics.of(context);
        final screenWidth = MediaQuery.of(context).size.width;
        final t = McThemeTokens.of(context);

        if (metrics.isSplitPane) {
          final isBookHinge = metrics.posture == LayoutPosture.bookHinge;
          final inspectorBlocksSidebar = _sideInspectorOpen &&
              !metrics.canCoexistInspectorAndSidebar(screenWidth);
          final sidebarVisible = isBookHinge
              ? true
              : (widget.controller.sidebarPinned && !inspectorBlocksSidebar);
          final sidebarWidth = metrics.leftPaneWidth ??
              ResponsiveMetrics.sidebarWidthFor(screenWidth);
          final rightPaneWidth = metrics.rightPaneWidth(screenWidth);
          final mainAreaWidth = screenWidth -
              (sidebarVisible ? sidebarWidth + metrics.hingeWidth : 0);
          final inspectorWidth = ResponsiveMetrics.inspectorWidthFor(mainAreaWidth);
          final showInspector = _sideInspectorOpen &&
              metrics.usesSideInspector &&
              widget.controller.selectedSessionId != null;

          return PopScope(
            canPop: false,
            onPopInvokedWithResult: (didPop, _) => _handlePopInvoked(didPop, metrics),
            child: Scaffold(
              key: const Key('split-workspace-shell'),
              body: Row(
                children: [
                  AnimatedContainer(
                    duration: const Duration(milliseconds: 200),
                    curve: Curves.easeOutCubic,
                    width: sidebarVisible ? sidebarWidth : 0,
                    child: sidebarVisible
                        ? SessionListPane(
                            controller: widget.controller,
                            onSessionSelected: (id) =>
                                widget.controller.selectSession(id),
                            onNewChat: () =>
                                widget.controller.startNewDraftSession(),
                          )
                        : const SizedBox.shrink(),
                  ),
                  if (sidebarVisible)
                    if (metrics.hingeWidth > 0)
                      SizedBox(width: metrics.hingeWidth)
                    else
                      VerticalDivider(width: 1, color: t.hairline),
                  Expanded(
                    child: ChatPane(
                      key: ValueKey('split-chat-${widget.controller.selectedSessionId}'),
                      controller: widget.controller,
                      showSidebarToggle: !isBookHinge,
                      sidebarVisible: sidebarVisible,
                      compactComposer: isBookHinge && rightPaneWidth < 420,
                      onToggleSidebar: () => _toggleSidebar(metrics, screenWidth),
                      onOpenTrace: (turn) => _openTraceInspector(
                        metrics,
                        screenWidth,
                        initialTurn: turn,
                      ),
                    ),
                  ),
                  if (showInspector) ...[
                    VerticalDivider(width: 1, color: t.hairline),
                    AnimatedContainer(
                      key: const Key('trace-inspector-panel'),
                      duration: const Duration(milliseconds: 260),
                      curve: Curves.easeOutCubic,
                      width: inspectorWidth,
                      color: t.drawer,
                      child: TraceInspectorView(
                        controller: widget.controller,
                        sessionId: widget.controller.selectedSessionId!,
                        initialTurn: _inspectorInitialTurn,
                        onClose: _closeSideInspector,
                      ),
                    ),
                  ],
                ],
              ),
            ),
          );
        }

        // compact (<600dp) & mediumOverlay (600–759dp flat)
        final isMediumOverlay = metrics.posture == LayoutPosture.mediumOverlay;
        return PopScope(
          canPop: false,
          onPopInvokedWithResult: (didPop, _) => _handlePopInvoked(didPop, metrics),
          child: Scaffold(
            key: _scaffoldKey,
            drawerEdgeDragWidth: 36,
            onDrawerChanged: (isOpened) {
              if (isOpened) unawaited(widget.controller.refreshWorkspace());
            },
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
              key: ValueKey(isMediumOverlay ? 'medium-overlay-chat-pane' : 'compact-chat-pane'),
              controller: widget.controller,
              showDrawerButton: !isMediumOverlay,
              showSidebarToggle: isMediumOverlay,
              sidebarVisible: false,
              onOpenDrawer: () => _scaffoldKey.currentState?.openDrawer(),
              onToggleSidebar: () => _scaffoldKey.currentState?.openDrawer(),
              onOpenTrace: (turn) => _openTraceInspector(
                metrics,
                screenWidth,
                initialTurn: turn,
              ),
            ),
          ),
        );
      },
    );
  }
}
