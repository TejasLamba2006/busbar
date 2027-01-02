<script lang="ts">
  import { api, type ProviderConnection, type ProviderNode, type ProviderNodeLimitsPatch, type Settings } from '../../api/client'
  import { hasAnyNodeLimitPatch } from '../../lib/node-limits'
  import ProvidersOverviewGrid from './ProvidersOverviewGrid.svelte'
  import ProviderDetailView from './ProviderDetailView.svelte'
  import AddCompatibleNodeModal from './AddCompatibleNodeModal.svelte'
  import { saveCompatibleNodeConnection } from './compatibleNodeConnection'
  import Button from '../../lib/ui/Button.svelte'
  import Skeleton from '../Skeleton.svelte'

  interface Props {
    connections?: ProviderConnection[]
    connectionsLoading?: boolean
    connectionsError?: string
    retryConnections?: () => void
    providerNodesLoading?: boolean
    providerNodesError?: string
    retryProviderNodes?: () => void
    settings?: Settings
    settingsLoading?: boolean
    settingsError?: string
    retrySettings?: () => void
    providerNodes?: ProviderNode[]
    onRefresh: () => void
    selectedProviderId?: string | null
    onSelectProvider?: (id: string) => void
    onBackToOverview?: () => void
    /** Opens the provider-import surface. */
    onImport?: () => void
  }

  let {
    connections = [],
    connectionsLoading = false,
    connectionsError = '',
    retryConnections,
    providerNodesLoading = false,
    providerNodesError = '',
    retryProviderNodes,
    settings,
    settingsLoading = false,
    settingsError = '',
    retrySettings,
    providerNodes = [],
    onRefresh,
    onImport = () => {},
    selectedProviderId = $bindable(null),
    onSelectProvider,
    onBackToOverview
  }: Props = $props()

  let showAddNodeModal = $state(false)

  // The dialog owns the protocol choice now (#182), so opening it takes no
  // argument — passing one through onclick would hand this a MouseEvent.
  function openAddNodeModal() {
    showAddNodeModal = true
  }

  function backToOverview() {
    selectedProviderId = null
    onBackToOverview?.()
  }

  async function handleToggleAll(providerId: string, newActive: boolean) {
    const conns = connections.filter((c) => c.provider === providerId)
    await Promise.allSettled(
      conns.map((c) => api.updateConnection(c.id, { isActive: newActive ? 1 : 0 }))
    )
    onRefresh()
  }

  async function handleCreateNode(data: {
    name: string
    prefix: string
    baseUrl: string
    apiType?: 'chat' | 'responses'
    type: string
    urlSuffix: string
    limits: ProviderNodeLimitsPatch
    apiKey?: string
    modelId?: string
  }) {
    try {
      const node = await api.createProviderNode({
        name: data.name,
        prefix: data.prefix,
        baseUrl: data.baseUrl,
        apiType: data.apiType,
        type: data.type as unknown as string,
        urlSuffix: data.urlSuffix || undefined
      })
      // The limits endpoint needs the id the create just answered with, so this is
      // deliberately a second request: a node whose limits failed to save is still a
      // working node, and saying so beats losing the create with it.
      if (hasAnyNodeLimitPatch(data.limits)) {
        try {
          await api.setProviderNodeLimits(node.id, data.limits)
        } catch (err) {
          alert(
            `Provider node created, but its capacity limits did not save: ${err instanceof Error ? err.message : String(err)}`,
          )
        }
      }
      if (data.apiKey?.trim()) {
        try {
          await saveCompatibleNodeConnection({
            nodeId: node.id,
            nodeName: data.name,
            apiKey: data.apiKey,
            modelId: data.modelId,
            nodeType: data.type,
          })
        } catch (err) {
          alert(
            `Provider node created, but its connection did not save: ${err instanceof Error ? err.message : String(err)}`,
          )
        }
      }
      showAddNodeModal = false
      onRefresh()
      selectedProviderId = node.id
      onSelectProvider?.(node.id)
    } catch (err) {
      alert(`Failed to add provider node: ${err instanceof Error ? err.message : String(err)}`)
    }
  }
</script>

{#if selectedProviderId}
  <!-- The provider page saves settings by spreading what it holds, so it must
       not open on settings that never loaded: a save would erase the rest. -->
  {#if !settings || (settingsError && Object.keys(settings).length === 0)}
    {#if settingsLoading}
      <Skeleton variant="lines" rows={7} />
    {:else}
      <div class="flex flex-col items-start gap-3" role="alert">
        <p class="text-sm text-danger">Could not load settings, so this provider cannot be edited.</p>
        <Button size="sm" onclick={() => retrySettings?.()}>Retry</Button>
        <Button size="sm" variant="outline" onclick={backToOverview}>Back to providers</Button>
      </div>
    {/if}
  {:else}
    <ProviderDetailView
      providerId={selectedProviderId}
      {connections}
      {providerNodes}
      {providerNodesLoading}
      {providerNodesError}
      {retryProviderNodes}
      {connectionsLoading}
      {connectionsError}
      {retryConnections}
      {settings}
      {settingsLoading}
      {settingsError}
      {retrySettings}
      onBack={backToOverview}
      {onRefresh}
      {onSelectProvider}
    />
  {/if}
{:else}
  <ProvidersOverviewGrid
    {connections}
    {providerNodes}
    {providerNodesLoading}
    {providerNodesError}
    {retryProviderNodes}
    {connectionsLoading}
    {connectionsError}
    {retryConnections}
    onSelectProvider={(id) => {
      selectedProviderId = id
      onSelectProvider?.(id)
    }}
    onToggleAll={handleToggleAll}
    onAddCustom={openAddNodeModal}
    onImport={onImport}
    {onRefresh}
  />
{/if}

<AddCompatibleNodeModal
  isOpen={showAddNodeModal}
  type="openai-compatible"
  allowedTypes={['openai-compatible', 'anthropic-compatible']}
  onClose={() => (showAddNodeModal = false)}
  onSubmit={handleCreateNode}
/>
