/** Shared text and geometry for the waiting badge. No clock reads. */
export function formatWaitingDuration(ms: number): string {
  const s = Math.max(0, Math.floor((ms || 0) / 1000));
  if (s < 10) return 'now';
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

export const WAITING_WORD = 'NEEDS YOU';
export const WAITING_WORD_FONT = '600 10px "Instrument Sans", system-ui, sans-serif';
export const WAITING_TIME_FONT = '600 12px "Instrument Sans", system-ui, sans-serif';
export const WAITING_WORD_SPACING = 1.1;
export const WAITING_LABEL_HEIGHT = 22;
export const WAITING_LABEL_GAP = 8;

export type WaitingTextMeasure = (text: string, font: string, spacing: number) => number;

export function waitingLabelMetrics(time: string, measure?: WaitingTextMeasure) {
  // Reserve a full em per character plus tracking when no canvas is available.
  // Rendering supplies actual measurements before collision placement.
  const wordW = measure?.(WAITING_WORD, WAITING_WORD_FONT, WAITING_WORD_SPACING)
    ?? WAITING_WORD.length * (10 + WAITING_WORD_SPACING);
  const timeW = measure?.(time, WAITING_TIME_FONT, 0) ?? time.length * 12;
  return { wordW, timeW, width: Math.ceil(9 * 2 + 3 + wordW + WAITING_LABEL_GAP + timeW) };
}
