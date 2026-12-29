### perf: less database work per request

- A chat request takes less CPU time: its database statements are prepared once instead of on every request.
- The request row, its session and the day's totals are saved together, so a crash can no longer save one without the others.
- With request logs on, saving them no longer looks through all stored requests every 20 requests.
