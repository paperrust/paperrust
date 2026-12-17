<!-- Port of common/tag/tag.component.html. Host <pngx-tag> in the parent markup. -->
<script lang="ts">
  import '../../../styles/components/tag.css'
  import { t } from '../../../lib/i18n'
  import type { Tag } from '../../../api/v1'
  import { isActivationKey } from './tag-keys'
  let {
    tag,
    loading = false,
    clickable = false,
    linkTitle = '',
    onclick,
  }: { tag?: Tag | null; loading?: boolean; clickable?: boolean; linkTitle?: string; onclick?: (e: MouseEvent) => void } = $props()

  /** Enter/Space on the focused tag = click (not passed on to a surrounding row or card) */
  function activate(e: KeyboardEvent) {
    if (!isActivationKey(e)) return
    e.preventDefault()
    e.stopPropagation()
    ;(e.currentTarget as HTMLElement).click()
  }
</script>

{#if tag}
  {#if !clickable}
    <span class="badge" style:background={tag.color} style:color={tag.text_color}>{tag.name}</span>
  {/if}
  {#if clickable}
    <!-- Anchor without href (upstream markup, styles depend on it): made reachable with Tab and operable with
         Enter/Space; the key press triggers one click, so mouse and keyboard run the same handler exactly once. -->
    <!-- svelte-ignore a11y_missing_attribute -->
    <a title={linkTitle} class="badge" role="button" tabindex="0" style:background={tag.color} style:color={tag.text_color} {onclick} onkeydown={activate}>{tag.name}</a>
  {/if}
{:else if loading}
  <span class="placeholder-glow">
    <span class="placeholder badge private">
      <span class="text-dark">Loading...</span>
    </span>
  </span>
{:else}
  {#if !clickable}
    <span class="badge private">{t('common.private')}</span>
  {/if}
  {#if clickable}
    <!-- svelte-ignore a11y_missing_attribute -->
    <a title={linkTitle} class="badge private">{t('common.private')}</a>
  {/if}
{/if}
