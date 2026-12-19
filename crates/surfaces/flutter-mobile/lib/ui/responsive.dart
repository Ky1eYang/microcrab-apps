import 'dart:ui' show DisplayFeature, DisplayFeatureType;

import 'package:material_ui/material_ui.dart';

enum LayoutPosture {
  compact,
  bookHinge,
  unfolded,
}

class ResponsiveMetrics {
  const ResponsiveMetrics({
    required this.posture,
    this.leftPaneWidth,
    this.hingeWidth = 0,
  });

  final LayoutPosture posture;
  final double? leftPaneWidth;
  final double hingeWidth;

  bool get isSplitPane => posture != LayoutPosture.compact;

  static ResponsiveMetrics of(BuildContext context) {
    final media = MediaQuery.of(context);
    final size = media.size;

    // Check for vertical hinge/fold display features on foldable devices.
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

    if (size.width >= 720) {
      final listWidth = (size.width * 0.34).clamp(280.0, 380.0);
      return ResponsiveMetrics(
        posture: LayoutPosture.unfolded,
        leftPaneWidth: listWidth,
      );
    }

    return const ResponsiveMetrics(posture: LayoutPosture.compact);
  }
}
