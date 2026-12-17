# Report: pl-pdfops (Lean 4)

File `PaperRustProof/Pdfops.lean`, namespace `PaperRustProof.Pdfops`. Check:
`lake env lean PaperRustProof/Pdfops.lean` – no errors, no warnings, no `sorry`, no own axioms.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| E1 | `validate_spec` | Accepted operations name between 1 and len(ops) outputs, every doc index is in range, and `single_output` gives exactly one output. |
| E2 | `page_specs_exact` | Output k is exactly the ops with doc = k, in request order, with their page and rotation; no op is lost. |
| E3 | `build_pdfs_error`, `build_pdfs_ok` | On error, `make_dst` is never called. On success, every output page is the named 1-based source page (always in range) with its rotation, in the requested order. |
| E4 | `remove_pages_spec` | Exactly the unselected pages remain, in order. A page number below 1 fails before the file is opened; one past the end fails before any removal. |
| E5 | `rotate_spec` | A rotation is accepted only for multiples of 90. The written `/Rotate` is a multiple of 90 in (−360, 360), congruent mod 360 to old rotation plus angle. No i64 overflow for any stored `/Rotate`. |
| E6 | `count_fixed` | After D-1, `/Count` stays a valid i64, equals c−1 whenever c > i64::MIN, and never jumps up. |
| E7 | `separate_spec` | Barcode split never loses, duplicates or reorders a page (only dropped separator pages are left out). No document is empty, and there are at most 500 documents. |
| E8 | `convert_safe` | The TIFF dpi used as a divisor is always ≥ 1, and the `/Rotate` written is in {0, 90, 180, 270}. |

## Findings (fixed; the new tests have not been run)

- **D-1** `pdf.rs:222` (`remove_page_from_tree`): `/Count c - 1` overflowed for a crafted
  `/Count -9223372036854775808` (debug panic, release wrap to i64::MAX). Lean: `Finding.count_min_overflows`.
  Fix: `saturating_sub`. Test `remove_page_with_extreme_count_saturates`.
- **AUD-1a (attack-pattern audit, high)** `pdf.rs:437-541` `remove_unreferenced_resources` (reached from rotate,
  delete_pages, build_pdfs, merge, decrypt) decompressed page content and form streams without a limit: a 1 MB
  PDF with doubly deflated content could exhaust memory and abort the server. Now `MAX_STREAM_BYTES` (64 MiB
  per form stream) and `MAX_PAGE_CONTENT_BYTES` (256 MiB per page) through lopdf's bounded calls; hitting the
  limit fails the whole operation with a clear `PdfError`, never truncated data. Test
  `pdf::tests::stream_bomb_is_refused`.
- **AUD-4 (attack-pattern audit, low)** `barcodes.rs`: `MAX_SPLIT_DOCUMENTS = 500`, checked before any file is
  written; beyond it the upload fails instead of creating thousands of documents. Test `split_count_is_capped`.

Contract `docs/contract/pl-pdfops.md` notes 13–15.

## Observation (unchanged, same as upstream)

`remove_pages` with every page selected writes a 0-page PDF; `build_pdfs` writes an empty output when the `doc`
indices skip a number. A guard would belong in pl-documents-write or here by decision.

## Assumptions

Page objects are distinct in the page tree; removing a page is list erase; Rust's `%` is the truncated
remainder; file I/O succeeds.

## Not covered

PageCopier object copying, the pruning logic of `remove_unreferenced_resources` (only its bounds), merger and
version comparison, barcode detection, thumbnails, repair, `tiff_raw_frames` (10 000 frame cap).

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`.
