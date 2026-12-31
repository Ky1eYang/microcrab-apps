import 'dart:async';

import 'package:flutter/services.dart';
import 'package:markdown/markdown.dart' as md;
import 'package:material_ui/material_ui.dart';

import 'theme.dart';
import 'vault_secret_mask.dart';

/// Unescapes standard HTML entities produced by `package:markdown`'s parser
/// (e.g. `&lt;state&gt;` -> `<state>`, `&quot;type&quot;` -> `"type"`, `&amp;` -> `&`).
String unescapeHtmlEntities(String input) {
  if (!input.contains('&')) return input;
  var result = input.replaceAllMapped(RegExp(r'&#x([0-9a-fA-F]+);'), (m) {
    final code = int.tryParse(m.group(1)!, radix: 16);
    return code != null ? String.fromCharCode(code) : m.group(0)!;
  });
  result = result.replaceAllMapped(RegExp(r'&#([0-9]+);'), (m) {
    final code = int.tryParse(m.group(1)!);
    return code != null ? String.fromCharCode(code) : m.group(0)!;
  });
  return result
      .replaceAll('&quot;', '"')
      .replaceAll('&apos;', "'")
      .replaceAll('&#39;', "'")
      .replaceAll('&lt;', '<')
      .replaceAll('&gt;', '>')
      .replaceAll('&nbsp;', ' ')
      .replaceAll('&amp;', '&');
}

/// Full-width frameless Markdown renderer following Section 5.1 typography &
/// single-layer card rules, built on `package:markdown`'s GFM AST.
class MarkdownText extends StatelessWidget {
  const MarkdownText(
    this.data, {
    super.key,
    this.isStreaming = false,
    this.insideCard = false,
  });

  final String data;
  final bool isStreaming;
  final bool insideCard;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final doc = md.Document(
      extensionSet: md.ExtensionSet.gitHubFlavored,
      encodeHtml: false,
    );
    final nodes = doc.parseLines(data.replaceAll('\r\n', '\n').split('\n'));
    if (nodes.isEmpty) return const SizedBox.shrink();

    final children = <Widget>[];
    for (var i = 0; i < nodes.length; i++) {
      final isFirst = i == 0;
      final isLast = i == nodes.length - 1;
      children.add(
        _buildBlock(
          context,
          nodes[i],
          t,
          isFirst: isFirst,
          showCursor: isStreaming && isLast,
        ),
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: children,
    );
  }

  TextStyle _bodyStyle(McThemeTokens t, {Color? color}) => TextStyle(
        fontSize: 16,
        height: 26 / 16,
        fontWeight: FontWeight.w400,
        color: color ?? t.inkPrimary,
      );

  Widget _buildBlock(
    BuildContext context,
    md.Node node,
    McThemeTokens t, {
    required bool isFirst,
    required bool showCursor,
    int listDepth = 0,
  }) {
    if (node is md.Text) {
      return Padding(
        padding: const EdgeInsets.only(bottom: 12),
        child: _richLine([node], _bodyStyle(t), t, showCursor: showCursor),
      );
    }
    if (node is! md.Element) return const SizedBox.shrink();

    switch (node.tag) {
      case 'h1':
      case 'h2':
      case 'h3':
      case 'h4':
      case 'h5':
      case 'h6':
        final (double size, double lineHeight) = switch (node.tag) {
          'h1' => (20.0, 28.0),
          'h2' => (18.0, 26.0),
          'h3' => (16.0, 24.0),
          _ => (16.0, 26.0),
        };
        return Padding(
          padding: EdgeInsets.only(top: isFirst ? 0 : 20, bottom: 8),
          child: _richLine(
            node.children ?? const [],
            TextStyle(
              fontSize: size,
              height: lineHeight / size,
              fontWeight: FontWeight.w600,
              color: t.inkPrimary,
            ),
            t,
            showCursor: showCursor,
          ),
        );

      case 'pre':
        String code = '';
        String language = '';
        if (node.children != null && node.children!.isNotEmpty) {
          final first = node.children!.first;
          if (first is md.Element && first.tag == 'code') {
            code = unescapeHtmlEntities(first.textContent);
            final cls = first.attributes['class'] ?? '';
            if (cls.startsWith('language-')) {
              language = cls.substring('language-'.length).trim();
            }
          } else {
            code = unescapeHtmlEntities(node.textContent);
          }
        } else {
          code = unescapeHtmlEntities(node.textContent);
        }
        if (code.endsWith('\n')) {
          code = code.substring(0, code.length - 1);
        }
        return Padding(
          padding: const EdgeInsets.only(bottom: 12),
          child: _CodeBlockView(
            code: code,
            language: language,
            insideCard: insideCard,
          ),
        );

      case 'blockquote':
        final inner = node.children ?? const [];
        return Padding(
          padding: const EdgeInsets.only(bottom: 12),
          child: Container(
            decoration: BoxDecoration(
              border: Border(
                left: BorderSide(color: t.hairlineStrong, width: 2),
              ),
            ),
            padding: const EdgeInsets.only(left: 12),
            child: DefaultTextStyle.merge(
              style: TextStyle(color: t.inkSecondary),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  for (var i = 0; i < inner.length; i++)
                    _buildBlockquoteChild(inner[i], t),
                ],
              ),
            ),
          ),
        );

