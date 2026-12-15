# Website Build: saved sites and targeted edits

## Goal and scope

Keep a working website across refreshes and server restarts. A follow-up like
“change the hero title” modifies the open site, preserving unrelated code.
Keep a way back if the result isn't what the user wanted. Scope is Website in
Build. Chat, Data apps, desktop Attendance, streaming and starter screens are
outside this change.

## Approaches

The user selected **grouped versions**: one sidebar row per site, with earlier
versions available inside it. A standalone save for every edit would reuse
today's API but clutter the sidebar and obscure which site each edit belongs to.
Overwriting a single copy would lose recovery. For editing, use targeted text
changes rather than asking the model to rewrite entire pages: exact matches
can fail on ambiguous input, but prevent accidental changes outside those spans
and reduce output truncation. The implementation choices below are proposed.

## Experience

1. Generate saves version 1. Opening Build again after refresh restores the
   last saved site for this signed-in account. Persist only its ID per account
   and origin; load current files from the service. Clear selection on New build
   or deletion. Missing or inaccessible sites never become implicit new edits.
2. With a site selected, the prompt action is **Update site**. Keep the preview
   visible while editing. Every successful save increments the version. The
   sidebar keeps the original title. **New build** starts a separate website.
3. A version picker opens earlier snapshots for preview, code and download.
   **Restore** copies a selected older version into a new latest version without
   inference. Only the latest version accepts edits. Delete confirms removal
   of the whole website including its versions.
4. Do not replace the last saved version on failed edits. Explain the error;
   retry uses the same site, version, prompt, model and reference context.
   A conflicting save prompts a reload rather than silent reapplication.
   A failed first save shows an unsaved, downloadable preview and a save retry
   without another generation. Disable edits until it is saved. Ignore stale
   responses after switching sites/accounts, starting over or deleting.
   For this initial save only, `/agent/run` can return files without an ID.
   Keep them in the active account's memory, explicitly warn that refresh or
   switching accounts discards the draft, and retry via authenticated
   `POST /chat/builds`. Do not use this path to update a saved website.

## Storage and API

- Extend the existing Chat BuildSession document with a version number and
  previous full snapshots (files, prompt, model, timestamp). Old documents
  read as version 1. Keep the latest files at top level. List returns metadata
  only. Detail retrieves current files and version summaries; request a specific
  version for old files. No destructive migration.
- Use one atomic owner + expected-version update, appending the former latest
  and replacing current fields together. Reject stale writes with 409, missing
  or foreign sites with 404. No upsert, no silent eviction. Bound total history
  by bytes below MongoDB's document limit. At capacity, refuse further
  edits/restores, explain why and preserve browsing and downloads. Never
  discard old versions automatically.
  Delete remains owner-scoped and deletes the entire document.
- Match these operations in the loopback preview, for the agent's internal
  Chat requests and authenticated browser routes. Persist atomically under
  the existing per-port data directory with separate account ownership. Keep
  synthetic conversations independent. Use the existing signed preview
  session (`preview-first` or `preview-second`). The gateway overwrites
  browser identity headers; the agent forwards that verified `x-user-id`
  through the internal Chat path. Never accept an owner from the payload.
- Use the existing coding-only `/agent/run` path without a conversation.
  Follow-ups supply a build ID and expected version, never client-supplied
  source files. Resolve owner from verified session, fetch and check current
  site before inference, then conditionally save. The saved version returned
  by the service is authoritative. Surface persistence errors; after ambiguous
  edit timeouts refresh current version before retrying. If it advanced,
  report that a newer version exists and require review; do not attribute
  it to the timed-out attempt or replay the edit. If unchanged, allow manual
  retry with the original expected version. If offline, keep the preview
  and retry the status check first.

## Editing constraints

- Pass the current HTML and optional CSS/JS as bounded untrusted data, separate
  from system instructions. Support `index.html`, `style.css`, `script.js`.
  Reject unsupported, oversized or incomplete input rather than silently
  truncating files. Preserve references and workspace restrictions. Keep
  Auto edits local by default; support explicit local and configured hosted
  chat models including Muse and Nemotron. Where an older provider lacks
  edit support, explain which supported choice to select. No automatic paid
  fallback. Keep zero-price caps. Local-only and selected context force local.
  Clearly indicate when an explicit hosted edit sends site source to the model.
  Hosted edit support follows the configured `HOSTED_MODELS` registry
  (Gemini, Mistral, free OpenRouter). Explain unsupported legacy choices
  before submission and reject them server-side before inference.
- Use only the current request's attached document text and workspace
  selections. Keep them for that attempt's retry in account-scoped memory,
  never in snapshots or automatically restored after a refresh. Skills or
  attached tool results always force local inference. A document reference
  follows the selected provider as it does for a new build.
- Require a small JSON array of file, exact search text and replacement.
  Apply only unique, non-overlapping matches in original files, all or nothing.
  Reject malformed, truncated, unchanged or invalid results and missing page
  content. Never execute generated code on the server. Keep the sandboxed
  preview. Structural checks do not prove visual correctness; retain versions.
- Leave precise size limits, endpoint naming, accessibility details and
  test harness choices to implementation within existing stack and conventions.

## Acceptance

Exercise create → refresh → two edits → reopen an older version → restore →
restart. Verify rendered content and unchanged unrelated code, a single
sidebar entry, independent New build, legacy site compatibility, deletion and
account isolation. Test interrupted saves, concurrent tabs, invalid model
output, missing files, retry and account switching. Check local and free hosted
paths, unchanged privacy constraints and no provider fallback. Include a
real rendered browser check, not just an HTML-length assertion.
