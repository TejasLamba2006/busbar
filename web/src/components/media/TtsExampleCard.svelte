<script lang="ts">
  import { onDestroy, onMount } from 'svelte'
  import { api, type APIKey, type ProviderConnection } from '../../api/client'
  import { responseErrorMessage } from '../../api/runtime'
  import { getModelKind, getModelsByProviderId, PROVIDER_ID_TO_ALIAS } from '../../lib/models'
  import { parseCustomModelsResponse, subscribeCustomModelsChanged } from '../../lib/customModels'
  import { optionBody, optionError, livePath, speechCurl, type OptionValues } from '../../lib/speechOptions'
  import { audioExtension, isRawAudio, TTS_PROVIDER_CONFIG } from '../../lib/ttsProviders'
  import { voiceRows, type Voice, type VoiceRow } from '../../lib/voices'
  import Button from '../../lib/ui/Button.svelte'
  import Card from '../../lib/ui/Card.svelte'
  import FieldRow from './FieldRow.svelte'
  import SpeechOptions from './SpeechOptions.svelte'
  import SpeechRequest from './SpeechRequest.svelte'
  import VoicePicker from './VoicePicker.svelte'

  interface Props {
    providerId: string
    apiKeys?: APIKey[]
    connections?: ProviderConnection[]
  }

  let { providerId, apiKeys = [], connections = [] }: Props = $props()

  const uid = $props.id()
  const config = $derived(TTS_PROVIDER_CONFIG[providerId] || TTS_PROVIDER_CONFIG['edge-tts'])
  // A self-hosted server decides which models and voices exist, so both are typed by hand.
  const selfHosted = $derived(providerId === 'selfhosted-tts')

  let customModels = $state<any[]>([])
  const builtinModels = $derived(getModelsByProviderId(config.modelKey || providerId).filter((m) => getModelKind(m) === 'tts'))
  const models = $derived([...builtinModels, ...customModels.filter((m) => m.id && !builtinModels.some((b) => b.id === m.id))])
  let model = $state('')
  $effect(() => {
    if (!model && !selfHosted && config.hasModelSelector && models.length > 0) model = models[0].id
  })

  let voiceId = $state('')
  let picked = $state.raw<Voice | null>(null)
  let pickerOpen = $state(false)
  let text = $state('Hello, this is a text to speech test.')
  let format = $state('')
  let values = $state<OptionValues>({})

  const formats = $derived(config.formats ?? [config.onlyFormat ?? 'mp3'])
  const chosenFormat = $derived(format || formats[0])
  const options = $derived((config.options ?? []).filter((option) => !option.formats || option.formats.includes(chosenFormat)))
  const voice = $derived(voiceId.trim())
  const usedVoice = $derived(picked?.id === voice ? picked : null)
  const wrongModel = $derived(!!usedVoice?.model && !!model && usedVoice.model !== model)

  const modelFull = $derived.by(() => {
    const name = config.hasModelSelector ? model.trim() : ''
    if (selfHosted && !name) return ''
    if (config.voiceField) return name ? `${providerId}/${name}` : ''
    const parts = [name, voice].filter(Boolean)
    return parts.length ? [providerId, ...parts].join('/') : ''
  })

  /** Exactly what Run sends; the curl example prints the same object. */
  const body = $derived.by(() => {
    const extra = optionBody(options, values)
    return {
      model: modelFull,
      input: text,
      ...(config.voiceField && voice ? { voice } : {}),
      ...(config.formats && chosenFormat !== 'json' && !extra.output_format ? { response_format: chosenFormat } : {}),
      ...extra,
    }
  })
  const query = $derived(chosenFormat === 'json' ? '?response_format=json' : '')
  const exactFormat = $derived('output_format' in body ? String(body.output_format) : '')
  const askedExtension = $derived(exactFormat ? exactFormat.split('_')[0] : chosenFormat === 'json' ? formats[0] : chosenFormat)

  const blocked = $derived.by(() => {
    if (config.hasModelSelector && !model.trim()) return 'Enter a model first.'
    if ((config.voiceField || !config.hasModelSelector) && !voice) return 'Choose a voice first.'
    if (!text.trim()) return 'Enter a text first.'
    return options.some((option) => optionError(option, values)) ? 'Correct the marked option first.' : ''
  })

  let running = $state(false)
  let error = $state('')
  let latency = $state(0)
  let audioUrl = $state('')
  let extension = $state('mp3')
  let playable = $state(true)
  let jsonAnswer = $state<{ format?: string; audio?: string } | null>(null)

  onMount(() => {
    voiceId = config.defaultVoiceId || ''
    const alias = PROVIDER_ID_TO_ALIAS[providerId] || providerId
    const loadCustom = () => {
      api.getCustomModels?.().then((d: any) => {
        customModels = parseCustomModelsResponse(d).filter(
          (m: any) => getModelKind(m) === 'tts' && (m.providerAlias === alias || m.providerAlias === providerId)
        )
      }).catch(() => {})
    }
    loadCustom()
    return subscribeCustomModelsChanged(loadCustom)
  })
  onDestroy(() => URL.revokeObjectURL(audioUrl))

  async function loadVoices(): Promise<VoiceRow[]> {
    if (config.voiceSource === 'hardcoded') {
      return getModelsByProviderId(config.voiceKey || providerId)
        .filter((m) => getModelKind(m) === 'tts')
        .map((m) => ({ id: m.id, name: m.name }))
    }
    const source = providerId === 'local-device' ? 'local-device' : 'edge-tts'
    const response = await fetch(config.apiEndpoint ?? `/api/media-providers/tts/voices?provider=${source}`)
    if (!response.ok) throw new Error(await responseErrorMessage(response))
    return voiceRows(await response.json())
  }

  async function run(url: string, headers: Record<string, string>) {
    running = true
    error = ''
    jsonAnswer = null
    URL.revokeObjectURL(audioUrl)
    audioUrl = ''
    const asked = askedExtension
    const start = performance.now()
    try {
      const response = await fetch(url, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...headers },
        body: JSON.stringify(body),
      })
      latency = Math.round(performance.now() - start)
      if (!response.ok) throw new Error(await responseErrorMessage(response))
      const type = response.headers.get('content-type') || ''
      let audio: Blob
      if (type.includes('application/json')) {
        const answer = await response.json()
        jsonAnswer = answer
        if (!answer.audio) throw new Error('The answer holds no audio.')
        extension = answer.format || asked
        const mime = extension === 'mp3' ? 'audio/mpeg' : `audio/${extension}`
        audio = await (await fetch(`data:${mime};base64,${answer.audio}`)).blob()
      } else {
        extension = audioExtension(type, asked)
        audio = await response.blob()
      }
      playable = !isRawAudio(extension)
      audioUrl = URL.createObjectURL(audio)
    } catch (err) {
      error = err instanceof Error ? err.message : String(err)
    } finally {
      running = false
    }
  }
