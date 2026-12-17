# Report: pl-ocr (Lean 4)

File `PaperRustProof/Ocr.lean`, namespace `PaperRustProof.Ocr`. Check:
`lake env lean PaperRustProof/Ocr.lean` – no errors, no warnings, no `sorry`, no own axioms.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| O1 | `ordered_eq_serial` | `ordered_shared` with jobs > 1 returns the same error as the serial loop, for every abort schedule and every arrival order: the error with the smallest page index wins. |
| O2 | `slots_in_page_order` | Results arriving in any order end up in page order, each page exactly once. |
| O3 | `can_take_monotone` | PagePool never lets a waiter overtake (rank = held permits, then ticket). Tickets are unique. |
| O4 | `pool_invariant` | For any sequence of acquires and releases: free + Σheld = size, and held ≤ cap for every document. |
| O5 | `render_budget_invariant` | Reserved pixels always equal the sum of the open reservations and never exceed the budget. |
| O6 | `render_budget_admits`, `a_sizes` | A page charges at most the whole budget, so an idle budget always admits it. A4 at 300/600 dpi charges 0. Two A0 pages at 300 dpi fit together; a third waits. |
| O7 | `group_new_spec` | The fixed page range always contains its start page, stays within [a, b] and has at most 1 000 001 pages. |
| O8 | `flags_exclusive` | At most one of force/redo/skip is set; the safe fallback always forces OCR. |
| O9 | `rotation_values` | `page_rotation` is always 0, 90, 180 or 270. |
| O10 | `text_layer_inside` | `display_matrix` maps the displayed page into the page box for every rotation. |
| O11 | `lut_spec` | Posterize table: 0→0, 255→255, monotone, moves a value by at most 5, exactly 32 levels. |
| O12 | `idle_rules` | Idle deadline is off for 0, otherwise 1 s to 1 year. Reaper tick is 1–10 s and never longer than the deadline. |
| O13 | `release_partition` | `release_idle` partitions the instances exactly (none lost, none released twice). |

## Findings (fixed; the new tests have not been run)

- **O-1** `native.rs:282` (`parse_pages`): `a + 1_000_000` overflowed for a start page near usize::MAX (debug
  panic; release wrapped and selected no page). Lean: `Finding.wrapped_range_empty`. Fix: `saturating_add`.
- **AUD-1a (attack-pattern audit, high)**: page and Form content, XMP, ICC and FontFile2 streams were inflated
  without a limit (a 1 MB PDF with doubly deflated content could abort the server). `pdfwrite.rs`:
  `MAX_PAGE_CONTENT` = 256 MiB, `MAX_STREAM_DECODED` = 64 MiB, helpers `content_stream_data`, `page_content`;
  `analyze_page`, `analyze_ops`, `strip_forms` return `Result`; over the limit the document fails with
  `OcrError::DecompressionBomb`, never truncated data. `pdfa.rs` `check` reports a "parse" violation;
  `color.rs` leaves an over-limit page unchanged with a warning. Test
  `nested_flate_bomb_is_refused_at_the_limit`.
- **AUD-1b (medium)**: `render::RenderBudget`, 400 Mpx in total for pages above 64 Mpx (smaller pages take no
  lock: A4 at 600 dpi is 34.8 Mpx). Larger pages wait until they fit; a lone page always fits. Deadlock-free:
  holders never wait. Test `large_renders_share_one_budget`. Remaining: many pages just under 64 Mpx in parallel
  are bounded only by the page pool.
- **AUD-1c (low)** `pdfimage.rs`: `MAX_DECODED` 512 MiB → 256 MiB (A3 at 600 dpi RGB is 209 MB, so 128 MiB
  would cut legitimate scans).

Contract `docs/contract/pl-ocr.md` Known differences 30–33.

## Assumptions

`produce`/`work` are deterministic per page; abort timing and result order are arbitrary; the pool's condition
variable is not modelled (safety, not liveness); usize is 64-bit; `display_matrix` in exact integers.

## Not covered

`fit_dpi`, `thumbnail_target`, `compute_thumbnail_dpi` (f64 rounding), timeouts in `engine.rs`, remote OCR
bounds, `plan_page`, `page_dpi`, `imageinfo` bomb check, PDFium rendering itself, liveness of PagePool waits.

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`.
