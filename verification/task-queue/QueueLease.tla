---------------------------- MODULE QueueLease ----------------------------
(***************************************************************************)
(* Timed model of the lease / heartbeat / self-fencing protocol of        *)
(* PaperRust's PostgreSQL task queue (crates/pl-queue).                    *)
(*                                                                         *)
(* Question: can one task be EXECUTED by two job runners at the same time? *)
(* docs/contract/pl-queue.md B3.8 promises "at most one worker executes a  *)
(* job at a time". Since audit PR-115 the lease end (locked_until) is       *)
(* written from and compared with the DATABASE clock (clock_timestamp());  *)
(* each worker measures its own share of the lease (80 %) on a monotonic   *)
(* clock that starts when it SENDS the statement. Offsets between worker   *)
(* host clocks no longer matter (SkewB is only read by the old-code switch *)
(* UseDbClock = FALSE). What the 20 % reserve still has to cover is the    *)
(* database clock being stepped FORWARD while a lease is outstanding       *)
(* (DbJump), clocks running at different speed, and pauses.                *)
(*                                                                         *)
(* One task row of paperrust_task_queue, several job runners (each runner *)
(* stands for a worker process: its select loop - claim + reaper - and one *)
(* JobRunner tokio task). Time is discrete; 1 unit = V/15 (4 s with the    *)
(* default PAPERRUST_QUEUE_VISIBILITY_TIMEOUT = 60 s), so V/3 = 5 units    *)
(* (heartbeat interval), 0.8 V = 12 units (self-fence) and V/15 = 1 unit   *)
(* (heartbeat retry after a failed attempt).                               *)
(*                                                                         *)
(* Every SQL statement / transaction is one atomic step (each takes the    *)
(* task row lock first, so READ COMMITTED serialises them on that row).    *)
(* Exception: the claim without its row lock (UseClaimLock = FALSE) is two *)
(* steps, because then the CTE's state = 'queued' is not re-checked.       *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, TLC

CONSTANTS
    Runners,        \* job runners = worker processes, e.g. {"a", "b"}
    SkewB,          \* how far host "b"'s Utc::now() is ahead of the others (units); only used by
                    \*   the old code (UseDbClock = FALSE) - the code's lease statements read no host clock
    DbJump,         \* how far the database clock may be stepped forward in total while leases are
                    \*   outstanding (units; NTP step / manual change on the DB host)
    UseDbClock,     \* locked_until written from and compared with clock_timestamp() (audit PR-115,
                    \*   pg.rs claim / extend_lease / reap_expired_leases); FALSE = old code: Utc::now()
                    \*   of the calling worker host
    V,              \* lease = visibility_timeout_secs (15 units)
    HB,             \* heartbeat period after a success = visibility/3 (worker.rs LeaseTiming.every)
    HbRetry,        \* next attempt after a failed one = visibility/15 (LeaseTiming.retry)
    Fence,          \* self-fence = visibility*0.8 after last_ok (LeaseTiming.fence)
    MaxDelay,       \* max units one DB round trip (claim, mark_started, finish) may take
    MaxTime,        \* time bound of the model
    MaxDeliveries,  \* PAPERRUST_QUEUE_MAX_DELIVERIES
    MaxCrashes,     \* process crashes in one behaviour
    MaxRetries,     \* task.retry() calls in one behaviour
    HbFailFast,     \* a heartbeat may return an error at once (connection refused/reset, ...)
    HbHang,         \* a heartbeat may hang until the timeout(budget) fires
    UseClaimLock,   \* claim CTE has FOR UPDATE SKIP LOCKED   (pg.rs PgQueue::claim)
    UseHbFence,     \* heartbeat WHERE attempts/locked_by     (pg.rs PgQueue::heartbeat)
    UseSelfFence,   \* abort when the lease is not provable any more (worker.rs JobRunner::run_inner)
    UseFenceTimer   \* the self-fence has its own timer `sleep_until(last_ok + fence)` (F1 fix);
                    \*   FALSE = old code: checked only after a heartbeat attempt

None == <<"none", 0>>
Terminal == {"done", "failed", "revoked"}
Never == MaxTime + 100

VARIABLES
    now,        \* global (true) time
    q,          \* the task row: [state, attempts, tok (fence_token), retries, owner, until]
    inc,        \* process incarnation per runner (new pid after restart -> new locked_by)
    crashes,
    pc,         \* per runner: idle | csel | claimed | marking | running | hb | finish | dead
    job,        \* per runner: the Job it holds: [att, tok, own, retries]
    claimedAt,  \* Job::claimed_at (local Instant taken with the claim's `now`, i.e. lease start)
    lastOk,     \* worker.rs `last_ok` (send time of the last successful lease write)
    nextTick,   \* worker.rs `next_hb` (sleep_until arm of the select loop)
    hbDue,      \* when the hanging heartbeat's timeout(budget) fires
    stepDue,    \* latest time the pending DB round trip returns (bounded delay)
    outcome,    \* handler result: ok | fail | retry
    exec,       \* the handler future of this runner is running (side effects happen)
    terminal,   \* ghost: number of committed terminal writes
    dbAhead     \* how far the database clock has been stepped forward so far (0..DbJump)

vars == <<now, q, inc, crashes, pc, job, claimedAt, lastOk, nextTick, hbDue, stepDue, outcome, exec, terminal, dbAhead>>

Me(r) == <<r, inc[r]>>
Skew(r) == IF r = "b" THEN SkewB ELSE 0
\* The clock that judges a lease as expired (reap_expired_leases): `locked_until < clock_timestamp()`
\* on the database server; old code: `locked_until < $1` with $1 = Utc::now() of the reaping host.
LeaseClock(r) == IF UseDbClock THEN now + dbAhead ELSE now + Skew(r)
\* locked_until written by a lease statement of runner r that was SENT at `sent` and EXECUTES now:
\* `clock_timestamp() + visibility` = execution time on the database clock; old code: `$1 + visibility`
\* with $1 = Utc::now() of r's host taken when the statement was sent.
LeaseEnd(r, sent) == IF UseDbClock THEN now + dbAhead + V ELSE sent + Skew(r) + V

\* The fencing WHERE clause shared by extend_lease (heartbeat, mark_started)/finish_row/retry/release
\* (pg.rs): id = $ AND fence_token = $tok AND ((state='running' AND locked_by=$me) OR state='queued')
Fenced(r) == /\ q.tok = job[r].tok
             /\ \/ q.state = "running" /\ q.owner = job[r].own
                \/ q.state = "queued"

Init ==
    /\ now = 0
    /\ q = [state |-> "queued", attempts |-> 0, tok |-> 0, retries |-> 0, owner |-> None, until |-> 0]
    /\ inc = [r \in Runners |-> 0]
    /\ crashes = 0
    /\ pc = [r \in Runners |-> "idle"]
    /\ job = [r \in Runners |-> [att |-> 0, tok |-> 0, own |-> None, retries |-> 0]]
    /\ claimedAt = [r \in Runners |-> 0]
    /\ lastOk = [r \in Runners |-> 0]
    /\ nextTick = [r \in Runners |-> Never]
    /\ hbDue = [r \in Runners |-> Never]
    /\ stepDue = [r \in Runners |-> Never]
    /\ outcome = [r \in Runners |-> "ok"]
    /\ exec = [r \in Runners |-> FALSE]
    /\ terminal = 0
    /\ dbAhead = 0

(* ---------------- claim: pg.rs PgQueue::claim ------------------------- *)
\* WITH next AS (SELECT id ... WHERE state='queued' ... FOR UPDATE SKIP LOCKED)
\* UPDATE ... SET state='running', locked_by=$5, locked_until=clock_timestamp()+visibility,
\* attempts=attempts+1, fence_token=fence_token+1. One statement; with the row lock it is atomic on
\* the row. `claimed_at = Instant::now()` (`sent`) is taken BEFORE the query is sent; the statement
\* executes d units later (0..MaxDelay: pool wait, network, row locks) and writes the lease end from
\* the database clock at that moment. So the worker's view of the lease (claimed_at, first last_ok)
\* starts d units before the lease written to the row - never after it (audit PR-115).
ClaimAtomic(r) ==
    /\ UseClaimLock
    /\ pc[r] = "idle" /\ q.state = "queued"
    /\ \E d \in 0..MaxDelay :
         /\ d <= now
         /\ q' = [q EXCEPT !.state = "running", !.attempts = q.attempts + 1, !.tok = q.tok + 1,
                           !.owner = Me(r), !.until = LeaseEnd(r, now - d)]
         /\ claimedAt' = [claimedAt EXCEPT ![r] = now - d]
         /\ lastOk' = [lastOk EXCEPT ![r] = now - d]     \* `let mut last_ok = job.claimed_at`
         /\ stepDue' = [stepDue EXCEPT ![r] = now - d + MaxDelay]   \* whole round trip <= MaxDelay
    /\ job' = [job EXCEPT ![r] = [att |-> q.attempts + 1, tok |-> q.tok + 1, own |-> Me(r), retries |-> q.retries]]
    /\ pc' = [pc EXCEPT ![r] = "claimed"]
    /\ UNCHANGED <<now, inc, crashes, nextTick, hbDue, outcome, exec, terminal>>

\* Broken variant: no FOR UPDATE in the CTE. The SELECT sees the committed 'queued' row, the
\* UPDATE then waits for a concurrent claimer's row lock and re-checks only `q.id = next.id`.
ClaimSelect(r) ==
    /\ ~UseClaimLock
    /\ pc[r] = "idle" /\ q.state = "queued"
    /\ pc' = [pc EXCEPT ![r] = "csel"]
    /\ stepDue' = [stepDue EXCEPT ![r] = now + MaxDelay]
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, lastOk, nextTick, hbDue, outcome, exec, terminal>>

ClaimUpdate(r) ==
    /\ pc[r] = "csel"
    /\ q' = [q EXCEPT !.state = "running", !.attempts = q.attempts + 1, !.tok = q.tok + 1,
                      !.owner = Me(r), !.until = LeaseEnd(r, now)]
    /\ job' = [job EXCEPT ![r] = [att |-> q.attempts + 1, tok |-> q.tok + 1, own |-> Me(r), retries |-> q.retries]]
    /\ claimedAt' = [claimedAt EXCEPT ![r] = now]
    /\ lastOk' = [lastOk EXCEPT ![r] = now]
    /\ pc' = [pc EXCEPT ![r] = "claimed"]
    /\ stepDue' = [stepDue EXCEPT ![r] = now + MaxDelay]
    /\ UNCHANGED <<now, inc, crashes, nextTick, hbDue, outcome, exec, terminal>>

\* The claim query returns, the JobRunner is spawned and run_inner takes `let sent = Instant::now()`
\* for mark_started (= this moment = stepDue - MaxDelay while pc = "marking").
ClaimReturn(r) ==
    /\ pc[r] = "claimed"
    /\ pc' = [pc EXCEPT ![r] = "marking"]
    /\ stepDue' = [stepDue EXCEPT ![r] = now + MaxDelay]
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, lastOk, nextTick, hbDue, outcome, exec, terminal>>

\* worker.rs run_inner after the revoke/expiry checks (F2 fix): `timing.valid(last_ok)` checked, then
\* `timeout(budget, mark_started)`: ONE transaction = fenced lease extension (extend_lease, row lock)
\* + PaperlessTask 'started'. Ok -> last_ok = sent, spawn the handler, next_hb = sent + every.
\* The transaction executes up to MaxDelay after `sent` and writes locked_until from the database
\* clock at that moment (LeaseEnd), while last_ok is the earlier send time.
\* Heartbeat::Lost -> not executed, nothing written. (Terminate needs a revoke: not in this model.)
Spawn(r, nt) ==
    /\ exec' = [exec EXCEPT ![r] = TRUE]
    /\ nextTick' = [nextTick EXCEPT ![r] = nt]
    /\ pc' = [pc EXCEPT ![r] = "running"]
    /\ stepDue' = [stepDue EXCEPT ![r] = Never]

NotExecuted(r) ==
    /\ pc' = [pc EXCEPT ![r] = "idle"]
    /\ stepDue' = [stepDue EXCEPT ![r] = Never]
    /\ UNCHANGED <<exec, nextTick>>

MarkStartedOk(r) ==
    LET sent == stepDue[r] - MaxDelay IN        \* set by ClaimReturn
    /\ pc[r] = "marking"
    /\ now - lastOk[r] < Fence                  \* lease provable before start (else MarkStartedLate)
    /\ IF Fenced(r)
       THEN /\ q' = [q EXCEPT !.state = "running", !.owner = job[r].own, !.until = LeaseEnd(r, sent)]
            /\ lastOk' = [lastOk EXCEPT ![r] = sent]
            /\ Spawn(r, sent + HB)
       ELSE /\ UNCHANGED <<q, lastOk>>
            /\ NotExecuted(r)
    /\ UNCHANGED <<now, inc, crashes, job, claimedAt, hbDue, outcome, terminal>>

\* mark_started returns an error at once (no DB effect): the claim's lease still counts, the handler
\* starts, the next heartbeat comes after `retry`; the fence timer stops it if none succeeds.
MarkStartedErr(r) ==
    /\ HbFailFast
    /\ pc[r] = "marking"
    /\ now - lastOk[r] < Fence
    /\ Spawn(r, now + HbRetry)
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, lastOk, hbDue, outcome, terminal>>

\* Lease no longer provable before start (`!timing.valid(..)` or the mark_started timeout): return.
MarkStartedLate(r) ==
    /\ pc[r] = "marking"
    /\ now - lastOk[r] >= Fence
    /\ NotExecuted(r)
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, lastOk, hbDue, outcome, terminal>>

(* ---------------- the select loop of run_inner ------------------------ *)
\* `r = &mut handle` (also covers the deadline arm: TimeLimit -> fail).
HandlerDone(r) ==
    /\ pc[r] = "running"
    /\ \E o \in {"ok", "fail"} \cup (IF job[r].retries < MaxRetries THEN {"retry"} ELSE {}):
          outcome' = [outcome EXCEPT ![r] = o]
    /\ exec' = [exec EXCEPT ![r] = FALSE]
    /\ pc' = [pc EXCEPT ![r] = "finish"]
    /\ stepDue' = [stepDue EXCEPT ![r] = now + MaxDelay]
    /\ nextTick' = [nextTick EXCEPT ![r] = Never]
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, lastOk, hbDue, terminal>>

Abort(r) ==   \* handle.abort(); Outcome::Lost -> nothing written
    /\ exec' = [exec EXCEPT ![r] = FALSE]
    /\ pc' = [pc EXCEPT ![r] = "idle"]
    /\ nextTick' = [nextTick EXCEPT ![r] = Never]
    /\ hbDue' = [hbDue EXCEPT ![r] = Never]

\* After every heartbeat attempt: `if !timing.valid(last_ok, now) { abort; Lost }`; next_hb =
\* sent + every after a success, now + retry after a failure / timeout.
AfterHeartbeat(r, ok) ==
    LET lo == IF ok THEN now ELSE lastOk[r] IN
    /\ lastOk' = [lastOk EXCEPT ![r] = lo]
    /\ IF UseSelfFence /\ now - lo >= Fence
       THEN Abort(r)
       ELSE /\ nextTick' = [nextTick EXCEPT ![r] = now + (IF ok THEN HB ELSE HbRetry)]
            /\ hbDue' = [hbDue EXCEPT ![r] = Never]
            /\ pc' = [pc EXCEPT ![r] = "running"]
            /\ UNCHANGED exec

\* Self-fence timer arm (F1 fix): `sleep_until(last_ok + fence)` -> abort, Outcome::Lost. Fires
\* independently of heartbeat attempts (while a heartbeat hangs, its timeout(budget) ends at the
\* same deadline -> HbTimeout).
SelfFenceTimer(r) ==
    /\ UseSelfFence /\ UseFenceTimer
    /\ pc[r] = "running" /\ now >= lastOk[r] + Fence
    /\ Abort(r)
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, lastOk, stepDue, outcome, terminal>>

\* `sleep_until(next_hb)` arm with the DB reachable: heartbeat UPDATE (fenced) returns at once
\* (send time = execution time: the tight case - a slower successful heartbeat writes a LATER
\* database lease end while last_ok stays the send time).
\* Ok -> last_ok = sent, locked_until = clock_timestamp() + visibility; no row -> Heartbeat::Lost -> abort.
HbReachable(r) ==
    /\ pc[r] = "running" /\ now >= nextTick[r]
    /\ now - lastOk[r] < Fence                    \* budget > 0, else timeout(0) (see HbNoBudget)
    /\ IF Fenced(r) \/ ~UseHbFence
       THEN /\ q' = [q EXCEPT !.state = "running", !.owner = job[r].own, !.until = LeaseEnd(r, now)]
            /\ AfterHeartbeat(r, TRUE)
       ELSE /\ UNCHANGED q
            /\ Abort(r) /\ UNCHANGED lastOk
    /\ UNCHANGED <<now, inc, crashes, job, claimedAt, stepDue, outcome, terminal>>

\* Heartbeat returns an error at once (Ok(Err(e)) -> warn), no DB effect.
HbError(r) ==
    /\ HbFailFast
    /\ pc[r] = "running" /\ now >= nextTick[r]
    /\ now - lastOk[r] < Fence
    /\ AfterHeartbeat(r, FALSE)
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, stepDue, outcome, terminal>>

\* Budget = lease - last_ok.elapsed() is zero: timeout(0) fires, then the check aborts.
HbNoBudget(r) ==
    /\ pc[r] = "running" /\ now >= nextTick[r]
    /\ now - lastOk[r] >= Fence
    /\ AfterHeartbeat(r, FALSE)
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, stepDue, outcome, terminal>>

\* Heartbeat hangs (DB unreachable, row lock held by someone, ...); the select loop is blocked
\* until timeout(budget) fires.
HbStartHang(r) ==
    /\ HbHang
    /\ pc[r] = "running" /\ now >= nextTick[r]
    /\ now - lastOk[r] < Fence
    /\ pc' = [pc EXCEPT ![r] = "hb"]
    /\ hbDue' = [hbDue EXCEPT ![r] = lastOk[r] + Fence]
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, lastOk, nextTick, stepDue, outcome, exec, terminal>>

\* The hanging UPDATE may still reach the DB and commit (the worker sees only the timeout); it
\* writes the lease end from the database clock at the moment it executes.
HbLateApply(r) ==
    /\ pc[r] = "hb"
    /\ Fenced(r) \/ ~UseHbFence
    /\ q' = [q EXCEPT !.state = "running", !.owner = job[r].own, !.until = LeaseEnd(r, now)]
    /\ UNCHANGED <<now, inc, crashes, pc, job, claimedAt, lastOk, nextTick, hbDue, stepDue, outcome, exec, terminal>>

HbTimeout(r) ==
    /\ pc[r] = "hb" /\ now >= hbDue[r]
    /\ AfterHeartbeat(r, FALSE)
    /\ UNCHANGED <<now, q, inc, crashes, job, claimedAt, stepDue, outcome, terminal>>

(* ---------------- finishing: complete / fail / retry (pg.rs) ---------- *)
Finish(r) ==
    /\ pc[r] = "finish"
    /\ IF Fenced(r)
       THEN CASE outcome[r] = "ok" ->
                   q' = [q EXCEPT !.state = "done", !.owner = None] /\ terminal' = terminal + 1
              [] outcome[r] = "fail" ->
                   q' = [q EXCEPT !.state = "failed", !.owner = None] /\ terminal' = terminal + 1
              [] OTHER ->   \* retry: state queued, retries+1, attempts = 0, fence_token+1
                   q' = [q EXCEPT !.state = "queued", !.retries = q.retries + 1, !.attempts = 0,
                                  !.tok = q.tok + 1, !.owner = None]
                   /\ UNCHANGED terminal
       ELSE UNCHANGED <<q, terminal>>
    /\ pc' = [pc EXCEPT ![r] = "idle"]
    /\ stepDue' = [stepDue EXCEPT ![r] = Never]
    /\ UNCHANGED <<now, inc, crashes, job, claimedAt, lastOk, nextTick, hbDue, outcome, exec>>

(* ---------------- reaper: pg.rs PgQueue::reap_expired_leases ---------- *)
\* Runs in every worker loop every visibility/2 with an arbitrary phase -> may run at any time.
\* `locked_until < clock_timestamp()`: judged on the database clock, the one that wrote it (old
\* code: the reaping host's own Utc::now()). The requeue's `eta = $1` (host clock) is not modelled.
Reap(r) ==
    /\ pc[r] /= "dead"
    /\ q.state = "running" /\ q.until < LeaseClock(r)
    /\ IF q.attempts < MaxDeliveries
       THEN q' = [q EXCEPT !.state = "queued", !.owner = None] /\ UNCHANGED terminal
       ELSE q' = [q EXCEPT !.state = "failed", !.owner = None] /\ terminal' = terminal + 1
    /\ UNCHANGED <<now, inc, crashes, pc, job, claimedAt, lastOk, nextTick, hbDue, stepDue, outcome, exec>>

(* ---------------- process crash and restart --------------------------- *)
Crash(r) ==
    /\ pc[r] /= "dead" /\ crashes < MaxCrashes
    /\ crashes' = crashes + 1
    /\ pc' = [pc EXCEPT ![r] = "dead"]
    /\ exec' = [exec EXCEPT ![r] = FALSE]     \* the whole process is gone
    /\ nextTick' = [nextTick EXCEPT ![r] = Never]
    /\ hbDue' = [hbDue EXCEPT ![r] = Never]
    /\ stepDue' = [stepDue EXCEPT ![r] = Never]
    /\ UNCHANGED <<now, q, inc, job, claimedAt, lastOk, outcome, terminal>>

Restart(r) ==
    /\ pc[r] = "dead"
    /\ pc' = [pc EXCEPT ![r] = "idle"]
    /\ inc' = [inc EXCEPT ![r] = inc[r] + 1]
    /\ UNCHANGED <<now, q, crashes, job, claimedAt, lastOk, nextTick, hbDue, stepDue, outcome, exec, terminal>>

(* ---------------- time ------------------------------------------------ *)
\* Time may pass only if no runner has a step that is due now: timers fire on time, and a DB
\* round trip returns within MaxDelay (the bounded-delay assumption; a paused process breaks it).
Urgent(r) ==
    CASE pc[r] \in {"csel", "claimed", "marking", "finish"} -> stepDue[r]
      [] pc[r] = "running" -> IF UseSelfFence /\ UseFenceTimer /\ lastOk[r] + Fence < nextTick[r]
                              THEN lastOk[r] + Fence ELSE nextTick[r]
      [] pc[r] = "hb"      -> hbDue[r]
      [] OTHER             -> Never

\* Pruning (no behaviour lost): when no lease is outstanding and no runner is between steps,
\* letting time pass changes nothing that any action looks at.
Tick ==
    /\ now < MaxTime
    /\ q.state = "running" \/ \E r \in Runners : pc[r] \notin {"idle", "dead"}
    /\ \A r \in Runners : Urgent(r) > now
    /\ now' = now + 1
    /\ UNCHANGED <<q, inc, crashes, pc, job, claimedAt, lastOk, nextTick, hbDue, stepDue, outcome, exec, terminal>>

\* The database server's clock is stepped forward by one unit (several steps at one moment = a
\* bigger jump), at most DbJump in total. Every outstanding lease then ends that much earlier in
\* real time; no worker notices. Pruning: only while a lease is outstanding (otherwise the next
\* lease is written with the new clock and nothing differs). A step BACK only makes leases last
\* longer (slower takeover, not modelled).
DbClockJump ==
    /\ UseDbClock /\ dbAhead < DbJump
    /\ q.state = "running"
    /\ dbAhead' = dbAhead + 1
    /\ UNCHANGED <<now, q, inc, crashes, pc, job, claimedAt, lastOk, nextTick, hbDue, stepDue, outcome, exec, terminal>>

Next ==
    \/ DbClockJump
    \/ /\ UNCHANGED dbAhead
       /\ \/ Tick
          \/ \E r \in Runners :
               \/ ClaimAtomic(r) \/ ClaimSelect(r) \/ ClaimUpdate(r) \/ ClaimReturn(r)
               \/ MarkStartedOk(r) \/ MarkStartedErr(r) \/ MarkStartedLate(r) \/ HandlerDone(r) \/ SelfFenceTimer(r)
               \/ HbReachable(r) \/ HbError(r) \/ HbNoBudget(r) \/ HbStartHang(r) \/ HbLateApply(r) \/ HbTimeout(r)
               \/ Finish(r) \/ Reap(r) \/ Crash(r) \/ Restart(r)

Spec == Init /\ [][Next]_vars

(* ---------------- properties ----------------------------------------- *)
\* P1: never two runners executing the task's handler at the same time.
ExclusiveExecution == Cardinality({r \in Runners : exec[r]}) <= 1

\* Terminal state (and with it callbacks, chord accounting, PaperlessTask result) written once.
TerminalOnce == terminal <= 1

TypeOK ==
    /\ now \in 0..MaxTime
    /\ q.state \in {"queued", "running"} \cup Terminal
    /\ pc \in [Runners -> {"idle", "csel", "claimed", "marking", "running", "hb", "finish", "dead"}]
    /\ exec \in [Runners -> BOOLEAN]
    /\ dbAhead \in 0..DbJump
=============================================================================
