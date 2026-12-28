### change: the product is called Busbar everywhere

- The program is `busbar`. There is one mode: port 20128, data in `~/.busbar`, updates through npm.
- A first start with no Busbar data copies an existing `~/.9router` over. The original is only read.
- CLI tool setups are written under the `busbar` name. Old `9router` entries are still recognised, replaced on apply
  and removed on reset.
- The API field `has9Router` is now `hasBusbar`, and the response header `x-9router-connection-id` is now
  `x-busbar-connection-id`.
- Old autostart entries are left as they are.
- Security: an API key no longer signs in to the dashboard or reaches gateway-wide routes (usage, files, batches,
  headroom, MCP, CLI tool status). This was already so for Busbar databases; databases that came from 9router-go
  now follow it too. Sign in, or use the CLI token.
- Request details are stored only when "Enable Observability" is on in Settings. This was already so for Busbar
  databases; databases that came from 9router-go stored them by default and now need the switch. Usage totals are
  always recorded.
