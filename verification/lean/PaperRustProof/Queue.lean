/-
  pl-queue: sequential rules of the PostgreSQL task queue.

  Rust code modelled (crates/pl-queue/src):
  * backoff.rs   `Backoff::new`, `Backoff::fail`
  * registry.rs  `RetryPolicy::countdown`, `RetryPolicy::exhausted`; worker.rs `JobRunner::handle_error`
  * pg.rs        `claim`, `reap_expired_leases`, `release`, `retry`, `extend_lease` (attempt counting),
                 `enqueue_member`/`retry` (eta/expires arithmetic), `group_part_done` (chord counting),
                 `purge_finished` + `PURGE_FINISHED_SQL`, `complete`/`fail_in`/`revoke_job`/`revoke_impl`/
                 `mark_started` together with paperless_task.rs `mark_*` (status table), `status_impl`
  * worker.rs    `LeaseTiming::new`, `fence_at`, `valid`, `budget`; config.rs `positive_f64`/`from_env`
  * cron.rs      `Crontab::next_local_after`, `next_after`, `is_due`, `resolve_local`
  * beat.rs      `email_offset`, the mail minute list in `parse_beat_schedule`

  Concurrency (claim races, fencing, reaper races, beat reservation) is model-checked in TLA+
  (`verification/task-queue`) and is NOT repeated here. Everything below is one step after another.

  Modelling assumptions:
  * Durations are natural numbers of milliseconds (backoff, lease) or seconds (retry countdown).
    `Duration::saturating_mul` never overflows in the model; the code saturates far above any `max`.
  * `f64` lease arithmetic (`v * 0.8`, `v / 3`, `v / 15`) is integer arithmetic on milliseconds with
    floor division; the visibility timeout is a whole number of milliseconds.
  * Cron sets (`BTreeSet<u32>`) are predicates `Nat -> Bool`; `BTreeSet::range(a..)` over a field with
    values below `b` is "ascending from `a` up to `b - 1`". A date is a day number, `matches_date` a
    predicate on it; `date.succ_opt()` is `+ 1`. Calendar rules (month lengths, weekdays) are taken from
    chrono and not modelled.
  * Local time <-> UTC (`with_timezone`, `resolve_local`, chrono-tz) is abstract: any functions. The
    finding uses one concrete zone with a repeated hour (clock set back by 60 minutes).
  * SQL rows are records, tables are lists, a statement is a function on them.
  * The random jitter draw of `countdown` is an arbitrary natural number reduced into the range.
-/

namespace PaperRustProof.Queue

/-! ## 1. Backoff of the background loops (backoff.rs) -/

/-- `Backoff::fail`: `initial.saturating_mul(1 << min(failures - 1, 20)).min(max)`; `f` = failures after
the increment (so `f ≥ 1`). -/
def delay (init mx f : Nat) : Nat := min (init * 2 ^ (min (f - 1) 20)) mx

/-- `Backoff::new` before the fix: `initial.max(1 ms)`, but `max.max(initial)` with the unclamped `initial`. -/
def newOld (init mx : Nat) : Nat × Nat := (max init 1, max mx init)

/-- `Backoff::new` after the fix: `max` is raised to the clamped `initial`. -/
def newFixed (init mx : Nat) : Nat × Nat := (max init 1, max mx (max init 1))

theorem delay_le_max (init mx f : Nat) : delay init mx f ≤ mx := Nat.min_le_right _ _

theorem delay_ge_init (init mx f : Nat) (h : init ≤ mx) : init ≤ delay init mx f :=
  Nat.le_min.mpr ⟨Nat.le_mul_of_pos_right _ (Nat.pow_pos (by decide)), h⟩

/-- **Backoff never shrinks while failures go on.** -/
theorem delay_mono (init mx f g : Nat) (h : f ≤ g) : delay init mx f ≤ delay init mx g := by
  have hx : min (f - 1) 20 ≤ min (g - 1) 20 := by omega
  have hp : init * 2 ^ (min (f - 1) 20) ≤ init * 2 ^ (min (g - 1) 20) :=
    Nat.mul_le_mul_left init (Nat.pow_le_pow_right (by decide) hx)
  exact Nat.le_min.mpr ⟨Nat.le_trans (Nat.min_le_left _ _) hp, Nat.min_le_right _ _⟩

/-- **Main (fixed `new`):** whatever `initial`/`max` a caller passes, every wait is at least 1 ms and at
most the effective maximum: a failing loop can never spin without a pause. -/
theorem backoff_bounds (init mx f : Nat) :
    1 ≤ delay (newFixed init mx).1 (newFixed init mx).2 f ∧
    delay (newFixed init mx).1 (newFixed init mx).2 f ≤ max mx (max init 1) := by
  refine ⟨?_, delay_le_max _ _ _⟩
  have h := delay_ge_init (max init 1) (max mx (max init 1)) f (Nat.le_max_right _ _)
  have : 1 ≤ max init 1 := Nat.le_max_right _ _
  exact Nat.le_trans this h

/-- The default backoff (0.5 s, 30 s): 0.5, 1, 2, 4, 8, 16, 30, 30, 30 s. -/
theorem default_steps :
    (List.range 9).map (fun i => delay 500 30000 (i + 1)) = [500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000] := by
  decide

/-! ## 2. Task retries (registry.rs `RetryPolicy`, worker.rs `handle_error`) -/

structure Policy where
  maxRetries : Option Nat
  factor : Nat
  bmax : Nat
  jitter : Bool

def u64max : Nat := 2 ^ 64 - 1

/-- `1u64.checked_shl(retries).unwrap_or(u64::MAX)`. -/
def pow2sat (r : Nat) : Nat := if r < 64 then 2 ^ r else u64max

/-- `u64::saturating_mul`. -/
def satMul (a b : Nat) : Nat := min (a * b) u64max

/-- `backoff_max.min(backoff_factor.saturating_mul(pow))`. -/
def base (p : Policy) (r : Nat) : Nat := min p.bmax (satMul p.factor (pow2sat r))

/-- `RetryPolicy::countdown`; `j` is the random draw (`gen_range(0..=countdown)`). -/
def countdown (p : Policy) (r j : Nat) : Nat :=
  if p.factor = 0 then 180 else if p.jitter then j % (base p r + 1) else base p r

/-- `RetryPolicy::exhausted`: `max_retries.is_some_and(|m| retries_so_far + 1 > m)`. -/
def exhausted (p : Policy) (r : Nat) : Bool :=
  match p.maxRetries with
  | some m => decide (r + 1 > m)
  | none => false

/-- **Countdown bound:** with backoff the wait is at most `retry_backoff_max`, without it exactly 180 s,
for every retry number and every random draw (no overflow for huge retry numbers). -/
theorem countdown_le (p : Policy) (r j : Nat) : countdown p r j ≤ max 180 p.bmax := by
  unfold countdown
  split
  · exact Nat.le_max_left _ _
  · have hb : base p r ≤ p.bmax := Nat.min_le_left _ _
    split
    · have : j % (base p r + 1) < base p r + 1 := Nat.mod_lt _ (Nat.succ_pos _)
      have : p.bmax ≤ max 180 p.bmax := Nat.le_max_right _ _
      omega
    · exact Nat.le_trans hb (Nat.le_max_right _ _)

theorem pow2sat_mono (r s : Nat) (h : r ≤ s) : pow2sat r ≤ pow2sat s := by
  unfold pow2sat
  by_cases hs : s < 64
  · rw [ite_eq_left hs, ite_eq_left (by omega)]; exact Nat.pow_le_pow_right (by decide) h
  · rw [ite_eq_right hs]
    by_cases hr : r < 64
    · rw [ite_eq_left hr]
      have h1 : 2 ^ r ≤ 2 ^ 63 := Nat.pow_le_pow_right (by decide) (by omega)
      have h2 : 2 ^ 63 ≤ u64max := by decide
      exact Nat.le_trans h1 h2
    · rw [ite_eq_right hr]; exact Nat.le_refl _

/-- **Without jitter the wait never gets shorter from one retry to the next.** -/
theorem base_mono (p : Policy) (r s : Nat) (h : r ≤ s) : base p r ≤ base p s := by
  have h1 : p.factor * pow2sat r ≤ p.factor * pow2sat s := Nat.mul_le_mul_left _ (pow2sat_mono r s h)
  have h2 : satMul p.factor (pow2sat r) ≤ satMul p.factor (pow2sat s) :=
    Nat.le_min.mpr ⟨Nat.le_trans (Nat.min_le_left _ _) h1, Nat.min_le_right _ _⟩
  exact Nat.le_min.mpr ⟨Nat.min_le_left _ _, Nat.le_trans (Nat.min_le_right _ _) h2⟩

