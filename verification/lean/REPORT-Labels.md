# Report: pl-labels (Lean 4)

File `PaperRustProof/Labels.lean`, namespace `PaperRustProof.Labels`. Check:
`lake env lean PaperRustProof/Labels.lean` – no errors, no warnings, no `sorry`, no own axioms.
16 main theorems, no findings, no Rust change.

## What is modelled (`crates/pl-labels/src`)

`sheets.rs` (label plan: numbers, pages, positions, skipped first-page slots, slot geometry), `ranges.rs` (ASN
ranges, `next_in_range`, overlap check on save), `store.rs` (reservation of printed ranges, collisions), `lib.rs`
(job numbers, consumer hook).

## Theorems

| Theorem | Plain words |
|---|---|
| `plan_numbers` (L1) | A job prints exactly first..first+count-1, each once, in order. |
| `plan_pages` (L2) | The page count is exactly what is needed, no empty page in between. |
| `plan_positions`, `plan_first_page_skips` (L3) | Every label gets a valid slot; skipped slots on page 1 stay empty. |
| `sheets_give_pages` (L4) | "n sheets" yields exactly n full pages. |
| `sheets_count_fits_u32` | The count computed from sheets fits u32. |
| `job_numbers_storable` (L5) | All numbers of an accepted job fit the database column. |
| `slot_inside_page` (L6) | Every slot rectangle lies inside the page for a valid sheet format. |
| `save_keeps_ranges` (L7) | Saving a range keeps all ranges pairwise disjoint. |
| `asn_in_one_range` (L8) | An ASN belongs to at most one range. |
| `next_in_range_spec` (L9) | The suggested next number is inside the range and above everything used. |
| `exhausted_means_last_used` | "Range exhausted" is reported only when the last number is really used. |
| `hook_keeps_manual_value` (L10) | The location hook never overwrites a manually set value. |
| `collisions_empty_iff` (L11) | "No collisions" holds exactly when no number of the job is taken. |
| `reserve_no_double_print` (L12) | Two accepted reservations never share a number. |
| `suggested_is_free` | The suggested start number is not reserved or used. |

## Assumptions

f64 sheet arithmetic as exact naturals; tables as lists; sequential requests.

## Not covered

Barcode encoding (rxing), `Symbol::runs`/`trim`, drawing/PDF/SVG/fonts, zero padding of `content` vs. the
consumer's ASN parser, f64 rounding, `validate_prefix`, text length limits, `ConfigUpdate::apply`,
`ensure_location_field`, concurrency (advisory locks).

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
