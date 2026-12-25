import 'package:material_ui/material_ui.dart';

import '../../connected/models.dart';
import '../theme.dart';

/// Displays one tool call (merged with its optional tool result) as a compact
/// single-row tile: circular Spinner -> checkmark / fail X / denied (no wrench),
/// with expandable arguments & output (first 8 lines by default).
class ToolCallTile extends StatefulWidget {
  const ToolCallTile({
    super.key,
    required this.call,
    this.resultText,
  });

  final ToolCallRecord call;
  final String? resultText;

  @override
  State<ToolCallTile> createState() => _ToolCallTileState();
}

class _ToolCallTileState extends State<ToolCallTile> {
  bool _expanded = false;
  bool _showAllOutput = false;

  String get _argSummary {
    final args = widget.call.arguments;
    if (args is Map && args.isNotEmpty) {
      for (final key in const ['command', 'cmd', 'path', 'file', 'query', 'url', 'pattern']) {
        final v = args[key];
        if (v != null && v.toString().trim().isNotEmpty) {
          return v.toString().trim().replaceAll('\n', ' ');
        }
      }
      final first = args.values.first;
      return first?.toString().trim().replaceAll('\n', ' ') ?? '';
    }
    if (args is String) return args.trim().replaceAll('\n', ' ');
    return '';
  }

  bool get _hasExpandableDetail =>
      (widget.resultText != null && widget.resultText!.trim().isNotEmpty) ||
      widget.call.arguments != null;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final summary = _argSummary;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        InkWell(
          onTap: _hasExpandableDetail
              ? () => setState(() => _expanded = !_expanded)
              : null,
          borderRadius: BorderRadius.circular(McRadius.sm),
          child: SizedBox(
            height: 36,
            child: Row(
              children: [
                _buildStatusIcon(t),
                const SizedBox(width: 8),
                Text(
                  widget.call.name,
                  style: TextStyle(
                    fontSize: 14,
                    fontWeight: FontWeight.w500,
                    color: t.inkPrimary,
                  ),
                ),
                if (summary.isNotEmpty) ...[
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      summary,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontFamily: 'monospace',
                        fontFamilyFallback: kMonoFontFallback,
                        fontSize: 13,
                        color: t.inkSecondary,
                      ),
                    ),
                  ),
                ] else
                  const Spacer(),
                if (_hasExpandableDetail)
                  Icon(
                    _expanded ? Icons.keyboard_arrow_up : Icons.keyboard_arrow_down,
                    size: 18,
                    color: t.inkTertiary,
                  ),
              ],
            ),
          ),
        ),
        if (_expanded && _hasExpandableDetail) _buildExpandedOutput(t),
      ],
    );
  }

  Widget _buildStatusIcon(McThemeTokens t) {
    final raw = widget.call.executionStatus?.toLowerCase();
    if (raw == 'running' || raw == 'pending' || raw == 'in_progress') {
      return SizedBox(
        width: 14,
        height: 14,
        child: CircularProgressIndicator(
          strokeWidth: 1.5,
          color: t.inkSecondary,
        ),
      );
    }
    if (raw == 'failed' || raw == 'error') {
      return Icon(Icons.close_rounded, size: 16, color: t.danger);
    }
    if (raw == 'denied' || raw == 'cancelled' || raw == 'interrupted') {
      return Icon(Icons.block_rounded, size: 15, color: t.inkSecondary);
    }
    // Completed or no error status -> success check.
    return Icon(Icons.check_rounded, size: 16, color: t.success);
  }

  Widget _buildExpandedOutput(McThemeTokens t) {
    final rawOutput = widget.resultText?.trim() ?? '';
    final lines = rawOutput.isEmpty ? const <String>[] : rawOutput.split('\n');
    const previewLimit = 8;
    final hasMore = lines.length > previewLimit && !_showAllOutput;
    final visibleText = hasMore ? lines.take(previewLimit).join('\n') : rawOutput;

    final outputWidget = SelectableText(
      visibleText.isNotEmpty ? visibleText : widget.call.arguments.toString(),
      style: TextStyle(
        fontFamily: 'monospace',
        fontFamilyFallback: kMonoFontFallback,
        fontSize: 13,
        height: 20 / 13,
        color: t.inkSecondary,
      ),
    );

    return Container(
      margin: const EdgeInsets.only(left: 7, top: 2, bottom: 8),
      padding: const EdgeInsets.only(left: 12),
      decoration: BoxDecoration(
        border: Border(left: BorderSide(color: t.hairline, width: 1)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (lines.length > 40 && _showAllOutput)
            ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 320),
              child: SingleChildScrollView(child: outputWidget),
            )
          else
            outputWidget,
          if (hasMore)
            Padding(
              padding: const EdgeInsets.only(top: 6),
              child: InkWell(
                onTap: () => setState(() => _showAllOutput = true),
                child: Text(
                  'Show all (${lines.length} lines)',
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w500,
                    color: t.inkPrimary,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// Groups 2+ consecutive tool calls into a single collapsible summary row.
class ToolCallGroupTile extends StatefulWidget {
  const ToolCallGroupTile({
    super.key,
    required this.calls,
    required this.resultsByCallId,
  });

  final List<ToolCallRecord> calls;
  final Map<String, String> resultsByCallId;

  @override
  State<ToolCallGroupTile> createState() => _ToolCallGroupTileState();
}

class _ToolCallGroupTileState extends State<ToolCallGroupTile> {
  bool _expanded = false;

  bool get _anyRunning => widget.calls.any((c) {
        final s = c.executionStatus?.toLowerCase();
        return s == 'running' || s == 'pending' || s == 'in_progress';
      });

  bool get _anyFailed => widget.calls.any((c) {
        final s = c.executionStatus?.toLowerCase();
        return s == 'failed' || s == 'error';
      });

  @override
  Widget build(BuildContext context) {
    if (widget.calls.length == 1) {
      final c = widget.calls.first;
      return ToolCallTile(call: c, resultText: widget.resultsByCallId[c.id]);
    }
    final t = McThemeTokens.of(context);
    final label = _anyRunning
        ? 'Running ${widget.calls.length} steps…'
        : 'Completed ${widget.calls.length} steps';

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        InkWell(
          onTap: () => setState(() => _expanded = !_expanded),
          borderRadius: BorderRadius.circular(McRadius.sm),
          child: SizedBox(
            height: 36,
            child: Row(
              children: [
                if (_anyRunning)
                  SizedBox(
                    width: 14,
                    height: 14,
                    child: CircularProgressIndicator(
                      strokeWidth: 1.5,
                      color: t.inkSecondary,
                    ),
                  )
                else if (_anyFailed)
                  Icon(Icons.close_rounded, size: 16, color: t.danger)
                else
                  Icon(Icons.check_rounded, size: 16, color: t.success),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    label,
                    style: TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w500,
                      color: t.inkPrimary,
                    ),
                  ),
                ),
                Icon(
                  _expanded ? Icons.keyboard_arrow_up : Icons.keyboard_arrow_down,
                  size: 18,
                  color: t.inkTertiary,
                ),
              ],
            ),
          ),
        ),
        if (_expanded)
          Padding(
            padding: const EdgeInsets.only(left: 16),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                for (final call in widget.calls)
                  ToolCallTile(
                    call: call,
                    resultText: widget.resultsByCallId[call.id],
                  ),
              ],
            ),
          ),
      ],
    );
  }
}
