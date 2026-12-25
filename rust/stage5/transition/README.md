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
   `<release>\sidecar\agent\index.js`. If it does not, build it. The script
   creates `<out>\sidecar` and refuses an `--out` folder that already exists,
   and `<release>` does exist, so build into a fresh folder and copy the
   result (the build downloads Node and runs `npm ci`, so it needs network):

       node rust/stage5/build-sidecar.mjs --out C:\nexus-target\stage5-sidecar-build
       Copy-Item C:\nexus-target\stage5-sidecar-build\sidecar <release>\sidecar -Recurse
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
   "Agent port 8003 is already in use, probably by the old Nexus AI agent
container. Stop that container (for example with docker stop), then start
again" if the old container still holds it.

2. **Export.** Read-only against ChromaDB on loopback. It writes
   `cortex_docs.export.json`, `manifest.json` and `odysseus-backup.json`, and it
   refuses an output folder that already holds those files.

       node rust/stage5/export-chroma.mjs --chroma http://127.0.0.1:8100 --out <export>

   The export holds user documents. Keep it under `<runtime>`, outside the repo.

3. **Import.** Into the app's vector folder, without re-embedding. Exit 0 means
   imported or already identical, 3 means the store holds other records or the
   store is unavailable (nothing changed either way), 2 means the arguments or
   the export are invalid.

       <release>\nexus-vector-import.exe --export <export> --vectors-dir "$env:LOCALAPPDATA\Nexus AI\Vectors"

4. **Compare.** Run the comparison against a copy of the imported folder, so
   the live store is not open in two places. The spare core runs from the
   release `nexus-core.exe` with the Cookbook and gateway flags left out (so
   it writes no Cookbook state and serves no gateway), on ports 28101, 28102
   and 28107, with its own sessions file in a temp folder. None of these touch
   8001-8007, 4321 or `%LOCALAPPDATA%\Nexus AI\Sessions`.

   The core always needs `MONGO_URI`. Use `--replay`: it makes the core refuse
   any database but `nexus_rust_record`, so the spare core never opens the live
   database. The URI below comes from `<runtime>\backend\services\auth\.env`
   with the database name changed to `nexus_rust_record`; the spare core may
   create missing indexes in that test database. `NEXUS_SERVICE_KEY` comes from
   `<runtime>\.env`. Both are set without printing:

       $rt = "D:\AisOS-projects\Nexus-Stage2-Runtime"
       $t = Join-Path $env:TEMP "nexus-stage5-compare"
       New-Item -ItemType Directory $t | Out-Null
       Copy-Item "$env:LOCALAPPDATA\Nexus AI\Vectors" "$t\vectors" -Recurse
       $env:MONGO_URI = node --input-type=module -e "import { testMongoUri } from './rust/stage0/record-env.mjs'; import { readEnvValue } from './frontend/scripts/test-session.mjs'; process.stdout.write(testMongoUri(readEnvValue(process.argv[1], 'MONGO_URI')))" "$rt\backend\services\auth\.env"
       $env:NEXUS_SERVICE_KEY = node --input-type=module -e "import { readEnvValue } from './frontend/scripts/test-session.mjs'; process.stdout.write(readEnvValue(process.argv[1], 'NEXUS_SERVICE_KEY'))" "$rt\.env"
       $core = Start-Process -PassThru -WindowStyle Hidden -FilePath <release>\nexus-core.exe `
         -RedirectStandardOutput "$t\core.out" -RedirectStandardError "$t\core.err" `
         -ArgumentList "--replay","--port-auth","28101","--port-chat","28102","--vectors-port","28107","--root-env","$rt\.env","--gateway-env","$rt\backend\gateway\.env","--sessions-file","$t\sessions.json","--vectors-dir","$t\vectors"

   Wait until `$t\core.out` contains `ready` (up to a minute; if the process
   exits first, `$t\core.err` names the failing flag or file and never a
   value). These paths contain no spaces, which `Start-Process` needs here.
   Then:

       node rust/stage5/compare-vectors.mjs --chroma http://127.0.0.1:8100 --core http://127.0.0.1:28107 --export <export> --verify-equivalence

   Stop the spare core and clean up when the comparison ends, pass or fail
   (the copy holds user documents). The core also stops when its stdin reaches
   end of file, so do not redirect stdin from an empty file.

       Stop-Process -Id $core.Id
       Remove-Item $t -Recurse
       Remove-Item Env:MONGO_URI, Env:NEXUS_SERVICE_KEY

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
