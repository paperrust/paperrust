# Report: pl-dbmigrate (Lean 4)

File `PaperRustProof/Dbmigrate.lean`, namespace `PaperRustProof.Dbmigrate`. Check:
`lake env lean PaperRustProof/Dbmigrate.lean` – no errors, no warnings, no `sorry`, no own axioms.
14 main theorems, no findings, no Rust change.

## What is modelled (`crates/pl-dbmigrate/src`)

`schema.rs`: `check_migrations` classification chain, `MigrationCheck::ok`; `catchup.rs`: `plan`,
`last_recorded`, the insert order of `apply_in_place`, the `Plan::adapt` loop, `Adapt::apply`; `migrate.rs`: the
decision in `precheck_source`, `target_state_after_failure`; `hash.rs`: the encoding hashed by `row_hash`,
`TableHash::add`; `api.rs`: the index arithmetic of `pick_sample`.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| D1 | `check_ok_iff`, `future_migration_is_unknown` | "Exactly the expected version" means all expected applied and no unknown row; a row of an installed app that no table knows is unknown. |
| D2 | `unknown_row_is_refused` | One unknown row gives no plan, only the "newer version" error. |
| D3 | `plan_spec` | Steps are exactly the missing migrations that have a step, in SQL-file order, each once; marks are missing squash rows; every missing migration is a step or mark; documents.1075 only together with the 2.x→3.0 marker. |
| D4 | `recorded_once` | Recorded rows are pairwise different and none is already in `django_migrations`. |
| D5 | `second_run_plans_nothing` | After recording, the state is "expected"; a second run plans nothing. |
| D6 | `precheck_sound` | The copy goes on only if the source has no unknown row and every expected migration is applied, a step or a mark. |
| D7 | `last_recorded_spec` | The "was it committed?" probe looks at the last insert; there is none exactly for an empty plan. |
| D8 | `adapt_apply_spec`, `adapt_identity` | A copied row gets, column by column, what the caught-up migrations would have made of it; no column shift; identity without plan data. |
| D9 | `target_state_spec` | "Rolled back" only when the target was probed and empty; "committed" only when writing started and objects were found; "untouched" only when nothing was written. |
| D10 | `enc_row_injective` | Different rows give different hash inputs (NULL vs. empty string, no moving cell boundary). |
| D11 | `table_hash_order_independent` | The table checksum is independent of row order. |
| D12 | `sample_idx_spec` | Sample indices are in range, include first and last, are strictly increasing, and never divide by zero (n ≥ 2, n < len). |

Observation, not a defect: in the copy path, a plan that contains 2.x-file steps for a source that is not a 2.x
source is stopped only by the later column/table comparison, not by the planner itself.

## Assumptions

Migrations are number pairs; the embedded tables are parameters, so the theorems hold for any content; step names
and the expected list are distinct where stated; SHA-256 is not modelled (D10 is about the hashed bytes).

## Not covered

The SQL of the catch-up steps and their effect on the schema, the data migrations, value conversion, the copy
itself, `verify.rs`, `switch.rs`, path handling in `assist.rs`, ZIP reading, `pick_sample` for n = 1 or n ≥ len.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
