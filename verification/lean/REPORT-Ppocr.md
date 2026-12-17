# Report: pl-ppocr (Lean 4)

File `PaperRustProof/Ppocr.lean`, namespace `PaperRustProof.Ppocr`. Check:
`lake env lean PaperRustProof/Ppocr.lean` – no errors, no warnings, no `sorry`, no own axioms.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| P1 | `rows_perm`, `cut_perm`, `readingOrder_perm` | Reading order (XY-cut) is a permutation of the boxes: none lost or duplicated, for any heuristics. |
| P2 | `page_lines_exactly_once` | `Page::from_lines` puts every line in exactly once. |
| P3 | `decode_spec` | CTC decode equals the textbook collapse; class indices are in [1, classes); steps are strictly increasing and < T. |
| P4 | `words_sorted`, `htrSel_spec` | Words come out sorted; handwriting selection spec. |
| P5 | `split_wide_spec`, `prepare_width` | `split_wide` terminates; pieces sum to the width; each piece is ≤ max_w, ≥ 4 and a multiple of 4. |
| P6 | `rot_index_bounds`, `rot_four` | rot90 indices stay in bounds; four turns give the identity. |
| P7 | `budget_accepts_bounded` | After PP-1: the output of `bound_size` plus padding always passes the pixel budget, for every max_side. |

## Finding (fixed; the new test has not been run)

- **PP-1** `pipeline.rs:473` (`check_work_pixels`): `bound_size` rounds sides up to a multiple of 32. With
  `PAPERRUST_PPOCR_MAX_SIDE=3000`, a 4000×4000 page became 3008×3008 and was refused as TooLarge against 3000².
  Lean: `Finding.square_page_refused`. Fix: the budget side is rounded up to a multiple of 32. Test
  `square_page_passes_budget_for_every_max_side`. Note in `docs/OCR-PPOCR.md`.

## Assumptions

Integer coordinates and doubled centres; grouping heuristics are free functions; round32 = (v+16)/32*32.

## Not covered

ONNX tensor shapes, float resize ratios, DB postprocess geometry, the real pixel loops (only index arithmetic).

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`.
