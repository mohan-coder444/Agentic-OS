# RC3 workspace implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans. Each independent workstream has an exclusive path set.

**Goal:** Implement the approved Nexus local routing, Skills, MCP and verified Data apps workflows.

**Architecture:** Express agent service hosts authenticated APIs, owner-partitioned persistent storage on a named volume, and an offline Python classification client. React uses the existing authenticated axios client. The integrator owns shared files.

**Tech Stack:** Node 22, Express 5, React/Vite, Python Laya, host Ollama.

**Spec:** `docs/superpowers/specs/2026-12-13-rc3-workspace-design.md`

## Global Constraints

No paid calls, deployment, secret reads, or changes to desktop attendance. Validate all new requests and derive the owner only from x-user-id. No scripts from imports or model output. Work only in the RC3 upgrade worktree. Test before production code, run focused tests, run service suite, commit only owned paths and self-review. Use synthetic records.

## Review Focus

Auto timeout (1), disabled skill (2), replay of tool requests (3), stale or destructive project changes (4), failed preview and account switches (5, 6).

### Task 1: Local classification

- [ ] Add tests under `backend/services/agent/graph/` for explicit bypass, all six labels, timeout, confidence, invalid/busy, missing config and keyword fallback; run `node --test graph/*.test.mjs` before implementation.
- [ ] Own only `backend/services/agent/graph/router.js`, `graph/graph.js`, new `graph/laya*` and repo `tools/laya/`. Maintain `routerAgent(state) -> string`; graph responses include `routing:{source,reason?,elapsedMs}` also for search, preserving routes. No context text in routing. Support `NEXUS_LAYA_URL` (full POST URL), 1500ms deadline, max 4096 UTF8 prompt bytes, validated route and confidence; skip invalid/low confidence, respect explicit choices, keep old fallback when unset, disable cloud routing when LOCAL_ONLY_MODE=true. Record latency via existing ledger. Search final chat gets state.workspaceContext.
- [ ] Add offline loopback server `tools/laya/serve.py --model-dir DIR --port 8768` with GET /health, POST /classify, one resident pinned typed checkpoint, bounded concurrency. Reuse question and loading method from `D:/AisOS-projects/temp-ais/laya-experiment/{routing-config.json,predict.py,serve-shadow.py}`. Test using existing experiment venv and sibling laya-models/laya-typed-decisions. Leave ready on 8768 if possible. Document in tools/laya/README.md.
- [ ] `npm test` in agent, focused server smoke, commit owned paths.

### Task 2: Skills and context UI

- [ ] Own only `frontend/src/workspace/` and `frontend/scripts/workspace*.test.mjs`. Test parser, caps, disabled/deleted selections, malformed inputs, storage/user separation. Run `node --test scripts/workspace*.test.mjs` before/after.
- [ ] Export named `WorkspaceProvider({owner,children})`, `SkillsPanel`, `ContextBar` and `useWorkspace()` from `frontend/src/workspace/index.jsx`. Parent mounts provider keyed by verified user ID. Hook returns `{workspaceContext, attachResult(label,text), clearResult}`. `workspaceContext` is undefined or `{skills:[{name,body}],toolResult?:{label,text}}`. Up to 3 skills, name and label 1..100, body 1..6000, text 1..8000 chars. Attach result replaces previous. Only active instructions and result, never bundled scripts or links. Imported data and enable flags per user in localStorage; selections session only. ContextBar is compact, allows selecting enabled skills and clearing selections or result in Chat/Build.
- [ ] Build searchable library, built-ins, file preview/import, enable, select/deselect, delete imported skill; preserve Nexus primitives/themes, mobile keyboard access. Include accessible instructions for use in Chat/Build. Run frontend unit tests and commit owned paths.

### Task 3: MCP Hub

