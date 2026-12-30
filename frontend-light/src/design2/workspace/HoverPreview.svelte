<!-- The preview that appears beside the small picture of a document (stores/hover-preview). Only looks, nothing to click:
     it goes as soon as the mouse leaves the picture, a key is pressed or the list is scrolled. -->
<script lang="ts">
  import { hoverPreview } from '../stores/hover-preview.svelte'
  import Preview from './Preview.svelte'

  const W = 420
  const H = 540
  const doc = $derived(hoverPreview.doc)
  const h = $derived(Math.min(H, innerHeight - 24))
  const left = $derived(Math.min(hoverPreview.at.x + 12, innerWidth - W - 12))
  const top = $derived(Math.max(12, Math.min(hoverPreview.at.y - h / 2, innerHeight - h - 12)))
  let box = $state<HTMLElement>()
  const close = () => hoverPreview.close()
  // the preview itself scrolls while it draws its pages
  const onscroll = (e: Event) => {
    if (!(e.target instanceof Node && box?.contains(e.target))) close()
  }
</script>

<svelte:window onkeydown={close} onscrollcapture={onscroll} onpointerdowncapture={close} />
{#if doc}
  <div class="hover" bind:this={box} id="d2-hover-preview" aria-hidden="true" style:left="{left}px" style:top="{top}px" style:width="{W}px" style:height="{h}px">
    {#key doc.id}<Preview {doc} glance />{/key}
  </div>
{/if}

<style>
  .hover {
    position: fixed;
    z-index: 50;
    overflow: hidden;
    border: 1px solid var(--d2-border-strong);
    border-radius: var(--d2-r2);
    background: var(--d2-surface);
    box-shadow: var(--d2-shadow-2);
    pointer-events: none;
  }
</style>
