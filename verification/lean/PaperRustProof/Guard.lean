/-
  pl-guard: the ransomware guard (alarm window, owed alarm), read-only mode, backup retention and
  pruning, bounds of the guard settings.

  Rust modelled (crates/pl-guard/src):
  * guard.rs             `Engine::record` (time window, threshold, trigger), `Engine::retry_alarm`,
                         the alarm part of `Engine::process_due`
  * readonly.rs          `allowed`, `middleware`, `task_blocked`
  * backup/retention.rs  `keep`
  * backup/mod.rs        `plan_prune`, and what `prune` deletes as unused objects
  * config.rs            `int`, `capped`, `lock_days`, the window / interval / threshold fields of
                         `GuardConfig::from_lookup`

  Modelling assumptions:
  * Time is a natural number (seconds on the monotonic clock); findings arrive in non-decreasing
    time order (one task, one clock).
  * `record` is modelled for a finding that is counted: not suppressed as a repeat and not a
    repeated attempt to store an older one (those two cases leave the window as it is).
    The reporter is an input: each call of `trigger` succeeds or fails (database error);
    `is_triggered` is the flag a successful `trigger` sets. Lifting read-only mode by an
    administrator is outside the model.
  * Retention: the snapshots are given newest first (the code sorts the indexes that way), and a
    kept position is the rank in that order. Calendar arithmetic is abstract: day, ISO week and
    month are arbitrary key functions.
  * Pruning: snapshot ids form a list `all` (listed at the target, local, current); `timed` says
    whether the id carries a readable time, `kept` is the decision of the retention rule. The
    object store is a function from snapshot id to the objects it references. Reading the local
    copies (and the stop when one is missing) is not modelled.
  * Settings: a value is an optional integer (`none` = unset, empty or not a number).
-/

namespace PaperRustProof.Guard

/-! ## 1. Alarm window and trigger -/

structure St where
  window : List Nat
  triggered : Bool
  due : Option Nat
deriving DecidableEq

/-- `while window.front().is_some_and(|t| now - t > window) { pop_front }`. -/
def prune (W now : Nat) (w : List Nat) : List Nat := w.dropWhile fun t => decide (now - t > W)

/-- `window.push_back(now)` followed by the pruning loop. -/
def newWindow (W now : Nat) (w : List Nat) : List Nat := prune W now (w ++ [now])

/-- `Engine::record` from the window update on. Result: new state, and whether `trigger` was
    called. `ok` is the outcome of that call. -/
def record (W thr now : Nat) (ok : Bool) (s : St) : St × Bool :=
  let w := newWindow W now s.window
  if s.triggered = false ∧ thr ≤ w.length then
    if ok = true then (⟨w, true, none⟩, true) else (⟨w, false, some w.length⟩, true)
  else (⟨w, s.triggered, s.due⟩, false)

/-- `Engine::retry_alarm` (called by every `process_due`, i.e. every 2 s). -/
def retryAlarm (ok : Bool) (s : St) : St :=
  match s.due with
  | none => s
  | some _ =>
    if s.triggered = true then { s with due := none }
    else if ok = true then { s with triggered := true, due := none }
    else s

theorem dropWhile_sorted (W now : Nat) (l : List Nat) (h : l.Pairwise (· ≤ ·)) :
    l.dropWhile (fun t => decide (now - t > W)) = l.filter (fun t => decide (now - t ≤ W)) := by
  induction l with
  | nil => rfl
  | cons a t ih =>
    obtain ⟨h1, h2⟩ := List.pairwise_cons.mp h
    by_cases ha : now - a > W
    · have hna : ¬ now - a ≤ W := by omega
      simp only [List.dropWhile_cons, List.filter_cons, decide_eq_true_eq, ha, hna, ↓reduceIte]
      exact ih h2
    · have hna : now - a ≤ W := by omega
      have hall : t.filter (fun t => decide (now - t ≤ W)) = t := by
        apply List.filter_eq_self.mpr
        intro x hx
        have := h1 x hx
        simp only [decide_eq_true_eq]
        omega
      simp only [List.dropWhile_cons, List.filter_cons, decide_eq_true_eq, ha, hna, ↓reduceIte, hall]

