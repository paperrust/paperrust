# Report: pl-system (Lean 4)

File `PaperRustProof/System.lean`, namespace `PaperRustProof.System`. Check:
`lake env lean PaperRustProof/System.lean` – no errors, no warnings, no `sorry`, no own axioms.
12 main theorems, no findings.

## What is modelled (`crates/pl-system/src`)

`logs.rs` (`ALLOWED_LOG_FILES`, `log_file`, limit handling, `line_ends`, `read_tail` block loop and first-line
cut, final `drain`), `py.rs` (`text_lines`), `tasks/query.rs` (`base_condition`, `ordering`), `tasks/mod.rs`
(`acknowledge`, `hide_document_data`), `tasks/body.rs` (`acknowledge_finish`), `tasks/run.rs`, `status.rs`
(`worker_verdict`).

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| S1 | `log_key_whitelist` | A log request reaches a file only for the four fixed keys. The path is built from the table, never from the key. |
| – | `log_fallback` | The `paperless` key leads only to its own file or PaperRust's log. |
| S2 | `limit_exact` | A limit is used exactly for an integer 1..`isize::MAX`, cast exact. 0, negatives and text are a validation error, never "all lines". |
| S3 | `line_ends_blocks` | Counting line ends block by block equals counting the whole: a `\r\n` split by a block border counts once. |
| S4 | `tail_equals_full_read` | `?limit=n` through the tail reader returns exactly the last `n` lines of the whole file, for every content (any mix of `\n`, `\r\n`, lone `\r`), every `n`, every block size ≥ 1. |
| S5 | `limited_length` | Never more lines than the limit. |
| S6 | `acknowledge_spec` | Only tasks inside the caller's base condition change. With an id list the request goes through only if every id is inside it (else 400, nothing written). Id and owner are unchanged. |
| S7 | `ack_finish_spec` | Exactly one of "all" and "id list" is acted on; never both, neither, or with a field error. |
| S8 | `document_data_shown_iff` | A non-staff caller sees a task's document data only if every referenced document is viewable now, or is gone and the task is theirs. |
| S9 | `run_gate` | A task is queued by hand only by a superuser with the model permission, and only one of three fixed task names. |
| S10 | `ordering_whitelisted` | Every sort term reaching SQL names a column of the fixed list. |
| S11 | `worker_ok_iff` | Worker is "OK" only with no stale task, a connected worker and nothing overdue. |

## Assumptions

A log file is a list of bytes of three kinds (`\n`, `\r`, other); the file does not change during the read;
`py::int` is given by its result; task ids are unique, SQL `WHERE` is a list filter; `strip_prefix('-')` is one
function used for both the check and the column name.

## Not covered

`rstrip` per line and UTF-8 decoding; a log file that grows or rotates during the read; I/O errors; SQL text and
serialisation; status probes, version parsing, configuration API, `summary` day clamp.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
