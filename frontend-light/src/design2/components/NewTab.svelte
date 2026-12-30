<!-- Mark behind a link that opens a new tab, with the same as text for screen readers -->
<script lang="ts">
  import { t } from '../../lib/i18n'
  import Icon from './Icon.svelte'
</script>

<span class="d2-new-tab"><Icon name="box-arrow-up-right" size="0.75rem" /><span class="d2-sr"> ({t('m.ui.new_tab')})</span></span>
