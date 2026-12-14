# RC3 workspace

## Try it locally

Use Node 22, an installed Ollama `qwen2.5-coder:3b` model and the [offline Laya service](../tools/laya/README.md). Start Ollama on `127.0.0.1:11434` and Laya on `127.0.0.1:8768`. The model files stay outside the repository.

With dependencies installed in `frontend`, `backend/gateway` and `backend/services/agent` (`npm ci` in each), run from `frontend`:

```sh
npm run preview:workspace
```

The shared Redis module also needs `ioredis` resolvable from `backend/shared` when running outside Docker. If missing, install the agent's version with `npm install --prefix ../backend/shared --no-save --package-lock=false ioredis@5.10.1` from `frontend`.

Open **http://127.0.0.1:5174**. This development process uses real session middleware with synthetic identities, in-memory chat, a loopback example MCP server and a separate `.superpowers/sdd/workspace-preview-data` directory. Use a separate browser profile for `/?as=second`. Use synthetic data only. The fixture covers workspace flows; Google sign-in, saved Website history, file uploads and Cookbook downloads need the [normal stack](../SETUP.md). Restart the preview after backend changes.

1. **Skills:** Open a local `SKILL.md`, inspect it and save. Enable the skill, then select it in Chat or Build. Only the instruction text is imported. Companion files, permissions and scripts are not installed. Library and enable flags belong to the signed-in account in this browser's local storage.
2. **MCP:** Connect to **Local example**, pick `echo`, enter text, review arguments, then approve and confirm. **Attach to prompt** adds a single bounded result. Review alone sends no tool call. Each call needs fresh approval. Disconnect when finished.
3. **Chat:** Start a chat and send a short request with Auto. The reply shows the agent, routing source and latency. The user message excludes the selected context. Model responses can still quote it. Up to three skills (6,000 characters each) and one tool result (8,000 total) remain selected across requests until cleared, reloaded or signed out.
4. **Build → Data app:** Try “Build a reading tracker with book title, page count and status (New, Read), filter by status.” Generate a draft or enter fields manually. Review and create it. Add a record, reopen the project, ask to add Author, change the default filter and save a new revision. Use **Download** for the standalone ZIP.

## Normal browser and desktop setup

Use the backend and UI built from this branch together. Keep the agent service private behind the authenticated gateway. The example preview is not an authentication provider for that stack.

- **Routing:** Set `NEXUS_LAYA_URL` to the full reachable `/classify` URL in the agent environment. The host-only example uses `http://127.0.0.1:8768/classify`; container loopback is separate. Only Auto classifies. After 1.5 seconds, an invalid answer or low confidence, the existing hosted classifier and keyword fallback apply. With `NEXUS_PREFER_LOCAL=true` or `LOCAL_ONLY_MODE=true`, routing skips hosted inference and falls back to keywords. Classifiers see the prompt only, so selected context never changes the route.
- **Inference:** Set `LOCAL_LLM_URL` to the local Ollama `/v1` endpoint **before starting Node**. Compose uses `http://host.docker.internal:11434/v1`. Chat and Website with selected context use local generation. Search and upload agents, and Auto routes to image, PDF or slides, receive the request without selected context; Search's final answer is local and keeps it. Picking PDF, PPT or Image yourself while skills or a tool result are selected is refused with a message asking you to clear them, so context is never dropped silently. `LOCAL_ONLY_MODE=true` refuses those network agents, including explicit choices. With only `NEXUS_PREFER_LOCAL=true`, Auto refuses them but an explicit choice still runs them.
- **Gemini and Mistral:** set `GEMINI_API_KEY` and/or `MISTRAL_API_KEY` in `backend/services/agent/.env` (ignored by git). Gemini 4 Carbon, Neon and Hydrogen, and Mistral Small 4 then appear in Build's model menu and in Chat's model menu when the **Chat** pill is selected. Keys stay on the server and are redacted from logs. A failed call shows its own error and never switches to another provider; a 429 says the provider's usage limit was reached. Mistral Large 4 is not listed because the account's model list did not include it. `MISTRAL_API_KEY` also turns on the older Mistral uses (PDF, slides, image prompts and Build's Auto fallback chain); to offer Mistral Small 4 in the menus only, set `NEXUS_MISTRAL_CHAT_KEY` instead. The preview reads only these two keys from that file and passes Mistral as the menu-only key.
- **Model choice:** `NEXUS_PREFER_LOCAL=true` makes local inference the default for Auto Chat and Build's Auto model. An explicit hosted choice wins: the **Chat** pill uses the hosted chat model, and a named Build model (for example Claude or Groq) uses that provider. Pick **Local** or a `Local:` model to run on your machine. Two rules always keep a request local: selected skills or an attached tool result, and `LOCAL_ONLY_MODE=true`. Retry resends the context of the failed attempt. Data app drafts always use Ollama's `/api/chat` with `qwen2.5-coder:3b`, at most two proposals. Manual editing works without a model.
- **Tools:** Follow the [MCP registry guide](../backend/services/agent/mcp/README.md) for `NEXUS_MCP_SERVERS`, per-server tools and credential variables. `LOCAL_ONLY_MODE=true` disables MCP connections and calls, including loopback. `NEXUS_PREFER_LOCAL=true` still allows separately approved MCP calls. Connections and approvals are process-local. Reconnect after an agent restart.
- **Identity and modes:** every new route (projects, MCP, data-app generation) requires a non-blank gateway user id of at most 200 characters. `LOCAL_ONLY_MODE` accepts `true` in any letter case, read the same way by routing, agents and MCP.
- **Storage:** Compose mounts `nexus_apps` at `/data/nexus`. Outside Docker set `NEXUS_DATA_DIR` or use `~/.nexus`. Use one agent process per directory: writes are serialized within one process and atomically replaced. Back up this directory or volume. Limits: 50 projects per owner, 5,000 records per project and 50 recent definitions. Records belong to the project, not individual revisions: adding one must name the current revision (its values are checked against that definition), while deleting one needs no revision.
- **Verification:** The model proposes data, never executable files or check results. Before saving, Nexus validates schema, rendered files, fixed runtime sources, record operations and filtering. Edits also check compatibility and prior records. Stale revisions return 409; incompatible changes return 422. Keep saved field IDs, types and existing choices. Browser automation runs separately from these save checks.
- **Export:** Unzip and run `node server.js` with Node 18+ in the extracted folder, then open `http://127.0.0.1:3000`. The fixed server and UI have no npm dependencies. The export contains the definition and source, not account records or secrets. Standalone records start empty and persist in `data/records.json`.

## Verification commands

Run `npm test` in `backend/gateway`, `backend/services/auth`, `backend/services/chat` and `backend/services/agent`. Run the Python tests in the Laya guide. For browser tests install Playwright Chromium if needed. From `frontend`:

```sh
npm run test:workspace
npm run test:gate
npm run smoke:standalone
npm run smoke:workspace
npm run build
npm run build -- --mode desktop
```

`smoke:workspace` needs the preview and both local models running. It creates a synthetic project. `smoke:standalone` starts a temporary export and checks the browser form, literal text, filtering, restart and deletion. Run `npm test` in `desktop` after the desktop-mode build, which includes the browser sign-in page.
