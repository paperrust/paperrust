/-
  pl-labels: ASN label sheets, printed ranges, number ranges with storage location.

  Rust modelled (crates/pl-labels/src):
  * `lib.rs`    : `Resolved::plan`, `Resolved::pages`, the `count` / `sheets` arithmetic and the
                  `start` / `last` bounds of `LabelJob::resolve`
  * `sheets.rs` : `SheetLayout::slot`, `SheetLayout::validate` (the grid part)
  * `ranges.rs` : `validate` (numbers, overlap, short code), `next_in_range`, `status_of`
                  (`remaining`), `location_target` (which range an ASN belongs to), `should_write`
  * `store.rs`  : `collisions_inner` (+ `document_sql`, scoped and unscoped), `Collisions::is_empty`,
                  `reserve_inner` (the decision), `next_asn`

  Modelling assumptions:
  * `plan` is a `while left > 0` loop over pages; the model runs it with fuel. It ends because every
    page places at least one label (shown here); the theorems hold for every fuel >= `count`.
  * `skip` (a `BTreeSet<u32>`) is a predicate on positions; `resolve` guarantees that all skipped
    positions are on the sheet and that one position of the first sheet is free.
  * Numbers are unbounded naturals/integers; where Rust uses `u32`/`u64`/`i64`, the theorems state
    the bound that rules out overflow.
  * Sheet dimensions are exact numbers in a common unit (the model uses naturals, e.g. micrometres);
    `f64` rounding is not modelled (the tolerance `EPS` = 0.05 mm is many orders above it).
  * Short codes are compared after ASCII case folding (`eq_ignore_ascii_case`); the model uses the
    folded code as a number. Strings in `should_write` are trimmed values, `0` = empty.
  * SQL: tables are lists; `BETWEEN`, `count(*)`, `EXISTS`, `LIMIT` are list functions. Requests run
    one after the other (both writers take an advisory lock, not modelled).
  * Not modelled: barcode encoding (rxing), drawing, PDF/SVG output, fonts, text of the labels.
-/

namespace PaperRustProof.Labels

/-! ## 1. `Resolved::plan`: which number goes to which position -/

/-- `a, a+1, .., a+n-1`. -/
def seq : Nat → Nat → List Nat
  | _, 0 => []
  | a, n + 1 => a :: seq (a + 1) n

theorem seq_append : ∀ (a n m : Nat), seq a n ++ seq (a + n) m = seq a (n + m)
  | a, 0, m => by simp [seq]
  | a, n + 1, m => by
    have h := seq_append (a + 1) n m
    have e1 : a + (n + 1) = a + 1 + n := by omega
    have e2 : n + 1 + m = (n + m) + 1 := by omega
    rw [e1, e2]
    simp [seq, h]

/-- The inner `for slot in 0..per` of `plan` for one page: result (entries, next asn, left). -/
def fillPage (skip : Nat → Bool) (first : Bool) : List Nat → Nat → Nat → List (Nat × Nat) × Nat × Nat
  | [], asn, left => ([], asn, left)
  | s :: ss, asn, left =>
    if left = 0 then ([], asn, left)
    else if (first && skip s) = true then fillPage skip first ss asn left
    else ((s, asn) :: (fillPage skip first ss (asn + 1) (left - 1)).1,
          (fillPage skip first ss (asn + 1) (left - 1)).2)

/-- Usable positions of a page (`per - skip.len()` on the first page, `per` on the others). -/
def elig (skip : Nat → Bool) (first : Bool) (slots : List Nat) : Nat :=
  (slots.filter (fun s => !(first && skip s))).length

