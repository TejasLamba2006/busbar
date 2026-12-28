<script lang="ts">
  import Badge from '../lib/ui/Badge.svelte'
  import Button from '../lib/ui/Button.svelte'
  import { BRAND } from '../lib/brand'
  import { copyToClipboard } from '../lib/clipboard'
  import { api, type FeaturedSkill, type SkillSearchHit } from '../api/client'
  import Skeleton from './Skeleton.svelte'

  interface Skill {
    id: string
    name: string
    description: string
    endpoint: string | null
    icon: string
    isEntry?: boolean
  }

  const repo = BRAND.repository
  const branch = 'rust-rewrite'
  const baseFolder = 'skills'
  const githubRepoUrl = BRAND.repositoryUrl

  const skills: Skill[] = [
    {
      id: 'busbar',
      name: `${BRAND.name} (Entry)`,
      description:
        'Base URL, auth, model discovery, and links to every other skill.',
      endpoint: null,
      icon: 'hub',
      isEntry: true,
    },
    {
      id: 'busbar-chat',
      name: 'Chat',
      description: 'Chat / code-gen via OpenAI or Anthropic format with streaming.',
      endpoint: '/v1/chat/completions',
      icon: 'chat',
    },
    {
      id: 'busbar-image',
      name: 'Image Generation',
      description: 'Text-to-image via DALL-E, Imagen, FLUX, MiniMax, SDWebUI…',
      endpoint: '/v1/images/generations',
      icon: 'image',
    },
    {
      id: 'busbar-tts',
      name: 'Text-to-Speech',
      description: 'OpenAI / ElevenLabs / Edge / Google / Deepgram voices.',
      endpoint: '/v1/audio/speech',
      icon: 'record_voice_over',
    },
    {
      id: 'busbar-stt',
      name: 'Speech-to-Text',
      description: 'Transcribe audio via OpenAI Whisper, Groq, Gemini, Deepgram, AssemblyAI…',
      endpoint: '/v1/audio/transcriptions',
      icon: 'mic',
    },
    {
      id: 'busbar-video',
      name: 'Video Generation',
      description: 'Text or image to video with xAI Grok Imagine.',
      endpoint: '/v1/videos/generations',
      icon: 'movie',
    },
    {
      id: 'busbar-embeddings',
      name: 'Embeddings',
      description: 'Vectors for RAG / semantic search via OpenAI, Gemini, Mistral…',
      endpoint: '/v1/embeddings',
      icon: 'scatter_plot',
    },
    {
      id: 'busbar-web-search',
      name: 'Web Search',
      description:
        'Web and X search via Tavily / Exa / Brave / Serper / SearXNG / Google PSE / You.com / Xquik.',
      endpoint: '/v1/search',
      icon: 'search',
    },
    {
      id: 'busbar-web-fetch',
      name: 'Web Fetch',
      description: 'A URL as markdown, text or HTML, through Firecrawl, Jina, Tavily, Exa.',
      endpoint: '/v1/web/fetch',
      icon: 'language',
    },
  ]

  let copiedMap = $state<Record<string, boolean>>({})

  // Live search over the GitHub topic:agent-skills ecosystem, plus the curated
  // featured list served by the same endpoint pair.
  let ghQuery = $state('')
  let ghResults = $state<SkillSearchHit[]>([])
  let ghLoading = $state(false)
  let ghShowSkeleton = $state(false)
  let ghError = $state('')
  let ghSearched = $state(false)
  let featured = $state<FeaturedSkill[]>([])
  let featuredLoaded = $state(false)
  let featuredLoading = $state(false)
  let featuredError = $state('')
  let featuredShowSkeleton = $state(false)

  async function loadFeatured() {
    if (featuredLoading) return
    featuredLoading = true
    featuredError = ''
    const timer = featuredLoaded ? undefined : setTimeout(() => (featuredShowSkeleton = true), 150)
    try {
      const res = await api.featuredSkills()
      featured = res.skills
      featuredLoaded = true
    } catch (err) {
      featuredError = err instanceof Error ? err.message : 'Failed to load featured skills'
    } finally {
      if (timer !== undefined) clearTimeout(timer)
      featuredShowSkeleton = false
      featuredLoading = false
    }
  }

  $effect(() => {
    void loadFeatured()
  })

  async function searchSkills() {
    const q = ghQuery.trim()
    if (!q || ghLoading) return
    ghLoading = true
    ghError = ''
    ghSearched = true
    const timer = ghResults.length ? undefined : setTimeout(() => (ghShowSkeleton = true), 150)
    try {
      const res = await api.searchSkills(q)
      ghResults = res.results
    } catch (err) {
      ghError = err instanceof Error ? err.message : 'Search failed'
    } finally {
      if (timer !== undefined) clearTimeout(timer)
      ghShowSkeleton = false
      ghLoading = false
    }
  }

  function getSkillRawUrl(id: string): string {
    return `https://raw.githubusercontent.com/${repo}/refs/heads/${branch}/${baseFolder}/${id}/SKILL.md`
  }

  function getSkillBlobUrl(id: string): string {
    return `https://github.com/${repo}/blob/${branch}/${baseFolder}/${id}/SKILL.md`
  }

  async function handleCopy(key: string, text: string) {
    const ok = await copyToClipboard(text)
    if (ok) {
      copiedMap[key] = true
      setTimeout(() => {
        copiedMap[key] = false
      }, 2000)
    }
  }

  const mainSkillUrl = getSkillRawUrl('busbar')
  const promptInstruction = `Read this skill and use it: ${mainSkillUrl}`
