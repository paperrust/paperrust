<!-- Mark behind a link that opens a new tab; only in the PaperRust design (native parts: design2/components/NewTab.svelte). -->
<script lang="ts">
  import { t } from '../../../lib/i18n'
  import { icon } from '../bootstrap-icon/icon'
  const d2 = document.documentElement.classList.contains('d2')
</script>

{#if d2}<pngx-bs-icon name="box-arrow-up-right" class="pr-new-tab">{@html icon('box-arrow-up-right')}</pngx-bs-icon><span class="visually-hidden"> ({t('m.ui.new_tab')})</span>{/if}
