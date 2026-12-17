# Report: pl-domain (Lean 4)

File `PaperRustProof/Domain.lean`, namespace `PaperRustProof.Domain`. Check:
`lake env lean PaperRustProof/Domain.lean` – no errors, no warnings, no `sorry`, no own axioms.

## What is modelled (`crates/pl-domain/src`)

- `filter.rs`: `Pred::and/or/negate/complement/all/any/has_content_text` in SQL three-valued logic; `FolderCond::scoped`.
- `model.rs`: `Kind` code/name/plural, `matching_name/matching_code`, `DocInclude::parse`.
- `query.rs`: `parse_sort`, `Cond::conjunction/collect`.
- `repo.rs`: `feed_instance_tag`, `format_feed_cursor_for`, `parse_feed_cursor`, `parse_feed_cursor_any`,
  `FeedCursor::issued_by`, default `Repo::ids_page`.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| D1 | `Pred.eval_mkAnd` | `a.and(b)` selects exactly what SQL `a AND b` selects, NULL included, despite constant folding and flattening. |
| D2 | `Pred.eval_mkOr` | Same for `or`. |
| D3 | `Pred.eval_negate`, `Pred.eval_complement` | `negate` is SQL `NOT`; `complement` is `IS NOT TRUE`. |
| D4 | `Pred.eval_all`, `Pred.eval_any` | `all(list)` is the AND (empty: TRUE), `any` the OR (empty: FALSE). |
| D5 | `Pred.complement_selects_rest`, `Pred.negate_is_not_the_complement` | A v2 `not` returns exactly the documents the inner filter does not return, also for NULL columns; plain `NOT` would lose rows (counterexample). |
| D6 | `Pred.hasContent_mkAnd` | The "scans document text" flag is never invented by combining filters. |
| D7 | `scope_idempotent` | A folder condition bound to a caller stays bound to that caller. |
| D8 | `kind_roundtrip`, `fromCode_sound`, `code_injective` | Kinds round-trip through code, name and list path; no two share a code. |
| D9 | `matching_roundtrip`, `matching_name_always_known` | The seven matching codes round-trip; any other stored code reads as `none`. |
| D10 | `parseSort_whitelist`, `parseSort_double_minus`, `parseSort_default` | The sort column is always one of the five allowed; default `-created`; `--created` refused. |
| D11 | `include_exact`, `include_rejects_unknown` | `include=` adds a part exactly if named; one unknown part rejects the request. |
| D12 | `Cond.conjunction_exact`, `Cond.conjunction_refuses_any_not` | Flattened leaves mean the same as the tree; `any`/`not` are refused, never read as AND. |
| D13 | `cursor_roundtrip` | A cursor this server issues is read back with the same position and tag. |
| D14 | `cursor_bound_to_instance`, `old_cursor_accepted_everywhere` | A cursor from another instance is recognised as foreign unless tags are equal; old `c1.` cursors keep working. |
| D15 | `parsed_tag_wellformed` | An accepted tag is non-empty, at most 12 characters, tag characters only. |
| D16 | `idsPage_step`, `idsPage_short_is_last`, `idsPage_bounds` | Paging the id listing visits every id exactly once, in order; a short page is the last. |

## Findings

None. Noted, not a defect: `parse_feed_cursor` accepts `c1.+5` (Rust's integer parser allows a leading `+`).

## Assumptions

- Leaf predicates are opaque three-valued atoms; the SQL built from a `Pred` is not modelled.
- Strings are lists over an abstract alphabet. Hypotheses of D13/D14: lower-casing an ASCII letter or digit gives
  a tag character, a tag character is not `.`, `"c1."` does not prefix a `"c2."` text, and `parse(show n) = n`.
- `parse_sort` and `DocInclude::parse` get trimmed/classified input.
- uuids are numbers in byte order and unique.
- One proof uses the core tactic `grind`.

## Not covered

`cursor.rs` (KeysetCursor encoding, `decode_for`), parsing of the v2 query JSON, serialisation,
`FeedEntry::perm_changed_after`.

## `#print axioms`

Every listed theorem depends only on a subset of `[propext, Classical.choice, Quot.sound]`; `code_injective` on none.
