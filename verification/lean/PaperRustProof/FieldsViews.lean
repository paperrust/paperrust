/-
  PaperRustProof.FieldsViews — crate `pl-fields-views`
  (custom fields, saved views, share links, share link bundles)

  Rust code modelled (function by function):

  * crates/pl-fields-views/src/fields.rs
      `check_int` (maximum is checked before minimum), `choice_int`
  * crates/pl-fields-views/src/saved_views.rs
      `validate_rules` (filter rules, all-or-nothing, errors keyed by index),
      `insert_rules` (`*rt as i16`),
      `visible_ids` / `apply_visibility` / `update_legacy` (legacy visibility lists),
      `unique_violation`, `create_inner` (owner default, uniqueness),
      `update_inner` (who may change owner / permissions, uniqueness check, row write)
  * crates/pl-fields-views/src/custom_fields.rs
      `check_select`, `check_currency`, `validate` (the `validate()` part: which check runs),
      `update_inner` (merge of request and locked row), the `id as i32` binds
  * crates/pl-fields-views/src/bundles.rs
      `validate_document_ids`, `validate_expiration_days` + `expiration_for`,
      `mark_pending` / `restore_build_state` / `rebuild_flow`
  * crates/pl-fields-views/src/bundle_task.rs
      `is_safe_slug` (byte rule), with `shim.rs::RANDOM_STRING_CHARS`

  Modelling assumptions:

  * SQL tables are lists of rows, a query is a function on the list. Requests run one after the
    other (the write paths hold a transaction with row lock / advisory lock; concurrency is not
    modelled here).
  * Strings are abstract: a name is a natural number (equal number = equal string), a label is
    represented by its length, a slug by its list of bytes.
  * JSON values are reduced to the cases the code distinguishes (`Extra`, `Cur`, `Lbl`); the two
    views `sel` / `cur` of one `extra_data` value are carried side by side.
  * Rust `for` loops over a list are written as structural recursion in the same order.
  * `BTreeSet<i64>` is a list used only through membership and (for the duplicate check) through
    the number of distinct elements.
  * `as i16` / `as i32` are modelled as two's-complement wrap-around.
  * chrono limits in `expiration_for`: `TimeDelta::try_days` accepts |days| <= 106751991167
    (i64 milliseconds); the largest representable instant is the parameter `maxT`.
  * The random option ids (`get_random_string(16)`) are only modelled as "an id is present".
-/

namespace PaperRustProof.FieldsViews

/-! ## 1. Integer fields (`fields.rs`) -/

/-- `check_int(v, Some(lo), Some(hi))` after a successful `parse_int` (value `i`). -/
def checkInt (i lo hi : Int) : Option Int :=
  if i > hi then none else if i < lo then none else some i

/-- `check_int(v, Some(lo), None)`. -/
def checkIntMin (i lo : Int) : Option Int :=
  if i < lo then none else some i

/-- `choice_int(x, 0..=50)`: `parsed` is the integer the key parses to canonically. -/
def choiceInt (parsed : Option Int) : Option Int :=
  match parsed with
  | some i => if 0 ≤ i ∧ i ≤ 50 then some i else none
  | none => none

/-- `x as i16`. -/
def wrap16 (x : Int) : Int := (x + 32768) % 65536 - 32768

/-- `x as i32`. -/
def wrap32 (x : Int) : Int := (x + 2147483648) % 4294967296 - 2147483648

/-- V1: `check_int` accepts exactly the values inside the bounds and returns them unchanged. -/
theorem check_int_spec (i lo hi r : Int) :
    checkInt i lo hi = some r ↔ (r = i ∧ lo ≤ i ∧ i ≤ hi) := by
  unfold checkInt
  constructor
  · intro h
    by_cases h1 : i > hi
    · simp [h1] at h
    · by_cases h2 : i < lo
      · simp [h1, h2] at h
      · simp [h1, h2] at h
        exact ⟨by omega, by omega, by omega⟩
  · intro ⟨e, a, b⟩
    have h1 : ¬ i > hi := by omega
    have h2 : ¬ i < lo := by omega
    simp [h1, h2, e]

/-- V2: a rule type that passed `choice_int` is stored unchanged by `*rt as i16`. -/
theorem rule_type_storable (p : Option Int) (i : Int) (h : choiceInt p = some i) :
    0 ≤ i ∧ i ≤ 50 ∧ wrap16 i = i := by
  cases p with
  | none => simp [choiceInt] at h
  | some j =>
    by_cases hj : 0 ≤ j ∧ j ≤ 50
    · simp [choiceInt, hj] at h
      subst h
      refine ⟨hj.1, hj.2, ?_⟩
      unfold wrap16
      omega
    · simp [choiceInt, hj] at h

/-- V3: an id that fits the `int4` column is not changed by `id as i32`
    (`custom_fields.rs`: the binds run after `load` found the row, so the id is a column value). -/
theorem id_cast_exact (id : Int) (h1 : -2147483648 ≤ id) (h2 : id ≤ 2147483647) :
    wrap32 id = id := by
  unfold wrap32
  omega

/-! ## 2. Filter rules of a saved view (`saved_views.rs::validate_rules`) -/

/-- One element of `filter_rules` as the loop sees it. -/
structure Item where
  isObj : Bool
  /-- `rule_type`: `none` = missing, null or not an integer key -/
  ruleType : Option Int
  /-- result of `char_field(.., "value", ..)`: no error -/
  valueOk : Bool
  value : Option Nat

/-- A validated rule `(rule_type, value)`. -/
structure Rule where
  rt : Int
  value : Option Nat

/-- Loop body: `Some(rule)` if the item produced no error. -/
def itemCheck (it : Item) : Option Rule :=
  if it.isObj = false then none
  else match choiceInt it.ruleType with
    | some i => if it.valueOk = true then some ⟨i, it.value⟩ else none
    | none => none

