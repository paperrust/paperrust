/-
  pl-dbmigrate: which migration state of a paperless-ngx database is accepted, what is caught up,
  and in which order.

  Rust modelled (crates/pl-dbmigrate/src):
  * `schema.rs`  : `check_migrations` (classification of every `django_migrations` row),
                   `MigrationCheck::ok`
  * `catchup.rs` : `plan` (steps, squash marks, the three refusals), `last_recorded`, the order of
                   the `INSERT INTO django_migrations` in `apply_in_place`, `Plan::adapt` (the loop
                   over the target columns), `Adapt::apply`
  * `migrate.rs` : the decision in `precheck_source` whether the copy goes on, and
                   `target_state_after_failure`
  * `hash.rs`    : `row_hash` (the encoding that is hashed), `TableHash::add`
  * `api.rs`     : the index arithmetic of `pick_sample`

  Modelling assumptions:
  * A migration `(app, name)` is a pair of numbers (any injective numbering of the strings).
    The embedded tables (`expected_migrations`, `replaced_migrations`, `KNOWN_NEWER`,
    `historical_migrations`, the step names of the two SQL files in file order) are parameters:
    the theorems hold for every content of these files, the shipped one included.
    `is_squash_name` is an arbitrary predicate on names.
  * `BTreeSet`/`BTreeMap` are lists; order only matters where the code keeps one (`known`,
    `Plan::steps`, `Plan::marks`).
  * SHA-256 is not modelled. For `row_hash` the theorem is about the byte string that is hashed
    (its length field is one token instead of 8 bytes, lengths below 2^64); for `TableHash` a row
    hash is a pair of numbers (the 256-bit value, its first 16 bytes).
  * Not modelled: the SQL of the catch-up steps and their effect on the schema, the data
    migrations (`sha256_checksums`, `sub_prefix`), value conversion (`value.rs`), the copy itself,
    `verify.rs`, `switch.rs`, path handling (`assist.rs`), ZIP reading.
-/

namespace PaperRustProof.Dbmigrate

/-- `(app, name)`. -/
abbrev Mig := Nat × Nat

/-! ## List helpers -/

theorem filter_nil_iff {α : Type} (p : α → Bool) : ∀ (l : List α), l.filter p = [] ↔ ∀ a, a ∈ l → p a = false
  | [] => by simp
  | x :: t => by
    cases hx : p x <;> simp [hx, filter_nil_iff p t]

theorem eq_nil_of_not_isEmpty_false {α : Type} (l : List α) (h : ¬ (l.isEmpty = false)) : l = [] := by
  cases l with
  | nil => rfl
  | cons a t => exact absurd rfl h

/-! ## 1. `check_migrations` -/

/-- The embedded tables. -/
structure Tables where
  /-- `expected_migrations()` -/
  expected : List Mig
  /-- `replaced_migrations()`: replaced migration ↦ squashed migration -/
  replaced : List (Mig × Mig)
  /-- `KNOWN_NEWER` -/
  knownNewer : List Mig
  /-- `historical_migrations()` -/
  historical : List Mig
  /-- names of `all_steps()` in order of application -/
  known : List Mig
  /-- `is_squash_name` -/
  squash : Mig → Bool
  /-- `V2_MARKER` -/
  v2Marker : Mig
  /-- `V2_1075` -/
  m1075 : Mig

inductive Class where
  | expected | replaced | newer | historical | foreign | unknown
deriving DecidableEq

/-- The `if`/`else if` chain in the loop `for m in source` of `check_migrations`. -/
def classify (t : Tables) (m : Mig) : Class :=
  if m ∈ t.expected then .expected
  else if (match t.replaced.lookup m with
           | some squash => decide (squash ∈ t.expected)
           | none => false) = true then .replaced
  else if m ∈ t.knownNewer then .newer
  else if m ∈ t.historical then .historical
  else if (t.expected.any (fun e => e.1 == m.1)) = false then .foreign
  else .unknown

