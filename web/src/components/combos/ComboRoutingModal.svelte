<!-- Advanced routing settings of one combo. Each change saves at once. -->
<script lang="ts">
  import type { Combo } from '../../api/client'
  import Modal from '../../lib/ui/Modal.svelte'
  import {
    BUDGET_CALLS_HELP,
    BUDGET_WINDOW_HELP,
    budgetWindowMsToMinutes,
    effectiveComboStrategy,
    getComboModels,
    MAX_BUDGET_CALLS,
    MAX_BUDGET_WINDOW_MINUTES,
    MAX_FIRST_TOKEN_TIMEOUT_SECONDS,
    RESPONSE_TIMEOUT_HELP,
    secondsToTimeoutMs,
    smartPolicyLabel,
    timeoutMsToSeconds,
    type ComboStrategyInfo
  } from './types'

  interface Props {
    combo: Combo | null
    strategyInfo?: ComboStrategyInfo
    globalStrategy?: string | null
    error?: string
    onClose: () => void
    onSetResponseTimeout: (combo: Combo, timeoutMs: number) => void
    onToggleStoredOrder: (combo: Combo, respect: boolean) => void
    /** 0 clears the ceiling. */
    onSetBudgetCalls: (combo: Combo, budgetCalls: number) => void
    /** 0 clears the window so the backend default applies. */
    onSetBudgetWindow: (combo: Combo, windowMs: number) => void
    onSetContextWindowMode: (combo: Combo, mode: 'min' | 'max' | 'custom') => void
    onSetContextWindow: (combo: Combo, contextWindow: number) => void
    onOpenJudgePicker: (combo: Combo) => void
    onClearJudge: (comboName: string) => void
    onOpenRouterPicker: (combo: Combo) => void
    onOpenPolicyModal: (combo: Combo) => void
  }

  let {
    combo,
    strategyInfo = {},
    globalStrategy = null,
    error = '',
    onClose,
    onSetResponseTimeout,
    onToggleStoredOrder,
    onSetBudgetCalls,
    onSetBudgetWindow,
    onSetContextWindowMode,
    onSetContextWindow,
    onOpenJudgePicker,
    onClearJudge,
    onOpenRouterPicker,
    onOpenPolicyModal,
  }: Props = $props()

  let strategy = $derived(effectiveComboStrategy(strategyInfo.fallbackStrategy, globalStrategy))
  // These rank the models themselves, so the stored order flag does nothing.
  let ranksModels = $derived(['smart', 'cascade', 'tokenmaxxing', 'expiry-first'].includes(strategy))
  let firstModel = $derived(combo ? getComboModels(combo)[0] : undefined)
  let timeoutSeconds = $derived(timeoutMsToSeconds(strategyInfo.firstTokenTimeoutMs))
  let budgetWindowMinutes = $derived(budgetWindowMsToMinutes(strategyInfo.budgetWindowMs))

  const field = 'h-10 w-28 rounded-control border border-field bg-surface px-2 text-sm text-text-main sm:h-9'
  const row = 'flex min-h-10 flex-wrap items-center justify-between gap-2 text-sm text-text-main'
  const pick = 'inline-flex min-h-10 min-w-0 max-w-full items-center gap-1 rounded-control border border-border px-2.5 text-xs text-text-main hover:bg-surface-2 sm:min-h-9'

  function handleResponseTimeoutChange(e: Event) {
    const input = e.currentTarget as HTMLInputElement
    const timeoutMs = secondsToTimeoutMs(input.value)
    if (!combo || !input.reportValidity() || timeoutMs === null) return
    onSetResponseTimeout(combo, timeoutMs)
  }

  /** Blank is 0. Returns null for a value the field must not save. */
  function wholeNumber(e: Event, min: number, max: number): number | null {
    const input = e.currentTarget as HTMLInputElement
    if (!input.reportValidity()) return null
    const raw = input.value.trim()
    if (raw === '') return 0
    const n = Number(raw)
    return Number.isSafeInteger(n) && n >= min && n <= max ? n : null
  }

  // Blank calls is "Off", never 1, which would withhold the combo at once.
  function handleBudgetCallsChange(e: Event) {
    const calls = wholeNumber(e, 0, MAX_BUDGET_CALLS)
    if (combo && calls !== null) onSetBudgetCalls(combo, calls)
  }

  // Blank window is "backend default" and is cleared, not stored as 0.
  function handleBudgetWindowChange(e: Event) {
    const minutes = wholeNumber(e, 1, MAX_BUDGET_WINDOW_MINUTES)
    if (combo && minutes !== null) onSetBudgetWindow(combo, minutes * 60000)
  }

  function handleContextWindowChange(e: Event) {
    const tokens = wholeNumber(e, 0, Number.MAX_SAFE_INTEGER)
    if (combo && tokens !== null) onSetContextWindow(combo, tokens)
  }