/-- The loop: `(out, errs)` where `errs` holds the indexes of failing items. -/
def rulesLoop : List Item → Nat → List Rule × List Nat
  | [], _ => ([], [])
  | it :: rest, idx =>
    match itemCheck it with
    | some r => (r :: (rulesLoop rest (idx + 1)).1, (rulesLoop rest (idx + 1)).2)
    | none => ((rulesLoop rest (idx + 1)).1, idx :: (rulesLoop rest (idx + 1)).2)

/-- `validate_rules` for a list: `Ok(out)` or `Err(indexes)`. -/
def validateRules (items : List Item) : Except (List Nat) (List Rule) :=
  if (rulesLoop items 0).2 = [] then .ok (rulesLoop items 0).1 else .error (rulesLoop items 0).2

theorem itemCheck_rt (it : Item) (r : Rule) (h : itemCheck it = some r) :
    0 ≤ r.rt ∧ r.rt ≤ 50 ∧ wrap16 r.rt = r.rt := by
  unfold itemCheck at h
  by_cases ho : it.isObj = false
  · simp [ho] at h
  · cases hc : choiceInt it.ruleType with
    | none => simp [ho, hc] at h
    | some i =>
      by_cases hv : it.valueOk = true
      · simp [ho, hc, hv] at h
        subst h
        exact rule_type_storable _ _ hc
      · simp [ho, hc, hv] at h

theorem rulesLoop_len (l : List Item) : ∀ idx,
    (rulesLoop l idx).1.length + (rulesLoop l idx).2.length = l.length := by
  induction l with
  | nil => intro idx; simp [rulesLoop]
  | cons it rest ih =>
    intro idx
    have := ih (idx + 1)
    cases h : itemCheck it with
    | some r => simp only [rulesLoop, h, List.length_cons]; omega
    | none => simp only [rulesLoop, h, List.length_cons]; omega

theorem rulesLoop_out (l : List Item) : ∀ idx r, r ∈ (rulesLoop l idx).1 →
    0 ≤ r.rt ∧ r.rt ≤ 50 ∧ wrap16 r.rt = r.rt := by
  induction l with
  | nil => intro idx r h; simp [rulesLoop] at h
  | cons it rest ih =>
    intro idx r h
    cases hc : itemCheck it with
    | some r0 =>
      simp only [rulesLoop, hc, List.mem_cons] at h
      cases h with
      | inl e => subst e; exact itemCheck_rt it r hc
      | inr h => exact ih _ r h
    | none =>
      simp only [rulesLoop, hc] at h
      exact ih _ r h

theorem rulesLoop_errs (l : List Item) : ∀ idx i,
    i ∈ (rulesLoop l idx).2 ↔ ∃ k it, l[k]? = some it ∧ itemCheck it = none ∧ i = idx + k := by
  induction l with
  | nil => intro idx i; simp [rulesLoop]
  | cons it rest ih =>
    intro idx i
    cases hc : itemCheck it with
    | some r =>
      simp only [rulesLoop, hc]
      rw [ih]
      constructor
      · intro ⟨k, it', hk, hn, hi⟩
        exact ⟨k + 1, it', by simpa using hk, hn, by omega⟩
      · intro ⟨k, it', hk, hn, hi⟩
        cases k with
        | zero =>
          simp at hk
          subst hk
          rw [hc] at hn
          cases hn
        | succ k => exact ⟨k, it', by simpa using hk, hn, by omega⟩
    | none =>
      simp only [rulesLoop, hc, List.mem_cons]
      rw [ih]
      constructor
      · intro h
        cases h with
        | inl e => exact ⟨0, it, by simp, hc, by omega⟩
        | inr h =>
          have ⟨k, it', hk, hn, hi⟩ := h
          exact ⟨k + 1, it', by simpa using hk, hn, by omega⟩
      · intro ⟨k, it', hk, hn, hi⟩
        cases k with
        | zero => left; omega
        | succ k => right; exact ⟨k, it', by simpa using hk, hn, by omega⟩

/-- R1: accepted rules are complete (one rule per item, none dropped) and every rule type is in
    0..50, so the `as i16` in `insert_rules` stores it unchanged. -/
theorem rules_ok_complete (items : List Item) (out : List Rule)
    (h : validateRules items = .ok out) :
    out.length = items.length ∧ ∀ r, r ∈ out → 0 ≤ r.rt ∧ r.rt ≤ 50 ∧ wrap16 r.rt = r.rt := by
  unfold validateRules at h
  by_cases he : (rulesLoop items 0).2 = []
  · simp [he] at h
    subst h
    have hl := rulesLoop_len items 0
    rw [he] at hl
    exact ⟨by simpa using hl, fun r hr => rulesLoop_out items 0 r hr⟩
  · simp [he] at h

/-- R2: the request is refused exactly when some item is invalid, and the reported indexes are
    exactly the positions of the invalid items (nothing is stored partially). -/
theorem rules_err_exact (items : List Item) (errs : List Nat)
    (h : validateRules items = .error errs) :
    errs ≠ [] ∧ ∀ i, i ∈ errs ↔ ∃ it, items[i]? = some it ∧ itemCheck it = none := by
  unfold validateRules at h
  by_cases he : (rulesLoop items 0).2 = []
  · simp [he] at h
  · simp [he] at h
    subst h
    refine ⟨he, ?_⟩
    intro i
    rw [rulesLoop_errs]
    constructor
    · intro ⟨k, it, hk, hn, hi⟩
      have : i = k := by omega
      subst this
      exact ⟨it, hk, hn⟩
    · intro ⟨it, hk, hn⟩
      exact ⟨i, it, hk, hn, by omega⟩

/-! ## 3. Legacy visibility lists (`visible_ids`, `apply_visibility`) -/

/-- `BTreeSet::insert`. -/
def ins (x : Nat) (s : List Nat) : List Nat := if x ∈ s then s else x :: s

/-- `BTreeSet::remove`. -/
def del (x : Nat) (s : List Nat) : List Nat := s.filter (fun y => y != x)

