# Report: pl-guard (Lean 4)

File `PaperRustProof/Guard.lean`, namespace `PaperRustProof.Guard`. Check:
`lake env lean PaperRustProof/Guard.lean` – no errors, no warnings, no `sorry`, no own axioms.
8 main theorems, 3 finding theorems.

## What is modelled (`crates/pl-guard/src`)

| Rust | Model |
|---|---|
| `guard.rs`: `Engine::record` (window, threshold, trigger), `Engine::retry_alarm`, alarm part of `process_due` | window = list of times; reporter outcome is an input |
| `readonly.rs`: `allowed`, `middleware`, `task_blocked` | path = list of characters, prefix lists |
| `backup/retention.rs`: `keep` | snapshots newest first; day/week/month are abstract key functions |
| `backup/mod.rs`: `plan_prune`, removal of unused objects in `prune` | id list, `timed` / `listed` / `kept` predicates, objects per snapshot |
| `config.rs`: `int`, `capped`, `lock_days`, threshold / window / scan interval | optional integers |

## Theorems

| # | Name | Plain words |
|---|---|---|
| 1 | `window_exact` | After every counted finding the window holds exactly the findings of the last `W` seconds. |
| 2 | `threshold_triggers` | When the count reaches the threshold and read-only mode is off, `trigger` is called; success switches read-only on, failure records the alarm as owed; below the threshold nothing triggers. |
| 3 | `owed_alarm_is_raised` | An owed alarm is never forgotten; the first loop tick at which the database accepts it switches read-only mode on, without a new finding. |
| 4 | `read_only_gate` | In read-only mode a request passes only if it is GET/HEAD/OPTIONS, outside both API prefixes, or allow-listed; a task runs only if it is on the read-only list. |
| 5 | `keep_spec` | Retention always keeps the newest `max(last, 1)` snapshots, only existing ones, and at most `max(last,1) + daily + weekly + monthly`. |
| 6 | `prune_plan_safe` | A snapshot is deleted only if listed, not current and not kept by the rule; every id is in exactly one list of the plan. |
| 7 | `gc_safe` | No object referenced by a snapshot that stays is removed as unused. |
| 8 | `settings_bounded` | Threshold ≥ 1; window 1 minute .. 10 years (fits `u64` seconds and `i32` minutes); scan interval 0 .. 10 years; lock days 1..36500 or refused. |

## Findings (all fixed; the new tests have not been run)

- **G1** `guard.rs:602-612` (`record`): a failed `trigger` (database error when the threshold is reached) was
  only repeated at the next new finding. If the attack had ended, read-only mode and the alarm never came. Fix:
  `alarm_due` remembers it; `process_due` retries every tick via `retry_alarm`. Lean: `Finding.g1_alarm_lost`.
  Test `failed_alarm_is_retried_without_a_new_finding`. Detail: the retried alarm reports the finding count from
  when the threshold was reached.
- **G2** `backup/mod.rs:1076` (`plan_prune`): a listed backup entry without a readable time in its name was in
  neither `delete` nor `keep`; objects only it referenced were deleted as unused. Fix: such ids are kept and
  count as referenced. Lean: `Finding.g2_untimed_snapshot_lost_objects`. Test added to
  `prune_keeps_current_and_locally_known_snapshots`.
- **G3** `config.rs:43-56, 103-104`, `guard.rs:592`, `store.rs:179, 201`: unbounded
  `PAPERRUST_GUARD_WINDOW_MINUTES` / `PAPERRUST_GUARD_SCAN_INTERVAL`: `minutes * 60` wrapped, `minutes as i32`
  wrapped, `Instant + Duration` panicked and stopped the guard task. Fix: 10-year limits (`capped`),
  `saturating_mul`, `i32::try_from`. Lean: `Finding.g3_window_wrapped`. Test
  `window_and_scan_interval_are_bounded`.

Contract notes appended to `docs/contract/pl-guard.md`.

## Assumptions

One guard task and one monotonic clock; `record` is modelled for counted findings only; `is_triggered` is not
reset inside the model; retention input is sorted newest first; MCP writes go through the HTTP API and the same
gate (read in the code, not modelled).

## Not covered

Detection itself (`detect.rs`), file scan, suppression table, `retry_unsaved`, "each of the newest n days keeps
its newest snapshot", `safe_dest`, path escaping, S3 calls, propagation of read-only mode between processes.

## `#print axioms`

All theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