/-- `MigrationCheck` (the two counters are left out: they are only reported). -/
structure Check where
  missing : List Mig
  unknown : List Mig
  newer : List Mig
  foreign : List Mig

def check (t : Tables) (src : List Mig) : Check :=
  { missing := t.expected.filter (fun m => !decide (m ∈ src))
    unknown := src.filter (fun m => decide (classify t m = .unknown))
    newer := src.filter (fun m => decide (classify t m = .newer))
    foreign := src.filter (fun m => decide (classify t m = .foreign)) }

/-- `MigrationCheck::ok`. -/
def Check.ok (c : Check) : Bool := c.missing.isEmpty && c.unknown.isEmpty

theorem mem_missing (t : Tables) (src : List Mig) (m : Mig) :
    m ∈ (check t src).missing ↔ (m ∈ t.expected ∧ m ∉ src) := by
  simp [check, List.mem_filter]

theorem unknown_nil_iff (t : Tables) (src : List Mig) :
    (check t src).unknown = [] ↔ ∀ m, m ∈ src → classify t m ≠ .unknown := by
  simp [check]

/-- **D1.** The state counts as "exactly the expected version" precisely if every expected
migration is applied and no row is unknown, where "unknown" is: a migration of an installed app
that is neither expected, nor replaced by an applied squash, nor one of the known newer ones, nor
part of the paperless history. -/
theorem check_ok_iff (t : Tables) (src : List Mig) :
    (check t src).ok = true ↔
      ((∀ m, m ∈ t.expected → m ∈ src) ∧ ∀ m, m ∈ src → classify t m ≠ .unknown) := by
  have h1 : (check t src).missing = [] ↔ ∀ m, m ∈ t.expected → m ∈ src := by
    simp [check]
  unfold Check.ok
  rw [Bool.and_eq_true, List.isEmpty_iff, List.isEmpty_iff, h1, unknown_nil_iff]

/-- **D1.** A row of an installed app that the tables do not know is unknown, whatever else the
database holds (e.g. `documents.0031_…` of a future paperless-ngx). -/
theorem future_migration_is_unknown (t : Tables) (m : Mig)
    (h1 : m ∉ t.expected) (h2 : t.replaced.lookup m = none) (h3 : m ∉ t.knownNewer)
    (h4 : m ∉ t.historical) (e : Mig) (he : e ∈ t.expected) (happ : e.1 = m.1) :
    classify t m = .unknown := by
  have hany : (t.expected.any (fun e => e.1 == m.1)) = true :=
    List.any_eq_true.mpr ⟨e, he, by simp [happ]⟩
  simp [classify, h1, h2, h3, h4, hany]

/-! ## 2. `plan` -/

structure Plan where
  /-- in order of application -/
  steps : List Mig
  /-- squash rows that are only recorded -/
  marks : List Mig

inductive PlanErr where
  /-- `newer_message` -/
  | newer
  /-- "zu alte paperless-ngx-Version" -/
  | tooOld
  /-- documents.1075 missing although v3 migrations are applied -/
  | inconsistent

/-- The condition under which a missing migration that is no step is recorded as a mark. -/
def catchable (t : Tables) (m : Mig) : Bool :=
  t.squash m && (t.replaced.any (fun p => p.1 == m) || t.replaced.any (fun p => p.2 == m))

/-- missing migrations that are not a step (`if known.contains(m) { continue }`) -/
def rest (t : Tables) (c : Check) : List Mig := c.missing.filter (fun m => !decide (m ∈ t.known))

def marksOf (t : Tables) (c : Check) : List Mig := (rest t c).filter (catchable t)

def notCatchable (t : Tables) (c : Check) : List Mig := (rest t c).filter (fun m => !catchable t m)

/-- `known.into_iter().filter(|k| mc.missing.contains(k))` -/
def stepsOf (t : Tables) (c : Check) : List Mig := t.known.filter (fun k => decide (k ∈ c.missing))

