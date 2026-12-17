# Report: pl-documents (Lean 4)

File `PaperRustProof/Documents.lean`, namespace `PaperRustProof.Documents`. Check:
`lake env lean PaperRustProof/Documents.lean` – no errors, no warnings, no `sorry`, no own axioms.

## What is modelled (`crates/pl-documents/src`)

- `views.rs`: `doc_auth`, the `history` gate, `count_available` with the `documents` check, `next_asn`,
  `drf_int` with helpers, `resolve_version` series check.
- `selection_data.rs`: `all_unfiltered_sql` counters and corrections, `pred_is_unfiltered`.
- `listing.rs`: slice arithmetic of `search_list`.
- `serializer.rs`: `active_fields`, `sanitize_filename`, `public_archive_filename`.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| A1 | `docAuth_uses_root`, `docAuth_hides_trash` | For a version, notes/history/share links decide on the root document (id and owner). A trashed document is "not found". |
| A2 | `history_only_for_viewers`, `history_refused_for_shared_foreign` | History only with `view_logentry` and as owner, for an unowned document, or as superuser; a mere share is not enough (as upstream). |
| A3 | `documents_check_exact`, `countAvailable_bound` | `selection_data` accepts a `documents` list exactly if every id is outside the trash, visible and named once; a foreign id fails like a missing one. |
| A4 | `counter_formula`, `counter_formula_superuser`, `counter_formula_needs_no_owner_zero` | Counts from the label counters (counter − versions − excluded + shared foreign) equal the real selection count. Relies on no document being owned by user id 0 (counterexample). |
| A5 | `unfiltered_selects_everything` | The counter shortcut is only taken for a filter that selects every row. |
| A6 | `nextAsn_free`, `nextAsn_empty`, `nextAsn_readonly_noninterference` | The suggested ASN is above every ASN considered (trash included); for a read-only account it depends only on visible documents. |
| A7 | `floatNew_exact`, `stripNew_suffix`, `stripNew_plain`, `Finding.double_suffix_fixed` | Fix of D-1: floats below 10^16 unchanged, one `.000` suffix removed, text without `.` untouched. |
| A8 | `version_in_series` | `?version=<id>` only serves the document itself or one of its versions. |
| A9 | `slice_in_bounds` | The slice of search hits stays inside the hit list, at most one page. |
| A10 | `activeFields_sublist`, `permissions_only_with_full_perms` | No parameter adds a response field; grant lists only with `full_perms`. |
| A11 | `sanitize_safe` | Sanitised names have at most 255 bytes and no forbidden character. |
| A12 | `archiveName_keeps_extension` | The public archive name keeps `.pdf`, at most 255 bytes, whatever the title length. |

## Findings

**D-1 (fixed)** – `crates/pl-documents/src/views.rs:565` (`drf_int`, helpers from line 545). In `documents` /
`excluded_documents` of `selection_data` the float `1e30` was clamped to id `9223372036854775807`; `"1.."` and
`"1.0."` were read as 1; the 1000 limit counted bytes. DRF rejects all three. Low severity, no data exposed.
Now: floats accepted only when integral and below 1e16; exactly one `.000` suffix removed; the limit counts
characters. Counterexamples `Finding.float_saturates`, `Finding.double_suffix_accepted`. Regression test
`views::tests::drf_int_like_rest_framework` (not run yet). Contract addendum in `docs/contract/pl-documents.md`.

## Assumptions

- Tables are lists; ids are unique. `permitted_document_ids` is taken as given.
- A bucket's counter equals the number of non-deleted labelled documents whose root owner is in that bucket; the
  triggers that maintain it are not modelled.
- A float with zero fraction is given by its integer value and `as i64` saturates.
- `-` is the narrowest character and allowed; the `.pdf` tail is 4 allowed bytes.

## Not covered

The SQL text, pagination, full-text search, ETag handling, `selection_data` with a filter, the serializer beyond
`active_fields` and the two file-name functions, `python_int` (pl-core).

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`; `history_refused_for_shared_foreign` and
`Finding.float_saturates` on none.
