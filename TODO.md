# TODO

## Phase 5 — Portal backend hookup

`portal/src/pages/LocalLLMDaemon.tsx` currently renders dummy data.
Phase 5 needs:

- `GET /api/local-llm/queue` — serve `docs/BUILD-PLAN-TIER1.yaml` as JSON
  (add route in `crates/ai/cave-local-llm` or `crates/ops/cave-portal`)
- `GET /api/local-llm/metrics` — expose Prometheus text or JSON summary
- Wire `useSWR` / React Query calls in place of the `useState(DUMMY_*)` placeholders