/-- `catchup::plan`. -/
def plan (t : Tables) (c : Check) : Except PlanErr Plan :=
  if c.unknown.isEmpty = false then .error .newer
  else if (notCatchable t c).isEmpty = false then .error .tooOld
  else if (decide (t.m1075 ∈ stepsOf t c) && !decide (t.v2Marker ∈ stepsOf t c)) = true then
    .error .inconsistent
  else .ok ⟨stepsOf t c, marksOf t c⟩

theorem plan_ok (t : Tables) (c : Check) (p : Plan) (h : plan t c = .ok p) :
    c.unknown = [] ∧ notCatchable t c = [] ∧ p.steps = stepsOf t c ∧ p.marks = marksOf t c ∧
      (t.m1075 ∈ p.steps → t.v2Marker ∈ p.steps) := by
  by_cases h1 : c.unknown.isEmpty = false
  · simp [plan, h1] at h
  · by_cases h2 : (notCatchable t c).isEmpty = false
    · simp [plan, h1, h2] at h
    · by_cases h3 : (decide (t.m1075 ∈ stepsOf t c) && !decide (t.v2Marker ∈ stepsOf t c)) = true
      · simp [plan, h1, h2, h3] at h
      · unfold plan at h
        rw [ite_eq_right h1, ite_eq_right h2, ite_eq_right h3] at h
        cases h
        refine ⟨eq_nil_of_not_isEmpty_false _ h1, eq_nil_of_not_isEmpty_false _ h2, rfl, rfl, ?_⟩
        intro hm
        by_cases hv : t.v2Marker ∈ stepsOf t c
        · exact hv
        · exact absurd (by simp [hm, hv]) h3

/-- **D2 (refusal of a newer or foreign schema).** If the database holds one unknown row, no plan
is made: the answer is the "newer version" error, whatever is missing. -/
theorem unknown_row_is_refused (t : Tables) (src : List Mig) (m : Mig) (hm : m ∈ src)
    (hu : classify t m = .unknown) : plan t (check t src) = .error .newer := by
  have hne : (check t src).unknown.isEmpty = false := by
    have hmem : m ∈ (check t src).unknown := by simp [check, List.mem_filter, hm, hu]
    cases hc : (check t src).unknown with
    | nil => rw [hc] at hmem; cases hmem
    | cons a l => rfl
  simp [plan, hne]

/-- **D3 (what a plan contains).** If a plan is made:
* its steps are exactly the missing migrations that have a step, in the order of the SQL files
  (a sub-sequence of them), each at most once;
* its marks are missing squash rows that are no step;
* every missing migration is a step or a mark: nothing that is missing is left out;
* documents.1075 is only caught up together with the 2.x → 3.0 conversion. -/
theorem plan_spec (t : Tables) (src : List Mig) (p : Plan) (hk : t.known.Nodup)
    (h : plan t (check t src) = .ok p) :
    p.steps.Sublist t.known ∧ p.steps.Nodup ∧
      (∀ m, m ∈ p.steps → m ∈ t.expected ∧ m ∉ src) ∧
      (∀ m, m ∈ p.marks → m ∈ t.expected ∧ m ∉ src ∧ m ∉ t.known ∧ t.squash m = true) ∧
      (∀ m, m ∈ t.expected → m ∉ src → m ∈ p.steps ∨ m ∈ p.marks) ∧
      (t.m1075 ∈ p.steps → t.v2Marker ∈ p.steps) := by
  obtain ⟨_, hnc, hs, hm, h1075⟩ := plan_ok t _ p h
  refine ⟨?_, ?_, ?_, ?_, ?_, h1075⟩
  · rw [hs]; exact List.filter_sublist
  · rw [hs]; exact List.Pairwise.sublist List.filter_sublist hk
  · intro m hmem
    rw [hs] at hmem
    have := (List.mem_filter.mp hmem).2
    exact (mem_missing t src m).mp (by simpa using this)
  · intro m hmem
    rw [hm] at hmem
    obtain ⟨hr, hc⟩ := List.mem_filter.mp hmem
    obtain ⟨hmis, hnk⟩ := List.mem_filter.mp hr
    have hx := (mem_missing t src m).mp hmis
    have hnk' : m ∉ t.known := by simpa using hnk
    have hsq : t.squash m = true := by
      unfold catchable at hc
      rw [Bool.and_eq_true] at hc
      exact hc.1
    exact ⟨hx.1, hx.2, hnk', hsq⟩
  · intro m he hns
    have hmis : m ∈ (check t src).missing := (mem_missing t src m).mpr ⟨he, hns⟩
    by_cases hkn : m ∈ t.known
    · left
      rw [hs]
      exact List.mem_filter.mpr ⟨hkn, by simpa using hmis⟩
    · right
      rw [hm]
      have hr : m ∈ rest t (check t src) := List.mem_filter.mpr ⟨hmis, by simpa using hkn⟩
      have hc : (!catchable t m) = false := (filter_nil_iff _ _).mp hnc m hr
      refine List.mem_filter.mpr ⟨hr, ?_⟩
      cases hcm : catchable t m with
      | true => rfl
      | false => rw [hcm] at hc; cases hc

