# Report: pl-workflows (Lean 4)

File `PaperRustProof/Workflows.lean`, namespace `PaperRustProof.Workflows`. Check:
`lake env lean PaperRustProof/Workflows.lean` – no errors, no warnings, no `sorry`, no own axioms.

**Scope note:** `pl-workflows` is CRUD and validation only. Trigger matching, action effects, scheduled-trigger
date arithmetic and "no action runs for a non-matching document" live in `pl-matching` / `pl-consumer` and are
NOT proved here (see `REPORT-Matching.md`).

## What is modelled (`crates/pl-workflows/src`)

`cfquery.rs` `validate`, `parse_expr`, `parse_logical`, `parse_atom` (`MAX_DEPTH` 10, `MAX_ATOMS` 20),
`categories`, `exprs`, `validate_op`, list rule of `run_validation`; `serializers.rs` `trigger_validate`
(consumption rule), `action_validate`; `write.rs` `merge_passwords`, `merge_headers`, `m2m_set`,
`update_triggers_and_actions`, `without_foreign_id`, `upsert_actions`, `orphan_ids`, `prune_detached`,
`delete_workflow`.

## Theorems

| Theorem | Plain words |
|---|---|
| `lookups_bounded` | Whatever query is submitted, validation makes at most 20 database lookups. |
| `accepted_is_small` | An accepted query has at most 20 conditions and depth at most 10. |
| `depth_limit_sharp` | Depth 10 is accepted, 11 is not. |
| `op_table` | Date component prefix only on date fields; ordering operators only on date / integer / float / monetary; substring operators only on text and monetary; `contains` only on document links; unknown operators never. |
| `basic_ops_everywhere` | `exact`, `in`, `isnull`, `exists` work on every field type. |
| `range_and_in` | `range` needs exactly two valid bounds, `in` at least one valid value. |
| `consumption_needs_filter` | An accepted ingestion trigger has the key `filter_mailrule` or a non-empty file name or path filter. |
| `null_mailrule_is_enough` | Sharpness: `"filter_mailrule": null` alone is enough (same in paperless-ngx). |
| `action_complete` | An accepted action has what its type needs (e-mail data, webhook data, non-blank passwords, known AI fields). |
| `merge_passwords_spec` | A masked password keeps the stored one of the same position; length kept; other length refused; the mask is never stored. |
| `merge_headers_spec` | A masked header keeps the stored value of the same name; names and order as sent; no mask stored. |
| `m2m_set_exact` | After setting links exactly the requested ids are linked; only surplus links are deleted. |
| `updates_stay_inside` | Saving a workflow only updates rows that already belong to it; on create nothing existing is updated. |
| `order_is_position` | Actions get order 0, 1, 2, ... in the order sent. |
| `prune_only_unused` | Pruning deletes only detached rows nobody links to and no else-branch actions. |
| `delete_workflow_spares_shared` | Deleting a workflow keeps what other workflows use and leaves no link to a deleted row. |

## Findings

None. No Rust change.

## Assumptions

JSON reduced to the cases the code distinguishes; validity of one query atom is a given Boolean, one atom = one
lookup; link table without duplicates; secrets abstract, the mask is one distinguished value; one transaction, no
concurrent writer.

## Not covered

See scope note; also concurrent writers, SQL text, `py_set_order`, `pyfmt`, DRF field validators,
`url_validator`, Jinja validation, value validation of query atoms other than lists, stored-row lookup in
`keep_stored_passwords`, permissions and response serialisation.

## `#print axioms`

All 16 theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
