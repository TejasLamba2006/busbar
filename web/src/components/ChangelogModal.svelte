<script lang="ts">
  import { BRAND } from '../lib/brand'
  import { api } from '../api/client'
  import Skeleton from './Skeleton.svelte'
  import { marked } from 'marked'
  import { pushEscapeHandler } from '../lib/ui/escapeStack'

  let {
    isOpen = false,
    onClose = () => {},
  }: {
    isOpen?: boolean
    onClose?: () => void
  } = $props()

  let html = $state('')
  let loading = $state(false)
  let error = $state('')
  let showSkeleton = $state(false)
  let loaded = $state(false)

  marked.setOptions({ gfm: true, breaks: true })

  async function fetchChangelog() {
    if (loading) return
    loading = true
    error = ''
    const timer = loaded ? undefined : setTimeout(() => (showSkeleton = true), 150)
    try {
      const md = await api.getChangelog()
      html = await marked.parse(md)
      loaded = true
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to load change log'
    } finally {
      if (timer !== undefined) clearTimeout(timer)
      showSkeleton = false
      loading = false
    }
  }

  $effect(() => {
    if (isOpen && !html && !loading) {
      fetchChangelog()
    }
  })

  // Escape closes only the topmost dialog, so a dialog opened over this one is
  // dismissed without taking this one with it.
  $effect(() => {
    if (!isOpen) return
    return pushEscapeHandler(onClose)
  })

  // Lock body scroll while modal is open
  $effect(() => {
    if (!isOpen) return
    const prev = document.body.style.overflow
    document.body.style.overflow = 'hidden'
    return () => {
      document.body.style.overflow = prev
    }
  })
</script>

{#if isOpen}
  <div class="fixed inset-0 z-50 flex items-center justify-center p-4">
    <!-- Backdrop -->
    <div
      class="absolute inset-0 bg-black/50"
      onclick={onClose}
      onkeydown={(e) => e.key === 'Escape' && onClose()}
      role="button"
      tabindex="-1"
      aria-label="Close background"
    ></div>

    <!-- Modal Card -->
    <div
      class="relative w-full max-w-3xl bg-surface border border-border-subtle rounded-2xl shadow-2xl flex flex-col max-h-[85vh] z-10 animate-in fade-in zoom-in-95 duration-150 overflow-hidden"
    >
      <!-- Header -->
      <div class="flex items-center justify-between px-6 py-4 border-b border-border-subtle shrink-0">
        <div class="flex items-center gap-2.5">
          <span class="material-symbols-outlined text-primary text-[22px]">history</span>
          <h2 class="text-lg font-semibold text-text-main tracking-tight">Change Log</h2>
        </div>
        <div class="flex items-center gap-2">
          <a
            href={BRAND.releasesUrl}
            target="_blank"
            rel="noopener noreferrer"
            class="hidden sm:inline-flex items-center gap-1.5 px-3 py-1 rounded-lg text-xs font-medium text-text-muted hover:text-text-main hover:bg-surface-2 border border-border-subtle transition-colors"
          >
            <span class="material-symbols-outlined text-[16px]">open_in_new</span>
            GitHub Releases
          </a>
          <button
            type="button"
            onclick={onClose}
            class="p-1.5 rounded-lg text-text-muted hover:text-text-main hover:bg-surface-2 transition-colors cursor-pointer"
            aria-label="Close"
          >
            <span class="material-symbols-outlined text-[20px]">close</span>
          </button>
        </div>
      </div>

      <!-- Body -->
      <div class="p-6 overflow-y-auto flex-1 custom-scrollbar">
        {#if showSkeleton && !html}
          <Skeleton variant="lines" rows={7} />
        {:else if loading && !html}
          <div class="min-h-40"></div>
        {:else if loading && html}
          <p class="mb-2 text-xs text-text-muted" role="status">Refreshing changes…</p>
        {/if}
        {#if error && !html}
          <div class="flex flex-col items-center justify-center py-12 text-center gap-4">
            <span class="material-symbols-outlined text-text-muted text-[24px]">error</span>
            <div class="max-w-md">
              <p class="text-sm font-semibold text-text-main">Failed to load change log</p>
              <p class="text-xs text-text-muted mt-1">{error}</p>
            </div>
            <div class="flex items-center gap-3">
              <button
                type="button"
                disabled={loading}
                onclick={fetchChangelog}
                class="px-4 py-2 text-xs font-semibold rounded-lg bg-primary hover:bg-primary-hover text-white transition-colors cursor-pointer"
              >
                Retry
              </button>
              <a
                href={BRAND.changelogUrl}
                target="_blank"
                rel="noopener noreferrer"
                class="px-4 py-2 text-xs font-medium rounded-lg border border-border-subtle text-text-main hover:bg-surface-2 transition-colors"
              >
                View on GitHub
              </a>
            </div>
          </div>
        {/if}
        {#if error && html}<p class="mb-2 text-xs text-danger" role="alert">Refresh failed: {error}</p>{/if}
        {#if html}
          <div class="changelog-body text-text-main">
            <!-- eslint-disable-next-line svelte/no-at-html-tags -->
            {@html html}
          </div>
        {/if}
      </div>

      <!-- Footer -->
      <div class="flex items-center justify-between px-6 py-3.5 border-t border-border-subtle bg-surface shrink-0">
        <a
          href={BRAND.changelogUrl}
          target="_blank"
          rel="noopener noreferrer"
          class="text-xs text-text-muted hover:text-primary transition-colors flex items-center gap-1"
        >
          <span>View on GitHub</span>
          <span class="material-symbols-outlined text-[14px]">arrow_outward</span>
        </a>
        <button
          type="button"
          onclick={onClose}
          class="px-4 py-1.5 text-xs font-medium rounded-lg bg-surface-2 hover:bg-surface-3 text-text-main transition-colors cursor-pointer border border-border-subtle"
        >
          Close
        </button>
      </div>
    </div>
  </div>
{/if}