/-- The rows written by `apply_in_place`: one `INSERT INTO django_migrations` per step, then one
per mark. -/
def recorded (p : Plan) : List Mig := p.steps ++ p.marks

/-- **D4 (each migration at most once).** The rows a catch-up records are pairwise different and
none of them is already in `django_migrations`: no migration is applied or recorded twice. -/
theorem recorded_once (t : Tables) (src : List Mig) (p : Plan) (hk : t.known.Nodup)
    (he : t.expected.Nodup) (h : plan t (check t src) = .ok p) :
    (recorded p).Nodup ∧ ∀ m, m ∈ recorded p → m ∉ src := by
  obtain ⟨_, hnd, hst, hmk, _, _⟩ := plan_spec t src p hk h
  obtain ⟨_, _, _, hm, _⟩ := plan_ok t _ p h
  have hmis : (check t src).missing.Nodup := List.Pairwise.sublist List.filter_sublist he
  have hmarks : p.marks.Nodup := by
    rw [hm]
    exact List.Pairwise.sublist List.filter_sublist (List.Pairwise.sublist List.filter_sublist hmis)
  constructor
  · show List.Pairwise (fun a b => a ≠ b) (p.steps ++ p.marks)
    refine List.pairwise_append.mpr ⟨hnd, hmarks, ?_⟩
    intro a ha b hb hab
    subst hab
    exact (hmk a hb).2.2.1 ((plan_spec t src p hk h).1.subset ha)
  · intro m hmem
    rcases List.mem_append.mp hmem with h1 | h1
    · exact (hst m h1).2
    · exact (hmk m h1).2.1

/-- **D5 (the planner is idempotent).** After the recorded rows are in `django_migrations` the
state counts as exactly the expected version: a second run finds nothing missing and nothing
unknown, so it plans nothing. -/
theorem second_run_plans_nothing (t : Tables) (src : List Mig) (p : Plan) (hk : t.known.Nodup)
    (h : plan t (check t src) = .ok p) :
    (check t (src ++ recorded p)).ok = true := by
  obtain ⟨_, _, hst, hmk, hall, _⟩ := plan_spec t src p hk h
  obtain ⟨hu, _, _, _, _⟩ := plan_ok t _ p h
  apply (check_ok_iff t _).mpr
  constructor
  · intro m he
    by_cases hs : m ∈ src
    · exact List.mem_append.mpr (Or.inl hs)
    · exact List.mem_append.mpr (Or.inr (List.mem_append.mpr (hall m he hs)))
  · intro m hmem
    have hexp : ∀ x, x ∈ t.expected → classify t x ≠ .unknown := by
      intro x hx
      simp [classify, hx]
    rcases List.mem_append.mp hmem with h1 | h1
    · exact (unknown_nil_iff t src).mp hu m h1
    · rcases List.mem_append.mp h1 with h2 | h2
      · exact hexp m (hst m h2).1
      · exact hexp m (hmk m h2).1

