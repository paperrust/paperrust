# Report: pl-api-v2 (Lean 4)

File `PaperRustProof/ApiV2.lean`, namespace `PaperRustProof.ApiV2`. Check:
`lake env lean PaperRustProof/ApiV2.lean` – no errors, no warnings, no `sorry`, no own axioms.
14 main theorems, no findings, no Rust change (`folders.rs` untouched). The concurrency properties of the folder
tree are model-checked in TLA+ (`verification/folders`) and not repeated.

## What is modelled (`crates/pl-api-v2/src`)

`folders.rs` (`creates_cycle` with its `seen` set, the `parent` decision of `patch` incl. the "parent unchanged
-> no checks" shortcut and `unwrap_or(0)`, both `delete` modes, `check_contents_movable`, `Access::cond`,
`may_set_owner`, `PermSet::rows`, `shown_parent`, owner rules of create/patch), `handlers.rs` `parse_limit`,
`d2.rs` `parse_int`, `files.rs` `parse_range`, `settings.rs` `history` (limit clamp and the filtered cursor loop).

## Theorems

| Theorem | Plain words |
|---|---|
| `creates_cycle_exact` (F1) | On a forest, `creates_cycle` is true exactly when the folder is the new parent itself or one of its ancestors. |
| `move_keeps_forest` (F2) | A move it lets through leaves a forest (no cycle). |
| `refused_move_would_cycle` (F3) | A refused move would really have closed a cycle. |
| `cycle_examples` | The tree of the Rust unit test `cycles` gives the same answers. |
| `patch_keeps_forest` (F4) | Whatever `parent` a PATCH carries (absent, null, current parent, other folder, id 0), an accepted request leaves a forest; the shortcut cannot bypass the cycle check. |
| `delete_keeps_forest` (D1) | Delete in both modes leaves a forest that is not deeper. |
| `delete_moves_contents` (D2) | After delete nothing refers to the deleted folder; its documents and subfolders are in the parent (contents=parent) or top level/Unsorted; everything else stays; no document is removed. |
| `delete_needs_move_rights` (D3) | Deleting a non-empty folder needs change on target, on every subfolder and (unless superuser) on every document. |
| `rows_imply_view` (G1) | Every share row written carries the view bit. |
| `change_implies_visible` (G2) | A folder one may change or delete is always visible. |
| `owner_and_parent_rules` (G3) | Hidden parent ids are never shown; non-superusers create only for themselves; a non-owner cannot change owner or shares. |
| `limits_bounded` (Q1) | `parse_limit` gives 0 or 1..1000; `parse_int` stays in its bounds; the history limit is 1..500. |
| `range_inside_file` (Q2) | A partial (206) answer always names a non-empty byte range inside the file. |
| `history_page_exact` (H1) | The settings history page is exactly the first `limit` visible rows below the cursor, in order: none skipped or repeated although hidden rows are fetched in between. |

## Assumptions

Folder table as parent function, documents as document -> folder function; the stored tree is a forest of finite
depth before the request; the `creates_cycle` loop as recursion with fuel (theorems for every fuel ≥ depth);
folder ids from bigserial (no id 0); rights as booleans from the SQL condition; BTreeMap as association list;
history rows have strictly falling ids; sequential requests.

## Not covered

Everything concurrent (TLA+), `path_to`, `clean_name`/`clean_color`, `dedup`, `move_documents`,
`check_upload_target`, `PermSet::from_rows` round trip, unique sibling names, `If-Match`/rev handling, the value
of `next_cursor` across batches of the history loop, `roles.rs`, `settings.rs` apart from history, `asn.rs`,
`timeline.rs`, `sync.rs`, `ask.rs`, `devices.rs`, `life_areas.rs`, `files.rs` apart from `parse_range`, SQL text.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
