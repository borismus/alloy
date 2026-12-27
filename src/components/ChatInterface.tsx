import React, { useState, useRef, useEffect, useLayoutEffect, forwardRef, useImperativeHandle, useCallback, useMemo } from 'react';
import { Conversation, Message, ModelInfo, Attachment, PendingAttachment, getProviderFromModel } from '../types';
import { toPendingAttachments } from '../utils/attachments';
import { proposedPath, proposedThread } from '../services/proposals';
import { ProposalCard, ThreadProposalCard } from './ProposalCard';
import { generateMessageId } from '../utils/ids';
import { chooseDefaultModel, modelDisplayName, providerLabel } from '../utils/models';
import { useConversationStreaming } from '../hooks/useConversationStreaming';
import { useMessageQueue } from '../hooks/useMessageQueue';
import { useScrollToMessage } from '../hooks/useScrollToMessage';
import { useAutoScroll } from '../hooks/useAutoScroll';
import { useGlobalEscape } from '../hooks/useGlobalEscape';
import { AgentResponseView } from './AgentResponseView';
import { SubagentResponsesView } from './SubagentResponsesView';
import { ItemHeader } from './ItemHeader';
import { ContextUsageChip } from './ContextUsageChip';
import { ThreadCostChip } from './ThreadCostChip';
import { MarkdownContent } from './MarkdownContent';
import { ChatInputForm, ChatInputFormHandle } from './ChatInputForm';
import { QueuedMessagesList } from './QueuedMessagesList';
import { Button, CopyButton } from './ui';
import { agentModels, briefIndex, briefText, isVmThread } from '../utils/vmThread';
import './ChatInterface.css';

interface UserMessageProps {
  message: Message;
  getImageUrl: (path: string) => string | undefined;
  onNavigateToNote?: (noteFilename: string) => void;
  onNavigateToConversation?: (conversationId: string, messageId?: string) => void;
}

// UserMessage handles user messages with image and file attachments
const UserMessage = React.memo(({ message, getImageUrl, onNavigateToNote, onNavigateToConversation }: UserMessageProps) => {
  return (
    <div className="message user">
      <div className="message-content">
        {message.attachments?.filter(a => a.type === 'image').map((attachment) => {
          const url = getImageUrl(attachment.path);
          return (
            <div key={attachment.path} className="message-image">
              {url && <img src={url} alt="Attachment" />}
            </div>
          );
        })}
        {message.attachments?.some(a => a.type === 'file') && (
          <div className="message-files">
            {message.attachments.filter(a => a.type === 'file').map(attachment => (
              <span key={attachment.path} className="attachment-chip" title={attachment.name}>
                {attachment.name ?? attachment.path.split('/').pop()}
              </span>
            ))}
          </div>
        )}
        <MarkdownContent
          content={message.content}
          onNavigateToNote={onNavigateToNote}
          onNavigateToConversation={onNavigateToConversation}
        />
      </div>
    </div>
  );
});

/** A VM thread's brief: the work its parent conversation handed it, not
 * something the user typed. Long briefs start clipped to a few lines. */
const TaskBrief = React.memo(({ content, onNavigateToNote, onNavigateToConversation }: {
  content: string;
  onNavigateToNote?: (noteFilename: string) => void;
  onNavigateToConversation?: (conversationId: string, messageId?: string) => void;
}) => {
  const [expanded, setExpanded] = useState(false);
  const [clipped, setClipped] = useState(false);
  const bodyRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const body = bodyRef.current;
    if (body && !expanded) setClipped(body.scrollHeight > body.clientHeight + 1);
  }, [content, expanded]);
  return (
    <section className="task-brief" aria-label="Brief">
      <div className="task-brief-label">Brief</div>
      <div ref={bodyRef} className={`task-brief-body${expanded ? ' expanded' : clipped ? ' clipped' : ''}`}>
        <MarkdownContent
          content={briefText(content)}
          onNavigateToNote={onNavigateToNote}
          onNavigateToConversation={onNavigateToConversation}
        />
      </div>
      {(clipped || expanded) && (
        <div className="task-brief-toggle">
          <Button variant="quiet" size="small" onPress={() => setExpanded(e => !e)} aria-expanded={expanded}>
            {expanded ? 'Show less' : 'Show more'}
          </Button>
        </div>
      )}
    </section>
  );
});

