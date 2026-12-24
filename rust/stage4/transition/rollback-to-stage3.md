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
