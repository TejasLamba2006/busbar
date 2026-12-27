<script lang="ts">
  // The dialog, docked to the right edge from `sm:` up.
  import type { Snippet } from 'svelte'
  import Modal from '../../lib/ui/Modal.svelte'

  let { isOpen, onClose, title, children }: { isOpen: boolean; onClose: () => void; title: string; children: Snippet } = $props()
</script>

<Modal {isOpen} {onClose} {title} size="full" class="sm:fixed sm:inset-y-0 sm:right-0 sm:!max-h-none sm:!max-w-3xl sm:!rounded-none" {children} />
