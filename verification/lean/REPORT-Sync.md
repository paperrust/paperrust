# Report: pl-sync (Lean 4)

File `PaperRustProof/Sync.lean`, namespace `PaperRustProof.Sync`. Check:
`lake env lean PaperRustProof/Sync.lean` – no errors, no warnings, no `sorry`, no own axioms.
11 main theorems, 2 finding theorems.

## What is modelled (`crates/pl-sync/src/lib.rs`, `migrations/0003`)

`Kind::code` / `Kind::from_code`; `Bounds::last_seq` / `upper` / `check`; `changes` (query as filter + take on a
log ordered by `seq`, the loop dropping unknown kinds, `has_more`, `next_cursor`) with `page_cut`; the
`min_cursor` rule of `paperrust_sync_retention`.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| S1 | `kind_roundtrip`, `kind_code_exact` | Every kind's code reads back as that kind; accepted codes are exactly 1…9. |
| S2 | `check_spec`, `end_cursor_valid` | A cursor is accepted exactly between `min_cursor` and the highest value ever handed out; the feed end is never below `min_cursor` and is itself accepted. |
| S3 | `retention_min_cursor` | Retention never lowers `min_cursor`; a cursor below a removed tombstone is refused. |
| S4 | `page_rows_spec` | Every page entry is a selected log row of a known kind with cursor < seq ≤ next_cursor. |
| S5 | `no_change_lost` | Every selected known row with seq ≤ next_cursor is in the page. |
| S6 | `cursor_monotonic` | next_cursor ≥ cursor; strictly greater when more follow. |
| S7 | `last_page_complete` | A page without "more" holds everything after the cursor; its cursor is ≥ log max and is accepted next time. |
| S8 | `consecutive_pages_disjoint` | Two consecutive pages share no entry, even if the log grew in between. |
| – | `finding_input_fixed` | The S-1 input on the fixed code: the page ends at 1 and announces more. |

## Findings

**S-1 (fixed)** – `lib.rs` `changes` (around line 652; new helper `page_cut` at line 599). `has_more` and
`next_cursor` were computed from the rows left after dropping unknown kinds, not from the rows read. If one of
the `limit + 1` rows read had an unknown kind code, the page claimed to be the last one and `next_cursor` jumped
to the end of the feed; the entries in between were never delivered. Reachable only with rows written by a newer
version (`paperrust_sync_log.kind` has no CHECK constraint). Lean: `Finding.unknown_kind_ends_the_feed_early`.
Test `page_cut_counts_rows_read` (not run yet). Contract `docs/contract/pl-sync.md` updated.

**S-2 (fixed 2026-12-11; tests not run yet)** – Fix: a page cursor below `min_cursor` now carries the
`min_cursor` of the page that issued it (`c3.<instance>.<seq>.<floor>`, `format_feed_page_cursor`); the server
accepts it while `min_cursor <= floor` (`Bounds::check(after, floor)`), so an uninterrupted first download
always finishes, and a tombstone removed in between still leads to 410 instead of a silent loss. `c1.`/`c2.`
cursors are judged as before. Lean: `checkFloor_plain`, `finding_s2_input_fixed`, `reach_inv`,
`bootstrap_complete`, `continuation_accepted`, `refusal_needs_rise`. Tests
`bootstrap_cursor_with_current_floor_is_accepted`, `feed_page_cursor_carries_floor_below_min_cursor`, DB test
`bootstrap_below_min_cursor_completes_with_floor` (`#[ignore]`). Also fixed in passing (AUD-D11): the long-poll
cap is keyed on the user and the normalised credential, not on raw header bytes. The defect as found:
**S-2** – `changes` with `Bounds::check`. A request without cursor that
needs more than one page gets the `seq` of the page's last row as `next_cursor`. That value can lie below
`min_cursor` (live entries older than the last tombstone removed by retention, or everything after
`reset_identity`); the next request with that cursor is refused with `CursorExpired` / 410, every time. The
contract sentence "`next_cursor` never below `min_cursor`" held only for the last page (corrected). The existing
test passes because it fits in one page. A server fix needs a cursor that carries scan information (the
`min_cursor` at issue or a bootstrap marker): `pl-domain` (`FeedCursor`, `format_feed_cursor_for`,
`ChangeFeed::changes`), `pl-api-v2/src/sync.rs`, `pl-server/src/api_v2.rs`, then `Bounds::check`. Our own client
works around it (SyncClient SC-1); third-party clients remain affected. Lean:
`Finding.bootstrap_cursor_is_refused`.

## Assumptions

The log is a list strictly ordered by `seq`; the snapshot is fixed per call; `logMax` bounds all rows;
`limit > 0` where needed.

## Not covered

The sequencer and the visibility order of concurrent transactions, triggers, `rebuild`, `reset_identity`, the
permission filter in pl-api-v2, the cursor text format, long poll (`wait_for_changes`), `perm_changed_after`.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