/-- The decision of `precheck_source`: `some plan` = the copy goes on with this plan (empty =
source already at the expected version), `none` = abort with the list of missing/unknown rows. -/
def precheck (t : Tables) (src : List Mig) : Option Plan :=
  if (check t src).ok = true then some ⟨[], []⟩
  else
    match plan t (check t src) with
    -- `mc.missing.clear()`; afterwards `mc.ok()` is "no unknown row"
    | .ok p => if (check t src).unknown.isEmpty = true then some p else none
    -- `Plan::default()`; `mc` is unchanged and was not ok
    | .error _ => none

/-- **D6 (the copy only starts on a state that is understood).** When `precheck_source` lets the
copy go on, the source has no unknown row and every expected migration is applied in the source,
a planned step or a planned mark. A state that `plan` refuses is never copied. -/
theorem precheck_sound (t : Tables) (src : List Mig) (p : Plan) (hk : t.known.Nodup)
    (h : precheck t src = some p) :
    (∀ m, m ∈ src → classify t m ≠ .unknown) ∧
      (∀ m, m ∈ t.expected → m ∈ src ∨ m ∈ p.steps ∨ m ∈ p.marks) := by
  unfold precheck at h
  by_cases hok : (check t src).ok = true
  · rw [ite_eq_left hok] at h
    obtain ⟨h1, h2⟩ := (check_ok_iff t src).mp hok
    exact ⟨h2, fun m he => Or.inl (h1 m he)⟩
  · rw [ite_eq_right hok] at h
    cases hp : plan t (check t src) with
    | error e => rw [hp] at h; cases h
    | ok q =>
      rw [hp] at h
      obtain ⟨hu, _, _, _, _⟩ := plan_ok t _ q hp
      have hemp : (check t src).unknown.isEmpty = true := by rw [hu]; rfl
      simp only [hemp, ite_true, Option.some.injEq] at h
      subst h
      refine ⟨(unknown_nil_iff t src).mp hu, ?_⟩
      intro m he
      by_cases hs : m ∈ src
      · exact Or.inl hs
      · exact Or.inr ((plan_spec t src q hk hp).2.2.2.2.1 m he hs)

/-! ## 3. `last_recorded` -/

/-- `plan.marks.last().or(plan.steps.last())`. -/
def lastRecorded (p : Plan) : Option Mig := p.marks.getLast?.or p.steps.getLast?

/-- **D7.** The migration whose row is looked up after a failed or interrupted catch-up
("was it committed?") is the one of the last `INSERT` of the transaction; there is none exactly
for a plan that does nothing. -/
theorem last_recorded_spec (p : Plan) :
    lastRecorded p = (recorded p).getLast? ∧ (lastRecorded p = none ↔ recorded p = []) := by
  have h1 : lastRecorded p = (recorded p).getLast? := by
    unfold lastRecorded recorded
    rw [List.getLast?_append]
  refine ⟨h1, ?_⟩
  rw [h1]
  exact List.getLast?_eq_none_iff

/-! ## 4. `Plan::adapt` and `Adapt::apply` -/

abbrev Col := Nat
abbrev Val := Option String

inductive Fill where
  | src (i : Nat)
  | const (v : Val)
  | falseToNull (i : Nat)

/-- The loop `for c in cols` of `Plan::adapt`. `sel` = the columns selected so far. `added c` =
`some v` if a planned step adds column `c` with value `v` for existing rows; `fnull c` = a planned
step turns `false` into NULL in column `c`. -/
def adaptGo (added : Col → Option Val) (fnull : Col → Bool) : List Col → List Col → List Fill
  | [], _ => []
  | c :: cs, sel =>
    match added c with
    | some v => Fill.const v :: adaptGo added fnull cs sel
    | none =>
      (if fnull c then Fill.falseToNull sel.length else Fill.src sel.length) ::
        adaptGo added fnull cs (sel ++ [c])

