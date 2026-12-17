# Report: pl-fields-views (Lean 4)

File `PaperRustProof/FieldsViews.lean`, namespace `PaperRustProof.FieldsViews`. Check:
`lake env lean PaperRustProof/FieldsViews.lean` – no errors, no warnings, no `sorry`, no own axioms.
19 guarantees and 2 documented limits, no Rust change.

## What is modelled (`crates/pl-fields-views/src`)

`fields.rs` (`check_int`, `choice_int`), `saved_views.rs` (`validate_rules`, `insert_rules`,
`visible_ids`/`apply_visibility`, `unique_violation`, create/update owner and uniqueness logic),
`custom_fields.rs` (`check_select`, `check_currency`, `validate`, merge in `update_inner`, `id as i32`),
`bundles.rs` (`validate_document_ids`, `validate_expiration_days` + `expiration_for`,
`mark_pending`/`restore_build_state`/`rebuild_flow`), `bundle_task.rs` (`is_safe_slug` byte rule).

## Theorems

| Theorem | Plain words |
|---|---|
| `check_int_spec` (V1) | `check_int` accepts exactly the values within the bounds, unchanged. |
| `rule_type_storable` (V2) | A rule type that passed validation (0..50) is stored unchanged by `as i16`. |
| `id_cast_exact` (V3) | `id as i32` does not change an id that exists in the int4 column. |
| `rules_ok_complete` (R1) | Accepted filter rules: one rule per item, none dropped, all types valid. |
| `rules_err_exact` (R2) | Refusal exactly when an item is invalid; reported indexes are exactly the invalid positions. |
| `visibility_spec` (P1) | show_on_dashboard/show_in_sidebar: true adds the view, false removes it, absent leaves the list; other ids and the other list untouched. |
| `visibility_unreadable` (P2) | If a stored list is unreadable nothing is written. |
| `create_keeps_unique` (S1) | Creating a saved view keeps (owner, name) unique. |
| `foreign_user_cannot_take_over` (S2) | A non-owner, non-superuser cannot change owner or permissions of an owned view. |
| `update_with_owner_keeps_unique` (S3) | An update that carries `owner` keeps (owner, name) unique. |
| `select_ok_spec` (C1) | `check_select` says Ok only for a non-empty option list with non-empty labels; afterwards every option has an id. |
| `create_select_good` (C2) | Every created select field has a usable option list. |
| `update_select_good` (C3) | After any accepted PUT/PATCH a select field has a usable option list, whatever was stored before. |
| `create_monetary_currency` (C4) | A monetary field created with a string default_currency has it empty or 3 characters. |
| `document_ids_spec` (B1) | Accepted document_ids: non-empty, complete, all ≥ 1, no duplicates. |
| `expiration_ok` (B2) | For expiration_days 1..36500 the expiry is computed without error and lies after creation. |
| `rebuild_all_or_nothing` (B3) | Rebuild either queues the task and leaves the bundle pending, or changes nothing. |
| `rebuild_refuses_live_processing` (B4) | A bundle a live task is processing is never reset. |
| `slug_rules` (B5) | A safe slug has no separator/dot/colon/NUL; every slug the API generates is safe. |

## Limits (proved, identical to upstream, NOT changed)

- `Limit.rename_without_owner_duplicates`: renaming a saved view without `owner` in the request is not checked
  for uniqueness; two views of one owner can end with the same name. No 500 (the table has no unique
  constraint). Written in the contract (`docs/contract/pl-fields-views.md`, "unique-Prüfung (nur wenn `owner` im
  Request)"). Code: `saved_views.rs` `update_inner`.
- `Limit.monetary_patch_skips_check`: a PATCH of `extra_data` alone on a monetary field skips the currency check
  (a 4-character currency is stored). Code: `custom_fields.rs` `validate`.

Open decision: whether PaperRust should be stricter than paperless-ngx here.

## Assumptions

Tables as lists, sequential requests; strings abstract (name = number, label = length, slug = byte list); JSON
reduced to the cases the code distinguishes; `BTreeSet` via membership; `as i16`/`as i32` as two's-complement
wrap; chrono limit for days as |days| ≤ 106751991167 and a parameter `maxT` for the largest instant (B2 needs
"now + 100 years ≤ maxT").

## Not covered

DRF text parsing, `validate_display_fields`, share link create/delete, bundle create flow and the ZIP build,
`query.rs` filters (`parse_number`, LIKE escaping, ordering), authz SQL conditions, audit entries, custom field
delete cascade, `process_cf_select_update` queueing, concurrency.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
