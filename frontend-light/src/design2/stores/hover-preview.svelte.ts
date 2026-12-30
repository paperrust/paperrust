// Preview of a document while the mouse rests on its small picture (list and table).
import type { Document } from '../../api/v1'

const DELAY = 350

class HoverPreview {
  doc = $state<Document | null>(null)
  /** right edge and middle of the picture */
  at = $state({ x: 0, y: 0 })
  private timer: ReturnType<typeof setTimeout> | undefined

  /** Attributes for the picture */
  on = (doc: Document) => ({
    onpointerenter: (e: PointerEvent) => {
      if (e.pointerType !== 'mouse') return
      const r = (e.currentTarget as HTMLElement).getBoundingClientRect()
      clearTimeout(this.timer)
      this.timer = setTimeout(() => {
        this.at = { x: r.right, y: r.top + r.height / 2 }
        this.doc = doc
      }, DELAY)
    },
    onpointerleave: () => this.close(),
  })

  close() {
    clearTimeout(this.timer)
    this.doc = null
  }
}

export const hoverPreview = new HoverPreview()
