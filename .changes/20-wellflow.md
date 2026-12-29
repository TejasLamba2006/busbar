### feat: Wellflow provider
- Add Wellflow (`wf/<model>`) with your own `wf_` API key. Its current model list can be fetched on the provider page, and `gpt-6.2-sol-free` and `deepseek-v4.1-flash-1017-free` are marked free.
- `/v1/models` also gives a model's limits as `context_window` and `limit`, the names OpenChamber reads.
- Show the Agentastic logo.
- A custom provider can no longer take the prefix `wf` or `wellflow`.
