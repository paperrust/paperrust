# Report: pl-search (Lean 4)

File `PaperRustProof/Search.lean`, namespace `PaperRustProof.Search`. Check:
`lake env lean PaperRustProof/Search.lean` – no errors, no warnings, no `sorry`, no own axioms.
16 main theorems, 1 finding theorem.

## What is modelled (`crates/pl-search/src`)

Search parameter handling, page slicing, permission filtering of hits, the ACL patch, the intersect-and-order
path, the native fast path, more-like-this, the autocomplete limit, group nesting and the date helpers of the
query language.

## Theorems

| # | Theorem | Plain words |
|---|---|---|
| S1 | `search_params_exclusive` | The search parameters exclude each other as specified. |
| S2 | `query_length_bounded` | A query is at most 4096 characters. |
| S3 | `first_rank_safe` | Fixed code: no overflow, same value otherwise. |
| S4 | `page_slice_exact` | The saturating offset and window never change which page is shown. |
| S5 | `slice_spec` | No out-of-bounds slice, at most `stop - start` hits, correct ids and ranks. |
| S6 | `hits_pass_permission_filter` | Every hit passed the permission filter. |
| S7 | `acl_patch_follows_database` | A stale index never decides visibility; the database does. |
| S8 | `intersect_and_order_exact` | The 5000 threshold only switches the method, not the result. |
| S9 | `fast_path_safe_and_exact` | The fast path never returns something outside the database set, and equals the exact path when the index is in step. |
| S10 | `more_like_window_is_prefix` | The more-like-this window is a prefix of the full result. |
| S11 | `more_like_hidden_is_missing` | A hidden source document behaves like a missing one. |
| S12 | `autocomplete_limit_bounded` | Limit is 1..100, default 10. |
| S13 | `group_nesting_bounded` | The group stack stays within 1..200. |
| S14–S16 | `add_months_exact`, `relative_days_exact`, `date_range_covers_period` | Month and day arithmetic are exact; a date range covers the whole period. |

## Findings

**S-1 (fixed)** – `views.rs` `document_search_with`, two call sites `b.highlight_hits(..., page_offset + 1)`.
With `page=18446744073709551615` and a page size of 2 or more, `page_offset` saturates at `usize::MAX` and
`page_offset + 1` overflows: a panic in builds with overflow checks; a release build wraps to 0, the page is
empty and the paginator answers 404 (unchanged). Reachable through `pl-documents` `listing.rs::search_list`. Fix:
`first_rank(page_offset) = page_offset.saturating_add(1)` at both call sites. Lean:
`Finding.first_rank_overflows`. Test `huge_page_number_does_not_overflow` (not run yet).

## Assumptions

The pl-core `python_int` and the pl-search `py_int` agree; chrono calendar functions are correct.

## Not covered

The query language (tagging, field names, emit), tokenizers, highlight generation (tantivy's snippet generator),
the autocomplete term scan, global search, SQL, `effective_limit + 1` in `more_like_this_ids`.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
