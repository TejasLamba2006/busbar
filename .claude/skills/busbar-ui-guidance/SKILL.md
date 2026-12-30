---
name: busbar-ui-guidance
description: "Design, build, debug or review the Busbar dashboard in web/src: Svelte views, dialogs, menus, forms, settings rows, tables, colours, icons, toasts, loading states, phone layout, keyboard use and UI copy. Use before editing any .svelte file, index.css, palette.css or icons.json."
---

# Busbar dashboard UI

Layout idea adapted from OpenChamber's `openchamber-ui-guidance` (MIT). The rules below are Busbar's own.

Someone opens this dashboard to see whether requests get through, and to fix the account or model that stops them. Put that answer first on the screen and the control that fixes it beside it.

## How to work

1. Open the screen in the browser at its usual size, then find the same action elsewhere in the dashboard. Copy that precedent before designing a variation.
2. Build from the parts in `web/src/lib/ui`. Read the props of the part you use: several have a trap listed below.
3. Use the interaction with the mouse, then with the keyboard alone, then at 375px wide.
4. Look at the whole screen again in the light and the dark theme, with long model ids, no data, and a failed request.

Done means that you tried every state you changed in a browser. In the handoff, name the states you did not see.

## Look

Graphite neutrals, one copper accent, square ends, flat surfaces. The tokens and their reasons are in `web/src/index.css`.

- **Copper marks the next action.** One primary `Button` in a view or dialog. The rest are `secondary`, `outline` or `ghost`.
- **Colour carries state.** Use `text-success`, `text-warning`, `text-danger` and `text-info`. `palette.css` maps Tailwind's stock hues onto the same four roles, so `text-amber-400` draws the warning colour, never a decorative yellow.
- **A fill and its text are separate steps.** `bg-danger` carries white text. `text-danger` is the readable step for each theme. The `brand` colours work the same way.
- **Use tokens for every colour,** so both themes follow. A hex value in a class breaks one of them.
- **Layout is flat.** `shadow-sm` draws nothing on purpose. Only what floats (dialog, menu, toast) casts a shadow, and `rounded-*` stops at 4px.
- **Separate with space first,** then a step in surface tone, then one `border-border-subtle` line.
- **Status needs a word or an icon too.** Colour alone does not reach everyone.

## Parts and their traps

| Need | Use | Trap |
|---|---|---|
| Button | `Button` | It does not pass on `aria-label`. For an icon alone, write a native `button` with `aria-label`. |
| Text field | `Input` | Without `id` the label is not tied to the field. `required` only draws the star, so validate on submit. |
| Dialog | `Modal`, `ConfirmModal` | They handle focus, Tab, scroll lock and Escape. Older dialogs with their own `fixed inset-0` are not a pattern to copy. |
| Several verbs in a row or header | `Menu`, `MenuItem` | The panel is moved to `<body>`, because a scrolling table or a blurred header would cut it off. |
| Another floating layer | `portal`, `menuPosition`, `pushEscapeHandler` | A keydown listener of its own closes two layers with one Escape. |
| Setting | `SettingsSection`, `SettingRow` | Use `layout="switch"` for a toggle, so it stays beside its name on a phone. |
| Loading | `Skeleton` | Pick the variant with the shape of the content, so nothing jumps when it arrives. |
| Result of an action | `notifications` in `lib/notifications` | Put an error that belongs to a field beside that field instead. |

## Values

- **Names of accounts:** `formatEmailLabel(name, $emailPrivacy)`. People share this screen, and the privacy switch must cover every place an address appears.
- **Copying:** `copyToClipboard`. The browser's clipboard API is missing when the dashboard is opened over plain HTTP on a LAN address.
- **Server errors:** `responseErrorMessage` or `formatApiError`, so the person reads what the server said.
- **Costs and tokens:** `formatCost` with the chosen currency, and `formatTokenAmount`.
- **Unknown is not zero.** Say that a limit, price or reset time is unknown when the provider does not give it.
- **Model and provider ids** are shown exactly as a client must send them, in `font-mono`. Truncate them with the full text in `title`.

## Icons

An icon is a word turned into a glyph by the font: `<span class="material-symbols-outlined" aria-hidden="true">add</span>`. A name missing from `web/scripts/icons.json` shows up as that word. Look there for an existing icon first. After adding one, run `uv run web/scripts/icon-font.py` and commit the new font with it.

## Behaviour

- **Deleting, regenerating, resetting and restarting ask first.** The question names the object and what is lost. Keep the question when you move a control into a menu.
- **Show the busy state on the control that was pressed.** `Button` has `loading`. Keep the control's size.
- **A failed save keeps what was typed.**
- **A refresh in the background leaves the screen still:** no skeleton over data that is already there, no lost focus, scroll position or open row.
- **A missing setting shows what the server does,** not `false`. Check the server's default before writing `!!settings.x`.
- **Hidden pages stop polling.** A request on a timer needs a cleanup in its `$effect`.

## Phone

- Controls are 40px high below `sm` and compact above it. `Button` and `Input` do this already; a small icon button takes `tap-target`.
- Text fields use 16px below `sm`, because iOS zooms the page on anything smaller.
- The page itself never scrolls sideways. A wide table scrolls inside its own box or becomes a list of cards.

## Words

- Name the thing the person controls: "account", "model", "key". Leave out internal terms.
- A button says what happens: "Delete key", not "Confirm".
- An error says what went wrong and what to do next.
- Sentence case, short sentences, plain words.

## Checks

Run in `web/`: `bun run build`, `bun test src`, `bun run lint`, `bun run ratchet:svelte`. The build does not type-check `.svelte` files, only the ratchet does.

For an interaction that broke once, add a browser test in `web/e2e` with `startDashboard` and a port that no other file uses. The binary embeds `web/dist` when it is compiled, so build the dashboard first and the binary second, or the test sees the old screen.

To look at a change by hand, run `bun run dev` against a server started with its own `DATA_DIR` on port 20130, never against someone's real data.
