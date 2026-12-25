import 'dart:math' as math;
import 'dart:ui' show DisplayFeature, DisplayFeatureState, DisplayFeatureType;

import 'package:material_ui/material_ui.dart';

enum LayoutPosture {
  compact,
  mediumOverlay,
  mediumPinned,
  expanded,
  bookHinge,
}

class ResponsiveMetrics {
  const ResponsiveMetrics({
    required this.posture,
    this.leftPaneWidth,
    this.hingeWidth = 0,
    this.contentMaxWidth = 760,
  });

  final LayoutPosture posture;
  final double? leftPaneWidth;
  final double hingeWidth;
  final double contentMaxWidth;

  /// True when the left sidebar can be pinned side-by-side with the chat pane.
  bool get isSplitPane =>
      posture == LayoutPosture.mediumPinned ||
      posture == LayoutPosture.expanded ||
      posture == LayoutPosture.bookHinge;

  /// True when the left navigation uses an overlay Drawer (<760dp flat).
  bool get usesOverlayDrawer =>
      posture == LayoutPosture.compact || posture == LayoutPosture.mediumOverlay;

  /// True when user sidebar pinned preference should be remembered (>=760dp flat).
  bool get remembersSidebarPin =>
      posture == LayoutPosture.mediumPinned || posture == LayoutPosture.expanded;

  /// True when the Trace Inspector opens as a right-side panel instead of a BottomSheet.
  bool get usesSideInspector =>
      posture == LayoutPosture.mediumPinned || posture == LayoutPosture.expanded;

  /// True when left sidebar, main chat, and right Inspector can all coexist (>=1200dp).
  bool canCoexistInspectorAndSidebar(double screenWidth) =>
      usesSideInspector && screenWidth >= 1200;

  /// Computes the right pane width when in bookHinge posture.
  double rightPaneWidth(double screenWidth) {
    if (posture == LayoutPosture.bookHinge && leftPaneWidth != null) {
      return math.max(0, screenWidth - leftPaneWidth! - hingeWidth);
    }
    return screenWidth;
  }

  /// Overlay drawer width for compact (<600dp) and mediumOverlay (600-759dp).
  static double drawerWidthFor(double screenWidth) {
    if (screenWidth >= 600) {
      return math.min(320.0, screenWidth * 0.78);
    }
    return (screenWidth * 0.78).clamp(260.0, 320.0);
  }

  /// Right-side Inspector panel width for >=760dp flat screens.
  static double inspectorWidthFor(double mainAreaWidth) =>
      (mainAreaWidth * 0.36).clamp(360.0, 400.0);

  /// Flat-screen sidebar width: <=32% of screen width, capped at 280/320dp.
  static double sidebarWidthFor(double screenWidth) {
    final cap = screenWidth >= 840 ? 320.0 : 280.0;
    return math.min((screenWidth * 0.30).clamp(240.0, cap), screenWidth * 0.32);
  }

  static ResponsiveMetrics resolve(MediaQueryData media) {
    final size = media.size;
    final w = size.width;

    // Only align to a physical vertical crease when genuinely half-opened
    // (book posture). Unfolded flat foldables (postureFlat or unknown state)
    // ignore the fold feature so they never split 50/50.
    for (final DisplayFeature feature in media.displayFeatures) {
      final isFoldOrHinge = feature.type == DisplayFeatureType.hinge ||
          feature.type == DisplayFeatureType.fold;
      final isVertical = feature.bounds.height >= feature.bounds.width;
      final isHalfOpened = feature.state == DisplayFeatureState.postureHalfOpened;
      if (isFoldOrHinge &&
          isVertical &&
          isHalfOpened &&
          feature.bounds.left >= 280 &&
          (w - feature.bounds.right) >= 280) {
        return ResponsiveMetrics(
          posture: LayoutPosture.bookHinge,
          leftPaneWidth: feature.bounds.left,
          hingeWidth: feature.bounds.width,
        );
      }
    }

    if (w < 600) {
      return const ResponsiveMetrics(posture: LayoutPosture.compact);
    }

    if (w < 760) {
      return const ResponsiveMetrics(posture: LayoutPosture.mediumOverlay);
    }

    return ResponsiveMetrics(
      posture: w >= 840 ? LayoutPosture.expanded : LayoutPosture.mediumPinned,
      leftPaneWidth: sidebarWidthFor(w),
    );
  }

  static ResponsiveMetrics of(BuildContext context) => resolve(MediaQuery.of(context));
}
