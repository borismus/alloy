import type { Conversation, Message, ModelInfo } from '../types';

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

const OUTPUT_LINK = /vault:outputs\/([^/\s<>()]+)\//g;

/**
 * The vault folder a VM thread hands its files back in (`outputs/<task>`),
 * from the file links in its replies; undefined until it has handed any back.
 */
export function outputsFolder(messages: Message[]): string | undefined {
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (message.role !== 'assistant') continue;
    const links = [...message.content.matchAll(OUTPUT_LINK)];
    if (links.length === 0) continue;
    let folder = links[links.length - 1][1];
    try { folder = decodeURIComponent(folder); } catch { /* keep it as written */ }
    return `outputs/${folder}`;
  }
  return undefined;
}

/** The models a VM thread can continue on: its agent's own, those of its model's provider. */
export function agentModels(model: string, available: ModelInfo[]): ModelInfo[] {
  const provider = model.split('/')[0];
  return available.filter(m => m.key.split('/')[0] === provider);
}
