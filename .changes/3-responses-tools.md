### fix: Tool calls on GPT-5.4 and newer, ElevenLabs residency hosts

- Tool requests for GPT-5.4 and newer on OpenAI and custom OpenAI-compatible providers go to `/responses`, because their `/chat/completions` refuses tools.
- Streamed tool calls from a `/responses` provider keep the tool name, call id, finish reason and token usage. Before, only the arguments arrived.
- `temperature` is left out for Claude models and for GPT-5.6, GPT-6 and newer, which reject it.
- ElevenLabs speech, transcription and sound use the address saved on the connection, so data-residency keys work.
