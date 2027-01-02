import 'dart:async';

import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../connected/app_controller.dart';
import '../../connected/models.dart';
import '../../connected/session_reducer.dart';
import '../cards/client_tool_sheets.dart';
import '../cards/interaction_card_shell.dart';
import '../cards/permission_card.dart';
import '../cards/round_limit_card.dart';
import '../markdown_text.dart';
import '../responsive.dart';
import '../theme.dart';
import '../widgets/assistant_status_line.dart';
import '../widgets/composer_card.dart';
import '../widgets/tool_call_tile.dart';
import 'error_banner.dart';
import 'model_picker_sheet.dart';
import 'new_chat_empty_state.dart';
import 'run_target_sheet.dart';
import 'trace_inspector.dart';

/// Main chat pane: renders either the draft-first empty state (when no session
/// is selected) or the active session transcript with frameless Assistant
/// Markdown, compact right-aligned User bubbles, merged tool calls, unified
/// interactive cards, scroll anchoring, and floating composer.
class ChatPane extends StatefulWidget {
  const ChatPane({
    super.key,
    required this.controller,
    this.showDrawerButton = false,
    this.onOpenDrawer,
    this.showSidebarToggle = false,
    this.sidebarVisible = true,
    this.compactComposer = false,
    this.onToggleSidebar,
    this.onOpenTrace,
  });

  final AppController controller;
  final bool showDrawerButton;
  final VoidCallback? onOpenDrawer;
  final bool showSidebarToggle;
  final bool sidebarVisible;
  final bool compactComposer;
  final VoidCallback? onToggleSidebar;
  final void Function(TraceTurnKey? initialTurn)? onOpenTrace;

  @override
  State<ChatPane> createState() => _ChatPaneState();
}

class _ChatPaneState extends State<ChatPane> {
  final TextEditingController _composerController = TextEditingController();
  final FocusNode _composerFocus = FocusNode();
  final ScrollController _scrollController = ScrollController();

  String? _boundSessionId;
  bool _pinned = true;
  bool _hasUnreadWhileFree = false;
  bool _scrolledUnderTopBar = false;
  bool _composerExpanded = false;
  int _lastMessageCount = 0;
  int _lastStreamTextLen = 0;
  double? _dragStartPixels;
  Timer? _stallCheckTimer;
  bool _isStreamStalled = false;
  int _seenModelPickerRequest = 0;
  bool _modelPickerOpen = false;

  void _openModelPicker() {
    if (_modelPickerOpen || !mounted) return;
    _modelPickerOpen = true;
    showModelPickerSheet(context, controller: widget.controller)
        .whenComplete(() => _modelPickerOpen = false);
  }

  /// Opens the model picker when the controller reports that the server
  /// requires a model selection (model_selection_required).
  void _maybeOpenRequestedModelPicker() {
    final seq = widget.controller.modelPickerRequestSeq;
    if (seq == _seenModelPickerRequest) return;
    _seenModelPickerRequest = seq;
    WidgetsBinding.instance.addPostFrameCallback((_) => _openModelPicker());
  }

  @override
  void initState() {
    super.initState();
    _syncComposerDraft();
    _scrollController.addListener(_onScroll);
    widget.controller.addListener(_onControllerChanged);
    _seenModelPickerRequest = widget.controller.modelPickerRequestSeq;
  }

