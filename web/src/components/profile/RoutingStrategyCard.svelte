<script lang="ts">
  import SettingsSection from '../../lib/ui/SettingsSection.svelte'
  import SettingRow from '../../lib/ui/SettingRow.svelte'
  import Toggle from '../../lib/ui/Toggle.svelte'

  interface Props {
    fallbackStrategy: string
    stickyRoundRobinLimit: number
    comboStrategy: string
    comboMemberAttemptCap: number
    totalRequestTimeoutMs: number
    forceFallback: boolean
    qoderCheckin: boolean
    minimaxCheckin: boolean
    codexPlanOrderEnabled: boolean
    codexPlanOrderTiers: string[]
    onDirty?: () => void
  }

  let {
    fallbackStrategy = $bindable(),
    stickyRoundRobinLimit = $bindable(),
    comboStrategy = $bindable(),
    comboMemberAttemptCap = $bindable(),
    totalRequestTimeoutMs = $bindable(),
    forceFallback = $bindable(),
    qoderCheckin = $bindable(),
    minimaxCheckin = $bindable(),
    codexPlanOrderEnabled = $bindable(),
    codexPlanOrderTiers = $bindable(),
    onDirty,
  }: Props = $props()

  function markUnsaved() {
    onDirty?.()
  }
</script>

<SettingsSection id="routing" title="Default Routing Strategy" help="How a request picks an account, and when it moves on to the next one.">
  <SettingRow label="Connection Fallback Strategy" for="fallback-strat">
    <select id="fallback-strat" bind:value={fallbackStrategy} class="field-control">
      <option value="failover">Failover (Try next on error/rate-limit)</option>
      <option value="round-robin">Round Robin (Distribute requests across all connections)</option>
      <option value="least-busy">Least Busy (Send each request to the least-loaded connection)</option>
      <option value="sticky-round-robin">Sticky Round-Robin (Keep active connection up to limit)</option>
    </select>
  </SettingRow>
  {#if fallbackStrategy === 'sticky-round-robin'}
    <SettingRow
      label="Sticky Request Limit"
      for="sticky-limit"
      help="Number of consecutive requests routed to the same credential before rotating."
    >
      <input id="sticky-limit" type="number" bind:value={stickyRoundRobinLimit} min="1" max="100" class="field-control" />
    </SettingRow>
  {/if}
  <SettingRow label="Combo Routing Mode" for="combo-strat">
    <select id="combo-strat" bind:value={comboStrategy} class="field-control">
      <option value="first-model">First Model (Always try primary model first)</option>
      <option value="round-robin">Round Robin (Rotate starting model)</option>
    </select>
  </SettingRow>
  <SettingRow label="Combo Member Attempt Cap" for="combo-member-cap">
    {#snippet help()}
      How many failed accounts one combo member may spend before the combo moves to its next model.
      <strong>0 (default) means off</strong>: the member tries every account it has. <strong>3</strong> is the suggested
      value when you turn it on, and 10 is the most.
    {/snippet}
    <input id="combo-member-cap" type="number" bind:value={comboMemberAttemptCap} min="0" max="10" class="field-control" />
  </SettingRow>
  <SettingRow label="Total Request Timeout (ms)" for="total-request-timeout">
    {#snippet help()}
      How long one chat request may run end to end, headers plus body. <strong>0 (default) means off.</strong> It reclaims
      a provider that hangs. Reasoning models can stream for many minutes, so keep it well above any real answer. A request
      it stops fails with HTTP 504.
    {/snippet}
    <input id="total-request-timeout" type="number" bind:value={totalRequestTimeoutMs} min="0" step="1000" class="field-control" />
  </SettingRow>
  <SettingRow label="Force fallback" layout="switch">
    {#snippet help()}
      When every account is cooling down, send the request through the one that frees up first instead of failing. The
      provider can still reject it.
    {/snippet}
    <Toggle checked={forceFallback} label="Force Fallback (all accounts cooling down)" onChange={(v: boolean) => (forceFallback = v)} />
  </SettingRow>
  <SettingRow label="Qoder daily credit check-in" layout="switch">
    {#snippet help()}
      Claim Qoder and Qoder CN daily credits automatically every 30 minutes. Last result per account is available at
      <code>GET /api/qoder/checkins</code>.
    {/snippet}
    <Toggle checked={qoderCheckin} label="Qoder daily credit check-in" onChange={(v: boolean) => (qoderCheckin = v)} />
  </SettingRow>
  <SettingRow label="MiniMax Code daily check-in" layout="switch">
    {#snippet help()}
      Claim MiniMax Code daily check-in credits automatically every 30 minutes. Last result per account is available at
      <code>GET /api/minimax/checkins</code>.
    {/snippet}
    <Toggle checked={minimaxCheckin} label="MiniMax Code daily check-in" onChange={(v: boolean) => (minimaxCheckin = v)} />
  </SettingRow>
  <SettingRow label="Codex plan order" layout="switch">
    {#snippet help()}
      Rank eligible Codex connections by the tier order below before the manual priority order.
      <strong>Off (default) changes nothing.</strong> While on, it replaces the rotation strategy for Codex. Explicit pins
      and session affinity still win, and stored priorities are never rewritten.
    {/snippet}
    <Toggle checked={codexPlanOrderEnabled} label="Codex plan order" onChange={(v: boolean) => (codexPlanOrderEnabled = v)} />
  </SettingRow>
  {#if codexPlanOrderEnabled}
    <SettingRow label="Codex tier order (most preferred first)" for="codex-plan-order-tiers">
      {#snippet help()}
        Comma-separated tiers. Known tiers: <code>free</code>, <code>plus</code>, <code>pro</code>, <code>team</code>,
        <code>enterprise</code>, <code>edu</code>, and <code>go</code> for accounts whose own stored plan says so. Tiers you
        leave out stay eligible and rank after the listed ones, in manual order.
      {/snippet}
      <input
        id="codex-plan-order-tiers"
        type="text"
        value={codexPlanOrderTiers.join(', ')}
        onchange={(e: Event) => {
          const raw = (e.currentTarget as HTMLInputElement).value
          codexPlanOrderTiers = raw
            .split(',')
            .map((t) => t.trim().toLowerCase())
            .filter((t) => t.length > 0)
          markUnsaved()
        }}
        placeholder="pro, plus, free"
        class="field-control"
      />
    </SettingRow>
  {/if}
</SettingsSection>