// LogMessage handles system log messages. Errors (content prefixed "Error:")
// get a copy button so the full upstream message can be grabbed for debugging.
const LogMessage = React.memo(({ message }: { message: Message }) => {
  const isError = message.content.startsWith('Error:');
  return (
    <div className={`message log${isError ? ' error' : ''}`}>
      <div className="log-content">
        <span className="log-text">{message.content}</span>
        {isError && <CopyButton text={message.content} label="Copy error" className="log-copy" />}
      </div>
    </div>
  );
});

// CompactedMessage renders a server-generated summary of older turns. The full
// originals stay in history above it; at send time only the most recent
// compacted message (plus everything after) is transmitted. Collapsed by
// default — click to read the summary.
const CompactedMessage = React.memo(({ message }: { message: Message }) => {
  const [expanded, setExpanded] = useState(false);
  return (
    <div className="message compacted">
      <div className="compacted-toggle">
        <Button
          variant="quiet"
          size="small"
          onPress={() => setExpanded(e => !e)}
          aria-expanded={expanded}
        >
          <span className="compacted-icon">⤵</span>
          <span className="compacted-label">Earlier conversation summarized to save context</span>
          <span className="compacted-chevron">{expanded ? '▾' : '▸'}</span>
        </Button>
      </div>
      {expanded && (
        <div className="compacted-summary">
          <MarkdownContent content={message.content} />
        </div>
      )}
    </div>
  );
});

interface ChatInterfaceProps {
  conversation: Conversation | null;
  onSendMessage: (content: string, attachments: Attachment[], onChunk?: (text: string) => void, signal?: AbortSignal) => Promise<void>;
  onSaveAttachment: (conversationId: string, data: Uint8Array, mimeType: string, name: string) => Promise<Attachment>;
  loadImageAsBase64: (relativePath: string) => Promise<{ base64: string; mimeType: string }>;
  hasProvider: boolean;
  onModelChange: (modelKey: string) => void;  // Format: "provider/model-id"
  /** Choose this conversation's effort (see ModelSelector). */
  onEffortChange?: (effort: string | undefined, modelKey: string) => void;
  availableModels: ModelInfo[];
  /** Resolved server compaction settings, for the context-usage chip. */
  compaction?: { enabled: boolean; triggerTokens: number };
  favoriteModels?: string[];  // Format: "provider/model-id"
  /** Toggle a non-default model's favorite state in config.yaml. */
  onToggleFavorite?: (modelKey: string) => void;
  /** Assign a model and its effort as the default without changing favorites. */
  onSetDefault?: (modelKey: string, effort?: string) => void;
  /** Configured default model from config.yaml. Used to seed the picker on
   *  the empty-state welcome screen; ignored if not in availableModels. */
  defaultModel?: string;
  /** The effort saved with the default model. */
  defaultEffort?: string;
  sonioxApiKey?: string;
  onNavigateToNote?: (noteFilename: string) => void;
  onNavigateToConversation?: (conversationId: string, messageId?: string) => void;
  scrollToMessageId?: string | null;  // Message ID to scroll to (from provenance links)
  onScrollComplete?: () => void;  // Called after scrolling to message
  onMobileBack?: () => void;  // Mobile-specific back (e.g., show sidebar)
  /** Start a new conversation from inside this one. Passed only by the mobile
   *  layout: on desktop the sidebar is always on screen, so its `+` is already
   *  one click away and a second affordance here would be redundant. Without
   *  it, leaving a restored thread on mobile means a trip back to the list. */
  onBack?: () => void;
  canGoBack?: boolean;
  /** The title of the conversation that started this one, when it's a thread. */
  parentTitle?: string;
}

export interface ChatInterfaceHandle {
  focusInput: () => void;
  setInputText: (text: string) => void;
}

const getAssistantName = (model: string): string => {
  const provider = getProviderFromModel(model);
  switch (provider) {
    case 'anthropic':
      return 'Claude';
    case 'openai':
      return 'ChatGPT';
    case 'gemini':
      return 'Gemini';
    default:
      return 'Assistant';
  }
};

