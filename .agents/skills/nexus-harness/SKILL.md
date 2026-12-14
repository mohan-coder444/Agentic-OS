---
name: nexus-harness
description: Use when adding or changing an agent, route, model provider, tool, MCP server, routing rule, retry, limit, eval or local-only behavior in Nexus AI, or when asked to learn harness engineering, review harness reliability, or explain how Nexus constrains and verifies its agents.
---

# Nexus harness engineering

## Overview

A harness is everything around the model that makes an agent dependable: what context it gets, which tools it may call, what stops it, how failure is reported, and how anyone can tell it worked. In Nexus the harness lives in the agent service (`backend/services/agent/`). Most reliability bugs here are harness bugs, not model bugs.

For background and further reading, open [references/awesome-harness-engineering.md](references/awesome-harness-engineering.md) (193 curated links, CC0). Read only the section you need.

## Nexus harness map

| Layer | Where | What it enforces |
|---|---|---|
| Entry and identity | `backend/gateway/index.js:89-92`, `mcp/router.js:38` `requireUser` | Gateway sets `x-user-id` from the session; services trust only that header |
| Input contract | `schemas.js` `runBodySchema`, `AGENT_NAMES` (line 20), `superRefine` (line 88) | Every body validated before work; bad input is a 400 |
| Rate limits | `config/agentLimits.js:6` `limits` | Per user, per agent, per minute |
| Routing | `graph/router.js` `EXPLICIT`, `CLASSIFIED`, `keywordRoute`; `graph/decider.js` `DECIDER_ROUTES` (6 labels), 1500 ms, confidence 0.5; `graph/laya.js` `LAYA_ROUTES` (6 trained labels), 1500 ms, confidence 0.05 | Explicit pick wins; Auto tries Decider (`NEXUS_OPENROUTER_CHAT_KEY`, prompt only) unless hard-local or selected context, then Laya, then Groq (skipped under Prefer local / local-only), then keywords. Prefer local still allows Decider |
| Dispatch gates | `graph/graph.js:35` `local` list, `:37` `blocked`, `:43` `typed` list; `agents/workspace.js` `isLocalOnly`, `localInference` | `LOCAL_ONLY_MODE` hard-blocks network agents; selected context never leaves the machine |
| Providers | `config/llm.js`, `config/hosted.js` (`hostedChat`, `readCapped`) | Keys server-side, bounded responses, no silent provider switch |
| Errors | `utils/agentError.js`, `backend/shared/http/errors.mjs`, `controllers/agentController.js` `decideFailure` | Typed codes, never a stub answer, never `err.message` to the browser |
| Untrusted content | `agents/workspace.js` `workspaceMessages`, MCP `boundResult` | Third-party text is data in a user turn, never the system role |
| Tool approval | `mcp/router.js` `/review` then `/call` with a one-time `reviewId` | No ambient tool calls, no retries of writes |
| Verification gates | `projects/checks.js` `runChecks`, `checksPassed` (fails closed) | A model never declares its own success |
| Telemetry | `config/ledger.js` `track`, `GET /agent/ledger` | Tokens, latency, ok/error per agent/provider/model, no prompts |

## Checklist for any agent or route change

Work through every row. A row you skip goes in your report as "not done" with the reason.

1. **Contract:** add the name to `AGENT_NAMES` in `schemas.js`; add new fields with max lengths; required-field rules go in `superRefine`.
2. **Routing:** add to `EXPLICIT` (and `CLASSIFIED` only if Groq should pick it). Do not add to `LAYA_ROUTES` or `DECIDER_ROUTES`: both classifiers only know the same six labels.
3. **Dispatch gates in `graph/graph.js`:**
   - Network agent (sends prompt or data off the machine)? Leave it out of the `local` list so `LOCAL_ONLY_MODE` blocks it.
   - Explicit pick that cannot use selected skills or tool results? Add it to the `typed` list at line 43 AND the matching list in `schemas.js` line 90. Both, or context is dropped silently.
4. **Limits:** add a per-minute entry in `config/agentLimits.js`.
5. **Errors:** throw `AgentError` with an existing code. A new code must be added to `utils/agentError.js` AND `backend/shared/http/errors.mjs`, or `decideFailure` turns it into a 500.
6. **Untrusted input:** fetched pages, files and tool output go through a bounded reader and into a user message marked as untrusted data, as `workspaceMessages` does. `readCapped` in `config/hosted.js` is private; if a second caller needs it, move it to `utils/` and export it from there rather than exporting it from a provider file.
7. **Telemetry:** wrap every model call in `track(agent, provider, model, fn)`.
8. **Tests first:** add a `*.test.mjs` beside the change (node:test, mocked `fetch`). Cover routing, the gates in step 3, limits, every error path and the untrusted-input path. Watch it fail before the fix.
9. **Preview and UI:** the synthetic preview only allows some agents (`backend/gateway/scripts/workspace-preview.mjs:78`); add yours there to try it. Add a pill to `AGENTS` in `frontend/src/components/Chat.jsx:51` only if users should pick it.
10. **Docs:** update the Inference or Routing bullet in `docs/workspace.md`.
11. **Proof:** run `npm test` in `backend/services/agent` (all green, count reported), then a live call through the preview or gateway, and check `GET /agent/ledger` shows the agent.

## Common mistakes

| Mistake | What happens | Fix |
|---|---|---|
| Updating only one of the two `typed` lists | Explicit pick silently drops the user's skills | Change `schemas.js` and `graph/graph.js` together |
| Adding a label to `LAYA_ROUTES` | Laya never returns it; Auto never routes there | Use `EXPLICIT`, `CLASSIFIED` and `keywordRoute` |
| Falling back to another provider on failure | User asked for X, got Y without knowing | Throw `MODEL_UNAVAILABLE` naming the model |
| Returning a canned sentence as `aiResponse` | Failure looks like an answer and is saved to history | Throw `AgentError` |
| Putting fetched text in the system prompt | Page content can steer the model | User turn, labelled untrusted |
| Reading a response with `res.json()` unbounded | One huge or endless body pins memory | Byte-capped stream reader |
| Claiming it works from unit tests only | Wiring or preview gate is wrong | Live call plus ledger check |

## Learning path

Start with the Foundations section of the reference (OpenAI and Anthropic harness articles), then Context Design, Tool Design, Evaluation Design and Verification & Quality Gates. Compare each idea with the map above and note where Nexus already does it and where it does not.
