// Title bar of a page in the PaperRust design (design2/components/PageBar.svelte). The classic components bring their
// title and actions in a PageHeader inside their scrolling content. Where a host of the PaperRust design provides a
// slot (context PAGE_BAR), PageHeader hands both over and the host shows them in its fixed bar. Without a slot
// (classic interface) PageHeader renders as before.
import type { Snippet } from 'svelte'

export interface PageBarContent {
  readonly title: string
  readonly subTitle?: string
  /** Help text behind the question mark (HTML from the language file) */
  readonly info?: string
  readonly infoLink?: string
  readonly loading?: boolean
  /** Actions of the page */
  readonly children?: Snippet
}

export const PAGE_BAR = Symbol('page-bar')

export class PageBarSlot {
  content = $state.raw<PageBarContent | null>(null)
  /** Who filled it last. Not reactive on purpose: when an effect is torn down, Svelte still returns the previous value
   *  of a changed state, so comparing `content` there would remove the entry of the next page. */
  #owner: PageBarContent | null = null

  /** Fill the slot; return = empty it again (unless the next page has already filled it) */
  fill(c: PageBarContent): () => void {
    this.#owner = this.content = c
    return () => {
      if (this.#owner === c) this.#owner = this.content = null
    }
  }
}
