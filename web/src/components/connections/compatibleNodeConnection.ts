import { api } from '../../api/client'

/**
 * Saves the connection a compatible-node add/edit dialog collected. A model id
 * also becomes the connection's pinned model and a custom model row on the node.
 */
export async function saveCompatibleNodeConnection(input: {
  nodeId: string
  nodeName: string
  apiKey: string
  modelId?: string
  nodeType?: string
}): Promise<void> {
  const apiKey = input.apiKey.trim()
  if (!apiKey) return
  const modelId = input.modelId?.trim() || ''
  const type = input.nodeType === 'custom-embedding' ? 'embedding' : 'llm'
  await api.createConnection({
    provider: input.nodeId,
    authType: 'compatible',
    name: `${input.nodeName} Key`,
    apiKey,
    priority: 1,
    ...(modelId
      ? { defaultModel: modelId, providerSpecificData: { assignedModel: modelId } }
      : {}),
  })
  if (modelId) {
    await api.saveCustomModelsBulk({
      providerAlias: input.nodeId,
      type,
      models: [{ id: modelId, type }],
    })
  }
}
