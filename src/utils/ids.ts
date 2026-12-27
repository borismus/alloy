/** Generate a short unique message ID for provenance tracking */
export const generateMessageId = () => `msg-${Math.random().toString(16).slice(2, 6)}`;

/**
 * A conversation id, `YYYY-MM-DD-HHMM-hash`, from local date and time, as the
 * server's thread ids are. The date once came from UTC and the time from the
 * local clock, so an evening conversation got the next day's date.
 */
export function newConversationId(now: Date = new Date()): string {
  const pad = (n: number) => String(n).padStart(2, '0');
  const date = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
  const time = `${pad(now.getHours())}${pad(now.getMinutes())}`;
  const hash = Math.random().toString(16).slice(2, 6);
  return `${date}-${time}-${hash}`;
}
