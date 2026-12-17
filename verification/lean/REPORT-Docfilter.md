# Report: pl-docfilter (Lean 4)

File `PaperRustProof/Docfilter.lean`, namespace `PaperRustProof.Docfilter`. Check:
`lake env lean PaperRustProof/Docfilter.lean` – no errors, no warnings, no `sorry`, no own axioms.
14 main theorems, no findings, no Rust change.

## What is modelled (`crates/pl-docfilter/src`)

The condition algebra (`Cond` and/or/negate), lenient and strict application of filter parameters, integer and
`__in` lookups with Python integer rules, `has_duplicates`, document-link containment, the custom-field query
limits, the ordering whitelist, year bounds and `__date__` comparisons.

## Theorems

| # | Theorem | Plain words |
|---|---|---|
| D1 | `cond_algebra_sound` | The and/or/not shortcuts equal three-valued SQL AND/OR/NOT. |
| D2 | `filters_only_narrow`, `negate_excludes` | Filters only remove rows; the result is always inside "query and visible". |
| D3 | `unknown_parameters_have_no_effect` | An unknown parameter changes nothing. |
| D4 | `strict_all_or_nothing` | Strict form: one bad value means nothing is applied; otherwise it equals the lenient form. |
| D5 | `int_lookup_exact` | Number filters compare with the written integer; nothing wraps or is clamped. |
| D6 | `in_values_exact` | `__in` lists are taken exactly. |
| D7 | `digits_with_underscores_spec` | Digit and underscore rules as in Python `int()`. |
| D8 | `has_duplicates_sees_only_visible` | A restricted caller learns nothing about hidden documents. |
| D9 | `doc_link_contains_respects_visibility` | A hidden id behaves like a missing id. |
| D10 | `custom_field_query_limits` | At most 20 atoms, depth at most 10; the prefetched keys are exactly the parser's keys. |
| D11 | `ordering_whitelist` | Only whitelisted order terms, one ORDER BY each, default `-created,-id`. |
| D12 | `year_bounds_exact` | Years 1..9999 (ISO 1..9998), no wrap. |
| D13 | `dt_date_cmp_exact` | `__date__gt/gte/lt/lte` use the start of the local day. |

## Assumptions

Rows are lists; SQL NULL is three-valued; `digits_to_pyint` gives the numeric value; `ordering` is modelled after
split and strip.

## Not covered

SQL text generation, date and JSON parsing, text folding, the candidate set of `has_duplicates`, the relative
date parser, the custom-field ordering branch at string level, decimal and float handling, `smart_split`,
select-option sorting. Observation (same as Django): `archive_serial_number__gt=-1` includes rows without an ASN.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
