import 'dart:ui' show DisplayFeature, DisplayFeatureType;

import 'package:material_ui/material_ui.dart';

enum LayoutPosture {
  compact,
  bookHinge,
  medium,
  expanded,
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

  bool get isSplitPane => posture != LayoutPosture.compact;

  static double drawerWidthFor(double screenWidth) =>
      (screenWidth * 0.78).clamp(260.0, 320.0);

  static ResponsiveMetrics of(BuildContext context) {
    final media = MediaQuery.of(context);
    final size = media.size;

    // Preserve foldable book-posture vertical hinge/fold detection.
    for (final DisplayFeature feature in media.displayFeatures) {
      final isFoldOrHinge = feature.type == DisplayFeatureType.hinge ||
          feature.type == DisplayFeatureType.fold;
      final isVertical = feature.bounds.height >= feature.bounds.width &&
          feature.bounds.left > 180 &&
          (size.width - feature.bounds.right) > 240;
      if (isFoldOrHinge && isVertical) {
        return ResponsiveMetrics(
          posture: LayoutPosture.bookHinge,
          leftPaneWidth: feature.bounds.left,
          hingeWidth: feature.bounds.width,
        );
      }
    }

    if (size.width >= 840) {
      return const ResponsiveMetrics(
        posture: LayoutPosture.expanded,
        leftPaneWidth: 320,
      );
    }

    if (size.width >= 600) {
      return const ResponsiveMetrics(
        posture: LayoutPosture.medium,
        leftPaneWidth: 280,
      );
    }

    return const ResponsiveMetrics(posture: LayoutPosture.compact);
  }
}