/-- **Main theorem 1 (the window is exactly "the last `W` seconds").** If the window holds the
    counted findings of the last `W` seconds as seen at the previous finding, then after the next
    finding it holds exactly the counted findings of the last `W` seconds as seen now: nothing
    recent is dropped and nothing old is kept. -/
theorem window_exact (W now0 now : Nat) (hist w : List Nat) (hsorted : hist.Pairwise (· ≤ ·))
    (hle : ∀ t ∈ hist, t ≤ now0) (hnow : now0 ≤ now)
    (hw : w = hist.filter (fun t => decide (now0 - t ≤ W))) :
    newWindow W now w = (hist ++ [now]).filter (fun t => decide (now - t ≤ W)) := by
  subst hw
  have hp : (hist.filter (fun t => decide (now0 - t ≤ W)) ++ [now]).Pairwise (· ≤ ·) := by
    rw [List.pairwise_append]
    refine ⟨hsorted.sublist List.filter_sublist, List.pairwise_singleton _ _, ?_⟩
    intro a ha b hb
    have hb' : b = now := by simpa using hb
    have := hle a (List.mem_filter.mp ha).1
    omega
  unfold newWindow prune
  rw [dropWhile_sorted W now _ hp, List.filter_append, List.filter_append, List.filter_filter]
  congr 1
  apply List.filter_congr
  intro x hx
  have := hle x hx
  by_cases h1 : now - x ≤ W
  · have h2 : now0 - x ≤ W := by omega
    simp [h1, h2]
  · simp [h1]

theorem record_window (W thr now : Nat) (ok : Bool) (s : St) :
    (record W thr now ok s).1.window = newWindow W now s.window := by
  unfold record
  simp only
  split
  · split <;> rfl
  · rfl

/-- **Main theorem 2 (the guard holds its bound).** As soon as the number of counted findings
    within the last `W` seconds reaches the threshold and read-only mode is not on yet, `trigger`
    is called with that finding; if the call succeeds read-only mode is on, if it fails the alarm
    is recorded as owed. Below the threshold nothing is triggered. -/
theorem threshold_triggers (W thr now0 now : Nat) (ok : Bool) (s : St) (hist : List Nat)
    (hsorted : hist.Pairwise (· ≤ ·)) (hle : ∀ t ∈ hist, t ≤ now0) (hnow : now0 ≤ now)
    (hw : s.window = hist.filter (fun t => decide (now0 - t ≤ W))) (hnt : s.triggered = false) :
    let n := ((hist ++ [now]).filter (fun t => decide (now - t ≤ W))).length
    (thr ≤ n → (record W thr now ok s).2 = true ∧
      (ok = true → (record W thr now ok s).1.triggered = true) ∧
      (ok = false → (record W thr now ok s).1.due = some n)) ∧
    (n < thr → (record W thr now ok s).2 = false ∧ (record W thr now ok s).1.triggered = false) := by
  intro n
  have hwin := window_exact W now0 now hist s.window hsorted hle hnow hw
  have hn : (newWindow W now s.window).length = n := by rw [hwin]
  constructor
  · intro hthr
    have hc : s.triggered = false ∧ thr ≤ (newWindow W now s.window).length := ⟨hnt, by omega⟩
    unfold record
    simp only
    rw [ite_eq_left hc]
    cases ok
    · simp [hn]
    · simp
  · intro hlt
    have hc : ¬ (s.triggered = false ∧ thr ≤ (newWindow W now s.window).length) := by
      intro h
      omega
    unfold record
    simp only
    rw [ite_eq_right hc]
    exact ⟨rfl, hnt⟩

/-- What happens to the guard over time: a tick of the loop (`process_due`) or a counted finding. -/
inductive Ev where
  | tick (ok : Bool)
  | finding (now : Nat) (ok : Bool)
deriving DecidableEq

def step (W thr : Nat) (s : St) : Ev → St
  | .tick ok => retryAlarm ok s
  | .finding now ok => (record W thr now ok s).1

