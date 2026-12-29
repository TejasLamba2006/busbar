### feat: Wellflow provider

- New provider Wellflow (`wf/<model>`, or a bare `wellflow:<model>`). Bring your own `wf_` API key from the dashboard; the provider passes it as a bearer token to `https://api.wellflow.dev/v1/chat/completions`.
- The live model list (82 models, including the free `gpt-6.2-sol-free` and `deepseek-v4.1-flash-1017-free` used by email and Telegram verified accounts) can be fetched from the provider page.
- The two free models are marked as daily free-tier models in the catalog.
- A custom provider can no longer take the prefix `wf` or `wellflow`.
