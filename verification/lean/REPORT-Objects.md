# Report: pl-objects (Lean 4)

File `PaperRustProof/Objects.lean`, namespace `PaperRustProof.Objects`. Check:
`lake env lean PaperRustProof/Objects.lean` – no errors, no warnings, no `sorry`, no own axioms. 16 main theorems.

## What is modelled (`crates/pl-objects/src`)

`tagtree.rs` (`chain_from`, `height`, `check_parent`, depth limit 5), `write.rs` (create/update uniqueness checks
incl. owner handling), `bulk.rs` (delete set incl. descendants, owner rules of bulk permission changes).

## Theorems

| Theorem | Plain words |
|---|---|
| `check_ok_keeps_depth` (O1) | If the tree obeys the depth limit and `check_parent` says Ok for an existing tag, the tree after the move obeys it too. |
| `check_ok_no_cycle` (O2) | ... and has no cycle. |
| `create_ok_keeps_depth` (O3) | Same for a newly created tag. |
| `check_refuses_cycle` (O4) | Moving a tag below itself or a descendant is always refused. |
| `refused_write_would_cycle` | Such a refusal is never spurious: the write would close a cycle. |
| `seed_examples` | The tree of the Rust unit tests gives the same answers in the model. |
| `depth_limit_tight` | Level 5 is reachable, the limit is exact. |
| `delete_set_closed` (O5) | The set deleted with a tag is closed under "child of". |
| `bulk_delete_covers_descendants` (O6) | Bulk delete removes every descendant, no orphan remains. |
| `update_keeps_unique` (O7) | After the fix every accepted update keeps (owner, name) unique. |
| `rename_unowned_refused` | The O-F1 request is now refused. |
| `untouched_name_never_refused` | An update that changes neither name nor owner is never refused by this check. |
| `create_keeps_unique` (O8) | Create keeps (owner, name) unique. |
| `bulk_owner_rules` (O9) | Bulk set_permissions: only owner/superuser/unowned objects are changed. |
| `bulk_one_foreign_refuses` (O10) | One foreign object in the list refuses the whole request. |

## Findings

**O-F1 (fixed)** – `write.rs` `update` (line ~522; helper `late_unique_probe` at line 323). A PUT/PATCH that
renames an object without `owner` in the request ran the late (owner, name) check only when `owner` was in the
request. Renaming an unowned object to the name of another unowned object passed every check, and the UPDATE then
hit the partial unique index `documents_*_name_uniq` -> HTTP 500. Reachable by any user with change permission on
two unowned tags/correspondents/types/paths. upstream has the same 500. Fix: the late check also runs when the
name changes without `owner` (with the stored owner); answer 400
`{"error": "Object violates owner / name unique constraint"}`. Lean:
`Finding.rename_unowned_passes_all_checks`. Test `late_unique_probe_covers_rename_without_owner` (not run yet).
Contract: Known differences in `docs/contract/pl-objects.md`.

## Assumptions

While loops as recursion with fuel (theorems for every fuel ≥ 5); `height` modelled recursively instead of with
an explicit stack; the stored tree obeys the depth limit; requests sequential; names compared exactly.

## Not covered

DRF field parsing (`parse_decimal`, `char_field`, `pk_field`), `treenode::compute`,
`reachable_children`/`collect_rows`, `grantees_after`, SQL text, audit entries, counts, paging slice of the tag
list, `update_document_parent_tags`, concurrency.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`; `rename_unowned_refused` on none.