/-- `INDEX_RETRY` (factor 60, max 600, 5 retries) without jitter: 60, 120, 240, 480, 600 s. -/
theorem index_retry_steps :
    (List.range 5).map (fun r => countdown ⟨some 5, 60, 600, false⟩ r 0) = [60, 120, 240, 480, 600] := by
  decide

/-- Retry counter of a task whose handler fails `n` times in a row with a retryable error:
`handle_error` retries (`retries + 1`) unless the policy is exhausted, then the task fails for good. -/
def afterFailures (p : Policy) : Nat → Nat → Nat
  | 0, r => r
  | n + 1, r => if exhausted p r then r else afterFailures p n (r + 1)

/-- **Retry counting:** the retry counter never passes `max_retries`. -/
theorem retries_le_max (p : Policy) (m : Nat) (hm : p.maxRetries = some m) :
    ∀ (n r : Nat), r ≤ m → afterFailures p n r ≤ m
  | 0, _, h => h
  | n + 1, r, h => by
    unfold afterFailures
    by_cases he : exhausted p r = true
    · rw [ite_eq_left he]; exact h
    · rw [ite_eq_right he]
      apply retries_le_max p m hm n (r + 1)
      simp only [exhausted, hm, decide_eq_true_eq] at he
      omega

/-- **Exactly `max_retries` retries:** after `max_retries + 1` failures in a row the counter stands at
`max_retries` and the policy is exhausted (the task is executed `max_retries + 1` times, then fails). -/
theorem gives_up_after_max (p : Policy) (m : Nat) (hm : p.maxRetries = some m) :
    ∀ (k r : Nat), r + k = m → afterFailures p (k + 1) r = m ∧ exhausted p m = true
  | 0, r, h => by
    have he : exhausted p r = true := by simp only [exhausted, hm, decide_eq_true_eq]; omega
    have hr : r = m := by omega
    subst hr
    exact ⟨by simp [afterFailures, he], he⟩
  | k + 1, r, h => by
    have he : ¬ exhausted p r = true := by simp only [exhausted, hm, decide_eq_true_eq]; omega
    have ih := gives_up_after_max p m hm k (r + 1) (by omega)
    refine ⟨?_, ih.2⟩
    show (if exhausted p r = true then r else afterFailures p (k + 1) (r + 1)) = m
    rw [ite_eq_right he]; exact ih.1

/-! ## 3. Delivery counting (pg.rs `claim`, `reap_expired_leases`, `release`, `retry`, `extend_lease`) -/

inductive QState | queued | running | done | failed | revoked
deriving DecidableEq

structure Row where
  st : QState
  attempts : Nat
  retries : Nat

inductive Op | claim | reap | release | retry | takeBack | complete | fail | revoke

/-- One statement on one row; a statement whose `WHERE` does not match leaves the row alone.
`mx` = `max_deliveries` (`PgQueue::new`: at least 1). -/
def step (mx : Nat) (r : Row) : Op → Row
  | .claim => if r.st = .queued then { r with st := .running, attempts := r.attempts + 1 } else r
  | .reap =>
    if r.st = .running then (if r.attempts < mx then { r with st := .queued } else { r with st := .failed }) else r
  | .release => if r.st = .running then { r with st := .queued, attempts := r.attempts - 1 } else r
  | .retry => if r.st = .running then { r with st := .queued, attempts := 0, retries := r.retries + 1 } else r
  | .takeBack => if r.st = .queued then { r with st := .running } else r
  | .complete => if r.st = .running then { r with st := .done } else r
  | .fail => if r.st = .running then { r with st := .failed } else r
  | .revoke => if r.st = .queued ∨ r.st = .running then { r with st := .revoked } else r

def run (mx : Nat) : Row → List Op → Row
  | r, [] => r
  | r, o :: os => run mx (step mx r o) os

def fresh : Row := ⟨.queued, 0, 0⟩

/-- A waiting task has deliveries left; a running one was delivered at most `max_deliveries` times. -/
def DeliveryInv (mx : Nat) (r : Row) : Prop :=
  (r.st = .queued → r.attempts < mx) ∧ (r.st = .running → r.attempts ≤ mx)

