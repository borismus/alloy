import type { ToolUse } from '../types';
import { getApiBase, getAuthHeadersForApi } from './server-streaming';

/**
 * A model's write to memory.md or under skills/ is only a proposal: the server
 * writes nothing until the user accepts it (see alloy-server/src/routes/proposal.rs).
 */
export function proposedPath(tool: ToolUse): string | null {
  const isWrite = tool.type === 'write_file' || tool.type.endsWith('__write_file');
  if (!isWrite || tool.isError || typeof tool.input?.content !== 'string') return null;
  const path = typeof tool.input?.path === 'string'
    ? tool.input.path.trim().replace(/^\.\//, '').replace(/\\/g, '/')
    : '';
  if (path !== 'memory.md' && !path.startsWith('skills/')) return null;
  // Only a call whose result says it was proposed. Writes from before
  // proposals existed were applied directly ("Successfully wrote…"), and a
  // no-op call changes nothing; neither should offer Accept. Mirrors
  // proposal_result in alloy-server/src/tools/files.rs.
  return tool.result?.startsWith(`Proposed a change to ${path}.`) ? path : null;
}

export interface ThreadProposal {
  /** A thread on a cloud model, or a VM thread (an agent in a VM). */
  kind: 'thread' | 'workspace';
  title: string;
  brief: string;
  model: string;
  /** A VM thread's GitHub repository (owner/name), if it has one. */
  repo?: string;
}

/**
 * A thread a local conversation's model wants to start on a cloud model. The
 * brief would leave the device, so the server starts nothing until the user
 * approves it (see alloy-server/src/threads.rs). Mirrors proposal_kind in
 * alloy-server/src/vault_writer.rs.
 */
export function proposedThread(tool: ToolUse): ThreadProposal | null {
  // `delegate_coding` is its name in conversations from before 0.6.
  const isWorkspace = ['spawn_vm_thread', 'delegate_coding'].some(name => tool.type === name || tool.type.endsWith(`__${name}`));
  if (isWorkspace) {
    // Every workspace waits for approval. Its model may be left to the
    // default, so the result names it. Mirrors proposed_model in
    // alloy-server/src/workspace/mod.rs.
    const { title, brief, repo } = tool.input ?? {};
    const model = tool.result?.match(/^Proposed a (?:VM thread|coding task) on (\S+?)\.(?: |$)/)?.[1];
    if (tool.isError || !model || typeof brief !== 'string' || !brief.trim()) return null;
    const trimmedRepo = typeof repo === 'string' ? repo.trim() : '';
    return {
      kind: 'workspace',
      title: typeof title === 'string' ? title.trim() : '',
      brief,
      model,
      ...(trimmedRepo ? { repo: trimmedRepo } : {}),
    };
  }
  const isThread = tool.type === 'spawn_thread' || tool.type.endsWith('__spawn_thread');
  const { title, brief, model } = tool.input ?? {};
  if (!isThread || tool.isError || typeof brief !== 'string' || !brief.trim() || typeof model !== 'string') {
    return null;
  }
  // Trimmed as spawn_thread trims it, or a model with a stray space would
  // never match the result that names it, and no card would show.
  const normalized = model.trim();
  if (!tool.result?.startsWith(`Proposed a thread on ${normalized}.`)) return null;
  return { kind: 'thread', title: typeof title === 'string' ? title.trim() : '', brief, model: normalized };
}

/** Accept (write it, or start the thread) or reject a proposal. */
export async function decideProposal(args: {
  conversationId: string;
  messageId: string;
  toolIndex: number;
  accept: boolean;
}): Promise<'accepted' | 'rejected'> {
  const response = await fetch(`${getApiBase()}/api/proposal`, {
    method: 'POST',
    headers: { ...getAuthHeadersForApi(), 'Content-Type': 'application/json' },
    body: JSON.stringify(args),
  });
  const body = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(body.error || `HTTP ${response.status}`);
  return body.decision;
}
