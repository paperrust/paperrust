# Report: pl-scan (Lean 4)

File `PaperRustProof/Scan.lean`, namespace `PaperRustProof.Scan`. Check:
`lake env lean PaperRustProof/Scan.lean` – no errors, no warnings, no `sorry`, no own axioms.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| S1 | `parse_bounds`, `parse_top` | A parsed eSCL XML tree has depth ≤ 32 and ≤ 20 000 nodes; DOCTYPE is refused. |
| S2 | `findJob_new_sound` | Only an entry with exactly the same last path segment is ever taken as the job's state. |
| S3 | `readLimited_spec`, `location_same_origin` | `read_limited` returns the whole body or TooLarge, never a truncated body. A job Location is accepted only with the base's scheme, host and port. |
| S4 | `scan_ok_within_limits`, `not_ready_bounded` | An imported batch has ≤ max_pages pages and ≤ max_job_bytes bytes, charges 2× its bytes to the memory budget; a flatbed job has exactly one page. The 601st consecutive 503 ends the job. |
| S5 | `budget_invariant` | MemoryBudget used equals Σ reservations and stays ≤ max under any interleaving. |
| S6 | `confirmed_cancel_never_imported` | A confirmed cancel and a successful commit never both happen. |
| S7 | `resolve_supported`, `area_bounds` | The chosen resolution is one the device announced; a requested one is honoured exactly or refused. |
| S8 | `token_uniform` | Each token character comes from exactly 7 byte values (no modulo bias). |
| S9 | `delivery_guarded` | SMTP intake delivers only after EHLO, under TLS when required, with ≥ 1 recipient, an identified device, and a successful re-check at DATA. |
| S10 | `line_bounded` | A kept SMTP line is ≤ MAX_LINE + 2 bytes. |

## Finding (fixed; the new test has not been run)

- **S-1** `escl.rs:330` (`Status::job`): a suffix match meant a lookup for job `/ScanJobs/1` could take the state
  of an older job `/ScanJobs/21` listed first, so a finished scan could be reported as a paper jam. Lean:
  `Finding.suffix_takes_other_job`. Fix: the whole last segment must match. Test
  `job_lookup_matches_whole_segment`. Contract `docs/contract/pl-scan.md` updated.

## Assumptions

XML is reduced to event kinds; device answers and "budget has room" are inputs; cancel and commit run atomically
under the view lock; SMTP lookup results are inputs; I/O errors are not modelled.

## Not covered

Jam/status reads after Done, admission of new jobs in the registry, TLS fingerprint pinning, `net.rs` IP rules,
SMTP rate limiting, real network timeouts.

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`.
