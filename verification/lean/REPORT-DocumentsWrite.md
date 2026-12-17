# Report: pl-documents-write (Lean 4)

File `PaperRustProof/DocumentsWrite.lean`, namespace `PaperRustProof.DocumentsWrite`. Check:
`lake env lean PaperRustProof/DocumentsWrite.lean` – no errors, no warnings, no `sorry`, no own axioms.

## What is modelled (`crates/pl-documents-write/src`)

- `perms.rs`: `has_document_permissions`, `any_not_permitted`, `owns_all_roots`.
- `bulk_edit.rs`: `Method::needs`, `Method::queueable`, `dedup_keep_order`.
- `pdf_edit.rs`: `PdfParams::needs`, `parse_split_pages` with the page expansion.
- `bulk_task.rs`: `should_queue`.
- `selection.rs`: `all_documents_exist`.
- `trash_action.rs`: the `documents` check and the restore check.
- `softdelete.rs`: `ids_as_int4` and the row selection of `empty_trash_rows`.
- `coalesce.rs`: `try_merge` with `MERGE_SQL` (length guard, append).

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| W1 | `perms_sound`, `perms_one_foreign_refuses` | A non-superuser's bulk/PDF operation runs only with `change_document`, change rights on every selected document, and where required ownership through the root and `add_document`/`delete_document`. One foreign document refuses the whole request. |
| W2 | `method_needs` | Delete, set permissions and manual workflow run are owner-only; delete also needs `delete_document`. |
| W3 | `pdf_needs_cover_effects` | For every PDF operation and switch combination: removing an original needs delete right and ownership, creating a document needs add right, replacing in place needs ownership. |
| W4 | `should_queue_spec` | Only metadata methods go to the background, only with a queue and from the configured size; never delete, reprocess or workflow runs. |
| W5 | `selection_check_exact` | A `documents` list passes exactly if every id is a live document and none is named twice. |
| W6 | `trash_check_exact` | `POST /api/trash/` accepts exactly lists of distinct trashed ids; an id outside `integer` is rejected, never mapped to another. |
| W7 | `restore_all_or_nothing` | Restore runs only if every named document can be restored on its own; otherwise nothing is restored. |
| W8 | `empty_deletes_only_named`, `wrapping_id_fixed` | Fix of DW-1: emptying deletes exactly the named documents that are in the trash. |
| W9 | `split_pages_spec`, `expand_spec` | An accepted split text gives exactly the written groups, each inside the document, at most 5000 groups and 50000 pages. |
| W10 | `dedup_spec` | The follow-up id list names each input id exactly once. |
| W11 | `merge_keeps_all_ids` | Folding ids into a waiting task loses none, keeps order, never exceeds 20000. |

## Findings

**DW-1 (fixed)** – `crates/pl-documents-write/src/softdelete.rs:349` (`empty_trash_rows`). Ids were narrowed with a
wrapping cast, so `4294967301` became `5`: a task `documents.tasks.empty_trash(doc_ids=[4294967301])` permanently
deleted document 5 if it was in the trash. Reachable only through the task entry (`tasks.rs:106/139`);
`POST /api/trash/` validates first. Now `ids_as_int4` (`softdelete.rs:335`) drops ids that do not fit.
Counterexample `Finding.wrapping_id_deletes_other_document`. Regression test
`softdelete::tests::out_of_range_ids_never_alias_a_document` (not run yet). Contract: last entry of
`docs/contract/pl-documents-write.md`.

**DW-2 (fixed by the coordinator, same pattern, no Lean model)** – `pdf_edit.rs` `restore_archive_serial_numbers`
bound ids and ASNs from the task payload with `as i32`. Only a hand-made `restore_asn` task could hit a wrong row.
Now `restore_pair_as_int4` skips entries that do not fit. Regression test
`pdf_edit::tests::restore_pair_never_wraps` (not run yet).

## Assumptions

- Ids are unique and inside `integer`. `permitted_document_ids` is taken as given.
- The split text is already tokenised and integers are unbounded.
- `restorable` is the list of trash rows that are roots or whose root is not trashed.
- `as i32` is two's-complement truncation.

## Not covered

Execution of the bulk methods, `validate_parameters`, the Delete method's id set (selected plus live versions),
the soft-delete/restore cascade, the PDF operations themselves and merge ASN hand-over, `versions.rs`,
`update.rs`, notes, row locking, audit entries.

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`.
