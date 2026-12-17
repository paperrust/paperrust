/-
  pl-ocr: OCR pipeline (page selection, parallel pages, page pool, render budget, text layer,
  thumbnails, engine idle release).

  Rust modelled (crates/pl-ocr/src):
  * `pipeline.rs` : `ordered_shared` - parallel produce/work with abort flag, results by index,
                    smallest-index error wins
  * `permits.rs`  : `PagePool` - `State::can_take` (rank: fewer held permits, then ticket),
                    `DocShare::acquire` and `Drop for PagePermit` (counters)
  * `render.rs`   : `RenderBudget` (AUD-1b, new), `page_pixels` on the A4/A0 examples
  * `native.rs`   : `parse_pages` range groups (finding O-1, before and after the fix)
  * `args.rs`     : mode flags (`force_ocr` / `redo_ocr` / `skip_text`)
  * `pdfwrite.rs` : `page_rotation`, `display_matrix`
  * `thumbnail.rs`: `posterize` look-up table
  * `tesslib.rs`  : `parse_idle_secs`, `reaper_tick`, the partition of `release_idle`

  Modelling assumptions:
  * Pipeline: `produce(i)` and `work(i, t)` are deterministic per page (the outcome of page i does
    not depend on timing). The abort schedule (when the caller thread sees the abort flag) is
    arbitrary; it is the stop index `s` with the constraints the code enforces. Results arrive
    in any order (a permutation).
  * Page pool: documents are list positions, the permit of a page is not modelled beyond its
    counter effect; the condition variable is not modelled (only safety, not liveness of waits).
  * Render budget: the budget's operations are atomic (mutex); waiting is modelled as "the
    acquire step happens only when it fits".
  * `parse_pages`: `usize` is 64 bit; wrapping is release behaviour (`overflow-checks` off), in
    debug the old code panicked.
  * `page_rotation`: the `/Rotate` value after the `f64 -> i64` cast is any integer; Rust `%` is
    `Int.tmod`.
  * `display_matrix`: exact arithmetic over the integers instead of `f64`.
  * Durations are whole seconds.
-/

namespace PaperRustProof.Ocr

/-! ## 1. Ordered parallel pages: same result as the serial loop for every abort schedule -/

section Pipeline

variable {E : Type}

/-- The serial loop (`jobs <= 1`): first page with an error (from `produce` or `work`). -/
def serial (err : Nat → Option E) : Nat → Option (Nat × E)
  | 0 => none
  | n + 1 => match serial err n with
    | some x => some x
    | none => (err n).map (fun e => (n, e))

theorem serial_some (err : Nat → Option E) :
    ∀ n j e, serial err n = some (j, e) → j < n ∧ err j = some e ∧ ∀ k < j, err k = none := by
  intro n
  induction n with
  | zero => intro j e h; simp [serial] at h
  | succ n ih =>
    intro j e h
    simp only [serial] at h
    cases hs : serial err n with
    | some x =>
      rw [hs] at h; simp at h; subst h
      obtain ⟨a, b, c⟩ := ih j e hs
      exact ⟨by omega, b, c⟩
    | none =>
      rw [hs] at h
      cases he : err n with
      | none => rw [he] at h; simp at h
      | some e' =>
        rw [he] at h; simp at h; obtain ⟨rfl, rfl⟩ := h
        refine ⟨by omega, he, fun k hk => ?_⟩
        have gen : ∀ m, serial err m = none → ∀ k < m, err k = none := by
          intro m
          induction m with
          | zero => intro _ k hk; omega
          | succ m ihm =>
            intro hm k hk
            simp only [serial] at hm
            cases hsm : serial err m with
            | some x => rw [hsm] at hm; simp at hm
            | none =>
              rw [hsm] at hm
              by_cases hkm : k = m
              · subst hkm; cases hek : err k with
                | none => rfl
                | some _ => rw [hek] at hm; simp at hm
              · exact ihm hsm k (by omega)
        exact gen n hs k hk

theorem serial_none (err : Nat → Option E) : ∀ n, serial err n = none → ∀ k < n, err k = none := by
  intro n
  induction n with
  | zero => intro _ k hk; omega
  | succ n ih =>
    intro h k hk
    simp only [serial] at h
    cases hs : serial err n with
    | some x => rw [hs] at h; simp at h
    | none =>
      rw [hs] at h
      by_cases hkn : k = n
      · subst hkn; cases hek : err k with
        | none => rfl
        | some _ => rw [hek] at h; simp at h
      · exact ih hs k (by omega)

