/-
  pl-automation: PaperRust area "Automatik" (`/rs/api/v2/automation`).

  Rust code modelled (crates/pl-automation/src):
  * dryrun.rs    `apply_gate`, `apply_mode`, `apply_kwargs`, `pick_trigger`, the limits in `dry_run`
  * runs.rs      `list` (cursor paging, `LIMIT` of the query, `may_filter_by_document`), `document_ref`
  * export.rs    `invert_trigger`, `bare_trigger` (way back to paperless-ngx)
  * mailflow.rs  `bind_to_rule`
  * suggest.rs   `cache_put`

  Modelling assumptions:
  * `paperrust_workflow_run` for one workflow (and result/document filter) is the list of its row
    ids in `ORDER BY id DESC`, i.e. strictly descending (`id` is the primary key). The table does not
    change while a client pages through it.
  * How a trigger matches a document is taken from pl-matching (`workflow.rs`, not part of this
    crate): tags "any of" / "all of" / "none of", a foreign key "is" / "one of" / "none of", sources
    "empty list or contains", file name filter "unset or fnmatch". Ids are at least 1.
  * The stored `sources` of a trigger are distinct values out of 1..4 (pl-workflows
    `Kind::MultiChoice` validates and de-duplicates them).
  * The consumption rule of the workflow API (pl-workflows `trigger_validate`, identical upstream)
    is restated here, as the file must be self-contained.
-/

namespace PaperRustProof.Automation

/-! ## 1. `POST /workflows/{id}/apply`: who may run what (dryrun.rs) -/

inductive GateErr | forbidden | notEnabled | forbiddenTrigger
deriving DecidableEq

/-- `apply_gate`; trigger 5 = "Manual". -/
def applyGate (ownsAll enabled : Bool) (trigger : Nat) (changeWorkflow : Bool) : Option GateErr :=
  if !ownsAll then some .forbidden
  else if !enabled then some .notEnabled
  else if trigger ≠ 5 ∧ changeWorkflow = false then some .forbiddenTrigger
  else none

/-- `apply_mode`: (`filter_documents`, `match_trigger`); trigger 1 = ingestion. -/
def applyMode (trigger : Nat) : Bool × Option Nat :=
  if trigger = 1 then (false, none) else (true, some trigger)

/-- **Gate:** the run is queued only for an owner of all documents (or superuser), an enabled
workflow, and - unless the trigger is "Manual" - a user with `change_workflow`. -/
theorem apply_gate_spec (ownsAll enabled : Bool) (trigger : Nat) (changeWorkflow : Bool) :
    applyGate ownsAll enabled trigger changeWorkflow = none ↔
      ownsAll = true ∧ enabled = true ∧ (trigger = 5 ∨ changeWorkflow = true) := by
  unfold applyGate
  cases ownsAll <;> cases enabled <;> cases changeWorkflow <;> by_cases h : trigger = 5 <;> simp [h]

/-- **Actions without the trigger's filter need `change_workflow`:** the only mode that runs the
actions on the chosen documents unfiltered (ingestion trigger) never passes the gate without it;
every other mode re-checks the filters of exactly the requested trigger type in the worker. -/
theorem unfiltered_run_needs_change_workflow (ownsAll enabled : Bool) (trigger : Nat) (changeWorkflow : Bool)
    (hg : applyGate ownsAll enabled trigger changeWorkflow = none) :
    ((applyMode trigger).1 = false → changeWorkflow = true) ∧
    ((applyMode trigger).1 = true → (applyMode trigger).2 = some trigger) := by
  obtain ⟨_, _, h⟩ := (apply_gate_spec _ _ _ _).mp hg
  unfold applyMode
  by_cases h1 : trigger = 1
  · have hc : changeWorkflow = true := by
      rcases h with h | h
      · omega
      · exact h
    simp [h1, hc]
  · simp [h1]

/-- `pick_trigger`: `types` = trigger types of the workflow in order; `none` = error. -/
def pickTrigger (types : List Nat) (requested : Option Nat) : Option Nat :=
  if types.isEmpty then none
  else
    match requested with
    | some t => if t ∈ types then some t else none
    | none => some ((types.find? (fun t => t != 1)).getD 1)

