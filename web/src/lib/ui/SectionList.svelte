<script lang="ts">
  // Jumps to a section of the page. The href stays for a new tab; the click is
  // handled here because a hash change would reach the app's router.
  let { sections, sticky = 'xl:top-0' }: { sections: { id: string; label: string }[]; sticky?: string } = $props()

  function jump(event: MouseEvent, id: string) {
    if (event.ctrlKey || event.metaKey || event.shiftKey) return
    event.preventDefault()
    const target = document.getElementById(id)
    target?.scrollIntoView({ block: 'start' })
    target?.focus({ preventScroll: true })
  }
</script>

<nav aria-label="On this page" class="min-w-0 xl:sticky {sticky} xl:self-start">
  <ul class="flex gap-1 overflow-x-auto xl:flex-col xl:overflow-visible">
    {#each sections as section (section.id)}
      <li class="shrink-0">
        <a
          href="#{section.id}"
          onclick={(event) => jump(event, section.id)}
          class="flex h-10 items-center whitespace-nowrap rounded-control px-3 text-sm text-text-muted transition-colors hover:bg-surface-2 hover:text-text-main xl:h-8"
          >{section.label}</a
        >
      </li>
    {/each}
  </ul>
</nav>