  @override
  void didUpdateWidget(covariant ChatPane oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.controller != widget.controller) {
      oldWidget.controller.removeListener(_onControllerChanged);
      widget.controller.addListener(_onControllerChanged);
      _seenModelPickerRequest = widget.controller.modelPickerRequestSeq;
    }
    _syncComposerDraft();
  }

  @override
  void dispose() {
    _stallCheckTimer?.cancel();
    widget.controller.removeListener(_onControllerChanged);
    _scrollController
      ..removeListener(_onScroll)
      ..dispose();
    _composerController.dispose();
    _composerFocus.dispose();
    super.dispose();
  }

  void _scheduleStallCheck() {
    _stallCheckTimer?.cancel();
    final preview = widget.controller.transcript.streamingPreview;
    final isRunning = widget.controller.selectedSession?.isRunning ?? false;
    if (!isRunning || !preview.hasText) {
      if (_isStreamStalled && mounted) {
        setState(() => _isStreamStalled = false);
      }
      return;
    }
    if (_isStreamStalled && mounted) {
      setState(() => _isStreamStalled = false);
    }
    _stallCheckTimer = Timer(const Duration(milliseconds: 1500), () {
      if (!mounted) return;
      final stillRunning = widget.controller.selectedSession?.isRunning ?? false;
      final stillStreaming = widget.controller.transcript.streamingPreview.hasText;
      if (stillRunning && stillStreaming && !_isStreamStalled) {
        setState(() => _isStreamStalled = true);
      }
    });
  }

  void _onControllerChanged() {
    _maybeOpenRequestedModelPicker();
    _syncComposerDraft();
    final toast = widget.controller.consumePendingToast();
    if (toast != null && mounted) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) showMcToast(context, toast.message);
      });
    }
    final transcript = widget.controller.transcript;
    final count = transcript.messages.length;
    final streamLen = transcript.streamingPreview.text.length;
    final contentChanged = count != _lastMessageCount || streamLen != _lastStreamTextLen;
    if (streamLen != _lastStreamTextLen) {
      _scheduleStallCheck();
    }
    if (contentChanged) {
      _lastMessageCount = count;
      _lastStreamTextLen = streamLen;
      if (_pinned) {
        WidgetsBinding.instance.addPostFrameCallback((_) => _scrollToBottom(animate: false));
      } else if (!_hasUnreadWhileFree && mounted) {
        setState(() => _hasUnreadWhileFree = true);
      }
    }
  }

  void _onScroll() {
    if (!_scrollController.hasClients) return;
    final pos = _scrollController.position;
    final nearBottom = (pos.maxScrollExtent - pos.pixels) <= 48;
    final nextScrolledUnder = pos.pixels > 8;
    var nextPinned = _pinned;
    var nextUnread = _hasUnreadWhileFree;
    if (!_pinned && nearBottom) {
      nextPinned = true;
      nextUnread = false;
    }
    if (nextPinned != _pinned ||
        nextUnread != _hasUnreadWhileFree ||
        nextScrolledUnder != _scrolledUnderTopBar) {
      setState(() {
        _pinned = nextPinned;
        _hasUnreadWhileFree = nextUnread;
        _scrolledUnderTopBar = nextScrolledUnder;
      });
    }
  }

  bool _handleScrollNotification(ScrollNotification notification) {
    if (notification is UserScrollNotification) {
      if (notification.direction == ScrollDirection.forward) {
        // User initiated upward scroll gesture.
        _dragStartPixels ??= notification.metrics.pixels;
      } else if (notification.direction == ScrollDirection.idle) {
        _dragStartPixels = null;
      }
    } else if (notification is ScrollUpdateNotification && notification.dragDetails != null) {
      if (_pinned && notification.scrollDelta != null && notification.scrollDelta! < 0) {
        final start = _dragStartPixels ?? notification.metrics.pixels;
        if ((start - notification.metrics.pixels) > 8) {
          setState(() {
            _pinned = false;
          });
        }
      }
    } else if (notification is ScrollMetricsNotification) {
      // Content grew (e.g. live streaming tokens or keyboard resize): keep pinned.
      if (_pinned && _scrollController.hasClients) {
        final pos = _scrollController.position;
        if ((pos.maxScrollExtent - pos.pixels) > 1) {
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (_pinned) _scrollToBottom(animate: false);
          });
        }
      }
    }
    return false;
  }

  void _scrollToBottom({bool animate = true}) {
    if (!_scrollController.hasClients) return;
    final target = _scrollController.position.maxScrollExtent;
    if (!_pinned || _hasUnreadWhileFree) {
      setState(() {
        _pinned = true;
        _hasUnreadWhileFree = false;
      });
    }
    if (animate) {
      _scrollController.animateTo(
        target,
        duration: const Duration(milliseconds: 240),
        curve: Curves.easeOutCubic,
      );
    } else {
      _scrollController.jumpTo(target);
    }
  }

  void _openTrace({TraceTurnKey? initialTurn}) {
    final sessionId = widget.controller.selectedSessionId;
    if (sessionId == null) return;
    if (widget.onOpenTrace != null) {
      widget.onOpenTrace!(initialTurn);
      return;
    }
    showTraceInspectorSheet(
      context,
      controller: widget.controller,
      sessionId: sessionId,
      initialTurn: initialTurn,
    );
  }

  void _syncComposerDraft() {
    final sessionId = widget.controller.selectedSessionId;
    if (sessionId == _boundSessionId) return;
    _boundSessionId = sessionId;
    _lastMessageCount = widget.controller.transcript.messages.length;
    _lastStreamTextLen = widget.controller.transcript.streamingPreview.text.length;
    final draft = sessionId == null
        ? widget.controller.draftNewSessionText
        : widget.controller.draftForSession(sessionId);
    if (_composerController.text != draft) {
      _composerController.text = draft;
      _composerController.selection = TextSelection.collapsed(offset: draft.length);
    }
    _pinned = true;
    _hasUnreadWhileFree = false;
    _scrolledUnderTopBar = false;
    _composerExpanded = false;
    _isStreamStalled = false;
    _stallCheckTimer?.cancel();
    WidgetsBinding.instance.addPostFrameCallback((_) => _scrollToBottom(animate: false));
  }

  Future<void> _send() async {
    final text = _composerController.text;
    if (text.trim().isEmpty) return;
    _composerController.clear();
    if (_composerExpanded) setState(() => _composerExpanded = false);
    _pinned = true;
    _hasUnreadWhileFree = false;
    await widget.controller.sendMessage(text);
    final sessionId = widget.controller.selectedSessionId;
    final restored = sessionId == null
        ? widget.controller.draftNewSessionText
        : widget.controller.draftForSession(sessionId);
    if (restored.isNotEmpty && _composerController.text.isEmpty && mounted) {
      _composerController.text = restored;
      _composerController.selection = TextSelection.collapsed(offset: restored.length);
    }
    WidgetsBinding.instance.addPostFrameCallback((_) => _scrollToBottom(animate: true));
  }

  String _targetLabel(NativeSession? session) {
    if (session != null) {
      if (session.isAndroidSandbox) return 'Android Sandbox';
      if (session.isBrowserSandbox) return 'Browser Sandbox';
      if (session.projectId == null) return 'Sandbox';
      final project = widget.controller.projects
          .where((p) => p.id == session.projectId)
          .firstOrNull;
      return project?.name ?? 'Project';
    }
    final pid = widget.controller.draftTarget.projectId;
    if (pid == null) {
      return widget.controller.canCreateAndroidSandbox
          ? 'Android Sandbox'
          : 'Select a project';
    }
    final project = widget.controller.projects.where((p) => p.id == pid).firstOrNull;
    return project?.name ?? 'Project';
  }

  String _agentLabel(NativeSession? session) {
    final agent = session != null ? session.agent : widget.controller.draftTarget.agent;
    final mode = session != null ? session.mode : widget.controller.draftTarget.mode;
    final a = (agent != null && agent.isNotEmpty) ? agent : 'Default Agent';
    if (mode != null && mode.isNotEmpty) return '$a · $mode';
    return a;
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

  void _showSessionDetails(NativeSession session) {
    final t = McThemeTokens.of(context);
    showModalBottomSheet<void>(
      context: context,
      builder: (ctx) => SafeArea(
        child: Padding(
          padding: const EdgeInsets.fromLTRB(20, 16, 20, 24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                'Session details',
                style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600, color: t.inkPrimary),
              ),
              const SizedBox(height: 14),
              _DetailRow(label: 'Target', value: _targetLabel(session)),
              _DetailRow(label: 'Agent', value: session.agent ?? 'Default'),
              _DetailRow(label: 'Mode', value: session.mode ?? 'Default'),
              if (session.model != null && session.model!.isNotEmpty)
                _DetailRow(label: 'Model', value: session.model!, mono: true),
              _DetailRow(label: 'Session ID', value: session.id, mono: true),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final metrics = ResponsiveMetrics.of(context);

    return ListenableBuilder(
      listenable: widget.controller,
      builder: (context, _) {
        final session = widget.controller.selectedSession;
        final transcript = widget.controller.transcript;
        final isDraft = session == null;
        final isRunning = !isDraft && session.isRunning;
        final isReadOnly = !isDraft && !transcript.canInteract;

        final draftProject = isDraft && widget.controller.draftTarget.projectId != null
            ? widget.controller.projects
                .where((p) => p.id == widget.controller.draftTarget.projectId)
                .firstOrNull
            : null;

        final l4Error = widget.controller.uiErrorFor(UiErrorScope.serverConnection);
        final l3Error = widget.controller.uiErrorFor(UiErrorScope.sessionStream);
        final l1ComposerError = widget.controller.uiErrorFor(UiErrorScope.composer);

        final topTitle = isDraft
            ? '${_targetLabel(null)} · ${_agentLabel(null)}'
            : session.displayTitle;

        final vaultLocked = l1ComposerError?.code == 'vault_locked';
        final needsModel = l1ComposerError?.code == kModelSelectionRequiredCode;
        final canRetrySend =
            !vaultLocked && !needsModel && widget.controller.failedSendText != null;
        final Widget? inlineNotice = l1ComposerError != null
            ? InlineErrorStrip(
                message: l1ComposerError.message,
                maxLines: vaultLocked ? 4 : 2,
                actionLabel: needsModel
                    ? 'Choose model'
                    : canRetrySend
                        ? 'Retry'
                        : null,
                onAction: needsModel
                    ? _openModelPicker
                    : canRetrySend
                        ? widget.controller.retryFailedSend
                        : null,
                onDismiss: () => widget.controller.clearUiError(UiErrorScope.composer),
              )
            : null;

        return Column(
          children: [
            SafeArea(
              bottom: false,
              child: Container(
                height: 52,
                padding: const EdgeInsets.symmetric(horizontal: 4),
                decoration: BoxDecoration(
                  color: t.canvas,
                  border: Border(
                    bottom: BorderSide(
                      color: _scrolledUnderTopBar ? t.hairline : Colors.transparent,
                      width: 1,
                    ),
                  ),
                ),
                child: Row(
                  children: [
                    if (widget.showDrawerButton)
                      IconButton(
                        key: const Key('open-drawer-button'),
                        tooltip: 'Chats',
                        icon: Icon(Icons.menu_rounded, size: 22, color: t.inkPrimary),
                        onPressed: widget.onOpenDrawer,
                      )
                    else if (widget.showSidebarToggle)
                      IconButton(
                        key: const Key('toggle-sidebar-button'),
                        tooltip: widget.sidebarVisible ? 'Hide sidebar' : 'Show sidebar',
                        icon: Icon(
                          widget.sidebarVisible
                              ? Icons.view_sidebar_outlined
                              : Icons.view_sidebar,
                          size: 20,
                          color: t.inkPrimary,
                        ),
                        onPressed: widget.onToggleSidebar,
                      )
                    else
                      const SizedBox(width: 12),
                    Expanded(
                      child: InkWell(
                        key: const Key('topbar-target-button'),
                        onTap: () => showRunTargetSheet(
                          context,
                          controller: widget.controller,
                          activeSession: session,
                        ),
                        borderRadius: BorderRadius.circular(McRadius.sm),
                        child: Padding(
                          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
                          child: Column(
                            mainAxisAlignment: MainAxisAlignment.center,
                            children: [
                              Row(
                                mainAxisAlignment: MainAxisAlignment.center,
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Flexible(
                                    child: Text(
                                      topTitle,
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: TextStyle(
                                        fontSize: 16,
                                        fontWeight: FontWeight.w600,
                                        color: t.inkPrimary,
                                      ),
                                    ),
                                  ),
                                  const SizedBox(width: 2),
                                  Icon(
                                    Icons.keyboard_arrow_down,
                                    size: 16,
                                    color: t.inkTertiary,
                                  ),
                                ],
                              ),
                              if (isReadOnly)
                                Text(
                                  'Read-only · controlled on another device',
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(fontSize: 11, color: t.inkSecondary),
                                ),
                            ],
                          ),
                        ),
                      ),
                    ),
                    IconButton(
                      key: const Key('topbar-new-chat-button'),
                      tooltip: 'New chat',
                      icon: Icon(Icons.edit_square, size: 20, color: t.inkPrimary),
                      onPressed: () => widget.controller.startNewDraftSession(),
                    ),
                    if (!isDraft)
                      PopupMenuButton<String>(
                        key: const Key('topbar-more-menu'),
                        tooltip: 'More',
                        icon: Icon(Icons.more_horiz, size: 20, color: t.inkPrimary),
                        onSelected: (value) {
                          switch (value) {
                            case 'rename':
                              _showRenameDialog(session);
                            case 'pin':
                              widget.controller.togglePinSession(session.id);
                            case 'archive':
                              _confirmArchive(session);
                            case 'trace':
                              _openTrace();
                            case 'details':
                              _showSessionDetails(session);
                          }
                        },
                        itemBuilder: (ctx) {
                          final pinned =
                              widget.controller.pinnedSessionIds.contains(session.id);
                          return [
                            const PopupMenuItem(value: 'rename', child: Text('Rename')),
                            PopupMenuItem(
                              value: 'pin',
                              child: Text(pinned ? 'Unpin' : 'Pin'),
                            ),
                            const PopupMenuItem(
                              key: Key('menu-view-trace'),
                              value: 'trace',
                              child: Text('View trace'),
                            ),
                            const PopupMenuItem(value: 'details', child: Text('Details')),
                            PopupMenuItem(
                              value: 'archive',
                              child: Text('Archive', style: TextStyle(color: t.danger)),
                            ),
                          ];
                        },
                      ),
                  ],
                ),
              ),
            ),

            if (l4Error != null)
              ConnectionMicroBar(
                message: l4Error.message,
                isWarning: true,
                actionLabel: 'Retry',
                onAction: widget.controller.retrySessionConnection,
              )
            else if (!isDraft && transcript.hostDetached)
              const ConnectionMicroBar(
                message: 'Host disconnected · waiting to reconnect…',
                isWarning: true,
              ),

            if (l3Error != null)
              Center(
                child: ConstrainedBox(
                  constraints: BoxConstraints(maxWidth: metrics.contentMaxWidth),
                  child: SessionStreamErrorBar(
                    message: l3Error.message,
                    onRetry: widget.controller.retrySessionConnection,
                    onDismiss: () => widget.controller.clearUiError(UiErrorScope.sessionStream),
                  ),
                ),
              ),

            Expanded(
              child: isDraft
                  ? NewChatEmptyState(
                      projectName: draftProject?.name,
                      hostOffline: draftProject != null && !draftProject.hostConnected,
                    )
                  : _buildMessageStream(transcript, isRunning, metrics.contentMaxWidth, t),
            ),


            _SlashSuggestionOverlay(
              controller: _composerController,
              catalog: transcript.slashCatalog,
              maxWidth: metrics.contentMaxWidth,
            ),

            Center(
              child: ConstrainedBox(
                constraints: BoxConstraints(maxWidth: metrics.contentMaxWidth),
                child: ComposerCard(
                  textController: _composerController,
                  focusNode: _composerFocus,
                  onChanged: (value) {
                    if (session == null) {
                      widget.controller.updateDraftNewSession(value);
                    } else {
                      widget.controller.updateDraft(session.id, value);
                    }
                  },
                  onSend: _send,
                  onStop: widget.controller.cancelActiveTurn,
                  isRunning: isRunning,
                  isSubmitting: widget.controller.creatingSession,
                  isReadOnly: isReadOnly,
                  isConnected: isDraft || widget.controller.isSessionSocketConnected,
                  isChatOnly: session != null
                      ? session.isChatOnly
                      : widget.controller.draftTarget.isChatOnly,
                  targetLabel: _targetLabel(session),
                  modelLabel: widget.controller.currentModelLabel,
                  hasNonDefaultVariant: widget.controller.hasNonDefaultModelVariant,
                  statistics: transcript.statistics,
                  showUsage: session != null,
                  compactMode: widget.compactComposer,
                  expanded: _composerExpanded,
                  onExpandedChanged: (v) => setState(() => _composerExpanded = v),
                  onTapTarget: () => showRunTargetSheet(
                    context,
                    controller: widget.controller,
                    activeSession: session,
                  ),
                  onTapModel: () => showModelPickerSheet(
                    context,
                    controller: widget.controller,
                  ),
                  inlineNotice: inlineNotice,
                  pendingInteractionNotice: transcript.hasPendingInteractions
                      ? 'Action required — tap to jump to card'
                      : null,
                  onTapPendingInteraction: () => _scrollToBottom(animate: true),
                  onHeightChanged: (h) {
                    if (McFloatingOverlayRegistry.composerHeight.value != h) {
                      McFloatingOverlayRegistry.composerHeight.value = h;
                    }
                  },
                ),
              ),
            ),
          ],
        );
      },
    );
  }

  Widget _buildMessageStream(
    SessionTranscriptState transcript,
    bool isRunning,
    double maxWidth,
    McThemeTokens t,
  ) {
    // Map tool result messages (role == 'tool') by callId so they merge into ToolCallTiles.
    final toolResults = <String, String>{};
    final visibleMessages = <NativeMessage>[];
    for (final msg in transcript.messages) {
      if (msg.role == 'tool') {
        final cid = msg.callId;
        if (cid != null && cid.isNotEmpty) {
          toolResults[cid] = msg.renderedText;
          continue;
        }
      }
      visibleMessages.add(msg);
    }

    final preview = transcript.streamingPreview;
    final hasLiveStreamText = isRunning && preview.hasText;
    final showThinking = isRunning &&
        !hasLiveStreamText &&
        (visibleMessages.isEmpty || visibleMessages.last.role == 'user');

    final items = <Widget>[];
    for (var i = 0; i < visibleMessages.length; i++) {
      final msg = visibleMessages[i];
      final isLast = i == visibleMessages.length - 1;
      final prev = i > 0 ? visibleMessages[i - 1] : null;
      final topGap = prev == null
          ? 8.0
          : (prev.role == 'user' && msg.role != 'user')
              ? 20.0
              : (prev.role != 'user' && msg.role == 'user')
                  ? 28.0
                  : 12.0;

      items.add(
        Padding(
          padding: EdgeInsets.only(top: topGap),
          child: msg.role == 'user'
              ? _UserMessageBubble(
                  message: msg,
                  onCopyToInput: (text) {
                    _composerController.text = text;
                    _composerController.selection =
                        TextSelection.collapsed(offset: text.length);
                    _composerFocus.requestFocus();
                  },
                )
              : Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    if (msg.toolCalls.isNotEmpty)
                      _TurnTraceHint(
                        stepCount: msg.toolCalls.length,
                        onTap: () => _openTrace(
                          initialTurn: msg.position != null
                              ? TraceTurnKey(
                                  epoch: msg.position!.epoch ?? 0,
                                  turn: msg.position!.turn,
                                )
                              : null,
                        ),
                      ),
                    _AssistantMessageView(
                      message: msg,
                      toolResults: toolResults,
                      isStreaming: isRunning && isLast,
                      isLatestAssistant: isLast && !isRunning,
                    ),
                  ],
                ),
        ),
      );
    }

    if (hasLiveStreamText) {
      items.add(
        Padding(
          key: const Key('live-streaming-preview'),
          padding: const EdgeInsets.only(top: 20),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (preview.hasReasoning)
                _TurnTraceHint(
                  label: 'Thought · View trace',
                  onTap: () => _openTrace(),
                ),
              MarkdownText(preview.text),
              if (_isStreamStalled) const StreamingStallDot(),
            ],
          ),
        ),
      );
    } else if (showThinking) {
      items.add(
        Padding(
          padding: const EdgeInsets.only(top: 16),
          child: AssistantStatusLine(
            label: transcript.controlModel?.isActive == true
                ? transcript.controlModel!.label
                : 'Thinking…',
            onTap: preview.hasReasoning ? () => _openTrace() : null,
          ),
        ),
      );
    }

    for (final settled in transcript.settledInteractions) {
      items.add(SettledInteractionRow(item: settled));
    }

    for (final req in transcript.pendingPermissions) {
      final cardErr =
          widget.controller.uiErrorFor(UiErrorScope.card, cardId: req.requestId)?.message;
      items.add(
        PermissionApprovalCard(
          request: req,
          canInteract: transcript.canInteract,
          errorText: cardErr,
          onReply: (allow, reason) => widget.controller.replyPermission(
            requestId: req.requestId,
            allow: allow,
            reason: reason,
          ),
        ),
      );
    }

    for (final req in transcript.pendingRoundLimits) {
      final cardErr =
          widget.controller.uiErrorFor(UiErrorScope.card, cardId: req.requestId)?.message;
      items.add(
        RoundLimitCard(
          request: req,
          canInteract: transcript.canInteract,
          errorText: cardErr,
          onReply: (cont) => widget.controller.replyRoundLimit(
            requestId: req.requestId,
            continueRunning: cont,
          ),
        ),
      );
    }

    for (final call in transcript.pendingClientTools) {
      final cardErr =
          widget.controller.uiErrorFor(UiErrorScope.card, cardId: call.invocationId)?.message;
      items.add(
        ClientToolActionCard(
          call: call,
          canInteract: transcript.canInteract,
          errorText: cardErr,
          onAnswerQuestion: (dismissed, answers) =>
              widget.controller.replyClientToolQuestion(
            invocationId: call.invocationId,
            dismissed: dismissed,
            answers: answers,
          ),
          onSubmitSecret: (values) => widget.controller.submitClientToolSecret(
            invocationId: call.invocationId,
            values: values,
          ),
          onDeclineSecret: () => widget.controller.declineClientToolSecret(
            invocationId: call.invocationId,
          ),
        ),
      );
    }

    return Stack(
      children: [
        Center(
          child: ConstrainedBox(
            constraints: BoxConstraints(maxWidth: maxWidth),
            child: items.isEmpty
                ? Center(
                    child: Text(
                      'Send a message to begin.',
                      style: TextStyle(fontSize: 14, color: t.inkSecondary),
                    ),
                  )
                : NotificationListener<ScrollNotification>(
                    onNotification: _handleScrollNotification,
                    child: ListView.builder(
                      controller: _scrollController,
                      padding: const EdgeInsets.fromLTRB(16, 4, 16, 20),
                      itemCount: items.length,
                      itemBuilder: (context, index) => items[index],
                    ),
                  ),
          ),
        ),
        // VIS-1: Centered scroll-to-bottom button 12dp above live composer,
        // temporarily hidden while VIS-2 floating Toast is visible.
        ValueListenableBuilder<bool>(
          valueListenable: McFloatingOverlayRegistry.toastVisible,
          builder: (context, toastShowing, _) {
            final showBtn = !_pinned && !toastShowing;
            final disableAnim = MediaQuery.maybeDisableAnimationsOf(context) ?? false;
            return Align(
              alignment: Alignment.bottomCenter,
              child: Padding(
                padding: const EdgeInsets.only(bottom: 12),
                child: IgnorePointer(
                  ignoring: !showBtn,
                  child: AnimatedSlide(
                    offset: showBtn ? Offset.zero : const Offset(0, 0.12),
                    duration: disableAnim ? Duration.zero : const Duration(milliseconds: 160),
                    curve: Curves.easeOutCubic,
                    child: AnimatedOpacity(
                      opacity: showBtn ? 1 : 0,
                      duration: disableAnim ? Duration.zero : const Duration(milliseconds: 160),
                      child: SizedBox(
                        width: 44,
                        height: 44,
                        child: Center(
                          child: Stack(
                            clipBehavior: Clip.none,
                            children: [
                              Container(
                                decoration: BoxDecoration(
                                  shape: BoxShape.circle,
                                  boxShadow: Theme.of(context).brightness == Brightness.dark
                                      ? const []
                                      : const [
                                          BoxShadow(
                                            color: Color(0x0F000000),
                                            blurRadius: 12,
                                            offset: Offset(0, 2),
                                          ),
                                        ],
                                ),
                                child: Material(
                                  color: t.surfaceRaised,
                                  shape: CircleBorder(side: BorderSide(color: t.hairline)),
                                  elevation: 0,
                                  child: Semantics(
                                    label: 'Scroll to bottom',
                                    button: true,
                                    child: InkWell(
                                    key: const Key('scroll-to-bottom-button'),
                                    onTap: () => _scrollToBottom(animate: true),
                                    customBorder: const CircleBorder(),
                                    child: SizedBox(
                                      width: 36,
                                      height: 36,
                                      child: Icon(
                                        Icons.arrow_downward_rounded,
                                        size: 18,
                                        color: t.inkPrimary,
                                      ),
                                    ),
                                  ),
                                  ),
                                ),
                              ),
                              if (_hasUnreadWhileFree)
                                Positioned(
                                  top: -1,
                                  right: -1,
                                  child: Container(
                                    key: const Key('scroll-unread-dot'),
                                    width: 9,
                                    height: 9,
                                    decoration: BoxDecoration(
                                      color: t.inkSecondary,
                                      shape: BoxShape.circle,
                                      border: Border.all(color: t.canvas, width: 1.5),
                                    ),
                                  ),
                                ),
                            ],
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            );
          },
        ),
      ],
    );
  }
}

class _UserMessageBubble extends StatelessWidget {
  const _UserMessageBubble({
    required this.message,
    required this.onCopyToInput,
  });

  final NativeMessage message;
  final ValueChanged<String> onCopyToInput;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final text = message.renderedText;

    return LayoutBuilder(
      builder: (context, constraints) {
        final maxBubbleWidth = constraints.maxWidth * 0.80;
        return Align(
          alignment: Alignment.centerRight,
          child: GestureDetector(
            onLongPress: () async {
              unawaited(HapticFeedback.selectionClick());
              await showModalBottomSheet<void>(
                context: context,
                builder: (ctx) => SafeArea(
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(16, 12, 16, 16),
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        ListTile(
                          leading: Icon(Icons.copy_outlined, size: 20, color: t.inkPrimary),
                          title: const Text('Copy'),
                          onTap: () {
                            Clipboard.setData(ClipboardData(text: text));
                            Navigator.of(ctx).pop();
                          },
                        ),
                        ListTile(
                          leading: Icon(Icons.edit_outlined, size: 20, color: t.inkPrimary),
                          title: const Text('Edit in composer'),
                          onTap: () {
                            Navigator.of(ctx).pop();
                            onCopyToInput(text);
                          },
                        ),
                      ],
                    ),
                  ),
                ),
              );
            },
            child: ConstrainedBox(
              constraints: BoxConstraints(maxWidth: maxBubbleWidth),
              child: Container(
                padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
                decoration: BoxDecoration(
                  color: t.surfacePressed,
                  borderRadius: const BorderRadius.only(
                    topLeft: Radius.circular(McRadius.md),
                    topRight: Radius.circular(McRadius.md),
                    bottomLeft: Radius.circular(McRadius.md),
                    bottomRight: Radius.circular(McRadius.xs),
                  ),
                ),
                child: SelectableText(
                  text,
                  style: TextStyle(
                    fontSize: 16,
                    height: 24 / 16,
                    color: t.inkPrimary,
                  ),
                ),
              ),
            ),
          ),
        );
      },
    );
  }
}

class _AssistantMessageView extends StatefulWidget {
  const _AssistantMessageView({
    required this.message,
    required this.toolResults,
    required this.isStreaming,
    required this.isLatestAssistant,
  });

  final NativeMessage message;
  final Map<String, String> toolResults;
  final bool isStreaming;
  final bool isLatestAssistant;

  @override
  State<_AssistantMessageView> createState() => _AssistantMessageViewState();
}

class _AssistantMessageViewState extends State<_AssistantMessageView> {
  bool _copied = false;
  bool _showActionsTemporarily = false;
  Timer? _copyTimer;
  Timer? _actionTimer;

  @override
  void dispose() {
    _copyTimer?.cancel();
    _actionTimer?.cancel();
    super.dispose();
  }

  Future<void> _copyText() async {
    await Clipboard.setData(ClipboardData(text: widget.message.renderedText));
    unawaited(HapticFeedback.lightImpact());
    if (!mounted) return;
    setState(() => _copied = true);
    _copyTimer?.cancel();
    _copyTimer = Timer(const Duration(milliseconds: 1500), () {
      if (mounted) setState(() => _copied = false);
    });
  }

  void _revealActions() {
    if (widget.isLatestAssistant || widget.isStreaming) return;
    setState(() => _showActionsTemporarily = true);
    _actionTimer?.cancel();
    _actionTimer = Timer(const Duration(seconds: 3), () {
      if (mounted) setState(() => _showActionsTemporarily = false);
    });
  }

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final text = widget.message.renderedText;
    final calls = widget.message.toolCalls;
    final showActionBar = !widget.isStreaming &&
        text.trim().isNotEmpty &&
        (widget.isLatestAssistant || _showActionsTemporarily);

return GestureDetector(
      behavior: HitTestBehavior.translucent,
      onTap: _revealActions,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (calls.isNotEmpty)
            Padding(
              padding: const EdgeInsets.only(bottom: 8),
              child: ToolCallGroupTile(
                calls: calls,
                resultsByCallId: widget.toolResults,
              ),
            ),
          if (text.trim().isNotEmpty)
            MarkdownText(
              text,
              isStreaming: widget.isStreaming,
            ),
          if (showActionBar)
            Padding(
              padding: const EdgeInsets.only(top: 2),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  SizedBox(
                    width: 36,
                    height: 36,
                    child: IconButton(
                      tooltip: _copied ? 'Copied' : 'Copy',
                      padding: EdgeInsets.zero,
                      icon: Icon(
                        _copied ? Icons.check : Icons.copy_outlined,
                        size: 17,
                        color: _copied ? t.success : t.inkTertiary,
                      ),
                      onPressed: _copyText,
                    ),
                  ),
                ],
              ),
            ),
        ],
      ),
    );
  }
}

