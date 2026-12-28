<script lang="ts">
  import Badge from '../../lib/ui/Badge.svelte'
  import Button from '../../lib/ui/Button.svelte'
  import { nodeLimitsDraftOf, nodeLimitsSummary, nodeLimitsUsageSummary } from '../../lib/node-limits'
  import type { ProviderNode } from '../../api/client'

  interface Props {
    node: ProviderNode
    isAnthropic: boolean
    isResponsesNode: boolean
    onAddKey: () => void
    onExportKeys: () => void
    onShare: () => void
    onEdit: () => void
    onDelete: (nodeId: string) => void
  }

  let {
    node,
    isAnthropic,
    isResponsesNode,
    onAddKey,
    onExportKeys,
    onShare,
    onEdit,
    onDelete,
  }: Props = $props()
</script>

<div class="bg-surface border border-border-subtle rounded-panel p-6">
  <div class="mb-4 flex flex-col gap-3 lg:flex-row lg:items-start lg:justify-between">
    <div class="min-w-0">
      <h2 class="text-lg font-semibold">
        {isAnthropic ? 'Anthropic Compatible Details' : 'OpenAI Compatible Details'}
      </h2>
      <p class="break-all text-sm text-text-muted">
        {isAnthropic
          ? `Messages API, ${(node.baseUrl || '').replace(/\/$/, '')}/messages`
          : `${isResponsesNode ? 'Responses API' : 'Chat Completions'}, ${(node.baseUrl || '').replace(/\/$/, '')}/${isResponsesNode ? 'responses' : 'chat/completions'}`}
      </p>
    </div>
    <div class="grid grid-cols-1 gap-2 sm:flex sm:flex-wrap sm:items-center lg:shrink-0">
      <Button size="sm" icon="add" onclick={onAddKey}>Add API Key</Button>
      <Button size="sm" variant="outline" icon="download" onclick={onExportKeys}>Export Keys</Button>
      <Button size="sm" variant="outline" icon="link" onclick={onShare}>Share</Button>
      <Button size="sm" variant="outline" icon="edit" onclick={onEdit}>Edit</Button>
      <Button size="sm" variant="outline" icon="delete" onclick={() => onDelete(node.id)}>Delete</Button>
    </div>
  </div>

  <!-- Status only: the policy is edited in the node's dialog (the same fields as
       Name and Base URL there), so this line answers "what is this node allowed"
       without turning the page into a form. -->
  <div class="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-text-muted">
    <span class="font-medium text-text-main">Capacity</span>
    <span class="font-mono">{nodeLimitsSummary(nodeLimitsDraftOf(node.limits ?? null))}</span>
    {#if node.limits}
      <span class="text-text-subtle">·</span>
      <span class="font-mono">{nodeLimitsUsageSummary(node.limits)}</span>
      {#if node.limits.expired}
        <Badge tone="error">Contract ended</Badge>
      {:else if node.limits.tokenQuota > 0 && node.limits.usedTokens >= node.limits.tokenQuota}
        <Badge tone="error">Quota spent</Badge>
      {/if}
    {/if}
  </div>
</div>
