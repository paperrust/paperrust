# Report: pl-parsers (Lean 4)

File `PaperRustProof/Parsers.lean`, namespace `PaperRustProof.Parsers`. Check:
`lake env lean PaperRustProof/Parsers.lean` – no errors, no warnings, no `sorry`, no own axioms.

## What is modelled (`crates/pl-parsers/src`)

`zipread.rs` (`open`: entry count, central directory loop; `read_entry`: offset checks, budget, `take(max+1)`,
declared size, CRC, ratio, `used`), `limits.rs` (`TextSink::push_str`), `xmlutil.rs` (`XmlStream::next`,
`parse_dom`), `mail/message.rs` (`parsegen`), `mail/mod.rs` (`max_depth.min(64)`), `mail/header.rs`
(`b64_decode_lenient`, the time-zone offset in `parsedate_tz`), `pdf.rs` (`extract_text_report`),
`langdetect.rs` (`NgramTable::key`, the trial loop), `mime.rs` (decision order of `detect_bytes`).

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| Z1 | `open_entry_bound` | Whatever count the EOCD or a forged ZIP64 record claims, an opened archive has at most `max_zip_entries` entries, and every record header read lies inside the file. |
| Z2 | `read_ok_bounded` | A returned entry is at most `max_entry_size` bytes, exactly the declared size with a matching CRC, read from a range inside the file whose end did not overflow; never an encrypted entry. |
| Z3 | `read_work_bounded` | Every read attempt, including failing ones, produces at most `max_entry_size + 1` bytes. |
| Z4 | `read_ratio` | From `ratio_check_min` bytes on, an entry is less than `(ratio + 1)` times its compressed size. |
| Z5 | `total_budget` | For any sequence of reads, the bytes handed out stay within `max_total_uncompressed`, and `used` counts exactly those bytes. |
| Z6 | `session_work_bound`, `session_work_default` | One parse unpacks at most total + entry + 1 bytes: 512 MiB + 1 with the defaults. |
| S1 | `sink_bounded_prefix` | The text sink never holds more than `max_text_chars` bytes and always holds a prefix of what was pushed. |
| S2 | `sink_exact_when_fits` | No cut while everything fits. |
| S3 | `sink_cut_maximal` | On overflow the cut is at the longest fitting run of whole characters. |
| X1 | `ref_no_amplification` | No entity expansion: a reference never yields more text than its own source length; named or DTD entities yield nothing. |
| X2 | `dom_bounds` | For every document, including unmatched end tags: stack ≤ `max_depth + 1`, depth ≤ `max_depth`, nodes ≤ `max_nodes`. |
| N1 | `mail_nesting_bound` | Whatever a mail claims, the parsed tree is at most 64 levels deep. |
| B1 | `b64_decode_bound` | Decoded base64 is at most 3/4 of the input, so the `with_capacity` is always enough. |
| D1 | `zone_offset_fixed` | After P-1: the time-zone offset is exact whenever it fits in i64, the 24 h check agrees with Python, no overflow in `sign *` or `abs()`. |
| T1 | `pdf_text_bounds` | PDF text is at most `max_text_chars + pages read` bytes, at most `max_pdf_pages` pages are read, "no truncation" means every page was read. |
| L1 | `ngram_key_injective` | The n-gram key is collision-free for 1 to 3 Unicode characters and fits in 63 bits. |
| L2 | `langdetect_trial_terminates` | Each trial ends after at most 1001 rounds, whatever the floating-point results. |
| M1 | `detect_prefix_and_pdf` | MIME detection depends only on the first `BYTES_MAX` bytes, and `%PDF-` at the start always wins. |

## Findings (fixed; the new tests have not been run)

- **P-1** `mail/header.rs:1025` (`parsedate_tz`): `(a/100)*3600` overflowed for huge numeric zones. Debug build
  panicked; release wrapped `+8710962479251732800` to a 3328 s offset that passed the 24 h check, giving a wrong
  date instead of upstream's fallback. Reachable from any Date header of an ingested mail. Lean:
  `Finding.huge_zone_wraps_to_small_offset`. Fix: saturating arithmetic. Test `huge_numeric_zone_does_not_wrap`.
- **AUD-1d (attack-pattern audit)** `limits.rs:42`: office ZIP total budget lowered from 1 GiB to 256 MiB per
  document (extracted text is capped at 64 MiB anyway). Risk: an xlsx with more than 256 MiB of sheet XML now
  ends in `LimitExceeded`. Test `limits::tests::office_zip_total_budget`.
- Observation, unchanged: PDF text can exceed `max_text_chars` by one form feed per page read (≤ 5000 bytes);
  exact in T1, harmless.

## Assumptions

The boundary loop in `push_str` stops at the longest fitting prefix of whole characters; quick-xml never expands
DTD entities; mail is modelled by its content-type shape only; floating point is not modelled; one archive is
read by one thread.

## Not covered

ZIP `by_name`, ZIP64 extra-field details, OLE/MSG/RTF/HTML parsers, MIME heuristics beyond the decision order,
header decoding values (RFC 2047/2231), address parsing, attachment name selection, PDF text extraction
internals (`pdftext.rs`), XMP limits.

## `#print axioms`

Only subsets of `[propext, Classical.choice, Quot.sound]`.