/-- The columns read from the source (`Adapt::select`), in target column order. -/
def selectOf (added : Col → Option Val) (cols : List Col) : List Col :=
  cols.filter (fun c => (added c).isNone)

/-- `Some(v) if v == "f" => None, v => v`. -/
def falseToNull : Val → Val
  | some v => if v = "f" then none else some v
  | none => none

/-- `Adapt::apply`. `read.get(i).cloned().flatten()`. -/
def applyFill (read : List Val) : Fill → Val
  | .src i => read[i]?.join
  | .const v => v
  | .falseToNull i => falseToNull read[i]?.join

def apply (fill : List Fill) (read : List Val) : List Val := fill.map (applyFill read)

/-- What the Django migrations make of a source row: the value of column `c` in the target. -/
def migrated (added : Col → Option Val) (fnull : Col → Bool) (val : Col → Val) (c : Col) : Val :=
  match added c with
  | some v => v
  | none => if fnull c then falseToNull (val c) else val c

theorem apply_go (added : Col → Option Val) (fnull : Col → Bool) (val : Col → Val) :
    ∀ (cols sel : List Col),
      apply (adaptGo added fnull cols sel) (sel.map val ++ (selectOf added cols).map val) =
        cols.map (migrated added fnull val)
  | [], _ => rfl
  | c :: cs, sel => by
    cases hc : added c with
    | some v =>
      have hsel : selectOf added (c :: cs) = selectOf added cs := by
        simp [selectOf, hc]
      have ih := apply_go added fnull val cs sel
      simp only [adaptGo, hc, hsel, apply, List.map_cons, applyFill, migrated] at ih ⊢
      rw [ih]
    | none =>
      have hsel : selectOf added (c :: cs) = c :: selectOf added cs := by
        simp [selectOf, hc]
      have ih := apply_go added fnull val cs (sel ++ [c])
      have hlist : (sel ++ [c]).map val ++ (selectOf added cs).map val =
          sel.map val ++ val c :: (selectOf added cs).map val := by simp
      rw [hlist] at ih
      simp only [apply] at ih
      cases hf : fnull c <;>
        simp [adaptGo, hc, hsel, apply, applyFill, migrated, hf, ih]

/-- **D8 (a row copied from an older source).** For every table and every plan data: reading the
selected columns of a source row and applying the fill list gives, column by column in target
order, exactly what the caught-up migrations would have made of that row – the constant of an
added column, NULL for a `false` in a column a data migration clears, the source value
otherwise. No column is shifted, however many columns are added in between. With no plan data
this is the unchanged row. -/
theorem adapt_apply_spec (added : Col → Option Val) (fnull : Col → Bool) (val : Col → Val)
    (cols : List Col) :
    apply (adaptGo added fnull cols []) ((selectOf added cols).map val) =
      cols.map (migrated added fnull val) := by
  simpa using apply_go added fnull val cols []

theorem adapt_identity (val : Col → Val) (cols : List Col) :
    apply (adaptGo (fun _ => none) (fun _ => false) cols []) (cols.map val) = cols.map val := by
  have h := adapt_apply_spec (fun _ => none) (fun _ => false) val cols
  have hs : selectOf (fun _ => none) cols = cols := List.filter_eq_self.mpr (fun _ _ => rfl)
  have hm : migrated (fun _ => none) (fun _ => false) val = val := funext (fun _ => rfl)
  rw [hs, hm] at h
  exact h

/-! ## 5. Target state after a failure -/

inductive WriteStart where
  | notStarted | started | unknown
deriving DecidableEq

/-- Result of the look-up: object count, or the target could not be asked. -/
inductive Probe where
  | count (n : Nat)
  | failed

