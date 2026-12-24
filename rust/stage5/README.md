# Stage 5 extras: RC3 recording of the agent and vector paths

The 24 original cases already cover `/agent/run`, `/agent/upload`,
`/agent/vector/ingest|search|docs`, `/agent/agents`, `/agent/api`,
`/agent/ledger` and `/agent/models`. The 22 requests in `rust/app-cases-stage5/`
add what they miss. They were recorded against RC3 (the Node agent container,
Redis and ChromaDB) in the isolated `nexus-record` stack, twice, and the two
recordings are byte-identical. Expectations come from RC3 only.

| Case | Requests |
| --- | --- |
| `search_rate_limit_sixth_call_429` | 300-305: six `search` runs, the sixth is 429 `RATE_LIMITED` |
| `memory_reused_within_conversation` | 306-307: two `local` runs in the seeded conversation |
| `vector_ingest_ok` | 308-309: A stores a document and finds it (5a, 5c) |
| `vector_search_other_user_empty` | 310: B finds nothing of A's (5b) |
| `vector_metadata_cannot_set_owner` | 311-312: B writes with `metadata.userId = access-test-a`; A does not see it (6a) |
| `vector_foreign_write_lands_under_writer` | 313: B finds it (6b) |
| `vector_k_respected` | 314-316: six documents, then `k: 1` and `k: 5` |
| `vector_docs_count_after_ingest` | 317 |
| `upload_pdf_chunks_counted` | 318-319: a 4-chunk PDF, then the document count |
| `vector_embedder_down_503` | 320-321: ingest and search answer 503 `VECTOR_UNAVAILABLE` (runs last) |

The recorder writes case ids with hyphens, so `search_rate_limit_...` is
`300-search-rate-limit-...` on disk.

## Files

- `inputs-extra.jsonl`: the template (`__TOKEN_A__`, `__TOKEN_B__`).
- `build-extra.mjs`: fills in the session tokens and writes the generated upload
  `stage5-upload-chunks.multipart`. Both outputs are gitignored.
- `seed-record-db.mjs`: the `--db-reset` command. Runs the Stage 0 reset, then
  seeds conversation `0000000000000000000000b1` for `record-a`, because the
  recorder substitutes captured values in paths only, never in request bodies.
- `build-extra.test.mjs`, `seed-record-db.test.mjs`: `node --test rust/stage5/`.

## Stub failure switch

`rust/stage0/model-stub.mjs` answers `/api/embed` with 500 when an input
contains `stub-embed-fail` (`EMBED_FAIL_MARKER`). Nothing else contains it, so
the earlier suites are unchanged. `vector_embedder_down_503` sends that text.

## Recording

From a throwaway root laid out as in `rust/HANDOFF-STAGE5.md` (copies of
`rust/stage0`, `rust/stage3`, `rust/stage5`, `frontend/scripts`, the compose
files, `backend` as a junction), `NEXUS_TEST_ROOT` set to the original
checkout:

```
node rust/stage5/build-extra.mjs
rust-anything app record . --http --port 18005 --no-traps --inputs rust/stage5/inputs-extra.built.jsonl --normalize timestamps --normalize uuids --normalize "objectid=[0-9a-f]{24}" --normalize "upload=\d{13}-" --normalize "resetin=resetIn\W+(?:60|[1-5][0-9]|[1-9])\b" --normalize "retryin=Try again in (?:60|[1-5][0-9]|[1-9])s" --db-reset "node rust/stage5/seed-record-db.mjs" --db-dump "node rust/stage0/dump-test-db.mjs" --ready "GET /api" --ready-timeout 180 --timeout 300 -- node rust/stage0/start-rc3.mjs
node rust/stage0/reset-test-db.mjs
```

The requests share one stack, so their order matters (Chroma document counts
accumulate; the embedder-down case is last).
