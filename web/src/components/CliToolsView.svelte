<script lang="ts">
  import { BRAND } from '../lib/brand'
  import { onMount } from 'svelte'
  import { copyToClipboard } from '../lib/clipboard'
  import { api, type APIKey } from '../api/client'
  import HermesToolCard from './cli-tools/HermesToolCard.svelte'
  import CliToolConfigForm from './cli-tools/CliToolConfigForm.svelte'
  import { needsLogoPlate } from './connections/types'
  import Skeleton from './Skeleton.svelte'

  interface Props {
    apiKeys?: APIKey[]
    onRefresh?: () => void
  }

  let {
    apiKeys = []
  }: Props = $props()

  let statuses = $state<Record<string, { installed?: boolean; version?: string | null; hasBusbar?: boolean } | null>>({})
  let statusesLoaded = $state(false)
  let isLoading = $state(true)
  let statusLoadInFlight = false
  let showInitialSkeleton = $state(false)
  let statusError = $state('')
  let initialLoadTimer: ReturnType<typeof setTimeout> | undefined
  let searchQuery = $state('')
  const CATEGORY_LABELS: Record<string, string> = { cli: 'Command line', ide: 'Editor', mitm: 'Proxy' }
  let activeCategory = $state<'all' | 'cli' | 'ide' | 'mitm'>('all')
  let copiedSnippetId = $state<string | null>(null)
  // Modal target for the tool-detail dialog. d8aa5ec3 dropped this declaration
  // while leaving ~20 references behind, so the template threw
  // "ReferenceError: selectedTool is not defined" and the view never rendered
  // past the loading state. tsc does not typecheck .svelte files and the svelte
  // compiler does not scope-check templates, so nothing in CI noticed.
  let selectedTool = $state<ToolItem | null>(null)

  // Claude Code specific settings
  let autoCompactWindow = $state<'default' | '100k' | '150k' | '180k'>('default')
  let enable1mContext = $state(false)
  // SSR fallback uses the Go default port 20130; live origin wins on mount.
  let localOrigin = $state(typeof window !== 'undefined' ? window.location.origin : 'http://localhost:20130')
  const ADAPTER_SUPPORTED_TOOLS = new Set([
    'claude',
    'codex',
    'opencode',
    'droid',
    'crush',
    'kilo',
    'cline',
    'pi',
  ])
  onMount(() => {
    if (typeof window !== 'undefined') {
      localOrigin = window.location.origin
    }
    loadStatuses()
  })

  // What the guide cards paste. With no key on the instance the snippet still
  // has to be shaped like a real config, so it carries an explicit
  // placeholder rather than an empty string (an empty apiKey makes pi treat
  // the provider as unauthenticated) and the card says why it is a placeholder.
  const API_KEY_PLACEHOLDER = `<your-${BRAND.slug}-api-key>`
  let snippetApiKey = $derived(apiKeys[0]?.key || API_KEY_PLACEHOLDER)
  let noApiKey = $derived(!apiKeys[0]?.key)

  async function loadStatuses() {
    if (statusLoadInFlight) return
    statusLoadInFlight = true
    if (!statusesLoaded) {
      showInitialSkeleton = false
      clearTimeout(initialLoadTimer)
      initialLoadTimer = setTimeout(() => (showInitialSkeleton = true), 150)
    }
    isLoading = true
    statusError = ''
    try {
      statuses = await api.getCliToolsStatuses()
      statusesLoaded = true
    } catch {
      statusError = 'Could not scan installed tools.'
    } finally {
      clearTimeout(initialLoadTimer)
      isLoading = false
      showInitialSkeleton = false
      statusLoadInFlight = false
    }
  }

  interface ToolItem {
    id: string
    name: string
    category: 'cli' | 'ide' | 'mitm'
    description: string
    color: string
    image?: string
    icon?: string
    configType: 'env' | 'settings' | 'guide' | 'mitm'
    envVars?: Record<string, string>
    instructions?: string[]
    defaultKey?: string
    url?: string
  }

  let toolsCatalog = $derived.by((): ToolItem[] => [
    {
      id: 'raphael',
      name: 'Raphael Agent',
      category: 'cli',
      image: '/providers/raphael.png',
      description: 'Open-source autonomous AI agent for CLI, desktop, editors, and messaging',
      color: '#B8860B',
      configType: 'guide',
      url: 'https://github.com/lw-xiong/raphael-agent',
      instructions: [
        `Run 'raphael model' and choose "Custom endpoint (self-hosted / VLLM / etc.)".`,
        `Enter base URL: ${localOrigin}/v1`,
        noApiKey
          ? `Create a ${BRAND.name} API key first; Raphael needs it for the custom endpoint.`
          : `Enter API key: ${snippetApiKey}`,
        `Enter any model or combo id exposed by ${localOrigin}/v1/models, then run 'raphael'.`,
        `Manual setup: set model.provider: custom, model.default, model.base_url: ${localOrigin}/v1, and model.key_env: OPENAI_API_KEY in ~/.raphael/config.yaml; store OPENAI_API_KEY in ~/.raphael/.env.`,
      ],
    },
    {
      id: 'claude',
      name: 'Claude Code',
      category: 'cli',
      image: '/providers/claude.png',
      description: 'Anthropic Claude Code CLI research & coding agent',
      color: '#D97757',
      configType: 'env',
      envVars: {
        ANTHROPIC_BASE_URL: `${localOrigin}`,
        ANTHROPIC_API_KEY: `sk-${BRAND.slug}-local-token`,
        ...(autoCompactWindow !== 'default'
          ? {
              CLAUDE_CODE_AUTO_COMPACT_WINDOW:
                autoCompactWindow === '100k'
                  ? '100000'
                  : autoCompactWindow === '150k'
                    ? '150000'
                    : '180000',
            }
          : {}),
      },
      instructions: [
        `Add to your shell profile (~/.zshrc or ~/.bashrc):`,
        `export ANTHROPIC_BASE_URL="${localOrigin}"`,
        `export ANTHROPIC_API_KEY="<your-api-key>"`,
        ...(autoCompactWindow !== 'default'
          ? [
              `export CLAUDE_CODE_AUTO_COMPACT_WINDOW="${
                autoCompactWindow === '100k'
                  ? '100000'
                  : autoCompactWindow === '150k'
                    ? '150000'
                    : '180000'
              }"`,
            ]
          : []),
        enable1mContext
          ? `Run 'claude --model claude-sonnet-4-6[1m]' (or append [1m] to any supported 1M context model).`
          : `Run 'claude' in any directory to start coding with ${BRAND.name} routing.`,
      ],
    },
    {
      id: 'cursor',
      name: 'Cursor IDE',
      category: 'ide',
      image: '/providers/cursor.png',
      description: 'AI-first code editor with OpenAI/Anthropic model support',
      color: '#3B82F6',
      configType: 'settings',
      instructions: [
        'Open Cursor Settings > Models.',
        `Under OpenAI API Key: enter your ${BRAND.name} API Key.`,
        `Click Override OpenAI Base URL and enter: ${localOrigin}/v1`,
        'Enable your favorite models in the Cursor model list.',
      ],
    },
    {
      id: 'cline',
      name: 'Cline',
      category: 'ide',
      image: '/providers/cline.png',
      description: 'Autonomous coding agent extension for VS Code',
      color: '#F97316',
      configType: 'settings',
      instructions: [
        'Open Cline extension settings in VS Code.',
        'Select API Provider: "OpenAI Compatible".',
        `Set Base URL: ${localOrigin}/v1`,
        `Set API Key: enter your ${BRAND.name} API Key.`,
        'Set Model ID: choose any configured model or combo.',
      ],
    },
    {
      id: 'antigravity',
      name: 'Antigravity MITM',
      category: 'mitm',
      image: '/providers/antigravity.png',
      description: 'Google Antigravity IDE proxy & tool uncloaking',
      color: '#4285F4',
      configType: 'mitm',
      instructions: [
        'Antigravity MITM intercepts Google Cloud Code PA traffic transparently.',
        `Point HTTP_PROXY or system proxy to ${BRAND.name} on port ${BRAND.port}.`,
        'All tools with _ide suffixes will be seamlessly uncloaked and routed to configured connections.',
      ],
    },
    {
      id: 'kiro',
      name: 'Kiro MITM',
      category: 'mitm',
      image: '/providers/kiro.png',
      description: 'Kiro AI IDE transparent request interception',
      color: '#A855F7',
      configType: 'mitm',
      instructions: [
        'Kiro MITM captures telemetry and auth token exchanges.',
        `Ensure Kiro network routing directs through ${BRAND.name} gateway.`,
      ],
    },
    {
      id: 'codex',
      name: 'OpenAI Codex CLI',
      category: 'cli',
      image: '/providers/codex.png',
      description: 'Command line coding assistant and OpenAI client',
      color: '#10B981',
      configType: 'env',
      envVars: {
        OPENAI_BASE_URL: `${localOrigin}/v1`,
        OPENAI_API_KEY: `sk-${BRAND.slug}-local-token`,
      },
      instructions: [
        `export OPENAI_BASE_URL="${localOrigin}/v1"`,
        `export OPENAI_API_KEY="<your-api-key>"`,
      ],
    },
    {
      id: 'copilot',
      name: 'GitHub Copilot',
      category: 'ide',
      image: '/providers/copilot.png',
      description: 'GitHub Copilot completions and chat forwarding',
      color: '#6366F1',
      configType: 'guide',
      instructions: [
        'Configurable via VS Code HTTP proxy settings.',
        `Set "http.proxy": "${localOrigin}" in VS Code settings.json.`,
      ],
    },
    {
      id: 'droid',
      name: 'Factory Droid',
      category: 'cli',
      image: '/providers/droid.png',
      description: 'Factory Droid automated software engineering CLI',
      color: '#EC4899',
      configType: 'env',
      envVars: {
        DROID_BASE_URL: `${localOrigin}/v1`,
        DROID_API_KEY: `sk-${BRAND.slug}-local-token`,
      },
      instructions: [
        `export DROID_BASE_URL="${localOrigin}/v1"`,
        `export DROID_API_KEY="<your-api-key>"`,
      ],
    },
    {
      id: 'devin',
      name: 'Devin CLI',
      category: 'cli',
      image: '/providers/devin-cli.png',
      description: 'Devin autonomous software engineer terminal CLI',
      color: '#14B8A6',
      configType: 'env',
      envVars: {
        DEVIN_BASE_URL: `${localOrigin}/v1`,
        DEVIN_API_KEY: `sk-${BRAND.slug}-local-token`,
      },
      instructions: [
        `export DEVIN_BASE_URL="${localOrigin}/v1"`,
        `export DEVIN_API_KEY="<your-api-key>"`,
      ],
    },
    {
      id: 'hermes',
      name: 'Hermes Agent',
      category: 'cli',
      image: '/providers/hermes.png',
      description: 'Hermes multi-step autonomous agent environment',
      color: '#F59E0B',
      configType: 'env',
      envVars: {
        HERMES_BASE_URL: `${localOrigin}/v1`,
        HERMES_API_KEY: `sk-${BRAND.slug}-local-token`,
      },
      instructions: [
        `export HERMES_BASE_URL="${localOrigin}/v1"`,
        `export HERMES_API_KEY="<your-api-key>"`,
      ],
    },
    {
      id: 'openclaw',
      name: 'Open Claw',
      category: 'cli',
      image: '/providers/openclaw.png',
      description: 'Open-source web scraping and agentic tool caller',
      color: '#8B5CF6',
      configType: 'env',
      instructions: [
        `export OPENCLAW_ENDPOINT="${localOrigin}/v1"`,
        `export OPENCLAW_API_KEY="<your-api-key>"`,
      ],
    },
    {
      id: 'kilo',
      name: 'Kilo Code',
      category: 'cli',
      image: '/providers/kilocode.png',
      description: 'Lightweight terminal coding assistant',
      color: '#06B6D4',
      configType: 'env',
      instructions: [
        `export KILO_BASE_URL="${localOrigin}/v1"`,
        `export KILO_API_KEY="<your-api-key>"`,
      ],
    },
    {
      id: 'grok-build',
      name: 'Grok Build',
      category: 'cli',
      image: '/providers/grok-cli.png',
      description: 'xAI Grok build and reasoning terminal suite',
      color: '#E11D48',
      configType: 'env',
      instructions: [
        `export GROK_BASE_URL="${localOrigin}/v1"`,
        `export GROK_API_KEY="<your-api-key>"`,
      ],
    },
    {
      id: 'opencode',
      name: 'OpenCode',
      category: 'cli',
      image: '/providers/opencode.png',
      description: 'Open source AI code engine with native completions',
      color: '#22C55E',
      configType: 'env',
      instructions: [
        `export OPENCODE_BASE_URL="${localOrigin}/v1"`,
        `export OPENCODE_API_KEY="<your-api-key>"`,
      ],
    },
    {
      id: 'cowork',
      name: 'Claude Cowork',
      category: 'ide',
      image: '/providers/claude.png',
      description: 'Claude Desktop MCP server and multi-agent coordination',
      color: '#D97757',
      configType: 'settings',
      instructions: [
        `Add ${BRAND.name} MCP servers to your claude_desktop_config.json.`,
        `Point MCP endpoints to ${localOrigin}/v1.`,
      ],
    },
    {
      id: 'roo',
      name: 'Roo Code',
      category: 'ide',
      image: '/providers/roo.png',
      description: 'Roo Code VS Code AI assistant',
      color: '#38BDF8',
      configType: 'settings',
      instructions: [
        'In Roo Code provider settings, select OpenAI Compatible.',
        `Base URL: ${localOrigin}/v1`,
        `API Key: enter your ${BRAND.name} key.`,
      ],
    },
    {
      id: 'continue',
      name: 'Continue.dev',
      category: 'ide',
      image: '/providers/continue.png',
      description: 'Open-source autopilot extension for VS Code & JetBrains',
      color: '#F43F5E',
      configType: 'settings',
      instructions: [
        'In ~/.continue/config.json, configure models with:',
        `"apiBase": "${localOrigin}/v1"`,
        '"apiKey": "<your-api-key>"',
      ],
    },
    {
      id: 'amp',
      name: 'Amp CLI',
      category: 'cli',
      image: '/providers/amp.png',
      color: '#F97316',
      description: `Sourcegraph Amp coding assistant CLI with ${BRAND.name} model aliases`,
      configType: 'guide',
      instructions: [
        `export OPENAI_BASE_URL="${localOrigin}/v1"`,
        `export OPENAI_API_KEY="<your-api-key>"`,
        `amp --model "gemini-2.5-pro"`,
      ],
    },
    {
      id: 'qwen',
      name: 'Qwen Code',
      category: 'cli',
      image: '/providers/qwen.png',
      color: '#10B981',
      description: 'Alibaba Qwen Code CLI: supports OpenAI, Anthropic & Gemini providers',
      configType: 'guide',
      instructions: [
        `Configure ~/.qwen/settings.json:`,
        `Set "selectedType": "openai", "baseUrl": "${localOrigin}/v1", "apiKey": "<your-api-key>"`,
      ],
    },
    {
      id: 'deepseek-tui',
      name: 'DeepSeek TUI',
      category: 'cli',
      image: '/providers/deepseek-tui.png',
      color: '#4D6BFE',
      description: 'DeepSeek Terminal Coding Agent (Rust TUI)',
      configType: 'env',
      instructions: [
        `Configure ~/.deepseek/config.toml:`,
        `Set provider to "openai" mode with base_url = "${localOrigin}/v1"`,
      ],
    },
    {
      id: 'jcode',
      name: 'jcode',
      category: 'cli',
      color: '#FF6B35',
      description: 'High-performance Rust-based coding agent harness',
      configType: 'env',
      instructions: [
        `export JCODE_BUSBAR_API_KEY="<your-api-key>"`,
        `Configure [[providers.busbar]] with base_url = "${localOrigin}/v1"`,
      ],
    },
    {
      id: 'opendesign',
      name: 'OpenDesign',
      category: 'cli',
      image: '/providers/opendesign.png',
      color: '#7C3AED',
      description: 'OpenDesign, an open-source design skills pack for agents',
      configType: 'guide',
      instructions: [
        `/plugin marketplace add manalkaff/opendesign`,
        `/plugin install opendesign@opendesign`,
        `Inherits host agent's model config via ${BRAND.name}.`,
      ],
    },
    {
      id: 'pi',
      name: 'Pi',
      category: 'cli',
      image: '/providers/pi.png',
      color: '#111827',
      description: `pi coding agent: point ~/.pi/agent/models.json at the ${BRAND.name} gateway`,
      configType: 'settings',
      instructions: [
        `Add a ${BRAND.name} provider to ~/.pi/agent/models.json (Windows: %USERPROFILE%\\.pi\\agent\\models.json):`,
        `{"providers":{"busbar":{"baseUrl":"${localOrigin}/v1","api":"openai-completions","apiKey":"${snippetApiKey}","models":[{"id":"kr/claude-sonnet-4.5","name":"${BRAND.slug} kr/claude-sonnet-4.5","reasoning":true,"contextWindow":200000,"maxTokens":64000}]}}}`,
        noApiKey
          ? `No API key exists yet. Open API Keys, create one, then reopen this card. Pasting the line as-is will send "${API_KEY_PLACEHOLDER}" upstream and get 401.`
          : `Run 'pi', then /model to pick the model. models.json is re-read without a restart.`,
        `If the model does not show up, set "api" to "openai-responses"; the gateway serves both lanes.`,
        `List every routable id with: curl -s ${localOrigin}/v1/models -H "Authorization: Bearer ${snippetApiKey}"`,
      ],
    },
    {
      id: 'omp',
      name: 'Oh My Pi',
      category: 'cli',
      color: '#7C3AED',
      image: '/providers/omp.png',
      description: 'omp coding agent: register the gateway in ~/.omp/agent/models.yml',
      configType: 'guide',
      instructions: [
        `Add a ${BRAND.name} provider to ~/.omp/agent/models.yml (profiles live in ~/.omp/profiles/<name>/agent/):`,
        `providers:\n  busbar:\n    baseUrl: ${localOrigin}/v1\n    api: openai-completions\n    authHeader: true\n    apiKey: BUSBAR_API_KEY\n    models:\n      - id: kr/claude-sonnet-4.5\n        name: ${BRAND.slug} kr/claude-sonnet-4.5\n        reasoning: true\n        contextWindow: 200000\n        maxTokens: 64000`,
        noApiKey
          ? `No API key exists yet. Open API Keys, create one, then reopen this card; BUSBAR_API_KEY has to be set to that key before 'omp' can authenticate.`
          : `export BUSBAR_API_KEY="${snippetApiKey}" before starting 'omp': the key is read from the environment first, and an unset variable is sent as its literal name.`,
        `Run 'omp', then /model to select the model. 'omp models' lists everything the gateway exposes.`,
        `Use api: openai-responses instead if a model does not stream correctly over Chat Completions.`,
      ],
    },
    {
      id: 'crush',
      name: 'Crush',
      category: 'cli',
      image: '/providers/crush.png',
      color: '#8B5CF6',
      description: 'Crush AI terminal agent: configure ~/.config/crush/crush.json',
      configType: 'guide',
      instructions: [
        `Add ${BRAND.name} to your Crush config in ~/.config/crush/crush.json:`,
        `{"providers":{"busbar":{"type":"openai-compat","base_url":"${localOrigin}/v1","api_key":"${snippetApiKey}","models":["claude-sonnet-4-6"]}}}`,
        noApiKey
          ? `No API key exists yet. Create one in API Keys first, then update "api_key".`
          : `Point your active model to busbar in crush.json or pass --provider busbar on startup.`,
        `List available models: curl -s ${localOrigin}/v1/models -H "Authorization: Bearer ${snippetApiKey}"`,
      ],
    },
    {
      id: 'forge',
      name: 'Forge',
      category: 'cli',
      image: '/providers/forge.png',
      color: '#F97316',
      description: 'Forge AI coding CLI: configure ~/.forge/config.toml',
      configType: 'guide',
      instructions: [
        `Configure ${BRAND.name} endpoint under the [openai] section in ~/.forge/config.toml:`,
        `[openai]\nbase_url = "${localOrigin}/v1"\napi_key = "${snippetApiKey}"`,
        noApiKey
          ? `No API key exists yet. Create one in API Keys first, then update api_key.`
          : `Run 'forge' to start working with models routed through ${BRAND.name}.`,
        `Optionally override model via --model flag or config.toml default_model setting.`,
      ],
    },
    {
      id: 'smelt',
      name: 'Smelt',
      category: 'cli',
      image: '/providers/smelt.svg',
      color: '#E11D48',
      description: 'Smelt terminal coding agent: configure ~/.smelt/config.json',
      configType: 'guide',
      instructions: [
        `Add ${BRAND.name} gateway configuration to ~/.smelt/config.json:`,
        `{"baseUrl":"${localOrigin}/v1","apiKey":"${snippetApiKey}","_managedBy":"busbar"}`,
        noApiKey
          ? `No API key exists yet. Create one in API Keys first, then update "apiKey".`
          : `Launch 'smelt' in your workspace directory to begin.`,
        `Compatible with standard OpenAI completions and Responses endpoints.`,
      ],
    },
    {
      id: 'codewhale',
      name: 'CodeWhale',
      category: 'cli',
      image: '/providers/codewhale.svg',
      color: '#06B6D4',
      description: 'CodeWhale terminal developer suite: configure ~/.codewhale/config.toml',
      configType: 'guide',
      instructions: [
        `Add ${BRAND.name} endpoint under [openai] in ~/.codewhale/config.toml:`,
        `[openai]\nbase_url = "${localOrigin}/v1"\napi_key = "${snippetApiKey}"`,
        noApiKey
          ? `No API key exists yet. Create one in API Keys first, then update api_key.`
          : `Run 'codewhale' to begin terminal-assisted coding workflows.`,
        `Verify connection with: codewhale check`,
      ],
    },
  ])
  let filteredTools = $derived(
    toolsCatalog.filter((tool) => {
      const matchCategory = activeCategory === 'all' || tool.category === activeCategory
      const matchSearch =
        !searchQuery.trim() ||
        tool.name.toLowerCase().includes(searchQuery.toLowerCase()) ||
        tool.description.toLowerCase().includes(searchQuery.toLowerCase())
      return matchCategory && matchSearch
    })
  )

  let effectiveApiKey = $derived(apiKeys[0]?.key || '')

  function copyText(text: string, id: string) {
    copyToClipboard(text)
    copiedSnippetId = id
    setTimeout(() => {
      if (copiedSnippetId === id) copiedSnippetId = null
    }, 2000)
  }

  function getToolStatus(toolId: string) {
    const s = statuses[toolId]
    if (!s) {
      return { label: 'Guide', cls: 'bg-blue-500/10 text-blue-600 dark:text-blue-400 border-blue-500/20' }
    }
    if (s.installed) {
      if (s.hasBusbar) {
        return { label: 'Connected', cls: 'bg-success/10 text-success border-success/20' }
      }
      return { label: 'Not configured', cls: 'bg-warning/10 text-warning border-warning/20' }
    }
    return { label: 'Not installed', cls: 'bg-surface-2 text-text-subtle border-border' }
  }
