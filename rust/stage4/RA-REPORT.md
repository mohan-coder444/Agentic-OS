# Stage 4 Cookbook scoring pilot

On 2026-12-20, Rust Anything analyzed a scratch copy of Python `hwfit`
for the `hwfit.fit.analyze_model` port. It reported one unit (1,379 lines),
13 exports, 11 bridgeable exports and a caution rating.

| Analysis finding | Count |
| --- | ---: |
| Dynamic typing | 41 |
| Regex syntax | 13 |
| String offsets | 8 |
| Division | 7 |
| Integer handling | 6 |
| Unordered iteration | 1 |

Only `rules` and `analyze` ran for this pilot. Calling the existing Rust
scorer from Python needed a separate bridge. We skipped bridge generation,
recording and diffing, so Rust Anything produced no function comparison or
mismatch count.

## Independent comparisons

At `8858a2c`, all 10 `cookbook_fit` tests passed. The repository's
[Python oracle](README.md) contains **7,808 rows total** across eight
hardware profiles, including 21 option cases per profile. The Rust scorer
matched the captured rows and the serialized case 103 response.

Review found a discrepancy for floating-point context lengths outside the
shipped catalog. After the fix, 2,688 additional comparisons, including
1,248 that exercised context halving, produced zero mismatches.
The subsequent HTTP replays test the application separately.
