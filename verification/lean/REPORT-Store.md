# Report: pl-store (Lean 4)

File `PaperRustProof/Store.lean`, namespace `PaperRustProof.Store`. Check:
`lake env lean PaperRustProof/Store.lean` – no errors, no warnings, no `sorry`, no own axioms.
11 main theorems, no findings. Note: `pl-store` is the database repository (permissions, paging, sync resolve,
text hit cache), not the file storage; path safety of file names is proved in `Templating.lean` and `Files.lean`.

## What is modelled (`crates/pl-store/src`)

`perm.rs` (`require`, `access`), `lib.rs` (`visible_ids_sql_for` gate), `legacy.rs` (`check_rev`,
`locked_write`), `objects.rs` / `documents.rs` (limit, keyset page with `limit+1` / `more` / `next_cursor`,
`like_pattern`), `sync.rs` (`tag_rule`, `view_params`), `rules.rs` (`set` closure of `to_params`),
`textcache.rs` (bitmask, `ranges`).

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| ST1 | `access_spec` | `can_change`/`can_delete` exactly when the model permission is held and the user is superuser, or the object has no owner, or is their own, or has a grant. An inactive user or one without view permission gets an empty id set for side tables. |
| ST2 | `locked_write_spec` | The v1 write is called only if the object exists and `If-Match` (if given) equals the revision read under the lock. A mismatch reports the current revision. The lock is released on every path. |
| ST3 | `second_writer_is_refused` | Of two writers with the same `If-Match`, at most one writes; the second gets a mismatch with the new revision. |
| ST4 | `limit_bounds` | Page size is always 1..1000, so the casts are exact. The document query refuses out-of-range limits instead of clamping. |
| ST5 | `paging_returns_every_row_once` | Following `next_cursor` from the start returns every row exactly once, in order, in pages of at most `limit`, for any limit ≥ 1 and any list length. |
| ST6 | `tag_rule_spec` | The tag part never widens a selection. In mode `all`, one unknown tag makes the part match nothing rather than being dropped. |
| ST7 | `view_params_spec` | The request fails exactly when a view was skipped, none could be evaluated and nothing else was requested. Otherwise every view is evaluated or listed as skipped. |
| ST8 | `params_keys_unique` | The parameter list from a saved view's rules names each key once; a later `set` replaces the earlier value. |
| ST9 | `like_pattern_is_literal` | Text typed into the name filter is matched literally: every `%`, `_`, `\` is escaped and LIKE reads back exactly the input. |
| ST10 | `bitmap_exact` | An id is found in the hit bitmask iff it is a hit id. Every write stays inside the allocated bytes, and the SQL guard cuts off no hit. |
| ST11 | `ranges_partition` | For any connection count ≥ 1 and any table size, every block lies in exactly one range (including blocks appended later). |

## Assumptions

`has_perm` and object grants are given values; the advisory lock is held and a successful write raises `rev` by
one; list rows have strictly increasing (sort value, id) keys; the table does not change between pages;
`get_bit` reads byte n/8, bit n%8.

## Not covered

SQL text (`docsql.rs`) and row visibility itself (pl-authz); paging while the table changes; the text cache
snapshot test (`xmin`/`age`) and `parse_snapshot`; `cursor_value` parsing, `map_error`, `ident.rs`, `parse_sort`.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
