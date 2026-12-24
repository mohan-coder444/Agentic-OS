# Nexus AI

Nexus AI is a multi-agent workspace for chatting with AI models and generating web prototypes. Use it in a browser or through the Windows desktop app. It runs against a separately configured backend, with support for local models through Ollama.

- **Chat:** Sign in with Google, start conversations, and return to saved messages.
- **Build:** Generate HTML web prototypes, preview them, and reopen saved builds.
- **Cookbook:** Browse compatible local models and manage downloads.

### Stage 4 development branch (Windows)

**Upgrading from Stage 3? Export and verify your Cookbook data before the first Stage 4 Start.** Keep the Stage 3 Compose files and the Python Cookbook container in place until the export and native import have succeeded. Stage 4 Start removes the old container. Its volumes survive, but the export tool needs the container to verify their identity and copy the data. If you already clicked Start, stop the migration and follow the [Stage 3 rollback instructions](rust/stage4/transition/rollback-to-stage3.md) before retrying the export.

Use **Start services** in Nexus AI to prepare the local certificate and start the agent, Redis and ChromaDB. The desktop app serves Cookbook on loopback port 8004. The agent uses a read-only HTTPS connection on port 8006. Ollama stays separately installed.

Deleting a download removes its local files and history. Removing a running model unregisters it from Ollama and leaves downloaded files on disk. For migration status and rollback instructions, see [Stage 4 results](rust/stage4/RESULTS.md).

## Windows desktop prerelease

[Download the Windows x64 installer](https://github.com/mohan-coder444/Agentic-OS/releases/download/v1.0.0-rc.2/Nexus.AI.Setup.1.0.0.exe) or read the [release notes](https://github.com/mohan-coder444/Agentic-OS/releases/tag/v1.0.0-rc.2).

1. Install Docker Desktop and clone this repository.
2. Configure the backend for local use. Follow the [setup guide](SETUP.md#run-the-full-stack) for environment files and service configuration. You’ll need MongoDB and a Firebase project for Google sign-in.
3. Run the Nexus AI installer. When the app asks for a project folder, select the clone containing `docker-compose.yml`, then click **Start services**.

The unsigned installer contains the desktop interface and expects the local Docker gateway at `http://localhost:8005`. Google sign-in opens Chrome, then returns to Nexus AI. If you’re using your own Firebase project, [build the desktop app from source](SETUP.md#desktop-application-windows) with matching Firebase web configuration.

## Run in a browser

Configure the backend as described in [SETUP.md](SETUP.md). Set the Firebase web configuration and `VITE_SERVER_URL=http://localhost:8005` in `frontend/.env`, then run these commands from the repository root:

```sh
docker compose up -d --build
npm --prefix frontend ci
npm --prefix frontend run dev
```

Open `http://localhost:5173`. To confirm the gateway is reachable, open `http://localhost:8005/api`.

## Repository layout

- `frontend/` — React and Vite interface for Chat, Build, and Cookbook.
- `desktop/` — Electron app and Windows packaging.
- `backend/gateway/` — API gateway and session checks.
- `backend/services/` — Auth, Chat, Agent, and Cookbook services.
- `docker-compose.yml` — Local services, including Redis and ChromaDB.

See [SETUP.md](SETUP.md) for build and verification commands, and the [Cookbook README](backend/services/cookbook/README.md) for local model management.
