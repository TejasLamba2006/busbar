# Busbar dashboard

The dashboard is a Svelte 5 single-page application built with Vite, TypeScript, and Tailwind CSS 4. It calls the Busbar server for dashboard and proxy APIs; it does not access SQLite directly and does not require a JavaScript runtime in production.

## Architecture

- `src/main.ts` mounts the Svelte application with `mount(App, ...)`.
- `src/App.svelte` owns application-level navigation and view selection.
- `src/components/` contains the dashboard views and reusable UI components.
- `src/api/client.ts` provides the typed browser API client.
- `src/lib/` contains shared Svelte state, model helpers, and UI primitives.
- `vite.config.ts` enables the Svelte and Tailwind plugins. During development, Vite proxies `/api`, `/v1`, `/usage`, `/translator`, `/debug`, and `/admin` to `http://localhost:20130`. (`/debug` covers `/debug/traces` latency tracing and pprof; `/admin` covers `POST /admin/health/reset`.)

Components use Svelte 5 runes such as `$state`, `$derived`, and `$effect`, along with modern Svelte event handlers such as `onclick` and `onchange`.

## Development

Start the server, then the Vite dev server, which reloads on every change and passes the API paths on to the server:

```bash
bun install --frozen-lockfile
bun run dev      # http://localhost:5173
```

The service worker (`sw.js`) registers in development too. If a page looks stale, unregister it in the browser's developer tools.

## Scripts

```bash
bun run dev       # start Vite with hot module replacement
bun run build     # type-check, then build the production bundle in dist/
bun run lint      # run Oxlint
bun run preview   # serve the production bundle locally
```

`npm run <script>` is also supported for the same package scripts, but the committed `bun.lock` is the project's reproducible dependency source.

## Production build

`bun run build` writes the dashboard to `web/dist`, and the server embeds that directory when it is compiled. Unknown paths answer with `index.html`, so client-side routes work without a separate web server.

## Checks

```bash
bun test src               # unit tests
bun run lint               # Oxlint
bun run ratchet:svelte     # type check of the Svelte components
bun run e2e                # browser tests against a real server
```

## Icons and fonts

`scripts/icons.json` holds the drawn icons and `uv run scripts/icon-font.py` builds `src/assets/icons.woff2` from it. `bun run vendor:fonts` copies the text fonts from their packages.