</script>

<div class="flex flex-col gap-6">
  <!-- SEARCH & CATEGORY FILTER TABS -->
  <div class="flex flex-col sm:flex-row items-center justify-between gap-3">
    <!-- Category Tabs -->
    <div class="flex items-center gap-1.5 overflow-x-auto rounded-control border border-border p-0.5 w-full sm:w-auto">
      <button
        type="button"
        onclick={() => (activeCategory = 'all')}
        class="flex-1 sm:flex-initial px-3 h-8 whitespace-nowrap rounded-sm text-xs font-medium transition cursor-pointer {activeCategory === 'all'
          ? 'bg-strip text-on-strip'
          : 'text-text-muted hover:text-text-main'}"
      >
        All Tools ({toolsCatalog.length})
      </button>
      <button
        type="button"
        onclick={() => (activeCategory = 'cli')}
        class="flex-1 sm:flex-initial px-3 h-8 whitespace-nowrap rounded-sm text-xs font-medium transition cursor-pointer {activeCategory === 'cli'
          ? 'bg-strip text-on-strip'
          : 'text-text-muted hover:text-text-main'}"
      >
        CLI Agents
      </button>
      <button
        type="button"
        onclick={() => (activeCategory = 'ide')}
        class="flex-1 sm:flex-initial px-3 h-8 whitespace-nowrap rounded-sm text-xs font-medium transition cursor-pointer {activeCategory === 'ide'
          ? 'bg-strip text-on-strip'
          : 'text-text-muted hover:text-text-main'}"
      >
        IDE & Editors
      </button>
      <button
        type="button"
        onclick={() => (activeCategory = 'mitm')}
        class="flex-1 sm:flex-initial px-3 h-8 whitespace-nowrap rounded-sm text-xs font-medium transition cursor-pointer {activeCategory === 'mitm'
          ? 'bg-strip text-on-strip'
          : 'text-text-muted hover:text-text-main'}"
      >
        MITM Proxies
      </button>
    </div>

    <div class="flex w-full items-center gap-2 sm:w-auto">
    <!-- Search Input -->
    <div class="relative w-full sm:w-64">
      <span class="material-symbols-outlined text-[18px] text-text-muted absolute left-3 top-1/2 -translate-y-1/2" aria-hidden="true">search</span>
      <input
        type="text"
        bind:value={searchQuery}
        placeholder="Filter tools"
        class="h-9 w-full pl-9 pr-3 rounded-control text-xs text-text-main border border-field bg-surface"
      />
    </div>
    <button
      type="button"
      onclick={loadStatuses}
      disabled={isLoading}
      class="flex h-9 shrink-0 cursor-pointer items-center gap-1.5 whitespace-nowrap rounded-control border border-border px-3 text-xs font-semibold text-text-main transition-colors hover:bg-surface-2"
    >
      <span class="material-symbols-outlined text-[16px] {isLoading ? 'animate-spin text-brand-500' : 'text-text-muted'}" aria-hidden="true">refresh</span>
      <span>Scan installed tools</span>
    </button>
    </div>
  </div>

  {#if statusError && statusesLoaded}
    <p class="text-xs text-danger" role="alert">{statusError}</p>
  {/if}

  <!-- TOOLS GRID -->
  {#if isLoading && !statusesLoaded && showInitialSkeleton}
    <Skeleton variant="grid" rows={6} />
  {:else if isLoading && !statusesLoaded}
    <div class="min-h-72" aria-busy="true"><span class="sr-only">Loading</span></div>
  {:else if statusError && !statusesLoaded}
    <div class="flex items-center justify-between gap-3 border border-danger/30 bg-surface p-4 text-sm" role="alert">
      <p class="text-text-muted">{statusError}</p>
      <button type="button" class="rounded-control border border-border px-3 py-2 text-xs" disabled={isLoading} onclick={loadStatuses}>Retry</button>
    </div>
  {:else}
  <div class="grid grid-cols-1 gap-px sm:grid-cols-2 lg:grid-cols-3">
    {#each filteredTools as tool (tool.id)}
      {@const status = getToolStatus(tool.id)}
      <div
        role="button"
        tabindex="0"
        onclick={() => (selectedTool = tool)}
        onkeydown={(e) => e.key === 'Enter' && (selectedTool = tool)}
        class="flex cursor-pointer flex-col justify-between gap-3 bg-surface p-4 outline outline-border-subtle transition-colors hover:bg-surface-2 focus-visible:relative focus-visible:z-10 focus-visible:outline-2 focus-visible:outline-primary"
      >
        <div class="space-y-2">
          <!-- Top Row: Icon, Name, Status Badge -->
          <div class="flex items-start justify-between gap-2">
            <div class="flex items-center gap-3">
              <div class="size-10 rounded flex items-center justify-center shrink-0 overflow-hidden border border-border-subtle bg-surface p-1">
                {#if tool.image}
                  <img
                    src={tool.image}
                    alt=""
                    class="size-8 object-contain rounded-lg {needsLogoPlate(tool.image) ? 'logo-plate' : ''}"
                    onerror={(e) => {
                      const img = e.currentTarget as HTMLElement
                      img.style.display = 'none'
                      const fallback = img.nextElementSibling as HTMLElement
                      if (fallback) fallback.style.display = 'flex'
                    }}
                    loading="lazy"
                    decoding="async"
                  />
                  <div
                    class="size-8 rounded-lg hidden items-center justify-center font-bold text-white text-xs shadow-sm"
                    style="background-color: {tool.color}"
                  >
                    {tool.name.slice(0, 2).toUpperCase()}
                  </div>
                {:else if tool.icon}
                  <span class="material-symbols-outlined text-[24px]" style="color: {tool.color}">
                    {tool.icon}
                  </span>
                {:else}
                  <div
                    class="size-8 rounded-lg flex items-center justify-center font-bold text-white text-xs shadow-sm"
                    style="background-color: {tool.color}"
                  >
                    {tool.name.slice(0, 2).toUpperCase()}
                  </div>
                {/if}
              </div>
              <div>
                <h3 class="text-sm font-semibold text-text-main">
                  {tool.name}
                </h3>
                <span class="text-xs text-text-muted">{CATEGORY_LABELS[tool.category] ?? tool.category}</span>
              </div>
            </div>

            <span class="text-2xs font-semibold px-2 py-0.5 rounded border shrink-0 {status.cls}">
              {status.label}
            </span>
          </div>

          <p class="text-xs text-text-muted line-clamp-2 leading-relaxed">
            {tool.description}
          </p>
        </div>

        <div class="flex items-center justify-between text-xs">
          <button
            type="button"
            onclick={() => (selectedTool = tool)}
            class="inline-flex h-10 cursor-pointer items-center rounded-control border border-border px-3 text-xs font-semibold text-text-main transition-colors hover:border-text-subtle sm:h-8"
          >
            <span>Configure</span>
          </button>

          <span class="text-xs text-text-subtle">
            {tool.configType === 'env' ? 'Environment' : tool.configType === 'mitm' ? 'Transparent' : 'Settings UI'}
          </span>
          {#if tool.url}
            <a
              href={tool.url}
              target="_blank"
              rel="noreferrer"
              aria-label="{tool.name} repository"
              onclick={(e) => e.stopPropagation()}
              onkeydown={(e) => e.stopPropagation()}
              class="inline-flex items-center gap-1 rounded text-2xs font-semibold text-brand-500 hover:text-brand-600 focus:outline-none focus-visible:ring-2 focus-visible:ring-brand-500/50"
            >
              GitHub
              <span class="material-symbols-outlined text-[14px]" aria-hidden="true">open_in_new</span>
            </a>
          {/if}
        </div>
      </div>
    {/each}
  </div>
  {/if}
</div>

<!-- MODAL: Tool Configuration Detail -->
{#if selectedTool}
  {@const status = getToolStatus(selectedTool.id)}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) selectedTool = null
    }}
  >
    <div class="w-full max-w-xl p-6 rounded-2xl bg-surface border border-border shadow-2xl space-y-5">
      <!-- Modal Header -->
      <div class="flex items-start justify-between pb-3 border-b border-border">
        <div class="flex items-center gap-3">
          <div class="size-12 rounded flex items-center justify-center shrink-0 overflow-hidden border border-border-subtle bg-surface p-1.5">
            {#if selectedTool.image}
              <img
                src={selectedTool.image}
                alt=""
                class="size-9 object-contain rounded-lg {needsLogoPlate(selectedTool.image) ? 'logo-plate' : ''}"
                onerror={(e) => {
                  const img = e.currentTarget as HTMLElement
                  img.style.display = 'none'
                  const fallback = img.nextElementSibling as HTMLElement
                  if (fallback) fallback.style.display = 'flex'
                }}
                loading="lazy"
                decoding="async"
              />
              <div
                class="size-9 rounded-lg hidden items-center justify-center font-bold text-white text-sm shadow-sm"
                style="background-color: {selectedTool.color}"
              >
                {selectedTool.name.slice(0, 2).toUpperCase()}
              </div>
            {:else if selectedTool.icon}
              <span class="material-symbols-outlined text-[28px]" style="color: {selectedTool.color}">
                {selectedTool.icon}
              </span>
            {:else}
              <div
                class="size-9 rounded-lg flex items-center justify-center font-bold text-white text-sm shadow-sm"
                style="background-color: {selectedTool.color}"
              >
                {selectedTool.name.slice(0, 2).toUpperCase()}
              </div>
            {/if}
          </div>
          <div>
            <h3 class="text-base font-bold text-text-main flex items-center gap-2">
              <span>{selectedTool.name}</span>
              <span class="text-2xs font-semibold px-2 py-0.5 rounded border {status.cls}">
                {status.label}
              </span>
            </h3>
            <p class="text-xs text-text-muted">{selectedTool.description}</p>
            {#if selectedTool.url}
              <a
                href={selectedTool.url}
                target="_blank"
                rel="noreferrer"
                class="mt-1 inline-flex items-center gap-1 rounded text-xs font-semibold text-brand-500 hover:text-brand-600 focus:outline-none focus-visible:ring-2 focus-visible:ring-brand-500/50"
              >
                {selectedTool.name} repository
                <span class="material-symbols-outlined text-[14px]" aria-hidden="true">open_in_new</span>
              </a>
            {/if}
          </div>
        </div>

        <button
          type="button"
          onclick={() => (selectedTool = null)}
          class="text-text-muted hover:text-text-main cursor-pointer"
        >
          <span class="material-symbols-outlined text-[18px]" aria-hidden="true">close</span>
        </button>
      </div>

      <!-- Hermes has per-profile settings the generic env snippet cannot express. -->
      {#if selectedTool.id === 'hermes'}
        <HermesToolCard installed={!!statuses.hermes?.installed} {apiKeys} />
      {:else if ADAPTER_SUPPORTED_TOOLS.has(selectedTool.id)}
        <CliToolConfigForm
          toolId={selectedTool.id}
          toolName={selectedTool.name}
          {apiKeys}
          installed={!!statuses[selectedTool.id]?.installed}
          hasBusbar={!!statuses[selectedTool.id]?.hasBusbar}
          envVars={selectedTool.envVars}
          instructions={selectedTool.instructions}
          onStatusChange={loadStatuses}
        />
      {:else}
        <!-- Quick Copy Snippet (if env variables available) -->
        {#if selectedTool.envVars}
          <div class="space-y-2">
            <div class="flex items-center justify-between">
              <span class="text-xs font-bold text-text-main">One-Click Environment Setup</span>
              <button
                type="button"
                onclick={() => {
                  const lines = Object.entries(selectedTool?.envVars || {})
                    .map(([k, v]) => `export ${k}="${k.includes('KEY') ? snippetApiKey : v}"`)
                    .join('\n')
                  copyText(lines, 'all-env')
                }}
                class="flex items-center gap-1 text-xs font-semibold text-brand-500 hover:opacity-80 cursor-pointer"
              >
                {#if copiedSnippetId === 'all-env'}
                  <span class="material-symbols-outlined text-[16px] text-success" aria-hidden="true">check</span>
                  <span>Copied!</span>
                {:else}
                  <span class="material-symbols-outlined text-[16px]" aria-hidden="true">content_copy</span>
                  <span>Copy Export Commands</span>
                {/if}
              </button>
            </div>

            <div class="p-3 rounded-xl bg-bg border border-border font-mono text-xs text-text-main space-y-1.5 select-all">
              {#each Object.entries(selectedTool.envVars) as [key, val]}
                <div class="flex items-center justify-between gap-2">
                  <span class="text-text-muted">export {key}="<span class="text-brand-400">{key.includes('KEY') ? snippetApiKey : val}</span>"</span>
                  <button
                    type="button"
                    onclick={() => copyText(`export ${key}="${key.includes('KEY') ? snippetApiKey : val}"`, key)}
                    class="p-1 text-text-subtle hover:text-text-main cursor-pointer"
                    title="Copy single variable"
                  >
                    {#if copiedSnippetId === key}
                      <span class="material-symbols-outlined text-[14px] text-success" aria-hidden="true">check</span>
                    {:else}
                      <span class="material-symbols-outlined text-[14px]" aria-hidden="true">content_copy</span>
                    {/if}
                  </button>
                </div>
              {/each}
            </div>
          </div>
        {/if}

        <!-- Step-by-Step Instructions -->
        {#if selectedTool.instructions}
          <div class="space-y-2">
            <span class="text-xs font-bold text-text-main">Setup Instructions</span>
            <div class="space-y-2 text-xs">
              {#each selectedTool.instructions as step, idx}
                <div class="flex items-start gap-2.5 p-2.5 rounded-lg bg-surface-2 border border-border/60">
                  <span class="w-5 h-5 rounded-full bg-brand-500/10 text-brand-500 font-bold flex items-center justify-center text-2xs shrink-0 mt-0.5">
                    {idx + 1}
                  </span>
                  <span class="text-text-muted leading-relaxed select-text flex-1">
                    {step}
                  </span>
                </div>
              {/each}
            </div>
          </div>
        {/if}
      {/if}

      <!-- Footer -->
      <div class="flex items-center justify-between pt-3 border-t border-border">
        <div class="flex items-center gap-1.5 text-xs text-text-subtle font-mono">
          <span class="material-symbols-outlined text-[16px] text-text-muted" aria-hidden="true">key</span>
          <span>Active Token: {noApiKey ? 'none created' : `${effectiveApiKey.slice(0, 10)}••••`}</span>
        </div>

        <button
          type="button"
          onclick={() => (selectedTool = null)}
          class="py-2 px-5 rounded-lg bg-brand-500 hover:bg-brand-600 text-white font-semibold text-xs transition cursor-pointer"
        >
          Done
        </button>
      </div>
    </div>
  </div>
{/if}
