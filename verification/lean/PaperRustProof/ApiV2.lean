/-
  PaperRustProof.ApiV2 — crate `pl-api-v2` (sequential rules)

  The folder tree **under concurrency** (tree lock, row locks, foreign keys, unique sibling names)
  is model-checked in TLA+ under `verification/folders`; nothing of that is repeated here. This
  file proves what one request does to a stored state.

  Rust code modelled (function by function):

  * crates/pl-api-v2/src/folders.rs
      `creates_cycle` (walk with `seen`), `patch` (the `parent` decision incl. the
      "parent unchanged" shortcut and the foreign key answer of `write_err`),
      `delete` (both `contents` modes: re-parenting of subfolders, documents, row delete),
      `check_contents_movable`, `Access::cond`, `Access::may_set_owner`, `PermSet::rows`,
      `shown_parent`, the owner rule of `create`, the owner / permission rule of `patch`
  * crates/pl-api-v2/src/handlers.rs   `parse_limit`
  * crates/pl-api-v2/src/d2.rs         `parse_int`
  * crates/pl-api-v2/src/files.rs      `parse_range`
  * crates/pl-api-v2/src/settings.rs   `history` (limit clamp and the filtered cursor loop)

  Modelling assumptions:

  * The folder table is the parent function `par : id -> Option id` (`none` = top level or no such
    folder); documents in folders are `fol : document -> Option folder`.
  * The stored tree is a forest of finite depth before the request (`DepthLe par D` for some `D`:
    nobody has `D` ancestors). That is what the theorems show to be kept. It implies "no cycle".
  * The `while` loop of `creates_cycle` is recursion with fuel; fuel exhausted answers `true`
    (never reached: the theorems hold for every fuel >= `D`, the Rust loop is "fuel = infinity"
    and ends because `seen` grows). The `seen` test is modelled, not assumed away.
  * Folder ids come from `bigserial`: no folder has id 0 (used by `f.parent_id.unwrap_or(0)`).
  * Rights are booleans computed by the SQL condition (`can_change`, …); a grant row is
    `(folder, subject, view, change, delete)` instead of an `i16` bit set.
  * The `BTreeMap` of `PermSet::rows` is an association list.
  * `history`: rows come newest first with strictly falling ids, so "id < before" after processing
    a row is exactly "the rows after it"; a fetch is `take limit` of the remaining rows.
  * Requests run one after the other.
-/

namespace PaperRustProof.ApiV2

/-! ## 1. The folder tree -/

abbrev Par := Nat → Option Nat

/-- The `k`-th ancestor of `x` (`up 0 x = x`), `none` when the chain ends before. -/
def up (par : Par) : Nat → Nat → Option Nat
  | 0, x => some x
  | k + 1, x => (par x).bind (up par k)

/-- Nobody has `D` ancestors. -/
def DepthLe (par : Par) (D : Nat) : Prop := ∀ x, up par D x = none

def upO (par : Par) (k : Nat) (o : Option Nat) : Option Nat := o.bind (up par k)

theorem up_add (par : Par) : ∀ (a b x : Nat), up par (a + b) x = (up par a x).bind (up par b)
  | 0, b, x => by simp [up]
  | a + 1, b, x => by
    have h : a + 1 + b = (a + b) + 1 := by omega
    rw [h]
    simp only [up]
    cases hp : par x with
    | none => rfl
    | some q => simpa using up_add par a b q

theorem up_none_le (par : Par) (a b x : Nat) (hab : a ≤ b) (h : up par a x = none) :
    up par b x = none := by
  have hb : a + (b - a) = b := by omega
  rw [← hb, up_add, h]; rfl

theorem up_loop (par : Par) (k x : Nat) (h : up par k x = some x) : ∀ n, up par (n * k) x = some x
  | 0 => by simp [up]
  | n + 1 => by
    have e : (n + 1) * k = n * k + k := Nat.succ_mul n k
    rw [e, up_add, up_loop par k x h n]
    exact h

/-- A depth limit rules out cycles. -/
theorem depth_no_cycle (par : Par) (D : Nat) (hinv : DepthLe par D) (x k : Nat) (hk : 0 < k) :
    up par k x ≠ some x := by
  intro h
  have h1 := up_loop par k x h D
  have h2 := up_none_le par D (D * k) x (Nat.le_mul_of_pos_right D hk) (hinv x)
  rw [h1] at h2; cases h2

theorem depth_mono (par : Par) (D D' : Nat) (hinv : DepthLe par D) (h : D ≤ D') :
    DepthLe par D' := fun x => up_none_le par D D' x h (hinv x)

theorem up_some_lt (par : Par) (D : Nat) (hinv : DepthLe par D) (x j y : Nat)
    (h : up par j x = some y) : j < D := by
  rcases Nat.lt_or_ge j D with hl | hl
  · exact hl
  · have := up_none_le par D j x hl (hinv x)
    rw [this] at h; cases h

/-- The write `parent_id = p` for folder `t`. -/
def setParent (par : Par) (t : Nat) (p : Option Nat) : Par := fun x => if x = t then p else par x

