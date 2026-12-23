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
  title: string;
  brief: string;
  model: string;
}

/**
 * A thread a local conversation's model wants to start on a cloud model. The
 * brief would leave the device, so the server starts nothing until the user
 * approves it (see alloy-server/src/threads.rs). Mirrors proposal_kind in
 * alloy-server/src/vault_writer.rs.
 */
export function proposedThread(tool: ToolUse): ThreadProposal | null {
  const isThread = tool.type === 'spawn_thread' || tool.type.endsWith('__spawn_thread');
  const { title, brief, model } = tool.input ?? {};
  if (!isThread || tool.isError || typeof brief !== 'string' || !brief.trim() || typeof model !== 'string') {
    return null;
  }
  // Trimmed as spawn_thread trims it, or a model with a stray space would
  // never match the result that names it, and no card would show.
  const normalized = model.trim();
  if (!tool.result?.startsWith(`Proposed a thread on ${normalized}.`)) return null;
  return { title: typeof title === 'string' ? title.trim() : '', brief, model: normalized };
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