/-- **The trigger used is one the workflow has:** a requested type is taken as is or refused; without
a request the first non-ingestion trigger is taken, ingestion only if the workflow has nothing else. -/
theorem pick_trigger_spec (types : List Nat) (requested : Option Nat) (t : Nat)
    (h : pickTrigger types requested = some t) :
    t ∈ types ∧ (∀ q, requested = some q → t = q) ∧ (requested = none → t = 1 → ∀ x ∈ types, x = 1) := by
  unfold pickTrigger at h
  by_cases he : types.isEmpty = true
  · rw [ite_eq_left he] at h; cases h
  · rw [ite_eq_right he] at h
    cases requested with
    | some q =>
      by_cases hq : q ∈ types
      · simp only [ite_eq_left hq, Option.some.injEq] at h
        subst h
        exact ⟨hq, fun q' hq' => (by cases hq'; rfl), fun hn => (by cases hn)⟩
      · simp [hq] at h
    | none =>
      have ht : (types.find? (fun t => t != 1)).getD 1 = t := by simpa using h
      cases hf : types.find? (fun t => t != 1) with
      | some x =>
        rw [hf] at ht
        have hx : x = t := ht
        subst hx
        have hne := List.find?_some hf
        refine ⟨List.mem_of_find?_eq_some hf, fun q hq => (by cases hq), fun _ h1 => ?_⟩
        exact absurd h1 (by simpa using hne)
      | none =>
        rw [hf] at ht
        have h1 : t = 1 := ht.symm
        subst h1
        have hall : ∀ x ∈ types, x = 1 := by
          intro x hx
          have := List.find?_eq_none.mp hf x hx
          simpa using this
        refine ⟨?_, fun q hq => (by cases hq), fun _ _ => hall⟩
        cases types with
        | nil => simp at he
        | cons a as => have := hall a (by simp); subst this; simp

/-- The document counts of a dry run: an explicit list is refused above 200, otherwise the newest
`limit` documents (1..200); with the AI condition checked at most 10. `none` = request refused. -/
def dryRunDocs (explicit : Option Nat) (limit visible : Nat) (aiChecked : Bool) : Option Nat :=
  if limit < 1 ∨ 200 < limit then none
  else
    match explicit with
    | some n => if 200 < n then none else if aiChecked ∧ 10 < min n visible then none else some (min n visible)
    | none => if aiChecked ∧ 10 < min limit visible then none else some (min limit visible)

/-- **Dry run is bounded:** never more than 200 documents are evaluated, never more than 10 with the
AI condition (one model call per document). -/
theorem dry_run_bounded (explicit : Option Nat) (limit visible : Nat) (aiChecked : Bool) (n : Nat)
    (h : dryRunDocs explicit limit visible aiChecked = some n) : n ≤ 200 ∧ (aiChecked = true → n ≤ 10) := by
  unfold dryRunDocs at h
  split at h
  · cases h
  · cases explicit with
    | some e =>
      simp only at h
      split at h
      · cases h
      · split at h
        · cases h
        · have : min e visible = n := by simpa using h
          rename_i h1 h2 h3
          refine ⟨by omega, fun ha => ?_⟩
          have := Classical.not_and_iff_not_or_not.mp h3
          rcases this with h4 | h4
          · exact absurd ha h4
          · omega
    | none =>
      simp only at h
      split at h
      · cases h
      · have : min limit visible = n := by simpa using h
        rename_i h1 h3
        refine ⟨by omega, fun ha => ?_⟩
        have := Classical.not_and_iff_not_or_not.mp h3
        rcases this with h4 | h4
        · exact absurd ha h4
        · omega

/-! ## 2. Paging through the run history (runs.rs `list`) -/

/-- `($2::bigint IS NULL OR r.id < $2)`. -/
def below (c : Option Nat) (r : Nat) : Bool :=
  match c with
  | none => true
  | some x => decide (r < x)

/-- `rows.last()` of the returned page. -/
def lastOf : List Nat → Option Nat
  | [] => none
  | [x] => some x
  | _ :: y :: t => lastOf (y :: t)

/-- One request, as the code does it: fetch `limit + 1` rows below the cursor (`LIMIT 0` when the
document filter is not allowed), show the first `limit`, and hand out the id of the last shown row
as `next_cursor` if a further row was fetched. -/
def pageSql (rows : List Nat) (c : Option Nat) (limit : Nat) (filterOk : Bool) : List Nat × Option Nat :=
  let fetched := (rows.filter (below c)).take (if filterOk then limit + 1 else 0)
  (fetched.take limit, if fetched.length > limit then lastOf (fetched.take limit) else none)

/-- The same without the intermediate `limit + 1`. -/
def page (rows : List Nat) (c : Option Nat) (limit : Nat) : List Nat × Option Nat :=
  ((rows.filter (below c)).take limit,
   if (rows.filter (below c)).length > limit then lastOf ((rows.filter (below c)).take limit) else none)

theorem pageSql_eq_page (rows : List Nat) (c : Option Nat) (limit : Nat) :
    pageSql rows c limit true = page rows c limit := by
  unfold pageSql page
  simp only [ite_true, List.take_take, List.length_take]
  have hmin : min limit (limit + 1) = limit := by omega
  rw [hmin]
  by_cases h : (rows.filter (below c)).length > limit
  · rw [ite_eq_left h, ite_eq_left (by omega)]
  · rw [ite_eq_right h, ite_eq_right (by omega)]

/-- The client follows `next_cursor` until there is none (at most `fuel` requests). -/
def walk (rows : List Nat) (limit : Nat) : Nat → Option Nat → List Nat
  | 0, _ => []
  | f + 1, c =>
    match (pageSql rows c limit true).2 with
    | none => (pageSql rows c limit true).1
    | some n => (pageSql rows c limit true).1 ++ walk rows limit f (some n)

theorem lastOf_mem : ∀ (a : List Nat) (x : Nat), lastOf a = some x → x ∈ a
  | [], _, h => by simp [lastOf] at h
  | [y], x, h => by simp [lastOf] at h; simp [h]
  | _ :: z :: t, x, h => List.mem_cons_of_mem _ (lastOf_mem (z :: t) x h)

theorem lastOf_some : ∀ (a : List Nat), a ≠ [] → ∃ x, lastOf a = some x
  | [], h => absurd rfl h
  | [y], _ => ⟨y, rfl⟩
  | _ :: z :: t, _ => lastOf_some (z :: t) (by simp)

/-- In a strictly descending list, "everything below the last element of a prefix" is the rest. -/
theorem filter_after_last : ∀ (a b : List Nat) (x : Nat), List.Pairwise (· > ·) (a ++ b) → lastOf a = some x →
    (a ++ b).filter (fun r => decide (r < x)) = b
  | [], _, _, _, h => by simp [lastOf] at h
  | [y], b, x, hp, h => by
    have hx : y = x := by simpa [lastOf] using h
    subst hx
    have hb : ∀ r ∈ b, y > r := (List.pairwise_cons.mp hp).1
    show (y :: b).filter (fun r => decide (r < y)) = b
    rw [List.filter_cons_of_neg (by simp)]
    exact List.filter_eq_self.mpr (fun r hr => by simpa using hb r hr)
  | y :: z :: t, b, x, hp, h => by
    have hp' := List.pairwise_cons.mp hp
    have hxm : x ∈ z :: t := lastOf_mem (z :: t) x h
    have hyx : y > x := hp'.1 x (List.mem_append_left _ hxm)
    show (y :: (z :: t ++ b)).filter (fun r => decide (r < x)) = b
    rw [List.filter_cons_of_neg (by simp; omega)]
    exact filter_after_last (z :: t) b x hp'.2 h

theorem walk_all (rows : List Nat) (limit : Nat) (hd : List.Pairwise (· > ·) rows) (hl : 1 ≤ limit) :
    ∀ (f : Nat) (c : Option Nat), (rows.filter (below c)).length < f →
      walk rows limit f c = rows.filter (below c)
  | 0, _, h => by omega
  | f + 1, c, h => by
    unfold walk
    rw [pageSql_eq_page]
    unfold page
    by_cases hm : (rows.filter (below c)).length > limit
    · simp only [ite_eq_left hm]
      have hne : (rows.filter (below c)).take limit ≠ [] := by
        intro he
        have := congrArg List.length he
        simp only [List.length_take, List.length_nil] at this
        omega
      obtain ⟨x, hx⟩ := lastOf_some _ hne
      simp only [hx]
      have hsplit := List.take_append_drop limit (rows.filter (below c))
      have hpm : List.Pairwise (· > ·) ((rows.filter (below c)).take limit ++ (rows.filter (below c)).drop limit) := by
        rw [hsplit]; exact hd.filter _
      have hrest := filter_after_last _ _ x hpm hx
      rw [hsplit] at hrest
      have hxm : x ∈ rows.filter (below c) := List.mem_of_mem_take (lastOf_mem _ x hx)
      have hxc : below c x = true := (List.mem_filter.mp hxm).2
      have hnext : rows.filter (below (some x)) = (rows.filter (below c)).drop limit := by
        rw [← hrest, List.filter_filter]
        apply List.filter_congr
        intro r _
        cases c with
        | none => simp [below]
        | some cc =>
          simp only [below, decide_eq_true_eq] at hxc
          simp only [below]
          by_cases hr : r < x
          · simp [hr]; omega
          · simp [hr]
      have hlen : (rows.filter (below (some x))).length < f := by
        rw [hnext, List.length_drop]; omega
      rw [walk_all rows limit hd hl f (some x) hlen, hnext]
      exact hsplit
    · simp only [ite_eq_right hm]
      exact List.take_of_length_le (by omega)

/-- **Paging shows every run exactly once:** following `next_cursor` from the first page returns all
runs, in order, none twice and none missing; no page is longer than `limit`. -/
theorem paging_complete (rows : List Nat) (limit : Nat) (hd : List.Pairwise (· > ·) rows) (hl : 1 ≤ limit) :
    walk rows limit (rows.length + 1) none = rows ∧
    ∀ c, (pageSql rows c limit true).1.length ≤ limit := by
  have hall : rows.filter (below none) = rows := List.filter_eq_self.mpr (fun _ _ => rfl)
  constructor
  · have := walk_all rows limit hd hl (rows.length + 1) none (by rw [hall]; omega)
    rw [this, hall]
  · intro c
    rw [pageSql_eq_page]
    exact List.length_take_le _ _

/-- **A filter on a document the user may not see answers like "no runs" (PR-008):** no row and no
cursor, whatever the history contains. -/
theorem hidden_document_filter (rows : List Nat) (c : Option Nat) (limit : Nat) :
    pageSql rows c limit false = pageSql [] c limit true := by
  simp [pageSql]

/-- `document_ref`: `none` = JSON `null`, `some none` = `{"id": null, "hidden": true}`,
`some (some id)` = id and title. `shown` = documents the user may see. -/
def documentRef (doc : Option Nat) (shown : List Nat) : Option (Option Nat) :=
  match doc with
  | none => none
  | some d => if d ∈ shown then some (some d) else some none

/-- **Hidden documents stay anonymous:** an id (and title) is only given for a document the user may see. -/
theorem document_ref_spec (doc : Option Nat) (shown : List Nat) (i : Nat)
    (h : documentRef doc shown = some (some i)) : i ∈ shown ∧ doc = some i := by
  cases doc with
  | none => simp [documentRef] at h
  | some d =>
    by_cases hd : d ∈ shown
    · have : d = i := by simpa [documentRef, hd] using h
      subst this; exact ⟨hd, rfl⟩
    · simp [documentRef, hd] at h

/-! ## 3. Way back to paperless-ngx: inverting a condition (export.rs `invert_trigger`) -/

/-- pl-matching: "has any of these tags" (empty list = no condition). -/
def hasAny (v tags : List Nat) : Bool := v.isEmpty || v.any (fun t => tags.contains t)
/-- "has all of these tags". -/
def hasAll (v tags : List Nat) : Bool := v.isEmpty || v.all (fun t => tags.contains t)
/-- "has none of these tags". -/
def hasNot (v tags : List Nat) : Bool := !(v.any (fun t => tags.contains t))

/-- **Tags:** the pairs `invert_trigger` swaps are exact opposites for every document: "any of v" /
"none of v", and "all of [t]" (one tag only) / "none of [t]". -/
theorem invert_tags (v tags : List Nat) (hv : v ≠ []) (t : Nat) :
    hasNot v tags = !hasAny v tags ∧ hasAny v tags = !hasNot v tags ∧ hasNot [t] tags = !hasAll [t] tags := by
  have he : v.isEmpty = false := by cases v <;> simp_all
  simp [hasNot, hasAny, hasAll, he]

/-- Sharpness: "all of" two tags is not the opposite of "none of" them (the code refuses it). -/
theorem all_of_two_not_invertible : hasNot [1, 2] [1] = false ∧ hasAll [1, 2] [1] = false := by decide

/-- pl-matching `fk_ok`: correspondent / document type / storage path "is c". -/
def fkExact (c : Nat) (cid : Option Nat) : Bool := cid == some c
/-- "is one of v" (empty list = no condition). -/
def fkAny (v : List Nat) (cid : Option Nat) : Bool :=
  v.isEmpty || (match cid with | some c => v.contains c | none => false)
/-- "is none of v". -/
def fkNot (v : List Nat) (cid : Option Nat) : Bool :=
  !(match cid with | some c => v.contains c | none => false)

/-- **Correspondent, document type, storage path:** "is c" / "none of [c]", "one of v" / "none of v"
are exact opposites for every document (also one without a correspondent). -/
theorem invert_fk (v : List Nat) (hv : v ≠ []) (c : Nat) (cid : Option Nat) :
    fkNot [c] cid = !fkExact c cid ∧ fkNot v cid = !fkAny v cid ∧ fkAny v cid = !fkNot v cid := by
  have he : v.isEmpty = false := by cases v <;> simp_all
  cases cid with
  | none => simp [fkNot, fkExact, fkAny, he]
  | some x =>
    simp only [fkNot, fkExact, fkAny, he, Bool.false_or, Bool.not_not, and_self, and_true]
    by_cases hx : x = c
    · subst hx; simp
    · simp [hx]

/-- pl-matching: the source filter of a consumption trigger (empty = every source). -/
def srcMatch (s : List Nat) (src : Nat) : Bool := s.isEmpty || s.contains src

def allSources : List Nat := [1, 2, 3, 4]

/-- `SOURCES_ALL` without the trigger's sources. -/
def rest (s : List Nat) : List Nat := allSources.filter (fun x => !s.contains x)

/-- The sources part of `invert_trigger`: a condition only if `0 < len < 4`. -/
def invertSources (s : List Nat) : Option (List Nat) :=
  if !s.isEmpty && decide (s.length < 4) then some (rest s) else none

theorem four_members (s : List Nat) (h1 : 1 ∈ s) (h2 : 2 ∈ s) (h3 : 3 ∈ s) (h4 : 4 ∈ s) : 4 ≤ s.length := by
  have e1 := List.length_erase_of_mem h1
  have m2 : 2 ∈ s.erase 1 := (List.mem_erase_of_ne (by decide)).mpr h2
  have m3 : 3 ∈ s.erase 1 := (List.mem_erase_of_ne (by decide)).mpr h3
  have m4 : 4 ∈ s.erase 1 := (List.mem_erase_of_ne (by decide)).mpr h4
  have e2 := List.length_erase_of_mem m2
  have m3' : 3 ∈ (s.erase 1).erase 2 := (List.mem_erase_of_ne (by decide)).mpr m3
  have m4' : 4 ∈ (s.erase 1).erase 2 := (List.mem_erase_of_ne (by decide)).mpr m4
  have e3 := List.length_erase_of_mem m3'
  have m4'' : 4 ∈ ((s.erase 1).erase 2).erase 3 := (List.mem_erase_of_ne (by decide)).mpr m4'
  have p1 := List.length_pos_of_mem h1
  have p2 := List.length_pos_of_mem m2
  have p3 := List.length_pos_of_mem m3'
  have p4 := List.length_pos_of_mem m4''
  omega

theorem nodup_subset_length : ∀ (l s : List Nat), s.Nodup → (∀ x ∈ s, x ∈ l) → s.length ≤ l.length
  | [], s, _, h => by
    cases s with
    | nil => exact Nat.le_refl _
    | cons a _ => exact absurd (h a (by simp)) (by simp)
  | a :: l, s, hnd, h => by
    have ih := nodup_subset_length l (s.erase a) (hnd.erase a) (fun x hx => by
      obtain ⟨hne, hm⟩ := (hnd.mem_erase_iff).mp hx
      rcases List.mem_cons.mp (h x hm) with e | e
      · exact absurd e hne
      · exact e)
    simp only [List.length_cons]
    by_cases ha : a ∈ s
    · have h1 := List.length_erase_of_mem ha
      have h2 := List.length_pos_of_mem ha
      omega
    · rw [List.erase_of_not_mem ha] at ih; omega

/-- **Sources of a consumption trigger:** when the export turns the source filter around, the new
filter matches exactly the sources the old one did not; when it reports "no condition", the old
filter matched every source (so the "else" branch can never run). The second part needs the stored
sources to be distinct values out of 1..4. -/
theorem invert_sources (s : List Nat) :
    (∀ r, invertSources s = some r → ∀ src ∈ allSources, srcMatch r src = !srcMatch s src) ∧
    (s.Nodup → (∀ x ∈ s, x ∈ allSources) → invertSources s = none → ∀ src ∈ allSources, srcMatch s src = true) := by
  constructor
  · intro r h src hsrc
    unfold invertSources at h
    by_cases hc : (!s.isEmpty && decide (s.length < 4)) = true
    · rw [ite_eq_left hc] at h
      have hr : rest s = r := by simpa using h
      subst hr
      simp only [Bool.and_eq_true, Bool.not_eq_true', decide_eq_true_eq] at hc
      obtain ⟨hne, hlen⟩ := hc
      have hmiss : ∃ y ∈ allSources, y ∉ s := by
        apply Classical.byContradiction
        intro hall
        have hin : ∀ y ∈ allSources, y ∈ s := fun y hy => Classical.byContradiction (fun hn => hall ⟨y, hy, hn⟩)
        have := four_members s (hin 1 (by decide)) (hin 2 (by decide)) (hin 3 (by decide)) (hin 4 (by decide))
        omega
      obtain ⟨y, hy, hys⟩ := hmiss
      have hrne : (rest s).isEmpty = false := by
        have : y ∈ rest s := List.mem_filter.mpr ⟨hy, by simp [hys]⟩
        cases hr : rest s with
        | nil => rw [hr] at this; cases this
        | cons _ _ => rfl
      simp only [srcMatch, hrne, hne, Bool.false_or]
      by_cases hs : src ∈ s
      · have : src ∉ rest s := fun hm => by
          have := (List.mem_filter.mp hm).2
          simp [hs] at this
        simp [hs, this]
      · have : src ∈ rest s := List.mem_filter.mpr ⟨hsrc, by simp [hs]⟩
        simp [hs, this]
    · rw [ite_eq_right hc] at h; cases h
  · intro hnd hsub h src hsrc
    unfold invertSources at h
    by_cases hc : (!s.isEmpty && decide (s.length < 4)) = true
    · rw [ite_eq_left hc] at h; cases h
    · simp only [Bool.and_eq_true, Bool.not_eq_true', decide_eq_true_eq, not_and, Nat.not_lt] at hc
      by_cases he : s.isEmpty = true
      · simp [srcMatch, he]
      · have hlen := hc (by simpa using he)
        have hin : src ∈ s := by
          apply Classical.byContradiction
          intro hn
          have hle := nodup_subset_length (allSources.erase src) s hnd (fun x hx =>
            (List.mem_erase_of_ne (fun e => hn (by rw [← e]; exact hx))).mpr (hsub x hx))
          have h3 : (allSources.erase src).length = 3 := by
            rw [List.length_erase_of_mem hsrc]; rfl
          omega
        simp [srcMatch, hin]

/-- Sharpness: with a repeated value in the stored sources the length test would be wrong (the
workflow API never stores that). -/
theorem duplicates_would_break_it : invertSources [1, 1, 1, 1] = none ∧ srcMatch [1, 1, 1, 1] 2 = false := by
  decide

/-! ## 4. The exported "else" trigger must be accepted by paperless-ngx (export.rs `bare_trigger`) -/

/-- The parts of an exported trigger the consumption rule looks at. -/
structure Exported where
  isConsumption : Bool
  hasMailruleKey : Bool
  filenameSet : Bool
  pathSet : Bool

/-- `WorkflowTriggerSerializer.validate` (ngx) = pl-workflows `trigger_validate`: a consumption
trigger needs the key `filter_mailrule` or a file name or path filter. -/
def ngxAccepts (t : Exported) : Bool :=
  !(t.isConsumption && !t.hasMailruleKey && !t.filenameSet && !t.pathSet)

/-- `bare_trigger` after the fix: a consumption trigger gets `filter_filename = "*"`. An invertible
consumption trigger has no file name, path or mail rule filter (`invert_trigger` refuses those). -/
def bareFixed (isConsumption : Bool) : Exported := ⟨isConsumption, false, isConsumption, false⟩

/-- **Fixed: every exported "else" trigger passes the consumption rule of paperless-ngx.** -/
theorem exported_trigger_accepted (isConsumption : Bool) : ngxAccepts (bareFixed isConsumption) = true := by
  cases isConsumption <;> rfl

/-- pl-matching `consumable_document_matches_workflow`, the parts an exported consumption trigger
can have: sources and file name filter (`none` = unset). -/
def consumeMatch (fnmatch : Nat → Nat → Bool) (sources : List Nat) (pattern : Option Nat) (src name : Nat) : Bool :=
  srcMatch sources src && (match pattern with | some p => fnmatch name p | none => true)

/-- **The added filter changes nothing:** with a pattern that matches every file name (`"*"`), the
exported trigger matches exactly the documents the trigger without file name filter matches. -/
theorem star_filter_is_neutral (fnmatch : Nat → Nat → Bool) (star : Nat) (hstar : ∀ name, fnmatch name star = true)
    (sources : List Nat) (src name : Nat) :
    consumeMatch fnmatch sources (some star) src name = consumeMatch fnmatch sources none src name := by
  simp [consumeMatch, hstar]

/-! ## 5. Binding a workflow to a mail rule (mailflow.rs `bind_to_rule`) -/

structure Trig where
  ty : Nat
  mailrule : Option Nat
  /-- `sources` if the key holds an array -/
  sources : Option (List Nat)

/-- Source "Mail" is added when the sources are restricted and lack it. -/
def addMail (s : List Nat) : List Nat := if !s.isEmpty && !s.contains 3 then s ++ [3] else s

def bindOne (rule : Nat) (t : Trig) : Trig :=
  if t.ty = 1 then { t with mailrule := some rule, sources := t.sources.map addMail } else t

/-- `bind_to_rule`. -/
def bindToRule (rule : Nat) (ts : List Trig) : List Trig :=
  if ts.any (fun t => t.ty == 1) then ts.map (bindOne rule)
  else ts.map (bindOne rule) ++ [⟨1, some rule, some [3]⟩]

theorem addMail_matches (s : List Nat) : srcMatch (addMail s) 3 = true := by
  unfold addMail srcMatch
  by_cases he : s = []
  · subst he; simp
  · by_cases hc : 3 ∈ s
    · simp [hc]
    · simp [he, hc]

/-- **Every ingestion trigger of a mail flow belongs to its rule:** after binding, the workflow has
an ingestion trigger, each of them is fixed to this mail rule and lets the source "Mail" through;
triggers of other types are left as they are. -/
theorem bind_to_rule_spec (rule : Nat) (ts : List Trig) :
    (∃ t ∈ bindToRule rule ts, t.ty = 1) ∧
    (∀ t ∈ bindToRule rule ts, t.ty = 1 →
      t.mailrule = some rule ∧ ∀ s, t.sources = some s → srcMatch s 3 = true) ∧
    (∀ t ∈ ts, t.ty ≠ 1 → t ∈ bindToRule rule ts) := by
  have hone : ∀ t : Trig, (bindOne rule t).ty = t.ty := by
    intro t; unfold bindOne; split <;> rfl
  have hbound : ∀ t : Trig, t.ty = 1 →
      (bindOne rule t).mailrule = some rule ∧ ∀ s, (bindOne rule t).sources = some s → srcMatch s 3 = true := by
    intro t ht
    unfold bindOne
    rw [ite_eq_left ht]
    refine ⟨rfl, fun s hs => ?_⟩
    cases hsrc : t.sources with
    | none => simp [hsrc] at hs
    | some s0 =>
      have : addMail s0 = s := by simpa [hsrc] using hs
      rw [← this]; exact addMail_matches s0
  have hmapped : ∀ t ∈ ts.map (bindOne rule), t.ty = 1 →
      t.mailrule = some rule ∧ ∀ s, t.sources = some s → srcMatch s 3 = true := by
    intro t ht h1
    obtain ⟨t0, _, rfl⟩ := List.mem_map.mp ht
    exact hbound t0 (by rw [← hone t0]; exact h1)
  have hkeep : ∀ t ∈ ts, t.ty ≠ 1 → t ∈ ts.map (bindOne rule) := by
    intro t ht hne
    refine List.mem_map.mpr ⟨t, ht, ?_⟩
    unfold bindOne; rw [ite_eq_right hne]
  unfold bindToRule
  by_cases hany : ts.any (fun t => t.ty == 1) = true
  · rw [ite_eq_left hany]
    obtain ⟨t0, ht0, h1⟩ := List.any_eq_true.mp hany
    have h1' : t0.ty = 1 := by simpa using h1
    exact ⟨⟨bindOne rule t0, List.mem_map.mpr ⟨t0, ht0, rfl⟩, by rw [hone]; exact h1'⟩, hmapped, hkeep⟩
  · rw [ite_eq_right hany]
    refine ⟨⟨⟨1, some rule, some [3]⟩, by simp, rfl⟩, fun t ht h1 => ?_, fun t ht hne => ?_⟩
    · rcases List.mem_append.mp ht with h | h
      · exact hmapped t h h1
      · have : t = ⟨1, some rule, some [3]⟩ := by simpa using h
        subst this
        exact ⟨rfl, fun s hs => by
          have : [3] = s := by simpa using hs
          subst this; decide⟩
    · exact List.mem_append_left _ (hkeep t ht hne)

/-! ## 6. Size of the suggestion cache (suggest.rs `cache_put`) -/

/-- Entries after `cache_put`: `live` = entries left after dropping the expired ones; a full cache
(`>= MAX_CACHE = 64`) is emptied first; then one entry is inserted (or replaced). -/
def cacheAfterPut (live : Nat) (newKey : Bool) : Nat :=
  (if live ≥ 64 then 0 else live) + (if newKey then 1 else 0)

/-- **The cache never holds more than 64 answers.** -/
theorem cache_bounded (live : Nat) (newKey : Bool) : cacheAfterPut live newKey ≤ 64 := by
  unfold cacheAfterPut; split <;> split <;> omega

/-! ## Findings (model of the code BEFORE the fix) -/

namespace Finding

/-- `bare_trigger` before the fix: type, schedule fields, `matching_algorithm`, `match`,
`is_insensitive` and (for consumption) all sources - no file name, path or mail rule key. -/
def bareOld (isConsumption : Bool) : Exported := ⟨isConsumption, false, false, false⟩

/-- **A-F1 (export.rs `bare_trigger`): the exported "else" workflow of a consumption trigger was
rejected by paperless-ngx.** The only invertible condition of a consumption trigger is its source
list; the exported trigger then had no file name, path or mail rule filter, and the workflow API
(ngx and PaperRust) answers "File name, path or mail rule filter are required". -/
theorem exported_consumption_trigger_rejected : ngxAccepts (bareOld true) = false := by decide

/-- Such a workflow exists: a consumption trigger with sources only passes the API when the client
sends `"filter_mailrule": null` (key present), and `invert_trigger` accepts it (a `null` filter is
"empty"), e.g. sources `[1]` (consume folder) give the else-sources `[2, 3, 4]`. -/
theorem reachable : ngxAccepts ⟨true, true, false, false⟩ = true ∧ invertSources [1] = some [2, 3, 4] := by
  decide

end Finding

end PaperRustProof.Automation

open PaperRustProof.Automation in
#print axioms apply_gate_spec
open PaperRustProof.Automation in
#print axioms unfiltered_run_needs_change_workflow
open PaperRustProof.Automation in
#print axioms pick_trigger_spec
open PaperRustProof.Automation in
#print axioms dry_run_bounded
open PaperRustProof.Automation in
#print axioms paging_complete
open PaperRustProof.Automation in
#print axioms hidden_document_filter
open PaperRustProof.Automation in
#print axioms document_ref_spec
open PaperRustProof.Automation in
#print axioms invert_tags
open PaperRustProof.Automation in
#print axioms invert_fk
open PaperRustProof.Automation in
#print axioms invert_sources
open PaperRustProof.Automation in
#print axioms exported_trigger_accepted
open PaperRustProof.Automation in
#print axioms star_filter_is_neutral
open PaperRustProof.Automation in
#print axioms bind_to_rule_spec
open PaperRustProof.Automation in
#print axioms cache_bounded
open PaperRustProof.Automation in
#print axioms Finding.exported_consumption_trigger_rejected
open PaperRustProof.Automation in
#print axioms Finding.reachable