def run (W thr : Nat) : List Ev → St → St
  | [], s => s
  | e :: r, s => run W thr r (step W thr s e)

/-- "Read-only mode is on, or the alarm is still owed." -/
def Alarmed (s : St) : Prop := s.triggered = true ∨ s.due.isSome = true

theorem step_triggered (W thr : Nat) (s : St) (e : Ev) (h : s.triggered = true) :
    (step W thr s e).triggered = true := by
  obtain ⟨w, t, d⟩ := s
  simp only at h
  subst h
  cases e with
  | tick ok => cases d <;> simp [step, retryAlarm]
  | finding now ok => simp [step, record]

theorem step_alarmed (W thr : Nat) (s : St) (e : Ev) (h : Alarmed s) : Alarmed (step W thr s e) := by
  obtain ⟨w, t, d⟩ := s
  unfold Alarmed at h ⊢
  cases e with
  | tick ok =>
    cases d <;> cases t <;> cases ok <;> simp_all [step, retryAlarm]
  | finding now ok =>
    simp only [step, record]
    split
    · cases ok <;> simp
    · exact h

theorem run_triggered (W thr : Nat) (evs : List Ev) (s : St) (h : s.triggered = true) :
    (run W thr evs s).triggered = true := by
  induction evs generalizing s with
  | nil => exact h
  | cons e r ih => exact ih _ (step_triggered W thr s e h)

theorem tick_raises (s : St) (h : Alarmed s) : (retryAlarm true s).triggered = true := by
  obtain ⟨w, t, d⟩ := s
  unfold Alarmed at h
  cases d <;> cases t <;> simp_all [retryAlarm]

/-- **Main theorem 3 (an owed alarm is never lost).** Once the threshold was reached, the guard is
    from then on either in read-only mode or still owes the alarm, whatever happens next; and
    the first loop tick at which the database accepts the alarm switches read-only mode on, with no
    further finding needed. -/
theorem owed_alarm_is_raised (W thr : Nat) (evs : List Ev) (s : St) (h : Alarmed s) :
    Alarmed (run W thr evs s) ∧ (Ev.tick true ∈ evs → (run W thr evs s).triggered = true) := by
  induction evs generalizing s with
  | nil => exact ⟨h, fun hm => by cases hm⟩
  | cons e r ih =>
    have hnext := step_alarmed W thr s e h
    refine ⟨(ih _ hnext).1, ?_⟩
    intro hm
    rcases List.mem_cons.mp hm with he | hr
    · subst he
      exact run_triggered W thr r _ (tick_raises s h)
    · exact (ih _ hnext).2 hr

/-! ## 2. Read-only mode -/

inductive Method where
  | get | head | options | post | put | patch | delete | other
deriving DecidableEq

def Method.safe : Method → Bool
  | .get | .head | .options => true
  | _ => false

/-- `allowed(method, path)`. `api` are the two API prefixes (`/api/`, `/rs/api/`), `allow` the
    four allow-listed prefixes; a path is its list of characters. -/
def allowed (api allow : List (List Nat)) (m : Method) (path : List Nat) : Bool :=
  if m.safe = true then true
  else if api.any (fun p => p.isPrefixOf path) = false then true
  else allow.any fun p => p.isPrefixOf path

/-- `middleware`: does the request reach a handler? -/
def passes (active : Bool) (api allow : List (List Nat)) (m : Method) (path : List Nat) : Bool :=
  !(active && !allowed api allow m path)

/-- `task_blocked`. -/
def taskBlocked (active : Bool) (tasksAllowed : List Nat) (name : Nat) : Bool :=
  active && !tasksAllowed.contains name

/-- **Main theorem 4 (read-only mode blocks every API write).** While read-only mode is on, a
    request reaches a handler only if it is GET/HEAD/OPTIONS, or is outside both API prefixes, or
    starts with an allow-listed prefix; and a worker task runs only if it is on the list of
    read-only tasks. When the mode is off nothing is blocked. -/