      case 'ul':
      case 'ol':
        final ordered = node.tag == 'ol';
        final items = (node.children ?? const []).whereType<md.Element>().toList();
        return Padding(
          padding: EdgeInsets.only(
            left: listDepth > 0 ? 16 : 0,
            bottom: listDepth > 0 ? 4 : 12,
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              for (var i = 0; i < items.length; i++)
                _buildListItem(
                  context,
                  items[i],
                  ordered ? '${i + 1}.' : (listDepth == 0 ? '•' : '◦'),
                  t,
                  listDepth: listDepth,
                ),
            ],
          ),
        );

      case 'table':
        return Padding(
          padding: const EdgeInsets.only(bottom: 12),
          child: _buildTable(node, t),
        );

      case 'hr':
        return Padding(
          padding: const EdgeInsets.symmetric(vertical: 16),
          child: Divider(height: 1, thickness: 1, color: t.hairline),
        );

      default:
        return Padding(
          padding: const EdgeInsets.only(bottom: 12),
          child: _richLine(
            node.children ?? const [],
            _bodyStyle(t),
            t,
            showCursor: showCursor,
          ),
        );
    }
  }

  Widget _buildBlockquoteChild(md.Node node, McThemeTokens t) {
    if (node is md.Element && node.tag == 'p') {
      return Padding(
        padding: const EdgeInsets.only(bottom: 4),
        child: _richLine(
          node.children ?? const [],
          _bodyStyle(t, color: t.inkSecondary),
          t,
          showCursor: false,
        ),
      );
    }
    return Padding(
      padding: const EdgeInsets.only(bottom: 4),
      child: _richLine(
        [node],
        _bodyStyle(t, color: t.inkSecondary),
        t,
        showCursor: false,
      ),
    );
  }

  Widget _buildListItem(
    BuildContext context,
    md.Element item,
    String marker,
    McThemeTokens t, {
    required int listDepth,
  }) {
    final children = item.children ?? const [];
    final inlineNodes = <md.Node>[];
    final nestedBlocks = <md.Element>[];
    bool? taskChecked;

    for (final child in children) {
      if (child is md.Element && (child.tag == 'ul' || child.tag == 'ol')) {
        nestedBlocks.add(child);
      } else if (child is md.Element && child.tag == 'input' && child.attributes['type'] == 'checkbox') {
        taskChecked = child.attributes.containsKey('checked');
      } else if (child is md.Element && child.tag == 'p') {
        inlineNodes.addAll(child.children ?? const []);
      } else {
        inlineNodes.add(child);
      }
    }

    return Padding(
      padding: const EdgeInsets.only(bottom: 4),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SizedBox(
                width: 22,
                child: taskChecked != null
                    ? Padding(
                        padding: const EdgeInsets.only(top: 4),
                        child: Icon(
                          taskChecked ? Icons.check_box_outlined : Icons.check_box_outline_blank,
                          size: 16,
                          color: t.inkSecondary,
                        ),
                      )
                    : Text(
                        marker,
                        style: _bodyStyle(t, color: t.inkSecondary),
                      ),
              ),
              Expanded(
                child: _richLine(inlineNodes, _bodyStyle(t), t, showCursor: false),
              ),
            ],
          ),
          for (final nested in nestedBlocks)
            _buildBlock(
              context,
              nested,
              t,
              isFirst: false,
              showCursor: false,
              listDepth: listDepth + 1,
            ),
        ],
      ),
    );
  }

  Widget _buildTable(md.Element tableNode, McThemeTokens t) {
    final rows = <List<md.Element>>[];
    int headerRowCount = 0;

    for (final section in (tableNode.children ?? const []).whereType<md.Element>()) {
      if (section.tag == 'thead') {
        for (final tr in (section.children ?? const []).whereType<md.Element>()) {
          if (tr.tag == 'tr') {
            rows.add((tr.children ?? const []).whereType<md.Element>().toList());
            headerRowCount++;
          }
        }
      } else if (section.tag == 'tbody') {
        for (final tr in (section.children ?? const []).whereType<md.Element>()) {
          if (tr.tag == 'tr') {
            rows.add((tr.children ?? const []).whereType<md.Element>().toList());
          }
        }
      } else if (section.tag == 'tr') {
        rows.add((section.children ?? const []).whereType<md.Element>().toList());
      }
    }

    if (rows.isEmpty) return const SizedBox.shrink();
    final colCount = rows.map((r) => r.length).fold<int>(0, (a, b) => a > b ? a : b);
    if (colCount == 0) return const SizedBox.shrink();

    return SingleChildScrollView(
      scrollDirection: Axis.horizontal,
      child: Table(
        defaultColumnWidth: const IntrinsicColumnWidth(),
        border: TableBorder(
          horizontalInside: BorderSide(color: t.hairline, width: 1),
          bottom: BorderSide(color: t.hairline, width: 1),
        ),
        children: [
          for (var r = 0; r < rows.length; r++)
            TableRow(
              children: [
                for (var c = 0; c < colCount; c++)
                  Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
                    child: c < rows[r].length
                        ? _richLine(
                            rows[r][c].children ?? const [],
                            TextStyle(
                              fontSize: 14,
                              height: 20 / 14,
                              fontWeight: r < headerRowCount ? FontWeight.w600 : FontWeight.w400,
                              color: t.inkPrimary,
                            ),
                            t,
                            showCursor: false,
                          )
                        : const SizedBox.shrink(),
                  ),
              ],
            ),
        ],
      ),
    );
  }

  Widget _richLine(
    List<md.Node> nodes,
    TextStyle baseStyle,
    McThemeTokens t, {
    required bool showCursor,
  }) {
    final spans = _buildInlines(nodes, baseStyle, t);
    if (showCursor) {
      spans.add(
        const WidgetSpan(
          alignment: PlaceholderAlignment.middle,
          child: _StreamingCursor(),
        ),
      );
    }
    return SelectableText.rich(
      TextSpan(style: baseStyle, children: spans),
    );
  }

  /// Splits bare secret tokens out of a text run into masked chips.
  List<InlineSpan> _secretAwareText(String text, TextStyle style, McThemeTokens t) {
    if (!text.contains('mc_vault_') && !text.contains('{{secret:')) {
      return [TextSpan(text: text, style: style)];
    }
    final spans = <InlineSpan>[];
    var cursor = 0;
    for (final m in kBareSecretTokenPattern.allMatches(text)) {
      if (m.start > cursor) {
        spans.add(TextSpan(text: text.substring(cursor, m.start), style: style));
      }
      final token = m.group(0)!;
      spans.add(_secretChip(maskedSecretLabel(token), token, style, t));
      cursor = m.end;
    }
    if (cursor == 0) return [TextSpan(text: text, style: style)];
    if (cursor < text.length) {
      spans.add(TextSpan(text: text.substring(cursor), style: style));
    }
    return spans;
  }

  /// Masked secret chip: lock icon, label/kind and dots. Not interactive;
  /// the plaintext is never shown on mobile (reveal is a follow-up).
  InlineSpan _secretChip(String label, String token, TextStyle style, McThemeTokens t) {
    final fontSize = (style.fontSize ?? 16) - 2;
    return WidgetSpan(
      alignment: PlaceholderAlignment.middle,
      child: Semantics(
        label: 'Secret $label, masked',
        child: Container(
          key: ValueKey('vault-secret-chip-$token'),
          margin: const EdgeInsets.symmetric(horizontal: 2),
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
          decoration: BoxDecoration(
            color: t.surfacePressed,
            borderRadius: BorderRadius.circular(McRadius.pill),
            border: Border.all(color: t.hairline),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(Icons.lock_outline, size: fontSize, color: t.inkSecondary),
              const SizedBox(width: 3),
              Text(
                label,
                style: TextStyle(
                  fontSize: fontSize,
                  height: 1.2,
                  fontWeight: FontWeight.w500,
                  color: t.inkPrimary,
                ),
              ),
              const SizedBox(width: 4),
              Text(
                '\u2022\u2022\u2022\u2022',
                style: TextStyle(fontSize: fontSize, height: 1.2, color: t.inkSecondary),
              ),
            ],
          ),
        ),
      ),
    );
  }

  List<InlineSpan> _buildInlines(
    List<md.Node> nodes,
    TextStyle style,
    McThemeTokens t,
  ) {
    final spans = <InlineSpan>[];
    for (final node in nodes) {
      if (node is md.Text) {
        spans.addAll(_secretAwareText(unescapeHtmlEntities(node.text), style, t));
      } else if (node is md.Element) {
        switch (node.tag) {
          case 'strong':
            spans.addAll(
              _buildInlines(
                node.children ?? const [],
                style.copyWith(fontWeight: FontWeight.w600),
                t,
              ),
            );
          case 'em':
            spans.addAll(
              _buildInlines(
                node.children ?? const [],
                style.copyWith(fontStyle: FontStyle.italic),
                t,
              ),
            );
          case 'del':
            spans.addAll(
              _buildInlines(
                node.children ?? const [],
                style.copyWith(decoration: TextDecoration.lineThrough),
                t,
              ),
            );
          case 'code':
            spans.add(
              WidgetSpan(
                alignment: PlaceholderAlignment.baseline,
                baseline: TextBaseline.alphabetic,
                child: Container(
                  padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 1),
                  decoration: BoxDecoration(
                    color: t.surfacePressed,
                    borderRadius: BorderRadius.circular(McRadius.xs),
                  ),
                  child: Text(
                    unescapeHtmlEntities(node.textContent),
                    style: TextStyle(
                      fontFamily: 'monospace',
                      fontFamilyFallback: kMonoFontFallback,
                      fontSize: 14,
                      color: t.inkPrimary,
                    ),
                  ),
                ),
              ),
            );
          case 'a':
            final secretToken = parseSecretDestination(node.attributes['href']);
            if (secretToken != null) {
              // [label](secret:mc_vault_...): masked chip, never a link.
              spans.add(_secretChip(
                maskedSecretLabel(
                  secretToken,
                  label: unescapeHtmlEntities(node.textContent),
                ),
                secretToken,
                style,
                t,
              ));
            } else {
              spans.addAll(
                _buildInlines(
                  node.children ?? const [],
                  style.copyWith(color: t.info),
                  t,
                ),
              );
            }
          case 'br':
            spans.add(const TextSpan(text: '\n'));
          default:
            spans.addAll(_buildInlines(node.children ?? const [], style, t));
        }
      }
    }
    return spans;
  }
}

