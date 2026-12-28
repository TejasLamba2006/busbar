<script lang="ts">
  // The Logs page: five tabs, each its own URL under /dashboard/console-log.
  import TerminalView from '../TerminalView.svelte'
  import ActivityTab from './ActivityTab.svelte'
  import ProxyTab from './ProxyTab.svelte'
  import RequestsTab from './RequestsTab.svelte'
  import TimelineTab from './TimelineTab.svelte'
  import { goTo } from './ui'

  const BASE = '/dashboard/console-log'
  const TABS = [
    { id: '', label: 'Console', view: TerminalView },
    { id: 'requests', label: 'Requests', view: RequestsTab },
    { id: 'timeline', label: 'Timeline', view: TimelineTab },
    { id: 'activity', label: 'Activity', view: ActivityTab },
    { id: 'proxy', label: 'Proxy', view: ProxyTab },
  ]

  const current = () => /\/console-log\/([a-z]+)\/?$/.exec(window.location.pathname)?.[1] ?? ''

  let id = $state(current())
  const tab = $derived(TABS.find((t) => t.id === id) ?? TABS[0])
  const View = $derived(tab.view)

  // The sidebar pushes history without a popstate; App announces it instead.
  $effect(() => {
    const sync = () => (id = current())
    window.addEventListener('popstate', sync)
    window.addEventListener('app:navigate', sync)
    return () => {
      window.removeEventListener('popstate', sync)
      window.removeEventListener('app:navigate', sync)
    }
  })

</script>

<div class="flex flex-col gap-4">
  <nav class="inline-flex w-fit max-w-full items-center overflow-x-auto rounded-control bg-surface-2 p-1" aria-label="Logs">
    {#each TABS as item (item.id)}
      <a
        href={item.id ? `${BASE}/${item.id}` : BASE}
        onclick={(e) => goTo(e, item.id ? `${BASE}/${item.id}` : BASE)}
        aria-current={item === tab ? 'page' : undefined}
        class="inline-flex h-10 shrink-0 items-center rounded-lg px-3 text-sm font-medium sm:h-9 sm:px-4 {item === tab ? 'bg-surface text-text-main shadow-sm' : 'text-text-muted hover:text-text-main'}"
      >{item.label}</a>
    {/each}
  </nav>
  <View />
</div>