/-- The collection loop after the scope: keep the error with the smaller page index. -/
def pick (acc : Option (Nat × E)) (x : Nat × E) : Option (Nat × E) :=
  match acc with
  | none => some x
  | some y => if x.1 < y.1 then some x else some y

theorem pick_spec : ∀ (c : List (Nat × E)) (acc : Option (Nat × E)),
    (c.foldl pick acc = none ↔ acc = none ∧ c = []) ∧
    ∀ r, c.foldl pick acc = some r → (r ∈ c ∨ acc = some r) ∧
      (∀ x ∈ c, r.1 ≤ x.1) ∧ (∀ y, acc = some y → r.1 ≤ y.1) := by
  intro c
  induction c with
  | nil =>
    intro acc
    refine ⟨by simp, ?_⟩
    intro r hr
    simp only [List.foldl_nil] at hr
    subst hr
    refine ⟨Or.inr rfl, by simp, ?_⟩
    intro y hy; cases hy; exact Nat.le_refl _
  | cons x c ih =>
    intro acc
    simp only [List.foldl_cons]
    obtain ⟨h1, h2⟩ := ih (pick acc x)
    refine ⟨?_, ?_⟩
    · rw [h1]; cases acc <;> simp [pick] <;> split <;> simp
    · intro r hr
      obtain ⟨m, lo, la⟩ := h2 r hr
      cases acc with
      | none =>
        simp only [pick] at m la
        refine ⟨?_, ?_, by simp⟩
        · rcases m with m | m
          · exact Or.inl (List.mem_cons_of_mem _ m)
          · simp at m; subst m; simp
        · intro y hy
          simp only [List.mem_cons] at hy
          rcases hy with rfl | hy
          · exact la _ rfl
          · exact lo y hy
      | some z =>
        simp only [pick] at m la
        by_cases hxz : x.1 < z.1
        · simp only [hxz, ite_true] at m la
          have := la x rfl
          refine ⟨?_, ?_, ?_⟩
          · rcases m with m | m
            · exact Or.inl (List.mem_cons_of_mem _ m)
            · simp at m; subst m; simp
          · intro y hy; simp only [List.mem_cons] at hy
            rcases hy with rfl | hy
            · exact this
            · exact lo y hy
          · intro y hy; simp at hy; subst hy; omega
        · simp only [hxz, ite_false] at m la
          have := la z rfl
          refine ⟨?_, ?_, ?_⟩
          · rcases m with m | m
            · exact Or.inl (List.mem_cons_of_mem _ m)
            · exact Or.inr m
          · intro y hy; simp only [List.mem_cons] at hy
            rcases hy with rfl | hy
            · omega
            · exact lo y hy
          · intro y hy; simp at hy; subst hy; exact this

/-- Errors reported by the workers for the pages `0 .. s-1` that were handed over. -/
def workErrs (err : Nat → Option E) (s : Nat) : List (Nat × E) :=
  (List.range s).filterMap (fun i => (err i).map (fun e => (i, e)))

theorem mem_workErrs (err : Nat → Option E) (s : Nat) (x : Nat × E) :
    x ∈ workErrs err s ↔ x.1 < s ∧ err x.1 = some x.2 := by
  obtain ⟨i, e⟩ := x
  simp only [workErrs, List.mem_filterMap, List.mem_range]
  constructor
  · rintro ⟨a, ha, h⟩
    cases hea : err a with
    | none => rw [hea] at h; simp at h
    | some e' => rw [hea] at h; simp at h; obtain ⟨rfl, rfl⟩ := h; exact ⟨ha, hea⟩
  · rintro ⟨hi, he⟩; exact ⟨i, hi, by simp [he]⟩