inductive TargetState where
  | untouched | rolledBack | committed (n : Nat) | unclear (n : Nat) | unknown
deriving DecidableEq

/-- `target_state_after_failure`. -/
def targetState (start : WriteStart) (probe : Probe) : TargetState :=
  if start = .notStarted then .untouched
  else
    match probe, start with
    | .count 0, _ => .rolledBack
    | .count n, .started => .committed n
    | .count n, _ => .unclear n
    | .failed, _ => .unknown

/-- **D9.** "Rolled back" is only reported when the target was looked up and found empty;
"committed" only when the write had started and objects were found; "untouched" only when
nothing was written. A target that could not be asked is never called unchanged. -/
theorem target_state_spec (start : WriteStart) (probe : Probe) :
    (targetState start probe = .rolledBack ↔ (start ≠ .notStarted ∧ probe = .count 0)) ∧
      (targetState start probe = .untouched ↔ start = .notStarted) ∧
      (∀ n, targetState start probe = .committed n ↔ (start = .started ∧ probe = .count n ∧ n ≠ 0)) := by
  cases start <;> cases probe with
  | failed => simp [targetState]
  | count n => cases n <;> simp [targetState]

/-! ## 6. Checksums -/

/-- The bytes `row_hash` feeds into SHA-256 for one cell: `0` for NULL, `1`, the length and the
bytes for a value. -/
def encCell : Option (List Nat) → List Nat
  | none => [0]
  | some s => 1 :: s.length :: s

def encRow : List (Option (List Nat)) → List Nat
  | [] => []
  | c :: cs => encCell c ++ encRow cs

/-- **D10.** Two rows give the same hash input only if they are the same row: NULL and the empty
string differ, and no cell boundary can move (`["ab","c"]` vs `["a","bc"]`). Differences
between source and target therefore always reach SHA-256. -/
theorem enc_row_injective : ∀ (a b : List (Option (List Nat))), encRow a = encRow b → a = b
  | [], [], _ => rfl
  | [], c :: cs, h => by cases c <;> simp [encRow, encCell] at h
  | c :: cs, [], h => by cases c <;> simp [encRow, encCell] at h
  | c :: cs, d :: ds, h => by
    cases c with
    | none =>
      cases d with
      | none =>
        have ht : encRow cs = encRow ds := by simpa [encRow, encCell] using h
        rw [enc_row_injective cs ds ht]
      | some s => simp [encRow, encCell] at h
    | some s =>
      cases d with
      | none => simp [encRow, encCell] at h
      | some s' =>
        have h' : s.length = s'.length ∧ s ++ encRow cs = s' ++ encRow ds := by
          simpa [encRow, encCell] using h
        obtain ⟨hs, ht⟩ := List.append_inj h'.2 h'.1
        rw [hs, enc_row_injective cs ds ht]

/-- A row hash as far as `TableHash` looks at it: the 256-bit value and its first 16 bytes. -/
structure RowHash where
  bits : Nat
  low : Nat

structure TableHash where
  xor : Nat
  sum : Nat
  rows : Nat
deriving DecidableEq

/-- `TableHash::add` (`wrapping_add` on `u128`). -/
def TableHash.add (h : TableHash) (r : RowHash) : TableHash :=
  { xor := h.xor ^^^ r.bits
    sum := (h.sum + r.low) % 340282366920938463463374607431768211456
    rows := h.rows + 1 }

theorem add_comm' (h : TableHash) (a b : RowHash) : (h.add a).add b = (h.add b).add a := by
  unfold TableHash.add
  have hx : h.xor ^^^ a.bits ^^^ b.bits = h.xor ^^^ b.bits ^^^ a.bits := by
    rw [Nat.xor_assoc, Nat.xor_comm a.bits b.bits, ← Nat.xor_assoc]
  have hsum : ((h.sum + a.low) % 340282366920938463463374607431768211456 + b.low) %
        340282366920938463463374607431768211456 =
      ((h.sum + b.low) % 340282366920938463463374607431768211456 + a.low) %
        340282366920938463463374607431768211456 := by omega
  simp only [hx, hsum]

