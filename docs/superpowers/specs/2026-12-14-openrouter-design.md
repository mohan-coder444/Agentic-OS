# Free OpenRouter models and Auto routing

Add Muse Ember 1.1, Nemotron 3 Ultra and Nemotron 3.5 Super VL to Chat and Build through the server's hosted registry. Use only their `:free` endpoints with `NEXUS_OPENROUTER_CHAT_KEY`; do not activate paid DeepSeek or silently change models on failure.

## Approaches

Keeping Prefer local routing entirely on device avoids transmitting prompts but bypasses the requested primary router. The user chose Decider first even with Prefer local: only the current prompt goes to OpenRouter/Perplexity. Prefer local still defaults to local generation.

Explicit agents bypass classification. Auto tries `perplexity/pplx-decider-v1.3:free` through Decisions, then Laya on failure or uncertainty (1.5 seconds each). Keep existing Groq and keyword fallback where allowed. With local-only mode or selected workspace context, skip hosted classification and use local Laya then keywords. Keep existing six labels and record routing outcomes without secrets or prompts.
