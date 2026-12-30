<!-- Title bar of a page: name, then its short text (with "Learn more") as long as that fits on the line, otherwise
     the same text behind a question mark; page-wide actions on the right, a line below. Always one line high unless
     the actions themselves need more. Stays in place, only the content below it scrolls. Filters and paging of a list belong below the
     bar. Actions: d2-btn sm, the one main action primary (docs/DESIGN2.md §2). -->
<script lang="ts">
  import type { Snippet } from 'svelte'
  import { t } from '../../lib/i18n'
  import { docsUrl } from '../../lib/docs-url'
  import Icon from './Icon.svelte'
  import NewTab from './NewTab.svelte'
  import { fitsBeside, isShort } from '../lib/page-bar-fit'
  let {
    title,
    subtitle = undefined,
    info = undefined,
    infoLink = undefined,
    loading = false,
    extra = undefined,
    children = undefined,
  }: {
    title: string
    subtitle?: string
    /** Text about the page (HTML from the language file). Shown like `subtitle`, which is plain text. */
    info?: string
    infoLink?: string
    loading?: boolean
    /** next to the name, e.g. a switch between two lists */
    extra?: Snippet
    children?: Snippet
  } = $props()

  const uid = $props.id()
  let bar = $state<HTMLElement>()
  let note = $state<HTMLElement>()
  let roomy = $state(false)
  const inline = $derived(roomy && isShort(info ?? subtitle ?? ''))

  // Is there room for the text? It stays in the page (invisible, without size) so that it can be measured.
  $effect(() => {
    const el = bar
    if (!el || !note) return
    const text = note
    const others = () => [...el.children].filter((c): c is HTMLElement => c instanceof HTMLElement && !('note' in c.dataset))
    const measure = () => {
      const cs = getComputedStyle(el)
      const width = el.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight)
      roomy = fitsBeside(width, text.offsetWidth, others().map((c) => c.offsetWidth), parseFloat(cs.columnGap) || 0)
      if (inline) open = false
    }
    const sizes = new ResizeObserver(measure)
    const watch = () => {
      sizes.disconnect()
      for (const x of [el, text, ...others()]) sizes.observe(x)
    }
    // actions or the loading sign come and go
    const parts = new MutationObserver(watch)
    parts.observe(el, { childList: true })
    watch()
    return () => {
      sizes.disconnect()
      parts.disconnect()
    }
  })
  let open = $state(false)
  let help = $state<HTMLElement>()
  let trigger = $state<HTMLButtonElement>()
  // other page in the same bar
  $effect(() => {
    void title
    open = false
  })
  $effect(() => {
    if (!open) return
    const down = (e: PointerEvent) => {
      if (!help?.contains(e.target as Node)) open = false
    }
    document.addEventListener('pointerdown', down, true)
    return () => document.removeEventListener('pointerdown', down, true)
  })
  function onkeydown(e: KeyboardEvent) {
    if (e.key !== 'Escape' || !open) return
    e.preventDefault()
    e.stopPropagation()
    open = false
    trigger?.focus()
  }
</script>

{#snippet more()}
  {#if infoLink}<a href={docsUrl(infoLink)} target="_blank" rel="noopener noreferrer">{t('common.read_more')}<NewTab /></a>{/if}
{/snippet}
{#snippet words()}{#if info}{@html info}{:else}{subtitle}{/if}{/snippet}

<header class="d2-pane-head d2-pagebar" bind:this={bar}>
  <h1>{title}</h1>
  {#if info || subtitle}
    <div class="sub" class:off={!inline} aria-hidden={!inline} data-note><span bind:this={note}>{@render words()} {@render more()}</span></div>
    {#if !inline}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <span class="help" data-note bind:this={help} {onkeydown}>
        <button type="button" class="d2-btn ghost sm icon" bind:this={trigger} title={t('common.whats')} aria-label={t('common.whats')} aria-expanded={open} aria-controls={open ? `${uid}-help` : undefined} onclick={() => (open = !open)}><Icon name="question-circle" /></button>
        {#if open}
          <div class="pop" id="{uid}-help" role="note">
            <p>{@render words()}</p>
            {@render more()}
          </div>
        {/if}
      </span>
    {/if}
  {/if}
  {@render extra?.()}
  {#if loading}<span class="spin" role="status"><span class="d2-sr">{t('common.loading')}</span></span>{/if}
  {#if children}<div class="acts">{@render children()}</div>{/if}
</header>

<style>
  .d2-pagebar {
    position: relative;
    z-index: 5; /* help and menus above the content */
    flex-wrap: wrap;
    background: var(--d2-surface);
  }
  h1 {
    min-width: 0;
  }
  .help {
    position: relative;
    display: inline-flex;
    margin-left: calc(-1 * var(--d2-s1));
    color: var(--d2-text-3);
  }
  .help .d2-btn {
    color: inherit;
  }
  .pop {
    position: absolute;
    top: calc(100% + 6px);
    left: 0;
    z-index: 40;
    width: min(340px, 70vw);
    padding: var(--d2-s3);
    border: 1px solid var(--d2-border);
    border-radius: var(--d2-r2);
    background: var(--d2-surface);
    box-shadow: var(--d2-shadow-2);
    color: var(--d2-text);
    font-size: var(--d2-fs-sm);
  }
  .pop a {
    display: inline-block;
    margin-top: var(--d2-s2);
  }
  .sub {
    flex: none;
    color: var(--d2-text-3);
    font-size: var(--d2-fs-sm);
    white-space: nowrap;
  }
  .sub a:hover {
    color: var(--d2-text);
  }
  .sub span {
    display: inline-block;
  }
  .sub a {
    margin-left: var(--d2-s1);
    color: inherit;
  }
  /* only there to be measured */
  .sub.off {
    position: absolute;
    width: 0;
    height: 0;
    overflow: hidden;
    visibility: hidden;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--d2-s2);
    margin-left: auto;
  }
  .spin {
    width: 14px;
    height: 14px;
    flex: none;
    border: 2px solid var(--d2-border);
    border-top-color: var(--d2-accent);
    border-radius: 50%;
    animation: spin 0.9s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
</style>
