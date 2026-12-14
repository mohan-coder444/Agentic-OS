# OpenRouter implementation plan

**Goal:** Offer three free models and make Decider the primary Auto classifier.
**Architecture:** Reuse the hosted registry and add a typed Decisions client ahead of Laya.
**Tech stack:** Node fetch, node:test, Express, React/Vite.
**Spec:** [Approved design](../specs/2026-12-14-openrouter-design.md)

## Constraints and review focus

Keep credentials server-side. Check missing keys, paid fallback, malformed decisions, timeouts and private context. Use only synthetic prompts for live checks.

### Task 1: Chat and Build
Use `NEXUS_OPENROUTER_CHAT_KEY` only. Chat completions endpoint `https://openrouter.ai/api/v1/chat/completions`, `provider.max_price` with `prompt: 0, completion: 0`. Free tier labels Muse Ember 1.1 (free), Nemotron 3 Ultra (free), Nemotron 3.5 Super VL (free). Upstream IDs `meta/muse-ember-1.1:free`, `nvidia/nemotron-3-ultra-550b-a55b:free`, `nvidia/nemotron-3.5-super-vl:free`. No legacy key coupling. Keep explicit choices above Prefer local but below hard local and workspace gates.
- [ ] Add tests in `backend/services/agent/hosted.test.mjs` for the exact free IDs, unavailable keys, single-provider failures and both agent paths. Run `node --test hosted.test.mjs` and confirm missing models fail.
- [ ] Extend `config/hosted.js` under the agent service. Reuse `availableHostedModels(env)` and `hostedChat(id, messages, options)`; restrict prices to zero. Verify targeted tests pass.

### Task 2: Auto routing
Use `NEXUS_OPENROUTER_CHAT_KEY` only. POST `https://openrouter.ai/api/alpha/decisions` with `model: "perplexity/pplx-decider-v1.3:free"`, `state: prompt`, `questions: {route: {type: "choice", instructions: "Which Nexus agent should handle this request?", criteria: {chat: "...", search: "...", coding: "...", pdf: "...", ppt: "...", image: "..."}}}` (meaningful descriptions). Validate `answers.route` type choice, allowlisted choice, finite numeric confidence in [0.5,1]. Use source `decider`. Prefer local allows Decider, not Groq; hard local or selected context allows only loopback Laya and keywords. No raw errors, secrets, history, tools or user IDs. Reuse capped reader by extracting to utils if appropriate. Preserve current generation and dispatch gates.
- [ ] Test `decideRoute(state, deps)` in `graph/decider.test.mjs`: six labels, prompt-only requests, explicit and private bypass, low confidence, invalid/oversized responses, timeouts, 429, Laya and final fallback. Run `node --test graph/decider.test.mjs` and verify failures before implementation.
- [ ] Add `graph/decider.js` returning `{ok, route?, reason?}`. Update `graph/router.js` to use Decider then Laya with independent 1500 ms deadlines. Record safe outcomes. Update `workspace.test.mjs` for private routing and run graph and workspace tests.

### Task 3: Integration
Use only `NEXUS_OPENROUTER_CHAT_KEY` for the new functionality. Keep existing preview defaults, support an alternate loopback preview port for verification. Check Docker env forwarding, model menus and existing smoke tests. Do not weaken the Laya check with context. Controller runs live preview and ledger verification; worker runs automated checks.
- [ ] Wire `frontend/scripts/workspace-preview.mjs`, update `backend/services/agent/.env.example` and `docs/workspace.md`. Check model lists and routing UI.
- [ ] Run agent `npm test`, frontend `npm run test:workspace` and `npm run build`. Verify synthetic requests and ledger through a separate preview. Check `git diff --check`.
