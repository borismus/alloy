import type { Conversation, ModelInfo } from '../types';

/** What the VM badge means, for its hover hint. */
export const VM_THREAD_HINT = 'VM thread: an agent at work in a VM of its own, which sees only its task’s files';

/** A VM thread: an agent working in a VM of its own (alloy-server/src/workspace). */
export function isVmThread(conversation: Pick<Conversation, 'workspace'> | null | undefined): boolean {
  return !!conversation?.workspace;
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
