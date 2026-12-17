# Report: pl-queue (Lean 4)

File `PaperRustProof/Queue.lean`, namespace `PaperRustProof.Queue`. Check:
`lake env lean PaperRustProof/Queue.lean` – no errors, no warnings, no `sorry`, no own axioms.
Concurrency (claim, lease, fencing, reaper, revoke, beat reservation) is covered by the TLA+ models in
`verification/task-queue` and not repeated. This file proves the sequential rules and the arithmetic.

## What is modelled (`crates/pl-queue/src`)

`backoff.rs` `Backoff::new`/`delay`; `registry.rs` `RetryPolicy` + `worker.rs` `handle_error`; attempts counting
in `pg.rs` `claim`/`reap`/`release`/`retry`; eta/expires in `enqueue_member`/`retry`; `worker.rs`
`LeaseTiming::new` + `config.rs` visibility timeout; `cron.rs` `next_local_after`, `remaining`, `is_due`,
`next_after`; beat e-mail offset; group/chord counting (`part_done`); purge SQL; `paperless_task.rs` status
changes and `queue.rs` `TaskStatus::from_paperless`. Times are natural numbers (ms, minutes for cron); a time
zone is modelled as: local time -> one instant, two instants (repeated hour), or the instant after a gap.

## Theorems

| Theorem | Plain words |
|---|---|
| `backoff_bounds` | Every wait is at least 1 ms and at most the effective maximum. |
| `delay_mono` | A later attempt never waits shorter. |
| `countdown_le`, `base_mono` | A retry countdown never exceeds the policy maximum and never shrinks with the retry number. |
| `retries_le_max`, `gives_up_after_max` | At most `max_retries` retries; the next failure is final. |
| `deliveries_bounded` | In every history the delivery counter never passes `MAX_DELIVERIES`. |
| `lost_worker_fails_at_max` | A task whose worker dies every time fails exactly at delivery `MAX_DELIVERIES`. |
| `addSat_spec` | After the fix `now + seconds` never overflows: exact sum or the largest date. |
| `fence_margin` | The worker stops itself at 80 % of the lease at the latest. |
| `heartbeats_fit` | Two heartbeats, and the retries of a failed one, fit before the fence. |
| `budget_spec` | The heartbeat retry budget ends at the fence. |
| `runs_only_inside_lease` | While the runner may execute, at least 20 % of the lease are left. |
| `dayNext_some/none`, `nextLocal_some/none` | The cron search returns the first matching time strictly after the start; "none" only if none exists in the window. |
| `nextAfterFixed_gt` | After the fix the next run is strictly after the last run. |
| `not_due_right_after_run` | An entry that has just run is not due again in the same tick. |
| `nextAfterFixed_same` | Outside a repeated hour the result is unchanged. |
| `emailOffset_spec` | The e-mail offset is below 10 and all six runs stay inside the hour. |
| `chord_exactly_once`, `chord_not_early`, `finished_is_closed` | Body or errback runs exactly once, after the last member, never both, never again. |
| `purge_keeps`, `purge_removes`, `purge_group_with_members` | Purge keeps unfinished rows, young results and members of open groups; removes old finished rows; a group goes with its members. |
| `status_consistent`, `final_is_final`, `status_sources_agree` | Status follows the table; a final status stays; queue row and PaperlessTask agree except for "duplicate". |

## Findings (all fixed; the four new tests have not been run)

- **Q-F1** `cron.rs` `Crontab::next_after`: in the second pass of a repeated hour (end of summer time) the next
  run resolved to an instant before `last_run_at`; the entry was due on every tick (enqueue storm until the hour
  ended). Fix: first instant strictly after `last_run_at` (both instants of an ambiguous local time tried, helper
  `local_instants`). Lean: `Finding.due_again_in_repeated_hour` / `Finding.fixed_in_repeated_hour`. Test
  `repeated_hour_does_not_make_an_entry_due_again`.
- **Q-F2** `worker.rs` `LeaseTiming::new` floors + `config.rs` `from_env`: any positive visibility timeout was
  accepted; below 80 ms the self-fence lies after the lease end, up to 125 ms no heartbeat before the fence.
  Fix: `MIN_VISIBILITY_SECS = 1.0`, smaller values rejected. Lean: `Finding.fence_after_lease_end`,
  `Finding.no_heartbeat_before_fence`, `Finding.old_config_accepted_it`. Test `visibility_timeout_has_a_minimum`.
- **Q-F3** `pg.rs` `enqueue_member` / `retry`: `now + Duration` panics for huge countdown/expires (latent, no
  current caller). Fix: `instant_after` (checked, saturating). Lean: `Finding.huge_countdown_panics`. Test
  `instant_after_saturates`.
- **Q-F4** `backoff.rs` `Backoff::new`: `new(0, 0)` gave zero waits (latent). Fix: clamp `initial` first, then
  `max >= initial`. Lean: `Finding.zero_backoff`. Test `zero_settings_still_wait`.

Contract `docs/contract/pl-queue.md` updated. SQL and fencing conditions were not changed, but the fixes touch
`pg.rs`, `cron.rs`, `config.rs`, `backoff.rs`: the TLA+ models (skill `verify-task-queue`) must be re-checked.

Observation, not a defect (as upstream): for a consume result "duplicate of" the queue row reports success while
PaperlessTask reports failure (`status_sources_agree`).

## Assumptions

f64 seconds as whole milliseconds; jitter is any value in its interval; `MAX_DELIVERIES >= 1` and equal in all
processes; calendar and time zone database are parameters, a local time has at most two ordered instants; purge
uses the database clock only.

## Not covered

Concurrency, SQL text, PostgreSQL behaviour, crontab parser, chrono / chrono-tz rules, `py_num`, `events.rs`,
`maintenance.rs` path safety, shutdown sequence, floating point rounding.

## `#print axioms`

All 30 main theorems and 5 finding theorems: only subsets of `[propext, Classical.choice, Quot.sound]`.
