# ZAO-01V evidence checklist

This checklist tracks evidence, not implementation claims. A row is PASS only after the cited command or browser check has actually run against the final patched tree.

## Backend gates

- [x] `panel-core --filter bot_`
- [x] `panel-core --filter migrated_version_equals_latest_constant`
- [x] `panel-server --filter bot_`
- [x] `panel-server --filter routes_bots`
- [x] `panel-server --filter routes_agent`
- [x] `panel-server --filter provider_`
- [x] `panel-server --filter draft_`
- [x] `panel-server --filter schedule`
- [x] `panel-server --filter routes_agent_sessions`
- [x] `panel-server --filter propose`
- [x] `panel-server --filter routes_playbook`
- [x] `panel-bot --filter prompt`
- [x] full `panel-core` — 204 passed
- [x] full `panel-server` — 1495 unit + 8 integration passed, 1 ignored
- [x] `clippy -p panel-core -p panel-server -p panel-bot`
- [x] `fmt-check`

## Security regression

- [x] Cross-user run/draft list, detail, live SSE, approve/reject fail closed.
- [x] Cross-user run cancel/ack fail closed without state change.
- [x] NULL-Bot legacy run/draft only readable by matching creator.
- [x] Ordinary run params/report/HTTP/SSE/audit redact `pnl_`, `sk-`, `ghp_`, `AKIA`, PEM canaries.
- [x] Agent tool args/results/model history redact canaries before SSE.
- [x] Default Bot cannot be elevated by client `bypass`.
- [x] Every advertised read-only tool passes dispatch; hidden tools are denied.
- [x] Dangerous-only Bot can see/run dangerous tool but not low-risk tool.
- [x] `requires_reauth` direct Bot execution is denied with zero side effects.
- [x] Provider deletion returns 409 while fixed by a Bot; succeeds after clearing.
- [x] Archive/delete/session-delete/chat admission race tests.
- [x] Active chat makes archive/delete return 409 without waiting for model completion.
- [x] Cancel with wrong Bot is 404 and does not cancel the original chat.
- [x] Bot create/capability elevation roll back when audit insert fails.
- [x] Real v20 fixture preserves user/session/message/run/draft/provider/budget.
- [x] Injected v21 migration failure leaves v20 and old data intact.

## Frontend

- [ ] FRF `npx tsc --noEmit` — FAIL; final build rerun still reports 8 shared-workspace errors outside ZAO-01.
- [ ] FRF complete `npm test -- --reporter=dot` — FAIL; 2588 passed / 83 failed in five non-ZAO-01 files.
- [ ] FRF `npm run build` — FAIL; `final-build.log` exits 2 at the same shared-workspace tsc gate.
- [x] Default permission is plan; existing bypass preference preserved.
- [x] Busy Bot disappearance falls back after the round and cannot send with stale Bot.
- [x] `provider_in_use` shows actionable Chinese message — browser 33/33.
- [x] Bot URL/store/session/memory/Dock stay in sync — focused tests and browser Dock check.

## Real backend browser

- [x] Isolated FRF instance starts with fresh data and scripted local model.
- [x] Default Bot and legacy history visible — browser 33/33.
- [x] Create/switch Bot; URL, sessions and memories scoped correctly — browser 33/33.
- [x] Memory create/edit/delete and validation errors — browser 33/33.
- [x] Two Bot memories do not mix in captured model requests — real HTTP 53/53.
- [x] Busy switch does not mix streams or cancel wrong Bot — browser 33/33 + HTTP cancel check.
- [x] Archived Bot is read-only — browser 33/33.
- [x] Provider fixed by Bot cannot be deleted — browser 33/33 + HTTP 409.
- [x] 375 / 960 / 1440 layouts — browser 33/33.
- [x] Light/dark themes — browser 33/33.
- [x] Keyboard and dialog focus/Esc/cancel behavior — browser 33/33.
- [x] No unhandled console or network errors — browser 33/33; expected 400/409 separately verified.
- [x] Screenshots saved under `docs/verify/zao-01/` — final browser set refreshed.

## Release boundary

- [x] No production deployment.
- [x] No packaging.
- [x] No git commit.
- [x] Isolated Panel and scripted LLM stopped; evidence directory retained.
- [x] ADR-060 updated only after all required safety evidence passes — status line updated to record partial progress, not marked accepted.
