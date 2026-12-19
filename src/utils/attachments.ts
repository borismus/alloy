import type { ModelInfo, PendingAttachment } from '../types';

export const PDF_MIME = 'application/pdf';
export const MARKDOWN_MIME = 'text/markdown';

const IMAGE_MIMES = ['image/png', 'image/jpeg', 'image/webp'];

/** Textual types the browser may report that are not under text/. */
const TEXT_APPLICATION_MIMES = [
  'application/json',
  'application/x-ndjson',
  'application/xml',
  'application/yaml',
  'application/x-yaml',
  'application/toml',
  'application/sql',
  'application/javascript',
  'application/x-sh',
];

// Plain-text files whose browser/OS type is often empty or generic. Their
// contents are inlined into the message, so any model can read them.
const TEXT_EXTENSIONS = [
  'txt', 'text', 'log', 'csv', 'tsv', 'json', 'jsonl', 'ndjson', 'yaml', 'yml',
  'toml', 'ini', 'cfg', 'conf', 'env', 'xml', 'html', 'htm', 'css', 'scss', 'svg',
  'sql', 'sh', 'bash', 'zsh', 'py', 'rb', 'js', 'mjs', 'cjs', 'ts', 'tsx', 'jsx',
  'rs', 'go', 'java', 'kt', 'swift', 'c', 'h', 'cpp', 'hpp', 'cs', 'php', 'lua',
  'r', 'tex', 'bib', 'srt', 'vtt', 'ics', 'vcf', 'org', 'rst', 'adoc',
];

// Fallback when the browser/OS reports an empty or generic MIME type (common
// for .md, and for drag-and-drop from some apps).
const MIME_BY_EXTENSION: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  webp: 'image/webp',
  pdf: PDF_MIME,
  md: MARKDOWN_MIME,
  markdown: MARKDOWN_MIME,
  csv: 'text/csv',
  tsv: 'text/tab-separated-values',
  json: 'application/json',
  ...Object.fromEntries(
    TEXT_EXTENSIONS.filter(ext => !['csv', 'tsv', 'json'].includes(ext)).map(ext => [ext, 'text/plain']),
  ),
};

/** `accept` attribute for the composer's file picker. */
export const ATTACHMENT_ACCEPT = [
  ...IMAGE_MIMES,
  PDF_MIME,
  'text/*',
  ...TEXT_APPLICATION_MIMES,
  ...Object.keys(MIME_BY_EXTENSION).map(ext => `.${ext}`),
].join(',');

/**
 * A text attachment: its contents go into the message as text (never for
 * PDFs or images, which are sent as files to models that read them).
 */
export function isTextMime(mimeType: string): boolean {
  return mimeType.startsWith('text/') || TEXT_APPLICATION_MIMES.includes(mimeType);
}

/** Normalized MIME type for a supported attachment, or null if unsupported. */
export function attachmentMimeType(file: { type: string; name: string }): string | null {
  if (IMAGE_MIMES.includes(file.type) || file.type === PDF_MIME || isTextMime(file.type)) {
    return file.type;
  }
  const ext = file.name.split('.').pop()?.toLowerCase() ?? '';
  return MIME_BY_EXTENSION[ext] ?? null;
}

export function isImageMime(mimeType: string): boolean {
  return mimeType.startsWith('image/');
}

/**
 * Can this model take an attachment of this type? Images are supported unless
 * the backend says otherwise; PDFs only where the model reads them natively
 * (Alloy never extracts PDF text); text files are inlined, so always.
 */
export function modelAcceptsAttachment(model: ModelInfo | undefined, mimeType: string): boolean {
  if (isImageMime(mimeType)) return model?.supportsImages !== false;
  if (mimeType === PDF_MIME) return model?.supportsPdfs === true;
  return true;
}

/** A PDF over the model's known delivery limit, which the server will refuse. */
export function pdfTooLarge(model: ModelInfo | undefined, attachment: PendingAttachment): boolean {
  return attachment.mimeType === PDF_MIME
    && model?.maxPdfBytes !== undefined
    && attachment.data.length > model.maxPdfBytes;
}

export function formatMegabytes(bytes: number): string {
  return `${(bytes / 1e6).toFixed(1).replace(/\.0$/, '')} MB`;
}

/** Read picked, pasted, or dropped files into pending attachments, skipping unsupported types. */
export async function toPendingAttachments(files: File[]): Promise<PendingAttachment[]> {
  const out: PendingAttachment[] = [];
  for (const file of files) {
    const mimeType = attachmentMimeType(file);
    if (!mimeType) continue;
    const data = new Uint8Array(await file.arrayBuffer());
    const preview = isImageMime(mimeType) ? URL.createObjectURL(file) : undefined;
    out.push({ data, mimeType, name: file.name, preview });
  }
  return out;
}