/-- **D11.** The table checksum does not depend on the order in which the rows are read (the
databases sort text keys differently): any reordering of the same rows gives the same state. -/
theorem table_hash_order_independent (h : TableHash) (l1 l2 : List RowHash) (hp : l1.Perm l2) :
    l1.foldl TableHash.add h = l2.foldl TableHash.add h := by
  induction hp generalizing h with
  | nil => rfl
  | cons x _ ih => simp only [List.foldl_cons]; exact ih _
  | swap x y l => simp only [List.foldl_cons]; rw [add_comm']
  | trans _ _ ih1 ih2 => rw [ih1, ih2]

/-! ## 7. The sample of `pick_sample` -/

/-- `i * (live.len() - 1) / (n - 1)`. -/
def sampleIdx (len n i : Nat) : Nat := i * (len - 1) / (n - 1)

/-- **D12.** For a sample of `n ≥ 2` out of more than `n` documents: every index is in range, the
first document and the last one are in the sample, and the indices are strictly increasing (no
document twice; `dedup` removes nothing). No division by zero. -/
theorem sample_idx_spec (len n : Nat) (hn : 2 ≤ n) (hlen : n < len) :
    sampleIdx len n 0 = 0 ∧ sampleIdx len n (n - 1) = len - 1 ∧
      (∀ i, i < n → sampleIdx len n i < len) ∧
      (∀ i, i + 1 < n → sampleIdx len n i < sampleIdx len n (i + 1)) := by
  have hd : 0 < n - 1 := by omega
  have hL : n - 1 ≤ len - 1 := by omega
  have hlast : sampleIdx len n (n - 1) = len - 1 := by
    unfold sampleIdx
    exact Nat.mul_div_cancel_left _ hd
  refine ⟨by simp [sampleIdx], hlast, ?_, ?_⟩
  · intro i hi
    have hle : i * (len - 1) ≤ (n - 1) * (len - 1) := Nat.mul_le_mul_right _ (by omega)
    have h1 : sampleIdx len n i ≤ sampleIdx len n (n - 1) := by
      unfold sampleIdx
      exact Nat.div_le_div_right hle
    omega
  · intro i _
    have hstep : i * (len - 1) + (n - 1) ≤ (i + 1) * (len - 1) := by
      rw [Nat.succ_mul]; omega
    have h1 : (i * (len - 1) + (n - 1)) / (n - 1) ≤ (i + 1) * (len - 1) / (n - 1) :=
      Nat.div_le_div_right hstep
    have h2 : (i * (len - 1) + (n - 1)) / (n - 1) = i * (len - 1) / (n - 1) + 1 :=
      Nat.add_div_right _ hd
    unfold sampleIdx
    omega

end PaperRustProof.Dbmigrate

#print axioms PaperRustProof.Dbmigrate.check_ok_iff
#print axioms PaperRustProof.Dbmigrate.future_migration_is_unknown
#print axioms PaperRustProof.Dbmigrate.unknown_row_is_refused
#print axioms PaperRustProof.Dbmigrate.plan_spec
#print axioms PaperRustProof.Dbmigrate.recorded_once
#print axioms PaperRustProof.Dbmigrate.second_run_plans_nothing
#print axioms PaperRustProof.Dbmigrate.precheck_sound
#print axioms PaperRustProof.Dbmigrate.last_recorded_spec
#print axioms PaperRustProof.Dbmigrate.adapt_apply_spec
#print axioms PaperRustProof.Dbmigrate.adapt_identity
#print axioms PaperRustProof.Dbmigrate.target_state_spec
#print axioms PaperRustProof.Dbmigrate.enc_row_injective
#print axioms PaperRustProof.Dbmigrate.table_hash_order_independent
#print axioms PaperRustProof.Dbmigrate.sample_idx_spec
