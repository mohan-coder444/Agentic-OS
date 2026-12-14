# MCP Hub

Lets a signed-in user connect to operator-configured MCP servers, review a tool call's arguments, approve it explicitly, and attach the bounded result to Chat or Build.

The agent service mounts `router.js` at `/mcp`; the browser reaches it at `/agent/mcp` through the gateway, which sets `x-user-id`.

## Rules

- Servers come only from `NEXUS_MCP_SERVERS` on the server. The browser picks a server by `id` and cannot supply URLs, headers or commands. There is no stdio transport.
- `url` must be `https://`, or `http://` on `127.0.0.1`, `localhost` or `[::1]`. It must not contain credentials, a query or a fragment. Redirects are refused.
- `allowedTools` is required. Tools the server offers outside it are hidden and cannot be called.
- `tokenEnv` names a variable that holds a bearer token. It must start with `NEXUS_MCP_`, so a registry entry cannot forward `JWT_SECRET` or a provider key. Tokens are never returned to the browser and are redacted from tool output and errors.
- Each call needs `POST /review` (arguments validated against the tool's schema) and then `POST /call` with the same arguments, the one-time `reviewId` and `confirm: true`. A `reviewId` is spent on first use, belongs to one user and expires after 5 minutes.
- No call is retried. A timed-out call answers `retryable: false`, because the tool may already have run.
- Results are capped at 20,000 characters, stripped of control characters and marked `untrusted: true`. Treat them as data. Each call result also carries `attachment: {label, text}` sized for the workspace (label at most 100 characters, text at most 8,000 including the untrusted-data header and a `[truncated: ...]` note when shortened).
- Connect fails closed (`mcpError: "reflected_credential"`) if the bearer token appears anywhere in discovery or initialize metadata, serverInfo, instructions, tool names, descriptions or schemas.
- Connect and disconnect for the same user and server run one at a time, so parallel requests cannot leave a legacy session open. An approval is bound to the connection it was reviewed on; a reconnect or disconnect voids it.
- With `LOCAL_ONLY_MODE=true`, connect, review and call answer 403.
- Connections are held in memory per user and are lost when the service restarts.

## Protocol

The client speaks Streamable HTTP revision `2026-07-28`, which is stateless: every request sends `_meta`, `MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name` and any `x-mcp-header` parameters. It accepts JSON or SSE responses. If the server does not give a modern answer, the client falls back to the `initialize` handshake with `Mcp-Session-Id` (`2025-11-25`, `2025-06-18`, `2025-03-26`) and sends `DELETE` on disconnect.

## Local example

`example-server.js` is a dependency-free MCP server with read-only `echo`, `word_count` and `lookup` tools, a writing `add_note` tool, and a `delete_everything` tool to test the allowlist. It binds to `127.0.0.1` only.

```sh
cd backend/services/agent
NEXUS_MCP_EXAMPLE_TOKEN=<choose a dev value> node mcp/example-server.js --port 8765
```

Agent service environment (`backend/services/agent/.env`), with no real secret values:

```env
NEXUS_MCP_SERVERS=[{"id":"example","label":"Example tools","url":"http://127.0.0.1:8765/mcp","tokenEnv":"NEXUS_MCP_EXAMPLE_TOKEN","allowedTools":["echo","word_count","add_note"],"timeoutMs":15000}]
NEXUS_MCP_EXAMPLE_TOKEN=<same dev value as above>
# LOCAL_ONLY_MODE=true   # turns MCP off
```

When the agent runs in Docker and the example runs on the host, `127.0.0.1` points at the container itself. Run the example inside the same container, or put an HTTPS endpoint in front of it.

A remote server:

```env
NEXUS_MCP_SERVERS=[{"id":"docs","label":"Docs search","url":"https://mcp.example.com/mcp","tokenEnv":"NEXUS_MCP_DOCS_TOKEN","allowedTools":["search_docs"]}]
NEXUS_MCP_DOCS_TOKEN=<set in the deployment's secret store>
```

## Tests

```sh
node --test mcp/*.test.mjs
```

The tests start real instances of `example-server.js` (one modern, one legacy-only) and an Express app that mounts the router.
