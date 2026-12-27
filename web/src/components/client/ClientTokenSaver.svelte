<script lang="ts">
  // The token savers a client may set for its own key; they apply to its requests only.
  import { api } from '../../api/client'
  import Card from '../../lib/ui/Card.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'

  const SAVERS = [
    { key: 'rtkEnabled', title: 'RTK', detail: 'Compresses tool output before it is sent.' },
    { key: 'headroomEnabled', title: 'Headroom', detail: 'Compresses the conversation through the gateway compressor.' },
    { key: 'cavemanEnabled', title: 'Caveman', detail: 'Asks the model for terse answers.', level: 'cavemanLevel' },
    { key: 'ponytailEnabled', title: 'Ponytail', detail: 'Asks the model for the smallest code.', level: 'ponytailLevel' },
  ]
  const LEVELS = ['lite', 'full', 'ultra']

  let values = $state<Record<string, unknown>>({})
  let loaded = $state(false)
  let error = $state('')

  const fail = (err: unknown) => (error = err instanceof Error ? err.message : String(err))

  api.getSettings().then(
    (settings) => {
      values = settings as Record<string, unknown>
      loaded = true
    },
    fail,
  )

  async function save(key: string, value: unknown) {
    error = ''
    try {
      values = await api.patchSettings({ [key]: value })
    } catch (err) {
      fail(err)
    }
  }
</script>

<div class="flex min-w-0 flex-col gap-4">
  {#if error}<p role="alert" class="text-sm text-danger">{error}</p>{/if}
  {#each SAVERS as s (s.key)}
    <Card title={s.title} subtitle={s.detail}>
      <div class="flex flex-wrap items-center gap-4">
        <Toggle checked={values[s.key] === true} disabled={!loaded} label={`Enable ${s.title}`} onChange={(on) => save(s.key, on)} />
        {#if s.level}
          <label class="flex items-center gap-2 text-xs text-text-muted">
            Level
            <select
              value={String(values[s.level] || 'full')}
              disabled={!loaded}
              onchange={(e) => save(s.level!, e.currentTarget.value)}
              class="rounded-[10px] border border-border-subtle bg-surface-2 px-3 py-1.5 text-xs text-text-main"
            >
              {#each LEVELS as l (l)}<option value={l}>{l}</option>{/each}
            </select>
          </label>
        {/if}
      </div>
    </Card>
  {/each}
</div>
