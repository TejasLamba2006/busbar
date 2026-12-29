### fix: sign-ins that expired after a few hours
- Renew Claude, Grok CLI, xAI and Kimi sign-ins again. The renewal request left out the client id, so the provider refused it and the account needed a new login once its token expired.
