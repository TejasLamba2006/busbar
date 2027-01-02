<script lang="ts">
  import type { ComponentProps } from 'svelte'
  import ModelsPanel from './ModelsPanel.svelte'

  let props: ComponentProps<typeof ModelsPanel> = $props()
</script>

<!-- One instance per provider: verdicts, filter, selection and open dialogs belong
     to the provider that produced them and must not survive a switch. -->
{#key props.providerId}
  <ModelsPanel {...props} />
{/key}
