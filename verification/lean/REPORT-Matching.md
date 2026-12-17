# Report: pl-matching (Lean 4)

File `PaperRustProof/Matching.lean`, namespace `PaperRustProof.Matching`. Check:
`lake env lean PaperRustProof/Matching.lean` – no errors, no warnings, no `sorry`, no own axioms.
11 main theorems, 1 finding theorem.

## What is modelled (`crates/pl-matching/src`)

`matching.rs` (`matches`, `filter_single`, `match_tags`, `suggestion_content`), `pyre.rs` (`findterms`,
`BoundedSearch::is_match`), `fuzz.rs` (windows of `partial_ratio_impl`, orientation in `partial_ratio`),
`workflow.rs` (consumable and existing trigger checks, `prefilter_matches`, `document_matches_workflow`),
`dates/dp_fresh.rs` (month and year sums of `apply_delta`).

## Theorems

| # | Theorem | Plain words |
|---|---|---|
| M1 | `matches_decision` | Blank match text never matches; NONE and AUTO never match by text; ALL needs every keyword, ANY one; LITERAL, REGEX and FUZZY are exactly their one search with the object's case setting; an unknown algorithm is an error, never a match. |
| M2 | `nonblank_has_keyword` | A non-blank match text always yields at least one keyword, so ALL is never true "by having nothing to check". |
| M3 | `keyword_search_exact` | The keyword search reports a hit exactly if the keyword occurs with word boundaries on both sides; an occurrence inside a longer word does not hide a later free one; the loop ends. |
| M4 | `fuzzy_windows_in_bounds` | The fuzzy comparison always takes the shorter text as pattern; every window is a valid slice; the distance never goes below zero. |
| M5 | `suggestions_only_from_candidates` | Suggestions come only from the given candidates, in order; a classifier prediction never selects a non-AUTO object. Same for tags. |
| M6 | `suggestion_crop_exact` | Content up to 1 200 000 characters is unchanged; longer content becomes first 800 000 + space + last 200 000. |
| M7 | `existing_trigger_needs_every_condition` | A trigger for existing documents matches only if every configured condition holds. |
| M8 | `prefilter_keeps_matching_documents` | The database prefilter never drops a document the exact check accepts, with one stated exception (below). |
| M9 | `consumption_trigger_needs_every_condition` | A consumption trigger matches exactly if source, mail rule, file name and path conditions all hold. |
| M10 | `workflow_runs_only_on_matching_trigger` | A workflow runs only if one of its triggers of the requested type matched; an error is never a match. |
| M11 | `relative_month_year_safe` | Fixed code: either "no date" or the exact calendar result with year 1..9999 and month 1..12. |

## Findings

**M-1 (fixed)** – `dates/dp_fresh.rs` `apply_delta`: a text such as "99999999999999999999 months ago" makes the
float-to-integer cast saturate at `i64::MAX`, and the following unchecked sums (`total_months`, `year`) overflow:
a panic in builds with overflow checks; in release the wrapped year is out of range and the result is "no date"
(unchanged). Reachable only through the admin setting for ignored dates (`parse_ignore_dates`) or direct callers;
document content cannot reach it (the date regex allows at most 4 digits). Fix: `checked_add(...)?`. Lean:
`Finding.month_sum_overflows`. Test `huge_offsets_are_no_date` (not run yet).

Observations (same as upstream, not changed):
- A trigger with a file name pattern and a document without an original file name: the exact check lets it pass,
  the prefilter excludes it (the exception of M8).
- Fuzzy with a match text of only punctuation against empty content scores 100 and matches.

## Assumptions

The regex engines, `fnmatch`, the prefilter regex and the fuzzy score are given predicates; from one start
position an escaped keyword can end at only one place; ids are not 0 (M8).

## Not covered

Scheduled-trigger date arithmetic (not in this crate), the regex translation (`regex_compat.rs`), its timeout and
the helper thread limit, `fnmatch.rs`, the bit-parallel LCS and all float arithmetic in `fuzz.rs`, the pattern
cache, log and reason texts, the rest of the date parser.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
