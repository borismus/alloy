import { readDir } from '@tauri-apps/plugin-fs';
import { getApiBase } from './api/apiBase';
import { getAuthHeadersForApi } from './server-streaming';
import type { OutputInfo } from '../types';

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

/** `2026-12-23-2151-901e-seattle-date-night-map`: a conversation's file stem, as a VM thread's folder is named. */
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

/** The folder a VM thread hands its files back in: `outputs/<task>` for anything inside it. */
export function outputFolderOf(path: string): string {
  const parts = path.split('/').filter(Boolean);
  if (parts[0] === 'outputs' && parts.length >= 2) return `outputs/${parts[1]}`;
  return parts.slice(0, -1).join('/');
}

/** How deep `listFiles` looks: as deep as a VM thread's files line does. */
const LIST_DEPTH = 4;

/**
 * Every file in a vault folder, as paths within it, sorted, without hidden
 * files (a page's saved data among them) or links.
 */
export async function listFiles(folder: string): Promise<string[]> {
  const found: string[] = [];
  const walk = async (dir: string, depth: number) => {
    const entries = await readDir(`/${folder}${dir ? `/${dir}` : ''}`);
    for (const e of entries) {
      if (!e.name || e.name.startsWith('.') || e.isSymlink) continue;
      const rel = dir ? `${dir}/${e.name}` : e.name;
      if (e.isDirectory) {
        if (depth < LIST_DEPTH) await walk(rel, depth + 1);
      } else {
        found.push(rel);
      }
    }
  };
  await walk('', 0);
  return found.sort((a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' }));
}

/** What a VM thread made, in one file: its page, else its first picture, document or file. */
export function mainFile(files: string[]): string | undefined {
  const top = files.filter(f => !f.includes('/'));
  const pick = (list: string[]) =>
    list.find(f => f.toLowerCase() === 'index.html')
    ?? list.find(f => fileKind(f) === 'page')
    ?? list.find(f => fileKind(f) === 'image')
    ?? list.find(f => fileKind(f) === 'markdown');
  return pick(top) ?? top[0] ?? pick(files) ?? files[0];
}

/** The conversation a folder is named for: its id, then its slug. */
export function threadFor<T extends { id: string }>(name: string, conversations: T[]): T | undefined {
  return conversations.find(c => name === c.id || name.startsWith(`${c.id}-`));
}

/** Every VM thread's results, newest first, in one request. */
export async function loadOutputs(): Promise<OutputInfo[]> {
  const res = await fetch(`${getApiBase()}/api/outputs`, { headers: getAuthHeadersForApi() });
  if (!res.ok) throw new Error(`outputs: ${res.status}`);
  return res.json();
}

/** An output in a word or two: "Web page" when it has one, else its main file and how many more. */
export function describeOutput(files: string[]): string {
  const main = mainFile(files);
  if (!main) return '';
  if (fileKind(main) === 'page' && !main.includes('/')) return 'Web page';
  const more = files.length - 1;
  return more > 0 ? `${main} and ${more} more` : main;
}

/** Whether an output is its page: then its other files only support it. */
export function isPageOutput(files: string[]): boolean {
  const main = mainFile(files);
  return !!main && !main.includes('/') && fileKind(main) === 'page';
}
