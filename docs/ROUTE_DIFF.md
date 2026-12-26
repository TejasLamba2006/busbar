# Route parity: rs-router vs 9router-go

Go registrations parsed: 722 (3 unresolved expressions); probed 642, skipped as process-affecting 80.

**Missing on rs-router (present on Go): 0**

| method | path | rs status | go status | registered in |
|---|---|---|---|---|

## JSON shape differs on GET (both 200 JSON, same seed DB): 9

- `/api/keys`: extra `[].maxBudgetPerSession`; extra `[].requireSessionID`; extra `[].maxIterations`
- `/api/keys`: extra `[].maxBudgetPerSession`; extra `[].requireSessionID`; extra `[].maxIterations`
- `/api/models/inventory`: missing `.providers[].models[].custom`
- `/api/models/inventory`: missing `.providers[].models[].custom`
- `/api/providers/catalog`: extra `.noAuth[].modelPrefix`
- `/api/providers/catalog`: extra `.noAuth[].modelPrefix`
- `/api/version`: missing `.source`; missing `.sha256`
- `/api/version/status`: missing `.lastCheckTime`; missing `.cachedInfo`
- `/version`: missing `.source`

## Status code differs (route exists on both): 0

| method | path | rs | go |
|---|---|---|---|

## Not probed (process-affecting)

- POST `/admin/health/reset` (router.go)
- POST `/api/auth/logout` (router.go)
- POST `/api/auth/reset-password` (router.go)
- GET `/api/combos/presets` (dashboard/routes.go)
- GET `/api/combos/presets` (router_dashboard_routes.go)
- POST `/api/combos/presets` (dashboard/routes.go)
- POST `/api/combos/presets` (router_dashboard_routes.go)
- POST `/api/headroom/restart` (router_dashboard_routes.go)
- POST `/api/headroom/restart` (router_routes.go)
- POST `/api/headroom/stop` (router_dashboard_routes.go)
- POST `/api/headroom/stop` (router_routes.go)
- POST `/api/jailbreak/import` (dashboard/routes.go)
- POST `/api/jailbreak/import` (router_dashboard_routes.go)
- GET `/api/jailbreak/presets` (dashboard/routes.go)
- GET `/api/jailbreak/presets` (router_dashboard_routes.go)
- PUT `/api/jailbreak/presets` (dashboard/routes.go)
- PUT `/api/jailbreak/presets` (router_dashboard_routes.go)
- PUT `/api/jailbreak/presets/order` (router_dashboard_routes.go)
- PUT `/api/jailbreak/presets/order` (dashboard/routes.go)
- POST `/api/jailbreak/presets/upload` (dashboard/routes.go)
- POST `/api/jailbreak/presets/upload` (router_dashboard_routes.go)
- DELETE `/api/jailbreak/presets/{id}` (router_dashboard_routes.go)
- DELETE `/api/jailbreak/presets/{id}` (dashboard/routes.go)
- POST `/api/jailbreak/presets/{id}/duplicate` (dashboard/routes.go)
- POST `/api/jailbreak/presets/{id}/duplicate` (router_dashboard_routes.go)
- POST `/api/keys/import` (dashboard/routes.go)
- POST `/api/keys/import` (router_dashboard_routes.go)
- POST `/api/keys/{id}/reset-quota` (router_dashboard_routes.go)
- POST `/api/model-breakers/reset` (router_dashboard_routes.go)
- POST `/api/model-breakers/reset` (dashboard/routes.go)
- POST `/api/model-breakers/{provider}/{model}/reset` (dashboard/routes.go)
- POST `/api/model-breakers/{provider}/{model}/reset` (router_dashboard_routes.go)
- GET `/api/oauth/chatgpt/stop-proxy` (router.go)
- GET `/api/oauth/codex/stop-proxy` (router.go)
- POST `/api/oauth/cursor/import` (router.go)
- POST `/api/oauth/free-pi/session/reset` (router.go)
- POST `/api/oauth/kiro/import` (router.go)
- POST `/api/oauth/kiro/import-cli-proxy` (router.go)
- POST `/api/oauth/{provider}/import` (router.go)
- POST `/api/provider-nodes/{id}/quota/reset` (dashboard/routes.go)
- POST `/api/provider-nodes/{id}/quota/reset` (router_dashboard_routes.go)
- POST `/api/providers/deepseek-web/import-chrome` (router_dashboard_routes.go)
- POST `/api/providers/gemini-web/import-chrome` (router_dashboard_routes.go)
- POST `/api/resilience/reset` (dashboard/routes.go)
- GET `/api/settings/database` (router_dashboard_routes.go)
- GET `/api/settings/database` (dashboard/routes.go)
- POST `/api/settings/database` (router_dashboard_routes.go)
- POST `/api/settings/database` (dashboard/routes.go)
- POST `/api/settings/database/prune` (router_dashboard_routes.go)
- POST `/api/settings/database/prune` (dashboard/routes.go)
- POST `/api/settings/database/prune-usage` (dashboard/routes.go)
- POST `/api/settings/database/prune-usage` (router_dashboard_routes.go)
- GET `/api/settings/database/stats` (dashboard/routes.go)
- GET `/api/settings/database/stats` (router_dashboard_routes.go)
- POST `/api/settings/database/vacuum` (dashboard/routes.go)
- POST `/api/settings/database/vacuum` (router_dashboard_routes.go)
- POST `/api/system/restart` (dashboard/routes.go)
- POST `/api/system/restart` (router_dashboard_routes.go)
- GET `/api/usage/{connectionId}/claude-reset-credits` (dashboard/routes.go)
- GET `/api/usage/{connectionId}/claude-reset-credits` (router_dashboard_routes.go)
- GET `/api/usage/{connectionId}/claude-reset-credits` (router_routes.go)
- POST `/api/usage/{connectionId}/claude-reset-credits/consume` (dashboard/routes.go)
- POST `/api/usage/{connectionId}/claude-reset-credits/consume` (router_dashboard_routes.go)
- POST `/api/usage/{connectionId}/claude-reset-credits/consume` (router_routes.go)
- GET `/api/usage/{connectionId}/glm-reset-cards` (router_routes.go)
- GET `/api/usage/{connectionId}/glm-reset-cards` (dashboard/routes.go)
- GET `/api/usage/{connectionId}/glm-reset-cards` (router_dashboard_routes.go)
- POST `/api/usage/{connectionId}/glm-reset-cards` (router_dashboard_routes.go)
- POST `/api/usage/{connectionId}/glm-reset-cards` (router_routes.go)
- POST `/api/usage/{connectionId}/glm-reset-cards` (dashboard/routes.go)
- GET `/api/usage/{connectionId}/reset-credits` (router_routes.go)
- GET `/api/usage/{connectionId}/reset-credits` (dashboard/routes.go)
- GET `/api/usage/{connectionId}/reset-credits` (router_dashboard_routes.go)
- POST `/api/usage/{connectionId}/reset-credits/consume` (router_routes.go)
- POST `/api/usage/{connectionId}/reset-credits/consume` (dashboard/routes.go)
- POST `/api/usage/{connectionId}/reset-credits/consume` (router_dashboard_routes.go)
- POST `/api/version/shutdown` (router.go)
- POST `/api/version/update` (router.go)
- POST `/headroom/restart` (router_routes.go)
- POST `/headroom/stop` (router_routes.go)

## Unresolved Go registrations

- `router.go: r.Get(route,`
- `router.go: r.Post(route,`
- `router.go: r.Delete(route,`