/-- The loop body of `apply_visibility` for one list and its flag. -/
def flag (id : Nat) (f : Option Bool) (s : List Nat) : List Nat :=
  match f with
  | some true => ins id s
  | some false => del id s
  | none => s

/-- `apply_visibility`: `d` / `s` are the results of `visible_ids` for the two lists
    (`none` = a value upstream fails on). Result `none` = nothing is written (500, rollback). -/
def applyVis (d s : Option (List Nat)) (id : Nat) (dash side : Option Bool) :
    Option (List Nat × List Nat) :=
  match d, s with
  | some d, some s => some (flag id dash d, flag id side s)
  | _, _ => none

theorem mem_ins (x id : Nat) (s : List Nat) : x ∈ ins id s ↔ x = id ∨ x ∈ s := by
  unfold ins
  by_cases h : id ∈ s
  · simp only [h, ite_true]
    constructor
    · intro hx; exact Or.inr hx
    · intro hx
      cases hx with
      | inl e => subst e; exact h
      | inr hx => exact hx
  · simp [h]

theorem mem_del (x id : Nat) (s : List Nat) : x ∈ del id s ↔ x ∈ s ∧ x ≠ id := by
  simp [del, List.mem_filter]

theorem mem_flag (x id : Nat) (f : Option Bool) (s : List Nat) :
    x ∈ flag id f s ↔ (f = some true ∧ x = id) ∨ (x ∈ s ∧ ¬ (f = some false ∧ x = id)) := by
  cases f with
  | none => simp [flag]
  | some b =>
    cases b with
    | true =>
      simp only [flag, mem_ins]
      constructor
      · intro h
        cases h with
        | inl e => exact Or.inl ⟨trivial, e⟩
        | inr h => exact Or.inr ⟨h, by simp⟩
      · intro h
        cases h with
        | inl h => exact Or.inl h.2
        | inr h => exact Or.inr h.1
    | false =>
      simp only [flag, mem_del]
      constructor
      · intro h
        exact Or.inr ⟨h.1, fun hh => h.2 hh.2⟩
      · intro h
        cases h with
        | inl h => simp at h
        | inr h => exact ⟨h.1, fun e => h.2 ⟨trivial, e⟩⟩

/-- P1: what `show_on_dashboard` / `show_in_sidebar` do to the two lists: `true` puts the view
    in, `false` takes it out, absent leaves the list as it was; no other view id is added or
    lost, and each flag touches only its own list. -/
