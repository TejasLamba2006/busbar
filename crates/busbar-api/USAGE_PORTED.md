# Usage and dashboard parity

Checklist derived from `9router-go-ref/internal/handlers/dashboard`. Port means endpoint contract and behavior; this list does not claim parity where marked open.

## Implemented in Rust

- [x] `/api/usage/providers` provider list and most-active aggregate
- [x] `/api/usage/{connectionId}` inactive connection refusal and persisted quota-lock fallback
- [x] `/api/usage/by-run`
- [x] `/api/usage/api-keys`
- [x] Usage history and chart/statistics endpoints
- [x] Semantic cache listing, deletion/invalidation, and DB aggregate counters
- [x] Assessment GET stored rows
- [x] Eval builtin `golden-set` data; list/get/save/delete; run persisted results (chat dispatch)
- [x] Audit list and bounded paged JSONL export
- [x] Audit-chain HMAC verification using persisted detail JSON and microsecond timestamps

## Not ported / incomplete

- [ ] Live provider quota fetchers beyond DeepSeek/Groq; token refresh/retry, reset-card/claim paths (GLM, ZCode); Codex and Claude reset list/consume routes now exist but lack 1:1 upstream integration tests and exact-refresh behavior
- [x] POST assessment scope/level probing with persisted rows; self-heal, sweep lock, paced quick/standard/deep probes, and prior-assessment folding remain partial
- [x] All seven builtin eval suites and their 44 cases
- [ ] Host monitoring five-second cache; payload carries host CPU, memory, load, uptime and disk, but operational data and Go per-test parity still need coverage
- [ ] Semantic-cache in-process runtime hit/miss metrics; current aggregates read persisted entries
- [ ] Chaos-mode config/run and free-pi/freebuff ad serving/impression reporting
- [x] `/debug/traces` request-detail spans and per-provider/model latency percentiles
- [ ] Go dashboard handler corpus: 276 `Test*` functions inventoried across `usage*_test.go`, `evals_test.go`, `monitoring_test.go`, `cache_test.go`, `assess_test.go`, `audit_test.go`; only a handful have Rust behavioral coverage, and names/coverage are not 1:1
- [ ] Go audit verifier flush-before-check parity; current API has no recorder flush seam
- [ ] Audit JSONL export query validation reports after response headers are sent; current stream stops on later-page errors
