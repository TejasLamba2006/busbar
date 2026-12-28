### feat: find requests in the Logs page

- Filter requests by the API key that made them, by provider, by status and by how long they took, and sort by slowest first. Slow requests stand out in the list.
- Search finds words in the messages and replies as well as in model, provider, account and key names. Names may be misspelled.
- The filters are part of the page address, so a reload or a shared link keeps them.
- The Timeline shows running requests as bars that grow until they finish. It has the same key and duration filters and a link from the request list.
- Requests stored before this version do not say which key made them and are shown as "unknown key".