theorem up_set (par : Par) (t : Nat) (p : Option Nat) :
    ∀ (k x : Nat), up (setParent par t p) k x = up par k x ∨
      ∃ j, j < k ∧ up par j x = some t ∧
        up (setParent par t p) k x = up (setParent par t p) (k - j) t
  | 0, _ => Or.inl rfl
  | k + 1, x => by
    by_cases hx : x = t
    · subst hx
      exact Or.inr ⟨0, by omega, rfl, rfl⟩
    · have hpar : setParent par t p x = par x := by simp [setParent, hx]
      cases hp : par x with
      | none => left; simp [up, hpar, hp]
      | some q =>
        have e1 : up (setParent par t p) (k + 1) x = up (setParent par t p) k q := by
          simp [up, hpar, hp]
        have e2 : up par (k + 1) x = up par k q := by simp [up, hp]
        rcases up_set par t p k q with h | ⟨j, hj, hjt, he⟩
        · left; rw [e1, e2, h]
        · right
          refine ⟨j + 1, by omega, by simp [up, hp, hjt], ?_⟩
          have : k + 1 - (j + 1) = k - j := by omega
          rw [e1, he, this]

/-- Core of the depth argument: `h` bounds the height of `t`, `c` the chain above `p`. -/
theorem set_parent_keeps_depth (par : Par) (D t : Nat) (p : Option Nat) (h c : Nat)
    (hinv : DepthLe par D)
    (hh : ∀ x j, up par j x = some t → j ≤ h)
    (hnot : ∀ q, p = some q → ∀ k, up par k q ≠ some t)
    (hc : ∀ q, p = some q → up par c q = none)
    (hd : c + 1 + h ≤ D) :
    DepthLe (setParent par t p) D := by
  intro x
  rcases up_set par t p D x with e | ⟨j, hj, hjt, he⟩
  · rw [e]; exact hinv x
  · rw [he]
    have hjh := hh x j hjt
    obtain ⟨m, hm⟩ : ∃ m, D - j = m + 1 := ⟨D - j - 1, by omega⟩
    rw [hm]
    have hst : setParent par t p t = p := by simp [setParent]
    simp only [up, hst]
    cases hp : p with
    | none => rfl
    | some q =>
      subst hp
      simp only [Option.bind_some]
      rcases up_set par t (some q) m q with e | ⟨j', _, hj't, _⟩
      · rw [e]; exact up_none_le par c m q (by omega) (hc q rfl)
      · exact absurd hj't (hnot q rfl j')

theorem walk_meets (par : Par) (t : Nat) (p : Option Nat) :
    ∀ (k q : Nat), up par k q = some t → ∃ j, up (setParent par t p) j q = some t
  | 0, q, h => ⟨0, h⟩
  | k + 1, q, h => by
    by_cases hq : q = t
    · exact ⟨0, by simp [up, hq]⟩
    · simp only [up] at h
      cases hp : par q with
      | none => rw [hp] at h; cases h
      | some r =>
        rw [hp] at h
        obtain ⟨j, hj⟩ := walk_meets par t p k r (by simpa using h)
        exact ⟨j + 1, by simp [up, setParent, hq, hp, hj]⟩

/-! ## 2. `creates_cycle` -/

/-- The loop of `creates_cycle(parents, id, parent)`: `cur`, `seen`. -/
def cyc (par : Par) (id : Nat) : Nat → Option Nat → List Nat → Bool
  | _, none, _ => false
  | 0, some _, _ => true
  | f + 1, some p, seen =>
    if p = id then true else if p ∈ seen then true else cyc par id f (par p) (p :: seen)

def createsCycle (par : Par) (fuel id parent : Nat) : Bool := cyc par id fuel (some parent) []