/**
 * Whether the user is typing in a field other than the composer. At launch the
 * new conversation appears a moment after the list, and taking focus then
 * moved what was being typed into the sidebar search over to the composer.
 */
function typingElsewhere(): boolean {
  const active = document.activeElement;
  if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) return true;
  return active instanceof HTMLElement && active.isContentEditable;
}

export const ChatInterface = forwardRef<ChatInterfaceHandle, ChatInterfaceProps>(({
  conversation,
  onSendMessage,
  onSaveAttachment,
  loadImageAsBase64,
  hasProvider,
  onModelChange,
  onEffortChange,
  availableModels,
  compaction,
  favoriteModels,
  onToggleFavorite,
  onSetDefault,
  defaultModel,
  defaultEffort,
  sonioxApiKey,
  onNavigateToNote,
  onNavigateToConversation,
  scrollToMessageId,
  onScrollComplete,
  onMobileBack,
  onBack,
  canGoBack = false,
  parentTitle,
}, ref) => {
  // On mobile, use mobile-specific back if provided, otherwise use onBack prop
  const handleBack = onMobileBack || onBack;
  const showBackButton = onMobileBack ? true : canGoBack;
  // Scope base64 image data to the active conversation. A single unbounded map
  // retained every image from every conversation visited for the app's entire
  // lifetime — enough large screenshots/photos could grow WebKit into GBs.
  const [imageState, setImageState] = useState<{
    conversationId: string | null;
    urls: Record<string, string>;
  }>({ conversationId: null, urls: {} });
  const [isDragging, setIsDragging] = useState(false);
  // True while image attachments are being persisted, before any model
  // request exists — deliberately distinct from the streaming/thinking state.
  const [isPreparingAttachments, setIsPreparingAttachments] = useState(false);
  // Conversations with a send still settling: streaming, or a stopped turn
  // still being written back. A new turn for one of them waits in the queue;
  // starting it early let the old turn's cleanup mark the new one finished
  // (hiding it while it ran) and save over the stopped reply.
  const [settlingIds, setSettlingIds] = useState<ReadonlySet<string>>(() => new Set());
  const isSettling = !!conversation && settlingIds.has(conversation.id);
  const dragCounterRef = useRef(0);
  const messagesEndRef = useRef<HTMLDivElement>(null);
  const messagesContainerRef = useRef<HTMLDivElement>(null);
  const chatInputRef = useRef<ChatInputFormHandle>(null);
  const currentConversationIdRef = useRef<string | null>(conversation?.id ?? null);

  // Keep ref in sync with current conversation
  currentConversationIdRef.current = conversation?.id ?? null;

  const {
    isStreaming,
    streamingContent,
    streamingThinking,
    thinkingStartedAt,
    thinkingElapsedMs,
    thinkingDurationMs,
    streamingToolUse,
    activeSubagents,
    preSubagentContent,
    start: startStreaming,
    stop: stopStreaming,
    updateContent,
    complete: completeStreaming,
    clear: clearStreaming,
  } = useConversationStreaming(conversation?.id ?? null);

  const { queue, enqueue, drainQueue, removeQueued } = useMessageQueue(conversation?.id ?? null);

  // Follows anything that grows the view (text, tool pills, thinking,
  // sub-agents) while the reader is at the bottom.
  const { setShouldAutoScroll, scrollProps } = useAutoScroll({
    containerRef: messagesContainerRef,
  });

  // Clear streaming content once the assistant message appears in the conversation
  const lastMessage = conversation?.messages[conversation.messages.length - 1];
  const hasCompletedContent = !isStreaming && !!streamingContent;

  useEffect(() => {
    if (hasCompletedContent && lastMessage?.role === 'assistant') {
      clearStreaming();
    }
  }, [hasCompletedContent, lastMessage?.role, clearStreaming]);

  // Show streaming message if actively streaming OR if we have completed content waiting to be replaced
  const showStreamingMessage = isStreaming || hasCompletedContent;

  const assistantName = conversation ? getAssistantName(conversation.model) : 'Assistant';

  // A VM thread continues only on its agent's models, and hands files back in
  // a vault folder of its own.
  const vm = isVmThread(conversation);
  const pickerModels = useMemo(
    () => (vm && conversation ? agentModels(conversation.model, availableModels) : availableModels),
    [vm, conversation?.model, availableModels],
  );
  // Under the title, as for any thread: the way back to the conversation
  // that started it. The sidebar marks which threads are VM threads.
  const parentId = conversation?.parentId;
  const threadSubtitle = conversation && (vm || parentId) ? (
    <span className="thread-subtitle">
      {vm ? 'VM thread' : 'Thread'}
      {parentId && onNavigateToConversation && (
        <>
          {' from '}
          <a
            href="#"
            className="thread-link"
            onClick={e => { e.preventDefault(); onNavigateToConversation(parentId); }}
          >
            {parentTitle || 'its conversation'}
          </a>
        </>
      )}
    </span>
  ) : undefined;

  // Compute total cost across all messages in the conversation
  const totalCost = useMemo(() => {
    if (!conversation) return undefined;
    let cost = 0;
    let counted = 0;
    for (const msg of conversation.messages) {
      if (msg.role === 'assistant' && msg.usage?.cost !== undefined) {
        cost += msg.usage.cost;
        counted++;
      }
    }
    return counted > 0 ? cost : undefined;
  }, [conversation?.messages]);

  // getImageUrl's identity intentionally changes whenever imageState changes.
  // This propagates through the renderedMessages memo (which lists getImageUrl
  // in its deps) AND past the React.memo on UserMessage, so a newly-loaded
  // image actually re-renders. Return nothing for stale conversation state.
  const getImageUrl = useCallback((path: string) =>
    imageState.conversationId === (conversation?.id ?? null)
      ? imageState.urls[path]
      : undefined,
  [imageState, conversation?.id]);

  // Memoize the rendered messages to prevent expensive re-renders during typing
  const renderedMessages = useMemo(() => {
    if (!conversation) return null;

    const __memoStart = performance.now();
    const __msgCount = conversation.messages.length;
    const briefAt = briefIndex(conversation);
    const result = conversation.messages.map((message, index) => {
      // Skip rendering the last assistant message if we still have streaming content
      const isLastMessage = index === conversation.messages.length - 1;
      if (isLastMessage && message.role === 'assistant' && streamingContent) {
        return null;
      }

      if (message.role === 'log') {
        return <LogMessage key={`${conversation.id}-${index}`} message={message} />;
      }

      if (message.role === 'compacted') {
        return <CompactedMessage key={`${conversation.id}-${index}`} message={message} />;
      }

      if (message.role === 'user' && index === briefAt) {
        return (
          <div key={`${conversation.id}-${index}`} data-message-id={message.id}>
            <TaskBrief
              content={message.content}
              onNavigateToNote={onNavigateToNote}
              onNavigateToConversation={onNavigateToConversation}
            />
          </div>
        );
      }

      if (message.role === 'user') {
        return (
          <div key={`${conversation.id}-${index}`} data-message-id={message.id}>
            <UserMessage
              message={message}
              getImageUrl={getImageUrl}
              onNavigateToNote={onNavigateToNote}
              onNavigateToConversation={onNavigateToConversation}
            />
          </div>
        );
      }

      // Assistant messages use AgentResponseView
      // Sub-agent responses render ABOVE the synthesis content
      return (
        <div key={`${conversation.id}-${index}`} data-message-id={message.id}>
          {message.subagentResponses && message.subagentResponses.length > 0 && (
            <>
              {message.toolUse && message.toolUse.length > 0 && (
                <AgentResponseView
                  content=""
                  status="complete"
                  toolUses={message.toolUse}
                  onNavigateToNote={onNavigateToNote}
                  onNavigateToConversation={onNavigateToConversation}
                  headerContent={assistantName}
                />
              )}
              <SubagentResponsesView
                completedResponses={message.subagentResponses}
                onNavigateToNote={onNavigateToNote}
                onNavigateToConversation={onNavigateToConversation}
              />
            </>
          )}
          <AgentResponseView
            content={message.content}
            status={message.error ? 'error' : 'complete'}
            error={message.error}
            toolUses={message.subagentResponses?.length ? undefined : message.toolUse}
            skillUses={message.skillUse}
            onNavigateToNote={onNavigateToNote}
            onNavigateToConversation={onNavigateToConversation}
            headerContent={message.subagentResponses?.length ? undefined : assistantName}
            usage={message.usage}
            incompleteReason={message.incompleteReason}
            partialReasoning={message.partialReasoning}
          />
          {message.id && message.toolUse?.map((tool, toolIndex) => {
            const thread = proposedThread(tool);
            if (thread) {
              return (
                <ThreadProposalCard
                  key={`proposal-${toolIndex}`}
                  conversationId={conversation.id}
                  messageId={message.id!}
                  toolIndex={toolIndex}
                  proposal={thread}
                  decision={tool.proposal}
                />
              );
            }
            const path = proposedPath(tool);
            return path && (
              <ProposalCard
                key={`proposal-${toolIndex}`}
                conversationId={conversation.id}
                messageId={message.id!}
                toolIndex={toolIndex}
                path={path}
                proposed={tool.input!.content as string}
                decision={tool.proposal}
                isPrivateConversation={conversation.private === true}
              />
            );
          })}
        </div>
      );
    });
    console.debug(`[perf] renderedMessages useMemo built (${__msgCount} msgs) in ${(performance.now() - __memoStart).toFixed(1)}ms`);
    return result;
  }, [conversation, getImageUrl, streamingContent, assistantName]);

  // Time from sidebar click to DOM commit (pre-paint) and to first paint
  useLayoutEffect(() => {
    if (!conversation) return;
    const stamp = (window as { __chatClickAt?: { id: string; t: number } }).__chatClickAt;
    if (stamp && stamp.id === conversation.id) {
      const commitMs = performance.now() - stamp.t;
      console.debug(`[perf] click→commit ${commitMs.toFixed(1)}ms (${conversation.messages.length} msgs)`);
      requestAnimationFrame(() => {
        const paintMs = performance.now() - stamp.t;
        console.debug(`[perf] click→paint  ${paintMs.toFixed(1)}ms`);
        delete (window as { __chatClickAt?: { id: string; t: number } }).__chatClickAt;
      });
    }
  }, [conversation?.id]);

  useImperativeHandle(ref, () => ({
    focusInput: () => {
      chatInputRef.current?.focus();
    },
    setInputText: (text: string) => {
      chatInputRef.current?.setText(text);
    },
  }));

  // Scroll to bottom when switching conversations (unless scrollToMessageId is set)
  useEffect(() => {
    // Skip if we have a pending scroll target - let the scroll-to-message effect handle it
    if (scrollToMessageId) return;

    // Start each conversation at the bottom, following. Later layout growth
    // (images, code blocks) is followed by useAutoScroll.
    if (conversation && conversation.messages.length > 0) {
      setShouldAutoScroll(true);
    }
  }, [conversation?.id, scrollToMessageId]);

  // Scroll to specific message when scrollToMessageId is set (from provenance links)
  useScrollToMessage({
    containerRef: messagesContainerRef,
    messageId: scrollToMessageId,
    onScrollComplete,
  });

  useEffect(() => {
    if (conversation && conversation.messages.length === 0 && !typingElsewhere()) {
      chatInputRef.current?.focus();
    }
  }, [conversation?.id]);

  // Stop means "hold on": anything queued goes back to the composer to edit or
  // send, instead of going out as the next turn.
  const handleStop = useCallback(() => {
    const queued = drainQueue();
    if (queued.length > 0) {
      chatInputRef.current?.prependText(queued.map(m => m.content).join('\n\n'));
      const attachments = queued.flatMap(m => m.pendingAttachments);
      if (attachments.length > 0) chatInputRef.current?.addAttachments(attachments);
    }
    stopStreaming();
  }, [drainQueue, stopStreaming]);

  const handleDragEnter = (e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    dragCounterRef.current++;
    if (e.dataTransfer.types.includes('Files')) {
      setIsDragging(true);
    }
  };

  const handleDragLeave = (e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    dragCounterRef.current--;
    if (dragCounterRef.current === 0) {
      setIsDragging(false);
    }
  };

  const handleDragOver = (e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
  };

  const handleDrop = async (e: React.DragEvent) => {
    e.preventDefault();
    e.stopPropagation();
    dragCounterRef.current = 0;
    setIsDragging(false);

    const files = e.dataTransfer.files;
    if (!files || files.length === 0) return;

    const attachments = await toPendingAttachments(Array.from(files));
    if (attachments.length > 0) {
      chatInputRef.current?.addAttachments(attachments);
    }
  };

  const processAndSend = useCallback(async (message: string, pendingAttachments: PendingAttachment[]) => {
    if (!conversation) return;

    // Capture the conversation ID at submission time - user may navigate away during streaming
    const submittedConversationId = conversation.id;
    setSettlingIds(prev => new Set(prev).add(submittedConversationId));
    try {
      // Save attachments to the vault. Persisting can take seconds and no
      // model request has started yet, so show a distinct "Preparing attachments…"
      // state immediately — without it the cleared composer looks like the send
      // was ignored. It hands off to the streaming state once saves finish.
      const attachments: Attachment[] = [];
      if (pendingAttachments.length > 0) {
        setIsPreparingAttachments(true);
        try {
          for (const pending of pendingAttachments) {
            const attachment = await onSaveAttachment(conversation.id, pending.data, pending.mimeType, pending.name);
            attachments.push(attachment);
            if (pending.preview) URL.revokeObjectURL(pending.preview);
          }
        } catch (error) {
          setIsPreparingAttachments(false);
          console.error('[ChatInterface] Failed to save attachments:', error);
          return;
        }
      }

      setShouldAutoScroll(true);

      // Start streaming and get AbortController. Batched with the preparing
      // reset so the indicator swaps for the streaming state in one render.
      const abortController = startStreaming();
      setIsPreparingAttachments(false);
      if (!abortController) return;

      // Helper to check if user is still viewing this conversation
      const checkIfStillViewing = () => {
        return currentConversationIdRef.current === submittedConversationId;
      };

      try {
        await onSendMessage(message, attachments, (chunk) => {
          updateContent(chunk);
        }, abortController.signal);
        completeStreaming(checkIfStillViewing());
      } catch (error) {
        completeStreaming(checkIfStillViewing());
        // Don't rethrow if it was an abort
        if (error instanceof Error && error.name === 'AbortError') {
          return;
        }
        throw error;
      }
    } finally {
      setSettlingIds(prev => {
        const next = new Set(prev);
        next.delete(submittedConversationId);
        return next;
      });
    }
  }, [conversation, onSaveAttachment, onSendMessage, startStreaming, updateContent, completeStreaming]);

  const handleFormSubmit = useCallback((message: string, pendingAttachments: PendingAttachment[]): boolean => {
    // Mobile intentionally renders the conversation shell during restoration.
    // Rejecting here keeps the composer intact until App reconstructs a missing
    // unsaved draft; previously this silent return happened after the text was
    // already cleared.
    if (!conversation) return false;

    // Queue during preparation too — attachment saves haven't started the
    // stream yet, and a second concurrent processAndSend would race it.
    if (isStreaming || isPreparingAttachments || isSettling) {
      enqueue({
        id: generateMessageId(),
        content: message,
        pendingAttachments,
      });
      return true;
    }

    void processAndSend(message, pendingAttachments);
    return true;
  }, [conversation, isStreaming, isPreparingAttachments, isSettling, enqueue, processAndSend]);

  // Process queued messages when streaming completes. Everything queued during
  // the turn is folded into a single follow-up send (content joined by blank
  // lines, images concatenated) so N queued messages produce one reply, not N.
  useEffect(() => {
    if (isStreaming || isPreparingAttachments || isSettling || queue.length === 0) return;
    const drained = drainQueue();
    if (drained.length === 0) return;
    const combinedContent = drained.map(m => m.content).join('\n\n');
    const combinedAttachments = drained.flatMap(m => m.pendingAttachments);
    processAndSend(combinedContent, combinedAttachments);
  }, [isStreaming, isPreparingAttachments, isSettling, queue.length, drainQueue, processAndSend]);

  // Global Escape key handler for stopping streaming
  useGlobalEscape(handleStop, isStreaming);

  // Load image URLs for displaying in messages. Cancel stale async loads and
  // replace (rather than merge) the cache when the conversation changes so an
  // old conversation's base64 strings are eligible for GC immediately.
  useEffect(() => {
    const conversationId = conversation?.id ?? null;
    let cancelled = false;

    if (imageState.conversationId !== conversationId) {
      setImageState({ conversationId, urls: {} });
    }
    if (!conversation) return () => { cancelled = true; };

    const existingUrls = imageState.conversationId === conversationId
      ? imageState.urls
      : {};

    const loadImages = async () => {
      const attachments = conversation.messages
        .flatMap(m => m.attachments || [])
        .filter(a => a.type === 'image');

      const newUrls: Record<string, string> = {};
      for (const attachment of attachments) {
        if (cancelled) return;
        if (!existingUrls[attachment.path]) {
          try {
            const { base64, mimeType } = await loadImageAsBase64(attachment.path);
            if (cancelled) return;
            newUrls[attachment.path] = `data:${mimeType};base64,${base64}`;
          } catch (e) {
            console.error('Failed to load image:', attachment.path, e);
          }
        }
      }

      if (!cancelled && Object.keys(newUrls).length > 0) {
        setImageState(prev => prev.conversationId === conversationId
          ? { conversationId, urls: { ...prev.urls, ...newUrls } }
          : { conversationId, urls: newUrls }
        );
      }
    };

    loadImages();
    return () => { cancelled = true; };
    // imageState intentionally omitted: loading new URLs must not retrigger the
    // effect; conversation/message changes provide the refresh boundary.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [conversation?.id, conversation?.messages, loadImageAsBase64]);

  if (!hasProvider) {
    return (
      <div className="chat-interface">
        <div className="no-provider">
          <h2>No Provider Configured</h2>
          <p>Open Settings to configure an AI provider.</p>
        </div>
      </div>
    );
  }

  if (!conversation) {
    // On mobile, show full interface with input form for new conversations
    if (showBackButton) {
      return (
        <div
          className={`chat-interface ${isDragging ? 'drag-over' : ''} has-header`}
          onDragEnter={handleDragEnter}
          onDragLeave={handleDragLeave}
          onDragOver={handleDragOver}
          onDrop={handleDrop}
        >
          <ItemHeader
            title="New conversation"
            onBack={handleBack}
            canGoBack={showBackButton}
          />
          <div className="messages-container" ref={messagesContainerRef}>
            <div className="welcome-message">
              <h2>Start a conversation</h2>
              <p>Ask anything. Conversations are saved in your vault.</p>
            </div>
          </div>
          <ChatInputForm
            ref={chatInputRef}
            onSubmit={handleFormSubmit}
            onStop={handleStop}
            isStreaming={isStreaming}
            model={chooseDefaultModel(defaultModel, favoriteModels, availableModels) || ''}
            onModelChange={onModelChange}
            availableModels={availableModels}
            favoriteModels={favoriteModels}
            defaultModel={defaultModel}
            onToggleFavorite={onToggleFavorite}
            onSetDefault={onSetDefault}
            sonioxApiKey={sonioxApiKey}
          />
        </div>
      );
    }
    // Desktop creates a transient draft from App when no item is selected.
    return null;
  }

  return (
    <div
      className={`chat-interface ${isDragging ? 'drag-over' : ''} has-header`}
      onDragEnter={handleDragEnter}
      onDragLeave={handleDragLeave}
      onDragOver={handleDragOver}
      onDrop={handleDrop}
    >
      <ItemHeader
        title={conversation?.title || 'New conversation'}
        subtitle={threadSubtitle}
        onBack={handleBack}
        canGoBack={showBackButton}
      >
        {conversation && conversation.messages.length > 0 && (
          <>
            <ThreadCostChip conversation={conversation} />
            <ContextUsageChip
              conversation={conversation}
              availableModels={availableModels}
              compaction={compaction}
            />
          </>
        )}
      </ItemHeader>
      <div className="messages-container" ref={messagesContainerRef} {...scrollProps}>
        {conversation.messagesLoaded === false ? (
          <div className="loading-conversation">
            <div className="thinking-indicator"><span></span><span></span><span></span></div>
          </div>
        ) : conversation.messages.length === 0 && !showStreamingMessage && (
          <div className="welcome-message">
            <h2>Start a conversation</h2>
            <p>Ask anything. Conversations are saved in your vault.</p>
          </div>
        )}

        {conversation.messages.length > 0 && (
          <div className="model-info">
            <span className="model-provider">{providerLabel(undefined, conversation.model)}</span>
            <span className="model-separator">·</span>
            <span className="model-name" title={conversation.model}>{modelDisplayName(conversation.model, availableModels)}</span>
            {conversation.workspace?.repo && (
              <>
                <span className="model-separator">·</span>
                <span className="model-repo">{conversation.workspace.repo}</span>
              </>
            )}
            {totalCost !== undefined && (
              <>
                <span className="model-separator">·</span>
                <span className="model-cost">${totalCost < 0.01 ? totalCost.toFixed(4) : totalCost.toFixed(2)}</span>
              </>
            )}
          </div>
        )}

        {renderedMessages}

        {showStreamingMessage && (
          <>
            {preSubagentContent != null ? (
              <>
                {preSubagentContent.trim() && (
                  <AgentResponseView
                    content={preSubagentContent}
                    status="complete"
                    toolUses={streamingToolUse}
                    headerContent={assistantName}
                    onNavigateToNote={onNavigateToNote}
                    onNavigateToConversation={onNavigateToConversation}
                  />
                )}
                {activeSubagents && activeSubagents.size > 0 && (
                  <SubagentResponsesView
                    activeSubagents={activeSubagents}
                    onNavigateToNote={onNavigateToNote}
                    onNavigateToConversation={onNavigateToConversation}
                  />
                )}
                <AgentResponseView
                  content={streamingContent || ''}
                  status={isStreaming ? 'streaming' : 'complete'}
                  thinking={streamingThinking}
                  thinkingStartedAt={thinkingStartedAt}
                  thinkingElapsedMs={thinkingElapsedMs}
                  thinkingDurationMs={thinkingDurationMs}
                  headerContent={assistantName}
                  onNavigateToNote={onNavigateToNote}
                  onNavigateToConversation={onNavigateToConversation}
                />
              </>
            ) : (
              <>
                <AgentResponseView
                  content={streamingContent || ''}
                  status={isStreaming ? 'streaming' : 'complete'}
                  thinking={streamingThinking}
                  thinkingStartedAt={thinkingStartedAt}
                  thinkingElapsedMs={thinkingElapsedMs}
                  thinkingDurationMs={thinkingDurationMs}
                  toolUses={streamingToolUse}
                  headerContent={assistantName}
                  onNavigateToNote={onNavigateToNote}
                  onNavigateToConversation={onNavigateToConversation}
                />
                {activeSubagents && activeSubagents.size > 0 && (
                  <SubagentResponsesView
                    activeSubagents={activeSubagents}
                    onNavigateToNote={onNavigateToNote}
                    onNavigateToConversation={onNavigateToConversation}
                  />
                )}
              </>
            )}
          </>
        )}

        {isPreparingAttachments && !showStreamingMessage && (
          <div className="preparing-images-indicator" role="status">
            <span className="thinking-indicator"><span></span><span></span><span></span></span>
            Preparing attachments…
          </div>
        )}

        <div ref={messagesEndRef} />
      </div>

      <QueuedMessagesList queue={queue} onRemove={removeQueued} />

      <ChatInputForm
        ref={chatInputRef}
        onSubmit={handleFormSubmit}
        onStop={handleStop}
        isStreaming={isStreaming}
        model={conversation?.model || ''}
        onModelChange={onModelChange}
        effort={conversation?.effort}
        onEffortChange={onEffortChange}
        availableModels={pickerModels}
        placeholder={vm ? 'Reply to the agent…' : undefined}
        favoriteModels={favoriteModels}
        defaultModel={defaultModel}
        defaultEffort={defaultEffort}
        onToggleFavorite={onToggleFavorite}
        onSetDefault={onSetDefault}
        sonioxApiKey={sonioxApiKey}
        draftKey={conversation?.id ?? null}
      />
    </div>
  );
});