theorem read_only_gate (api allow : List (List Nat)) (m : Method) (path : List Nat) (tasksAllowed : List Nat)
    (name : Nat) :
    (passes true api allow m path = true ↔
      m.safe = true ∨ (∀ p ∈ api, p.isPrefixOf path = false) ∨ ∃ p ∈ allow, p.isPrefixOf path = true) ∧
    (taskBlocked true tasksAllowed name = false ↔ name ∈ tasksAllowed) ∧
    passes false api allow m path = true ∧ taskBlocked false tasksAllowed name = false := by
  refine ⟨?_, ?_, rfl, rfl⟩
  · unfold passes allowed
    by_cases hs : m.safe = true
    · simp [hs]
    · by_cases ha : api.any (fun p => p.isPrefixOf path) = false
      · have : ∀ p ∈ api, p.isPrefixOf path = false := by
          intro p hp
          cases hpp : p.isPrefixOf path with
          | false => rfl
          | true =>
            have : api.any (fun p => p.isPrefixOf path) = true := List.any_eq_true.mpr ⟨p, hp, hpp⟩
            rw [ha] at this
            cases this
        rw [ite_eq_right hs, ite_eq_left ha]
        exact ⟨fun _ => Or.inr (Or.inl this), fun _ => rfl⟩
      · have hex : ¬ ∀ p ∈ api, p.isPrefixOf path = false := by
          intro hall
          apply ha
          cases hany : api.any (fun p => p.isPrefixOf path) with
          | false => rfl
          | true =>
            obtain ⟨p, hp, hpp⟩ := List.any_eq_true.mp hany
            rw [hall p hp] at hpp
            cases hpp
        simp only [hs, ha, hex, Bool.true_and, Bool.not_not, ite_false, Bool.false_eq_true, false_or]
        exact List.any_eq_true
  · simp [taskBlocked]

/-! ## 3. Backup retention (`retention::keep`) -/

/-- The closure `bucket`: walk the snapshots newest first; keep the first one of every new
    calendar key until `n` keys were seen. `i` is the position of the head of the list. -/
def bucketAux {α K : Type} [DecidableEq K] (n : Nat) (key : α → K) : List α → Nat → List K → List Nat
  | [], _, _ => []
  | a :: r, i, seen =>
    if n ≤ seen.length then []
    else if key a ∈ seen then bucketAux n key r (i + 1) seen
    else i :: bucketAux n key r (i + 1) (key a :: seen)

/-- `keep`: the newest `max(last, 1)`, plus the three calendar buckets. Positions in the
    newest-first order. -/
def keep {α D Wk M : Type} [DecidableEq D] [DecidableEq Wk] [DecidableEq M] (items : List α)
    (last daily weekly monthly : Nat) (day : α → D) (week : α → Wk) (month : α → M) : List Nat :=
  List.range (min (max last 1) items.length) ++ bucketAux daily day items 0 [] ++
    bucketAux weekly week items 0 [] ++ bucketAux monthly month items 0 []

theorem bucket_length {α K : Type} [DecidableEq K] (n : Nat) (key : α → K) (l : List α) (i : Nat) (seen : List K) :
    (bucketAux n key l i seen).length ≤ n - seen.length := by
  induction l generalizing i seen with
  | nil => simp [bucketAux]
  | cons a r ih =>
    simp only [bucketAux]
    split
    · simp
    · split
      · exact ih (i + 1) seen
      · have := ih (i + 1) (key a :: seen)
        simp only [List.length_cons] at this ⊢
        omega

theorem bucket_range {α K : Type} [DecidableEq K] (n : Nat) (key : α → K) (l : List α) (i : Nat) (seen : List K) :
    ∀ j ∈ bucketAux n key l i seen, i ≤ j ∧ j < i + l.length := by
  induction l generalizing i seen with
  | nil => intro j hj; simp [bucketAux] at hj
  | cons a r ih =>
    intro j hj
    simp only [bucketAux] at hj
    simp only [List.length_cons]
    split at hj
    · cases hj
    · split at hj
      · have := ih (i + 1) seen j hj
        omega
      · rcases List.mem_cons.mp hj with rfl | hj'
        · omega
        · have := ih (i + 1) (key a :: seen) j hj'
          omega