class _DetailRow extends StatelessWidget {
  const _DetailRow({
    required this.label,
    required this.value,
    this.mono = false,
  });

  final String label;
  final String value;
  final bool mono;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          SizedBox(
            width: 88,
            child: Text(label, style: TextStyle(fontSize: 13, color: t.inkSecondary)),
          ),
          Expanded(
            child: SelectableText(
              value,
              style: TextStyle(
                fontFamily: mono ? 'monospace' : null,
                fontFamilyFallback: mono ? kMonoFontFallback : null,
                fontSize: 13,
                color: t.inkPrimary,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Lightweight trace entry shown above assistant turns with tool calls or reasoning.
class _TurnTraceHint extends StatelessWidget {
  const _TurnTraceHint({
    this.stepCount,
    this.label,
    required this.onTap,
  });

  final int? stepCount;
  final String? label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    final text = label ??
        (stepCount == 1 ? 'View trace · 1 step' : 'View trace · $stepCount steps');
    return Padding(
      padding: const EdgeInsets.only(bottom: 6),
      child: InkWell(
        key: const Key('turn-trace-hint'),
        onTap: onTap,
        borderRadius: BorderRadius.circular(McRadius.xs),
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 2, horizontal: 2),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(
                text,
                style: TextStyle(fontSize: 12.5, color: t.inkSecondary),
              ),
              const SizedBox(width: 2),
              Icon(Icons.chevron_right_rounded, size: 15, color: t.inkTertiary),
            ],
          ),
        ),
      ),
    );
  }
}


