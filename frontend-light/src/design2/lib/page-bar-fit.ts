// When the title bar of a page (components/PageBar.svelte) shows its text next to the name instead of behind a
// question mark.

/** Longest text (without HTML tags) that still reads as a subtitle; more than that is help */
export const MAX_CHARS = 120

/** Smallest distance between the text and the actions */
const AIR = 16

export const isShort = (html: string) => html.replace(/<[^>]*>/g, '').trim().length <= MAX_CHARS

/** Does a text of this width fit on one line with the other parts of the bar (name, switch, actions)? */
export function fitsBeside(width: number, text: number, others: number[], gap: number): boolean {
  // not laid out yet, or empty
  if (width <= 0 || text <= 0) return false
  return text + others.reduce((sum, w) => sum + w + gap, 0) + AIR <= width
}
