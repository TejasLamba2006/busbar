### fix: faster Usage page, truer token counts and quicker dashboard loads

- The speed figures no longer read every stored request again on each load. With about 1.3 GB of stored requests that took over 20 seconds. The first start after the update reads the stored requests once in the background.
- Large usage reports no longer hold up chat requests while they are built.
- Speech to text through Sarvam and ElevenLabs sends the type of the audio file; Sarvam refused files without one.
- Token counts of streamed Claude Messages requests to OpenAI-compatible providers are the real ones again. Providers that
  send `usage: null` on every chunk were counted from an estimate many times too high, and the client was told 0 output tokens.
- Usage stores Messages requests under `/v1/messages`, not `/v1/v1/messages`.
- The success rate on Usage counts failed requests for 7 days and longer; it always showed 100% there.
- Model aliases written like `vendor/model` work again, as in the Node version. They were taken for a provider name, so keys limited to certain models were refused.
- The Quota Tracker shows Claude's 5-hour and weekly use from the last answers while Anthropic refuses the usage request. All providers are open there until you close one, and the choice is remembered.
- Stopping or restarting no longer waits for a stream that does not end; running requests get 10 seconds.
- Gemini thinking tokens are counted in usage.
- A provider that reports zero tokens is believed; the zero is no longer replaced by an estimate.
- Dashboard pages show their frame at once, and a page that fails to load offers Retry.
