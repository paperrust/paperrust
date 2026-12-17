# Report: pl-settings (Lean 4)

File `PaperRustProof/Settings.lean`, namespace `PaperRustProof.Settings`. Check:
`lake env lean PaperRustProof/Settings.lean` – no errors, no warnings, no `sorry`, no own axioms.
8 main theorems, 1 finding theorem.

## What is modelled (`crates/pl-settings/src`)

| Rust | Model |
|---|---|
| `layer.rs`: `lookup_origin`, `Settings::build` (rule N, rule C/D/X, the effective `Env`) | per setting: process value, file value, database row (none / readable / unreadable), default |
| `value.rs`: `parse_from_env`, arm `Ty::Int { min, max }` | bounds check on an integer |
| `store.rs`: `plan`, `mask`, `export_locked`, `import_changes` (masked secrets) | each change classified in code order; loop with early return and collected errors |
| `appconfig.rs`: `truthy`, `column_wins`, `resolve` | column reduced to null / bool / other-with-truthiness |
| `pl-core/src/config.rs`: `Env::get`, `Env::apply_overlay` | repeated from `Core.lean` (files do not import each other) |

## Theorems

| # | Name | Plain words |
|---|---|---|
| 1 | `buildN_precedence` | Value = first present of process environment, database, file, default; the source label names that layer; locked exactly when the process environment sets it. |
| 2 | `buildN_unreadable` | A secret row that cannot be decrypted behaves like no row. |
| 3 | `buildEnvOnly_spec` | Bootstrap / environment-only settings are always locked and never take a database value. |
| 4 | `effective_agrees`, `effective_frame` | The value the server reads from the effective environment equals the value on the settings page; a stored value does not affect other settings. |
| 5 | `checkInt_iff` | An integer passes exactly when it is inside the declared bounds, both ends included. |
| 6 | `plan_sound`, `plan_complete` | A planned write contains only known, writable, unlocked keys with in-range values, and exactly the requested rows; one bad entry means nothing is written. |
| 7 | `secrets_masked`, `export_import_round_trip` | Export without `include_secrets` and the history text do not depend on the secret; importing such an export does not touch it; everything else round-trips. |
| 8 | `resolveAc_spec` | Rule AC: a NULL column never applies; an explicit boolean `false` applies; an empty non-boolean falls back to environment, then default. |

## Findings

- **S1 (fixed)** `layer.rs:292-297` (`Settings::build`): once any setting was stored in the database, the
  effective env was rebuilt with `Env::from_pairs` and lost which names came from the file. The page showed the
  process value, the server used the file value. Fix: `layers.env.with_overlay(&values)`. Lean:
  `Finding.s1_page_and_server_disagreed`. Test `effective_env_keeps_process_over_file_across_names` (not run yet).
- **S2 (fixed by the coordinator, follow-up of Queue Q-F2, no Lean model)** `schema.rs`:
  `PAPERRUST_QUEUE_VISIBILITY_TIMEOUT` accepted any value ≥ 0 on the settings page, while the queue refuses
  values below 1 s at start. Now type `FLOAT1` (minimum 1).

Open: `INT0`/`INT1` have no maximum, so the two guard keys (`PAPERRUST_GUARD_WINDOW_MINUTES`,
`PAPERRUST_GUARD_SCAN_INTERVAL`) accept any large number here; pl-guard limits them itself (Guard G3).

## Assumptions

`def.env_names()` equals `candidates(def.key)`; no two settings share a name; desktop-managed names count as
process environment; the integer parser is taken as given; `apply` writes exactly the planned rows.

## Not covered

Validation of float/choice/cron/time zone/URL/JSON, secret encryption, `rekey`, reload path, AC write path,
concurrency.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
