<!-- Icon that only the PaperRust design shows (button standard, docs/DESIGN2.md §2); the classic design stays as it is. -->
<script lang="ts">
  import { icon } from '../bootstrap-icon/icon'
  let { name, class: cls = 'me-1' }: { name: string; class?: string } = $props()
  const d2 = document.documentElement.classList.contains('d2')
</script>

{#if d2}<pngx-bs-icon {name} class={cls}>{@html icon(name)}</pngx-bs-icon>{/if}
