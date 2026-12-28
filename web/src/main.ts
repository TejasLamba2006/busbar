import { mount } from 'svelte'
import App from './App.svelte'
import './index.css'
import { registerServiceWorker, selfHealStaleChunks } from './lib/pwa'

// Before the first paint, so the sign-in page follows the saved theme too.
try {
  const theme = localStorage.getItem('9router-theme') || localStorage.getItem('theme')
  if (theme) document.documentElement.classList.toggle('dark', theme === 'dark')
} catch {
  // Storage can be disabled; the CSS default remains the dark theme.
}

selfHealStaleChunks()
registerServiceWorker()
const app = mount(App, {
  target: document.getElementById('app')!,
})
export default app
