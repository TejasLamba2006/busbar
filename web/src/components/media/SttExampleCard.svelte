<script lang="ts">
  import { onMount } from 'svelte'
  import { api, type APIKey, type ProviderConnection } from '../../api/client'
  import { responseErrorMessage } from '../../api/runtime'
  import { copyToClipboard } from '../../lib/clipboard'
  import { getModelKind, getModelsByProviderId, PROVIDER_ID_TO_ALIAS } from '../../lib/models'
  import { parseCustomModelsResponse, subscribeCustomModelsChanged } from '../../lib/customModels'
  import {
    livePath,
    optionError,
    optionFields,
    STT_FILE_NOTES,
    sttOptions,
    transcriptionCurl,
    type OptionValues,
  } from '../../lib/speechOptions'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import FieldRow from './FieldRow.svelte'
  import SpeechOptions from './SpeechOptions.svelte'
  import SpeechRequest from './SpeechRequest.svelte'

  interface Props {
    providerId: string
    apiKeys?: APIKey[]
    connections?: ProviderConnection[]
  }

  let { providerId, apiKeys = [], connections = [] }: Props = $props()

  const uid = $props.id()
  let customModels = $state<any[]>([])
  const models = $derived([
    ...getModelsByProviderId(providerId).filter((m) => getModelKind(m) === 'stt' && !m.live),
    ...customModels,
  ])
  let model = $state('')
  $effect(() => {
    if (!model && models.length > 0) model = models[0].id
  })

  const params = $derived(models.find((m) => m.id === model)?.params)
  const options = $derived(sttOptions(providerId, Array.isArray(params) ? params : ['response_format']))
  const modelFull = $derived(model.trim() ? `${providerId}/${model.trim()}` : '')

  let file = $state.raw<File | null>(null)
  let values = $state<OptionValues>({})

  /** Exactly the fields Run sends beside the file; the curl example prints the same list. */
  const fields = $derived<Array<[string, string]>>([['model', modelFull], ...optionFields(options, values)])

  const blocked = $derived.by(() => {
    if (!modelFull) return 'Enter a model first.'
    if (!file) return 'Choose an audio file first.'
    return options.some((option) => optionError(option, values)) ? 'Correct the marked option first.' : ''
  })

  let running = $state(false)
  let error = $state('')
  let latency = $state(0)
  let result = $state<string | null>(null)
  let copied = $state(false)

  onMount(() => {
    const alias = PROVIDER_ID_TO_ALIAS[providerId] || providerId
    const loadCustom = () => {
      api.getCustomModels?.().then((d: any) => {
        customModels = parseCustomModelsResponse(d).filter(
          (m: any) => getModelKind(m) === 'stt' && (m.providerAlias === alias || m.providerAlias === providerId)
        )
      }).catch(() => {})
    }
    loadCustom()
    return subscribeCustomModelsChanged(loadCustom)
  })

  async function run(url: string, headers: Record<string, string>) {
    if (!file) return
    running = true
    error = ''
    result = null
    const form = new FormData()
    form.append('file', file)
    for (const [name, value] of fields) form.append(name, value)
    const start = performance.now()
    try {
      const response = await fetch(url, { method: 'POST', headers, body: form })
      latency = Math.round(performance.now() - start)
      if (!response.ok) throw new Error(await responseErrorMessage(response))
      const json = (response.headers.get('content-type') || '').includes('application/json')
      result = json ? JSON.stringify(await response.json(), null, 2) : await response.text()
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      running = false
    }
  }

  async function copyResult() {
    if (!(await copyToClipboard(result ?? ''))) return
    copied = true
    setTimeout(() => (copied = false), 2000)
  }
</script>

<Card>
  <h2 class="mb-4 text-lg font-semibold text-text-main">Try speech to text</h2>

  <div class="flex flex-col gap-3">
    <FieldRow label="Model" id="{uid}-model">
      {#if models.length > 0}
        <select id="{uid}-model" bind:value={model} class="field-control">
          {#each models as m (m.id)}<option value={m.id}>{m.name || m.id}</option>{/each}
        </select>
      {:else}
        <input id="{uid}-model" bind:value={model} placeholder="Model id" class="field-control font-mono" />
      {/if}
    </FieldRow>

    <FieldRow
      label="Audio file"
      id="{uid}-file"
      help={[file ? `${(file.size / 1024).toFixed(1)} KB.` : '', STT_FILE_NOTES[providerId]].filter(Boolean).join(' ')}
    >
      <input
        id="{uid}-file"
        type="file"
        accept="audio/*,video/mp4,.m4a,.mp3,.wav,.ogg,.flac,.webm,.opus"
        onchange={(event) => (file = event.currentTarget.files?.[0] ?? null)}
        class="w-full text-xs text-text-muted file:mr-3 file:h-10 file:cursor-pointer file:rounded-control file:border file:border-solid file:border-border file:bg-surface file:px-3 file:text-xs file:font-semibold file:text-text-main hover:file:bg-surface-2 sm:file:h-9"
      />
    </FieldRow>

    <SpeechOptions {options} bind:values />

    <SpeechRequest
      path="/v1/audio/transcriptions"
      live={livePath('stt', providerId)}
      {providerId}
      {apiKeys}
      {connections}
      curl={(url, key) => transcriptionCurl(url, key, file?.name ?? 'audio.mp3', fields)}
      {blocked}
      {running}
      onRun={run}
    />

    <div aria-live="polite">
      {#if error}
        <p class="break-words text-xs text-danger" role="alert">{error}</p>
      {:else if result !== null}
        <div class="mb-1.5 flex items-center justify-between gap-2">
          <h3 class="text-xs font-semibold text-text-muted">Response <span class="font-normal">{latency} ms</span></h3>
          <Button size="sm" variant="outline" icon={copied ? 'check' : 'content_copy'} onclick={copyResult}>{copied ? 'Copied' : 'Copy'}</Button>
        </div>
        <pre class="max-h-96 overflow-y-auto whitespace-pre-wrap break-words rounded-control bg-sidebar px-3 py-2.5 font-mono text-xs text-text-main">{result || 'The provider heard no speech.'}</pre>
      {/if}
    </div>
  </div>
</Card>