</script>

<Card>
  <h2 class="mb-4 text-lg font-semibold text-text-main">Try text to speech</h2>

  <div class="flex flex-col gap-3">
    {#if config.hasModelSelector}
      <FieldRow label="Model" id="{uid}-model">
        {#if models.length > 0 && !selfHosted}
          <select id="{uid}-model" bind:value={model} class="field-control">
            {#each models as m (m.id)}<option value={m.id}>{m.name || m.id}</option>{/each}
          </select>
        {:else}
          <input id="{uid}-model" bind:value={model} placeholder={selfHosted ? 'Such as kokoro' : 'Model id'} class="field-control font-mono" />
        {/if}
      </FieldRow>
    {/if}

    {#if config.hasBrowseButton || config.hasVoiceIdInput}
      <FieldRow
        label="Voice"
        id="{uid}-voice"
        error={wrongModel ? `This voice belongs to ${usedVoice?.model}. Choose another one for this model.` : ''}
        help={usedVoice
          ? [usedVoice.name, usedVoice.about].filter(Boolean).join('. ')
          : config.hasBrowseButton && config.hasVoiceIdInput
            ? 'Choose one, or type an id, for example of a cloned voice.'
            : ''}
      >
        <div class="flex min-w-0 gap-2">
          <input
            id="{uid}-voice"
            bind:value={voiceId}
            readonly={!config.hasVoiceIdInput}
            placeholder={config.hasVoiceIdInput ? 'Voice id' : 'No voice chosen'}
            class="field-control min-w-0 flex-1 font-mono"
          />
          {#if config.hasBrowseButton}
            <Button variant="outline" onclick={() => (pickerOpen = true)}>Browse voices</Button>
          {/if}
        </div>
      </FieldRow>
    {/if}

    <FieldRow label="Text" id="{uid}-text" help={config.textHelp}>
      <textarea id="{uid}-text" bind:value={text} rows="3" class="field-control resize-y"></textarea>
    </FieldRow>

    <FieldRow label="Format" id="{uid}-format" help={exactFormat ? `Replaced by ${exactFormat} under More options.` : ''}>
      <select id="{uid}-format" value={chosenFormat} disabled={!!exactFormat} onchange={(e) => (format = e.currentTarget.value)} class="field-control disabled:opacity-50">
        {#each formats as item (item)}<option value={item}>{item.toUpperCase()}</option>{/each}
        <option value="json">JSON with base64 audio</option>
      </select>
    </FieldRow>

    <SpeechOptions {options} bind:values />

    <SpeechRequest
      path="/v1/audio/speech{query}"
      live={livePath('tts', providerId, config.hasModelSelector ? model.trim() : '', voice)}
      {providerId}
      {apiKeys}
      {connections}
      curl={(url, key) => speechCurl(url, key, body, query ? null : `speech.${askedExtension}`)}
      {blocked}
      {running}
      onRun={run}
    />

    <div aria-live="polite">
      {#if error}
        <p class="break-words text-xs text-danger" role="alert">{error}</p>
      {:else if audioUrl}
        <div class="flex items-center justify-between gap-2">
          <h3 class="text-xs font-semibold text-text-muted">Response <span class="font-normal">{latency} ms</span></h3>
          <a href={audioUrl} download="speech.{extension}" class="inline-flex h-10 items-center gap-1 text-xs text-text-main hover:text-primary sm:h-8">
            <span class="material-symbols-outlined text-[16px]" aria-hidden="true">download</span>
            Download speech.{extension}
          </a>
        </div>
        {#if playable}
          <audio controls src={audioUrl} class="mt-1 w-full" onerror={() => (playable = false)}></audio>
        {:else}
          <p class="text-xs text-text-muted">Your browser cannot play this format. Download the file to listen.</p>
        {/if}
        {#if jsonAnswer}
          <pre class="mt-2 whitespace-pre-wrap break-all rounded-control bg-sidebar px-3 py-2.5 font-mono text-xs text-text-main">{JSON.stringify(
              { ...jsonAnswer, audio: `${jsonAnswer.audio?.slice(0, 100)}...` }, null, 2)}</pre>
        {/if}
      {/if}
    </div>
  </div>
</Card>

{#if config.hasBrowseButton}
  <VoicePicker
    open={pickerOpen}
    {model}
    selected={voice}
    load={loadVoices}
    onPick={(choice) => {
      picked = choice
      voiceId = choice.id
      pickerOpen = false
    }}
    onClose={() => (pickerOpen = false)}
  />
{/if}
