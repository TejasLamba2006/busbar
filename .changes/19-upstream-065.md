### feat: OpenRouter quota, Jina Search and a new Codex effort

- The quota page shows an OpenRouter key's credits, its budget and the free requests used today.
- Jina Reader connections can search the web on `/v1/search`, not only fetch pages. It needs a Jina key, and each search spends Jina tokens.
- GPT-6.3 Astra on Codex accepts the "persistent" effort.
- Signing in to Antigravity uses PKCE and checks that Google allows the account to use it. An account that is not eligible is refused with the reason instead of failing on the first request.

### fix: tools, long conversations and Nemotron

- Codex tools that belong to a namespace, such as an MCP server's, keep it when another provider answers. Two servers that offer a tool of the same name no longer collide.
- Cutting a long conversation to a key's context limit keeps each tool call together with its result.
- DeepSeek V4.1 is recognized as a model that reads images when its id is written without the dot.
- Gemini 4 Hydrogen gets the "xhigh" effort when it is asked for, instead of "high".
- Nemotron 3.5 Lightning on NVIDIA is asked to always put its answer in the content.