/-- **O1.** `ordered_shared` with `jobs > 1` returns the same error as the serial loop, for every
abort schedule and every arrival order of the results. `err i` is the outcome of page `i`
(`prodErr i`: the error comes from `produce`). The caller stops at page `s`: all pages before it
were produced without error (else it would have stopped there), and it stops only at the end, at
a produce error, or after a worker reported an error (abort flag). -/
theorem ordered_eq_serial (err : Nat → Option E) (prodErr : Nat → Bool) (n s : Nat)
    (hprod : ∀ i, prodErr i = true → err i ≠ none)
    (hs : s ≤ n) (_hbefore : ∀ i < s, prodErr i = false)
    (hstop : s = n ∨ (s < n ∧ prodErr s = true) ∨ ∃ i < s, err i ≠ none)
    (arrived : List (Nat × E)) (harr : arrived.Perm (workErrs err s)) :
    let init := if s < n ∧ prodErr s = true then (err s).map (fun e => (s, e)) else none
    arrived.foldl pick init = serial err n := by
  intro init
  obtain ⟨hnone, hsome⟩ := pick_spec arrived init
  have memA : ∀ x, x ∈ arrived ↔ x.1 < s ∧ err x.1 = some x.2 := fun x => by
    rw [harr.mem_iff, mem_workErrs]
  have hinit : ∀ y, init = some y → y.1 = s ∧ s < n ∧ err s = some y.2 := by
    intro y hy
    simp only [init] at hy
    split at hy
    · rename_i hc
      cases he : err s with
      | none => rw [he] at hy; simp at hy
      | some e => rw [he] at hy; simp at hy; subst hy; exact ⟨rfl, hc.1, rfl⟩
    · simp at hy
  cases hr : arrived.foldl pick init with
  | none =>
    obtain ⟨hi, ha⟩ := hnone.mp hr
    have hall : ∀ k < n, err k = none := by
      intro k hk
      rcases hstop with rfl | ⟨hsn, hp⟩ | ⟨i, hi', he⟩
      · cases hek : err k with
        | none => rfl
        | some e => exact absurd ((memA (k, e)).mpr ⟨hk, hek⟩) (by rw [ha]; simp)
      · exfalso
        have := hprod s hp
        cases hes : err s with
        | none => exact this hes
        | some e => simp [init, hsn, hp, hes] at hi
      · exfalso
        cases hei : err i with
        | none => exact he hei
        | some e => exact absurd ((memA (i, e)).mpr ⟨hi', hei⟩) (by rw [ha]; simp)
    cases hser : serial err n with
    | none => rfl
    | some x =>
      obtain ⟨a, b, _⟩ := serial_some err n x.1 x.2 hser
      rw [hall _ a] at b; simp at b
  | some r =>
    obtain ⟨m, lo, la⟩ := hsome r hr
    have hr' : r.1 < n ∧ err r.1 = some r.2 := by
      rcases m with m | m
      · have := (memA r).mp m; exact ⟨by omega, this.2⟩
      · have := hinit r m; exact ⟨by omega, by rw [this.1]; exact this.2.2⟩
    -- every error before r.1 would have been collected
    have hmin : ∀ k < r.1, err k = none := by
      intro k hk
      cases hek : err k with
      | none => rfl
      | some e =>
        exfalso
        have hks : k < s := by
          rcases m with m | m
          · have := (memA r).mp m; omega
          · have := hinit r m; omega
        have := lo (k, e) ((memA (k, e)).mpr ⟨hks, hek⟩)
        simp at this; omega
    cases hser : serial err n with
    | none =>
      have := serial_none err n hser r.1 hr'.1
      rw [this] at hr'; simp at hr'
    | some x =>
      obtain ⟨a, b, c⟩ := serial_some err n x.1 x.2 hser
      have hx : x.1 = r.1 := by
        rcases Nat.lt_trichotomy x.1 r.1 with h | h | h
        · rw [hmin _ h] at b; simp at b
        · exact h
        · have := c r.1 h; rw [this] at hr'; simp at hr'
      rw [hx, hr'.2] at b
      simp at b
      obtain ⟨r1, r2⟩ := r; obtain ⟨x1, x2⟩ := x
      simp only at hx b
      subst hx b; rfl

/-- **O2.** Results arriving in any order land in their page's slot: the output vector is the
serial one (every page exactly once, in page order). -/
theorem slots_in_page_order {R : Type} (v : Nat → R) (n : Nat) (rs : List (Nat × R))
    (h : rs.Perm ((List.range n).map (fun i => (i, v i)))) :
    ∀ i < n, (rs.find? (fun x => x.1 == i)).map Prod.snd = some (v i) := by
  intro i hi
  have mem : ∀ x, x ∈ rs ↔ x.1 < n ∧ x.2 = v x.1 := by
    intro x; rw [h.mem_iff]; simp only [List.mem_map, List.mem_range]
    constructor
    · rintro ⟨a, ha, rfl⟩; exact ⟨ha, rfl⟩
    · rintro ⟨h1, h2⟩; refine ⟨x.1, h1, ?_⟩; obtain ⟨a, b⟩ := x; simp only at h2 ⊢; rw [h2]
  cases hf : rs.find? (fun x => x.1 == i) with
  | none =>
    have := List.find?_eq_none.mp hf (i, v i) ((mem _).mpr ⟨hi, rfl⟩)
    simp at this
  | some x =>
    have p := List.find?_some hf
    have mx := (mem x).mp (List.mem_of_find?_eq_some hf)
    simp only [beq_iff_eq] at p
    simp [mx.2, p]

end Pipeline

/-! ## 2. Page pool: counters and fair ranking -/

/-- Rank `(held, ticket)`, lexicographic. -/
def rankLt (a b : Nat × Nat) : Prop := a.1 < b.1 ∨ (a.1 = b.1 ∧ a.2 < b.2)

instance (a b : Nat × Nat) : Decidable (rankLt a b) := by unfold rankLt; infer_instance

/-- Eligible waiters ranked before `(mine, ticket)` (`State::can_take`, `before`). -/
def before (elig : Nat → Option Nat) (ws : List (Nat × Nat)) (mine ticket : Nat) : Nat :=
  (ws.filter (fun w => decide (w.2 ≠ ticket) && match elig w.1 with
    | some h => decide (rankLt (h, w.2) (mine, ticket))
    | none => false)).length

def canTake (free : Nat) (elig : Nat → Option Nat) (ws : List (Nat × Nat)) (doc ticket : Nat) : Prop :=
  free ≠ 0 ∧ ∃ mine, elig doc = some mine ∧ before elig ws mine ticket < free

theorem filter_len_lt {α : Type} (p q : α → Bool) :
    ∀ (l : List α), (∀ x ∈ l, p x = true → q x = true) →
      (∃ x ∈ l, q x = true ∧ p x = false) → (l.filter p).length < (l.filter q).length := by
  intro l
  induction l with
  | nil => intro _ ⟨x, hx, _⟩; simp at hx
  | cons a l ih =>
    intro hpq ⟨x, hx, hq, hp⟩
    have hle : ∀ (l : List α), (∀ x ∈ l, p x = true → q x = true) → (l.filter p).length ≤ (l.filter q).length := by
      intro l
      induction l with
      | nil => intro _; simp
      | cons b l ihl =>
        intro h
        have := ihl (fun y hy => h y (by simp [hy]))
        simp only [List.filter_cons]
        cases hpb : p b <;> cases hqb : q b <;> simp
        · omega
        · omega
        · have := h b (by simp) hpb; rw [hqb] at this; simp at this
        · omega
    simp only [List.filter_cons]
    simp only [List.mem_cons] at hx
    rcases hx with rfl | hx
    · rw [hp, hq]; simp
      have := hle l (fun y hy => hpq y (by simp [hy])); omega
    · have := ih (fun y hy => hpq y (by simp [hy])) ⟨x, hx, hq, hp⟩
      cases hpa : p a <;> cases hqa : q a <;> simp
      · exact this
      · omega
      · have := hpq a (by simp) hpa; rw [hqa] at this; simp at this
      · omega

/-- **O3.** No overtaking: if a waiter may take a permit, every eligible waiter ranked before
it (fewer permits held, or as many and an earlier ticket) may take one too. So a document holding
fewer permits is never starved by one holding more (tickets are unique). -/
theorem can_take_monotone (free : Nat) (elig : Nat → Option Nat) (ws : List (Nat × Nat))
    (huniq : ∀ x ∈ ws, ∀ y ∈ ws, x.2 = y.2 → x = y)
    (w v : Nat × Nat) (hw : w ∈ ws) (hv : v ∈ ws)
    (hcan : canTake free elig ws w.1 w.2)
    (hv' : ∃ hv, elig v.1 = some hv ∧ ∀ hw, elig w.1 = some hw → rankLt (hv, v.2) (hw, w.2)) :
    canTake free elig ws v.1 v.2 := by
  obtain ⟨hf, mine, hm, hb⟩ := hcan
  obtain ⟨hvv, hvs, hrank⟩ := hv'
  have hr := hrank mine hm
  refine ⟨hf, hvv, hvs, ?_⟩
  have hvw : v.2 ≠ w.2 := by
    intro h; have := huniq v hv w hw h; subst this
    rw [hm] at hvs; simp at hvs; subst hvs; simp [rankLt] at hr
  have : before elig ws hvv v.2 < before elig ws mine w.2 := by
    unfold before
    apply filter_len_lt
    · intro x hx hp
      simp only [Bool.and_eq_true, decide_eq_true_eq] at hp ⊢
      obtain ⟨hxt, hp⟩ := hp
      cases hex : elig x.1 with
      | none => rw [hex] at hp; simp at hp
      | some hx' =>
        rw [hex] at hp; simp only [decide_eq_true_eq] at hp
        refine ⟨?_, by simp only [decide_eq_true_eq]; simp only [rankLt] at hp hr ⊢; omega⟩
        intro hxw
        have := huniq x hx w hw hxw; subst this
        rw [hm] at hex; simp at hex; subst hex
        simp only [rankLt] at hp hr; omega
    · refine ⟨v, hv, ?_, by simp⟩
      simp only [Bool.and_eq_true, decide_eq_true_eq, hvs]
      exact ⟨hvw, by simpa using hr⟩
  omega

/-- Pool operations: `acquire` by document `i` (only when `can_take`, which implies a free
permit and held < cap) and the drop of a permit of document `i`. -/
inductive POp where
  | acquire (i : Nat)
  | release (i : Nat)

def pstep (caps : List Nat) : Nat × List Nat → POp → Nat × List Nat
  | (free, hs), .acquire i =>
    if free ≠ 0 ∧ hs.getD i 0 < caps.getD i 0 ∧ i < hs.length then (free - 1, hs.modify i (· + 1)) else (free, hs)
  | (free, hs), .release i =>
    if 0 < hs.getD i 0 then (free + 1, hs.modify i (· - 1)) else (free, hs)

theorem getD_modify (f : Nat → Nat) (l : List Nat) (i j : Nat) :
    (l.modify i f).getD j 0 = if i = j ∧ j < l.length then f (l.getD j 0) else l.getD j 0 := by
  simp only [List.getD_eq_getElem?_getD, List.getElem?_modify]
  by_cases hj : j < l.length
  · rw [List.getElem?_eq_getElem hj]; by_cases h : i = j <;> simp [h, hj]
  · rw [List.getElem?_eq_none (by omega)]; simp [hj]

theorem sum_modify (f : Nat → Nat) : ∀ (l : List Nat) (i : Nat), i < l.length →
    (l.modify i f).sum + l.getD i 0 = l.sum + f (l.getD i 0) := by
  intro l
  induction l with
  | nil => intro i h; simp at h
  | cons x l ih =>
    intro i h
    cases i with
    | zero => simp [List.modify]; omega
    | succ i =>
      have := ih i (by simp at h; omega)
      simp only [List.modify_succ_cons, List.sum_cons, List.getD_cons_succ]; omega

theorem getD_pos_lt (l : List Nat) (i : Nat) (h : 0 < l.getD i 0) : i < l.length := by
  rcases Nat.lt_or_ge i l.length with h' | h'
  · exact h'
  · rw [List.getD_eq_getElem?_getD, List.getElem?_eq_none h'] at h; simp at h

/-- **O4.** Under every sequence of acquires and releases: free permits plus the permits held by
all documents equal the pool size (no permit lost or duplicated, `free -= 1` never underflows),
and no document holds more than its cap. -/
theorem pool_invariant (size : Nat) (caps : List Nat) :
    ∀ (ops : List POp) (free : Nat) (hs : List Nat), free + hs.sum = size → (∀ j, hs.getD j 0 ≤ caps.getD j 0) →
      let st := ops.foldl (pstep caps) (free, hs)
      st.1 + st.2.sum = size ∧ ∀ j, st.2.getD j 0 ≤ caps.getD j 0 := by
  intro ops
  induction ops with
  | nil => intro free hs h1 h2; exact ⟨h1, h2⟩
  | cons op ops ih =>
    intro free hs h1 h2
    simp only [List.foldl_cons]
    cases op with
    | acquire i =>
      simp only [pstep]
      split
      · rename_i hc
        have hsum := sum_modify (· + 1) hs i hc.2.2
        refine ih _ _ (by omega) ?_
        intro j; rw [getD_modify]; split
        · rename_i hij; obtain ⟨rfl, _⟩ := hij; omega
        · exact h2 j
      · exact ih _ _ h1 h2
    | release i =>
      simp only [pstep]
      split
      · rename_i hc
        have hsum := sum_modify (· - 1) hs i (getD_pos_lt hs i hc)
        refine ih _ _ (by omega) ?_
        intro j; rw [getD_modify]; split
        · rename_i hij; obtain ⟨rfl, _⟩ := hij; have := h2 i; omega
        · exact h2 j
      · exact ih _ _ h1 h2

/-! ## 3. Render budget for large pages (AUD-1b) -/

def LARGE : Nat := 64000000
def MAXPX : Nat := 400000000

/-- `RenderBudget::charge`. -/
def charge (max px : Nat) : Nat := if px ≤ LARGE then 0 else min px max

inductive ROp where
  /-- `acquire(px)`: proceeds (or `try_acquire` succeeds) only when it fits. -/
  | acquire (px : Nat)
  /-- Drop of the reservation at position `i`. -/
  | drop (i : Nat)

/-- State: `used` and the outstanding reservations. -/
def rstep (max : Nat) : Nat × List Nat → ROp → Nat × List Nat
  | (u, rs), .acquire px =>
    let a := charge max px
    if a = 0 then (u, rs) else if u + a ≤ max then (u + a, rs ++ [a]) else (u, rs)
  | (u, rs), .drop i => (u - rs.getD i 0, rs.eraseIdx i)

theorem sum_eraseIdx : ∀ (r : List Nat) (i : Nat), (r.eraseIdx i).sum + r.getD i 0 = r.sum := by
  intro r
  induction r with
  | nil => intro i; simp
  | cons x r ih =>
    intro i
    cases i with
    | zero => simp; omega
    | succ i => have := ih i; simp only [List.eraseIdx_cons_succ, List.sum_cons, List.getD_cons_succ]; omega

/-- **O5 (AUD-1b).** Under every interleaving of parallel pages of all documents, the pixels of
large rasters in flight never exceed the budget (400 Mpx), and `used` is exactly the sum of the
outstanding reservations (a dropped reservation gives back what it took). -/
theorem render_budget_invariant (max : Nat) :
    ∀ (ops : List ROp) (u : Nat) (rs : List Nat), u = rs.sum → u ≤ max →
      let st := ops.foldl (rstep max) (u, rs)
      st.1 = st.2.sum ∧ st.1 ≤ max := by
  intro ops
  induction ops with
  | nil => intro u rs h1 h2; exact ⟨h1, h2⟩
  | cons op ops ih =>
    intro u rs h1 h2
    simp only [List.foldl_cons]
    cases op with
    | acquire px =>
      simp only [rstep]
      split
      · exact ih _ _ h1 h2
      · split
        · rename_i _ hc; exact ih _ _ (by simp [List.sum_append, h1]) hc
        · exact ih _ _ h1 h2
    | drop i =>
      simp only [rstep]
      have := sum_eraseIdx rs i
      exact ih _ _ (by omega) (by omega)

/-- **O6 (AUD-1b).** A page charges at most the whole budget, so with nothing in flight it is
always admitted (no page waits forever, an A0 at 300 dpi and even the largest allowed page run);
normal pages (A4 at 300 and 600 dpi) charge nothing and never touch the lock; two A0 pages at
300 dpi run at the same time, a third waits. Pixel counts as `page_pixels` computes them
(`ceil(pt * dpi / 72)` per side). -/
theorem render_budget_admits :
    (∀ px, charge MAXPX px ≤ MAXPX) ∧
    charge MAXPX (2480 * 3509) = 0 ∧ charge MAXPX (4959 * 7017) = 0 ∧
    charge MAXPX (9934 * 14042) = 9934 * 14042 ∧
    2 * (9934 * 14042) ≤ MAXPX ∧ 3 * (9934 * 14042) > MAXPX := by
  refine ⟨fun px => by simp only [charge]; split <;> omega, by decide, by decide, by decide, by decide, by decide⟩

/-- `page_pixels` side for the examples: `ceil(pt * dpi / 72)`. -/
theorem a_sizes : (595 * 300 + 71) / 72 = 2480 ∧ (842 * 300 + 71) / 72 = 3509 ∧
    (2384 * 300 + 71) / 72 = 9934 ∧ (3370 * 300 + 71) / 72 = 14042 ∧
    (595 * 600 + 71) / 72 = 4959 ∧ (842 * 600 + 71) / 72 = 7017 := by decide

/-! ## 4. Page ranges (finding O-1) -/

def U64 : Nat := 2 ^ 64

/-- `a..=b.min(a + 1_000_000)` with the wrapping addition of a release build. -/
def groupOld (a b : Nat) : List Nat :=
  let hi := min b ((a + 1000000) % U64)
  List.range' a (hi + 1 - a)

/-- After the fix: `a.saturating_add(1_000_000)`. -/
def groupNew (a b : Nat) : List Nat :=
  let hi := min b (min (a + 1000000) (U64 - 1))
  List.range' a (hi + 1 - a)

namespace Finding

/-- **O-1 (counterexample).** `pages = "18446744073709551615-18446744073709551615"` (page
`usize::MAX`, accepted by the parser): the bound wrapped to 999 999, the range was empty and the
group selected no page (debug build: panic on overflow). After the fix it selects that page. -/
theorem wrapped_range_empty :
    groupOld (U64 - 1) (U64 - 1) = [] ∧ groupNew (U64 - 1) (U64 - 1) = [U64 - 1] := by
  decide

end Finding

/-- **O7 (after the fix).** For `1 <= a <= b < 2^64`: the group contains `a`, every page in it
is between `a` and `b`, and it has at most 1 000 001 pages. -/
theorem group_new_spec (a b : Nat) (hab : a ≤ b) (hb : b < U64) :
    a ∈ groupNew a b ∧ (∀ p ∈ groupNew a b, a ≤ p ∧ p ≤ b) ∧ (groupNew a b).length ≤ 1000001 := by
  simp only [groupNew, List.mem_range', List.length_range']
  refine ⟨⟨0, by simp only [U64] at *; omega, by simp⟩, ?_, by omega⟩
  rintro p ⟨i, hi, rfl⟩
  simp only [U64] at *; omega

/-! ## 5. Mode flags, rotation, text layer -/

inductive Mode where
  | auto | force | redo | off | skip
deriving DecidableEq

/-- `ocrmypdf_args`: (force_ocr, redo_ocr, skip_text). -/
def flags (safeFallback skipText : Bool) (m : Mode) : Bool × Bool × Bool :=
  if safeFallback || m == .force then (true, false, false)
  else if m == .redo then (false, true, false)
  else if skipText || m == .off then (false, false, true)
  else (false, false, false)

/-- **O8.** At most one of `force_ocr`, `redo_ocr`, `skip_text` is passed (they are mutually
exclusive in OCRmyPDF); the safe fallback always forces OCR. -/
theorem flags_exclusive (sf st : Bool) (m : Mode) :
    let f := flags sf st m
    (if f.1 then 1 else 0) + (if f.2.1 then 1 else 0) + (if f.2.2 then 1 else 0) ≤ 1 ∧ (sf = true → f.1 = true) := by
  cases sf <;> cases st <;> cases m <;> decide

/-- `page_rotation`: `((r % 360) + 360) % 360 / 90 * 90` (Rust `%` = `tmod`). -/
def rotation (r : Int) : Int := ((r.tmod 360 + 360).tmod 360) / 90 * 90

/-- **O9.** For every `/Rotate` value, the page rotation is 0, 90, 180 or 270 (no overflow, a
negative or odd value is normalised). -/
theorem rotation_values (r : Int) : rotation r = 0 ∨ rotation r = 90 ∨ rotation r = 180 ∨ rotation r = 270 := by
  simp only [rotation]
  rw [Int.tmod_eq_emod, Int.tmod_eq_emod]
  split <;> split <;> omega

/-- `display_matrix` applied to a point `(x, y)` of the displayed page (PDF matrix
`[a b c d e f]`: `x' = a x + c y + e`, `y' = b x + d y + f`). -/
def toUser (llx lly w h : Int) (rot : Nat) (x y : Int) : Int × Int :=
  match rot with
  | 90 => (-y + (w + llx), x + lly)
  | 180 => (-x + (w + llx), -y + (h + lly))
  | 270 => (y + llx, -x + (h + lly))
  | _ => (x + llx, y + lly)

/-- Displayed size: width and height swap at 90 and 270 degrees. -/
def dispSize (w h : Int) (rot : Nat) : Int × Int := if rot = 90 ∨ rot = 270 then (h, w) else (w, h)

/-- **O10.** Every point of the displayed page (where the text layer is placed) maps into the
page box `[llx, llx + w] x [lly, lly + h]`, for every rotation. -/
theorem text_layer_inside (llx lly w h : Int) (rot : Nat) (x y : Int)
    (hx : 0 ≤ x ∧ x ≤ (dispSize w h rot).1) (hy : 0 ≤ y ∧ y ≤ (dispSize w h rot).2) :
    let p := toUser llx lly w h rot x y
    llx ≤ p.1 ∧ p.1 ≤ llx + w ∧ lly ≤ p.2 ∧ p.2 ≤ lly + h := by
  simp only [dispSize] at hx hy
  simp only [toUser]
  split
  · simp at hx hy; omega
  · simp at hx hy; omega
  · simp at hx hy; omega
  · rename_i h90 h180 h270
    have : ¬(rot = 90 ∨ rot = 270) := by
      rintro (rfl | rfl)
      · exact h90 rfl
      · exact h270 rfl
    simp only [this, ite_false] at hx hy
    omega

/-! ## 6. Thumbnail posterize, engine idle release -/

/-- `posterize` LUT with `n = 31`. -/
def lut (v : Nat) : Nat := ((v * 31 + 127) / 255 * 255 + 15) / 31

set_option maxRecDepth 100000 in
/-- **O11.** The posterize table keeps 0 and 255, never exceeds 255 (the `as u8` cast never
truncates), is monotone (no contrast inversion) and moves a value by at most 5; it has exactly
32 levels. -/
theorem lut_spec :
    lut 0 = 0 ∧ lut 255 = 255 ∧ (∀ v < 256, lut v ≤ 255) ∧ (∀ v < 255, lut v ≤ lut (v + 1)) ∧
      (∀ v < 256, lut v ≤ v + 5 ∧ v ≤ lut v + 5) ∧
      ((List.range 256).map lut).eraseDups.length = 32 := by
  decide

/-- `parse_idle_secs` after parsing (`none` input = default 300 s): `none` = never release. -/
def idleSecs (n : Nat) : Option Nat := if n > 0 then some (min n (86400 * 365)) else none

/-- `reaper_tick`: a quarter of the deadline, clamped to 1..10 s. -/
def tick (maxIdle : Nat) : Nat := max 1 (min (maxIdle / 4) 10)

/-- **O12.** The idle deadline is off for 0 and otherwise between 1 s and one year; the reaper
wakes every 1..10 s and never later than the deadline (for deadlines of at least 1 s), so an idle
engine is released at the latest `deadline + 10 s` after its last use. -/
theorem idle_rules (n : Nat) :
    (idleSecs n = none ↔ n = 0) ∧ (∀ d, idleSecs n = some d → 1 ≤ d ∧ d ≤ 86400 * 365) ∧
      ∀ d, 1 ≤ d → 1 ≤ tick d ∧ tick d ≤ 10 ∧ tick d ≤ d := by
  refine ⟨by simp only [idleSecs]; split <;> simp <;> omega, ?_, ?_⟩
  · intro d h; simp only [idleSecs] at h; split at h <;> simp at h; omega
  · intro d hd; simp only [tick]; omega

/-- `release_idle`: one map entry is partitioned into released (idle long enough) and kept. -/
def partitionIdle (now maxIdle : Nat) (since : List Nat) : List Nat × List Nat :=
  since.partition (fun s => decide (maxIdle ≤ now - s))

/-- **O13.** `release_idle` releases exactly the instances idle for at least the deadline and keeps
the others; none is lost or released twice. -/
theorem release_partition (now maxIdle : Nat) (since : List Nat) :
    let p := partitionIdle now maxIdle since
    (∀ s ∈ p.1, maxIdle ≤ now - s) ∧ (∀ s ∈ p.2, now - s < maxIdle) ∧ (p.1 ++ p.2).Perm since := by
  simp only [partitionIdle, List.partition_eq_filter_filter]
  refine ⟨?_, ?_, ?_⟩
  · intro s hs; simpa using (List.mem_filter.mp hs).2
  · intro s hs; have := (List.mem_filter.mp hs).2; simp at this; omega
  · exact List.filter_append_perm _ _

end PaperRustProof.Ocr

#print axioms PaperRustProof.Ocr.ordered_eq_serial
#print axioms PaperRustProof.Ocr.slots_in_page_order
#print axioms PaperRustProof.Ocr.can_take_monotone
#print axioms PaperRustProof.Ocr.pool_invariant
#print axioms PaperRustProof.Ocr.render_budget_invariant
#print axioms PaperRustProof.Ocr.render_budget_admits
#print axioms PaperRustProof.Ocr.a_sizes
#print axioms PaperRustProof.Ocr.Finding.wrapped_range_empty
#print axioms PaperRustProof.Ocr.group_new_spec
#print axioms PaperRustProof.Ocr.flags_exclusive
#print axioms PaperRustProof.Ocr.rotation_values
#print axioms PaperRustProof.Ocr.text_layer_inside
#print axioms PaperRustProof.Ocr.lut_spec
#print axioms PaperRustProof.Ocr.idle_rules
#print axioms PaperRustProof.Ocr.release_partition
