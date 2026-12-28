import { api } from '../api/client'

/**
 * Reloads the page once the restarted gateway answers. The listener closes first, so it gives the
 * drain a moment, then polls an authenticated endpoint. Throws when nothing answers.
 */
export async function reloadAfterRestart(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 2000))
  for (let attempt = 0; attempt < 30; attempt++) {
    try {
      await api.getDatabaseStats()
      window.location.reload()
      return
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 1000))
    }
  }
  throw new Error('The gateway did not answer after a restart. Check the process log.')
}
