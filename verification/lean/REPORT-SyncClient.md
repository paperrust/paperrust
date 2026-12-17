# Report: pl-sync-client (Lean 4)

File `PaperRustProof/SyncClient.lean`, namespace `PaperRustProof.SyncClient`. Check:
`lake env lean PaperRustProof/SyncClient.lean` – no errors, no warnings, no `sorry`, no own axioms.
15 main theorems, 1 finding theorem.

## What is modelled (`crates/pl-sync-client/src`)

`engine.rs`: `initial_metadata` loop (old and new), `bootstrap_restart`, `apply_page`, cursor-after-apply in
`follow_feed`, `full_reconcile`; `store.rs`: the `has_detail` upsert rule; `files.rs`: `path_for`, `rebase`, the
final condition of `parse_content_range`, `resume_matches`, `make_room`.

## Theorems

| Id | Theorem | Plain words |
|---|---|---|
| SC1 | `bootstrap_completes` | Fixed loop against a server with objects below `min_cursor`: finishes and reports "reconcile due". |
| SC2 | `restart_rule`, `restart_cursor_accepted` | A restart happens only on a continuation, only once, only from the announced `min_cursor`; that cursor is accepted. |
| SC3 | `apply_page_spec` | After a page, each named object is in the state the page says, computed from its own entry; others are untouched. |
| SC4 | `replay_is_harmless` | Applying the same page twice equals applying it once (a crash between apply and cursor store is safe). |
| SC5 | `page_revision` | Non-tombstone entries leave the object at that revision; tombstones remove it. |
| SC6 | `detail_never_stale` | Stored detail always belongs to the stored revision. |
| SC7 | `reconcile_spec` | After a full reconciliation the replica holds exactly the server's objects at the listed revisions. |
| SC8 | `plain_is_safe` | A component passing `plain` is not `.` or `..` and has no `/`, `\` or `:`. |
| SC9 | `path_for_plain` | For any document key, `path_for` gives a non-empty shard and a file name that both pass `plain`. |
| SC10 | `rebase_spec` | `rebase` returns only plain components and finds every path `path_for` produced. |
| SC11 | `resume_spec` | A 206 is accepted only if it starts exactly at the partial file's end, has the same ETag, and ends at the stated total; `end + 1` cannot overflow. |
| SC12 | `make_room_sound` | Ok only if used + need really fits; no file is touched when there is room. |
| SC13 | `evict_stops`, `make_room_complete` | Eviction stops as soon as there is room; it succeeds when deleting the evictable files would make room. |

## Findings

**SC-1 (fixed)** – `engine.rs` `initial_metadata` (line 781) and `sync_feed`: the client side of Sync S-2. With
more than 1000 metadata objects below `min_cursor`, page 2 of the bootstrap got 410; the loop returned the error
and had stored nothing, so every later sync failed the same way: first setup could never complete. Fix:
`sync_feed` takes `floor` (`info.min_cursor`); `initial_metadata` restarts once from `min_cursor` when a
continuation request is refused (helper `bootstrap_restart`, line 1269) and then runs `full_reconcile` before
the cursor and `last_full_sync` are stored. A second 410, or a server without `min_cursor`, still ends the run
with the error. Lean: `Finding.bootstrap_never_completes`. Test `bootstrap_restarts_once_from_min_cursor` (not
run yet; no integration test, the mock feed would need an extension). Contract
`docs/contract/pl-sync-client.md` updated.

## Assumptions

The replica is a function key → (revision, revision of stored detail); a page has at most one entry per object
(compacted log); paths are character lists, segment splitting is given; `variant` is non-empty and only letters,
digits, `-`, `_`; the cache limit is below `u64::MAX`.

## Not covered

SQLite transactions, HTTP, selection rules, retention by age, pending deletes, concurrency of downloads, parsing
of the Content-Range text, checksum verification, file system behaviour (symlinks, case folding).

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
