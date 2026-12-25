# Switch the live app to Stage 5

Stage 5 replaces three Docker containers (agent, Redis, ChromaDB) with a Node
agent that the app starts from its own `sidecar` folder, a vector store inside
the app, and a session file in app data. After the switch Docker is needed for
the attendance runner image only.

This needs the owner's authorization for the live transition (Stage 5 plan,
Task 12 step 5). Run it from the repository root in PowerShell. Nothing here
prints document text, session ids, keys or the database address; keep it that
way in any log you save.

Names used below:

- `<runtime>`: the Compose runtime folder, `D:\AisOS-projects\Nexus-Stage2-Runtime`.
- `<release>`: `C:\nexus-target\stage3\release`.
- `<app folder>`: the folder the Stage 4 `nexus-ai-desktop.exe` runs from.
- `<export>`: a new, empty folder under `<runtime>`, for example
  `<runtime>\stage5-export-live`. The earlier `stage5-export` folder is kept.

## Before you start

1. The release `nexus-ai-desktop.exe` matches the SHA-256 recorded in
   `rust/stage5/RESULTS.md`, and `<release>\nexus-vector-import.exe` exists.
2. The sidecar folder exists: `<release>\sidecar\node\node.exe` and
   `<release>\sidecar\agent\index.js`. If it does not, build it:
   `node rust/stage5/build-sidecar.mjs --out <release>\sidecar`.
3. C: has at least 8 GiB free, and `desktop/src-tauri/target` does not exist.
4. The three containers of Compose project `1cortexai` exist
   (`docker ps -a --filter label=com.docker.compose.project=1cortexai`) and
   ChromaDB is running on 8100.
5. Ollama has `qwen2.5-coder:3b`. Save `ollama list` to compare afterwards.

## Steps, in order

1. **Close the Stage 4 app, then stop the old agent container.** Stop the agent
   first so nothing writes to ChromaDB or Redis during the export. Leave Redis
   and ChromaDB running for now (the export reads ChromaDB).

       docker stop <agent container id>

   Confirm that 8003 is free. The new sidecar uses 8003, and the app reports
   "Agent port 8003 is in use" if the old container still holds it.

2. **Export.** Read-only against ChromaDB on loopback. It writes
   `cortex_docs.export.json`, `manifest.json` and `odysseus-backup.json`, and it
   refuses an output folder that already holds those files.

       node rust/stage5/export-chroma.mjs --chroma http://127.0.0.1:8100 --out <export>

   The export holds user documents. Keep it under `<runtime>`, outside the repo.

3. **Import.** Into the app's vector folder, without re-embedding. Exit 0 means
   imported or already identical, 3 means the store holds other records (nothing
   changed), 2 means the export is invalid.

       <release>\nexus-vector-import.exe --export <export> --vectors-dir "$env:LOCALAPPDATA\Nexus AI\Vectors"

4. **Compare.** Run the comparison against a copy of the imported folder, so
   the live store is not open in two places. Start the core on a spare loopback
   port with `--vectors-port` and `--vectors-dir` pointing at the copy (the
   same way the isolated comparison of 2026-12-24 did), set `NEXUS_SERVICE_KEY`
   in this shell from the runtime `.env` without printing it, then:

       node rust/stage5/compare-vectors.mjs --chroma http://127.0.0.1:8100 --core http://127.0.0.1:<spare port> --export <export> --verify-equivalence

   Per the owner's rule of 2026-12-24, `--verify-equivalence` is required.
   Strict ordered matches are reported first, and equivalent results (same
   ownership, identical ordered document text, squared L2 difference below
   0.00001) are reported separately. Any failure stops the switch: stop the
   spare core, leave Stage 4 as it was, and start the agent container again
   (`docker start <agent container id>`). Stop the spare core when done.

5. **Back up Stage 4, then install Stage 5.**
   - Create `<runtime>\rollback\stage5` and copy the Stage 4 `nexus-ai-desktop.exe`
     from `<app folder>` and the runtime `docker-compose.yml` and
     `docker-compose.override.yml` into it. Record their hashes.
   - Copy `<release>\nexus-ai-desktop.exe` and the whole `<release>\sidecar` folder
     into `<app folder>` (the exe and `sidecar` sit side by side).
   - Copy the branch `docker-compose.yml` into `<runtime>`. It keeps agent, Redis
     and ChromaDB behind the `legacy` profile, so a plain `docker compose up -d`
     no longer starts them.

6. **Stop Redis and ChromaDB.** Stop them, do not remove them. Their volumes
   stay, and the Odysseus collections are also saved in `odysseus-backup.json`.

       docker stop <redis container id> <chromadb container id>

   Do not delete these containers or their volumes without a separate owner
   approval.

7. **Start the Stage 5 app** from `<app folder>` and click **Start services**.
   The app starts the agent from `sidecar` and shows only fixed labels if it
   fails. The agent log is `%LOCALAPPDATA%\Nexus AI\Agent\agent.log`; read it
   only for diagnostics and do not paste it anywhere.

8. **The owner signs in.** Redis sessions are not imported (a session id is a
   credential), so the first sign-in is new. After that, sessions are kept in
   `%LOCALAPPDATA%\Nexus AI\Sessions\sessions.json` and survive an app restart.

9. **Check.** Existing chats and uploaded documents still answer (a search
   that uses the imported vectors), `docker ps` shows no agent, Redis or
   ChromaDB container running, `ollama list` is unchanged, and ports 8001 to
   8007 and 4321 belong to the app and its sidecar.

If anything fails after step 5, follow [rollback-to-stage4.md](rollback-to-stage4.md).
