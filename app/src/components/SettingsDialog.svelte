<script lang="ts">
  import Modal from './Modal.svelte';
  import SettingsPanel from './SettingsPanel.svelte';
  import { t } from '../lib/i18n/index.svelte';
  import { dialogs } from '../lib/stores/dialogs.svelte';
</script>

<Modal open={dialogs.open === 'settings'} title={t('settings.heading')} onclose={dialogs.close}>
  <SettingsPanel onclose={dialogs.close} />
</Modal>
