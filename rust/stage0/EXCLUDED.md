# Routes and requests not recorded in Stage 0

Each entry names the route as ``METHOD `path` `` (the form `check-inputs.mjs` looks for), why its real behavior is not recorded, and which safe variant, if any, is in `inputs.jsonl` instead. Route numbers are line numbers in `routes.txt`.

## Not recorded at all

- #42 POST `/cookbook/serve/{name}/stop`: on a real stack it unloads a model from the GPU. It is harmless against the model stub, but the recorded case would then replay against a real Ollama later. No invalid-input variant exists (any name is accepted and forwarded to Ollama).
- #43 POST `/cookbook/serve/{name}/start`: on a real stack it loads a model into VRAM. Same reasoning as stop.

## Real behavior excluded, safe invalid variant recorded

- #3 POST `/auth/google` with a real Google ID token: needs a live Google sign-in, and a well-formed JWT makes firebase-admin fetch Google's public keys over the network. It also writes `users` and a random session. Recorded instead: `{}` (400), broken JSON (400), `idToken` of the wrong type (400), and `"not-a-jwt"` (401 on the record stack, confirmed by a live dry run; it would be 503 if `serviceAccountKey.json` were absent).
- #4 POST `/auth/logout` with A's or B's cookie: deletes the session from Redis, so every later A or B request would get 401. Recorded instead: logout with no cookie, and logout with the throwaway `record-logout` session followed by `/auth/me` (401).
- #28 POST `/cookbook/download` with a real `repo_id`: downloads from HuggingFace and creates a random job id. Recorded instead: `{"repo_id":"bad"}` (400) and `{}` (422).
- #30 DELETE `/cookbook/downloaded/{repo_id}` with a real `repo_id`: `rmtree` of downloaded files and cache, plus an Ollama purge. Recorded instead: `/cookbook/downloaded/bad` (400).
- #33 POST `/cookbook/serve` with a real `repo_id`: starts a thread that uploads a GGUF to Ollama. Recorded instead: `{"repo_id":"bad"}` (400).
- #35 DELETE `/cookbook/serve/{name}` with a valid name: purges model files from Ollama's store. Recorded instead: `bad%20name` (400).
- #37 POST `/cookbook/serve/active` with a valid name: writes `active_model.json`, which changes later `/agent/run` calls without an explicit model. Recorded instead: `{}` (422).
- #40 POST `/cookbook/serve/{name}/config` with a valid body: writes the serve registry, which changes local-agent options for later runs. Recorded instead: `{"backend":"x"}` (422).

## Agent requests excluded (route #19 POST `/agent/run` is recorded for the local model)

- `agent:"image"` and `agent:"image_gen"`: download from Pollinations over the internet with no key gate.
- `agent:"search"`, and `agent:"auto"` or no agent with prompts containing search, amazon, trending, news, image, picture or photo: the keyword router sends them to DuckDuckGo.
- `agent:"auto"`, `"chat"`, `"pdf"`, `"ppt"`, `"pdf-rag"`, `"image-analyzer"` with a real file, and `"coding"` with a paid model: they need a paid provider (Groq, Mistral, OpenRouter, Bedrock, OpenCode) to produce output. Without keys they return 503, which would record a configuration error rather than app behavior, so Stage 0 leaves them out. The one exception kept is `agent:"coding"` with `model:"local:qwen2.5-coder"`, which stays on the local stub and always answers 503 `LOCAL_MODEL_NOT_RUNNING`.
- A successful coding build (which would exercise the agent's `POST /chat/builds` call): the stub's 17-character reply is below the 200-character minimum, so it cannot succeed in the record stack.
- `/agent/run` with a captured `conversationId`: `{{var}}` cannot be substituted into a request body, so only the fixed not-found id `000000000000000000000000` is recorded.

## Other requests left out

- CORS preflight from a disallowed origin: cors passes it through to the service, which answers with Express's or FastAPI's automatic OPTIONS handling. That is not app behavior worth pinning.
- Uploads over 10 MB (413) and with a wrong field name: they need large or extra fixtures and add nothing the `.txt` rejection does not already cover.