theorem visibility_spec (d s d' s' : List Nat) (id : Nat) (dash side : Option Bool)
    (h : applyVis (some d) (some s) id dash side = some (d', s')) :
    (dash = some true → id ∈ d') ∧ (dash = some false → id ∉ d') ∧ (dash = none → d' = d) ∧
    (side = some true → id ∈ s') ∧ (side = some false → id ∉ s') ∧ (side = none → s' = s) ∧
    (∀ x, x ≠ id → (x ∈ d' ↔ x ∈ d)) ∧ (∀ x, x ≠ id → (x ∈ s' ↔ x ∈ s)) := by
  simp only [applyVis, Option.some.injEq, Prod.mk.injEq] at h
  have ⟨hd, hs⟩ := h
  subst hd
  subst hs
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro e; exact (mem_flag _ _ _ _).mpr (Or.inl ⟨e, rfl⟩)
  · intro e hm
    rw [mem_flag] at hm
    cases hm with
    | inl hm => rw [e] at hm; simp at hm
    | inr hm => exact hm.2 ⟨e, rfl⟩
  · intro e; subst e; rfl
  · intro e; exact (mem_flag _ _ _ _).mpr (Or.inl ⟨e, rfl⟩)
  · intro e hm
    rw [mem_flag] at hm
    cases hm with
    | inl hm => rw [e] at hm; simp at hm
    | inr hm => exact hm.2 ⟨e, rfl⟩
  · intro e; subst e; rfl
  · intro x hx
    rw [mem_flag]
    constructor
    · intro hm
      cases hm with
      | inl hm => exact absurd hm.2 hx
      | inr hm => exact hm.1
    · intro hm; exact Or.inr ⟨hm, fun hh => hx hh.2⟩
  · intro x hx
    rw [mem_flag]
    constructor
    · intro hm
      cases hm with
      | inl hm => exact absurd hm.2 hx
      | inr hm => exact hm.1
    · intro hm; exact Or.inr ⟨hm, fun hh => hx hh.2⟩

/-- P2: if one of the two stored lists is unreadable, nothing is computed (the caller answers
    500 and the transaction is rolled back); the readable list is not rewritten either. -/
theorem visibility_unreadable (d s : Option (List Nat)) (id : Nat) (dash side : Option Bool)
    (h : d = none ∨ s = none) : applyVis d s id dash side = none := by
  cases h with
  | inl h => subst h; rfl
  | inr h => subst h; cases d <;> rfl

/-! ## 4. Saved views: owner / name uniqueness and who may change the owner -/

structure View where
  id : Nat
  name : Nat
  owner : Option Nat
deriving DecidableEq

/-- `unique_violation`: `name = $1 AND owner_id IS NOT DISTINCT FROM $2 AND id <> $3`. -/
def clash (tbl : List View) (name : Nat) (owner : Option Nat) (excl : Option Nat) : Bool :=
  tbl.any (fun v => decide (v.name = name) && decide (v.owner = owner) && decide (some v.id ≠ excl))

/-- No two different views share (owner, name). -/
def Unique (tbl : List View) : Prop :=
  ∀ a, a ∈ tbl → ∀ b, b ∈ tbl → a.id ≠ b.id → ¬ (a.name = b.name ∧ a.owner = b.owner)

/-- `create_inner`: owner from the request, else the requesting user. -/
def createOwner (ownerInReq : Option (Option Nat)) (user : Nat) : Option Nat :=
  match ownerInReq with
  | some o => o
  | none => some user

/-- `create_inner`: uniqueness check, then insert. -/
def createView (tbl : List View) (newId name : Nat) (owner : Option Nat) : Option (List View) :=
  if clash tbl name owner none then none else some (tbl ++ [⟨newId, name, owner⟩])

/-- Validated attributes of an update that matter here. -/
structure Upd where
  name : Option Nat
  /-- `Some(o)` = `owner` is in the request (o may be null) -/
  owner : Option (Option Nat)
  setPerms : Bool

/-- The permission rule at the top of `update_inner`. -/
def allowed (su : Bool) (user : Nat) (inst : View) (u : Upd) : Bool :=
  let ownerChanges := match u.owner with
    | some o => decide (o ≠ inst.owner)
    | none => false
  !((ownerChanges || u.setPerms) &&
    !(su || decide (inst.owner = some user) || decide (inst.owner = none)))

/-- The `UPDATE documents_savedview … WHERE id = inst.id` on one row. -/
def writeRow (inst : View) (u : Upd) (v : View) : View :=
  if v.id = inst.id then ⟨v.id, u.name.getD v.name, u.owner.getD v.owner⟩ else v

/-- `update_inner`: `none` = refused (403 / 400, rollback); else the new table and whether the
    permissions were rewritten. -/
def updateView (tbl : List View) (su : Bool) (user : Nat) (inst : View) (u : Upd) :
    Option (List View × Bool) :=
  if allowed su user inst u = false then none
  else match u.owner with
    | some o =>
      if clash tbl (u.name.getD inst.name) o (some inst.id) then none
      else some (tbl.map (writeRow inst u), u.setPerms)
    | none => some (tbl.map (writeRow inst u), u.setPerms)

theorem clash_false (tbl : List View) (name : Nat) (owner : Option Nat) (excl : Option Nat)
    (h : ¬ clash tbl name owner excl = true) :
    ∀ v, v ∈ tbl → some v.id ≠ excl → ¬ (v.name = name ∧ v.owner = owner) := by
  intro v hv hx ⟨e1, e2⟩
  apply h
  unfold clash
  rw [List.any_eq_true]
  exact ⟨v, hv, by simp [e1, e2, hx]⟩

/-- S1: creating a view keeps (owner, name) unique. -/
theorem create_keeps_unique (tbl tbl' : List View) (newId name : Nat) (owner : Option Nat)
    (hu : Unique tbl) (h : createView tbl newId name owner = some tbl') : Unique tbl' := by
  unfold createView at h
  by_cases hc : clash tbl name owner none = true
  · simp [hc] at h
  · have hno := clash_false tbl name owner none hc
    simp [hc] at h
    subst h
    intro a ha b hb hne ⟨hn, ho⟩
    simp only [List.mem_append, List.mem_singleton] at ha hb
    cases ha with
    | inl ha =>
      cases hb with
      | inl hb => exact hu a ha b hb hne ⟨hn, ho⟩
      | inr hb => subst hb; exact hno a ha (by simp) ⟨hn, ho⟩
    | inr ha =>
      subst ha
      cases hb with
      | inl hb => exact hno b hb (by simp) ⟨hn.symm, ho.symm⟩
      | inr hb => subst hb; exact hne rfl

/-- S2: a user who is neither superuser nor owner of an owned view cannot change its owner and
    cannot rewrite its permissions: every accepted update leaves both as they were. -/
theorem foreign_user_cannot_take_over (tbl tbl' : List View) (user o : Nat) (inst : View)
    (u : Upd) (p : Bool) (hio : inst.owner = some o) (hne : o ≠ user)
    (h : updateView tbl false user inst u = some (tbl', p)) :
    p = false ∧ (writeRow inst u inst).owner = inst.owner := by
  unfold updateView at h
  by_cases ha : allowed false user inst u = false
  · simp [ha] at h
  · have hk : u.setPerms = false ∧ (u.owner = none ∨ u.owner = some (some o)) := by
      cases hs : u.setPerms <;> cases hw : u.owner <;>
        simp_all [allowed]
    have hp : p = false := by
      cases hw : u.owner with
      | none => simp [ha, hw] at h; rw [← h.2]; exact hk.1
      | some x =>
        simp only [ha, hw] at h
        by_cases hc : clash tbl (u.name.getD inst.name) x (some inst.id) = true
        · simp [hc] at h
        · simp [hc] at h; rw [← h.2]; exact hk.1
    refine ⟨hp, ?_⟩
    cases hk.2 with
    | inl e => simp [writeRow, e]
    | inr e => simp [writeRow, e, hio]

theorem writeRow_id (inst : View) (u : Upd) (v : View) : (writeRow inst u v).id = v.id := by
  unfold writeRow
  by_cases h : v.id = inst.id <;> simp [h]

/-- S3: an update that carries `owner` keeps (owner, name) unique. -/
theorem update_with_owner_keeps_unique (tbl tbl' : List View) (su : Bool) (user : Nat)
    (inst : View) (u : Upd) (o : Option Nat) (p : Bool)
    (hu : Unique tbl) (hkey : ∀ v, v ∈ tbl → v.id = inst.id → v = inst)
    (ho : u.owner = some o)
    (h : updateView tbl su user inst u = some (tbl', p)) : Unique tbl' := by
  unfold updateView at h
  by_cases ha : allowed su user inst u = false
  · simp [ha] at h
  · simp only [ha, ho] at h
    by_cases hc : clash tbl (u.name.getD inst.name) o (some inst.id) = true
    · simp [hc] at h
    · have hno := clash_false tbl _ o (some inst.id) hc
      simp [hc] at h
      have ht := h.1
      subst ht
      intro a' ha' b' hb' hne hsame
      have ⟨a, hat, ea⟩ := List.mem_map.mp ha'
      have ⟨b, hbt, eb⟩ := List.mem_map.mp hb'
      subst ea
      subst eb
      rw [writeRow_id, writeRow_id] at hne
      by_cases ia : a.id = inst.id
      · by_cases ib : b.id = inst.id
        · exact hne (ia.trans ib.symm)
        · have e := hkey a hat ia
          subst e
          have hb2 : writeRow a u b = b := by simp [writeRow, ib]
          have ha2 : writeRow a u a = ⟨a.id, u.name.getD a.name, o⟩ := by simp [writeRow, ho]
          rw [hb2, ha2] at hsame
          exact hno b hbt (by simpa using ib) ⟨hsame.1.symm, hsame.2.symm⟩
      · by_cases ib : b.id = inst.id
        · have e := hkey b hbt ib
          subst e
          have ha2 : writeRow b u a = a := by simp [writeRow, ia]
          have hb2 : writeRow b u b = ⟨b.id, u.name.getD b.name, o⟩ := by simp [writeRow, ho]
          rw [hb2, ha2] at hsame
          exact hno a hat (by simpa using ia) ⟨hsame.1, hsame.2⟩
        · have ha2 : writeRow inst u a = a := by simp [writeRow, ia]
          have hb2 : writeRow inst u b = b := by simp [writeRow, ib]
          rw [ha2, hb2] at hsame
          exact hu a hat b hbt hne hsame

/-! ## 5. Custom fields: `check_select`, `check_currency`, `validate`, merge on update -/

/-- `option.get("label")` of one select option. -/
inductive Lbl
  | missing
  /-- a value `len()` fails on (number, bool, null) -/
  | nolen
  | len (n : Nat)
deriving DecidableEq

structure Opt where
  isObj : Bool
  label : Lbl
  hasId : Bool
deriving DecidableEq

/-- `extra_data` as `check_select` sees it. -/
inductive Extra
  /-- null, number, bool: `"select_options" in x` raises -/
  | scalar
  /-- container without the key -/
  | noKey
  /-- list / string containing the key: indexing raises -/
  | otherWithKey
  /-- object whose `select_options` is not a list -/
  | keyNotList
  | opts (l : List Opt)
deriving DecidableEq

/-- `extra_data` as `check_currency` sees it. -/
inductive Cur
  | scalar
  | noKey
  | otherWithKey
  | null
  /-- string of this length -/
  | str (n : Nat)
  | nonStr
deriving DecidableEq

inductive Check
  | ok
  | invalid
  | crash
deriving DecidableEq

/-- The label loop of `check_select` (stops at the first failing option). -/
def labels : List Opt → Check
  | [] => .ok
  | o :: rest =>
    if o.isObj = false then .crash
    else match o.label with
      | .missing => .invalid
      | .nolen => .crash
      | .len 0 => .invalid
      | .len (_ + 1) => labels rest

/-- The id loop of `check_select`. -/
def assignIds (l : List Opt) : List Opt :=
  l.map (fun o => if o.isObj = true ∧ o.hasId = false then { o with hasId := true } else o)

/-- `check_select` for a present `extra_data` (the absent case is in `validate`). -/
def checkSelect : Extra → Check × Extra
  | .scalar => (.crash, .scalar)
  | .noKey => (.invalid, .noKey)
  | .otherWithKey => (.crash, .otherWithKey)
  | .keyNotList => (.invalid, .keyNotList)
  | .opts [] => (.invalid, .opts [])
  | .opts (o :: r) =>
    match labels (o :: r) with
    | .ok => (.ok, .opts (assignIds (o :: r)))
    | .invalid => (.invalid, .opts (o :: r))
    | .crash => (.crash, .opts (o :: r))

/-- `check_currency`. -/
def checkCurrency : Cur → Check
  | .scalar => .crash
  | .noKey => .ok
  | .otherWithKey => .crash
  | .null => .ok
  | .str n => if n > 0 ∧ n ≠ 3 then .invalid else .ok
  | .nonStr => .invalid

/-- An option the frontend can show: an object with a non-empty label. -/
def GoodOpt (o : Opt) : Prop := o.isObj = true ∧ ∃ n, o.label = .len (n + 1)

theorem labels_ok : ∀ l, labels l = .ok → ∀ o, o ∈ l → GoodOpt o := by
  intro l
  induction l with
  | nil => intro _ o ho; simp at ho
  | cons o rest ih =>
    intro h p hp
    cases hobj : o.isObj with
    | false => simp [labels, hobj] at h
    | true =>
      cases hl : o.label with
      | missing => simp [labels, hobj, hl] at h
      | nolen => simp [labels, hobj, hl] at h
      | len n =>
        cases n with
        | zero => simp [labels, hobj, hl] at h
        | succ n =>
          simp [labels, hobj, hl] at h
          cases List.mem_cons.mp hp with
          | inl e => subst e; exact ⟨hobj, n, hl⟩
          | inr hm => exact ih h p hm

theorem assign_good (l : List Opt) (hg : ∀ o, o ∈ l → GoodOpt o) :
    ∀ o, o ∈ assignIds l → GoodOpt o ∧ o.hasId = true := by
  intro o ho
  have ⟨o0, h0, e⟩ := List.mem_map.mp ho
  have g := hg o0 h0
  by_cases hc : o0.isObj = true ∧ o0.hasId = false
  · simp only [hc, and_self, ite_true] at e
    subst e
    exact ⟨⟨rfl, g.2⟩, rfl⟩
  · simp only [hc, ite_false] at e
    subst e
    refine ⟨g, ?_⟩
    cases hh : o0.hasId with
    | true => rfl
    | false => exact absurd ⟨g.1, hh⟩ hc

/-- C1: `check_select` answers Ok only for a non-empty list of options that all have a non-empty
    label; afterwards every option carries an id and the list has the same length. -/
theorem select_ok_spec (e e' : Extra) (h : checkSelect e = (.ok, e')) :
    ∃ l, e = .opts l ∧ l ≠ [] ∧ (∀ o, o ∈ l → GoodOpt o) ∧ e' = .opts (assignIds l) ∧
      (assignIds l).length = l.length ∧ ∀ o, o ∈ assignIds l → GoodOpt o ∧ o.hasId = true := by
  cases e with
  | scalar => simp [checkSelect] at h
  | noKey => simp [checkSelect] at h
  | otherWithKey => simp [checkSelect] at h
  | keyNotList => simp [checkSelect] at h
  | opts l =>
    cases l with
    | nil => simp [checkSelect] at h
    | cons o r =>
      cases hc : labels (o :: r) with
      | ok =>
        simp [checkSelect, hc] at h
        have hg := labels_ok _ hc
        exact ⟨o :: r, rfl, by simp, hg, h.symm, by simp [assignIds], assign_good _ hg⟩
      | invalid => simp [checkSelect, hc] at h
      | crash => simp [checkSelect, hc] at h

/-- The data types the `validate()` step distinguishes. -/
inductive DT
  | select
  | monetary
  | other
deriving DecidableEq

/-- The two views of one `extra_data` JSON value. -/
structure ExtraV where
  sel : Extra
  cur : Cur
deriving DecidableEq

structure Field where
  ty : DT
  extra : ExtraV
deriving DecidableEq

/-- `validate()` part of `custom_fields.rs::validate`: which check runs, and the (possibly
    id-completed) `extra_data` that goes on. `instTy` = type of the existing field (update). -/
def validate (reqTy instTy : Option DT) (reqExtra : Option ExtraV) : Check × Option ExtraV :=
  if reqTy = some .select ∨ instTy = some .select then
    match reqExtra with
    | none => (.invalid, none)
    | some v => ((checkSelect v.sel).1, some ⟨(checkSelect v.sel).2, v.cur⟩)
  else if reqTy = some .monetary then
    match reqExtra with
    | some v => (checkCurrency v.cur, some v)
    | none => (.ok, none)
  else (.ok, reqExtra)

/-- JSON null (stored when `extra_data` is absent on create). -/
def nullExtra : ExtraV := ⟨.scalar, .scalar⟩

/-- `create_inner`. -/
def createField (ty : DT) (reqExtra : Option ExtraV) : Option Field :=
  match validate (some ty) none reqExtra with
  | (.ok, ex) => some ⟨ty, ex.getD nullExtra⟩
  | _ => none

/-- `update_inner`: validation against the locked row, then the merge. -/
def updateField (inst : Field) (reqTy : Option DT) (reqExtra : Option ExtraV) : Option Field :=
  match validate reqTy (some inst.ty) reqExtra with
  | (.ok, ex) => some ⟨reqTy.getD inst.ty, ex.getD inst.extra⟩
  | _ => none

/-- A stored select field has a usable option list. -/
def Good (f : Field) : Prop :=
  f.ty = .select →
    ∃ l, f.extra.sel = .opts l ∧ l ≠ [] ∧ ∀ o, o ∈ l → GoodOpt o ∧ o.hasId = true

theorem validate_select (reqTy instTy : Option DT) (reqExtra ex : Option ExtraV)
    (hs : reqTy = some .select ∨ instTy = some .select)
    (h : validate reqTy instTy reqExtra = (.ok, ex)) :
    ∃ v l, ex = some v ∧ v.sel = .opts l ∧ l ≠ [] ∧ ∀ o, o ∈ l → GoodOpt o ∧ o.hasId = true := by
  unfold validate at h
  simp only [hs, ite_true] at h
  cases reqExtra with
  | none => simp at h
  | some v =>
    simp only [Prod.mk.injEq] at h
    have ⟨h1, h2⟩ := h
    have hp : checkSelect v.sel = (.ok, (checkSelect v.sel).2) := by
      rw [← h1]
    have ⟨l, _, _, _, e', _, hall⟩ := select_ok_spec _ _ hp
    subst h2
    refine ⟨_, assignIds l, rfl, e', ?_, hall⟩
    intro hnil
    have hlen : (assignIds l).length = l.length := by simp [assignIds]
    rw [hnil] at hlen
    have : l = [] := List.length_eq_zero_iff.mp hlen.symm
    contradiction

/-- C2: every created field of type select has a non-empty option list with non-empty labels and
    ids. -/
theorem create_select_good (ty : DT) (reqExtra : Option ExtraV) (f : Field)
    (h : createField ty reqExtra = some f) : Good f := by
  intro hty
  unfold createField at h
  cases hv : validate (some ty) none reqExtra with
  | mk c ex =>
    rw [hv] at h
    cases c with
    | ok =>
      simp at h
      subst h
      simp at hty
      subst hty
      have ⟨v, l, e1, e2, e3, e4⟩ := validate_select _ _ _ _ (Or.inl rfl) hv
      subst e1
      exact ⟨l, e2, e3, e4⟩
    | invalid => simp at h
    | crash => simp at h

/-- C3: whatever the stored field looked like before, after an accepted PUT/PATCH a field of
    type select has a non-empty option list with non-empty labels and ids. -/
theorem update_select_good (inst : Field) (reqTy : Option DT) (reqExtra : Option ExtraV)
    (f : Field) (h : updateField inst reqTy reqExtra = some f) : Good f := by
  intro hty
  unfold updateField at h
  cases hv : validate reqTy (some inst.ty) reqExtra with
  | mk c ex =>
    rw [hv] at h
    cases c with
    | ok =>
      simp at h
      subst h
      simp at hty
      have hs : reqTy = some .select ∨ some inst.ty = some .select := by
        cases reqTy with
        | none => right; simpa using hty
        | some t => left; simpa using hty
      have ⟨v, l, e1, e2, e3, e4⟩ := validate_select _ _ _ _ hs hv
      subst e1
      exact ⟨l, e2, e3, e4⟩
    | invalid => simp at h
    | crash => simp at h

/-- C4: a monetary field created with a string `default_currency` has it empty or exactly three
    characters long. -/
theorem create_monetary_currency (v : ExtraV) (f : Field) (n : Nat)
    (h : createField .monetary (some v) = some f) (hc : v.cur = .str n) : n = 0 ∨ n = 3 := by
  unfold createField validate at h
  simp at h
  cases hk : checkCurrency v.cur with
  | ok =>
    rw [hc] at hk
    unfold checkCurrency at hk
    by_cases hn : n > 0 ∧ n ≠ 3
    · simp [hn] at hk
    · omega
  | invalid => simp [hk] at h
  | crash => simp [hk] at h

/- Documented limits (same behaviour as upstream; proved here so nobody relies on more than the
   code gives). -/
namespace Limit

/-- A rename **without** `owner` in the request is not checked for (owner, name) uniqueness:
    view 2 takes the name of view 1 of the same owner and both rows exist afterwards. -/
theorem rename_without_owner_duplicates :
    updateView [⟨1, 10, some 5⟩, ⟨2, 20, some 5⟩] false 5 ⟨2, 20, some 5⟩ ⟨some 10, none, false⟩
      = some ([⟨1, 10, some 5⟩, ⟨2, 10, some 5⟩], false) := by
  decide

/-- PATCH of `extra_data` alone on a monetary field skips the currency check (it runs only when
    `data_type: "monetary"` is in the same request): a 4-character currency is stored. -/
theorem monetary_patch_skips_check :
    updateField ⟨.monetary, ⟨.noKey, .noKey⟩⟩ none (some ⟨.noKey, .str 4⟩)
      = some ⟨.monetary, ⟨.noKey, .str 4⟩⟩ := by
  decide

end Limit

/-! ## 6. Share link bundles: `document_ids`, expiry, rebuild -/

/-- The item loop of `validate_document_ids` (`none` = null or not an integer). -/
def collectIds : List (Option Int) → Option (List Int)
  | [] => some []
  | x :: xs =>
    match x, collectIds xs with
    | some i, some r => if i < 1 then none else some (i :: r)
    | _, _ => none

/-- Number of distinct elements (`BTreeSet::len` after `collect`). -/
def distinctLen : List Int → Nat
  | [] => 0
  | x :: xs => if x ∈ xs then distinctLen xs else distinctLen xs + 1

/-- `validate_document_ids` for a list value. -/
def validateDocIds (items : List (Option Int)) : Option (List Int) :=
  match items with
  | [] => none
  | _ :: _ =>
    match collectIds items with
    | none => none
    | some ids => if distinctLen ids ≠ ids.length then none else some ids

theorem collect_spec : ∀ (items : List (Option Int)) (ids : List Int),
    collectIds items = some ids → ids.length = items.length ∧ ∀ i, i ∈ ids → 1 ≤ i := by
  intro items
  induction items with
  | nil => intro ids h; simp [collectIds] at h; subst h; simp
  | cons x xs ih =>
    intro ids h
    cases x with
    | none => simp [collectIds] at h
    | some i =>
      cases hr : collectIds xs with
      | none => simp [collectIds, hr] at h
      | some r =>
        by_cases hi : i < 1
        · simp [collectIds, hr, hi] at h
        · simp [collectIds, hr, hi] at h
          subst h
          have ⟨l1, l2⟩ := ih r hr
          refine ⟨by simp [l1], ?_⟩
          intro j hj
          cases List.mem_cons.mp hj with
          | inl e => omega
          | inr hm => exact l2 j hm

theorem distinctLen_le : ∀ l : List Int, distinctLen l ≤ l.length := by
  intro l
  induction l with
  | nil => simp [distinctLen]
  | cons x xs ih =>
    by_cases h : x ∈ xs
    · simp only [distinctLen, h, ite_true, List.length_cons]; omega
    · simp only [distinctLen, h, ite_false, List.length_cons]; omega

theorem distinct_nodup : ∀ l : List Int, distinctLen l = l.length → l.Pairwise (· ≠ ·) := by
  intro l
  induction l with
  | nil => intro _; exact List.Pairwise.nil
  | cons x xs ih =>
    intro h
    by_cases hx : x ∈ xs
    · simp only [distinctLen, hx, ite_true, List.length_cons] at h
      have := distinctLen_le xs
      omega
    · simp only [distinctLen, hx, ite_false, List.length_cons] at h
      refine List.Pairwise.cons ?_ (ih (by omega))
      intro y hy e
      subst e
      exact hx hy

/-- B1: an accepted `document_ids` list is non-empty, keeps every element of the request, holds
    only ids >= 1 and no id twice. -/
theorem document_ids_spec (items : List (Option Int)) (ids : List Int)
    (h : validateDocIds items = some ids) :
    ids ≠ [] ∧ ids.length = items.length ∧ (∀ i, i ∈ ids → 1 ≤ i) ∧ ids.Pairwise (· ≠ ·) := by
  cases items with
  | nil => simp [validateDocIds] at h
  | cons x xs =>
    cases hc : collectIds (x :: xs) with
    | none => simp [validateDocIds, hc] at h
    | some r =>
      by_cases hd : distinctLen r ≠ r.length
      · simp [validateDocIds, hc, hd] at h
      · simp [validateDocIds, hc, hd] at h
        subst h
        have ⟨l1, l2⟩ := collect_spec _ _ hc
        refine ⟨?_, l1, l2, distinct_nodup r (by omega)⟩
        intro e
        rw [e] at l1
        simp at l1

/-- `expiration_for(now, days)` in seconds; outer `none` = error answer. `maxT` is the largest
    instant chrono can represent. -/
def expirationFor (maxT now : Int) : Option Int → Option (Option Int)
  | none => some none
  | some d =>
    if d = 0 then some none
    else if -106751991167 ≤ d ∧ d ≤ 106751991167 ∧ now + d * 86400 ≤ maxT then
      some (some (now + d * 86400))
    else none

/-- B2: for every `expiration_days` the validation lets through (1..=36500) the expiry is
    computed without error and lies after the creation time, as long as the clock is at least
    100 years before chrono's end of time. -/
theorem expiration_ok (maxT now d r : Int)
    (hv : checkInt d 1 36500 = some r) (hnow : now + 36500 * 86400 ≤ maxT) :
    expirationFor maxT now (some r) = some (some (now + r * 86400)) ∧ now < now + r * 86400 := by
  have ⟨e, h1, h2⟩ := (check_int_spec d 1 36500 r).mp hv
  subst e
  have h0 : ¬ r = 0 := by omega
  have hc : -106751991167 ≤ r ∧ r ≤ 106751991167 ∧ now + r * 86400 ≤ maxT := by
    refine ⟨by omega, by omega, by omega⟩
  refine ⟨?_, by omega⟩
  simp [expirationFor, h0, hc]

inductive Status
  | pending
  | processing
  | ready
  | failed
deriving DecidableEq

/-- The build columns of a bundle row. -/
structure BState where
  status : Status
  lastError : Option Nat
  size : Option Nat
  builtAt : Option Nat
deriving DecidableEq

inductive Outcome
  | ok
  | processing
  | gone
  | enqueueFailed
deriving DecidableEq

/-- `restore_build_state`: `UPDATE … WHERE id = $1 AND status = 'pending'`. -/
def restore (row : Option BState) (prev : BState) : Option BState :=
  match row with
  | some b => if b.status = .pending then some prev else some b
  | none => none

/-- `rebuild_flow` on the row of one bundle: `mark_pending`, then `enqueue`, restore on failure.
    `orphaned` = result of `processing_is_orphaned`, `enqueueOk` = the task was queued. -/
def rebuildFlow (row : Option BState) (orphaned enqueueOk : Bool) : Outcome × Option BState :=
  match row with
  | none => (.gone, none)
  | some prev =>
    if prev.status = .processing ∧ orphaned = false then (.processing, some prev)
    else
      if enqueueOk = true then (.ok, some ⟨.pending, none, none, none⟩)
      else (.enqueueFailed, restore (some ⟨.pending, none, none, none⟩) prev)

/-- B3: a rebuild either queues the task and leaves the bundle `pending` with cleared build
    fields, or it changes nothing at all (bundle being processed, bundle gone, task not queued:
    the previous status, error, size and build time are back). A bundle is never left `pending`
    without a queued task by this path. -/
theorem rebuild_all_or_nothing (row : Option BState) (orphaned enqueueOk : Bool) :
    ((rebuildFlow row orphaned enqueueOk).1 = .ok ∧ enqueueOk = true ∧
       (rebuildFlow row orphaned enqueueOk).2 = some ⟨.pending, none, none, none⟩) ∨
    ((rebuildFlow row orphaned enqueueOk).1 ≠ .ok ∧
       (rebuildFlow row orphaned enqueueOk).2 = row) := by
  cases row with
  | none => right; simp [rebuildFlow]
  | some prev =>
    by_cases hp : prev.status = .processing ∧ orphaned = false
    · right; simp [rebuildFlow, hp]
    · cases enqueueOk with
      | true => left; simp [rebuildFlow, hp]
      | false => right; simp [rebuildFlow, hp, restore]

/-- B4: a bundle that a live task is processing is never reset by a rebuild request. -/
theorem rebuild_refuses_live_processing (b : BState) (enqueueOk : Bool)
    (h : b.status = .processing) :
    rebuildFlow (some b) false enqueueOk = (.processing, some b) := by
  simp [rebuildFlow, h]

/-- The byte rule of `is_safe_slug`: ASCII letter, digit or `_`. -/
def safeByte (b : Nat) : Bool :=
  (decide (48 ≤ b) && decide (b ≤ 57)) || (decide (65 ≤ b) && decide (b ≤ 90)) ||
  (decide (97 ≤ b) && decide (b ≤ 122)) || decide (b = 95)

/-- `is_safe_slug` without the Windows device name test. -/
def safeSlug (s : List Nat) : Bool :=
  !s.isEmpty && decide (s.length ≤ 50) && s.all safeByte

/-- `RANDOM_STRING_CHARS`: a-z, A-Z, 0-9. -/
def randomChar (b : Nat) : Prop := (97 ≤ b ∧ b ≤ 122) ∨ (65 ≤ b ∧ b ≤ 90) ∨ (48 ≤ b ∧ b ≤ 57)

/-- B5: a safe slug has no path separator, dot, colon or NUL in it, and every slug the API
    creates (`get_random_string(50)`) is a safe slug. -/
theorem slug_rules (s : List Nat) :
    (safeSlug s = true → ∀ b, b ∈ s → b ≠ 47 ∧ b ≠ 92 ∧ b ≠ 46 ∧ b ≠ 58 ∧ b ≠ 0) ∧
    (s.length = 50 → (∀ b, b ∈ s → randomChar b) → safeSlug s = true) := by
  constructor
  · intro h b hb
    simp only [safeSlug, Bool.and_eq_true, List.all_eq_true] at h
    have hs := h.2 b hb
    simp only [safeByte, Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq] at hs
    omega
  · intro hl hall
    simp only [safeSlug, Bool.and_eq_true, List.all_eq_true]
    refine ⟨⟨?_, by simp [hl]⟩, ?_⟩
    · cases s with
      | nil => simp at hl
      | cons _ _ => simp
    · intro b hb
      have hr := hall b hb
      unfold randomChar at hr
      simp only [safeByte, Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq]
      omega

#print axioms check_int_spec
#print axioms rule_type_storable
#print axioms id_cast_exact
#print axioms rules_ok_complete
#print axioms rules_err_exact
#print axioms visibility_spec
#print axioms visibility_unreadable
#print axioms create_keeps_unique
#print axioms foreign_user_cannot_take_over
#print axioms update_with_owner_keeps_unique
#print axioms select_ok_spec
#print axioms create_select_good
#print axioms update_select_good
#print axioms create_monetary_currency
#print axioms Limit.rename_without_owner_duplicates
#print axioms Limit.monetary_patch_skips_check
#print axioms document_ids_spec
#print axioms expiration_ok
#print axioms rebuild_all_or_nothing
#print axioms rebuild_refuses_live_processing
#print axioms slug_rules

end PaperRustProof.FieldsViews