theorem cyc_spec (par : Par) (id : Nat) (hacyc : ∀ x k, 0 < k → up par k x ≠ some x) :
    ∀ (f : Nat) (cur : Option Nat) (seen : List Nat),
      (∀ k y, upO par k cur = some y → y ∉ seen) → upO par f cur = none →
      (cyc par id f cur seen = true ↔ ∃ k, upO par k cur = some id)
  | f, none, seen, _, _ => by cases f <;> simp [cyc, upO]
  | 0, some p, seen, _, hf => by simp [upO, up] at hf
  | f + 1, some p, seen, hdis, hf => by
    have hp : p ∉ seen := hdis 0 p (by simp [upO, up])
    by_cases hpi : p = id
    · have hc : cyc par id (f + 1) (some p) seen = true := by simp [cyc, hpi]
      rw [hc]
      constructor
      · intro _; exact ⟨0, by simp [upO, up, hpi]⟩
      · intro _; rfl
    · have hdis' : ∀ k y, upO par k (par p) = some y → y ∉ p :: seen := by
        intro k y hy
        have hy' : up par (k + 1) p = some y := by simpa [up, upO] using hy
        intro hm
        rcases List.mem_cons.mp hm with h | h
        · subst h; exact hacyc y (k + 1) (by omega) hy'
        · exact hdis (k + 1) y (by simpa [upO] using hy') h
      have hf' : upO par f (par p) = none := by simpa [upO, up] using hf
      have ih := cyc_spec par id hacyc f (par p) (p :: seen) hdis' hf'
      have hc : cyc par id (f + 1) (some p) seen = cyc par id f (par p) (p :: seen) := by
        simp [cyc, hpi, hp]
      rw [hc, ih]
      constructor
      · rintro ⟨k, hk⟩; exact ⟨k + 1, by simpa [upO, up] using hk⟩
      · rintro ⟨k, hk⟩
        cases k with
        | zero =>
          have : p = id := by simpa [upO, up] using hk
          exact absurd this hpi
        | succ k => exact ⟨k, by simpa [upO, up] using hk⟩

/-- F1: on a forest `creates_cycle(parents, id, parent)` answers `true` exactly when `id` is
    `parent` itself or one of its ancestors (i.e. `parent` lies in the subtree of `id`). -/
theorem creates_cycle_exact (par : Par) (D fuel id parent : Nat)
    (hinv : DepthLe par D) (hf : D ≤ fuel) :
    createsCycle par fuel id parent = true ↔ ∃ k, up par k parent = some id := by
  have h := cyc_spec par id (depth_no_cycle par D hinv) fuel (some parent) []
    (fun _ _ _ hm => by cases hm)
    (by simpa [upO] using up_none_le par D fuel parent hf (hinv parent))
  simpa [createsCycle, upO] using h

/-- F2: a move that `creates_cycle` lets through leaves a forest (no cycle, finite depth). -/
theorem move_keeps_forest (par : Par) (D fuel id parent : Nat)
    (hinv : DepthLe par D) (hf : D ≤ fuel) (hno : createsCycle par fuel id parent = false) :
    DepthLe (setParent par id (some parent)) (2 * D + 1) := by
  have hne : ∀ k, up par k parent ≠ some id := by
    intro k hk
    have := (creates_cycle_exact par D fuel id parent hinv hf).mpr ⟨k, hk⟩
    rw [this] at hno; cases hno
  apply set_parent_keeps_depth par (2 * D + 1) id (some parent) D D
  · exact depth_mono par D _ hinv (by omega)
  · intro x j hj
    have := up_some_lt par D hinv x j id hj
    omega
  · intro q hq k hk
    cases hq
    exact hne k hk
  · intro q hq
    cases hq
    exact hinv parent
  · omega

/-- F3: a refused move would really have closed a cycle (the refusal is never spurious). -/
theorem refused_move_would_cycle (par : Par) (D fuel id parent : Nat)
    (hinv : DepthLe par D) (hf : D ≤ fuel) (hyes : createsCycle par fuel id parent = true) :
    ∃ m, 0 < m ∧ up (setParent par id (some parent)) m id = some id := by
  obtain ⟨k, hk⟩ := (creates_cycle_exact par D fuel id parent hinv hf).mp hyes
  obtain ⟨j, hj⟩ := walk_meets par id (some parent) k parent hk
  exact ⟨j + 1, by omega, by simp [up, setParent, hj]⟩

/-- The tree of the Rust unit test `cycles` (1 <- 2 <- 3, 4 alone). -/
def testPar : Par
  | 2 => some 1
  | 3 => some 2
  | _ => none

theorem cycle_examples :
    createsCycle testPar 10 1 3 = true ∧ createsCycle testPar 10 1 1 = true ∧
    createsCycle testPar 10 3 1 = false ∧ createsCycle testPar 10 3 4 = false := by decide

/-! ## 3. `patch`: the new parent -/

/-- The `parent` decision of `patch`. `cur` = stored parent, `req` = request field (absent /
    null / id), `parentOk` = `check_parent` passes, `ex` = the folder exists (foreign key).
    Outer `none` = request refused, nothing written. -/
def patchParent (par : Par) (fuel id : Nat) (cur : Option Nat) (req : Option (Option Nat))
    (parentOk ex : Nat → Bool) : Option (Option Nat) :=
  match req with
  | none => some cur
  | some none => some none
  | some (some pid) =>
    if pid ≠ cur.getD 0 then
      if parentOk pid = false then none
      else if createsCycle par fuel id pid = true then none
      else some (some pid)
    else if ex pid = true then some (some pid) else none

theorem set_same (par : Par) (id : Nat) : setParent par id (par id) = par := by
  funext x
  by_cases hx : x = id
  · subst hx; simp [setParent]
  · simp [setParent, hx]

/-- F4: whatever `parent` a PATCH carries (absent, null, the current parent, another folder, the
    non-existing id 0), an accepted request leaves the folders a forest. In particular the
    shortcut "parent unchanged: no checks" cannot be used to get around the cycle check. -/
theorem patch_keeps_forest (par : Par) (D fuel id : Nat) (cur np : Option Nat)
    (req : Option (Option Nat)) (parentOk ex : Nat → Bool)
    (hinv : DepthLe par D) (hf : D ≤ fuel) (hcur : par id = cur) (hex0 : ex 0 = false)
    (h : patchParent par fuel id cur req parentOk ex = some np) :
    DepthLe (setParent par id np) (2 * D + 1) := by
  have hsame : DepthLe (setParent par id cur) (2 * D + 1) := by
    rw [← hcur, set_same]
    exact depth_mono par D _ hinv (by omega)
  cases req with
  | none =>
    simp [patchParent] at h
    subst h
    exact hsame
  | some r =>
    cases r with
    | none =>
      simp [patchParent] at h
      subst h
      apply set_parent_keeps_depth par (2 * D + 1) id none D D
      · exact depth_mono par D _ hinv (by omega)
      · intro x j hj
        have := up_some_lt par D hinv x j id hj
        omega
      · intro q hq; cases hq
      · intro q hq; cases hq
      · omega
    | some pid =>
      by_cases hd : pid ≠ cur.getD 0
      · by_cases hok : parentOk pid = false
        · simp [patchParent, hd, hok] at h
        · by_cases hcy : createsCycle par fuel id pid = true
          · simp [patchParent, hd, hok, hcy] at h
          · simp [patchParent, hd, hok, hcy] at h
            subst h
            exact move_keeps_forest par D fuel id pid hinv hf (by simpa using hcy)
      · have hd' : pid = cur.getD 0 := Decidable.not_not.mp hd
        by_cases hex : ex pid = true
        · cases hc : cur with
          | none =>
            rw [hc] at hd'
            simp at hd'
            rw [hd', hex0] at hex
            cases hex
          | some c =>
            rw [hc] at hd'
            simp at hd'
            subst hd'
            simp [patchParent, hc, hex] at h
            subst h
            rw [hc] at hsame
            exact hsame
        · simp [patchParent, hd, hex] at h

/-! ## 4. `delete`: where the contents go -/

/-- Folder table after `DELETE /folders/{f}`: subfolders of `f` get `target`, `f` is gone. -/
def delPar (par : Par) (f : Nat) (target : Option Nat) : Par :=
  fun x => if x = f then none else if par x = some f then target else par x

/-- Document table after the delete: documents of `f` get `target` (`none` = "Unsorted": the
    row of `paperrust_document_folder` is removed, the document itself is not touched). -/
def delDocs (fol : Nat → Option Nat) (f : Nat) (target : Option Nat) : Nat → Option Nat :=
  fun d => if fol d = some f then target else fol d

/-- `target` as `delete` computes it from `?contents=`. -/
def target (par : Par) (f : Nat) (contentsParent : Bool) : Option Nat :=
  if contentsParent = true then par f else none

theorem del_up (par : Par) (f : Nat) (tg : Option Nat) (hacyc : par f ≠ some f)
    (ht : tg = none ∨ tg = par f) :
    ∀ (k x y : Nat), x ≠ f → up (delPar par f tg) k x = some y → ∃ j, k ≤ j ∧ up par j x = some y
  | 0, _, _, _, h => ⟨0, Nat.le_refl 0, h⟩
  | k + 1, x, y, hx, h => by
    have hdx : delPar par f tg x = if par x = some f then tg else par x := by simp [delPar, hx]
    simp only [up, hdx] at h
    cases hq : par x with
    | none => simp [hq] at h
    | some q =>
      by_cases hqf : q = f
      · subst hqf
        simp only [hq, ↓reduceIte] at h
        rcases ht with ht | ht
        · subst ht; simp at h
        · have h' : (par q).bind (up (delPar par q tg) k) = some y := by
            rw [← ht]; exact h
          cases hg : par q with
          | none => rw [hg] at h'; simp at h'
          | some g =>
            rw [hg] at h'
            simp only [Option.bind_some] at h'
            have hgf : g ≠ q := by
              intro e
              rw [e] at hg
              exact hacyc hg
            obtain ⟨j, hj, hu⟩ := del_up par q tg hacyc (Or.inr ht) k g y hgf h'
            exact ⟨j + 2, by omega, by simp [up, hq, hg, hu]⟩
      · simp [hq, hqf] at h
        obtain ⟨j, hj, hu⟩ := del_up par f tg hacyc ht k q y hqf h
        exact ⟨j + 1, by omega, by simp [up, hq, hu]⟩

/-- D1: deleting a folder in either mode (`contents=parent`: subfolders go to its parent,
    `contents=unsorted`: to the top level) leaves a forest that is not deeper than before. -/
theorem delete_keeps_forest (par : Par) (D f : Nat) (contentsParent : Bool)
    (hinv : DepthLe par D) : DepthLe (delPar par f (target par f contentsParent)) D := by
  have hacyc : par f ≠ some f := by
    intro e
    exact depth_no_cycle par D hinv f 1 (by omega) (by simp [up, e])
  have ht : target par f contentsParent = none ∨ target par f contentsParent = par f := by
    cases contentsParent <;> simp [target]
  intro x
  cases D with
  | zero => have := hinv x; simp [up] at this
  | succ m =>
    by_cases hx : x = f
    · subst hx; simp [up, delPar]
    · cases hu : up (delPar par f (target par f contentsParent)) (m + 1) x with
      | none => rfl
      | some y =>
        obtain ⟨j, hj, hu'⟩ := del_up par f _ hacyc ht (m + 1) x y hx hu
        have := up_none_le par (m + 1) j x hj (hinv x)
        rw [this] at hu'; cases hu'

/-- D2: after the delete nothing refers to the deleted folder (no subfolder, no document), so
    the final `DELETE FROM paperrust_folder` cannot hit a foreign key or cascade; the documents
    of the folder end in its parent (`contents=parent`) or in "Unsorted"; every other document
    and every other folder stays where it was. No document row is removed in any case. -/
theorem delete_moves_contents (par : Par) (fol : Nat → Option Nat) (f : Nat)
    (contentsParent : Bool) (hacyc : par f ≠ some f) :
    (∀ x, delPar par f (target par f contentsParent) x ≠ some f) ∧
    (∀ d, delDocs fol f (target par f contentsParent) d ≠ some f) ∧
    (∀ d, fol d = some f → delDocs fol f (target par f contentsParent) d
        = if contentsParent = true then par f else none) ∧
    (∀ d, fol d ≠ some f → delDocs fol f (target par f contentsParent) d = fol d) ∧
    (∀ x, x ≠ f → par x ≠ some f → delPar par f (target par f contentsParent) x = par x) ∧
    (∀ x, x ≠ f → par x = some f → delPar par f (target par f contentsParent) x
        = if contentsParent = true then par f else none) := by
  have htf : target par f contentsParent ≠ some f := by
    cases contentsParent
    · simp [target]
    · simpa [target] using hacyc
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro x
    by_cases hx : x = f
    · simp [delPar, hx]
    · by_cases hp : par x = some f
      · simpa [delPar, hx, hp] using htf
      · simp [delPar, hx, hp]
  · intro d
    by_cases hp : fol d = some f
    · simpa [delDocs, hp] using htf
    · simp [delDocs, hp]
  · intro d hd
    simp [delDocs, hd, target]
  · intro d hd
    simp [delDocs, hd]
  · intro x hx hp
    simp [delPar, hx, hp]
  · intro x hx hp
    simp [delPar, hx, hp, target]

/-- `check_contents_movable`: `subs` / `docs` = `can_change` of every direct subfolder /
    document, `tgt` = `Some(can_change)` of the target folder (`Some(false)` also for an invisible
    one), `none` = top level. -/
def contentsMovable (su : Bool) (subs docs : List Bool) (tgt : Option Bool) : Bool :=
  if subs = [] ∧ docs = [] then true
  else if tgt = some false then false
  else if subs.any (fun c => !c) = true then false
  else if su = false ∧ docs ≠ [] ∧ docs.any (fun c => !c) = true then false
  else true

/-- D3: deleting a non-empty folder needs the same rights as moving its contents by hand: change
    on the target folder, on every direct subfolder, and (unless superuser) on every document. -/
theorem delete_needs_move_rights (su : Bool) (subs docs : List Bool) (tgt : Option Bool)
    (hne : subs ≠ [] ∨ docs ≠ []) (h : contentsMovable su subs docs tgt = true) :
    tgt ≠ some false ∧ (∀ c, c ∈ subs → c = true) ∧ (su = false → ∀ c, c ∈ docs → c = true) := by
  unfold contentsMovable at h
  have h0 : ¬ (subs = [] ∧ docs = []) := by
    intro ⟨a, b⟩
    cases hne with
    | inl x => exact x a
    | inr x => exact x b
  simp only [h0, ite_false] at h
  by_cases h1 : tgt = some false
  · simp [h1] at h
  · simp only [h1, ite_false] at h
    by_cases h2 : subs.any (fun c => !c) = true
    · simp [h2] at h
    · simp only [h2] at h
      by_cases h3 : su = false ∧ docs ≠ [] ∧ docs.any (fun c => !c) = true
      · simp [h3] at h
      · refine ⟨h1, ?_, ?_⟩
        · intro c hc
          cases c with
          | true => rfl
          | false => exact absurd (List.any_eq_true.mpr ⟨false, hc, rfl⟩) h2
        · intro hsu c hc
          cases c with
          | true => rfl
          | false =>
            apply absurd _ h3
            refine ⟨hsu, ?_, List.any_eq_true.mpr ⟨false, hc, rfl⟩⟩
            intro e
            rw [e] at hc
            cases hc

/-! ## 5. Visibility and shares -/

inductive Bit
  | view
  | change
  | delete
deriving DecidableEq

structure Grant where
  folder : Nat
  subject : Int
  view : Bool
  change : Bool
  delete : Bool

def Grant.has (g : Grant) : Bit → Bool
  | .view => g.view
  | .change => g.change
  | .delete => g.delete

structure Acc where
  userId : Nat
  superuser : Bool
  subjects : List Int

structure Folder where
  id : Nat
  owner : Option Nat

/-- `Access::cond(alias, bit)` evaluated on one folder. -/
def cond (a : Acc) (grants : List Grant) (f : Folder) (b : Bit) : Bool :=
  a.superuser || decide (f.owner = some a.userId) || decide (f.owner = none) ||
  grants.any (fun g => decide (g.folder = f.id) && decide (g.subject ∈ a.subjects) && g.has b)

/-- One permission cell of `PermSet::rows`. -/
structure P where
  v : Bool
  c : Bool
  d : Bool

/-- `|= bit | BIT_VIEW`. -/
def setBit (p : P) : Bit → P
  | .view => { p with v := true }
  | .change => { p with c := true, v := true }
  | .delete => { p with d := true, v := true }

/-- `*m.entry(s).or_default() |= bit | BIT_VIEW`. -/
def addEntry : List (Int × P) → Int → Bit → List (Int × P)
  | [], s, b => [(s, setBit ⟨false, false, false⟩ b)]
  | (k, p) :: rest, s, b => if k = s then (k, setBit p b) :: rest else (k, p) :: addEntry rest s b

/-- `PermSet::rows` over the flattened `(subject, bit)` entries of the three lists. -/
def rowsOf (entries : List (Int × Bit)) : List (Int × P) :=
  entries.foldl (fun m e => addEntry m e.1 e.2) []

theorem setBit_v (p : P) (b : Bit) : (setBit p b).v = true := by cases b <;> rfl

theorem addEntry_v : ∀ (m : List (Int × P)) (s : Int) (b : Bit),
    (∀ e, e ∈ m → e.2.v = true) → ∀ e, e ∈ addEntry m s b → e.2.v = true
  | [], s, b, _, e, he => by
    simp [addEntry] at he
    subst he
    exact setBit_v _ b
  | (k, p) :: rest, s, b, hm, e, he => by
    by_cases hk : k = s
    · simp only [addEntry, hk, ite_true, List.mem_cons] at he
      rcases he with he | he
      · subst he; exact setBit_v _ b
      · exact hm e (List.mem_cons_of_mem _ he)
    · simp only [addEntry, hk, ite_false, List.mem_cons] at he
      rcases he with he | he
      · subst he; exact hm (k, p) (by simp)
      · exact addEntry_v rest s b (fun e' he' => hm e' (List.mem_cons_of_mem _ he')) e he

theorem foldl_v : ∀ (entries : List (Int × Bit)) (m : List (Int × P)),
    (∀ e, e ∈ m → e.2.v = true) →
    ∀ e, e ∈ entries.foldl (fun m e => addEntry m e.1 e.2) m → e.2.v = true
  | [], _, hm, e, he => hm e he
  | x :: xs, m, hm, e, he =>
    foldl_v xs (addEntry m x.1 x.2) (addEntry_v m x.1 x.2 hm) e he

/-- G1: every share row written by `write_grants` carries the view bit (change / delete imply
    view). -/
theorem rows_imply_view (entries : List (Int × Bit)) :
    ∀ e, e ∈ rowsOf entries → e.2.v = true :=
  foldl_v entries [] (fun _ h => by cases h)

/-- G2: with such rows, a folder the caller may change or delete is always visible to them
    (`visible_folder` never hides a folder it would report as changeable). -/
theorem change_implies_visible (a : Acc) (grants : List Grant) (f : Folder) (b : Bit)
    (hg : ∀ g, g ∈ grants → g.view = true) (h : cond a grants f b = true) :
    cond a grants f .view = true := by
  unfold cond at h ⊢
  simp only [Bool.or_eq_true] at h ⊢
  rcases h with h | h
  · exact Or.inl h
  · right
    obtain ⟨g, hgm, hgb⟩ := List.any_eq_true.mp h
    simp only [Bool.and_eq_true] at hgb
    exact List.any_eq_true.mpr ⟨g, hgm, by simp [hgb.1.1, hgb.1.2, Grant.has, hg g hgm]⟩

/-- `shown_parent`. -/
def shownParent (parent : Option Nat) (visible : Nat → Bool) : Option Nat :=
  match parent with
  | some p => if visible p = true then some p else none
  | none => none

/-- `Access::may_set_owner`. -/
def maySetOwner (su : Bool) (user : Nat) (owner : Option Nat) : Bool :=
  su || decide (owner = none) || decide (owner = some user)

/-- The owner rule of `create` (outer `none` = 403). -/
def createOwner (su : Bool) (user : Nat) (req : Option (Option Nat)) : Option (Option Nat) :=
  match req with
  | none => some (some user)
  | some o => if su = true ∨ o = some user then some o else none

/-- The owner / `set_permissions` rule of `patch`: `true` = request goes on. -/
def patchRights (su : Bool) (user : Nat) (owner : Option Nat) (ownerInReq permsInReq : Bool) :
    Bool :=
  !(ownerInReq && !maySetOwner su user owner) && !(permsInReq && !maySetOwner su user owner)

/-- G3: (a) the id of a parent folder the caller cannot see is never shown; (b) a non-superuser
    can create folders only for themselves; (c) a non-superuser who is not the owner of an owned
    folder can change neither its owner nor its shares. -/
theorem owner_and_parent_rules (user o : Nat) :
    (∀ parent visible p, shownParent parent visible = some p → parent = some p ∧ visible p = true) ∧
    (∀ req r, createOwner false user req = some r → r = some user) ∧
    (o ≠ user → ∀ a b, patchRights false user (some o) a b = true → a = false ∧ b = false) := by
  refine ⟨?_, ?_, ?_⟩
  · intro parent visible p h
    cases parent with
    | none => simp [shownParent] at h
    | some q =>
      by_cases hv : visible q = true
      · simp [shownParent, hv] at h
        subst h
        exact ⟨rfl, hv⟩
      · simp [shownParent, hv] at h
  · intro req r h
    cases req with
    | none => simp [createOwner] at h; exact h.symm
    | some x =>
      by_cases hx : x = some user
      · simp [createOwner, hx] at h; exact h.symm
      · simp [createOwner, hx] at h
  · intro hne a b h
    have hm : maySetOwner false user (some o) = false := by simp [maySetOwner, hne]
    cases a <;> cases b <;> simp [patchRights, hm] at h ⊢

/-! ## 6. Request validation -/

/-- `handlers.rs::parse_limit` (`v`: absent / not an integer / integer). -/
def parseLimit (v : Option (Option Int)) : Option Int :=
  match v with
  | none => some 0
  | some (some n) => if 1 ≤ n ∧ n ≤ 1000 then some n else none
  | some none => none

/-- `d2::parse_int(field, v, default, min, max)`. -/
def parseInt (v : Option (Option Int)) (default min max : Int) : Option Int :=
  match v with
  | none => some default
  | some (some n) => if min ≤ n ∧ n ≤ max then some n else none
  | some none => none

/-- `x.clamp(lo, hi)`. -/
def clamp (x lo hi : Int) : Int := if x < lo then lo else if x > hi then hi else x

/-- Q1: the limits that reach a query: `parse_limit` gives 0 (= server default) or 1..=1000;
    `parse_int` stays inside its bounds whenever its default does; the settings history limit is
    always 1..=500. -/
theorem limits_bounded :
    (∀ v r, parseLimit v = some r → r = 0 ∨ (1 ≤ r ∧ r ≤ 1000)) ∧
    (∀ v d lo hi r, lo ≤ d → d ≤ hi → parseInt v d lo hi = some r → lo ≤ r ∧ r ≤ hi) ∧
    (∀ x, 1 ≤ clamp x 1 500 ∧ clamp x 1 500 ≤ 500) := by
  refine ⟨?_, ?_, ?_⟩
  · intro v r h
    cases v with
    | none => simp [parseLimit] at h; omega
    | some o =>
      cases o with
      | none => simp [parseLimit] at h
      | some n =>
        by_cases hn : 1 ≤ n ∧ n ≤ 1000
        · simp [parseLimit, hn] at h; omega
        · simp [parseLimit, hn] at h
  · intro v d lo hi r h1 h2 h
    cases v with
    | none => simp [parseInt] at h; omega
    | some o =>
      cases o with
      | none => simp [parseInt] at h
      | some n =>
        by_cases hn : lo ≤ n ∧ n ≤ hi
        · simp [parseInt, hn] at h; omega
        · simp [parseInt, hn] at h
  · intro x
    unfold clamp
    by_cases h1 : x < 1
    · simp [h1]
    · by_cases h2 : x > 500
      · simp [h1, h2]
      · simp only [h1, h2, ite_false]; omega

/-- The parsed `Range` header (single range, unit bytes). -/
inductive Spec
  /-- `bytes=-n` -/
  | suffix (n : Nat)
  /-- `bytes=a-` / `bytes=a-b` -/
  | fromTo (start : Nat) (e : Option Nat)

inductive RangeReq
  | full
  | part (start e : Nat)
  | unsat
deriving DecidableEq

/-- `files.rs::parse_range` after the textual split (`len` = file size). -/
def parseRange (len : Nat) : Spec → RangeReq
  | .suffix n => if n = 0 ∨ len = 0 then .unsat else .part (len - n) (len - 1)
  | .fromTo start none => if start ≥ len then .unsat else .part start (len - 1)
  | .fromTo start (some e) =>
    if e ≥ start then
      (if start ≥ len then .unsat else .part start (if e ≤ len - 1 then e else len - 1))
    else .full

/-- Q2: a partial answer always names a non-empty byte range inside the file. -/
theorem range_inside_file (len : Nat) (s : Spec) (a b : Nat)
    (h : parseRange len s = .part a b) : a ≤ b ∧ b < len := by
  cases s with
  | suffix n =>
    by_cases hn : n = 0 ∨ len = 0
    · simp [parseRange, hn] at h
    · simp [parseRange, hn] at h
      omega
  | fromTo start e =>
    cases e with
    | none =>
      by_cases hs : start ≥ len
      · simp [parseRange, hs] at h
      · simp [parseRange, hs] at h
        omega
    | some e =>
      by_cases he : e ≥ start
      · by_cases hs : start ≥ len
        · simp [parseRange, he, hs] at h
        · by_cases hm : e ≤ len - 1
          · simp [parseRange, he, hs, hm] at h; omega
          · simp [parseRange, he, hs, hm] at h; omega
      · simp [parseRange, he] at h

/-! ## 7. Settings history: filtered cursor paging (`settings.rs::history`) -/

/-- The inner `for` over one fetched batch: collects visible rows into `out`; `some id` = the page
    became full at that row (`next`). -/
def inner (vis : Nat → Bool) (limit : Nat) : List Nat → List Nat → List Nat × Option Nat
  | [], out => (out, none)
  | r :: rs, out =>
    if vis r = true then
      if (out ++ [r]).length = limit then (out ++ [r], some r) else inner vis limit rs (out ++ [r])
    else inner vis limit rs out

/-- The outer `loop`: `rest` = rows with id below the cursor, newest first. -/
def outer (vis : Nat → Bool) (limit : Nat) : Nat → List Nat → List Nat → List Nat × Option Nat
  | 0, _, out => (out, none)
  | f + 1, rest, out =>
    let r := inner vis limit (rest.take limit) out
    if r.2.isSome = true ∨ (rest.take limit).length < limit then r
    else outer vis limit f (rest.drop limit) r.1

theorem inner_spec (vis : Nat → Bool) (limit : Nat) : ∀ (rows out : List Nat),
    out.length < limit →
    (inner vis limit rows out).1 = out ++ (rows.filter vis).take (limit - out.length) ∧
    ((inner vis limit rows out).2 = none → out.length + (rows.filter vis).length < limit) ∧
    (∀ c, (inner vis limit rows out).2 = some c →
      (inner vis limit rows out).1.length = limit ∧ (inner vis limit rows out).1.getLast? = some c)
  | [], out, h => by simp [inner]; omega
  | r :: rs, out, h => by
    by_cases hv : vis r = true
    · by_cases hfull : (out ++ [r]).length = limit
      · have hk : limit - out.length = 1 := by simp at hfull; omega
        simp [inner, hv, hfull, hk]
      · have hlt : (out ++ [r]).length < limit := by
          simp at hfull ⊢; omega
        have ih := inner_spec vis limit rs (out ++ [r]) hlt
        have hk : limit - out.length = (limit - (out ++ [r]).length) + 1 := by
          simp; simp at hlt; omega
        simp only [inner, hv, hfull, ite_true, ite_false]
        refine ⟨?_, ?_, ih.2.2⟩
        · rw [ih.1, List.filter_cons_of_pos hv, hk, List.take_succ_cons]
          simp
        · intro hn
          have := ih.2.1 hn
          rw [List.filter_cons_of_pos hv]
          simp at this ⊢; omega
    · have ih := inner_spec vis limit rs out h
      have hf : (r :: rs).filter vis = rs.filter vis := by simp [hv]
      simp only [inner, hv]
      rw [hf]
      exact ih

/-- H1: the page is exactly the first `limit` visible rows below the cursor, in order: no visible
    row is skipped or repeated although hidden rows are fetched and dropped in between. -/
theorem history_page_exact (vis : Nat → Bool) (limit : Nat) (hl : 0 < limit) :
    ∀ (f : Nat) (rest out : List Nat), out.length < limit → rest.length < f →
      (outer vis limit f rest out).1 = out ++ (rest.filter vis).take (limit - out.length)
  | 0, _, _, _, hf => by omega
  | f + 1, rest, out, ho, hf => by
    have hs := inner_spec vis limit (rest.take limit) out ho
    have hsplit : rest.filter vis = (rest.take limit).filter vis ++ (rest.drop limit).filter vis := by
      rw [← List.filter_append, List.take_append_drop]
    simp only [outer]
    by_cases hstop : (inner vis limit (rest.take limit) out).2.isSome = true ∨
        (rest.take limit).length < limit
    · simp only [hstop, ite_true]
      rw [hs.1]
      rcases hstop with hsome | hshort
      · obtain ⟨c, hc⟩ := Option.isSome_iff_exists.mp hsome
        have hlen := (hs.2.2 c hc).1
        rw [hs.1] at hlen
        simp at hlen
        rw [hsplit, List.take_append_of_le_length (by omega)]
      · have hall : rest.take limit = rest := by
          apply List.take_of_length_le
          simp at hshort
          omega
        rw [hall]
    · simp only [hstop, ite_false]
      have hnone : (inner vis limit (rest.take limit) out).2 = none := by
        cases hn : (inner vis limit (rest.take limit) out).2 with
        | none => rfl
        | some c => exact absurd (Or.inl (by simp [hn])) hstop
      have hlt := hs.2.1 hnone
      have hfull : (rest.take limit).length = limit := by
        have : ¬ (rest.take limit).length < limit := fun h => hstop (Or.inr h)
        simp at this ⊢
        omega
      have hrest : (rest.drop limit).length < f := by
        simp at hfull ⊢
        omega
      have ho' : (inner vis limit (rest.take limit) out).1.length < limit := by
        rw [hs.1]
        simp
        omega
      rw [history_page_exact vis limit hl f (rest.drop limit) _ ho' hrest, hs.1]
      have htk : (List.filter vis (rest.take limit)).take (limit - out.length)
          = List.filter vis (rest.take limit) := by
        apply List.take_of_length_le
        omega
      rw [htk, hsplit, List.append_assoc]
      congr 1
      rw [List.take_append]
      have e1 : (List.filter vis (rest.take limit)).take (limit - out.length)
          = List.filter vis (rest.take limit) := htk
      rw [e1]
      congr 2
      simp
      omega

#print axioms creates_cycle_exact
#print axioms move_keeps_forest
#print axioms refused_move_would_cycle
#print axioms cycle_examples
#print axioms patch_keeps_forest
#print axioms delete_keeps_forest
#print axioms delete_moves_contents
#print axioms delete_needs_move_rights
#print axioms rows_imply_view
#print axioms change_implies_visible
#print axioms owner_and_parent_rules
#print axioms limits_bounded
#print axioms range_inside_file
#print axioms history_page_exact

end PaperRustProof.ApiV2
