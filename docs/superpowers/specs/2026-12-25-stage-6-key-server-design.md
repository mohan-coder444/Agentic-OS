# Stage 6 design: key server for invited friends

Date: 2026-12-25. Status: draft, checked by a builder review, waiting for the owner's approval.

## Intent

The owner will invite a few friends to test Nexus AI. A friend must be able to use the whole app with the owner's MongoDB Atlas cluster and paid API keys, without any of those credentials ever reaching the friend's machine. The owner can remove a friend at any time, and no friend can run up an unlimited bill. People who are not invited can use the app with their own keys.

## What exists today (checked 2026-12-25)

- The app takes every key from `.env` files in a chosen project folder (`desktop/src-tauri/src/core/config.rs`, `sidecar.rs`). There is no other way to run it.
- Only the Rust core connects to MongoDB: collections `users`, `conversations`, `messages`, `buildsessions`, each scoped by user.
- The Node agent sidecar calls the paid services: Groq, Mistral (chat and embeddings), AWS Bedrock, OpenRouter, OpenCode Zen and Go, Tavily, and S3 for generated images, PDFs and slides. Images come from Pollinations, which needs no key. No reply is streamed.
- The agent stores chat through the core on `127.0.0.1:8002`. It sends the user ID and an internal service key, and no session cookie. It marks a saved reply with `x-from-agent` and `x-role`.
- Usage limits are per minute and kept in the agent's memory, on the user's own machine.
- `/auth/me` checks only the token's signature, not the session record.
- The gateway's outgoing client speaks plain HTTP only.
- The auth and chat code does not use Tauri. `core` and `gateway` import each other and reach Cookbook and vector code through `core::lifecycle`, and both are in the same Cargo package as the desktop app. The headless `nexus-core` program already serves the gateway, auth and chat without a window.
- The GitHub repository is public.

## Goals

1. An invited friend signs in with Google and uses chat, history, search, coding, images, PDFs, slides and document questions, with no keys and no project folder.
2. No owner credential is on a friend's machine, in the app's files or in its network traffic.
3. Each friend and all friends together have daily limits that the server enforces.
4. The owner adds and removes friends with one command.
5. An uninvited person can run the app with their own keys, stored in Windows Credential Manager.
6. The owner's own use of the app does not change.

## Non-goals

- The installer. Friends receive the app with Stage 7.
- An admin screen, billing, payments, or a public sign-up.
- Running the agent, Ollama, documents or Cookbook on the server. These stay on each PC.
- Azure.

## Anti-goals

- A friend can read another friend's or the owner's data.
- Anyone who is not invited can use the server.
- A modified app on a friend's machine can get past a limit or pick a model the owner did not allow.
- The owner has to maintain a second copy of the chat or sign-in code.

## Approaches considered

| Decision | Chosen | Rejected, and why |
|---|---|---|
| Server code (owner) | A second program in the same Rust project, reusing the app's sign-in and chat code | A separate server: two copies that drift. The whole app on the server: Ollama and local documents would stop working for friends. |
| Hosting (owner) | Oracle Always Free VM | Cloud Run: no spending cap. The owner's PC with a Cloudflare Tunnel: must stay on. |
| What friends get (owner) | Everything | Chat, search and coding only: friends could not test file generation. |
| Limits (owner) | Daily request counts | A monthly money budget: needs a price list per provider. |
| Own keys without a database (owner) | The user creates a free Atlas database and enters its connection string | Local chat storage: a second storage system to maintain. Leaving own keys out: uninvited people could not use the app. |

## Design

### Three ways to run the app

The start screen offers three choices and remembers the last one.

