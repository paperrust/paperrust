# Report: pl-core and pl-envlive (Lean 4)

File `PaperRustProof/Core.lean`, namespace `PaperRustProof.Core`. Check:
`lake env lean PaperRustProof/Core.lean` – no errors, no warnings, no `sorry`, no own axioms.
17 main theorems, 6 finding theorems. `pl-envlive` (53 lines, the storage behind `pl_core::config::var`) is
folded into this file.

## What is modelled

| Rust | Model |
|---|---|
| `pagination.rs`: `PageRequest::from_query` (page size), `num_pages`, `resolve`, `offset_hint`, `PageInfo::{has_next, has_previous, offset}`, `fetch_page` / `fetch_page_windowed` | naturals; result set is a list, `LIMIT/OFFSET` is `drop/take` |
| `filters.rs`: `parse_number` (after the syntax check), `parse_ordering`, `apply_order_terms` | digit list, position of the point, `i64` exponent |
| `config.rs`: `candidates`, `Env::get`, `Env::merge_file`, `Env::apply_overlay`, `var` / `var_from`, `plan_env_aliases`; `pl-envlive::var` | a setting = list of its names; an `Env` = two partial maps (process, file) |
| `safepath.rs`: `safe_join` | parts are empty, `.`, `..` or a name |
| `cache.rs`: guarded area (`purge`, `live`, `set`, `add`, delete), LRU area (`cull`, `set`) | association list / key list, time as a natural |

## Theorems

| # | Name | Plain words |
|---|---|---|
| 1 | `pageSize_bounds`, `resolve_in_bounds` | Page size is 1..100000; an accepted page is between 1 and the page count and its offset points at an existing row. |
| 2 | `hasNext_iff` | `next` is present exactly when rows remain behind the page. |
| 3 | `hasPrevious_iff` | `previous` is present exactly when the page does not start at row 0. |
| 4 | `every_row_reachable` | Every row lies on page `row / size + 1`, and that page is accepted. |
| 5 | `resolve_no_overflow`, `offsetHint_exact` | The offset fits `i64`, `page + 1` fits `u64`; the offset hint is never a truncated number. |
| 6 | `fetchPage_spec` | The one-query shortcut returns exactly "count, validate, slice", including the "empty first page = 0" path. |
| 7 | `parseFixed_correct` | After the fix `parse_number` returns the truncated decimal value if it fits `i64`, else overflow with the right sign, for every digit string and every `i64` exponent. |
| 8 | `get_process_wins` | If any name of a setting is in the process environment, `Env::get` returns the first such name; the file cannot change the answer. |
| 9 | `overlay_precedence`, `overlay_frame` | A stored value loses against the process environment, wins against the file, and does not affect other settings. |
| 10 | `var_agrees` | `var` and `Env::from_process().get` give the same value: process > database > file. |
| 11 | `planAliases_consistent` | Name mirroring at start is consistent with `candidates` and idempotent. |
| 12 | `safeJoin_contained` | An accepted name has only normal components; every prefix was accepted; a `..` at the root refuses the name. |
| 13 | `gset_bound` | The guarded cache area never exceeds its maximum; `set` returns `false` exactly for a new key in a full area and then changes nothing. |
| 14 | `gstep_keeps` | No operation on another key removes a live entry. |
| 15 | `replay_lock` | After a successful `add` with expiry `t`, every later `add` of that key before `t` fails. |
| 16 | `lruSet_bound` (+ `lruSet_bound_sharp`) | The LRU area stays ≤ `max_entries` when `1 ≤ cull_frequency ≤ max_entries`; the condition is needed. |
| 17 | `ordering_allow_listed` | Only allow-listed columns reach `ORDER BY`, each at most once. |

## Findings (all fixed; the new tests have not been run)

- **C1** `filters.rs:226` (`parse_number`): `len as i64 + exp` overflowed for exponents near `i64::MAX`. A release
  build read `1e9223372036854775807` as 0, so `?id__gt=…` matched everything; a debug build panicked. Fix:
  `saturating_add`. Lean: `Finding.c1_exponent_wraps` / `c1_fixed`. Test in `numbers()`.
- **C2** `filters.rs:235`: a small number written with more than 40 positions of leading zeros was reported as
  out of range (empty result). Fix: the shortcut counts significant digits only. Lean:
  `Finding.c2_leading_zeros` / `c2_fixed`. Test in `numbers()`.
- **C3** `config.rs:186` (`Env::get`): a file value under `PAPERRUST_X` beat a process value under `PAPERLESS_X`,
  against "environment > file"; the settings page showed the process value as effective and locked. Fix:
  process-origin names are searched first. Lean: `Finding.c3_file_beat_process`. Test
  `process_wins_over_file_across_alias_names`.
- **C4** `config.rs:447` (`var`), `:490` (`vars_live`): `var` never read the configuration file, while
  `Env::from_process().get` and the settings page did. Fix: the file layer is read last (new `var_from`,
  `vars_from`, `file_layer`). Lean: `Finding.c4_var_ignored_file`. Test `var_reads_the_file_layer_last`.
  **Reaches other crates:** a value set only in the configuration file now takes effect at about 59 call sites
  of `var` (e.g. `GuardConfig::from_env`, `max_connections`); they were not reviewed one by one.

Contract notes appended to `docs/contract/pl-core.md`.

## Assumptions

`i64`/`u64` limits are side conditions; page and count come from one consistent state; the syntax check and digit
split of `parse_number` are taken as done, digit string shorter than 2^62; process and file names of an `Env` are
disjoint and no two settings share a name; `Path::components` and the Windows reserved-name check are used, not
modelled; one cache call runs under the mutex.

## Not covered

URL text of next/previous links, `python_int`, float syntax of `parse_number`, dates, JSON helpers, error format,
version negotiation, symlinks, concurrency, SQL. `page_size` beyond `i128` gives 25 where upstream gives 100000
(unchanged). `var("PAPERRUST_X")` for a setting that also exists upstream does not look at `PAPERLESS_X` (readers
must use the canonical key).

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`; the findings on none.
