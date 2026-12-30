// The find box of one open document: shared by the box (FindBar), the preview (searches the PDF pages) and the document view.
export class DocFind {
  open = $state(false)
  /** taken over from the search of the list: only shown when something was found, does not take the focus */
  auto = $state(false)
  text = $state('')
  /** single words of the list search; what is typed here is looked for as it stands */
  words = $state.raw<string[]>([])
  /** matches in the PDF pages; null = not known (yet) */
  total = $state<number | null>(null)
  current = $state(0)
  /** set by the preview while it can search */
  move = $state.raw<((back: boolean) => void) | null>(null)

  terms = $derived(!this.open ? [] : this.auto ? this.words : this.text.trim() ? [this.text.trim()] : [])

  carry(words: string[]) {
    if (this.open && !this.auto) return
    this.words = words
    this.text = words.join(' ')
    this.auto = this.open = words.length > 0
  }
  type(text: string) {
    this.text = text
    this.auto = false
  }
  /** Opened by the user: with what was last looked for */
  show() {
    if (this.open) return
    this.open = true
    this.auto = false
  }
  close() {
    this.open = this.auto = false
  }
}
