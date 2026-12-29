### perf: less copying per request

- The Linux x64 build copies and compares memory faster.
- A chat request copies much less: the live list of recent requests, the server's own state, and the names it looks up in every answer.
- Each request being served holds less memory.
- A single request waits less inside Busbar: two small steps no longer change threads.