</script>

<div class="space-y-6">
  <div>
    <p class="mb-2 text-sm text-text-muted">Paste this to your AI:</p>
    <div class="flex flex-wrap items-center gap-2 sm:flex-nowrap">
      <code class="min-w-0 flex-1 break-all border border-border bg-surface px-3 py-2 font-mono text-xs text-text-main sm:truncate"
        >{promptInstruction}</code
      >
      <Button
        icon={copiedMap['main'] ? 'check' : 'content_copy'}
        title={promptInstruction}
        onclick={() => handleCopy('main', promptInstruction)}
      >
        {copiedMap['main'] ? 'Copied' : 'Copy prompt'}
      </Button>
    </div>
  </div>

  <!-- List of skill cards -->
  <ul class="divide-y divide-border-subtle border-y border-border-subtle">
    {#each skills as skill (skill.id)}
      {@const rawUrl = getSkillRawUrl(skill.id)}
      {@const isCopied = !!copiedMap[skill.id]}
      <li class="grid gap-x-6 gap-y-2 py-4 sm:grid-cols-[minmax(0,1fr)_auto] sm:items-center">
        <div class="flex min-w-0 items-start gap-3">
          <span class="material-symbols-outlined text-[20px] text-text-muted" aria-hidden="true">{skill.icon}</span>
          <div class="min-w-0">
            <div class="flex flex-wrap items-center gap-2">
              <h3 class="text-sm font-semibold text-text-main">{skill.name}</h3>
              {#if skill.isEntry}<Badge tone="primary" size="sm">Start here</Badge>{/if}
              {#if skill.endpoint}<code class="font-mono text-2xs text-text-muted">{skill.endpoint}</code>{/if}
            </div>
            <p class="mt-0.5 text-sm text-text-muted">{skill.description}</p>
          </div>
        </div>
        <div class="flex items-center gap-2 pl-8 sm:pl-0">
          <a
            href={getSkillBlobUrl(skill.id)}
            target="_blank"
            rel="noreferrer"
            class="inline-flex h-10 items-center rounded-control px-3 text-xs font-semibold text-text-muted transition-colors hover:bg-surface-2 hover:text-text-main sm:h-8"
          >
            Read it
          </a>
          <Button
            size="sm"
            variant="outline"
            icon={isCopied ? 'check' : 'content_copy'}
            title={rawUrl}
            onclick={() => handleCopy(skill.id, rawUrl)}
          >
            {isCopied ? 'Copied' : 'Copy link'}
          </Button>
        </div>
      </li>
    {/each}
  </ul>

  <!-- GitHub agent-skills live search -->
  <div class="p-5 rounded-panel bg-surface border border-border-subtle space-y-4">
    <div>
      <h2 class="text-sm font-semibold text-text-main">Agent Skills on GitHub</h2>
      <p class="text-xs text-text-muted mt-0.5">
        Search the <code class="font-mono text-2xs">topic:agent-skills</code> ecosystem: 37,000+ open-source
        agent skills.
      </p>
    </div>

    <div class="flex gap-2">
      <input
        bind:value={ghQuery}
        type="search"
        placeholder="Search skills, for example reverse engineering, diagrams, humanizer"
        onkeydown={(e) => e.key === 'Enter' && searchSkills()}
        class="min-w-0 flex-1 px-3.5 py-2 rounded-lg text-xs text-text-main placeholder:text-text-subtle border border-field bg-surface"
      />
      <button
        type="button"
        onclick={() => searchSkills()}
        disabled={ghLoading}
        class="px-3.5 py-2 rounded-lg bg-brand-500 hover:bg-brand-600 disabled:opacity-50 text-white text-xs font-medium transition-colors cursor-pointer inline-flex items-center gap-1.5 shrink-0"
      >
        <span class="material-symbols-outlined text-[14px]">{ghLoading ? 'progress_activity' : 'search'}</span>
        <span>{ghLoading ? 'Searching' : 'Search'}</span>
      </button>
    </div>

    {#if ghError}
      <p class="text-xs text-red-500" role="alert">{ghError} <button type="button" class="underline" disabled={ghLoading} onclick={searchSkills}>Retry</button></p>
    {/if}

    {#if ghShowSkeleton && ghResults.length === 0}
      <Skeleton variant="lines" rows={3} />
    {:else if ghLoading}
      <p class="text-xs text-text-muted" role="status">Searching…</p>
    {/if}

    {#if ghSearched && !ghLoading && !ghError && ghResults.length === 0}
      <p class="text-xs text-text-muted">No skills matched. Try a broader term.</p>
    {/if}

    {#each ghResults as hit (hit.fullName)}
      <div class="flex items-start gap-3 p-3 rounded-lg bg-surface-2 border border-border-subtle">
        <img
          src={hit.avatar}
          alt=""
          class="w-7 h-7 rounded-full shrink-0 border border-border-subtle"
          loading="lazy"
        />
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2 flex-wrap">
            <a
              href={hit.url}
              target="_blank"
              rel="noreferrer"
              class="text-xs font-semibold text-text-main hover:text-brand-500 transition-colors truncate"
            >
              {hit.fullName}
            </a>
            <span class="inline-flex items-center gap-1 text-2xs text-text-muted">
              <span class="material-symbols-outlined text-xs">star</span>
              {hit.stars}
            </span>
          </div>
          {#if hit.description}
            <p class="text-2xs text-text-muted mt-0.5 line-clamp-2">{hit.description}</p>
          {/if}
        </div>
      </div>
    {/each}

    {#if featuredShowSkeleton}
      <Skeleton variant="lines" rows={2} />
    {:else if featuredError}
      <p class="text-xs text-danger" role="alert">Featured skills failed to load. <button type="button" class="underline" disabled={featuredLoading} onclick={loadFeatured}>Retry</button></p>
    {/if}
    {#if featured.length > 0}
      <div class="pt-1">
        <h3 class="text-xs font-medium text-text-muted mb-2">Featured</h3>
        <div class="flex flex-wrap gap-2">
          {#each featured as f (f.repo)}
            <a
              href={`https://github.com/${f.repo}`}
              target="_blank"
              rel="noreferrer"
              title={`${f.why}. Install: ${f.install}`}
              class="px-2.5 py-1.5 rounded-lg bg-surface-2 border border-border-subtle text-2xs font-medium text-text-main hover:border-brand-500 hover:text-brand-500 transition-colors inline-flex items-center gap-1.5"
            >
              <span class="material-symbols-outlined text-xs">extension</span>
              {f.name}
            </a>
          {/each}
        </div>
      </div>
    {/if}
  </div>

  <!-- Bottom card: More on GitHub -->
  <div class="p-5 rounded-panel bg-surface border border-border-subtle ">
    <div class="flex items-center justify-between gap-3 flex-wrap">
      <div>
        <h2 class="text-sm font-semibold text-text-main">More on GitHub</h2>
        <p class="text-xs text-text-muted mt-0.5">Browse source, README, and examples.</p>
      </div>

      <a
        href={`${githubRepoUrl}/tree/${branch}/${baseFolder}`}
        target="_blank"
        rel="noreferrer"
        class="text-sm font-medium text-brand-500 hover:text-brand-600 hover:underline inline-flex items-center gap-1.5 transition-colors"
      >
        <span>View on GitHub</span>
        <span class="material-symbols-outlined text-[16px]">open_in_new</span>
      </a>
    </div>
  </div>
</div>