| Choice | Who | Keys come from | Sign-in and chat history | Paid requests |
|---|---|---|---|---|
| Project folder | the owner (today's mode) | `.env` files | in the app | direct to providers |
| I was invited | friends | the key server | the key server | through the key server |
| Use my own keys | everyone else | Windows Credential Manager | in the app | direct to providers |

In the last two, a fixed folder under `%LOCALAPPDATA%\Nexus AI` takes the place of the project folder. The Firebase project ID is built into the app, so both sign in through the owner's Firebase project.

### The app in invited mode

- The app forwards `/auth` and `/chat` to the key server over HTTPS. Sign-in in Chrome works as today.
- For the local routes, the app calls a new server route that checks the token, the session and the invite, and remembers the answer for up to 60 seconds.
- A local relay on loopback takes the agent's chat calls and paid requests, adds the friend's session token, and sends them to the server. It takes the token from the cookie on the app's own requests and keeps the latest one in memory only, so it still works after a restart. With no token, the agent's calls are refused.
- The agent gets the relay's address in place of each provider's address, and the app's internal key in place of each provider key. The relay rejects calls without it.

Agent changes: each provider's address becomes a setting (the Bedrock client needs a custom endpoint); file upload goes to the server instead of S3; and the server's limit reply becomes the app's existing rate-limit message, without retries. The image agent keeps its current fallback: when an upload is refused, the image appears through the free Pollinations link. PDFs and slides show the limit message.

The agent's per-minute limits stay as they are. Only the server's limits protect the owner.

### The key server

One Linux program, starting from the headless `nexus-core` program. The shared code is arranged so that it builds without Tauri.

It serves:

- the existing `/auth` and `/chat` routes
- the session check route
- one route per provider, which accepts only a fixed list of paths
- a file upload route
- a health check

Rules for every request:

- The user's identity comes only from the session. Identity headers sent by the app are dropped. `x-from-agent` and `x-role` are accepted for the signed-in friend's own conversations.
- The signed-in email must still be on the invite list (cached for at most 60 seconds).
- Request bodies have a size limit (20 MB on provider routes, today's limits elsewhere), and each address has a per-minute limit, including sign-in.

Rules for paid requests:

- Only models on the owner's list, with the output length capped.
- The server removes what the app sent as a key, in a header or in the body (Tavily), and adds the real one.
- A provider the owner did not configure on the server is not offered to friends.
- Bedrock works with a Bedrock API key, not an AWS access key pair.
- No prompts, replies, tokens or keys are logged.

### Sign-in and invites

The server checks the Google (Firebase) token the way the app does now, and also that the email is verified. The email must be on the invite list (compared ignoring letter case), and this is checked before a user record is created.

### Data and secrets

- Friends' data goes into its own database in the same Atlas cluster, with its own database user that can only read and write that database. A broken server cannot reach the owner's chats.
- The server has its own session-signing secret and its own provider keys, with a spending limit set in each provider's dashboard where the provider offers one. Those limits are the cap on money. Its AWS key for S3 can only reach a friends' folder in the bucket.
- Secrets live in a file on the VM that only root can read. The Firebase service-account key is not copied there; the server needs only the project ID.
- Sessions are kept in a file on the VM. If the VM is lost, friends sign in again. Chats, invites and counts are in Atlas.
- The owner can read friends' chats and files. Tell friends before inviting them.

### Daily limits

The server cannot tell which app feature a request belongs to, so it counts kinds of paid requests. One chat message on "auto" uses two standard model calls.

| Kind | Per friend per day |
|---|---|
| Standard model calls (Groq, Mistral) | 200 |
| Premium model calls (Bedrock, OpenRouter, OpenCode) | 20 |
| Web searches | 30 |
| File uploads (images, PDFs, slides) | 10 |
| Document embedding calls | 300 |

All friends together get five times each number. A request is counted when the server forwards it. Counts reset at midnight India time. The numbers are settings on the server.

### Files

The server picks the file name (random, under the friend's user ID), accepts only PNG, PDF and PPTX up to 10 MB, stores it in the friends' folder in S3, and returns a link that works for 7 days. A link in an older chat stops working after that.

### Managing friends

A command-line program on the owner's PC writes directly to the friends' database with the owner's own connection string: `invite add <email>`, `invite remove <email>`, `invite list`, and `usage`. The server has no admin route. Removal takes effect within 60 seconds. The friend's data stays.

### Use my own keys

A form takes a MongoDB connection string (required, because chat history is stored there), and optionally Groq, Mistral, OpenRouter, OpenCode, Tavily, Bedrock and S3 keys. The app generates its own session secret and internal key. Features without a key behave as they do today. The keys can be changed or removed later.

### Hosting

- Oracle Always Free VM in Mumbai or Hyderabad, running the server as an unprivileged service.
- HTTPS needs a domain name. A free DuckDNS name with Caddy in front handles the certificate.
- Only web ports and SSH are open. The VM's address goes on the Atlas access list.
- One script builds the server on the owner's PC and sets up a fresh VM, so a reclaimed VM can be replaced. It builds for whichever shape Oracle gives: Arm if available, otherwise the 1 GB x86 one.
- The server's address is built into the app and is not committed to the repository.

## When things fail

| Case | What the friend sees |
|---|---|
| Server unreachable | A clear message. Sign-in, history and chat stop, including Ollama chat, because history is on the server. |
| Daily limit reached | The existing rate-limit message. Other kinds keep working. |
| Removed from the list | Signed out within 60 seconds. |
| Provider error | The same message as today. |

## Verification

- The existing replays pass unchanged: 98/98, 25/25, 10/10, 22/22.
- Server tests: not invited and removed are refused; a request over the limit is not forwarded; one friend cannot read another's data, even with a forged identity header; unlisted paths and models are refused; no real key appears in any reply or log.
- A search of the built app, the invited-mode data folder, the agent's environment and the logs finds none of the server's secrets.
- A desktop proof in invited mode on an empty profile against the deployed server, and one in own-keys mode.
- The added delay through the server is measured.
- The way back is the Stage 5 build. Project-folder mode and the owner's data are untouched.

## What the owner does

- Creates the Oracle account and VM, and gives SSH access.
- Creates the Atlas database user and adds the VM's address.
- Creates the separate provider keys and sets their spending limits.
- Lists the friends' emails.
- Approves the deployment before anything is put on the server.

## Builder's calls for the owner to check

Separate database and provider keys, sessions in a file, 7-day file links, friends' data kept after removal, the limit numbers, midnight India time, DuckDNS, and a Bedrock API key.

## Left to the builder

Crate and module layout, route names, the relay's internal shape, how counts are stored, how the server is built for the VM, and the setup script.
