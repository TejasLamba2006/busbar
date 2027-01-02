// The quota reading of each account. State is written per account, so a row
// re-renders only when its own reading changes.
import { api, type ConnectionUsageResponse, type ProviderConnection } from '../../api/client'
import { QUOTA_FETCH_CONCURRENCY, runQuotaFetchCycle, type QuotaFetchTarget } from './fetch'
import {
  buildLoadingState,
  filterQuotaStateByConnections,
  parseQuotaData,
  setQuotaCache,
  type QuotaEntry,
} from './types'

export function createQuotaReads() {
  let data = $state<Record<string, QuotaEntry>>({})
  let loading = $state<Record<string, boolean>>({})
  let errors = $state<Record<string, string>>({})

  function run(targets: QuotaFetchTarget[], force: boolean, signal: AbortSignal): Promise<void> {
    return runQuotaFetchCycle<ConnectionUsageResponse>({
      targets,
      signal,
      concurrency: QUOTA_FETCH_CONCURRENCY,
      force,
      fetch: (target, isForced) => api.getConnectionUsage(target.id, isForced, signal),
      onResult: (target, response) => {
        const entry: QuotaEntry = {
          quotas: parseQuotaData(target.provider, response),
          plan: response?.plan || null,
          message: response?.message || null,
          raw: response,
        }
        data[target.id] = entry
        errors[target.id] = ''
        loading[target.id] = false
        setQuotaCache(target.id, entry)
      },
      onError: (target, error) => {
        loading[target.id] = false
        const message = error instanceof Error ? error.message : String(error)
        // The connection was deleted underneath the page: not a failure worth
        // showing on a row that is about to disappear.
        if (message.toLowerCase().includes('not found')) return
        errors[target.id] = message || 'Failed to fetch quota'
      },
    })
  }

  return {
    get data() {
      return data
    },
    get loading() {
      return loading
    },
    get errors() {
      return errors
    },
    // A page pass: drops accounts that left the page, then reads the targets.
    all(targets: QuotaFetchTarget[], visible: ProviderConnection[], force: boolean, signal: AbortSignal) {
      errors = filterQuotaStateByConnections(errors, visible)
      data = filterQuotaStateByConnections(data, visible)
      loading = buildLoadingState(targets)
      return run(targets, force, signal)
    },
    // One account, on its own signal so it never cancels a running page pass.
    one(id: string, provider: string, force = true) {
      loading[id] = true
      errors[id] = ''
      return run([{ id, provider }], force, new AbortController().signal)
    },
  }
}