/-- **Main theorem 5 (retention never removes the newest snapshot and is bounded).** The newest
    `max(last, 1)` snapshots are always kept (so the newest one is kept even with all numbers set
    to 0); every kept position is an existing snapshot; and at most
    `max(last, 1) + daily + weekly + monthly` snapshots are kept. -/
theorem keep_spec {α D Wk M : Type} [DecidableEq D] [DecidableEq Wk] [DecidableEq M] (items : List α)
    (last daily weekly monthly : Nat) (day : α → D) (week : α → Wk) (month : α → M) :
    (∀ i, i < max last 1 → i < items.length → i ∈ keep items last daily weekly monthly day week month) ∧
    (items ≠ [] → 0 ∈ keep items last daily weekly monthly day week month) ∧
    (∀ i ∈ keep items last daily weekly monthly day week month, i < items.length) ∧
    (keep items last daily weekly monthly day week month).length ≤ max last 1 + daily + weekly + monthly := by
  have hnewest : ∀ i, i < max last 1 → i < items.length →
      i ∈ keep items last daily weekly monthly day week month := by
    intro i h1 h2
    unfold keep
    simp only [List.mem_append, List.mem_range]
    exact Or.inl (Or.inl (Or.inl (by omega)))
  refine ⟨hnewest, ?_, ?_, ?_⟩
  · intro hne
    apply hnewest 0 (by omega)
    cases items with
    | nil => exact absurd rfl hne
    | cons a r => simp
  · intro i hi
    unfold keep at hi
    simp only [List.mem_append, List.mem_range] at hi
    rcases hi with ((h | h) | h) | h
    · omega
    · have := bucket_range daily day items 0 [] i h; omega
    · have := bucket_range weekly week items 0 [] i h; omega
    · have := bucket_range monthly month items 0 [] i h; omega
  · unfold keep
    simp only [List.length_append, List.length_range]
    have h1 := bucket_length daily day items 0 []
    have h2 := bucket_length weekly week items 0 []
    have h3 := bucket_length monthly month items 0 []
    simp only [List.length_nil, Nat.sub_zero] at h1 h2 h3
    omega

/-! ## 4. Pruning (`plan_prune`, and the removal of unused objects in `prune`) -/

structure Plan (Id : Type) where
  delete : List Id
  keep : List Id

/-- `listed.contains(id) && current != Some(id) && !kept.contains(&i)`. -/
def deletable {Id : Type} [DecidableEq Id] (listed kept : Id → Bool) (current : Option Id) (id : Id) : Bool :=
  listed id && decide (current ≠ some id) && !kept id

/-- `plan_prune` before the fix: only ids with a readable time appear in the plan. -/
def planOld {Id : Type} [DecidableEq Id] (all : List Id) (timed listed kept : Id → Bool) (current : Option Id) :
    Plan Id :=
  ⟨(all.filter timed).filter (deletable listed kept current),
   (all.filter timed).filter fun id => !deletable listed kept current id⟩

/-- `plan_prune` after the fix: ids without a readable time are kept. -/
def planFixed {Id : Type} [DecidableEq Id] (all : List Id) (timed listed kept : Id → Bool) (current : Option Id) :
    Plan Id :=
  ⟨(planOld all timed listed kept current).delete,
   (planOld all timed listed kept current).keep ++ all.filter fun id => !timed id⟩

/-- `prune` removes an object exactly when no kept snapshot references it. -/
def gcDeletes {Id O : Type} [DecidableEq O] (objects : Id → List O) (p : Plan Id) (o : O) : Bool :=
  p.keep.all fun id => !(objects id).contains o

/-- **Main theorem 6 (pruning deletes only what the rule allows).** A snapshot is deleted only if
    it is listed at the target, is not the current one, and the retention rule did not keep it;
    and every known snapshot id is in exactly one of the two lists of the plan. -/
