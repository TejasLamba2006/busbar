<script lang="ts">
  // Draws the option table of a speech provider. See lib/speechOptions.
  import { optionError, sentValue, type OptionValues, type SpeechOption } from '../../lib/speechOptions'
  import Toggle from '../../lib/ui/Toggle.svelte'
  import FieldRow from './FieldRow.svelte'

  let { options, values = $bindable() }: { options: SpeechOption[]; values: OptionValues } = $props()

  const uid = $props.id()
  let open = $state(false)
  const common = $derived(options.filter((option) => option.common))
  const rest = $derived(options.filter((option) => !option.common))
  const changed = $derived(rest.filter((option) => sentValue(option, values) !== undefined).length)

  const inputId = (option: SpeechOption) => `${uid}-${option.field.replace('.', '-')}`
  const range = (option: SpeechOption) =>
    option.type === 'number' && option.max !== undefined && option.max < 1000 ? `${option.min} to ${option.max}` : ''
</script>

{#snippet row(option: SpeechOption)}
  {@const id = inputId(option)}
  {@const error = optionError(option, values)}
  {@const help = [range(option), option.help].filter(Boolean).join('. ')}
  {@const off = !!option.unless && values[option.unless] === true}
  <FieldRow label={option.label} id={option.type === 'switch' ? undefined : id} {help} {error}>
    {#if option.type === 'switch'}
      <div class="flex h-10 items-center sm:h-9">
        <Toggle
          label={option.label}
          checked={values[option.field] === true}
          onChange={(value) => (values[option.field] = value)}
        />
      </div>
    {:else if option.type === 'select'}
      <select
        {id}
        class="field-control"
        aria-describedby={help ? `${id}-note` : undefined}
        value={String(values[option.field] ?? option.default ?? '')}
        onchange={(event) => (values[option.field] = event.currentTarget.value)}
      >
        {#if option.default === undefined}
          <option value="">{option.placeholder ?? 'Provider decides'}</option>
        {/if}
        {#each option.choices ?? [] as choice (choice.value)}
          <option value={String(choice.value)}>{choice.label}</option>
        {/each}
      </select>
    {:else}
      <input
        {id}
        type={option.type}
        min={option.min}
        max={option.max}
        step={option.step}
        disabled={off}
        placeholder={option.placeholder}
        class="field-control disabled:opacity-50"
        aria-invalid={error ? true : undefined}
        aria-describedby={error || help ? `${id}-note` : undefined}
        value={values[option.field] ?? ''}
        oninput={(event) => (values[option.field] = event.currentTarget.value)}
      />
    {/if}
  </FieldRow>
{/snippet}

{#each common as option (option.field)}
  {@render row(option)}
{/each}

{#if rest.length > 0}
  <button
    type="button"
    aria-expanded={open}
    aria-controls="{uid}-more"
    onclick={() => (open = !open)}
    class="flex h-10 cursor-pointer items-center gap-1.5 self-start text-xs font-medium text-text-main hover:text-primary sm:h-8"
  >
    <span class="material-symbols-outlined text-[16px]" aria-hidden="true">{open ? 'expand_less' : 'expand_more'}</span>
    More options{changed ? `, ${changed} changed` : ''}
  </button>
  <div id="{uid}-more" class="flex flex-col gap-3" hidden={!open}>
    {#each rest as option (option.field)}
      {@render row(option)}
    {/each}
  </div>
{/if}
