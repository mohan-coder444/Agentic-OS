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
3. Start `rollback\stage5\nexus-ai-desktop.exe` and click **Start services**. The
   app sets the certificate variables that Compose needs, then starts the agent,
   Redis and ChromaDB containers. Redis and ChromaDB were stopped, not removed, so
   they come back with their volumes as they were at the transition. Don't run
   `docker compose up -d` by hand. Without the app's variables it fails with
   `required variable NEXUS_COOKBOOK_CA_FILE is missing a value`.

   Check with `docker ps` that the agent, Redis and ChromaDB are running. If the
   agent image is missing, rebuild it before going on; do not use the Stage 5
   sidecar as a replacement.
4. Sign in again. Sessions made by Stage 5 live in a file that Stage 4 does not
   read, and the Redis sessions from before the transition may have expired.

## Vectors added after the transition

Documents added while Stage 5 ran exist only in the app's vector store,
`%LOCALAPPDATA%\Nexus AI\Vectors`. ChromaDB holds the data as of the transition,
so after the rollback those newer documents do not appear in searches.
The Stage 5 store folder is left untouched, so nothing is lost.

There is no reverse export (store file to ChromaDB): `nexus-vector-import`
accepts only `--export` and `--vectors-dir`. On 2026-12-25 the owner accepted
this gap for Stage 5 instead of the reverse export the design planned. If the
newer documents are needed after a rollback, upload their original files again
through the Stage 4 app, and leave the store folder where it is.

## After a rollback

- Stage 5 files stay where they are (`sidecar` folder, release exe, export
  folder). Remove nothing without the owner's approval.
- **Keep** `%LOCALAPPDATA%\Nexus AI\Vectors`. Don't move it, and don't export or
  import again.
- **Check the count** before switching. Run this while the Stage 4 app and
  ChromaDB are still up. The `cortex_docs` count should still equal the count the
  transition export printed. A match shows nothing was added during the rollback:

  ```powershell
  $b='http://127.0.0.1:8100/api/v2/tenants/default_tenant/databases/default_database/collections'
  $c=(Invoke-RestMethod $b) | ? { $_.name -eq 'cortex_docs' }
  Invoke-RestMethod "$b/$($c.id)/count"
  ```

- **Switch forward**:
  1. Close the Stage 4 app.
  2. Stop the agent container first, then Redis and ChromaDB, with `docker stop`.
     Don't remove them.
  3. Copy the branch's `docker-compose.yml` back into the runtime folder.
  4. Start the Stage 5 app and click **Start services**.
- If new documents were uploaded while rolled back, they exist only in ChromaDB.
  The importer can't merge them (it exits 3 on a store with other records), so
  upload them again through the Stage 5 app. Files first added in Stage 5 are
  already in the store, even if you uploaded them again while rolled back.