theorem step_inv (mx : Nat) (hmx : 1 ≤ mx) (r : Row) (o : Op) (h : DeliveryInv mx r) :
    DeliveryInv mx (step mx r o) := by
  obtain ⟨h1, h2⟩ := h
  cases o <;> simp only [step] <;> (repeat' split) <;>
    first
    | exact ⟨h1, h2⟩
    | (constructor <;> intro hs <;> simp_all <;> omega)

/-- **MAX_DELIVERIES:** in every history of one task (claims, lost workers, releases on shutdown,
retries, heartbeats that take a reaped row back) the delivery counter of the current attempt never
exceeds `max_deliveries`. -/
theorem deliveries_bounded (mx : Nat) (hmx : 1 ≤ mx) (ops : List Op) :
    DeliveryInv mx (run mx fresh ops) := by
  have : ∀ (ops : List Op) (r : Row), DeliveryInv mx r → DeliveryInv mx (run mx r ops) := by
    intro ops
    induction ops with
    | nil => intro r h; exact h
    | cons o os ih => intro r h; exact ih _ (step_inv mx hmx r o h)
  exact this ops fresh ⟨fun _ => hmx, fun h => by simp [fresh] at h⟩

/-- A worker takes the task and dies; the reaper runs. -/
def crash (mx : Nat) (r : Row) : Row := step mx (step mx r .claim) .reap

def crashes (mx : Nat) : Nat → Row → Row
  | 0, r => r
  | k + 1, r => crashes mx k (crash mx r)

theorem crashes_queued (mx : Nat) : ∀ (k a : Nat), a + k < mx →
    crashes mx k ⟨.queued, a, 0⟩ = ⟨.queued, a + k, 0⟩
  | 0, _, _ => rfl
  | k + 1, a, h => by
    have hc : crash mx ⟨.queued, a, 0⟩ = ⟨.queued, a + 1, 0⟩ := by
      simp [crash, step]; omega
    show crashes mx k (crash mx ⟨.queued, a, 0⟩) = _
    rw [hc, crashes_queued mx k (a + 1) (by omega)]
    congr 1; omega

/-- **Exactly `max_deliveries` deliveries:** a task whose worker dies every time is handed out again
`max_deliveries - 1` times and fails (`WorkerLostError`) when the worker of delivery number
`max_deliveries` is lost; it is neither dropped earlier nor delivered once more. -/
theorem lost_worker_fails_at_max (mx : Nat) (hmx : 1 ≤ mx) :
    (∀ k, k < mx → (crashes mx k fresh).st = .queued ∧ (crashes mx k fresh).attempts = k) ∧
    (crashes mx mx fresh).st = .failed ∧ (crashes mx mx fresh).attempts = mx := by
  constructor
  · intro k hk
    have := crashes_queued mx k 0 (by omega)
    rw [show fresh = ⟨.queued, 0, 0⟩ from rfl, this]
    exact ⟨rfl, by simp⟩
  · have hsplit : ∀ (k : Nat) (r : Row), crashes mx (k + 1) r = crash mx (crashes mx k r) := by
      intro k
      induction k with
      | zero => intro r; rfl
      | succ k ih => intro r; show crashes mx (k + 1) (crash mx r) = _; rw [ih]; rfl
    obtain ⟨n, rfl⟩ : ∃ n, mx = n + 1 := ⟨mx - 1, by omega⟩
    rw [hsplit, show fresh = ⟨.queued, 0, 0⟩ from rfl, crashes_queued (n + 1) n 0 (by omega)]
    simp [crash, step]

/-! ## 4. `eta` and `expires` (pg.rs `enqueue_member`, `retry`) -/

/-- `now + Duration::microseconds(d)` on chrono's bounded calendar: `None` is the panic
"`DateTime + TimeDelta` overflowed". `top` = the largest representable instant. -/
def addChecked (top now d : Nat) : Option Nat := if now + d ≤ top then some (now + d) else none

/-- Fixed code: `now.checked_add_signed(d).unwrap_or(DateTime::<Utc>::MAX_UTC)`. -/
def addSat (top now d : Nat) : Nat := (addChecked top now d).getD top

/-- **Fixed:** every countdown/expiry gives an instant, never earlier than now, and it is the exact sum
whenever that is representable. -/
theorem addSat_spec (top now d : Nat) (h : now ≤ top) :
    now ≤ addSat top now d ∧ addSat top now d ≤ top ∧ (now + d ≤ top → addSat top now d = now + d) := by
  unfold addSat addChecked
  by_cases hd : now + d ≤ top
  · rw [ite_eq_left hd]; simp; omega
  · rw [ite_eq_right hd]; simp; omega

/-! ## 5. Lease timing (worker.rs `LeaseTiming`, config.rs) -/

/-- `LeaseTiming::new(v)`, `v` in ms: `fence = max(0.8 v, 80 ms)`. -/
def fence (v : Nat) : Nat := max (v * 4 / 5) 80
/-- `every = max(v / 3, 100 ms)`. -/
def every (v : Nat) : Nat := max (v / 3) 100
/-- `retry = max(v / 15, 50 ms)`. -/
def hbRetry (v : Nat) : Nat := max (v / 15) 50

/-- config.rs after the fix: `PAPERRUST_QUEUE_VISIBILITY_TIMEOUT` below 1 s is rejected at startup. -/
def visibilityAccepted (v : Nat) : Bool := decide (1000 ≤ v ∧ v ≤ 31536000000)

/-- `LeaseTiming::valid(last_ok, now)`: `now < last_ok + fence`. -/
def leaseValid (v lastOk now : Nat) : Bool := decide (now < lastOk + fence v)
/-- `LeaseTiming::budget`: `fence_at.saturating_duration_since(now)`. -/
def budget (v lastOk now : Nat) : Nat := lastOk + fence v - now

/-- **Lease margin (fixed config):** for every accepted visibility timeout the runner stops itself at
80 % of the lease at the latest, so at least 20 % of the lease remain for clock differences. -/
theorem fence_margin (v : Nat) (h : visibilityAccepted v = true) :
    5 * fence v ≤ 4 * v ∧ fence v + v / 5 ≤ v := by
  simp only [visibilityAccepted, decide_eq_true_eq] at h
  unfold fence; omega

/-- **Heartbeats fit:** the regular heartbeat comes twice before the self-fence, and after a failed
first heartbeat six more attempts fit (at the default 60 s: 20, 24, ..., 44 s; fence at 48 s). -/
theorem heartbeats_fit (v : Nat) (h : visibilityAccepted v = true) :
    2 * every v ≤ fence v ∧ every v + 6 * hbRetry v ≤ fence v ∧ 0 < hbRetry v := by
  simp only [visibilityAccepted, decide_eq_true_eq] at h
  unfold fence every hbRetry; omega

/-- **A lease write never outlives the fence:** a heartbeat started while the lease is provable gets a
positive time budget and returns (or is timed out) at the fence deadline at the latest; when the lease
is no longer provable the budget is zero. -/
theorem budget_spec (v lastOk now : Nat) :
    now + budget v lastOk now ≤ max now (lastOk + fence v) ∧
    (leaseValid v lastOk now = true → 0 < budget v lastOk now) ∧
    (leaseValid v lastOk now = false → budget v lastOk now = 0) := by
  simp only [leaseValid, budget, decide_eq_true_eq, decide_eq_false_iff_not]
  omega

/-- **Runner inside the lease:** the database lease ends `v` after a lease write was sent or later
(`dbEnd`); while the runner may execute (`valid`), at least 20 % of the lease are left. -/
theorem runs_only_inside_lease (v lastOk now dbEnd : Nat) (h : visibilityAccepted v = true)
    (hdb : lastOk + v ≤ dbEnd) (hv : leaseValid v lastOk now = true) : now + v / 5 < dbEnd := by
  have := (fence_margin v h).2
  simp only [leaseValid, decide_eq_true_eq] at hv
  omega

/-! ## 6. Cron: next run inside one day (cron.rs `next_local_after`, inner loops) -/

/-- First `x` in `[lo, lo + n)` with `p x` (`BTreeSet::range(lo..).next()` for a set below `lo + n`). -/
def firstFrom (p : Nat → Bool) : Nat → Nat → Option Nat
  | _, 0 => none
  | lo, n + 1 => if p lo then some lo else firstFrom p (lo + 1) n

theorem firstFrom_some (p : Nat → Bool) : ∀ (n lo x : Nat), firstFrom p lo n = some x →
    p x = true ∧ lo ≤ x ∧ x < lo + n ∧ ∀ y, lo ≤ y → y < x → p y = false
  | 0, _, _, h => by simp [firstFrom] at h
  | n + 1, lo, x, h => by
    unfold firstFrom at h
    by_cases hp : p lo = true
    · rw [ite_eq_left hp] at h
      have hx : lo = x := by simpa using h
      subst hx
      exact ⟨hp, Nat.le_refl _, by omega, fun y h1 h2 => by omega⟩
    · rw [ite_eq_right hp] at h
      obtain ⟨a, b, c, d⟩ := firstFrom_some p n (lo + 1) x h
      refine ⟨a, by omega, by omega, fun y h1 h2 => ?_⟩
      by_cases hy : y = lo
      · subst hy; simpa using hp
      · exact d y (by omega) h2

theorem firstFrom_none (p : Nat → Bool) : ∀ (n lo : Nat), firstFrom p lo n = none →
    ∀ y, lo ≤ y → y < lo + n → p y = false
  | 0, _, _, _, h1, h2 => by omega
  | n + 1, lo, h, y, h1, h2 => by
    unfold firstFrom at h
    by_cases hp : p lo = true
    · rw [ite_eq_left hp] at h; cases h
    · rw [ite_eq_right hp] at h
      by_cases hy : y = lo
      · subst hy; simpa using hp
      · exact firstFrom_none p n (lo + 1) h y (by omega) (by omega)

/-- Minute to start from in hour `h`: `if h == h0 { m0 } else { 0 }`. -/
def mstart (h0 m0 h : Nat) : Nat := if h = h0 then m0 else 0

/-- `for &h in self.hour.range(h0..) { ... self.minute.range(mstart..).next() ... }`, scanning the
hours `h, h+1, ..., h+n-1`. -/
def hourScan (H M : Nat → Bool) (h0 m0 : Nat) : Nat → Nat → Option (Nat × Nat)
  | _, 0 => none
  | h, n + 1 =>
    if H h then
      match firstFrom M (mstart h0 m0 h) (60 - mstart h0 m0 h) with
      | some m => some (h, m)
      | none => hourScan H M h0 m0 (h + 1) n
    else hourScan H M h0 m0 (h + 1) n

/-- A candidate time of day at or after the start `(h0, m0)` (hours are scanned from `h0` up). -/
def Cand (H M : Nat → Bool) (h0 m0 a b : Nat) : Prop :=
  H a = true ∧ M b = true ∧ b < 60 ∧ (a = h0 → m0 ≤ b)

theorem hourScan_some (H M : Nat → Bool) (h0 m0 : Nat) : ∀ (n h a b : Nat),
    hourScan H M h0 m0 h n = some (a, b) →
    Cand H M h0 m0 a b ∧ h ≤ a ∧ a < h + n ∧
    ∀ a' b', Cand H M h0 m0 a' b' → h ≤ a' → a * 60 + b ≤ a' * 60 + b'
  | 0, _, _, _, hs => by simp [hourScan] at hs
  | n + 1, h, a, b, hs => by
    unfold hourScan at hs
    by_cases hH : H h = true
    · rw [ite_eq_left hH] at hs
      cases hf : firstFrom M (mstart h0 m0 h) (60 - mstart h0 m0 h) with
      | some m =>
        rw [hf] at hs
        have hab : h = a ∧ m = b := by simpa using hs
        obtain ⟨rfl, rfl⟩ := hab
        obtain ⟨f1, f2, f3, f4⟩ := firstFrom_some M _ _ _ hf
        refine ⟨⟨hH, f1, by omega, fun he => by simp [mstart, he] at f2; exact f2⟩, Nat.le_refl _, by omega, ?_⟩
        intro a' b' ⟨c1, c2, c3, c4⟩ hle
        by_cases ha : a' = h
        · subst ha
          by_cases hb : b' < m
          · have hlo : mstart h0 m0 a' ≤ b' := by
              unfold mstart; by_cases he : a' = h0
              · rw [ite_eq_left he]; exact c4 he
              · rw [ite_eq_right he]; exact Nat.zero_le _
            have := f4 b' hlo hb
            rw [c2] at this; cases this
          · omega
        · omega
      | none =>
        rw [hf] at hs
        obtain ⟨i1, i2, i3, i4⟩ := hourScan_some H M h0 m0 n (h + 1) a b hs
        refine ⟨i1, by omega, by omega, ?_⟩
        intro a' b' hc hle
        by_cases ha : a' = h
        · subst ha
          obtain ⟨c1, c2, c3, c4⟩ := hc
          have hlo : mstart h0 m0 a' ≤ b' := by
            unfold mstart; by_cases he : a' = h0
            · rw [ite_eq_left he]; exact c4 he
            · rw [ite_eq_right he]; exact Nat.zero_le _
          have := firstFrom_none M _ _ hf b' hlo (by omega)
          rw [c2] at this; cases this
        · exact i4 a' b' hc (by omega)
    · rw [ite_eq_right hH] at hs
      obtain ⟨i1, i2, i3, i4⟩ := hourScan_some H M h0 m0 n (h + 1) a b hs
      refine ⟨i1, by omega, by omega, ?_⟩
      intro a' b' hc hle
      by_cases ha : a' = h
      · subst ha; exact absurd hc.1 hH
      · exact i4 a' b' hc (by omega)

theorem hourScan_none (H M : Nat → Bool) (h0 m0 : Nat) : ∀ (n h : Nat),
    hourScan H M h0 m0 h n = none → ∀ a' b', Cand H M h0 m0 a' b' → h ≤ a' → a' < h + n → False
  | 0, _, _, _, _, _, h1, h2 => by omega
  | n + 1, h, hs, a', b', hc, h1, h2 => by
    unfold hourScan at hs
    by_cases hH : H h = true
    · rw [ite_eq_left hH] at hs
      cases hf : firstFrom M (mstart h0 m0 h) (60 - mstart h0 m0 h) with
      | some m => rw [hf] at hs; cases hs
      | none =>
        rw [hf] at hs
        by_cases ha : a' = h
        · subst ha
          obtain ⟨c1, c2, c3, c4⟩ := hc
          have hlo : mstart h0 m0 a' ≤ b' := by
            unfold mstart; by_cases he : a' = h0
            · rw [ite_eq_left he]; exact c4 he
            · rw [ite_eq_right he]; exact Nat.zero_le _
          have := firstFrom_none M _ _ hf b' hlo (by omega)
          rw [c2] at this; cases this
        · exact hourScan_none H M h0 m0 n (h + 1) hs a' b' hc (by omega) (by omega)
    · rw [ite_eq_right hH] at hs
      by_cases ha : a' = h
      · subst ha; exact absurd hc.1 hH
      · exact hourScan_none H M h0 m0 n (h + 1) hs a' b' hc (by omega) (by omega)

/-- The search inside one day, starting at `(h0, m0)`. -/
def dayNext (H M : Nat → Bool) (h0 m0 : Nat) : Option (Nat × Nat) := hourScan H M h0 m0 h0 (24 - h0)

/-- A time of day `(a, b)` that matches the hour and minute sets and is not before `(h0, m0)`. -/
def DayMatch (H M : Nat → Bool) (h0 m0 a b : Nat) : Prop :=
  H a = true ∧ M b = true ∧ a < 24 ∧ b < 60 ∧ h0 * 60 + m0 ≤ a * 60 + b

theorem dayMatch_cand {H M : Nat → Bool} {h0 m0 a b : Nat} (h : DayMatch H M h0 m0 a b) (hm0 : m0 < 60) :
    Cand H M h0 m0 a b ∧ h0 ≤ a := by
  obtain ⟨h1, h2, h3, h4, h5⟩ := h
  exact ⟨⟨h1, h2, h4, fun he => by subst he; omega⟩, by omega⟩

/-- **Next run inside a day:** the result is a matching time not before the start, and no matching
time lies between the start and it (the earliest one is found, nothing is skipped). -/
theorem dayNext_some (H M : Nat → Bool) (h0 m0 a b : Nat) (hm0 : m0 < 60)
    (h : dayNext H M h0 m0 = some (a, b)) :
    DayMatch H M h0 m0 a b ∧ ∀ a' b', DayMatch H M h0 m0 a' b' → a * 60 + b ≤ a' * 60 + b' := by
  obtain ⟨⟨c1, c2, c3, c4⟩, i2, i3, i4⟩ := hourScan_some H M h0 m0 _ _ a b h
  refine ⟨⟨c1, c2, by omega, c3, ?_⟩, fun a' b' hm => ?_⟩
  · by_cases he : a = h0
    · have := c4 he; subst he; omega
    · have : h0 + 1 ≤ a := by omega
      omega
  · obtain ⟨hc, hle⟩ := dayMatch_cand hm hm0
    exact i4 a' b' hc hle

/-- **No run left today** means exactly that: no matching time at or after the start exists. -/
theorem dayNext_none (H M : Nat → Bool) (h0 m0 : Nat) (hm0 : m0 < 60) (h : dayNext H M h0 m0 = none) :
    ∀ a' b', ¬ DayMatch H M h0 m0 a' b' := by
  intro a' b' hm
  obtain ⟨hc, hle⟩ := dayMatch_cand hm hm0
  exact hourScan_none H M h0 m0 _ _ h a' b' hc hle (by have := hm.2.2.1; omega)

/-! ## 7. Cron: next run over the days (cron.rs `next_local_after`, outer loop) -/

/-- The outer loop over the dates `d, d+1, ..., d+n-1`; `first_day` is `d = d0`. -/
def dayScan (D H M : Nat → Bool) (d0 h0 m0 : Nat) : Nat → Nat → Option (Nat × Nat × Nat)
  | _, 0 => none
  | d, n + 1 =>
    if D d then
      match dayNext H M (if d = d0 then h0 else 0) (if d = d0 then m0 else 0) with
      | some (h, m) => some (d, h, m)
      | none => dayScan D H M d0 h0 m0 (d + 1) n
    else dayScan D H M d0 h0 m0 (d + 1) n

/-- Minutes since day 0. -/
def stamp (d h m : Nat) : Nat := d * 1440 + h * 60 + m

/-- A wall-clock minute that matches all five cron fields. -/
def Matches (D H M : Nat → Bool) (d h m : Nat) : Prop :=
  D d = true ∧ H h = true ∧ M m = true ∧ h < 24 ∧ m < 60

/-- `next_local_after`: `(d0, h0, m0)` is `start` = the minute after `after`; `horizon` = 366 * 60 days. -/
def nextLocal (D H M : Nat → Bool) (d0 h0 m0 horizon : Nat) : Option (Nat × Nat × Nat) :=
  dayScan D H M d0 h0 m0 d0 horizon

theorem dayScan_some (D H M : Nat → Bool) (d0 h0 m0 : Nat) (hh0 : h0 < 24) (hm0 : m0 < 60) :
    ∀ (n d x h m : Nat), d0 ≤ d → dayScan D H M d0 h0 m0 d n = some (x, h, m) →
    Matches D H M x h m ∧ d ≤ x ∧ x < d + n ∧ stamp d0 h0 m0 ≤ stamp x h m ∧
    ∀ x' h' m', Matches D H M x' h' m' → d ≤ x' → stamp d0 h0 m0 ≤ stamp x' h' m' →
      stamp x h m ≤ stamp x' h' m'
  | 0, _, _, _, _, _, hs => by simp [dayScan] at hs
  | n + 1, d, x, h, m, hd, hs => by
    unfold dayScan at hs
    have key : ∀ x' h' m', Matches D H M x' h' m' → x' = d → stamp d0 h0 m0 ≤ stamp x' h' m' →
        DayMatch H M (if d = d0 then h0 else 0) (if d = d0 then m0 else 0) h' m' := by
      intro x' h' m' ⟨q1, q2, q3, q4, q5⟩ hx hst
      subst hx
      refine ⟨q2, q3, q4, q5, ?_⟩
      by_cases he : x' = d0
      · subst he; simp only [ite_true, stamp] at hst ⊢; omega
      · simp [ite_eq_right he]
    have hstart : (if d = d0 then m0 else 0) < 60 := by split <;> omega
    by_cases hD : D d = true
    · rw [ite_eq_left hD] at hs
      cases hf : dayNext H M (if d = d0 then h0 else 0) (if d = d0 then m0 else 0) with
      | some hm =>
        obtain ⟨a, b⟩ := hm
        rw [hf] at hs
        have hx : d = x ∧ a = h ∧ b = m := by simpa using hs
        obtain ⟨rfl, rfl, rfl⟩ := hx
        obtain ⟨⟨g1, g2, g3, g4, g5⟩, gmin⟩ := dayNext_some H M _ _ a b hstart hf
        refine ⟨⟨hD, g1, g2, g3, g4⟩, Nat.le_refl _, by omega, ?_, ?_⟩
        · by_cases he : d = d0
          · subst he; simp only [ite_true] at g5; simp only [stamp]; omega
          · simp only [stamp]; omega
        · intro x' h' m' hmt hle hst
          by_cases hx : x' = d
          · have := gmin h' m' (key x' h' m' hmt hx hst)
            subst hx; simp only [stamp]; omega
          · have := hmt.2.2.2
            simp only [stamp]; omega
      | none =>
        rw [hf] at hs
        obtain ⟨i1, i2, i3, i4, i5⟩ := dayScan_some D H M d0 h0 m0 hh0 hm0 n (d + 1) x h m (by omega) hs
        refine ⟨i1, by omega, by omega, i4, ?_⟩
        intro x' h' m' hmt hle hst
        by_cases hx : x' = d
        · exact absurd (key x' h' m' hmt hx hst) (dayNext_none H M _ _ hstart hf h' m')
        · exact i5 x' h' m' hmt (by omega) hst
    · rw [ite_eq_right hD] at hs
      obtain ⟨i1, i2, i3, i4, i5⟩ := dayScan_some D H M d0 h0 m0 hh0 hm0 n (d + 1) x h m (by omega) hs
      refine ⟨i1, by omega, by omega, i4, ?_⟩
      intro x' h' m' hmt hle hst
      by_cases hx : x' = d
      · subst hx; exact absurd hmt.1 hD
      · exact i5 x' h' m' hmt (by omega) hst

theorem dayScan_none (D H M : Nat → Bool) (d0 h0 m0 : Nat) (hh0 : h0 < 24) (hm0 : m0 < 60) :
    ∀ (n d : Nat), d0 ≤ d → dayScan D H M d0 h0 m0 d n = none →
    ∀ x' h' m', Matches D H M x' h' m' → d ≤ x' → x' < d + n → stamp d0 h0 m0 ≤ stamp x' h' m' → False
  | 0, _, _, _, _, _, _, _, h1, h2, _ => by omega
  | n + 1, d, hd, hs, x', h', m', hmt, h1, h2, hst => by
    unfold dayScan at hs
    have hstart : (if d = d0 then m0 else 0) < 60 := by split <;> omega
    have key : x' = d → DayMatch H M (if d = d0 then h0 else 0) (if d = d0 then m0 else 0) h' m' := by
      intro hx
      obtain ⟨q1, q2, q3, q4, q5⟩ := hmt
      subst hx
      refine ⟨q2, q3, q4, q5, ?_⟩
      by_cases he : x' = d0
      · subst he; simp only [ite_true, stamp] at hst ⊢; omega
      · simp [ite_eq_right he]
    by_cases hD : D d = true
    · rw [ite_eq_left hD] at hs
      cases hf : dayNext H M (if d = d0 then h0 else 0) (if d = d0 then m0 else 0) with
      | some hm => obtain ⟨a, b⟩ := hm; rw [hf] at hs; cases hs
      | none =>
        rw [hf] at hs
        by_cases hx : x' = d
        · exact dayNext_none H M _ _ hstart hf h' m' (key hx)
        · exact dayScan_none D H M d0 h0 m0 hh0 hm0 n (d + 1) (by omega) hs x' h' m' hmt (by omega) (by omega) hst
    · rw [ite_eq_right hD] at hs
      by_cases hx : x' = d
      · subst hx; exact absurd hmt.1 hD
      · exact dayScan_none D H M d0 h0 m0 hh0 hm0 n (d + 1) (by omega) hs x' h' m' hmt (by omega) (by omega) hst

/-- **Next due time (wall clock):** the result matches all cron fields, is not before the minute after
`last_run_at`, and is the earliest such minute: no due time is skipped. -/
theorem nextLocal_some (D H M : Nat → Bool) (d0 h0 m0 horizon x h m : Nat) (hh0 : h0 < 24) (hm0 : m0 < 60)
    (hs : nextLocal D H M d0 h0 m0 horizon = some (x, h, m)) :
    Matches D H M x h m ∧ stamp d0 h0 m0 ≤ stamp x h m ∧
    ∀ x' h' m', Matches D H M x' h' m' → stamp d0 h0 m0 ≤ stamp x' h' m' → stamp x h m ≤ stamp x' h' m' := by
  obtain ⟨i1, _, _, i4, i5⟩ := dayScan_some D H M d0 h0 m0 hh0 hm0 horizon d0 x h m (Nat.le_refl _) hs
  refine ⟨i1, i4, fun x' h' m' hmt hst => i5 x' h' m' hmt ?_ hst⟩
  have := hmt.2.2.2
  simp only [stamp] at hst
  omega

/-- **"Never due"** is only reported when no matching minute exists in the whole search horizon. -/
theorem nextLocal_none (D H M : Nat → Bool) (d0 h0 m0 horizon : Nat) (hh0 : h0 < 24) (hm0 : m0 < 60)
    (hs : nextLocal D H M d0 h0 m0 horizon = none) :
    ∀ x' h' m', Matches D H M x' h' m' → x' < d0 + horizon → stamp d0 h0 m0 ≤ stamp x' h' m' → False := by
  intro x' h' m' hmt hlt hst
  refine dayScan_none D H M d0 h0 m0 hh0 hm0 horizon d0 (Nat.le_refl _) hs x' h' m' hmt ?_ hlt hst
  have := hmt.2.2.2
  simp only [stamp] at hst
  omega

/-! ## 8. Beat: "due?" across a clock change (cron.rs `next_after`, `is_due`; beat.rs `run_due`) -/

/-- `is_due`: due when the next run after `last_run_at` is not after `now`. -/
def isDue (next : Option Nat) (now : Nat) : Bool :=
  match next with
  | some t => decide (t ≤ now)
  | none => false

/-- `next_after` before the fix: local time of `last`, next matching local minute, back to UTC with
`resolve_local` (an ambiguous local time gives the FIRST of its two instants). `nl` = next matching
local minute, `loc` = UTC -> local, `res` = `resolve_local`. -/
def nextAfterOld (nl : Nat → Option Nat) (loc res : Nat → Nat) (last : Nat) : Option Nat :=
  (nl (loc last)).map res

/-- `next_after` after the fix: the earliest instant of the next matching local minute that lies after
`last_run_at`; when both instants of an ambiguous minute are over, the search goes on from that
minute. `cands x` = the instants of local minute `x`, ascending. After `fuel` rounds: an instant
after `last_run_at` in any case. -/
def nextAfterFixed (nl : Nat → Option Nat) (cands : Nat → List Nat) (res : Nat → Nat) (last : Nat) :
    Nat → Nat → Option Nat
  | l, 0 => (nl l).map (fun x => max (res x) (last + 1))
  | l, n + 1 =>
    match nl l with
    | none => none
    | some x =>
      match (cands x).find? (fun t => decide (last < t)) with
      | some t => some t
      | none => nextAfterFixed nl cands res last x n

/-- **Fixed: the next run is always after the last one**, for every time zone rule (no assumption on
the conversion functions at all). -/
theorem nextAfterFixed_gt (nl : Nat → Option Nat) (cands : Nat → List Nat) (res : Nat → Nat) (last : Nat) :
    ∀ (n l t : Nat), nextAfterFixed nl cands res last l n = some t → last < t
  | 0, l, t, h => by
    unfold nextAfterFixed at h
    cases hn : nl l with
    | none => rw [hn] at h; cases h
    | some x =>
      rw [hn] at h
      have : max (res x) (last + 1) = t := by simpa using h
      have := Nat.le_max_right (res x) (last + 1)
      omega
  | n + 1, l, t, h => by
    unfold nextAfterFixed at h
    cases hn : nl l with
    | none => rw [hn] at h; cases h
    | some x =>
      simp only [hn] at h
      cases hf : (cands x).find? (fun t => decide (last < t)) with
      | some u =>
        simp only [hf] at h
        have hu : u = t := by simpa using h
        subst hu
        have := List.find?_some hf
        simpa using this
      | none => simp only [hf] at h; exact nextAfterFixed_gt nl cands res last n x t h

/-- **A recorded run is not due again:** right after `run_due` stored `last_run_at = now`, the entry is
not due at `now` (nor at any instant before its next run), so one tick enqueues it once. -/
theorem not_due_right_after_run (nl : Nat → Option Nat) (cands : Nat → List Nat) (res loc : Nat → Nat)
    (now fuel : Nat) : isDue (nextAfterFixed nl cands res now (loc now) fuel) now = false := by
  cases h : nextAfterFixed nl cands res now (loc now) fuel with
  | none => rfl
  | some t =>
    have := nextAfterFixed_gt nl cands res now fuel (loc now) t h
    simp only [isDue, decide_eq_false_iff_not]
    omega

/-- **No change outside a repeated hour:** when the plain conversion of the next local minute already
lies after `last_run_at` and is the first instant of that minute, the fixed function returns it. -/
theorem nextAfterFixed_same (nl : Nat → Option Nat) (cands : Nat → List Nat) (res : Nat → Nat)
    (last l x n : Nat) (rest : List Nat) (hn : nl l = some x) (hc : cands x = res x :: rest)
    (hgt : last < res x) :
    nextAfterFixed nl cands res last l (n + 1) = nextAfterOld nl (fun _ => l) res last := by
  simp [nextAfterFixed, nextAfterOld, hn, hc, hgt]

/-! ## 9. Mail schedule offset (beat.rs `email_offset`, `parse_beat_schedule`) -/

/-- `digest.iter().fold(0u32, |acc, b| (acc * 256 + b) % 10)`. -/
def emailOffset (bytes : List Nat) : Nat := bytes.foldl (fun acc b => (acc * 256 + b) % 10) 0

/-- `int.from_bytes(digest, "big")`. -/
def bigEndian (bytes : List Nat) : Nat := bytes.foldl (fun acc b => acc * 256 + b) 0

theorem emailOffset_fold : ∀ (bytes : List Nat) (a : Nat),
    bytes.foldl (fun acc b => (acc * 256 + b) % 10) (a % 10) = (bytes.foldl (fun acc b => acc * 256 + b) a) % 10
  | [], _ => rfl
  | b :: bs, a => by
    simp only [List.foldl_cons]
    have h : (a % 10 * 256 + b) % 10 = (a * 256 + b) % 10 := by omega
    rw [h]
    exact emailOffset_fold bs (a * 256 + b)

/-- **The folded remainder is the upstream value** `int.from_bytes(sha256(secret)) % 10`, the running
value stays below 10 (no `u32` overflow), and the six mail minutes `offset, offset+10, ...` are valid. -/
theorem emailOffset_spec (bytes : List Nat) :
    emailOffset bytes = bigEndian bytes % 10 ∧ emailOffset bytes < 10 ∧
    ∀ k, k < 6 → emailOffset bytes + 10 * k < 60 := by
  have h := emailOffset_fold bytes 0
  have h1 : emailOffset bytes = bigEndian bytes % 10 := h
  have h2 : bigEndian bytes % 10 < 10 := Nat.mod_lt _ (by decide)
  exact ⟨h1, by omega, fun k hk => by omega⟩

/-! ## 10. Group / chord counting (pg.rs `group_part_done`) -/

structure Group where
  total : Nat
  completed : Nat
  failed : Nat
  finished : Bool
  /-- how often the chord body was enqueued -/
  bodyRuns : Nat
  /-- how often the `ChordError` errback was enqueued -/
  errRuns : Nat

/-- One finished member (`fail` = failure or revocation). The `UPDATE ... WHERE finished_at IS NULL`
matches no row for a finished group: nothing happens. -/
def partDone (hasBody hasErrback : Bool) (g : Group) (fail : Bool) : Group :=
  if g.finished then g
  else
    let c := g.completed + (if fail then 0 else 1)
    let f := g.failed + (if fail then 1 else 0)
    if c + f < g.total then { g with completed := c, failed := f }
    else
      { g with completed := c, failed := f, finished := true,
               bodyRuns := g.bodyRuns + (if hasBody && f == 0 then 1 else 0),
               errRuns := g.errRuns + (if hasBody && hasErrback && f != 0 then 1 else 0) }

def newGroup (n : Nat) : Group := ⟨n, 0, 0, false, 0, 0⟩

def countFails : List Bool → Nat
  | [] => 0
  | b :: bs => (if b then 1 else 0) + countFails bs

/-- State of an unfinished group after some members: exact counters, nothing enqueued yet. -/
def Open (n : Nat) (g : Group) (seen fails : Nat) : Prop :=
  g.total = n ∧ g.finished = false ∧ g.completed + g.failed = seen ∧ g.failed = fails ∧
  g.bodyRuns = 0 ∧ g.errRuns = 0 ∧ seen < n

theorem chord_fold (hasBody hasErrback : Bool) (n : Nat) : ∀ (l : List Bool) (g : Group) (seen fails : Nat),
    Open n g seen fails → seen + l.length = n →
    (l.foldl (partDone hasBody hasErrback) g).finished = true ∧
    (l.foldl (partDone hasBody hasErrback) g).bodyRuns =
      (if hasBody && (fails + countFails l == 0) then 1 else 0) ∧
    (l.foldl (partDone hasBody hasErrback) g).errRuns =
      (if hasBody && hasErrback && (fails + countFails l != 0) then 1 else 0)
  | [], g, seen, fails, ⟨_, _, _, _, _, _, h7⟩, hl => by simp at hl; omega
  | b :: bs, g, seen, fails, ⟨h1, h2, h3, h4, h5, h6, h7⟩, hl => by
    simp only [List.length_cons] at hl
    simp only [List.foldl_cons]
    by_cases hlast : seen + 1 < n
    · have hopen : Open n (partDone hasBody hasErrback g b) (seen + 1) (fails + (if b then 1 else 0)) := by
        unfold partDone
        rw [ite_eq_right (by simp [h2])]
        cases b <;> simp only [Bool.false_eq_true, ite_false, ite_true] <;>
          (rw [ite_eq_left (by omega)]; exact ⟨h1, h2, by simp; omega, by simp; omega, h5, h6, hlast⟩)
      have ih := chord_fold hasBody hasErrback n bs _ _ _ hopen (by omega)
      have e : fails + countFails (b :: bs) = fails + (if b = true then 1 else 0) + countFails bs := by
        simp only [countFails]; omega
      rw [e]; exact ih
    · have hbs : bs = [] := by
        cases bs with
        | nil => rfl
        | cons _ _ => simp at hl; omega
      subst hbs
      simp only [List.foldl_nil]
      unfold partDone
      rw [ite_eq_right (by simp [h2])]
      cases b <;> simp only [Bool.false_eq_true, ite_false, ite_true] <;>
        (rw [ite_eq_right (by omega)]; simp [h5, h6, h4, countFails])

/-- **Chord:** for a chord of `n ≥ 1` members that each finish once (in any order), the group is
finished after the last one; the body runs exactly once if and only if no member failed, the
`ChordError` errback exactly once if a member failed (and one is set), never both. -/
theorem chord_exactly_once (hasBody hasErrback : Bool) (l : List Bool) (hl : 1 ≤ l.length) :
    let g := l.foldl (partDone hasBody hasErrback) (newGroup l.length)
    g.finished = true ∧
    g.bodyRuns = (if hasBody && (countFails l == 0) then 1 else 0) ∧
    g.errRuns = (if hasBody && hasErrback && (countFails l != 0) then 1 else 0) ∧
    g.bodyRuns + g.errRuns ≤ 1 := by
  have h := chord_fold hasBody hasErrback l.length l (newGroup l.length) 0 0
    ⟨rfl, rfl, rfl, rfl, rfl, rfl, by omega⟩ (by omega)
  simp only [Nat.zero_add] at h
  obtain ⟨h1, h2, h3⟩ := h
  refine ⟨h1, h2, h3, ?_⟩
  rw [h2, h3]
  cases hasBody <;> cases hasErrback <;> cases hc : (countFails l == 0) <;> simp [bne, hc]

/-- **Not before the last member:** while a member is still missing the group is not finished and
neither body nor errback has been enqueued. -/
theorem chord_not_early (hasBody hasErrback : Bool) (n : Nat) : ∀ (l : List Bool) (g : Group) (seen fails : Nat),
    Open n g seen fails → seen + l.length < n →
    (l.foldl (partDone hasBody hasErrback) g).finished = false ∧
    (l.foldl (partDone hasBody hasErrback) g).bodyRuns = 0 ∧
    (l.foldl (partDone hasBody hasErrback) g).errRuns = 0
  | [], _, _, _, ⟨_, h2, _, _, h5, h6, _⟩, _ => ⟨h2, h5, h6⟩
  | b :: bs, g, seen, fails, ⟨h1, h2, h3, h4, h5, h6, h7⟩, hl => by
    simp only [List.length_cons] at hl
    simp only [List.foldl_cons]
    have hopen : Open n (partDone hasBody hasErrback g b) (seen + 1) (fails + (if b then 1 else 0)) := by
      unfold partDone
      rw [ite_eq_right (by simp [h2])]
      cases b <;> simp only [Bool.false_eq_true, ite_false, ite_true] <;>
        (rw [ite_eq_left (by omega)]; exact ⟨h1, h2, by simp; omega, by simp; omega, h5, h6, by omega⟩)
    exact chord_not_early hasBody hasErrback n bs _ _ _ hopen (by omega)

/-- **A finished group is closed:** any further "member finished" call changes nothing, so the body
can never be enqueued a second time. -/
theorem finished_is_closed (hasBody hasErrback : Bool) : ∀ (l : List Bool) (g : Group), g.finished = true →
    l.foldl (partDone hasBody hasErrback) g = g
  | [], _, _ => rfl
  | b :: bs, g, h => by
    have : partDone hasBody hasErrback g b = g := by simp [partDone, h]
    simp only [List.foldl_cons, this]
    exact finished_is_closed hasBody hasErrback bs g h

/-! ## 11. Purge of finished rows (pg.rs `purge_finished`, `PURGE_FINISHED_SQL`) -/

structure QRow where
  terminal : Bool
  finishedAt : Option Nat
  group : Option Nat

structure GRow where
  id : Nat
  finishedAt : Option Nat

/-- `EXISTS (SELECT 1 FROM paperrust_task_group g WHERE g.group_id = q.group_id AND g.finished_at IS NULL)`. -/
def unfinishedGroup (gs : List GRow) (gid : Nat) : Bool :=
  gs.any (fun g => g.id == gid && g.finishedAt.isNone)

/-- `finished_at < $1` (SQL: `NULL < x` is not true). -/
def before (t : Option Nat) (cutoff : Nat) : Bool :=
  match t with
  | some x => decide (x < cutoff)
  | none => false

/-- The `WHERE` of `PURGE_FINISHED_SQL`. -/
def purgeable (gs : List GRow) (cutoff : Nat) (r : QRow) : Bool :=
  r.terminal && before r.finishedAt cutoff &&
    (match r.group with
     | none => true
     | some gid => !unfinishedGroup gs gid)

def purgeRows (gs : List GRow) (cutoff : Nat) (rows : List QRow) : List QRow :=
  rows.filter (fun r => !purgeable gs cutoff r)

/-- `DELETE FROM paperrust_task_group WHERE finished_at < $1`. -/
def purgeGroups (cutoff : Nat) (gs : List GRow) : List GRow := gs.filter (fun g => !before g.finishedAt cutoff)

/-- **Purge keeps what is still needed:** a row survives when it is not finished, or finished at or
after the cutoff, or member of a group that is not finished (the chord body reads all member results
from these rows). An unfinished group row is never deleted. -/
theorem purge_keeps (gs : List GRow) (cutoff : Nat) (rows : List QRow) (r : QRow) (hr : r ∈ rows)
    (h : r.terminal = false ∨ (∃ t, r.finishedAt = some t ∧ cutoff ≤ t) ∨ r.finishedAt = none ∨
         (∃ gid, r.group = some gid ∧ unfinishedGroup gs gid = true)) :
    r ∈ purgeRows gs cutoff rows := by
  refine List.mem_filter.mpr ⟨hr, ?_⟩
  rcases h with h | ⟨t, h, hc⟩ | h | ⟨gid, h, hu⟩
  · simp [purgeable, h]
  · simp [purgeable, before, h, Nat.not_lt.mpr hc]
  · simp [purgeable, before, h]
  · simp [purgeable, h, hu]

theorem purge_keeps_open_groups (cutoff : Nat) (gs : List GRow) (g : GRow) (hg : g ∈ gs)
    (h : g.finishedAt = none) : g ∈ purgeGroups cutoff gs :=
  List.mem_filter.mpr ⟨hg, by simp [before, h]⟩

/-- **Purge removes everything else:** a finished row older than the cutoff whose group (if any) is
finished or gone is deleted, so no result row stays forever. -/
theorem purge_removes (gs : List GRow) (cutoff : Nat) (rows : List QRow) (r : QRow) (t : Nat)
    (h1 : r.terminal = true) (h2 : r.finishedAt = some t) (h3 : t < cutoff)
    (h4 : ∀ gid, r.group = some gid → unfinishedGroup gs gid = false) :
    r ∉ purgeRows gs cutoff rows := by
  intro hm
  have := (List.mem_filter.mp hm).2
  cases hg : r.group with
  | none => simp [purgeable, h1, h2, before, h3, hg] at this
  | some gid => simp [purgeable, h1, h2, before, h3, hg, h4 gid hg] at this

/-- **A deleted group leaves no member behind:** if group ids are unique and every member of a
finished group is finished no later than the group, then a purge that deletes the group deletes all
its members in the same run. -/
theorem purge_group_with_members (gs : List GRow) (cutoff : Nat) (rows : List QRow) (g : GRow) (r : QRow)
    (hg : g ∈ gs) (hdel : g ∉ purgeGroups cutoff gs)
    (huniq : ∀ g' ∈ gs, g'.id = g.id → g' = g)
    (hmem : r.group = some g.id)
    (hdone : ∀ tg, g.finishedAt = some tg → r.terminal = true ∧ ∃ t, r.finishedAt = some t ∧ t ≤ tg) :
    r ∉ purgeRows gs cutoff rows := by
  have hb : before g.finishedAt cutoff = true := by
    by_cases hb : before g.finishedAt cutoff = true
    · exact hb
    · exact absurd (List.mem_filter.mpr ⟨hg, by simp [hb]⟩) hdel
  cases hf : g.finishedAt with
  | none => simp [before, hf] at hb
  | some tg =>
    simp [before, hf] at hb
    obtain ⟨ht, t, hrt, hle⟩ := hdone tg hf
    refine purge_removes gs cutoff rows r t ht hrt (by omega) ?_
    intro gid hgid
    have hgid' : gid = g.id := by rw [hmem] at hgid; cases hgid; rfl
    subst hgid'
    cases hu : unfinishedGroup gs g.id with
    | false => rfl
    | true =>
      obtain ⟨g', hg', hc⟩ := List.any_eq_true.mp hu
      simp only [Bool.and_eq_true, beq_iff_eq] at hc
      have := huniq g' hg' hc.1
      subst this
      rw [hf] at hc
      simp at hc

/-! ## 12. Status table of `PaperlessTask` (pg.rs + paperless_task.rs `mark_*`) -/

inductive PStatus | pending | started | success | failure | revoked
deriving DecidableEq

structure Task where
  q : QState
  retries : Nat
  p : PStatus

/-- The statements that write a tracked task (each in one transaction, guards as in the SQL). -/
inductive TOp
  | claim | markStarted | completeOk | completeDuplicate | fail | retry | release
  | reapRequeue | reapFail | revokeClaimed | revokeQueued

def tstep (t : Task) : TOp → Task
  | .claim => if t.q = .queued then { t with q := .running } else t
  -- extend_lease matches a running row (or a reaped, queued one) and then sets `started`
  | .markStarted => if t.q = .running ∨ t.q = .queued then { t with q := .running, p := .started } else t
  | .completeOk => if t.q = .running ∨ t.q = .queued then { t with q := .done, p := .success } else t
  -- `mark_success`: a dict result with `duplicate_of` is stored as `failure`
  | .completeDuplicate => if t.q = .running ∨ t.q = .queued then { t with q := .done, p := .failure } else t
  | .fail => if t.q = .running ∨ t.q = .queued then { t with q := .failed, p := .failure } else t
  | .retry => if t.q = .running ∨ t.q = .queued then { t with q := .queued, retries := t.retries + 1 } else t
  | .release => if t.q = .running ∨ t.q = .queued then { t with q := .queued } else t
  | .reapRequeue => if t.q = .running then { t with q := .queued } else t
  | .reapFail => if t.q = .running then { t with q := .failed, p := .failure } else t
  | .revokeClaimed => if t.q = .running ∨ t.q = .queued then { t with q := .revoked, p := .revoked } else t
  | .revokeQueued => if t.q = .queued then { t with q := .revoked, p := .revoked } else t

def trun : Task → List TOp → Task
  | t, [] => t
  | t, o :: os => trun (tstep t o) os

/-- `record_pending` + the queue insert. -/
def enqueued : Task := ⟨.queued, 0, .pending⟩

/-- What `/api/tasks/` (PaperlessTask) shows fits the queue row. -/
def StatusOk (t : Task) : Prop :=
  match t.q with
  | .queued | .running => t.p = .pending ∨ t.p = .started
  | .done => t.p = .success ∨ t.p = .failure
  | .failed => t.p = .failure
  | .revoked => t.p = .revoked

theorem tstep_ok (t : Task) (o : TOp) (h : StatusOk t) : StatusOk (tstep t o) := by
  obtain ⟨q, r, p⟩ := t
  cases o <;> cases q <;> simp_all [tstep, StatusOk]

/-- **Status table:** in every history a finished task shows its real end state (`success`, or
`failure` for a duplicate, `failure`, `revoked`) and an unfinished one `pending` or `started`. -/
theorem status_consistent (ops : List TOp) : StatusOk (trun enqueued ops) := by
  have : ∀ (ops : List TOp) (t : Task), StatusOk t → StatusOk (trun t ops) := by
    intro ops
    induction ops with
    | nil => intro t h; exact h
    | cons o os ih => intro t h; exact ih _ (tstep_ok t o h)
  exact this ops enqueued (Or.inl rfl)

def tfinal (t : Task) : Bool := t.q = .done ∨ t.q = .failed ∨ t.q = .revoked

/-- **End states are final:** no statement changes a finished task or its PaperlessTask any more
(a late `mark_started`, retry or revoke of an old delivery writes nothing). -/
theorem final_is_final (t : Task) (h : tfinal t = true) : ∀ ops : List TOp, trun t ops = t
  | [] => rfl
  | o :: os => by
    have hs : tstep t o = t := by
      obtain ⟨q, r, p⟩ := t
      cases o <;> cases q <;> simp_all [tstep, tfinal]
    show trun (tstep t o) os = t
    rw [hs]; exact final_is_final t h os

/-- `status_impl` while the queue row exists. -/
inductive TStatus | pending | started | retry | success | failure | revoked
deriving DecidableEq

def statusFromQueue (t : Task) : TStatus :=
  match t.q with
  | .queued => if t.retries > 0 then .retry else .pending
  | .running => .started
  | .done => .success
  | .failed => .failure
  | .revoked => .revoked

/-- `status_impl` after the purge: from `documents_paperlesstask` (`TaskStatus::from_paperless`). -/
def statusFromPaperless (t : Task) : TStatus :=
  match t.p with
  | .pending => .pending
  | .started => .started
  | .success => .success
  | .failure => .failure
  | .revoked => .revoked

/-- **`status()` before and after the purge:** for a finished task both sources agree, except for a
consume task that ended as a duplicate: the queue row says `Success` (Celery state), the PaperlessTask
`Failure` (as upstream). -/
theorem status_sources_agree (ops : List TOp) (hf : tfinal (trun enqueued ops) = true) :
    statusFromQueue (trun enqueued ops) = statusFromPaperless (trun enqueued ops) ∨
    (statusFromQueue (trun enqueued ops) = .success ∧ statusFromPaperless (trun enqueued ops) = .failure) := by
  have h := status_consistent ops
  generalize trun enqueued ops = t at h hf
  obtain ⟨q, r, p⟩ := t
  cases q <;> cases p <;> simp_all [StatusOk, tfinal, statusFromQueue, statusFromPaperless]

/-! ## Findings (models of the code BEFORE the fixes) -/

namespace Finding

/-- **Q-F1 (cron.rs `next_after`, beat.rs `run_due`): storm of runs in the repeated hour.**
A zone whose clock is set back by 60 minutes at UTC minute 60 (local 180 -> 120): local minutes
120..179 happen twice. -/
def loc (u : Nat) : Nat := if u < 60 then u + 120 else u + 60

/-- `resolve_local`: the first instant of a local minute. -/
def res (l : Nat) : Nat := if l < 180 then l - 120 else l - 60

/-- A schedule that matches every minute (the default mail schedule matches every tenth). -/
def everyMinute (l : Nat) : Option Nat := some (l + 1)

/-- In the second pass of the repeated hour an entry whose `last_run_at` was just set to `now` is due
again at the same `now`: every tick (10 ms apart, because the computed wait is 0) enqueues the task
again, until the last matching minute of the repeated hour is over. -/
theorem due_again_in_repeated_hour (now : Nat) (h1 : 60 ≤ now) (h2 : now < 119) :
    isDue (nextAfterOld everyMinute loc res now) now = true := by
  simp only [isDue, nextAfterOld, everyMinute, loc, res, Option.map_some, decide_eq_true_eq]
  split <;> split <;> omega

/-- Both instants of a local minute of that zone, ascending. -/
def cands (l : Nat) : List Nat := if 120 ≤ l ∧ l < 180 then [l - 120, l - 60] else [res l]

/-- The fixed function in the same situation: the next run is the next minute of the second pass. -/
theorem fixed_in_repeated_hour (now : Nat) (h1 : 60 ≤ now) (h2 : now < 119) :
    nextAfterFixed everyMinute cands res now (loc now) 1 = some (now + 1) := by
  have hl : loc now = now + 60 := by unfold loc; split <;> omega
  have hc : cands (now + 60 + 1) = [now + 60 + 1 - 120, now + 60 + 1 - 60] := by
    unfold cands; rw [ite_eq_left (by omega)]
  simp only [nextAfterFixed, everyMinute, hl, hc, List.find?_cons, List.find?_nil]
  rw [show decide (now < now + 60 + 1 - 120) = false by simp <;> omega,
      show decide (now < now + 60 + 1 - 60) = true by simp <;> omega]
  simp <;> omega

/-- **Q-F2 (worker.rs `LeaseTiming::new` + config.rs): visibility timeouts below 1 s broke the lease
margin.** Any positive value was accepted. At 50 ms the self-fence (floor 80 ms) lies after the end
of the lease: the runner goes on while another worker may already own the task. -/
theorem fence_after_lease_end : fence 50 > 50 := by decide

/-- Up to 125 ms the first heartbeat (floor 100 ms) is not due before the fence: every task that
runs longer than the fence is aborted as "lease lost" and ends as `WorkerLostError`. -/
theorem no_heartbeat_before_fence (v : Nat) (h : v ≤ 125) : fence v ≤ every v := by
  unfold fence every; omega

/-- The old acceptance rule: any positive number up to one year. -/
def visibilityAcceptedOld (v : Nat) : Bool := decide (0 < v ∧ v ≤ 31536000000)

theorem old_config_accepted_it : visibilityAcceptedOld 50 = true ∧ visibilityAccepted 50 = false := by decide

/-- **Q-F3 (pg.rs `enqueue_member`, `retry`): huge countdown/expiry panicked.** `(secs * 1e6) as i64`
saturates at `i64::MAX` microseconds (about 292 000 years); adding that to now leaves chrono's range
(year 262 142) and `now + Duration` panics. Numbers in seconds since year 0, scaled down. -/
theorem huge_countdown_panics (top now d : Nat) (h : top < now + d) : addChecked top now d = none := by
  unfold addChecked; rw [ite_eq_right (by omega)]

/-- **Q-F4 (backoff.rs `Backoff::new`): `new(0, 0)` gave a backoff without any wait.** The clamp of
`initial` to 1 ms was not applied to `max`, so `min(…, max)` was 0 for every failure. -/
theorem zero_backoff (f : Nat) : delay (newOld 0 0).1 (newOld 0 0).2 f = 0 := by
  simp [delay, newOld]

end Finding

end PaperRustProof.Queue

open PaperRustProof.Queue in
#print axioms backoff_bounds
open PaperRustProof.Queue in
#print axioms delay_mono
open PaperRustProof.Queue in
#print axioms countdown_le
open PaperRustProof.Queue in
#print axioms base_mono
open PaperRustProof.Queue in
#print axioms retries_le_max
open PaperRustProof.Queue in
#print axioms gives_up_after_max
open PaperRustProof.Queue in
#print axioms deliveries_bounded
open PaperRustProof.Queue in
#print axioms lost_worker_fails_at_max
open PaperRustProof.Queue in
#print axioms addSat_spec
open PaperRustProof.Queue in
#print axioms fence_margin
open PaperRustProof.Queue in
#print axioms heartbeats_fit
open PaperRustProof.Queue in
#print axioms budget_spec
open PaperRustProof.Queue in
#print axioms runs_only_inside_lease
open PaperRustProof.Queue in
#print axioms dayNext_some
open PaperRustProof.Queue in
#print axioms dayNext_none
open PaperRustProof.Queue in
#print axioms nextLocal_some
open PaperRustProof.Queue in
#print axioms nextLocal_none
open PaperRustProof.Queue in
#print axioms nextAfterFixed_gt
open PaperRustProof.Queue in
#print axioms not_due_right_after_run
open PaperRustProof.Queue in
#print axioms nextAfterFixed_same
open PaperRustProof.Queue in
#print axioms emailOffset_spec
open PaperRustProof.Queue in
#print axioms chord_exactly_once
open PaperRustProof.Queue in
#print axioms chord_not_early
open PaperRustProof.Queue in
#print axioms finished_is_closed
open PaperRustProof.Queue in
#print axioms purge_keeps
open PaperRustProof.Queue in
#print axioms purge_removes
open PaperRustProof.Queue in
#print axioms purge_group_with_members
open PaperRustProof.Queue in
#print axioms status_consistent
open PaperRustProof.Queue in
#print axioms final_is_final
open PaperRustProof.Queue in
#print axioms status_sources_agree
open PaperRustProof.Queue in
#print axioms Finding.due_again_in_repeated_hour
open PaperRustProof.Queue in
#print axioms Finding.fixed_in_repeated_hour
open PaperRustProof.Queue in
#print axioms Finding.no_heartbeat_before_fence
open PaperRustProof.Queue in
#print axioms Finding.huge_countdown_panics
open PaperRustProof.Queue in
#print axioms Finding.zero_backoff