/// Lightweight slash-command suggestions shown above the composer while the
/// draft is a bare `/query`.
class _SlashSuggestionOverlay extends StatelessWidget {
  const _SlashSuggestionOverlay({
    required this.controller,
    required this.catalog,
    required this.maxWidth,
  });

  final TextEditingController controller;
  final List<SlashCatalogEntry> catalog;
  final double maxWidth;

  @override
  Widget build(BuildContext context) {
    final t = McThemeTokens.of(context);
    return ValueListenableBuilder<TextEditingValue>(
      valueListenable: controller,
      builder: (context, value, _) {
        final match = RegExp(r'^/([^\s]*)$').firstMatch(value.text.trim());
        if (match == null) return const SizedBox.shrink();
        final query = match.group(1)!.toLowerCase();
        final entries = catalog
            .where((e) => e.name.toLowerCase().startsWith(query))
            .take(6)
            .toList();
        if (entries.isEmpty) return const SizedBox.shrink();
        return Center(
          child: ConstrainedBox(
            constraints: BoxConstraints(maxWidth: maxWidth),
            child: Container(
              key: const Key('slash-suggestion-overlay'),
              margin: const EdgeInsets.fromLTRB(12, 0, 12, 6),
              decoration: BoxDecoration(
                color: t.surfaceRaised,
                borderRadius: BorderRadius.circular(McRadius.md),
                border: Border.all(color: t.hairline),
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  for (final entry in entries)
                    InkWell(
                      onTap: () {
                        final text = '/${entry.name} ';
                        controller.value = TextEditingValue(
                          text: text,
                          selection: TextSelection.collapsed(offset: text.length),
                        );
                      },
                      child: Padding(
                        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
                        child: Row(
                          children: [
                            Text(
                              entry.usage.isNotEmpty ? entry.usage : '/${entry.name}',
                              style: TextStyle(
                                fontSize: 13,
                                fontWeight: FontWeight.w600,
                                color: t.inkPrimary,
                              ),
                            ),
                            const SizedBox(width: 10),
                            Expanded(
                              child: Text(
                                entry.description,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(fontSize: 12.5, color: t.inkSecondary),
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}
