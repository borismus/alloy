import type { Conversation, ModelInfo } from '../types';

/** What the VM badge means, for its hover hint. */
export const VM_THREAD_HINT = 'VM thread: an agent at work in a VM of its own, which sees only its task’s files';

/** A VM thread: an agent working in a VM of its own (alloy-server/src/workspace). */
export function isVmThread(conversation: Pick<Conversation, 'workspace'> | null | undefined): boolean {
  return !!conversation?.workspace;
}

/** The line alloy-server/src/threads.rs (RECAST_NOTICE) adds where a chat
 * became the VM thread its first reply started; the brief follows it. */
export const RECAST_NOTICE = 'Moved to a VM thread.';

/** Which message is a VM thread's brief: its first, or, in a chat that
 * became one, the one after the move. -1 when it isn't a VM thread. */
export function briefIndex(conversation: Pick<Conversation, 'workspace' | 'messages'> | null | undefined): number {
  if (!conversation || !isVmThread(conversation)) return -1;
  const moved = conversation.messages.findIndex(m => m.role === 'log' && m.content === RECAST_NOTICE);
  return moved >= 0 ? moved + 1 : 0;
}

/** The link back to the parent that alloy-server/src/threads.rs ends a brief with. */
const PARENT_FOOTER = /\n*---\nStarted as a thread from \[\[[^\]\n]+\]\]\.\s*$/;

/** A thread's brief without its link back to the parent, which the thread shows above it. */
export function briefText(content: string): string {
  return content.replace(PARENT_FOOTER, '');
}

/** The models a VM thread can continue on: its agent's own, those of its model's provider. */
export function agentModels(model: string, available: ModelInfo[]): ModelInfo[] {
  const provider = model.split('/')[0];
  return available.filter(m => m.key.split('/')[0] === provider);
}
