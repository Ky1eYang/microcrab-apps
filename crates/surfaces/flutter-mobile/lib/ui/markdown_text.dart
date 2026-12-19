import 'package:material_ui/material_ui.dart';
import 'package:markdown/markdown.dart' as md;

import 'theme.dart';

/// Clean pure-Flutter Markdown renderer powered by `package:markdown`.
/// Renders headings, paragraphs, inline code, bold/italic, bullet lists,
/// and fenced code blocks without deprecated third-party widgets.
class MarkdownText extends StatelessWidget {
  const MarkdownText({
    super.key,
    required this.data,
    this.baseStyle,
  });

  final String data;
  final TextStyle? baseStyle;

  @override
  Widget build(BuildContext context) {
    final tokens = EnterpriseTrustTheme.of(context);
    final style = baseStyle ??
        Theme.of(context).textTheme.bodyMedium?.copyWith(
              color: tokens.inkPrimary,
              height: 1.45,
            ) ??
        TextStyle(color: tokens.inkPrimary, fontSize: 14, height: 1.45);

    final document = md.Document(extensionSet: md.ExtensionSet.gitHubFlavored);
    final nodes = document.parseLines(data.replaceAll('\r\n', '\n').split('\n'));

    if (nodes.isEmpty) {
      return SelectableText(data, style: style);
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        for (var i = 0; i < nodes.length; i++) ...[
          _buildBlock(context, nodes[i], style, tokens),
          if (i + 1 < nodes.length) const SizedBox(height: 6),
        ],
      ],
    );
  }

  Widget _buildBlock(
    BuildContext context,
    md.Node node,
    TextStyle baseStyle,
    EnterpriseTrustColors tokens,
  ) {
    if (node is md.Text) {
      return SelectableText(node.text, style: baseStyle);
    }
    if (node is! md.Element) {
      return const SizedBox.shrink();
    }

    switch (node.tag) {
      case 'h1':
      case 'h2':
      case 'h3':
        final sizeDelta = node.tag == 'h1' ? 5.0 : (node.tag == 'h2' ? 3.0 : 1.5);
        return SelectableText.rich(
          TextSpan(
            style: baseStyle.copyWith(
              fontSize: (baseStyle.fontSize ?? 14) + sizeDelta,
              fontWeight: FontWeight.w700,
            ),
            children: _buildInline(node.children, baseStyle, tokens),
          ),
        );
      case 'pre':
        final codeText = node.textContent.trimRight();
        return Container(
          width: double.infinity,
          padding: const EdgeInsets.all(10),
          decoration: BoxDecoration(
            color: tokens.surface,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: tokens.border),
          ),
          child: SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            child: SelectableText(
              codeText,
              style: baseStyle.copyWith(
                fontFamily: 'monospace',
                fontSize: 12.5,
              ),
            ),
          ),
        );
      case 'ul':
      case 'ol':
        final items = (node.children ?? const <md.Node>[]).whereType<md.Element>().toList();
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            for (var i = 0; i < items.length; i++)
              Padding(
                padding: const EdgeInsets.only(bottom: 3),
                child: Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      node.tag == 'ol' ? '${i + 1}. ' : '• ',
                      style: baseStyle.copyWith(fontWeight: FontWeight.w600),
                    ),
                    Expanded(
                      child: SelectableText.rich(
                        TextSpan(
                          style: baseStyle,
                          children: _buildInline(items[i].children, baseStyle, tokens),
                        ),
                      ),
                    ),
                  ],
                ),
              ),
          ],
        );
      default:
        return SelectableText.rich(
          TextSpan(
            style: baseStyle,
            children: _buildInline(node.children, baseStyle, tokens),
          ),
        );
    }
  }

  List<InlineSpan> _buildInline(
    List<md.Node>? nodes,
    TextStyle baseStyle,
    EnterpriseTrustColors tokens,
  ) {
    if (nodes == null || nodes.isEmpty) return const [];
    final spans = <InlineSpan>[];
    for (final node in nodes) {
      if (node is md.Text) {
        spans.add(TextSpan(text: node.text));
      } else if (node is md.Element) {
        switch (node.tag) {
          case 'strong':
            spans.add(TextSpan(
              style: const TextStyle(fontWeight: FontWeight.w700),
              children: _buildInline(node.children, baseStyle, tokens),
            ));
          case 'em':
            spans.add(TextSpan(
              style: const TextStyle(fontStyle: FontStyle.italic),
              children: _buildInline(node.children, baseStyle, tokens),
            ));
          case 'code':
            spans.add(TextSpan(
              text: node.textContent,
              style: TextStyle(
                fontFamily: 'monospace',
                fontSize: (baseStyle.fontSize ?? 14) - 1,
                backgroundColor: tokens.border.withValues(alpha: 0.45),
              ),
            ));
          default:
            spans.add(TextSpan(
              children: _buildInline(node.children, baseStyle, tokens),
            ));
        }
      }
    }
    return spans;
  }
}
