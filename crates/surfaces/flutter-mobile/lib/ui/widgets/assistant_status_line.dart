import 'package:material_ui/material_ui.dart';

import '../theme.dart';

/// Shown at the Assistant position while a turn is running and no text or
/// tool call has arrived yet (v0.6.22 Section 4.1).
///
/// Uses breathing opacity text (0.55..1.0 over 1.6s) without a spinner to avoid
/// visual jitter; fixed 32dp height so streaming text replaces it in place.
class AssistantStatusLine extends StatefulWidget {
  const AssistantStatusLine({
    super.key,
    this.label = 'Thinking…',
    this.onTap,
  });

  final String label;
  final VoidCallback? onTap;

  @override
  State<AssistantStatusLine> createState() => _AssistantStatusLineState();
}

class _AssistantStatusLineState extends State<AssistantStatusLine>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 1600),
    )..repeat(reverse: true);
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final disableAnimations = MediaQuery.maybeDisableAnimationsOf(context) ?? false;

    final labelWidget = SizedBox(
      height: 32,
      child: Align(
        alignment: Alignment.centerLeft,
        child: disableAnimations
            ? Text(
                widget.label,
                style: TextStyle(fontSize: 14, color: t.inkSecondary),
              )
            : AnimatedBuilder(
                animation: _controller,
                builder: (context, child) {
                  final opacity = 0.55 + (_controller.value * 0.45);
                  return Opacity(opacity: opacity, child: child);
                },
                child: Text(
                  widget.label,
                  style: TextStyle(fontSize: 14, color: t.inkSecondary),
                ),
              ),
      ),
    );

    if (widget.onTap == null) return labelWidget;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: widget.onTap,
      child: labelWidget,
    );
  }
}

/// Subtle 6dp breathing dot shown at the end of streaming text ONLY when no
/// new tokens have arrived for >1.5s (v0.6.22 Section 4.2).
class StreamingStallDot extends StatefulWidget {
  const StreamingStallDot({super.key});

  @override
  State<StreamingStallDot> createState() => _StreamingStallDotState();
}

class _StreamingStallDotState extends State<StreamingStallDot>
    with SingleTickerProviderStateMixin {
  late final AnimationController _controller;

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 1400),
    )..repeat(reverse: true);
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final disableAnimations = MediaQuery.maybeDisableAnimationsOf(context) ?? false;
    final dot = Container(
      key: const Key('streaming-stall-dot'),
      width: 6,
      height: 6,
      margin: const EdgeInsets.only(top: 6),
      decoration: BoxDecoration(
        color: t.inkTertiary,
        shape: BoxShape.circle,
      ),
    );
    if (disableAnimations) return dot;
    return AnimatedBuilder(
      animation: _controller,
      builder: (context, child) => Opacity(
        opacity: 0.35 + (_controller.value * 0.65),
        child: child,
      ),
      child: dot,
    );
  }
}
