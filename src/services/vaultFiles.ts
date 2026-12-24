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

/** `2026-12-23-2151-901e-seattle-date-night-map`: a conversation's file stem, as a coding task's folder is named. */
const STEM = /^(\d{4})-(\d{2})-(\d{2})-(\d{2})(\d{2})-[0-9a-f]{4}(?:-(.+))?$/;

/** How a vault entry is shown: a conversation's stem as its words and its date, anything else as is. */
export function displayName(name: string, isDirectory: boolean): { title: string; date?: Date } {
  const dot = isDirectory ? -1 : name.lastIndexOf('.');
  const base = dot > 0 ? name.slice(0, dot) : name;
  const match = STEM.exec(base);
  if (!match) return { title: name };
  const [, y, mo, d, h, mi, slug] = match;
  const date = new Date(Number(y), Number(mo) - 1, Number(d), Number(h), Number(mi));
  if (!slug) return { title: name, date };
  const words = slug.replace(/-/g, ' ');
  return { title: words.charAt(0).toUpperCase() + words.slice(1), date };
}

/** Whether an entry is named for a conversation, so newest first is the natural order. */
export function isDated(name: string, isDirectory: boolean): boolean {
  return displayName(name, isDirectory).date !== undefined;
}

/** What kind of file it is, in words: "Web page", "JSON file". */
export function kindLabel(path: string): string {
  const kind = fileKind(path);
  const ext = path.includes('.') ? path.split('.').pop()!.toUpperCase() : '';
  switch (kind) {
    case 'page': return 'Web page';
    case 'markdown': return 'Markdown';
    case 'image': return `${ext} image`;
    case 'audio': return 'Audio';
    case 'video': return 'Video';
    default: return ext ? `${ext} file` : 'File';
  }
}

export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
