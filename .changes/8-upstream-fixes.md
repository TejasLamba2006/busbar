### fix: Tool calls, streams and security holes found upstream

- Servers that stream tool calls without an id no longer lose them for Claude Code and Codex.
- Claude Code gets each tool call's arguments once; before, they arrived twice.
- A tool-calling turn that a provider ends with `stop` now runs the tool instead of ending the agent.
- Responses clients get a separate `output_index` for every item, so Codex and the OpenAI SDK stop rejecting turns.
- Gemini and Vertex honour `stop` and non-zero penalties, and a blocked prompt answers `content_filter` instead of an error.
- Antigravity requests carry their labels where Google accepts them.
- OpenCode's free models accept any client's tool names, and a spent quota bucket moves to a fresh session and project.
- An API key with an unreadable expiry date is refused.
- Model suggestions no longer fetch internal addresses.
- SSE tool-call detection handles JSON payloads split across reads.
- Responses streams emit buffered tool arguments when tool IDs or names arrive late.
- Relay workers no longer pass your IP address on to providers. Redeploy existing relays to get this.
- The prompt cache no longer answers a request that differs in `response_format`, `stop`, `seed` or any other setting.
- A reply that contains a data URI keeps your tool names.
- Authenticator apps, relay pages and relay deployments say Busbar.
- Codex gets its freeform tools back as `custom_tool_call` on OpenCode's free models, and non-streamed replies now keep that shape too.