class _CodeBlockView extends StatefulWidget {
  const _CodeBlockView({
    required this.code,
    required this.language,
    required this.insideCard,
  });

  final String code;
  final String language;
  final bool insideCard;

  @override
  State<_CodeBlockView> createState() => _CodeBlockViewState();
}

class _CodeBlockViewState extends State<_CodeBlockView> {
  bool _copied = false;
  Timer? _timer;

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: widget.code));
    unawaited(HapticFeedback.lightImpact());
    if (!mounted) return;
    setState(() => _copied = true);
    _timer?.cancel();
    _timer = Timer(const Duration(milliseconds: 1500), () {
      if (mounted) setState(() => _copied = false);
    });
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final header = Padding(
      padding: const EdgeInsets.fromLTRB(12, 8, 8, 6),
      child: Row(
        children: [
          Text(
            widget.language.isEmpty ? 'code' : widget.language,
            style: TextStyle(fontSize: 12, color: t.inkSecondary),
          ),
          const Spacer(),
          InkWell(
            onTap: _copy,
            borderRadius: BorderRadius.circular(6),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 4),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Icon(
                    _copied ? Icons.check : Icons.copy_outlined,
                    size: 14,
                    color: _copied ? t.success : t.inkTertiary,
                  ),
                  const SizedBox(width: 4),
                  Text(
                    _copied ? 'Copied' : 'Copy',
                    style: TextStyle(
                      fontSize: 12,
                      color: _copied ? t.success : t.inkTertiary,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ],
      ),
    );

    final codeScroll = SingleChildScrollView(
      scrollDirection: Axis.horizontal,
      padding: const EdgeInsets.fromLTRB(12, 4, 12, 12),
      child: SelectableText(
        widget.code,
        style: TextStyle(
          fontFamily: 'monospace',
          fontFamilyFallback: kMonoFontFallback,
          fontSize: 13,
          height: 20 / 13,
          color: t.inkPrimary,
        ),
      ),
    );

    // Single-layer card rule: when nested inside a card, omit inner surface fill.
    if (widget.insideCard) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Divider(height: 1, color: t.hairline),
          header,
          codeScroll,
        ],
      );
    }

    return Container(
      width: double.infinity,
      decoration: BoxDecoration(
        color: t.surface,
        borderRadius: BorderRadius.circular(McRadius.sm),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          header,
          Divider(height: 1, color: t.hairline),
          codeScroll,
        ],
      ),
    );
  }
}

class _StreamingCursor extends StatefulWidget {
  const _StreamingCursor();

  @override
  State<_StreamingCursor> createState() => _StreamingCursorState();
}

class _StreamingCursorState extends State<_StreamingCursor>
    with SingleTickerProviderStateMixin {
  late final AnimationController _anim;

  @override
  void initState() {
    super.initState();
    _anim = AnimationController(
      vsync: this,
      duration: const Duration(milliseconds: 1000),
    )..repeat(reverse: true);
  }

  @override
  void dispose() {
    _anim.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return FadeTransition(
      opacity: _anim,
      child: Container(
        width: 2,
        height: 16,
        margin: const EdgeInsets.only(left: 2),
        color: t.inkPrimary,
      ),
    );
  }
}