</script>

<Modal isOpen={!!combo} {onClose} title="Advanced routing">
  {#if combo}
    <div class="grid gap-3">
      <code class="wrap-anywhere font-mono text-sm font-medium text-text-main">{combo.name}</code>
      {#if error}<p class="text-xs text-danger" role="alert">{error}</p>{/if}

      {#if !ranksModels}
        <label class="{row} cursor-pointer" title="Skip the rotation strategy and try models in the order shown. A request that needs vision still floats a capable model to the front.">
          <span>Respect stored order</span>
          <input
            type="checkbox"
            checked={strategyInfo.respectStoredOrder === true}
            onchange={(e) => onToggleStoredOrder(combo, e.currentTarget.checked)}
            class="size-[18px] cursor-pointer accent-brand-500"
          />
        </label>
      {/if}

      <label class={row} title={RESPONSE_TIMEOUT_HELP}>
        <span>Response timeout (seconds)</span>
        <input type="number" min="0" max={MAX_FIRST_TOKEN_TIMEOUT_SECONDS} step="any" placeholder="Off" aria-label="Model response timeout in seconds" value={timeoutSeconds || ''} onchange={handleResponseTimeoutChange} class={field} />
      </label>

      <label class={row} title={BUDGET_CALLS_HELP}>
        <span>Call budget (requests)</span>
        <input type="number" min="0" max={MAX_BUDGET_CALLS} step="1" placeholder="Off" aria-label="Requests per window for this combo" value={strategyInfo.budgetCalls || ''} onchange={handleBudgetCallsChange} class={field} />
      </label>

      {#if strategyInfo.budgetCalls}
        <label class={row} title={BUDGET_WINDOW_HELP}>
          <span>Budget window (minutes)</span>
          <input type="number" min="1" max={MAX_BUDGET_WINDOW_MINUTES} step="1" placeholder="60" aria-label="Budget window in minutes" value={budgetWindowMinutes} onchange={handleBudgetWindowChange} class={field} />
        </label>
      {/if}

      <label class={row} title="How this combo advertises its context window in /v1/models. min promises only what every seat can serve; max advertises the widest seat window; custom advertises the explicit window below regardless of what the seats report.">
        <span>Window mode</span>
        <select
          value={strategyInfo.contextWindowMode || 'min'}
          onchange={(e) => onSetContextWindowMode(combo, e.currentTarget.value as 'min' | 'max' | 'custom')}
          class="{field} cursor-pointer"
        >
          <option value="min">min</option>
          <option value="max">max</option>
          <option value="custom">custom</option>
        </select>
      </label>

      {#if strategyInfo.contextWindowMode === 'custom'}
        <label class={row} title="Explicit context window this combo advertises. Zero or blank means unset and falls back to min.">
          <span>Context window (tokens)</span>
          <input type="number" min="0" step="1" placeholder="0" aria-label="Explicit context window in tokens" value={strategyInfo.contextWindow || ''} onchange={handleContextWindowChange} class={field} />
        </label>
      {/if}

      {#if strategy === 'fusion'}
        <div class={row}>
          <span>Judge</span>
          <span class="flex min-w-0 items-center gap-1">
            <button type="button" class={pick} onclick={() => onOpenJudgePicker(combo)} title="Pick the model that fuses panel answers">
              <span class="wrap-anywhere font-mono">{strategyInfo.judgeModel || `Auto: ${firstModel || 'first model'}`}</span>
            </button>
            {#if strategyInfo.judgeModel}
              <button type="button" onclick={() => onClearJudge(combo.name)} aria-label="Reset judge to Auto" title="Reset judge to Auto" class="inline-flex size-10 shrink-0 items-center justify-center rounded-lg text-text-muted hover:text-danger sm:size-9">
                <span class="material-symbols-outlined text-[16px]" aria-hidden="true">close</span>
              </button>
            {/if}
          </span>
        </div>
      {/if}

      {#if strategy === 'smart'}
        <div class={row}>
          <span>Router</span>
          <button type="button" class={pick} onclick={() => onOpenRouterPicker(combo)} title="Pick the System One model that decides model routing">
            <span class="wrap-anywhere font-mono">{strategyInfo.routerModel || 'Auto: oc/jev-1.13-free'}</span>
          </button>
        </div>
        <div class={row}>
          <span>Router policy</span>
          <button type="button" class={pick} onclick={() => onOpenPolicyModal(combo)} title="Configure routing policy and prompt cache retention">
            {smartPolicyLabel(strategyInfo)}
          </button>
        </div>
      {/if}
    </div>
  {/if}
</Modal>
