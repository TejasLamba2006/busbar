### fix: A cooling-down provider says why

- A request refused while a provider or its accounts cool down now names the last upstream status and message, and how long until the next try. Before, it only said the provider was unhealthy.
- Keys and tokens in the upstream message are masked, and a client key only sees failures of its own accounts.
- Combos no longer skip a working model whose server puts spaces in its streamed JSON.
- On a Claude subscription, a client tool named `mcp` no longer gets the request refused as a third-party app.
- A Codex account whose plan lacks the requested model hands the request to the next account. It sits out that model for 5 minutes and stays usable for the others.
- A model suffix such as `(fast)` no longer hides a Codex account that enables the base model.
- OpenCode works on a Claude subscription: its environment heading is reworded on the way out, so Anthropic no longer refuses the request as extra usage.
