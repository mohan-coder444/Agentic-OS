# Roll back to Stage 4

Run from the selected runtime folder (`D:\AisOS-projects\Nexus-Stage2-Runtime`)
in PowerShell. The rollback exercise needs the owner's separate authorization.
`rollback\stage5` holds the Stage 4 release exe and the Stage 4 Compose pair,
copied during the Stage 5 transition (step 5 of [README.md](README.md)).

1. Close the Stage 5 app. This ends the sidecar agent. Confirm that 8003 and
   8007 are free before going on.
2. Restore the runtime folder's `docker-compose.yml` and
   `docker-compose.override.yml` from `rollback\stage5`. Compare their
   SHA-256 values with the ones recorded at the transition.
3. Start the three containers. Redis and ChromaDB were stopped, not removed, so
   they come back with their volumes as they were at the transition:

       docker compose up -d

   Check with `docker ps` that the agent, Redis and ChromaDB are running. If the
   agent image is missing, rebuild it before going on; do not use the Stage 5
   sidecar as a replacement.
4. Start `rollback\stage5\nexus-ai-desktop.exe` and click **Start services**.
5. Sign in again. Sessions made by Stage 5 live in a file that Stage 4 does not
   read, and the Redis sessions from before the transition may have expired.

## Vectors added after the transition

Documents added while Stage 5 ran exist only in the app's vector store,
`%LOCALAPPDATA%\Nexus AI\Vectors`. ChromaDB holds the data as of the transition,
so after the rollback those newer documents do not appear in searches.
The Stage 5 store folder is left untouched, so nothing is lost.

There is no reverse export (store file to ChromaDB): `nexus-vector-import`
accepts only `--export` and `--vectors-dir`. On 2026-12-25 the owner accepted
this gap for Stage 5 instead of the reverse export the design planned. If the
newer documents are needed after a rollback, copy the store folder aside and
re-ingest them through the Stage 4 app.

## After a rollback

- Stage 5 files stay where they are (`sidecar` folder, release exe, export
  folder). Remove nothing without the owner's approval.
- To go forward again, repeat the steps in [README.md](README.md). The import
  refuses a store that holds other records (exit 3), so move the old store
  folder away first, or confirm that the existing store matches the export.
