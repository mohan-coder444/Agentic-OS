# Roll back to Stage 3

Run from the selected runtime folder in PowerShell:

1. Close the Stage 4 app.
2. Restore the runtime folder's `docker-compose.yml` and
   `docker-compose.override.yml` from the `*.stage3` backups taken in task 16
   step 7.
3. Run `docker compose up -d` with no profile. This recreates the agent with
   `http://cookbook:8004` and starts the Python Cookbook on its original volumes.
4. Start `rollback\stage3\nexus-ai-desktop.exe` and click **Start services**.

Do not enable the Node gateway profile: Stage 3 serves the gateway itself.

If a Stage 4 import fails and you need the legacy Cookbook back from a
stopped container, run (PowerShell, from the repo root):

    ./rust/stage4/transition/export-legacy-cookbook.ps1 -ExpectedImageId <image-id-from-inspect> -OutDir <fresh-empty-folder> -RestartOnly

`-RestartOnly` repeats the identity checks and then only runs
`docker start <inspected-id>`. To export the legacy state before import:

    ./rust/stage4/transition/export-legacy-cookbook.ps1 -ExpectedImageId <image-id-from-inspect> -OutDir <fresh-empty-folder>

The export refuses unsafe, nonempty or reparse-point destinations, an
identity mismatch, or active downloads; it stops the container only after
those checks pass.
