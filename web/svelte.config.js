import { defineConfig } from 'vite'

// Keep the project's Svelte compiler settings explicit. TypeScript is handled
// natively by Svelte, and the Tailwind Vite plugin processes the styles.
export default defineConfig({
  compilerOptions: {
    runes: true,
  },
})
