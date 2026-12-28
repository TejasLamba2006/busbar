<script lang="ts">
  /** The Busbar mark: three taps and a copper strip bent into a B. Drawn for 24px. */
  let { class: klass = 'size-6' }: { class?: string } = $props()
</script>

<svg viewBox="0 0 24 24" class="shrink-0 {klass}" aria-hidden="true">
  <path fill="currentColor" d="M1 3H6V6H1ZM1 10.5H6V13.5H1ZM1 18H6V21H1Z" />
  <path
    class="fill-brand-500 dark:fill-brand-400"
    fill-rule="evenodd"
    d="M7 3H17L20 6V9L19 10L23 14V18L20 21H7ZM12 6V10H15L16 9V7L15 6ZM12 13V18H18L19 17V14L18 13Z"
  />
</svg>
