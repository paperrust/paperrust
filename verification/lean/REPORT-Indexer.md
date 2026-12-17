# Report: pl-indexer (Lean 4)

File `PaperRustProof/Indexer.lean`, namespace `PaperRustProof.Indexer`. Check:
`lake env lean PaperRustProof/Indexer.lean` – no errors, no warnings, no `sorry`, no own axioms.
10 main theorems, no findings, no Rust change.

## What is modelled (`crates/pl-indexer/src`)

`dirty.rs` (`drain_once_checked`, `clear_seen`), `lock.rs` (`acquire_with_retries`, `denied_is_access_error`),
`writer.rs` (`with_retry`, `index_incomplete`, `index_from_other_archive`, `sample_unusable`, the deletion filter
of `swap_in`), `settings.rs` (`is_segment_file_name`, `is_index_control_name`, `is_index_data_file`, the deletion
rule of `wipe_index`), `record.rs` (`newest_version`, SQL order), `doc.rs` (`is_indexable_date`, `to_u64`).

## Theorems

| # | Theorem | Plain words |
|---|---|---|
| I1 | `dirty_mark_survives_until_indexed` | A dirty mark is removed only by a run that read exactly this mark, committed and reloaded the readers. A document marked again meanwhile keeps its row; a failed or deferred run removes nothing. |
| I2 | `drain_brings_index_in_step` | After a committed run, a noted document is in the index exactly if the database returned it as a live root; other documents are untouched; no duplicates. |
| I3 | `lock_retries_bounded` | At most 4 lock attempts and 3 sleeps (at most 7 s); success is reported exactly if one attempt got the lock. |
| I4 | `denied_lock_file_rule` | "Permission denied" on the lock file is an access error at once on Unix; on Windows only after a full timeout with nothing but "denied". |
| I5 | `write_retry_bounded` | A write is tried at most 5 times, repeated only after a transient file error; a transient error reaches the caller only after the 5th attempt. |
| I6 | `rebuild_decisions_exact` | "Incomplete", "from another archive" and "sample unusable" are the stated rules for all 64-bit inputs; saturation never changes the outcome. |
| I7 | `index_dir_cleanup_is_confined` | Rebuild and wipe delete only files that provably belong to an index; foreign files, other directories and `.tantivy.lock` stay. |
| I8 | `segment_name_shape` | A name counts as a segment file only as 32 lower-case hex digits, a dot and a component. |
| I9 | `newest_version_is_maximal` | The indexed version is the maximum by "has index, index, id"; it exists whenever there are versions. |
| I10 | `index_values_exact` | `created` is written exactly when its nanoseconds fit 64 bit; a negative id, ASN, page count or owner is refused, never reinterpreted. |

## Assumptions

The dirty table is a list of (document, seq) rows; the load function returns each live root once; lock, write and
reload outcomes come from the environment; "segment / Whoosh / managed" are predicates except the segment name
syntax.

## Not covered

tantivy itself (commit, merge, garbage collection), the SQL that loads a document, the document builder beyond
the two value checks, the schema fingerprint, the rebuild as a whole and its crash recovery, the triggers that
fill the dirty list, `indexed_sample` stepping, the `Prefetch` variant of `newest_version`.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
