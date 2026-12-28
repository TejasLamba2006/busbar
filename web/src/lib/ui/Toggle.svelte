<script lang="ts">
  // Port of decolua/9router src/shared/components/Toggle.js (switch)
  let {
    checked = false,
    disabled = false,
    label = 'Toggle',
    title = '',
    size = 'md',
    onChange,
    onchange
  }: {
    checked?: boolean
    disabled?: boolean
    label?: string
    title?: string
    size?: 'sm' | 'md'
    onChange?: (value: boolean) => void
    onchange?: (value: boolean) => void
  } = $props()
</script>

<button
  type="button"
  role="switch"
  aria-checked={checked}
  aria-label={label}
  {title}
  {disabled}
  onclick={() => {
    const fn = onChange || onchange
    fn?.(!checked)
  }}
  class="tap-target relative inline-flex shrink-0 {size === 'sm' ? 'h-4 w-7' : 'h-5 w-9'} cursor-pointer items-center rounded-sm transition-colors disabled:cursor-not-allowed disabled:opacity-50 {checked
    ? 'bg-strip'
    : 'bg-zinc-400'}"
>
  <span
    class="inline-block {size === 'sm' ? 'h-3 w-2.5' : 'h-4 w-3'} rounded-[1px] transition-transform {checked ? 'bg-on-strip' : 'bg-text-muted'} {checked
      ? size === 'sm'
        ? 'translate-x-4'
        : 'translate-x-[22px]'
      : 'translate-x-0.5'}"
  ></span>
</button>
