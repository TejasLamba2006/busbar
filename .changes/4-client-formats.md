### fix: Claude Code and other Anthropic-format clients on more providers

- Gemini, Vertex, Codex, Grok CLI, Perplexity Agent, FreePi, CodeBuddy and OpenCode now answer Anthropic-format clients in that format. Some streamed answers came back in OpenAI format before, and tools or earlier tool results could be lost.
- Vertex streams again: it refused every streamed request with `Unknown name "stream"`.
- A request that forces one tool works on GPT-5.4 and newer.
- Streamed answers from OpenAI, custom OpenAI-compatible and Bedrock providers report their token usage.
- Ten more Busbar providers are served, including Free.ai and Databricks. Blackbox and MiMo models are requested by the name the provider expects.