theorem fill_spec (skip : Nat → Bool) (first : Bool) :
    ∀ (slots : List Nat) (asn left : Nat),
      (fillPage skip first slots asn left).1.length = min left (elig skip first slots) ∧
      (fillPage skip first slots asn left).2.1 = asn + (fillPage skip first slots asn left).1.length ∧
      (fillPage skip first slots asn left).2.2 = left - (fillPage skip first slots asn left).1.length ∧
      (fillPage skip first slots asn left).1.map Prod.snd
        = seq asn (fillPage skip first slots asn left).1.length ∧
      ∀ e ∈ (fillPage skip first slots asn left).1, e.1 ∈ slots ∧ (first && skip e.1) = false
  | [], asn, left => by simp [fillPage, elig, seq]
  | s :: ss, asn, left => by
    by_cases h0 : left = 0
    · subst h0; simp [fillPage, seq]
    · by_cases hs : (first && skip s) = true
      · have e : fillPage skip first (s :: ss) asn left = fillPage skip first ss asn left := by
          simp [fillPage, h0, hs]
        have he : elig skip first (s :: ss) = elig skip first ss := by
          unfold elig; rw [List.filter_cons]; simp [hs]
        obtain ⟨i1, i2, i3, i4, i5⟩ := fill_spec skip first ss asn left
        rw [e, he]
        exact ⟨i1, i2, i3, i4, fun x hx => ⟨List.mem_cons_of_mem _ (i5 x hx).1, (i5 x hx).2⟩⟩
      · have hs' : (first && skip s) = false := by simpa using hs
        have e : fillPage skip first (s :: ss) asn left =
            ((s, asn) :: (fillPage skip first ss (asn + 1) (left - 1)).1,
              (fillPage skip first ss (asn + 1) (left - 1)).2) := by
          simp [fillPage, h0, hs]
        have he : elig skip first (s :: ss) = elig skip first ss + 1 := by
          unfold elig; rw [List.filter_cons]; simp [hs']
        obtain ⟨i1, i2, i3, i4, i5⟩ := fill_spec skip first ss (asn + 1) (left - 1)
        rw [e, he]
        refine ⟨?_, ?_, ?_, ?_, ?_⟩
        · simp only [List.length_cons]; omega
        · simp only [List.length_cons]; omega
        · simp only [List.length_cons]; omega
        · simp only [List.map_cons, List.length_cons, seq, i4]
        · intro x hx
          rcases List.mem_cons.mp hx with h | h
          · subst h; exact ⟨by simp, hs'⟩
          · exact ⟨List.mem_cons_of_mem _ (i5 x h).1, (i5 x h).2⟩

/-- `plan()`: pages of (position, asn); `first` = `page == 0`. -/
def plan (per : Nat) (skip : Nat → Bool) : Nat → Bool → Nat → Nat → List (List (Nat × Nat))
  | 0, _, _, _ => []
  | f + 1, first, asn, left =>
    if left = 0 then []
    else (fillPage skip first (List.range per) asn left).1 ::
      plan per skip f false (fillPage skip first (List.range per) asn left).2.1
        (fillPage skip first (List.range per) asn left).2.2

theorem elig_later (skip : Nat → Bool) (per : Nat) : elig skip false (List.range per) = per := by
  unfold elig
  rw [List.filter_eq_self.mpr (by simp)]
  simp

/-- `(left).div_ceil(per)`. -/
def ceilDiv (left per : Nat) : Nat := (left + per - 1) / per

theorem ceilDiv_zero (per : Nat) (hp : 0 < per) : ceilDiv 0 per = 0 := by
  unfold ceilDiv; exact Nat.div_eq_of_lt (by omega)

theorem ceilDiv_small (left per : Nat) (h0 : 0 < left) (h : left ≤ per) : ceilDiv left per = 1 := by
  unfold ceilDiv
  have e : left + per - 1 = (left - 1) + per := by omega
  rw [e, Nat.add_div_right _ (by omega), Nat.div_eq_of_lt (by omega)]

theorem ceilDiv_big (left per : Nat) (hp : 0 < per) (h : per < left) :
    ceilDiv left per = ceilDiv (left - per) per + 1 := by
  unfold ceilDiv
  have e : left + per - 1 = (left - per + per - 1) + per := by omega
  rw [e, Nat.add_div_right _ hp]

/-- The pages after the first: numbers in order, `ceil(left / per)` pages. -/
theorem later_pages (per : Nat) (skip : Nat → Bool) (hp : 0 < per) :
    ∀ (f asn left : Nat), left ≤ f →
      ((plan per skip f false asn left).flatten.map Prod.snd = seq asn left) ∧
      (plan per skip f false asn left).length = ceilDiv left per
  | 0, asn, left, h => by
    have : left = 0 := by omega
    subst this
    simp [plan, seq, ceilDiv_zero per hp]
  | f + 1, asn, left, h => by
    by_cases h0 : left = 0
    · subst h0; simp [plan, seq, ceilDiv_zero per hp]
    · obtain ⟨i1, i2, i3, i4, _⟩ := fill_spec skip false (List.range per) asn left
      rw [elig_later] at i1
      have hk : 1 ≤ (fillPage skip false (List.range per) asn left).1.length := by omega
      obtain ⟨j1, j2⟩ := later_pages per skip hp f
        (fillPage skip false (List.range per) asn left).2.1
        (fillPage skip false (List.range per) asn left).2.2 (by omega)
      have e : plan per skip (f + 1) false asn left =
          (fillPage skip false (List.range per) asn left).1 ::
            plan per skip f false (fillPage skip false (List.range per) asn left).2.1
              (fillPage skip false (List.range per) asn left).2.2 := by
        simp [plan, h0]
      rw [e]
      constructor
      · simp only [List.flatten_cons, List.map_append, i4, j1]
        rw [i2, i3, seq_append]
        congr 1; omega
      · rw [List.length_cons, j2, i3]
        rcases Nat.lt_or_ge per left with hb | hs
        · have : (fillPage skip false (List.range per) asn left).1.length = per := by omega
          rw [this, ceilDiv_big left per hp hb]
        · have : (fillPage skip false (List.range per) asn left).1.length = left := by omega
          rw [this, Nat.sub_self, ceilDiv_zero per hp, ceilDiv_small left per (by omega) hs]

/-- `Resolved::pages()`. -/
def pagesOf (per free count : Nat) : Nat :=
  if count ≤ free then 1 else 1 + ceilDiv (count - free) per

/-- **L1.** The plan hands out exactly the numbers `start .. start+count-1`, each once, in reading
order (no number lost, none printed twice), for every skip set that leaves a free position. -/
theorem plan_numbers (per : Nat) (skip : Nat → Bool) (fuel start count : Nat) (hp : 0 < per)
    (hfree : 0 < elig skip true (List.range per)) (hc : 0 < count) (hfuel : count ≤ fuel) :
    (plan per skip fuel true start count).flatten.map Prod.snd = seq start count := by
  obtain ⟨f, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by omega⟩
  obtain ⟨i1, i2, i3, i4, _⟩ := fill_spec skip true (List.range per) start count
  obtain ⟨j1, _⟩ := later_pages per skip hp f
    (fillPage skip true (List.range per) start count).2.1
    (fillPage skip true (List.range per) start count).2.2 (by omega)
  have h0 : count ≠ 0 := by omega
  have e : plan per skip (f + 1) true start count =
      (fillPage skip true (List.range per) start count).1 ::
        plan per skip f false (fillPage skip true (List.range per) start count).2.1
          (fillPage skip true (List.range per) start count).2.2 := by
    simp [plan, h0]
  rw [e]
  simp only [List.flatten_cons, List.map_append, i4, j1]
  rw [i2, i3, seq_append]
  congr 1; omega

/-- **L2.** The plan has exactly `pages()` sheets, so the page limit checked by `resolve` is the
limit of what is drawn. -/
theorem plan_pages (per : Nat) (skip : Nat → Bool) (fuel start count : Nat) (hp : 0 < per)
    (hfree : 0 < elig skip true (List.range per)) (hc : 0 < count) (hfuel : count ≤ fuel) :
    (plan per skip fuel true start count).length = pagesOf per (elig skip true (List.range per)) count := by
  obtain ⟨f, rfl⟩ : ∃ f, fuel = f + 1 := ⟨fuel - 1, by omega⟩
  obtain ⟨i1, _, i3, _, _⟩ := fill_spec skip true (List.range per) start count
  obtain ⟨_, j2⟩ := later_pages per skip hp f
    (fillPage skip true (List.range per) start count).2.1
    (fillPage skip true (List.range per) start count).2.2 (by omega)
  have h0 : count ≠ 0 := by omega
  have e : plan per skip (f + 1) true start count =
      (fillPage skip true (List.range per) start count).1 ::
        plan per skip f false (fillPage skip true (List.range per) start count).2.1
          (fillPage skip true (List.range per) start count).2.2 := by
    simp [plan, h0]
  rw [e]
  rw [List.length_cons, j2, i3]
  unfold pagesOf
  by_cases hle : count ≤ elig skip true (List.range per)
  · have : (fillPage skip true (List.range per) start count).1.length = count := by omega
    rw [this, Nat.sub_self, ceilDiv_zero per hp, ite_eq_left hle]
  · have : (fillPage skip true (List.range per) start count).1.length
        = elig skip true (List.range per) := by omega
    rw [this, ite_eq_right hle]; omega

/-- **L3.** Every label sits on a position of the sheet, and no label of the first sheet sits on
a position marked as used. -/
theorem plan_positions (per : Nat) (skip : Nat → Bool) :
    ∀ (f : Nat) (first : Bool) (asn left : Nat), ∀ pg ∈ plan per skip f first asn left, ∀ e ∈ pg, e.1 < per
  | 0, _, _, _, pg, h => by simp [plan] at h
  | f + 1, first, asn, left, pg, h => by
    by_cases h0 : left = 0
    · simp [plan, h0] at h
    · simp only [plan, h0, ite_false, List.mem_cons] at h
      rcases h with h | h
      · subst h
        intro e he
        obtain ⟨_, _, _, _, i5⟩ := fill_spec skip first (List.range per) asn left
        exact List.mem_range.mp (i5 e he).1
      · exact plan_positions per skip f false _ _ pg h

theorem plan_first_page_skips (per : Nat) (skip : Nat → Bool) (f start count : Nat) (pg : List (Nat × Nat))
    (rest : List (List (Nat × Nat))) (h : plan per skip f true start count = pg :: rest) :
    ∀ e ∈ pg, skip e.1 = false := by
  cases f with
  | zero => simp [plan] at h
  | succ f =>
    by_cases h0 : count = 0
    · simp [plan, h0] at h
    · simp only [plan, h0, ite_false, List.cons.injEq] at h
      intro e he
      obtain ⟨_, _, _, _, i5⟩ := fill_spec skip true (List.range per) start count
      have := (i5 e (by rw [h.1]; exact he)).2
      simpa using this

/-- **L4.** `sheets = s` gives exactly `s` sheets: `count = free_first + (s-1)·per`. -/
theorem sheets_give_pages (per free s : Nat) (hp : 0 < per) (hs : 1 ≤ s) :
    pagesOf per free (free + (s - 1) * per) = s := by
  unfold pagesOf
  by_cases h : free + (s - 1) * per ≤ free
  · rw [ite_eq_left h]
    have h2 : (s - 1) * per = 0 := by omega
    rcases Nat.mul_eq_zero.mp h2 with h3 | h3 <;> omega
  · rw [ite_eq_right h]
    have e : free + (s - 1) * per - free = (s - 1) * per := by omega
    rw [e]
    unfold ceilDiv
    have e2 : (s - 1) * per + per - 1 = per * (s - 1) + (per - 1) := by
      rw [Nat.mul_comm]; omega
    rw [e2, Nat.mul_add_div hp, Nat.div_eq_of_lt (by omega)]
    omega

/-- The `u32` arithmetic of the `sheets` branch cannot overflow: at most 60 x 60 positions and
200 sheets (`MAX_COLS_ROWS`, `MAX_PAGES`). -/
theorem sheets_count_fits_u32 (cols rows free s : Nat) (hc : cols ≤ 60) (hr : rows ≤ 60)
    (hf : free ≤ cols * rows) (hs : s ≤ 200) : free + (s - 1) * (cols * rows) < 4294967296 := by
  have h1 : cols * rows ≤ 60 * 60 := Nat.mul_le_mul hc hr
  have h2 : (s - 1) * (cols * rows) ≤ 199 * (60 * 60) := Nat.mul_le_mul (by omega) h1
  omega

/-- The bounds `resolve` checks on the numbers (`start`, `count`); `true` = accepted. -/
def numbersOk (start count : Nat) : Bool :=
  decide (1 ≤ count) && decide (count ≤ 20000) && decide (start ≤ 2147483647) &&
    decide (start + count - 1 ≤ 2147483647)

/-- **L5.** Every number of an accepted job fits the `integer` column of the ASN (and `u64`
arithmetic on it cannot overflow). -/
theorem job_numbers_storable (start count : Nat) (h : numbersOk start count = true) :
    ∀ n ∈ seq start count, n ≤ 2147483647 := by
  simp only [numbersOk, Bool.and_eq_true, decide_eq_true_eq] at h
  have key : ∀ (c a : Nat), ∀ n ∈ seq a c, n < a + c := by
    intro c
    induction c with
    | zero => intro a n hn; simp [seq] at hn
    | succ c ih =>
      intro a n hn
      simp only [seq, List.mem_cons] at hn
      rcases hn with rfl | hn
      · omega
      · have := ih (a + 1) n hn; omega
  intro n hn
  have := key count start n hn
  omega

/-! ## 2. `SheetLayout`: every label lies on the page -/

structure Sheet where
  pw : Nat
  ph : Nat
  lw : Nat
  lh : Nat
  cols : Nat
  rows : Nat
  ml : Nat
  mt : Nat
  gx : Nat
  gy : Nat

/-- The grid part of `SheetLayout::validate` (`eps` = `EPS`). -/
def sheetOk (s : Sheet) (eps : Nat) : Bool :=
  decide (1 ≤ s.cols) && decide (s.cols ≤ 60) && decide (1 ≤ s.rows) && decide (s.rows ≤ 60) &&
    decide (s.ml + s.cols * s.lw + (s.cols - 1) * s.gx ≤ s.pw + eps) &&
    decide (s.mt + s.rows * s.lh + (s.rows - 1) * s.gy ≤ s.ph + eps)

/-- `slot(index).x` / `.y`. -/
def slotX (s : Sheet) (i : Nat) : Nat := s.ml + (i % max s.cols 1) * (s.lw + s.gx)
def slotY (s : Sheet) (i : Nat) : Nat := s.mt + (i / max s.cols 1) * (s.lh + s.gy)

theorem grid_bound (n k a g : Nat) (hk : k < n) : k * (a + g) + a ≤ n * a + (n - 1) * g := by
  have h1 : k * (a + g) ≤ (n - 1) * (a + g) := Nat.mul_le_mul_right _ (by omega)
  have h2 : (n - 1) * (a + g) = (n - 1) * a + (n - 1) * g := Nat.mul_add _ _ _
  have h3 : n * a = (n - 1) * a + a := by
    have : n = (n - 1) + 1 := by omega
    conv => lhs; rw [this, Nat.add_mul, Nat.one_mul]
  omega

/-- **L6.** On a sheet that passes `validate`, every position of the plan (`index < cols·rows`)
lies inside the page up to the tolerance: right and bottom edge included. -/
theorem slot_inside_page (s : Sheet) (eps i : Nat) (hok : sheetOk s eps = true) (hi : i < s.cols * s.rows) :
    slotX s i + s.lw ≤ s.pw + eps ∧ slotY s i + s.lh ≤ s.ph + eps := by
  simp only [sheetOk, Bool.and_eq_true, decide_eq_true_eq] at hok
  obtain ⟨⟨⟨⟨⟨hc1, _⟩, _⟩, _⟩, hright⟩, hbottom⟩ := hok
  have hm : max s.cols 1 = s.cols := by omega
  have hcol : i % s.cols < s.cols := Nat.mod_lt _ (by omega)
  have hrow : i / s.cols < s.rows := Nat.div_lt_of_lt_mul hi
  have b1 := grid_bound s.cols (i % s.cols) s.lw s.gx hcol
  have b2 := grid_bound s.rows (i / s.cols) s.lh s.gy hrow
  simp only [slotX, slotY, hm]
  omega

/-! ## 3. Number ranges -/

structure Rng where
  id : Nat
  code : Nat
  first : Int
  last : Int

def asnMax : Int := 2147483647

/-- The number / overlap / short-code part of `ranges::validate`; `true` = accepted. -/
def validateRange (inp : Rng) (others : List Rng) (selfId : Option Nat) : Bool :=
  decide (0 ≤ inp.first) && decide (inp.first ≤ inp.last) && decide (inp.last ≤ asnMax) &&
    (others.filter (fun o => some o.id != selfId)).all
      (fun o => o.code != inp.code && !(decide (o.first ≤ inp.last) && decide (o.last ≥ inp.first)))

/-- What the table promises: sane bounds, and two ranges share neither a number nor a code. -/
def RangesOk (rs : List Rng) : Prop :=
  (∀ a ∈ rs, 0 ≤ a.first ∧ a.first ≤ a.last ∧ a.last ≤ asnMax) ∧
  (∀ a ∈ rs, ∀ b ∈ rs, a.id ≠ b.id → a.code ≠ b.code ∧ (a.last < b.first ∨ b.last < a.first))

/-- The table after `save` (insert, or replace of row `selfId`). -/
def saved (inp : Rng) (others : List Rng) (selfId : Option Nat) : List Rng :=
  others.filter (fun o => some o.id != selfId) ++ [inp]

/-- **L7.** `save` keeps the ranges free of overlaps and the short codes unique, for create and
for replace/patch (the row itself does not count). -/
theorem save_keeps_ranges (inp : Rng) (others : List Rng) (selfId : Option Nat) (hinv : RangesOk others)
    (hv : validateRange inp others selfId = true) : RangesOk (saved inp others selfId) := by
  simp only [validateRange, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true] at hv
  obtain ⟨⟨⟨h0, h1⟩, h2⟩, hall⟩ := hv
  have hother : ∀ o ∈ others.filter (fun o => some o.id != selfId),
      o.code ≠ inp.code ∧ (o.last < inp.first ∨ inp.last < o.first) := by
    intro o ho
    have := hall o ho
    simp only [bne_iff_ne, ne_eq, Bool.not_eq_true', Bool.and_eq_false_iff,
      decide_eq_false_iff_not] at this
    exact ⟨this.1, by omega⟩
  refine ⟨?_, ?_⟩
  · intro a ha
    simp only [saved, List.mem_append, List.mem_singleton] at ha
    rcases ha with ha | rfl
    · exact hinv.1 a (List.mem_filter.mp ha).1
    · exact ⟨h0, h1, h2⟩
  · intro a ha b hb hne
    simp only [saved, List.mem_append, List.mem_singleton] at ha hb
    rcases ha with ha | rfl <;> rcases hb with hb | rfl
    · exact hinv.2 a (List.mem_filter.mp ha).1 b (List.mem_filter.mp hb).1 hne
    · exact hother a ha
    · have := hother b hb
      exact ⟨fun h => this.1 h.symm, by omega⟩
    · exact absurd rfl hne

/-- **L8.** So an ASN belongs to at most one range: the storage location the hook looks up
(`location_target`, first match) does not depend on the order of the rows. -/
theorem asn_in_one_range (rs : List Rng) (h : RangesOk rs) (a b : Rng) (ha : a ∈ rs) (hb : b ∈ rs)
    (n : Int) (han : a.first ≤ n ∧ n ≤ a.last) (hbn : b.first ≤ n ∧ n ≤ b.last) : a.id = b.id := by
  apply Classical.byContradiction
  intro hne
  have := (h.2 a ha b hb hne).2
  omega

/-- `inside` of `next_in_range`: a value counts only inside the range. -/
def inside (f l : Int) : Option Int → Option Int
  | none => none
  | some n => if f ≤ n ∧ n ≤ l then some n else none

/-- `Option::max` (`None` is smallest). -/
def optMax : Option Int → Option Int → Option Int
  | none, b => b
  | some a, none => some a
  | some a, some b => some (if a ≤ b then b else a)

/-- `used.map_or(first, |u| u + 1)`. -/
def nextOf (f : Int) : Option Int → Int
  | none => f
  | some u => u + 1

/-- `next_in_range(first, last, max_document, max_printed)`. -/
def nextInRange (f l : Int) (d p : Option Int) : Option Int :=
  if nextOf f (optMax (inside f l d) (inside f l p)) ≤ l
  then some (nextOf f (optMax (inside f l d) (inside f l p))) else none

theorem inside_some (f l : Int) (v : Option Int) (u : Int) :
    inside f l v = some u ↔ v = some u ∧ f ≤ u ∧ u ≤ l := by
  cases v with
  | none => simp [inside]
  | some n =>
    simp only [inside]
    by_cases h : f ≤ n ∧ n ≤ l
    · simp only [h, and_self, ite_true, Option.some.injEq]
      constructor
      · intro e; subst e; exact ⟨rfl, h⟩
      · intro e; exact e.1
    · simp only [h, ite_false]
      constructor
      · intro e; cases e
      · rintro ⟨e, h1, h2⟩
        simp only [Option.some.injEq] at e
        subst e; exact absurd ⟨h1, h2⟩ h

theorem inside_none (f l : Int) (v : Option Int) (h : inside f l v = none) (x : Int) (hx : v = some x) :
    ¬ (f ≤ x ∧ x ≤ l) := by
  subst hx
  intro hin
  simp [inside, hin] at h

theorem optMax_none (a b : Option Int) (h : optMax a b = none) : a = none ∧ b = none := by
  cases a <;> cases b <;> simp [optMax] at h ⊢

theorem optMax_some (a b : Option Int) (u : Int) (h : optMax a b = some u) :
    (a = some u ∨ b = some u) ∧ (∀ x, a = some x → x ≤ u) ∧ (∀ x, b = some x → x ≤ u) := by
  cases a with
  | none =>
    cases b with
    | none => simp [optMax] at h
    | some y =>
      simp only [optMax, Option.some.injEq] at h
      subst h
      refine ⟨Or.inr rfl, ?_, ?_⟩
      · intro x hx; cases hx
      · intro x hx; simp only [Option.some.injEq] at hx; omega
  | some z =>
    cases b with
    | none =>
      simp only [optMax, Option.some.injEq] at h
      subst h
      refine ⟨Or.inl rfl, ?_, ?_⟩
      · intro x hx; simp only [Option.some.injEq] at hx; omega
      · intro x hx; cases hx
    | some y =>
      simp only [optMax, Option.some.injEq] at h
      by_cases hzy : z ≤ y
      · simp only [hzy, ite_true] at h
        subst h
        refine ⟨Or.inr rfl, ?_, ?_⟩
        · intro x hx; simp only [Option.some.injEq] at hx; omega
        · intro x hx; simp only [Option.some.injEq] at hx; omega
      · simp only [hzy, ite_false] at h
        subst h
        refine ⟨Or.inl rfl, ?_, ?_⟩
        · intro x hx; simp only [Option.some.injEq] at hx; omega
        · intro x hx; simp only [Option.some.injEq] at hx; omega

/-- **L9.** The suggested number lies in the range and above every assigned and every printed
number of the range (so it is free), and `remaining = last - next + 1` is at least 1. -/
theorem next_in_range_spec (f l : Int) (d p : Option Int) (n : Int) (h : nextInRange f l d p = some n) :
    f ≤ n ∧ n ≤ l ∧ 1 ≤ l - n + 1 ∧
    (∀ x, d = some x → f ≤ x → x ≤ l → x < n) ∧ (∀ x, p = some x → f ≤ x → x ≤ l → x < n) := by
  unfold nextInRange at h
  by_cases hc : nextOf f (optMax (inside f l d) (inside f l p)) ≤ l
  · simp only [hc, ite_true, Option.some.injEq] at h
    cases hu : optMax (inside f l d) (inside f l p) with
    | none =>
      rw [hu] at h hc
      simp only [nextOf] at h hc
      subst h
      obtain ⟨hd, hp⟩ := optMax_none _ _ hu
      exact ⟨Int.le_refl _, hc, by omega,
        fun x hx h1 h2 => absurd ⟨h1, h2⟩ (inside_none f l d hd x hx),
        fun x hx h1 h2 => absurd ⟨h1, h2⟩ (inside_none f l p hp x hx)⟩
    | some u =>
      rw [hu] at h hc
      simp only [nextOf] at h hc
      subst h
      obtain ⟨hor, hd, hp⟩ := optMax_some _ _ u hu
      have hfu : f ≤ u := by
        rcases hor with h1 | h1
        · exact ((inside_some f l d u).mp h1).2.1
        · exact ((inside_some f l p u).mp h1).2.1
      refine ⟨by omega, hc, by omega, fun x hx h1 h2 => ?_, fun x hx h1 h2 => ?_⟩
      · have := hd x ((inside_some f l d x).mpr ⟨hx, h1, h2⟩); omega
      · have := hp x ((inside_some f l p x).mpr ⟨hx, h1, h2⟩); omega
  · simp only [hc, ite_false] at h
    cases h

/-- "Exhausted" is said only when the last number of the range is really taken. -/
theorem exhausted_means_last_used (f l : Int) (d p : Option Int) (hfl : f ≤ l)
    (h : nextInRange f l d p = none) : d = some l ∨ p = some l := by
  unfold nextInRange at h
  by_cases hc : nextOf f (optMax (inside f l d) (inside f l p)) ≤ l
  · simp only [hc, ite_true] at h
    cases h
  · cases hu : optMax (inside f l d) (inside f l p) with
    | none => rw [hu] at hc; simp only [nextOf] at hc; exact absurd hfl hc
    | some u =>
      rw [hu] at hc
      simp only [nextOf] at hc
      obtain ⟨hor, _, _⟩ := optMax_some _ _ u hu
      rcases hor with h1 | h1
      · obtain ⟨e, _, hul⟩ := (inside_some f l d u).mp h1
        left; rw [e]; congr 1; omega
      · obtain ⟨e, _, hul⟩ := (inside_some f l p u).mp h1
        right; rw [e]; congr 1; omega

/-- `should_write(existing, target)`: values are trimmed strings, `0` = empty. -/
def shouldWrite (existing : Option Nat) (loc : Nat) (known : List Nat) : Bool :=
  match existing with
  | none => true
  | some v => if v = 0 then true else if v = loc then false else known.contains v

/-- **L10.** The storage-location hook never replaces a value somebody typed: it writes only into
a missing/empty field or over the location of a range. -/
theorem hook_keeps_manual_value (existing : Option Nat) (loc : Nat) (known : List Nat)
    (h : shouldWrite existing loc known = true) :
    existing = none ∨ existing = some 0 ∨ ∃ v, existing = some v ∧ v ∈ known ∧ v ≠ loc := by
  cases existing with
  | none => exact Or.inl rfl
  | some v =>
    simp only [shouldWrite] at h
    by_cases h0 : v = 0
    · exact Or.inr (Or.inl (by rw [h0]))
    · by_cases hl : v = loc
      · subst hl; simp [h0] at h
      · simp only [h0, hl, ite_false, List.contains_eq_mem, decide_eq_true_eq] at h
        exact Or.inr (Or.inr ⟨v, rfl, h, hl⟩)

/-! ## 4. Reserving a printed range -/

/-- A document as the collision check sees it: its ASN, and whether the caller may see it
(`deleted_at IS NULL AND id IN (visible)`). -/
structure Doc where
  asn : Int
  visible : Bool

def inRange (f l n : Int) : Bool := decide (f ≤ n) && decide (n ≤ l)

/-- `documents_total`: the list length when fewer than `MAX_LISTED` were listed, else `count(*)`. -/
def total {α : Type} (ms : List α) : Nat :=
  if (ms.take 50).length < 50 then (ms.take 50).length else ms.length

theorem total_eq {α : Type} (ms : List α) : total ms = ms.length := by
  unfold total
  simp only [List.length_take]
  split <;> omega

/-- `collisions_inner(..).is_empty()`; `sc` = scoped: `collisions_scoped` / `reserve_scoped`. -/
def collisionsEmpty (docs : List Doc) (prints : List (Int × Int)) (f l : Int) (sc : Bool) : Bool :=
  let seen := docs.filter (fun d => inRange f l d.asn && (!sc || d.visible))
  let hidden := sc && docs.any (fun d => inRange f l d.asn && !d.visible)
  let printed := (prints.filter (fun p => decide (p.1 ≤ l) && decide (p.2 ≥ f))).take 20
  decide (total seen = 0) && !hidden && printed.isEmpty

/-- **L11.** Scoping the *answer* to the caller's documents (audit PR-391) never weakens the
*check*: scoped or not, "no collision" means that no document at all - foreign and trashed ones
included - carries a number of the range and no earlier print overlaps it. The row limits
(`LIMIT 50`, `LIMIT 20`) do not hide a collision either. -/
theorem collisions_empty_iff (docs : List Doc) (prints : List (Int × Int)) (f l : Int) (sc : Bool) :
    collisionsEmpty docs prints f l sc = true ↔
      (∀ d ∈ docs, ¬ (f ≤ d.asn ∧ d.asn ≤ l)) ∧ (∀ p ∈ prints, p.2 < f ∨ l < p.1) := by
  have hprint : ((prints.filter (fun p => decide (p.1 ≤ l) && decide (p.2 ≥ f))).take 20).isEmpty = true ↔
      ∀ p ∈ prints, p.2 < f ∨ l < p.1 := by
    have h1 : ∀ (ms : List (Int × Int)), (ms.take 20).isEmpty = true ↔ ms = [] := by
      intro ms; cases ms <;> simp
    rw [h1, List.filter_eq_nil_iff]
    constructor
    · intro h p hp
      have := h p hp
      simp only [Bool.and_eq_true, decide_eq_true_eq] at this
      omega
    · intro h p hp
      have := h p hp
      simp only [Bool.and_eq_true, decide_eq_true_eq]
      omega
  unfold collisionsEmpty
  simp only [Bool.and_eq_true, decide_eq_true_eq, total_eq, Bool.not_eq_true', hprint]
  rw [List.length_eq_zero_iff, List.filter_eq_nil_iff]
  cases sc with
  | false =>
    simp only [Bool.not_false, Bool.true_or, Bool.and_true, Bool.false_and, and_true, inRange,
      Bool.and_eq_true, decide_eq_true_eq]
  | true =>
    simp only [Bool.not_true, Bool.false_or, Bool.true_and, List.any_eq_false, inRange,
      Bool.and_eq_true, decide_eq_true_eq, Bool.not_eq_true']
    constructor
    · rintro ⟨⟨h1, h2⟩, h3⟩
      refine ⟨fun d hd hin => ?_, h3⟩
      cases hv : d.visible with
      | true => exact h1 d hd ⟨hin, hv⟩
      | false => exact h2 d hd ⟨hin, hv⟩
    · rintro ⟨h1, h3⟩
      exact ⟨⟨fun d hd h => h1 d hd h.1, fun d hd h => h1 d hd h.1⟩, h3⟩

/-- `reserve_inner`: `some` = the range is recorded. -/
def reserve (docs : List Doc) (prints : List (Int × Int)) (f l : Int) (sc allow : Bool) :
    Option (List (Int × Int)) :=
  if !collisionsEmpty docs prints f l sc && !allow then none else some (prints ++ [(f, l)])

/-- Printed ranges that share no number. -/
def PrintsDisjoint (ps : List (Int × Int)) : Prop :=
  ps.Pairwise (fun a b => a.2 < b.1 ∨ b.2 < a.1)

/-- **L12.** Without `allow_collisions`, a recorded print shares no number with an earlier print
or with any document: every number is printed at most once (requests one after the other; the
advisory lock makes them so). -/
theorem reserve_no_double_print (docs : List Doc) (prints : List (Int × Int)) (f l : Int) (sc : Bool)
    (hd : PrintsDisjoint prints) (ps : List (Int × Int)) (h : reserve docs prints f l sc false = some ps) :
    ps = prints ++ [(f, l)] ∧ PrintsDisjoint ps ∧ ∀ d ∈ docs, ¬ (f ≤ d.asn ∧ d.asn ≤ l) := by
  unfold reserve at h
  by_cases he : collisionsEmpty docs prints f l sc = true
  · simp only [he, Bool.not_true, Bool.false_and, Bool.false_eq_true, ite_false, Option.some.injEq] at h
    obtain ⟨hdocs, hprints⟩ := (collisions_empty_iff docs prints f l sc).mp he
    subst h
    refine ⟨rfl, ?_, hdocs⟩
    exact List.pairwise_append.mpr ⟨hd, List.pairwise_singleton _ _,
      fun a ha b hb => by
        simp only [List.mem_singleton] at hb
        subst hb
        exact hprints a ha⟩
  · simp [he] at h

/-- `next_asn().suggested`: above everything assigned (trash included) and everything printed. -/
theorem suggested_is_free (any printed : Int) : any < max any printed + 1 ∧ printed < max any printed + 1 := by
  omega

end PaperRustProof.Labels

#print axioms PaperRustProof.Labels.plan_numbers
#print axioms PaperRustProof.Labels.plan_pages
#print axioms PaperRustProof.Labels.plan_positions
#print axioms PaperRustProof.Labels.plan_first_page_skips
#print axioms PaperRustProof.Labels.sheets_give_pages
#print axioms PaperRustProof.Labels.sheets_count_fits_u32
#print axioms PaperRustProof.Labels.job_numbers_storable
#print axioms PaperRustProof.Labels.slot_inside_page
#print axioms PaperRustProof.Labels.save_keeps_ranges
#print axioms PaperRustProof.Labels.asn_in_one_range
#print axioms PaperRustProof.Labels.next_in_range_spec
#print axioms PaperRustProof.Labels.exhausted_means_last_used
#print axioms PaperRustProof.Labels.hook_keeps_manual_value
#print axioms PaperRustProof.Labels.collisions_empty_iff
#print axioms PaperRustProof.Labels.reserve_no_double_print
#print axioms PaperRustProof.Labels.suggested_is_free