theorem prune_plan_safe {Id : Type} [DecidableEq Id] (all : List Id) (timed listed kept : Id → Bool)
    (current : Option Id) :
    (∀ id ∈ (planFixed all timed listed kept current).delete,
      id ∈ all ∧ listed id = true ∧ current ≠ some id ∧ kept id = false ∧
      id ∉ (planFixed all timed listed kept current).keep) ∧
    (∀ id ∈ all, id ∈ (planFixed all timed listed kept current).delete ∨
      id ∈ (planFixed all timed listed kept current).keep) := by
  constructor
  · intro id hid
    simp only [planFixed, planOld, List.mem_filter] at hid
    obtain ⟨⟨hall, htimed⟩, hdel⟩ := hid
    have hdel' := hdel
    simp only [deletable, Bool.and_eq_true, decide_eq_true_eq, Bool.not_eq_true'] at hdel'
    refine ⟨hall, hdel'.1.1, hdel'.1.2, hdel'.2, ?_⟩
    simp only [planFixed, planOld, List.mem_append, List.mem_filter]
    intro h
    rcases h with h | h
    · rw [hdel] at h
      simp at h
    · rw [htimed] at h
      simp at h
  · intro id hid
    simp only [planFixed, planOld, List.mem_append, List.mem_filter]
    cases ht : timed id <;> cases hd : deletable listed kept current id <;> simp [hid]

/-- **Main theorem 7 (no object of a remaining snapshot is removed).** After the fix, an object
    referenced by any snapshot that is not deleted is never removed as unused. -/
theorem gc_safe {Id O : Type} [DecidableEq Id] [DecidableEq O] (all : List Id) (timed listed kept : Id → Bool)
    (current : Option Id) (objects : Id → List O) (id : Id) (o : O) (hid : id ∈ all)
    (hnd : id ∉ (planFixed all timed listed kept current).delete) (ho : o ∈ objects id) :
    gcDeletes objects (planFixed all timed listed kept current) o = false := by
  have hkeep : id ∈ (planFixed all timed listed kept current).keep := by
    rcases (prune_plan_safe all timed listed kept current).2 id hid with h | h
    · exact absurd h hnd
    · exact h
  cases hg : gcDeletes objects (planFixed all timed listed kept current) o with
  | false => rfl
  | true =>
    unfold gcDeletes at hg
    have := List.all_eq_true.mp hg id hkeep
    simp [ho] at this

/-! ## 5. Bounds of the guard settings -/

/-- `int(v, default, min)`. -/
def intOr (v : Option Int) (dflt min : Int) : Int :=
  match v with
  | some n => if n ≥ min then n else dflt
  | none => dflt

/-- `capped(n, max, _)`. -/
def capped (n max : Int) : Int := if n > max then max else n

def maxWindowMinutes : Int := 5256000
def maxScanIntervalSecs : Int := 315360000
def maxLockDays : Int := 36500

def threshold (v : Option Int) : Int := intOr v 20 1
def windowMinutes (v : Option Int) : Int := capped (intOr v 10 1) maxWindowMinutes
def scanIntervalSecs (v : Option Int) : Int := capped (intOr v 900 0) maxScanIntervalSecs

/-- `lock_days`: `none` = refused. `v = none` stands for "unset or empty", `some none` for text
    that is not a number. -/
def lockDays (v : Option (Option Int)) : Option Int :=
  match v with
  | none => some 30
  | some none => none
  | some (some n) => if 1 ≤ n ∧ n ≤ maxLockDays then some n else none

/-- **Main theorem 8 (settings stay inside their bounds).** Whatever is configured: the threshold
    is at least 1 (zero findings never trigger an alarm); the window is between 1 minute and 10
    years, so its length in seconds fits `u64` and the minutes fit the database `int`; the scan
    interval is between 0 and 10 years; an Object Lock period is 1..36500 days or refused. -/
theorem settings_bounded (v : Option Int) (l : Option (Option Int)) :
    1 ≤ threshold v ∧
    (1 ≤ windowMinutes v ∧ windowMinutes v ≤ 5256000 ∧ windowMinutes v * 60 ≤ 18446744073709551615 ∧
      windowMinutes v ≤ 2147483647) ∧
    (0 ≤ scanIntervalSecs v ∧ scanIntervalSecs v ≤ 315360000) ∧
    (∀ n, lockDays l = some n → 1 ≤ n ∧ n ≤ 36500) := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · unfold threshold intOr
    cases v with
    | none => decide
    | some n => simp only; split <;> omega
  · unfold windowMinutes capped intOr maxWindowMinutes
    cases v with
    | none => decide
    | some n =>
      simp only
      split <;> split <;> omega
  · unfold scanIntervalSecs capped intOr maxScanIntervalSecs
    cases v with
    | none => decide
    | some n =>
      simp only
      split <;> split <;> omega
  · intro n hn
    unfold lockDays maxLockDays at hn
    split at hn
    · cases hn; omega
    · cases hn
    · split at hn
      · cases hn; omega
      · cases hn

namespace Finding

/-- The loop tick before the fix: a failed `trigger` was not looked at again. -/
def stepOld (W thr : Nat) (s : St) : Ev → St
  | .tick _ => s
  | .finding now ok => (record W thr now ok s).1

def runOld (W thr : Nat) : List Ev → St → St
  | [], s => s
  | e :: r, s => runOld W thr r (stepOld W thr s e)

/-- **Finding G1.** Threshold 2, window 600 s. Two findings arrive; at the second the threshold is
    reached but the database refuses the alarm. Then the attack stops (the files were already
    reported, so no further finding is counted) and the database works again for three ticks.
    Before the fix read-only mode never came on; after the fix the first working tick raises it. -/
theorem g1_alarm_lost :
    (runOld 600 2 [.finding 10 true, .finding 11 false, .tick true, .tick true, .tick true] ⟨[], false, none⟩).triggered
      = false ∧
    (run 600 2 [.finding 10 true, .finding 11 false, .tick true] ⟨[], false, none⟩).triggered = true := by
  decide

/-- **Finding G2.** Snapshots 0 (with a readable time, kept by the rule) and 1 (a file without a
    readable time, lying at the target); object 7 is referenced only by snapshot 1. Before the fix
    snapshot 1 was in neither list of the plan, so object 7 was removed as unused although
    snapshot 1 stayed; after the fix it is kept. -/
theorem g2_untimed_snapshot_lost_objects :
    let objects : Nat → List Nat := fun id => if id = 1 then [7] else []
    let timed : Nat → Bool := fun id => id == 0
    (1 ∉ (planOld [0, 1] timed (fun _ => true) (fun _ => true) none).delete) ∧
    gcDeletes objects (planOld [0, 1] timed (fun _ => true) (fun _ => true) none) 7 = true ∧
    gcDeletes objects (planFixed [0, 1] timed (fun _ => true) (fun _ => true) none) 7 = false := by
  decide

/-- **Finding G3.** Before the fix the window was `(minutes as u64) * 60` without a limit on
    `minutes`: 307445734561825861 minutes became a window of 44 seconds (release build; a debug
    build stops), and `minutes as i32` turned 4294967297 minutes into 1 in the stored event. With
    the limit of `settings_bounded` neither can happen. -/
theorem g3_window_wrapped :
    307445734561825861 * 60 % 18446744073709551616 = 44 ∧ 4294967297 % 4294967296 = 1 ∧
    windowMinutes (some 307445734561825861) = 5256000 := by
  decide

end Finding

end PaperRustProof.Guard

#print axioms PaperRustProof.Guard.window_exact
#print axioms PaperRustProof.Guard.threshold_triggers
#print axioms PaperRustProof.Guard.owed_alarm_is_raised
#print axioms PaperRustProof.Guard.read_only_gate
#print axioms PaperRustProof.Guard.keep_spec
#print axioms PaperRustProof.Guard.prune_plan_safe
#print axioms PaperRustProof.Guard.gc_safe
#print axioms PaperRustProof.Guard.settings_bounded
#print axioms PaperRustProof.Guard.Finding.g1_alarm_lost
#print axioms PaperRustProof.Guard.Finding.g2_untimed_snapshot_lost_objects
#print axioms PaperRustProof.Guard.Finding.g3_window_wrapped
