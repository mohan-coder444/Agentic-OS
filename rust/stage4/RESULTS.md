# Stage 4: Windows Cookbook

Stage 3 remains live. The Stage 4 branch is undergoing isolated verification.

## Evidence from individual tasks

| Check | Evidence | Scope |
|---|---|---|
| [Scoring pilot](RA-REPORT.md) | Eight hardware profiles | Python oracle and Rust comparisons |
| Replay at `600b6bf` | 98/98 originals, 25/25 Stage 3 extras and 10/10 Stage 4 extras, twice each | Synthetic database, model stub and pinned hardware. Case 103 passed without an exception. |
| Import and export through `56d8edd` | 9 importer unit tests, 6 CLI tests, 20 export tests | Synthetic fixtures and fake Docker. Success used a temporary script copy with a small test blob. Production pins stayed fixed. |
| Windows UI at `87fc57c` | 16/16 Cookbook tests and frontend build passed | Pure helpers and extracted request handlers. Visual verification remains pending. |

## Final branch verification

Pending: full suites, final release hash, preserved Stage 3 hash, attendance policy comparison and independent branch review. Repeat all three replay suites twice on the final binaries. Record the first failure and any rerun separately. Verify isolated desktop smoke, attendance and the host hardware scan.

## Live acceptance

Awaiting owner authorization. Record the dry run, legacy export and native import checks, service ownership, agent TLS, model selection and chat. Obtain separate approval for a disposable download and registration test and the [Stage 3 rollback exercise](transition/rollback-to-stage3.md).

## Measurements and open issues

App and container memory, Docker and WSL usage, launch time, gateway latency and scan time remain unmeasured on the final build. The intermittent WebView2 reload denial and unbounded attendance output drain (`verify.rs:539–554`) remain open.
