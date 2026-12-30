<!-- Title with the words of the current search marked -->
<script lang="ts">
  import { ws } from '../stores/workspace.svelte'
  import { markWords, searchWords } from '../lib/mark'
  let { title }: { title: string } = $props()
  const words = $derived(searchWords(ws.effectiveRules()))
</script>

{#each markWords(title, words) as p, i (i)}{#if p.hit}<mark>{p.s}</mark>{:else}{p.s}{/if}{/each}

<style>
  mark {
    border-radius: 2px;
    background: var(--d2-accent-soft);
    color: var(--d2-accent-text);
  }
</style>
