# Report: pl-consumer (Lean 4)

File `PaperRustProof/Consumer.lean`, namespace `PaperRustProof.Consumer`. Check:
`lake env lean PaperRustProof/Consumer.lean` – no errors, no warnings, no `sorry`, no own axioms.
The locking under parallel ingest is model-checked in TLA+ (`verification/parallel-ingest`) and not repeated here.

## What is modelled (`crates/pl-consumer/src`)

- `consumer.rs`: `asn_out_of_range`, `asn_check`, the plugin lists and loop of `consume_file_inner`,
  `able_to_run`, the duplicate block of `preflight` with `reject_duplicate`, the separator map of `barcode`, the
  `Err` arm after the store loop of `run_consumer`, `remove_unreferenced`, `consumed_original_action`.
- `data.rs`: `merge_set`, `DocumentMetadataOverrides::update`.
- `db.rs`: the `find_asn` range shortcut and the `as i32` write.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| C1 | `asn_range_exact`, `wrap32_exact`, `finding_input_refused` | Fix of C-1: an ASN passes exactly if in `[0, 2147483647]`; then the number written is the number checked. |
| C2 | `stored_asn_was_checked` | A new document is stored only if every earlier plugin passed, and its ASN is the one the second `asn_check` saw (in range, not in use), for any upload or barcode ASN, with or without `skip_asn_if_exists`. |
| C3 | `no_document_without_preflight`, `no_document_with_bad_asn` | If preflight fails or the ASN is bad, the consumer plugin is never reached: no document, for new documents and versions. |
| C4 | `duplicate_decision_spec` | The input file is deleted as a duplicate only if a duplicate exists and `CONSUMER_DELETE_DUPLICATES` is on; the first duplicate is named; "in the trash" exactly if one is. |
| C5 | `separators_spec` | Every split point is a page with a detected barcode; page 1 is never a split point that keeps its page; barcodes off means no split. |
| C6 | `merge_set_spec` | Workflow tags and users/groups are added to those already set; nothing removed, each id once. |
| C7 | `update_spec` | Workflow overrides never change the ASN, never clear a set value, never switch `skip_asn_if_exists` off. |
| C8 | `failed_store_leaves_no_stray_file` | After a failed store every written file is removed, or (only when the COMMIT outcome is open) kept and noted for the next delivery. |
| C9 | `pending_files_settled` | A file a stored document refers to is never deleted; a file with a failed check or failed removal stays noted. |
| C10 | `original_deleted_only_if_unchanged` | The input path is deleted only if it still is the consumed regular file (same size/time, same checksum, at least one identity known); links are never followed. |

## Findings

**C-1 (fixed)** – `crates/pl-consumer/src/consumer.rs:898` (`asn_check`), with `db.rs:400` (`find_asn`) and
`db.rs:276/316` (`as i32`). An ASN between 2^31 and 2^32−1 passed the range check, was reported free, and was
written as a negative number; the task failed only at the end, after parsing and OCR, with a database error. No
wrong value was stored. Now `asn_out_of_range` with `ASN_MAX_STORABLE` (`consumer.rs:65–77`) refuses such an ASN
early with status `asn_range`. Counterexample `Finding.asn_above_int4_reaches_the_store`. Regression test
`consumer::tests::asn_range_ends_at_the_storable_maximum` (not run yet). Contract addendum in
`docs/contract/pl-consumer.md`. `asn_check` is on the trigger list of the skill `verify-parallel-ingest`: the
TLA+ model has to be re-checked (only the range test before the lookup changed, no lock or transaction).

Related, in pl-server: `upload.rs` accepted ASNs up to `0xFFFFFFFF` in the upload form; see `REPORT-Server.md`.

## Assumptions

- One task with a fixed database state during the plugin loop.
- The outcomes of unmodelled plugin work are free parameters.
- `as i32` is two's-complement truncation.
- `remove_file` on own files succeeds.
- C8's kept-and-noted case assumes `write_pending_files` succeeds (if it fails, kept files stay un-noted; only a
  warning is logged).

## Not covered

Everything in the TLA+ model, parsing/OCR, date and file-name parsing, the store transaction SQL, the page ranges
of a split, the ASN barcode text parse, `redelivered_original_action`, the other `as i32` casts in
`db.rs:269–316`.

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`; `finding_input_refused` on none.
