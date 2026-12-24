import { getApiBase } from './api/apiBase';

/** The URL that serves a vault file as itself, locked down (see `routes::vault_files`). */
export function vaultRawUrl(path: string): string {
  const encoded = path.split('/').filter(Boolean).map(encodeURIComponent).join('/');
  return `${getApiBase()}/api/vault/raw/${encoded}`;
}

/** Where a page's saved data lives: `.<name>.storage.json` beside it. */
export function storagePath(page: string): string {
  const at = page.lastIndexOf('/');
  return `${page.slice(0, at + 1)}.${page.slice(at + 1)}.storage.json`;
}

/** The most page data kept, as the server reads it. */
export const STORAGE_LIMIT = 1024 * 1024;

/** A page's posted storage, if it's a plain object of strings within the limit, as JSON. */
export function storageJson(data: unknown): string | null {
  if (!data || typeof data !== 'object' || Array.isArray(data)) return null;
  const entries = Object.entries(data as Record<string, unknown>);
  if (!entries.every(([, v]) => typeof v === 'string')) return null;
  const json = JSON.stringify(Object.fromEntries(entries));
  return json.length <= STORAGE_LIMIT ? json : null;
}

export type FileKind = 'page' | 'markdown' | 'image' | 'audio' | 'video' | 'text' | 'other';

export function fileKind(path: string): FileKind {
  const ext = path.split('.').pop()?.toLowerCase() ?? '';
  if (ext === 'html' || ext === 'htm') return 'page';
  if (ext === 'md' || ext === 'markdown') return 'markdown';
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'ico'].includes(ext)) return 'image';
  if (['mp3', 'wav'].includes(ext)) return 'audio';
  if (['mp4', 'webm'].includes(ext)) return 'video';
  if (['txt', 'log', 'json', 'csv', 'yaml', 'yml', 'toml', 'js', 'mjs', 'ts', 'tsx', 'css', 'py', 'rs', 'sh'].includes(ext)) return 'text';
  return 'other';
}

/** Whether the Files view lists an entry: hidden files, and config.yaml with its keys, aren't. */
export function isListed(dir: string, name: string): boolean {
  return !name.startsWith('.') && !(dir === '' && name === 'config.yaml');
}
