/-
  pl-objects: tags (hierarchy), correspondents, document types, storage paths.

  Rust modelled (crates/pl-objects/src):
  * `tagtree.rs`  : `TagTree::parent`, `chain_from`, `ancestors`, `height`, `check_parent`
  * `write.rs`    : `check_parent_locked` (create / update of a tag under `lock_tag_tree`),
                    `exists_tx` + `EXISTS_SQL`, the checks of `run_validators_and_validate`,
                    `matching_validate_target`, the late uniqueness check of `update`
                    (`late_unique_probe` after the fix), `apply_validated` (name, owner)
  * `objects.rs`  : `tag_ids_with_descendants_conn` (recursive query), `any_tag_owned_by_others`,
                    `delete_objects` (the set of deleted tags)
  * `bulk.rs`     : `post` - the owner / permission gate, the owner rule of `set_permissions`
                    (`merge`), `grantees_after`

  Modelling assumptions:
  * The tag table is the parent function `par : id -> Option id` (`tn_parent_id`); `ids` is the
    list of tag ids (the keys of `TagTree.parent`). A tag with a parent is a key (`from_edges`
    inserts every row).
  * `chain_from` is a `while` loop with a `seen` set; the model runs the same loop with fuel.
    The theorems hold for every fuel >= the depth limit, the Rust loop is the limit "fuel = infinity"
    (it ends because `seen` grows). The `seen` test is modelled, not assumed away.
  * `height` is an explicit-stack depth-first walk over the children map; the model is the same walk
    written recursively (max over the children of 1 + height), with fuel. On a forest both give the
    longest downward path.
  * The stored tree obeys the depth limit before the request (`DepthLe par 5`: nobody has 5
    ancestors). This is the invariant the theorems show to be kept; it implies "no cycle".
  * SQL: tables are lists of rows, `EXISTS`/recursive queries are functions on them. Requests run
    one after the other (the tree lock / row locks / unique indexes are the concurrency story and
    are not modelled here).
  * Names are compared exactly (`name = $1`), owners with `IS NOT DISTINCT FROM`.
  * Not modelled: DRF field parsing, the SQL text, audit entries, document counts.
-/

namespace PaperRustProof.Objects

/-! ## 1. The tag tree -/

abbrev Par := Nat → Option Nat

/-- The `k`-th ancestor of `x` (`up 0 x = x`), `none` when the chain ends before. -/
def up (par : Par) : Nat → Nat → Option Nat
  | 0, x => some x
  | k + 1, x => (par x).bind (up par k)

/-- Every tag has fewer than `D` ancestors: level (root = 1) at most `D`. -/
def DepthLe (par : Par) (D : Nat) : Prop := ∀ x, up par D x = none

/-- `MAX_NESTING_DEPTH`. -/
def maxDepth : Nat := 5

theorem up_add (par : Par) : ∀ (a b x : Nat), up par (a + b) x = (up par a x).bind (up par b)
  | 0, b, x => by simp [up]
  | a + 1, b, x => by
    have h : a + 1 + b = (a + b) + 1 := by omega
    rw [h]
    simp only [up]
    cases hp : par x with
    | none => rfl
    | some q => simpa using up_add par a b q

theorem up_none_mono (par : Par) (a d x : Nat) (h : up par a x = none) : up par (a + d) x = none := by
  rw [up_add, h]; rfl

theorem up_none_le (par : Par) (a b x : Nat) (hab : a ≤ b) (h : up par a x = none) : up par b x = none := by
  have := up_none_mono par a (b - a) x h
  have hb : a + (b - a) = b := by omega
  rw [hb] at this; exact this

/-- One step from the top: the `(j+1)`-th ancestor is the parent of the `j`-th. -/
theorem up_succ_top (par : Par) (j x t : Nat) (h : up par (j + 1) x = some t) :
    ∃ c, up par j x = some c ∧ par c = some t := by
  rw [up_add] at h
  cases hc : up par j x with
  | none => rw [hc] at h; cases h
  | some c =>
    rw [hc] at h
    refine ⟨c, rfl, ?_⟩
    simp only [Option.bind_some, up] at h
    cases hp : par c with
    | none => rw [hp] at h; cases h
    | some q => rw [hp] at h; simpa using h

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