- [ ] Own `backend/services/agent/mcp/`, `frontend/src/components/McpHub.jsx`, plus agent package/lock only if needed. Test with real local fixture server: initialize, allowed list, tools/call, denied unauthenticated or unapproved, disconnect and account isolation, timeout, malformed response, no credential leak. Run `node --test mcp/*.test.mjs` before and after.
- [ ] Export default Express router `mcp/router.js`, mounted by parent at `/mcp` (frontend `/agent/mcp`). Server-only `NEXUS_MCP_SERVERS` JSON env registry, HTTP loopback for dev or HTTPS, explicit allowed tools and credentials via env references, no redirects, no arbitrary endpoints/commands. Per-user connect/disconnect; validate reviewed args and require explicit approval per invocation, bounded responses, no automatic write retries, refuse LOCAL_ONLY_MODE. Implement Streamable HTTP MCP discovery and use. Provide built-in or scriptable working local MCP example and README configuration under mcp/.
- [ ] Default `McpHub({onAttach})`, prop `onAttach(label,text)` to attach bounded result for Chat/Build. Use existing axios instance, accessible responsive Nexus primitives. Include argument review and separate confirmation before invocation. Run agent tests and commit owned paths.

### Task 4: Verified project API and export

- [ ] Own `backend/services/agent/projects/` only. Test `node --test projects/*.test.mjs` first and after: user isolation, stale/unsafe revisions, schema and records, save/restart, standalone Node bundle with API. No new deps.
- [ ] Export default Express router `projects/router.js` for parent mount `/projects`. Accept x-user-id only. Persist with atomic writes and serialize mutations under `NEXUS_DATA_DIR` (default user home `.nexus`), owner hashed, random ids, limits. Definition `{title:string,fields:[{id:string,label:string,type:"text"|"number"|"choice",options?:string[]}],filterField?:string}`. id safe lower snake case. Max 12 fields, 16 choices, labels/title/options up to 80 chars, optional fields; additive edits per spec, no lost data, reject stale revision 409. Export named `validateDefinition(value)` from `projects/definition.js` returning valid normalized definition or throwing. Reject invalid input, script/path/prototype keys. 
- [ ] Contract: GET / -> `{projects:[{id,title,revision}]}`; GET /:id -> `{project}`; POST / `{definition}` and PUT /:id `{definition,revision}` validate and run trusted checks before saving, return `{project}`. Project `{id,title,revision:number,definition,history:[{revision,definition}],checks:[{name,ok}],files:[{name,content}]}`. GET /:id/records -> `{records:[{id,values}]}`; POST /:id/records `{revision,values}` -> `{record}`; DELETE /:id/records/:recordId -> `{ok:true}`. Errors `{message,checks?}`. Values strings except finite numeric numbers. Pre-save checks exercise generated files and record behavior in isolated fixture; never trust client verdicts or execute untrusted JS. Parent handles generation route separately.
- [ ] Produce inspectable multiple files including standalone loopback Node server persistent API and functional HTML/CSS/JS form/list/filter, no deps. Test it end to end. Run service tests and commit owned paths.

### Task 5: Data app UI

- [ ] Own `frontend/src/dataApps/` and `frontend/scripts/dataApps*.test.mjs` only. Write tests for conversion/filtering/failed edit behavior and run `node --test scripts/dataApps*.test.mjs` before and after. 
- [ ] Export default `frontend/src/dataApps/DataApps.jsx` mounted by parent with props `{workspaceContext,contextBar}`. Use existing axios. Read task 4 API contract from adjacent task-4-brief.md; base `/agent/projects`. Parent supplies POST `/agent/generate-project` `{prompt,definition?,workspaceContext?}` -> `{definition,modelUsed}` or `{message}`. Data apps are a full-height flex panel inside Build. Support new, reopen, local-model generate, edit definition (manual fallback), save revision, history, run and inspect files/download project. Preserve drafts on failure, show real checks/errors. Render trusted React runtime for form/list/filter using live project API; render values as text. No execution of model scripts. Integrate contextBar for selected skills/tool result, cancellation and stale response protection. Responsive with Nexus UI primitives.
- [ ] Verify meaningful UI helpers and commit owned paths. Parent runs integrated build/browser verification.

### Task 6: Glue, generation, isolated preview and validation

- [ ] Test bounded request context and generation schema, ensure context never changes classification or stored prompt. Exercise automatic fallback and failed revisions.
- [ ] Mount routers in `backend/services/agent/routes/agent.js`, add `workspaceContext` to `schemas.js`, `controllers/agentController.js`, Chat/local/coding agents. Implement local-only `generate-project` via structured Ollama with at most two attempts. Configure persistent volume.
- [ ] Wire `frontend/src/App.jsx`, `components/Chat.jsx` and `components/BuildView.jsx` to 1–5. Add an isolated dev harness with synthetic records and separate ports. Run fresh service tests, frontend build, end-to-end checks, review diff and document setup.
