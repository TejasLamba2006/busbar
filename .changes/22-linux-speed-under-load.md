### perf: Linux handles many requests at once much faster

- The Linux builds from npm answer more than three times as many parallel requests, with about a third of the CPU time per request.
- After a busy stretch, the Linux builds give the memory they no longer need back to the system.
