<script lang="ts">
  // Searchable model combobox for the playground. The native datalist gave no
  // grouping, no keyboard selection and no visible list, so a long provider
  // catalog was unusable on a fresh pick.
  interface Props {
    value: string
    models: string[]
    loading?: boolean
  }

  let { value = $bindable(''), models, loading = false }: Props = $props()

  let open = $state(false)
  let query = $state('')
  // -1 is no highlight, so Enter keeps what is in the field.
  let active = $state(-1)
  let collapsed = $state<Set<string>>(new Set())
  let root: HTMLDivElement | undefined = $state()
  let input: HTMLInputElement | undefined = $state()

  let filtered = $derived(
    query.trim()
      ? models.filter((model) => model.toLowerCase().includes(query.trim().toLowerCase()))
      : models,
  )
  let groups = $derived.by(() => {
    const map = new Map<string, string[]>()
    for (const model of filtered) {
      const slash = model.indexOf('/')
      const group = slash === -1 ? 'Models' : model.slice(0, slash)
      const list = map.get(group)
      if (list) list.push(model)
      else map.set(group, [model])
    }
    return [...map.entries()].map(([name, items]) => ({ name, items }))
  })
  let isCollapsed = (name: string) => !query.trim() && collapsed.has(name)
  let flat = $derived(
    groups.filter((group) => !isCollapsed(group.name)).flatMap((group) => group.items),
  )
  let activeId = $derived(open && flat[active] !== undefined ? `playground-model-option-${active}` : undefined)

  function toggleGroup(name: string) {
    const next = new Set(collapsed)
    if (next.has(name)) next.delete(name)
    else next.add(name)
    collapsed = next
    active = flat.indexOf(value)
  }

  $effect(() => {
    if (!open || !root) return
    const onPointerDown = (event: PointerEvent) => {
      if (!root?.contains(event.target as Node)) close()
    }
    document.addEventListener('pointerdown', onPointerDown)
    return () => document.removeEventListener('pointerdown', onPointerDown)
  })

  function close() {
    open = false
    query = ''
    active = -1
  }

  function show() {
    open = true
    query = ''
    active = flat.indexOf(value)
  }

  function select(model: string) {
    value = model
    close()
    input?.blur()
  }

  function onfocus() {
    if (!open) show()
  }

  function oninput() {
    open = true
    query = value
    active = flat.indexOf(value)
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.key === 'ArrowDown') {
      event.preventDefault()
      if (!open) return show()
      if (flat.length) active = (active + 1) % flat.length
      scrollActiveIntoView()
    } else if (event.key === 'ArrowUp') {
      event.preventDefault()
      if (!open) return show()
      if (flat.length) active = active > 0 ? active - 1 : flat.length - 1
      scrollActiveIntoView()
    } else if (event.key === 'Enter') {
      if (open && flat[active] !== undefined) {
        event.preventDefault()
        select(flat[active])
      } else if (open) {
        close()
      }
    } else if (event.key === 'Escape') {
      if (open) {
        event.preventDefault()
        close()
      }
    } else if (event.key === 'Tab') {
      close()
    }
  }

  function scrollActiveIntoView() {
    queueMicrotask(() => {
      const id = `playground-model-option-${active}`
      document.getElementById(id)?.scrollIntoView({ block: 'nearest' })
    })
  }

  function toggle() {
    if (open) close()
    else {
      show()
      input?.focus()
    }
  }
</script>

<div bind:this={root} class="relative">
  <input
    bind:this={input}
    bind:value
    role="combobox"
    aria-autocomplete="list"
    aria-expanded={open}
    aria-controls="playground-model-options"
    aria-activedescendant={activeId}
    placeholder={loading ? 'Loading models…' : 'Search or type a model'}
    autocomplete="off"
    spellcheck="false"
    onfocus={onfocus}
    oninput={oninput}
    onkeydown={onkeydown}
    class="h-10 w-full rounded-control pl-3 pr-9 font-code text-xs text-text-main outline-none sm:h-8 border border-field bg-surface"
  />
  <button
    type="button"
    onclick={toggle}
    aria-label={open ? 'Hide models' : 'Show models'}
    title={open ? 'Hide models' : 'Show models'}
    class="absolute right-1 top-1/2 inline-flex size-6 -translate-y-1/2 cursor-pointer items-center justify-center rounded text-text-muted transition-colors hover:bg-surface-2 hover:text-text-main"
  >
    <span class="material-symbols-outlined text-[18px] transition-transform {open ? 'rotate-180' : ''}">expand_more</span>
  </button>

  {#if open}
    <div
      id="playground-model-options"
      role="listbox"
      aria-label="Models"
      class="absolute left-0 right-0 top-full z-50 mt-1 max-h-72 overflow-y-auto rounded-lg border border-border bg-surface py-1 shadow-[var(--shadow-elev)] custom-scrollbar"
    >
      {#if filtered.length === 0}
        <p class="px-3 py-2 text-xs text-text-muted">
          {loading ? 'Loading models…' : query.trim() ? `No model matches "${query.trim()}". Press Enter to use it anyway.` : 'No models available.'}
        </p>
      {:else}
        {@const indexOf = (model: string) => flat.indexOf(model)}
        {#each groups as group (group.name)}
          {@const isShut = isCollapsed(group.name)}
          <button
            type="button"
            aria-expanded={!isShut}
            onclick={() => toggleGroup(group.name)}
            class="sticky top-0 flex w-full cursor-pointer items-center gap-1.5 bg-surface px-3 pb-1 pt-2 text-left text-2xs font-semibold text-text-muted transition-colors hover:text-text-main"
          >
            <span class="material-symbols-outlined text-[14px] leading-none transition-transform {isShut ? '-rotate-90' : ''}" aria-hidden="true">expand_more</span>
            <span class="uppercase tracking-wide">{group.name}</span>
            <span class="ml-auto font-normal normal-case tracking-normal">({group.items.length})</span>
          </button>
          {#if !isShut}
            {#each group.items as model (model)}
              {@const index = indexOf(model)}
              <button
                type="button"
                id="playground-model-option-{index}"
                role="option"
                aria-selected={model === value}
                tabindex="-1"
                onmousedown={(event) => event.preventDefault()}
                onclick={() => select(model)}
                onmousemove={() => (active = index)}
                class="flex w-full cursor-pointer items-center gap-2 px-3 py-1.5 text-left font-code text-xs transition-colors {index === active
                  ? 'bg-surface-2 text-text-main'
                  : model === value
                    ? 'text-text-main'
                    : 'text-text-muted'}"
              >
                <span class="min-w-0 flex-1 truncate" title={model}>{model}</span>
                {#if model === value}
                  <span class="material-symbols-outlined shrink-0 text-[16px] text-brand-500" aria-hidden="true">check</span>
                {/if}
              </button>
            {/each}
          {/if}
        {/each}
      {/if}
    </div>
  {/if}
</div>