/-- `chain_from(start)`: walk upwards, stop at a repeated node; `acc` is `out` (root first because
the model conses where Rust pushes and reverses) and at the same time the `seen` set. -/
def chainUp (par : Par) : Nat → Option Nat → List Nat → List Nat
  | 0, _, acc => acc
  | _ + 1, none, acc => acc
  | f + 1, some p, acc => if p ∈ acc then acc else chainUp par f (par p) (p :: acc)

/-- Number of nodes on the way up from `cur` (at most the fuel). -/
def cnt (par : Par) : Nat → Option Nat → Nat
  | 0, _ => 0
  | _ + 1, none => 0
  | f + 1, some p => cnt par f (par p) + 1

def upO (par : Par) (k : Nat) (o : Option Nat) : Option Nat := o.bind (up par k)

theorem chain_spec (par : Par) (hacyc : ∀ x k, 0 < k → up par k x ≠ some x) :
    ∀ (f : Nat) (cur : Option Nat) (acc : List Nat),
      (∀ k y, upO par k cur = some y → y ∉ acc) →
      (∀ y, y ∈ chainUp par f cur acc ↔ (y ∈ acc ∨ ∃ k, k < f ∧ upO par k cur = some y)) ∧
        (chainUp par f cur acc).length = acc.length + cnt par f cur
  | 0, cur, acc, _ => by
    refine ⟨fun y => ?_, by simp [chainUp, cnt]⟩
    simp only [chainUp]
    constructor
    · exact Or.inl
    · rintro (h | ⟨k, hk, _⟩)
      · exact h
      · omega
  | f + 1, none, acc, _ => by
    refine ⟨fun y => ?_, by simp [chainUp, cnt]⟩
    simp only [chainUp]
    constructor
    · exact Or.inl
    · rintro (h | ⟨k, _, hk⟩)
      · exact h
      · simp [upO] at hk
  | f + 1, some p, acc, hdis => by
    have hp : p ∉ acc := hdis 0 p (by simp [upO, up])
    have hdis' : ∀ k y, upO par k (par p) = some y → y ∉ p :: acc := by
      intro k y hy
      have hy' : up par (k + 1) p = some y := by simpa [up, upO] using hy
      intro hm
      rcases List.mem_cons.mp hm with h | h
      · subst h; exact hacyc y (k + 1) (by omega) hy'
      · exact hdis (k + 1) y (by simpa [upO] using hy') h
    obtain ⟨ih1, ih2⟩ := chain_spec par hacyc f (par p) (p :: acc) hdis'
    have hc : chainUp par (f + 1) (some p) acc = chainUp par f (par p) (p :: acc) := by
      simp [chainUp, hp]
    rw [hc]
    refine ⟨fun y => ?_, by rw [ih2]; simp [cnt]; omega⟩
    rw [ih1 y]
    constructor
    · rintro (h | ⟨k, hk, hy⟩)
      · rcases List.mem_cons.mp h with h | h
        · exact Or.inr ⟨0, by omega, by simp [upO, up, h]⟩
        · exact Or.inl h
      · exact Or.inr ⟨k + 1, by omega, by simpa [upO, up] using hy⟩
    · rintro (h | ⟨k, hk, hy⟩)
      · exact Or.inl (List.mem_cons_of_mem _ h)
      · cases k with
        | zero =>
          have : p = y := by simpa [upO, up] using hy
          exact Or.inl (by simp [this])
        | succ k => exact Or.inr ⟨k, by omega, by simpa [upO, up] using hy⟩

theorem cnt_none (par : Par) : ∀ f, cnt par f none = 0
  | 0 => rfl
  | _ + 1 => rfl

/-- With enough fuel the chain length is a number of steps after which the walk has ended. -/
theorem cnt_up (par : Par) : ∀ (f p : Nat), up par f p = none → up par (cnt par f (some p)) p = none
  | 0, p, h => by simp [up] at h
  | f + 1, p, h => by
    simp only [cnt, up]
    simp only [up] at h
    cases hp : par p with
    | none => rfl
    | some q =>
      rw [hp] at h
      simpa using cnt_up par f q (by simpa using h)

def maxOf : List Nat → Nat
  | [] => 0
  | a :: l => max a (maxOf l)

theorem le_maxOf : ∀ (l : List Nat) (a : Nat), a ∈ l → a ≤ maxOf l
  | [], _, h => by cases h
  | b :: l, a, h => by
    simp only [maxOf]
    rcases List.mem_cons.mp h with h | h
    · subst h; exact Nat.le_max_left _ _
    · exact Nat.le_trans (le_maxOf l a h) (Nat.le_max_right _ _)

/-- `height(id)`: 0 without children, else 1 + the highest child. -/
def height (par : Par) (ids : List Nat) : Nat → Nat → Nat
  | 0, _ => 0
  | f + 1, n => maxOf ((ids.filter (fun c => par c == some n)).map (fun c => height par ids f c + 1))

/-- Every descendant `j` steps below `t` is seen by `height`. -/
theorem height_ge (par : Par) (ids : List Nat) (hkeys : ∀ x q, par x = some q → x ∈ ids) :
    ∀ (j f x t : Nat), up par j x = some t → j ≤ f → j ≤ height par ids f t
  | 0, _, _, _, _, _ => Nat.zero_le _
  | j + 1, 0, _, _, _, hf => by omega
  | j + 1, f + 1, x, t, h, hf => by
    obtain ⟨c, hc, hpc⟩ := up_succ_top par j x t h
    have ih := height_ge par ids hkeys j f x c hc (by omega)
    have hmem : height par ids f c + 1 ∈
        (ids.filter (fun c => par c == some t)).map (fun c => height par ids f c + 1) :=
      List.mem_map.mpr ⟨c, List.mem_filter.mpr ⟨hkeys c t hpc, by simp [hpc]⟩, rfl⟩
    have := le_maxOf _ _ hmem
    simp only [height]
    omega

inductive Verdict where
  | ok
  | selfParent      -- "Cannot set itself as parent."
  | descendant      -- "Cannot set parent to a descendant."
  | tooDeep         -- "Maximum nesting depth exceeded."
deriving DecidableEq

/-- `TagTree::check_parent(this, new_parent)`, same order of checks. -/
def checkParent (par : Par) (ids : List Nat) (fuel : Nat) (this newParent : Option Nat) : Verdict :=
  if (match this, newParent with
      | some t, some p => decide (t = p)
      | _, _ => false) = true then .selfParent
  else if (match this with
      | some t => decide (t ∈ chainUp par fuel newParent [])
      | none => false) = true then .descendant
  else if (chainUp par fuel newParent []).length + 1
      + (match this with
         | some t => height par ids fuel t
         | none => 0) > maxDepth then .tooDeep
  else .ok

theorem checkParent_some_ok (par : Par) (ids : List Nat) (fuel t : Nat) (p : Option Nat) :
    checkParent par ids fuel (some t) p = .ok ↔
      p ≠ some t ∧ t ∉ chainUp par fuel p [] ∧
        (chainUp par fuel p []).length + 1 + height par ids fuel t ≤ maxDepth := by
  unfold checkParent
  by_cases h2 : t ∈ chainUp par fuel p []
  · cases p with
    | none => simp [h2]
    | some q => by_cases h1 : t = q <;> simp [h1, h2]
  · by_cases h3 : (chainUp par fuel p []).length + 1 + height par ids fuel t > maxDepth
    · cases p with
      | none => simp [h2, h3]
      | some q => by_cases h1 : t = q <;> simp [h1, h2, h3] <;> omega
    · cases p with
      | none => simp [h2, h3]; omega
      | some q =>
        by_cases h1 : t = q
        · simp [h1]
        · have h1' : ¬ q = t := fun h => h1 h.symm
          simp [h1, h1', h2, h3]; omega

theorem checkParent_none_ok (par : Par) (ids : List Nat) (fuel : Nat) (p : Option Nat) :
    checkParent par ids fuel none p = .ok ↔ (chainUp par fuel p []).length + 1 ≤ maxDepth := by
  unfold checkParent
  by_cases h3 : (chainUp par fuel p []).length + 1 + 0 > maxDepth
  · simp [h3]
  · simp [h3]; omega

/-- The write: `tn_parent_id = p` for tag `t`. -/
def setParent (par : Par) (t : Nat) (p : Option Nat) : Par := fun x => if x = t then p else par x

/-- Walking up in the new tree is walking up in the old one until `t` is met. -/
theorem up_set (par : Par) (t : Nat) (p : Option Nat) :
    ∀ (k x : Nat), up (setParent par t p) k x = up par k x ∨
      ∃ j, j < k ∧ up par j x = some t ∧ up (setParent par t p) k x = up (setParent par t p) (k - j) t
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

/-- Core of the depth argument, for an existing tag (`h` = its height) and for a new one (`h = 0`). -/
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

/-- **O1 (existing tag).** If the stored tree obeys the depth limit and `check_parent(Some(t), p)`
answers Ok, the tree with `t` moved below `p` obeys it too: no tag deeper than level 5. -/
theorem check_ok_keeps_depth (par : Par) (ids : List Nat) (fuel t : Nat) (p : Option Nat)
    (hinv : DepthLe par maxDepth) (hkeys : ∀ x q, par x = some q → x ∈ ids) (hfuel : maxDepth ≤ fuel)
    (hok : checkParent par ids fuel (some t) p = .ok) :
    DepthLe (setParent par t p) maxDepth := by
  have hacyc := depth_no_cycle par maxDepth hinv
  obtain ⟨hmem, hlen⟩ := chain_spec par hacyc fuel p [] (fun _ _ _ h => by cases h)
  obtain ⟨_, hnotin, hdeep⟩ := (checkParent_some_ok par ids fuel t p).mp hok
  apply set_parent_keeps_depth par maxDepth t p (height par ids fuel t) (cnt par fuel p) hinv
  · intro x j hj
    have hj5 : j < maxDepth := by
      rcases Nat.lt_or_ge j maxDepth with h | h
      · exact h
      · have := up_none_le par maxDepth j x h (hinv x); rw [this] at hj; cases hj
    exact height_ge par ids hkeys j fuel x t hj (by omega)
  · intro q hq k hk
    subst hq
    rcases Nat.lt_or_ge k fuel with h | h
    · exact hnotin ((hmem t).mpr (Or.inr ⟨k, h, by simpa [upO] using hk⟩))
    · have := up_none_le par maxDepth k q (by omega) (hinv q); rw [this] at hk; cases hk
  · intro q hq
    subst hq
    exact cnt_up par fuel q (up_none_le par maxDepth fuel q hfuel (hinv q))
  · rw [hlen] at hdeep
    simp only [List.length_nil, Nat.zero_add] at hdeep
    omega

/-- **O2.** So no request that passes `check_parent` can close a cycle. -/
theorem check_ok_no_cycle (par : Par) (ids : List Nat) (fuel t : Nat) (p : Option Nat)
    (hinv : DepthLe par maxDepth) (hkeys : ∀ x q, par x = some q → x ∈ ids) (hfuel : maxDepth ≤ fuel)
    (hok : checkParent par ids fuel (some t) p = .ok) (x k : Nat) (hk : 0 < k) :
    up (setParent par t p) k x ≠ some x :=
  depth_no_cycle _ maxDepth (check_ok_keeps_depth par ids fuel t p hinv hkeys hfuel hok) x k hk

/-- **O3 (new tag).** A new tag `n` (fresh id: no row, nobody's parent) created below `p` after
`check_parent(None, p)` answered Ok keeps the depth limit. -/
theorem create_ok_keeps_depth (par : Par) (ids : List Nat) (fuel n : Nat) (p : Option Nat)
    (hinv : DepthLe par maxDepth) (hfuel : maxDepth ≤ fuel)
    (hfresh : ∀ x, par x ≠ some n) (hpn : p ≠ some n)
    (hok : checkParent par ids fuel none p = .ok) :
    DepthLe (setParent par n p) maxDepth := by
  have hacyc := depth_no_cycle par maxDepth hinv
  obtain ⟨_, hlen⟩ := chain_spec par hacyc fuel p [] (fun _ _ _ h => by cases h)
  have hzero : ∀ x j, up par j x = some n → j = 0 := by
    intro x j hj
    cases j with
    | zero => rfl
    | succ j =>
      obtain ⟨c, _, hc⟩ := up_succ_top par j x n hj
      exact absurd hc (hfresh c)
  have hdeep := (checkParent_none_ok par ids fuel p).mp hok
  apply set_parent_keeps_depth par maxDepth n p 0 (cnt par fuel p) hinv
  · intro x j hj; have := hzero x j hj; omega
  · intro q hq k hk
    have := hzero q k hk
    subst this
    simp only [up, Option.some.injEq] at hk
    subst hk
    exact hpn hq
  · intro q hq
    subst hq
    exact cnt_up par fuel q (up_none_le par maxDepth fuel q hfuel (hinv q))
  · rw [hlen] at hdeep
    simp only [List.length_nil, Nat.zero_add] at hdeep
    omega

/-- **O4.** The check is not only sufficient for cycles, it is exact: whenever `t` is the new parent
itself or one of its ancestors (so the write would close a cycle), the answer is an error. -/
theorem check_refuses_cycle (par : Par) (ids : List Nat) (fuel t q k : Nat)
    (hinv : DepthLe par maxDepth) (hfuel : maxDepth ≤ fuel) (hk : up par k q = some t) :
    checkParent par ids fuel (some t) (some q) = .selfParent ∨
      checkParent par ids fuel (some t) (some q) = .descendant := by
  have hacyc := depth_no_cycle par maxDepth hinv
  obtain ⟨hmem, _⟩ := chain_spec par hacyc fuel (some q) [] (fun _ _ _ h => by cases h)
  have hkf : k < fuel := by
    rcases Nat.lt_or_ge k fuel with h | h
    · exact h
    · have := up_none_le par maxDepth k q (by omega) (hinv q); rw [this] at hk; cases hk
  have hin : t ∈ chainUp par fuel (some q) [] := (hmem t).mpr (Or.inr ⟨k, hkf, by simpa [upO] using hk⟩)
  unfold checkParent
  by_cases htq : t = q
  · left; simp [htq]
  · right; simp [htq, hin]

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

/-- And such a write would really close a cycle (the refusal is not spurious). -/
theorem refused_write_would_cycle (par : Par) (t q k : Nat) (hk : up par k q = some t) :
    ∃ m, 0 < m ∧ up (setParent par t (some q)) m t = some t := by
  obtain ⟨j, hj⟩ := walk_meets par t (some q) k q hk
  exact ⟨j + 1, by omega, by simp [up, setParent, hj]⟩

/-! ### The tree of the Rust unit tests (`tagtree.rs`, `seed()`), checked by evaluation -/

def seedPar : Par
  | 3 => some 2 | 4 => some 3 | 5 => some 3 | 6 => some 2 | 7 => some 6 | 8 => some 6
  | 9 => some 8 | 11 => some 10 | 12 => some 10 | _ => none

def seedIds : List Nat := [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]

theorem seed_examples :
    chainUp seedPar 13 (seedPar 9) [] = [2, 6, 8] ∧
    height seedPar seedIds 13 2 = 3 ∧
    checkParent seedPar seedIds 13 (some 2) (some 2) = .selfParent ∧
    checkParent seedPar seedIds 13 (some 2) (some 9) = .descendant ∧
    checkParent seedPar seedIds 13 none (some 9) = .ok ∧
    checkParent seedPar seedIds 13 (some 10) (some 9) = .tooDeep ∧
    checkParent seedPar seedIds 13 (some 10) (some 8) = .ok ∧
    checkParent seedPar seedIds 13 (some 3) none = .ok := by decide

/-- The limit is tight: a subtree of height 1 below level 3 is accepted and reaches level 5
exactly (tag 11 then has 4 ancestors). -/
theorem depth_limit_tight :
    checkParent seedPar seedIds 13 (some 10) (some 8) = .ok ∧
    up (setParent seedPar 10 (some 8)) 4 11 = some 2 := by decide

/-! ## 2. Deleting tags: the cascade is complete -/

/-- `tag_ids_with_descendants(ids)`: the given tags and everything below them. -/
def InSub (par : Par) (ids : List Nat) (x : Nat) : Prop := ∃ k r, r ∈ ids ∧ up par k x = some r

/-- **O5.** The deleted set is closed downwards: a tag that stays never has a deleted parent, so
no row is left pointing at a deleted tag, and what stays is still a tree. -/
theorem delete_set_closed (par : Par) (ids : List Nat) (x q : Nat) (hx : ¬ InSub par ids x)
    (hp : par x = some q) : ¬ InSub par ids q := by
  rintro ⟨k, r, hr, hk⟩
  exact hx ⟨k + 1, r, hr, by simp [up, hp, hk]⟩

/-- A tag row as far as the bulk permission gate looks at it. -/
structure TagRow where
  id : Nat
  owner : Option Nat

/-- `any_tag_owned_by_others`: `owner_id IS NOT NULL AND owner_id <> user`. -/
def anyOwnedByOthers (rows : List TagRow) (uid : Nat) (sel : List Nat) : Bool :=
  rows.any (fun r => decide (r.id ∈ sel) && r.owner.isSome && r.owner != some uid)

/-- The gate of `bulk_edit_objects` `delete` for tags, evaluated under the tree lock: superuser,
or model permission and no foreign tag among the tags to delete (`locked` = the recursive query
inside the transaction). -/
def bulkDeleteGate (su hasPerm : Bool) (rows : List TagRow) (uid : Nat) (locked : List Nat) : Bool :=
  su || (hasPerm && !anyOwnedByOthers rows uid locked)

/-- **O6.** A user who is not superuser can bulk-delete only when holding `delete_tag` and when every
tag that goes away - the named ones and every descendant the cascade reaches - is their own or
unowned. `hsql`: the recursive query returns the descendants closure. -/
theorem bulk_delete_covers_descendants (par : Par) (rows : List TagRow) (uid : Nat) (hasPerm : Bool)
    (req locked : List Nat) (hsql : ∀ r ∈ rows, InSub par req r.id → r.id ∈ locked)
    (hgate : bulkDeleteGate false hasPerm rows uid locked = true) :
    hasPerm = true ∧ ∀ r ∈ rows, InSub par req r.id → r.owner = none ∨ r.owner = some uid := by
  simp only [bulkDeleteGate, Bool.false_or, Bool.and_eq_true, Bool.not_eq_true'] at hgate
  refine ⟨hgate.1, fun r hr hsub => ?_⟩
  have hno := hgate.2
  simp only [anyOwnedByOthers] at hno
  have hall := List.any_eq_false.mp hno r hr
  have hin : r.id ∈ locked := hsql r hr hsub
  cases ho : r.owner with
  | none => exact Or.inl rfl
  | some o =>
    right
    simp [hin, ho] at hall
    rw [hall]

/-! ## 3. Name uniqueness per owner -/

/-- A row of one of the four tables (`name`, `owner_id`); names as numbers. -/
structure Row where
  id : Nat
  name : Nat
  owner : Option Nat
deriving DecidableEq

/-- `EXISTS_SQL`: another row with this name and the same owner (`IS NOT DISTINCT FROM`). -/
def existsNameOwner (rows : List Row) (name : Nat) (owner : Option Nat) (exclude : Option Nat) : Bool :=
  rows.any (fun r => r.name == name && r.owner == owner && exclude != some r.id)

/-- What the two unique indexes of the tables demand: `(name, owner)` unique for owned rows,
`name` unique among the unowned ones. -/
def Uniq (rows : List Row) : Prop :=
  ∀ a ∈ rows, ∀ b ∈ rows, a.name = b.name → a.owner = b.owner → a.id = b.id

/-- The validated request data: `None` = key absent (`Validated.name`, `Validated.owner`). -/
structure Req where
  name : Option Nat
  owner : Option (Option Nat)

/-- `run_validators_and_validate` for an update, name/owner part: the `UniqueTogetherValidator`
and `MatchingModelSerializer.validate` (`matching_validate_target`). `true` = passes. -/
def earlyChecks (rows : List Row) (uid : Nat) (inst : Row) (v : Req) : Bool :=
  let nameChanged := match v.name with
    | some n => n != inst.name
    | none => false
  let ownerChanged := match v.owner with
    | some o => o != inst.owner
    | none => false
  let name := v.name.getD inst.name
  let owner := v.owner.getD inst.owner
  let validator := (nameChanged || ownerChanged) && owner.isSome && existsNameOwner rows name owner (some inst.id)
  let matching :=
    if v.name.isNone && v.owner.isNone then false
    else existsNameOwner rows (v.name.getD inst.name)
      (match v.owner with
       | some o => o
       | none => some uid) (some inst.id)
  !validator && !matching

/-- `apply_validated` (name and owner) + the UPDATE of the row. -/
def applyUpdate (rows : List Row) (old : Row) (v : Req) : List Row :=
  rows.map (fun r => if r.id = old.id then ⟨old.id, v.name.getD old.name, v.owner.getD old.owner⟩ else r)

namespace Finding

/-- The late check of `update` as it was: only when `owner` is in the request. -/
def lateCheckOld (rows : List Row) (old : Row) (v : Req) : Bool :=
  match v.owner with
  | some o => !existsNameOwner rows (v.name.getD old.name) o (some old.id)
  | none => true

/-- Two unowned objects "10" (id 1) and "11" (id 2). -/
def rows0 : List Row := [⟨1, 10, none⟩, ⟨2, 11, none⟩]

/-- **Finding O-F1.** `PATCH {"name": "10"}` on the unowned object 2 by user 7 passes every check
of the old code (the validator skips unowned objects, `MatchingModelSerializer.validate` looks at the
names of user 7, the late check runs only with `owner` in the request) and the UPDATE then writes a
second unowned "10": the partial unique index `*_name_uniq` refuses it and the request ends as a
raw database error (500) instead of the 400 "Object violates owner / name unique constraint". -/
theorem rename_unowned_passes_all_checks :
    Uniq rows0 ∧
    earlyChecks rows0 7 ⟨2, 11, none⟩ ⟨some 10, none⟩ = true ∧
    lateCheckOld rows0 ⟨2, 11, none⟩ ⟨some 10, none⟩ = true ∧
    ¬ Uniq (applyUpdate rows0 ⟨2, 11, none⟩ ⟨some 10, none⟩) := by
  refine ⟨?_, by decide, by decide, ?_⟩
  · intro a ha b hb
    simp only [rows0, List.mem_cons, List.not_mem_nil, or_false] at ha hb
    rcases ha with rfl | rfl <;> rcases hb with rfl | rfl <;> simp
  · intro h
    have := h ⟨1, 10, none⟩ (by decide) ⟨2, 10, none⟩ (by decide) rfl rfl
    simp at this

end Finding

/-- `late_unique_probe` + `exists_tx` (fixed `update`): the probe runs when `owner` is in the
request (as before) or the name changes, against the owner the row will have. -/
def lateCheck (rows : List Row) (old : Row) (v : Req) : Bool :=
  let name := v.name.getD old.name
  let owner := v.owner.getD old.owner
  if v.owner.isSome || name != old.name then !existsNameOwner rows name owner (some old.id) else true

theorem exists_false {rows : List Row} {name : Nat} {owner : Option Nat} {ex : Option Nat}
    (h : existsNameOwner rows name owner ex = false) (b : Row) (hb : b ∈ rows) (hn : b.name = name)
    (ho : b.owner = owner) : ex = some b.id := by
  have := List.any_eq_false.mp h b hb
  simpa [hn, ho] using this

/-- **O7 (after the fix).** An update that passes the late check keeps the names unique per owner:
the UPDATE can no longer run into the unique indexes (sequentially), whatever the request names. -/
theorem update_keeps_unique (rows : List Row) (old : Row) (v : Req) (hold : old ∈ rows)
    (hu : Uniq rows) (hc : lateCheck rows old v = true) : Uniq (applyUpdate rows old v) := by
  have hnew : ∀ b ∈ rows, b.id ≠ old.id → b.name = v.name.getD old.name →
      b.owner = v.owner.getD old.owner → False := by
    intro b hb hid hn ho
    unfold lateCheck at hc
    by_cases hrun : (v.owner.isSome || v.name.getD old.name != old.name) = true
    · simp only [hrun, ↓reduceIte] at hc
      have := exists_false (by simpa using hc) b hb hn ho
      simp only [Option.some.injEq] at this
      exact hid this.symm
    · simp only [Bool.or_eq_true, bne_iff_ne, ne_eq, not_or, Decidable.not_not] at hrun
      have hown : v.owner.getD old.owner = old.owner := by
        cases hvo : v.owner with
        | none => rfl
        | some o => rw [hvo] at hrun; simp at hrun
      exact hid (hu b hb old hold (by rw [hn, hrun.2]) (by rw [ho, hown]))
  intro a' ha' b' hb' hn ho
  simp only [applyUpdate, List.mem_map] at ha' hb'
  obtain ⟨a, ha, rfl⟩ := ha'
  obtain ⟨b, hb, rfl⟩ := hb'
  by_cases hia : a.id = old.id <;> by_cases hib : b.id = old.id
  · simp [hia, hib]
  · simp only [hia, hib, ite_true, ite_false] at hn ho ⊢
    exact (hnew b hb hib hn.symm ho.symm).elim
  · simp only [hia, hib, ite_true, ite_false] at hn ho ⊢
    exact (hnew a ha hia hn ho).elim
  · simp only [hia, hib, ite_false] at hn ho ⊢
    exact hu a ha b hb hn ho

/-- The counterexample of the finding is refused now. -/
theorem rename_unowned_refused :
    lateCheck Finding.rows0 ⟨2, 11, none⟩ ⟨some 10, none⟩ = false := by decide

/-- The fix adds no refusal for a request that changes neither name nor owner. -/
theorem untouched_name_never_refused (rows : List Row) (old : Row) (v : Req) (ho : v.owner = none)
    (hn : v.name = none ∨ v.name = some old.name) : lateCheck rows old v = true := by
  rcases hn with hn | hn <;> simp [lateCheck, ho, hn]

/-- **O8.** `create`: the insert happens only when `exists_tx(name, owner, None)` is false, with
the owner the row really gets, so a new object never duplicates a name of its owner. -/
theorem create_keeps_unique (rows : List Row) (new : Row) (hu : Uniq rows)
    (hfresh : ∀ r ∈ rows, r.id ≠ new.id)
    (hc : existsNameOwner rows new.name new.owner none = false) : Uniq (rows ++ [new]) := by
  intro a ha b hb hn ho
  simp only [List.mem_append, List.mem_singleton] at ha hb
  rcases ha with ha | rfl <;> rcases hb with hb | rfl
  · exact hu a ha b hb hn ho
  · have := exists_false hc a ha hn ho; cases this
  · have := exists_false hc b hb hn.symm ho.symm; cases this
  · rfl

/-! ## 4. `bulk_edit_objects` `set_permissions`: the owner rule -/

/-- The `UPDATE .. SET owner_id` of `set_permissions` for one object: `req` = the `owner` key
(`None` absent, `Some(None)` null), `cur` the stored owner. -/
def bulkOwner (merge : Bool) (req : Option (Option Nat)) (cur : Option Nat) : Option Nat :=
  match req with
  | none => cur
  | some o =>
    if !merge || o.isSome then
      (if merge then (if cur.isNone then o else cur) else o)
    else cur

/-- **O9.** With `merge` an object that has an owner keeps it, and nobody loses ownership to
`null`; without `merge` the requested owner is written as it is. -/
theorem bulk_owner_rules (req : Option (Option Nat)) (cur : Option Nat) :
    (∀ u, cur = some u → bulkOwner true req cur = some u) ∧
    (cur = none → bulkOwner true req cur = (req.getD none)) ∧
    (∀ o, req = some o → bulkOwner false req cur = o) ∧
    (req = none → ∀ m, bulkOwner m req cur = cur) := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro u hu; subst hu
    cases req with
    | none => rfl
    | some o => cases o <;> simp [bulkOwner]
  · intro hc; subst hc
    cases req with
    | none => rfl
    | some o => cases o <;> simp [bulkOwner]
  · intro o ho; subst ho; simp [bulkOwner]
  · intro h m; subst h; rfl

/-- The non-superuser gate of `bulk_edit_objects` (both operations): model permission and no
selected object owned by somebody else. -/
def bulkGate (su hasPerm : Bool) (rows : List TagRow) (uid : Nat) (sel : List Nat) : Bool :=
  su || (hasPerm && !anyOwnedByOthers rows uid sel)

/-- **O10.** One foreign object in the selection refuses the whole bulk request of a
non-superuser: there is no partial edit. -/
theorem bulk_one_foreign_refuses (hasPerm : Bool) (rows : List TagRow) (uid : Nat) (sel : List Nat)
    (r : TagRow) (hr : r ∈ rows) (hs : r.id ∈ sel) (o : Nat) (ho : r.owner = some o) (hne : o ≠ uid) :
    bulkGate false hasPerm rows uid sel = false := by
  have : anyOwnedByOthers rows uid sel = true := by
    simp only [anyOwnedByOthers, List.any_eq_true]
    exact ⟨r, hr, by simp [hs, ho, hne]⟩
  simp [bulkGate, this]

end PaperRustProof.Objects

#print axioms PaperRustProof.Objects.check_ok_keeps_depth
#print axioms PaperRustProof.Objects.check_ok_no_cycle
#print axioms PaperRustProof.Objects.create_ok_keeps_depth
#print axioms PaperRustProof.Objects.check_refuses_cycle
#print axioms PaperRustProof.Objects.refused_write_would_cycle
#print axioms PaperRustProof.Objects.seed_examples
#print axioms PaperRustProof.Objects.depth_limit_tight
#print axioms PaperRustProof.Objects.delete_set_closed
#print axioms PaperRustProof.Objects.bulk_delete_covers_descendants
#print axioms PaperRustProof.Objects.Finding.rename_unowned_passes_all_checks
#print axioms PaperRustProof.Objects.update_keeps_unique
#print axioms PaperRustProof.Objects.rename_unowned_refused
#print axioms PaperRustProof.Objects.untouched_name_never_refused
#print axioms PaperRustProof.Objects.create_keeps_unique
#print axioms PaperRustProof.Objects.bulk_owner_rules
#print axioms PaperRustProof.Objects.bulk_one_foreign_refuses
