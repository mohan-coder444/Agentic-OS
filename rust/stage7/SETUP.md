# Setting up Nexus AI Desktop

Nexus AI Desktop is a private, per-user Windows x64 app. The installer holds the
app, its services and the Node agent. It holds no settings, keys or data: you
keep those in a project folder of your own.

Release and daily installation wait for the clean-machine checks in
`testkit/CHECKLIST.md`, which have not been run. The owner approved a personal
install ahead of them on 2026-12-30 (see [RESULTS.md](RESULTS.md)). Upgrade,
repair, interrupted setup and uninstall have not been tried on any machine.

The `build-record.json` delivered with an installer says
which kind it is. Sign-in does not work in a local test build. A personal build
carries the owner's public Firebase web configuration; it is unsigned and not for
distribution.

## Install

1. Close Nexus AI, including the earlier Stage 5 app: it has the same program
   name, and Setup refuses while it runs. Setup never closes it for you.
2. Check the installer against the `SHA256SUMS` delivered with it:

   ```powershell
   Get-FileHash .\Nexus-AI-Setup.exe
   ```

3. Run it. It installs to `%LOCALAPPDATA%\Programs\Nexus AI Desktop`, for your
   account only. Your user folder name may be at most 34 characters.

**SmartScreen.** The installer is not signed, so Windows may warn that it does
not recognise it. Choose **More info**, then **Run anyway**, only if the hash
matches. Do not turn SmartScreen off.

**WebView2.** Windows normally has it. If it is missing, Setup installs it with
a small Microsoft download and needs internet.

Setup exit codes: 0 done, 1 cancelled, 2 Nexus or another setup is running,
3 refused before changing anything (the message says why), 4 the update or
removal did not finish (read the message, then run Setup or uninstall again).

Setup leaves an existing **Nexus AI Desktop** shortcut, on the desktop or in the
Start menu, as it is. If you already had one, check that its target is in the
install folder above.

## The project folder

Choose it on the start screen, then press **Start services**. Keep using the
same folder: Cookbook data is stored by its path.

| File | Needed | Settings |
|---|---|---|
| `backend/gateway/.env` | Yes | `JWT_SECRET` |
| `backend/services/auth/.env` | Yes | `MONGO_URI`, `FIREBASE_PROJECT_ID` |
| `backend/services/agent/.env` | Yes, may be empty | Agent and provider settings |
| `.env` | Created on first Start | `NEXUS_SERVICE_KEY` |
| `backend/services/cookbook/.env` | No | `HF_TOKEN` |

Made-up examples. Replace every value with your own.

```text
# backend/gateway/.env
JWT_SECRET=example-only-use-a-long-random-string

# backend/services/auth/.env
MONGO_URI=mongodb+srv://<user>:<password>@<cluster-host>/<database>
FIREBASE_PROJECT_ID=example-project-id

# backend/services/cookbook/.env
HF_TOKEN=<optional-hugging-face-token>
```

- Keep your existing `JWT_SECRET`; a new one ends existing sign-in sessions.
- Without `FIREBASE_PROJECT_ID`, the app reads `project_id` from
  `backend/services/auth/serviceAccountKey.json`.
- Leave `NEXUS_SERVICE_KEY` out and Start adds it to `.env`. If it is there,
  Start leaves it unchanged.
- A folder that lacks a required file or setting is refused, and nothing is
  written to it.

The agent file takes any of these. Set only what you use:

```text
# backend/services/agent/.env
GROQ_API_KEY=<key>
MISTRAL_API_KEY=<key>
OPENROUTER_API_KEY=<key>
OPENCODE_ZEN_API_KEY=<key>
OPENCODE_ZEN_MODEL=<model>
OPENCODE_ZEN_BASE_URL=<url>
AWS_BEARER_TOKEN_BEDROCK=<key>
BEDROCK_REGION=<region>
BEDROCK_MODEL_ID=<model>
BEDROCK_MAX_TOKENS=8000
CODING_MAX_TOKENS=1000
TAVILY_API_KEY=<key>
AWS_ACCESS_KEY_ID=<key-id>
AWS_SECRET_ACCESS_KEY=<secret>
AWS_REGION=<region>
AWS_S3_BUCKET=<bucket>
LOCAL_LLM_MODEL=<model>
OLLAMA_EMBED_MODEL=nomic-embed-text
```

The app sets the ports, service addresses, the local Ollama address and the
upload and temporary folders itself, whatever these files say.

## Ollama

Local models run in Ollama, which you install and start yourself; the app
expects it at `http://127.0.0.1:11434`. Without a `MISTRAL_API_KEY`, the agent's
memory also needs the embedding model (`nomic-embed-text` unless
`OLLAMA_EMBED_MODEL` names another).

```powershell
ollama pull qwen2.5-coder:3b
ollama pull nomic-embed-text
```

Attendance edits use `qwen2.5-coder:3b` only, and only the exact reviewed
build of it. A different build under the same name is refused.

## Attendance runner

Only verifying an attendance build needs Docker. Setup neither installs Docker
nor ships or pulls an image. On a new PC, install Docker Desktop, then build the
runner once from a source copy you trust (the build downloads its base image and
a browser):

```powershell
docker build -t nexus-attendance-runner:desktop-v1 desktop/attendance-runner
```

The app runs only that local image. Without Docker or the image, verification is
blocked and the last accepted project stays.

## Ports and the Cookbook warning

Nexus uses 4321 and 8001 to 8007 on this PC. It never stops another program
that holds one, and the message names the port. If 4321 is taken, the app does
not open: free the port and start it again. For 8001 to 8007, free the port and
press **Start services** again.

If 8004 or 8006 is taken, sign-in and chat still work and a short warning says
the Cookbook is off. Free the port, then press **Stop agent** on the sign-in
screen and **Start services**, which restores the agent's Cookbook connection.
If you are already signed in, close Nexus AI and open it again.

In a small window, scroll the sign-in screen to reach its buttons.

## Your data

Upgrading, repairing and uninstalling leave your project folder,
`%APPDATA%\nexus-ai-desktop` (settings and attendance),
`%LOCALAPPDATA%\com.nexusai.desktop` and `%LOCALAPPDATA%\Nexus AI` in place.
Do not add files to the install folder: Setup then refuses to update it and
names the file.

## Going back to Stage 5

Before installing, keep a copy of the Stage 5 program together with its
`sidecar` folder. For the 2026-12-30 install on the owner's PC, that copy is in
`%LOCALAPPDATA%\nexus-rollback-before-stage7\app`. These steps have not been
run as a rollback exercise. To return to Stage 5:

1. Close Nexus AI Desktop.
2. Check that no `nexus-ai-desktop` or agent `node` process remains and that
   the ports are free. This should list nothing:

   ```powershell
   Get-NetTCPConnection -State Listen | Where-Object { $_.LocalPort -eq 4321 -or ($_.LocalPort -ge 8001 -and $_.LocalPort -le 8007) }
   ```

3. Start the preserved Stage 5 program, with its sidecar beside it, and use the
   same project folder.

No database change needs undoing. Stage 7 can stay installed, but run only one
of the two at a time.
