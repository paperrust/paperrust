# Report: pl-pdftools (Lean 4)

File `PaperRustProof/Pdftools.lean`, namespace `PaperRustProof.Pdftools`. Check:
`lake env lean PaperRustProof/Pdftools.lean` – no errors, no warnings, no `sorry`, no own axioms.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| P1 | `guard_limit` | For every interleaving of atomic allocator steps by all threads, granted bytes stay within the limit and `USED` = granted + pending refusals (no drift). |
| P2 | `child_env_isolated` | The child process gets only the 12 `KEEP_ENV` names, with the server's values; no other variable (database, secrets, `PAPERLESS_*`) reaches it. |
| P3 | `child_output_bounded` | Reply buffer ≤ `MAX_REPLY`, stderr tail ≤ 8192 bytes. |
| P4 | `parallel_slots_bounds` | Number of parallel children is ≥ 1 and, unless configured, ≤ 8 and within what the memory can hold. |
| P5 | `find_ranges_spec` | Every search hit is really the term at that place, inside the text; hits are ordered and do not overlap. |
| P6 | `rects_cover_hit` | Redaction is safe-sided: either the whole line, or every word overlapping the hit is redacted. |
| P7 | `limited_matches_are_prefix` | With a limit, the search returns exactly the first `limit` matches of the unlimited search. |
| P8 | `content_bytes_bound` | At most 2 × `MAX_CONTENT_BYTES` decoded bytes per page. |
| P9 | `walk_bounded` | At most 2 000 000 operators visited per page, nested forms included; forms entered at most 8 deep. |
| P10 | `sheet_cells_max` | A spreadsheet conversion shows at most 200 000 cells in total. |
| P11 | `to8_spec` | The 16-to-8 bit conversion never truncates, keeps black and white, and is monotone. |

## Findings

- **T-1 (comment fixed, behaviour unchanged)** `scanimages.rs:146-151`: the comment promised at most
  `MAX_CONTENT_BYTES` decoded bytes per page, but up to twice that (128 MiB) is possible. Lean:
  `Finding.page_can_exceed_one_budget`. Behaviour left alone: cutting it could hide images from the lost-image
  check that redaction relies on; it only affects memory inside the child process.

## Not covered

Object/xref offset arithmetic, stream `/Length` handling, page tree traversal with cycle/depth bounds and
incremental updates are done by the vendored PdfCraft, which runs only in the child process: not modelled.
Runner timeout and kill behaviour, the `collect_images` seen-set, engine redact verification, office import,
HEIC decoding.

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`.
