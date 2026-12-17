/-
  pl-ppocr: PP-OCR text detection + recognition (reading order, CTC decoding, image index
  arithmetic, work-raster budget).

  Rust modelled (crates/pl-ppocr/src):
  * `order.rs`    : `reading_order`, `cut` (recursive XY-cut), `rows`, `gaps`
  * `pipeline.rs` : `Page::from_lines` (slots taken by the order), `bound_size`, `round32`,
                    `vertical_pad_rows`, `padded_size`, `check_work_pixels` (finding PP-1, before
                    and after the fix), the ratio-1 branch of `PpOcr::detect`
  * `ctc.rs`      : `decode` (greedy CTC selection), `word_info` (grouping into words; only the
                    property that words are consecutive pieces of the selection)
  * `htr.rs`      : `decode` (DE-HTR CTC), `split_wide` (cut points), `prepare` (padding to a
                    multiple of 4)
  * `image.rs`    : `Image::rot90_ccw` (index map), `Image::rotate_cw`

  Modelling assumptions:
  * Coordinates are integers (`Int`); `f32` rounding, NaN and infinities are not modelled. Box
    centres are compared doubled (`2 * cy = y0 + y1`) to stay in integers. Every detector box has
    `y0 <= y1` (the boxes are axis-aligned bounds `geom::bounds` of a quadrilateral, so this
    holds in the code).
  * The heuristic choice of a vertical cut in `cut` (largest gap, at least three wide lines on
    each side) is a free function `vmid` of the item set: the permutation theorem holds for
    every choice. The row tolerance of `rows` is a free predicate `fits`; the sort keys are free
    functions (sorting is `List.mergeSort`, stable like `sort_by`).
  * Minimum gaps of `gaps` are free integers.
  * The argmax of a CTC row is given per time step (`bests`); `argmax_lt` shows it is a valid
    class index.
  * `bound_size`: the truncated scaled sides `(h as f32 * ratio) as usize` of the down-scale are
    free numbers `<= max_side` (they are at most `max_side` in `f32`: the product `h * (m/h)`
    stays below `max_side + 1` for sides below 2^23); the up-scaled sides of the second step are
    completely free (they are capped). `round32(v) = ((v + 16) / 32) * 32` (`f32::round` of
    `v / 32`, exact below 2^24). `w as f32 / h as f32 > 8.0` is taken as `w > 8 * h`.
  * `split_wide`: the position of the lightest column (`best`) is a free function of the width.
-/

namespace PaperRustProof.Ppocr

/-! ## 1. Reading order: every detector line exactly once -/

structure BBox where
  x0 : Int
  y0 : Int
  x1 : Int
  y1 : Int

def cy2 (b : BBox) : Int := b.y0 + b.y1
def cx2 (b : BBox) : Int := b.x0 + b.x1

/-- `rows`: the candidate goes into the first row whose tolerance test passes, else a new row. -/
def place (fits : List Nat → Nat → Bool) (i : Nat) : List (List Nat) → List (List Nat)
  | [] => [[i]]
  | g :: gs => if fits g i then (g ++ [i]) :: gs else g :: place fits i gs

/-- Free parameters of the heuristics (see header). -/
structure Heur where
  fits : List Nat → Nat → Bool
  rowKey : List Nat → Int
  vmid : List Nat → Option Int
  minGapV : List Nat → Int
  minGapH : List Nat → Int

/-- Python `_rows`: sort by centre, group, sort rows by centre, each row by `x0`. -/
def rows (B : Nat → BBox) (H : Heur) (items : List Nat) : List (List Nat) :=
  let sorted := items.mergeSort (fun a b => decide (cy2 (B a) ≤ cy2 (B b)))
  let rs := sorted.foldl (fun acc i => place H.fits i acc) []
  (rs.mergeSort (fun a b => decide (H.rowKey a ≤ H.rowKey b))).map
    (fun r => r.mergeSort (fun a b => decide ((B a).x0 ≤ (B b).x0)))

/-- Python `_gaps` scan over the (sorted) intervals: `(cur, a)` whenever `a - cur >= min_gap`. -/
def gapsAux (mg : Int) : Int → List (Int × Int) → List (Int × Int)
  | _, [] => []
  | cur, (a, b) :: rest => (if mg ≤ a - cur then [(cur, a)] else []) ++ gapsAux mg (max cur b) rest

def gaps (iv : List (Int × Int)) (lo mg : Int) : List (Int × Int) :=
  (gapsAux mg lo (iv.mergeSort (fun p q => decide (p.1 < q.1 ∨ (p.1 = q.1 ∧ p.2 ≤ q.2))))).filter
    (fun g => decide (lo < g.1))

/-- Minimum / maximum of a non-empty list (the `fold` from `f32::MAX` / `f32::MIN`). -/
def lmin (f : Nat → Int) : List Nat → Int
  | [] => 0
  | i :: is => is.foldl (fun a j => min a (f j)) (f i)

def lmax (f : Nat → Int) : List Nat → Int
  | [] => 0
  | i :: is => is.foldl (fun a j => max a (f j)) (f i)

/-- Membership in the half-open band `[lo, hi)` of the horizontal cut (doubled centre). -/
def inBand (B : Nat → BBox) (lo hi : Int) (i : Nat) : Bool :=
  decide (2 * lo ≤ cy2 (B i)) && decide (cy2 (B i) < 2 * hi)

/-- The parts of the horizontal cut: `prev <= cy < a` for consecutive bounds. -/
def parts (B : Nat → BBox) (items : List Nat) : Int → List Int → List (List Nat)
  | _, [] => []
  | prev, a :: rest => items.filter (inBand B prev a) :: parts B items a rest

/-- `cut`, with `fuel = 31 - depth` (`depth > 30` ends in `rows`). -/
def cut (B : Nat → BBox) (H : Heur) : Nat → List Nat → List (List (List Nat))
  | 0, items => [rows B H items]
  | fuel + 1, items =>
    if items.length ≤ 1 then [rows B H items] else
    match H.vmid items with
    | some m =>
      cut B H fuel (items.filter (fun i => decide (cx2 (B i) < 2 * m))) ++
        cut B H fuel (items.filter (fun i => !decide (cx2 (B i) < 2 * m)))
    | none =>
      let ys0 := lmin (fun i => (B i).y0) items
      let ys1 := lmax (fun i => (B i).y1) items
      let hg := gaps (items.map (fun i => ((B i).y0, (B i).y1))) ys0 (H.minGapH items)
      if hg = [] then [rows B H items] else
      let ps := (parts B items (ys0 - 1) (hg.map Prod.fst ++ [ys1 + 1])).filter (fun p => !p.isEmpty)
      if ps.any (fun p => p.length == items.length) then [rows B H items] else
      ps.flatMap (cut B H fuel)

def readingOrder (B : Nat → BBox) (H : Heur) (n : Nat) : List (List (List Nat)) :=
  if n = 0 then [] else cut B H 31 (List.range n)

/-! ### Permutation lemmas -/

theorem place_perm (fits : List Nat → Nat → Bool) (i : Nat) :
    ∀ gs : List (List Nat), (place fits i gs).flatten.Perm (gs.flatten ++ [i]) := by
  intro gs
  induction gs with
  | nil => simp [place]
  | cons g gs ih =>
    simp only [place]
    split
    · simp only [List.flatten_cons, List.append_assoc]
      exact List.Perm.append_left g (List.perm_append_comm)
    · simp only [List.flatten_cons, List.append_assoc]
      exact List.Perm.append_left g ih

theorem foldl_place_perm (fits : List Nat → Nat → Bool) :
    ∀ (l : List Nat) (acc : List (List Nat)),
      (l.foldl (fun acc i => place fits i acc) acc).flatten.Perm (acc.flatten ++ l) := by
  intro l
  induction l with
  | nil => intro acc; simp
  | cons i l ih =>
    intro acc
    simp only [List.foldl_cons]
    refine (ih _).trans ?_
    have h := place_perm fits i acc
    have : ((place fits i acc).flatten ++ l).Perm (acc.flatten ++ [i] ++ l) := List.Perm.append_right l h
    simpa [List.append_assoc] using this

theorem map_flatten_perm {f : List Nat → List Nat} (hf : ∀ r, (f r).Perm r) :
    ∀ gs : List (List Nat), (gs.map f).flatten.Perm gs.flatten := by
  intro gs
  induction gs with
  | nil => simp
  | cons g gs ih => simpa using List.Perm.append (hf g) ih

theorem rows_perm (B : Nat → BBox) (H : Heur) (items : List Nat) :
    (rows B H items).flatten.Perm items := by
  unfold rows
  refine (map_flatten_perm (fun r => List.mergeSort_perm r _) _).trans ?_
  refine (List.Perm.flatten (List.mergeSort_perm _ _)).trans ?_
  refine (foldl_place_perm H.fits _ []).trans ?_
  simpa using List.mergeSort_perm items _

/-- The first components of `gapsAux`, preceded by the start, are sorted and below a bound. -/
theorem gapsAux_firsts (mg U : Int) :
    ∀ (l : List (Int × Int)) (cur : Int), cur ≤ U → (∀ p ∈ l, p.2 ≤ U) →
      List.Pairwise (· ≤ ·) (cur :: (gapsAux mg cur l).map Prod.fst) ∧
        ∀ x ∈ (gapsAux mg cur l).map Prod.fst, cur ≤ x ∧ x ≤ U := by
  intro l
  induction l with
  | nil => intro cur _ _; simp [gapsAux]
  | cons p rest ih =>
    intro cur hc hl
    obtain ⟨a, b⟩ := p
    have hb : b ≤ U := hl (a, b) (by simp)
    have hrest : ∀ q ∈ rest, q.2 ≤ U := fun q hq => hl q (by simp [hq])
    obtain ⟨ihp, ihb⟩ := ih (max cur b) (by omega) hrest
    have key : ∀ x ∈ (gapsAux mg cur ((a, b) :: rest)).map Prod.fst, cur ≤ x ∧ x ≤ U := by
      intro x hx
      simp only [gapsAux, List.map_append, List.mem_append] at hx
      rcases hx with hx | hx
      · split at hx <;> simp at hx; omega
      · have := ihb x hx; omega
    refine ⟨?_, key⟩
    rw [List.pairwise_cons]
    refine ⟨fun x hx => (key x hx).1, ?_⟩
    simp only [gapsAux, List.map_append]
    rw [List.pairwise_cons] at ihp
    split
    · simp only [List.map_cons, List.map_nil, List.singleton_append, List.pairwise_cons]
      exact ⟨fun x hx => by have := ihp.1 x hx; omega, ihp.2⟩
    · simpa using ihp.2

theorem map_fst_filter (p : Int → Bool) (l : List (Int × Int)) :
    (l.filter (fun g => p g.1)).map Prod.fst = (l.map Prod.fst).filter p := by
  induction l with
  | nil => rfl
  | cons g l ih => by_cases h : p g.1 <;> simp [h, ih]

theorem gaps_firsts (iv : List (Int × Int)) (lo mg U : Int) (hlo : lo ≤ U) (hiv : ∀ p ∈ iv, p.2 ≤ U) :
    List.Pairwise (· ≤ ·) ((gaps iv lo mg).map Prod.fst) ∧
      ∀ x ∈ (gaps iv lo mg).map Prod.fst, lo < x ∧ x ≤ U := by
  have hs : ∀ p ∈ iv.mergeSort (fun p q => decide (p.1 < q.1 ∨ (p.1 = q.1 ∧ p.2 ≤ q.2))), p.2 ≤ U :=
    fun p hp => hiv p ((List.mergeSort_perm _ _).mem_iff.mp hp)
  obtain ⟨hp, hb⟩ := gapsAux_firsts mg U _ lo hlo hs
  rw [List.pairwise_cons] at hp
  unfold gaps
  rw [map_fst_filter (fun x => decide (lo < x))]
  refine ⟨hp.2.filter _, ?_⟩
  intro x hx
  rw [List.mem_filter, decide_eq_true_eq] at hx
  exact ⟨hx.2, (hb x hx.1).2⟩

theorem filter_band_split (B : Nat → BBox) (items : List Nat) (lo a hi : Int) (h1 : lo ≤ a) (h2 : a ≤ hi) :
    (items.filter (inBand B lo a) ++ items.filter (inBand B a hi)).Perm (items.filter (inBand B lo hi)) := by
  have hp := List.filter_append_perm (fun i => decide (cy2 (B i) < 2 * a)) (items.filter (inBand B lo hi))
  refine List.Perm.trans ?_ hp
  rw [List.filter_filter, List.filter_filter]
  have e1 : items.filter (inBand B lo a) =
      items.filter (fun i => decide (cy2 (B i) < 2 * a) && inBand B lo hi i) := by
    apply List.filter_congr
    intro i _
    simp only [inBand]
    by_cases x : 2 * lo ≤ cy2 (B i) <;> by_cases y : cy2 (B i) < 2 * a <;> simp [x, y] <;> omega
  have e2 : items.filter (inBand B a hi) =
      items.filter (fun i => !decide (cy2 (B i) < 2 * a) && inBand B lo hi i) := by
    apply List.filter_congr
    intro i _
    simp only [inBand]
    by_cases x : 2 * lo ≤ cy2 (B i) <;> by_cases y : cy2 (B i) < 2 * a <;>
      by_cases z : cy2 (B i) < 2 * hi <;> simp [x, y, z] <;> omega
  rw [e1, e2]

theorem last_mem_le (l : List Int) (prev x : Int) (hl : List.Pairwise (· ≤ ·) (prev :: l))
    (hx : x ∈ prev :: l) (y : Int) (hy : (prev :: l).getLast? = some y) : x ≤ y := by
  induction l generalizing prev x with
  | nil => simp at hx hy; omega
  | cons a l ih =>
    rw [List.pairwise_cons] at hl
    have hy' : (a :: l).getLast? = some y := by simpa [List.getLast?_cons_cons] using hy
    have hay := ih a a hl.2 List.mem_cons_self hy'
    rcases List.mem_cons.mp hx with rfl | hx
    · have := hl.1 a List.mem_cons_self; omega
    · exact ih a x hl.2 hx hy'

theorem parts_perm (B : Nat → BBox) (items : List Nat) :
    ∀ (bs : List Int) (prev hi : Int), List.Pairwise (· ≤ ·) (prev :: bs) → bs.getLast? = some hi →
      (parts B items prev bs).flatten.Perm (items.filter (inBand B prev hi)) := by
  intro bs
  induction bs with
  | nil => intro prev hi _ h; simp at h
  | cons a rest ih =>
    intro prev hi hp hl
    rw [List.pairwise_cons] at hp
    cases rest with
    | nil =>
      simp at hl; subst hl; simp [parts]
    | cons b r =>
      have hl' : (b :: r).getLast? = some hi := by simpa [List.getLast?_cons_cons] using hl
      have hrec := ih a hi hp.2 hl'
      simp only [parts, List.flatten_cons]
      have hpa : prev ≤ a := hp.1 a (by simp)
      have hahi : a ≤ hi := last_mem_le (b :: r) a a hp.2 (by simp) hi (by simpa using hl')
      exact (List.Perm.append_left _ hrec).trans (filter_band_split B items prev a hi hpa hahi)

theorem flatten_filter_nonempty (ps : List (List Nat)) :
    (ps.filter (fun p => !p.isEmpty)).flatten = ps.flatten := by
  induction ps with
  | nil => rfl
  | cons p ps ih => cases p <;> simp [ih]

theorem flatMap_flatten_perm (g : List Nat → List Nat) :
    ∀ ps : List (List Nat), (∀ p ∈ ps, (g p).Perm p) → (ps.flatMap g).Perm ps.flatten := by
  intro ps
  induction ps with
  | nil => intro _; simp
  | cons p ps ih =>
    intro h
    simp only [List.flatMap_cons, List.flatten_cons]
    exact List.Perm.append (h p (by simp)) (ih (fun q hq => h q (by simp [hq])))

theorem foldl_min_spec (f : Nat → Int) : ∀ (l : List Nat) (acc : Int),
    l.foldl (fun a j => min a (f j)) acc ≤ acc ∧ ∀ j ∈ l, l.foldl (fun a j => min a (f j)) acc ≤ f j := by
  intro l
  induction l with
  | nil => intro acc; simp
  | cons k ks ih =>
    intro acc
    obtain ⟨h1, h2⟩ := ih (min acc (f k))
    simp only [List.foldl_cons, List.mem_cons, forall_eq_or_imp]
    exact ⟨by omega, by omega, h2⟩

theorem foldl_max_spec (f : Nat → Int) : ∀ (l : List Nat) (acc : Int),
    acc ≤ l.foldl (fun a j => max a (f j)) acc ∧ ∀ j ∈ l, f j ≤ l.foldl (fun a j => max a (f j)) acc := by
  intro l
  induction l with
  | nil => intro acc; simp
  | cons k ks ih =>
    intro acc
    obtain ⟨h1, h2⟩ := ih (max acc (f k))
    simp only [List.foldl_cons, List.mem_cons, forall_eq_or_imp]
    exact ⟨by omega, by omega, h2⟩

theorem lmin_le (f : Nat → Int) (l : List Nat) (j : Nat) (hj : j ∈ l) : lmin f l ≤ f j := by
  cases l with
  | nil => simp at hj
  | cons i is =>
    have := foldl_min_spec f is (f i)
    rcases List.mem_cons.mp hj with rfl | hj
    · exact this.1
    · exact this.2 j hj

theorem le_lmax (f : Nat → Int) (l : List Nat) (j : Nat) (hj : j ∈ l) : f j ≤ lmax f l := by
  cases l with
  | nil => simp at hj
  | cons i is =>
    have := foldl_max_spec f is (f i)
    rcases List.mem_cons.mp hj with rfl | hj
    · exact this.1
    · exact this.2 j hj

/-- A box as the detector reports it (axis-aligned bounds). -/
def Valid (b : BBox) : Prop := b.y0 ≤ b.y1

/-- The horizontal cut keeps every item exactly once. -/
theorem horizontal_parts_perm (B : Nat → BBox) (mg : Int) (items : List Nat) (hne : items ≠ [])
    (hv : ∀ i ∈ items, Valid (B i)) :
    let ys0 := lmin (fun i => (B i).y0) items
    let ys1 := lmax (fun i => (B i).y1) items
    let hg := gaps (items.map (fun i => ((B i).y0, (B i).y1))) ys0 mg
    ((parts B items (ys0 - 1) (hg.map Prod.fst ++ [ys1 + 1])).filter (fun p => !p.isEmpty)).flatten.Perm items := by
  intro ys0 ys1 hg
  obtain ⟨i0, hi0⟩ := List.exists_mem_of_ne_nil items hne
  have h01 : ys0 ≤ ys1 := by
    have a := lmin_le (fun i => (B i).y0) items i0 hi0
    have b := le_lmax (fun i => (B i).y1) items i0 hi0
    have c := hv i0 hi0
    simp only [Valid] at c
    omega
  have hiv : ∀ p ∈ items.map (fun i => ((B i).y0, (B i).y1)), p.2 ≤ ys1 := by
    intro p hp
    obtain ⟨i, hi, rfl⟩ := List.mem_map.mp hp
    exact le_lmax (fun i => (B i).y1) items i hi
  obtain ⟨hsort, hbnd⟩ := gaps_firsts _ ys0 mg ys1 h01 hiv
  have chain : List.Pairwise (· ≤ ·) ((ys0 - 1) :: (hg.map Prod.fst ++ [ys1 + 1])) := by
    rw [List.pairwise_cons, List.pairwise_append]
    refine ⟨?_, hsort, by simp, ?_⟩
    · intro x hx
      rcases List.mem_append.mp hx with hx | hx
      · have := hbnd x hx; omega
      · simp at hx; omega
    · intro x hx y hy
      simp at hy
      have := hbnd x hx; omega
  rw [flatten_filter_nonempty]
  refine (parts_perm B items _ _ (ys1 + 1) chain (by simp)).trans ?_
  have : items.filter (inBand B (ys0 - 1) (ys1 + 1)) = items := by
    rw [List.filter_eq_self]
    intro i hi
    have a := lmin_le (fun i => (B i).y0) items i hi
    have b := le_lmax (fun i => (B i).y1) items i hi
    have c := hv i hi
    simp only [Valid] at c
    simp only [inBand, cy2, Bool.and_eq_true, ys0, ys1]
    exact ⟨decide_eq_true (by omega), decide_eq_true (by omega)⟩
  rw [this]

theorem flatten_flatMap {α : Type} (f : List Nat → List (List α)) :
    ∀ ps : List (List Nat), (ps.flatMap f).flatten = ps.flatMap (fun p => (f p).flatten) := by
  intro ps
  induction ps with
  | nil => rfl
  | cons p ps ih => simp [List.flatMap_cons, List.flatten_append, ih]

/-- **P1.** Whatever the heuristic decides, the XY-cut returns every item exactly once
(blocks -> rows -> indices, flattened, is a permutation of the input). -/
theorem cut_perm (B : Nat → BBox) (H : Heur) :
    ∀ (fuel : Nat) (items : List Nat), (∀ i ∈ items, Valid (B i)) →
      ((cut B H fuel items).flatten.flatten).Perm items := by
  intro fuel
  induction fuel with
  | zero => intro items _; simpa [cut] using rows_perm B H items
  | succ fuel ih =>
    intro items hv
    simp only [cut]
    split
    · simpa using rows_perm B H items
    · split
      · rename_i m _
        simp only [List.flatten_append]
        have hl := ih (items.filter (fun i => decide (cx2 (B i) < 2 * m)))
          (fun i hi => hv i ((List.mem_filter.mp hi).1))
        have hr := ih (items.filter (fun i => !decide (cx2 (B i) < 2 * m)))
          (fun i hi => hv i ((List.mem_filter.mp hi).1))
        exact (List.Perm.append hl hr).trans (List.filter_append_perm _ items)
      · have hne : items ≠ [] := by rintro rfl; simp_all
        split
        · simpa using rows_perm B H items
        · split
          · simpa using rows_perm B H items
          · rw [flatten_flatMap, flatten_flatMap]
            refine (flatMap_flatten_perm _ _ ?_).trans (horizontal_parts_perm B _ items hne hv)
            intro p hp
            apply ih
            intro i hi
            have hp' := (List.mem_filter.mp hp).1
            apply hv i
            -- every part is a filter of `items`
            have gen : ∀ (bs : List Int) (prev : Int), p ∈ parts B items prev bs → i ∈ p → i ∈ items := by
              intro bs
              induction bs with
              | nil => intro prev h; simp [parts] at h
              | cons a rest ihb =>
                intro prev h hi
                simp only [parts, List.mem_cons] at h
                rcases h with rfl | h
                · exact (List.mem_filter.mp hi).1
                · exact ihb a h hi
            exact gen _ _ hp' hi

theorem readingOrder_perm (B : Nat → BBox) (H : Heur) (n : Nat) (hv : ∀ i < n, Valid (B i)) :
    ((readingOrder B H n).flatten.flatten).Perm (List.range n) := by
  unfold readingOrder
  split
  · subst_vars; simp
  · exact cut_perm B H 31 _ (fun i hi => hv i (List.mem_range.mp hi))

/-! ## 2. `Page::from_lines`: no line lost, none doubled -/

/-- The loop over the order: `slots.get_mut(i).and_then(Option::take)`. -/
def takeGo {α : Type} : (Nat → Option α) → List Nat → List α
  | _, [] => []
  | slots, i :: is =>
    match slots i with
    | some l => l :: takeGo (fun j => if j = i then none else slots j) is
    | none => takeGo slots is

def fromLines {α : Type} (lines : List α) (order : List Nat) : List α :=
  takeGo (fun j => lines[j]?) order

theorem takeGo_eq {α : Type} :
    ∀ (idx : List Nat) (slots : Nat → Option α), idx.Nodup → takeGo slots idx = idx.filterMap slots := by
  intro idx
  induction idx with
  | nil => intro _ _; rfl
  | cons i is ih =>
    intro slots hn
    rw [List.nodup_cons] at hn
    simp only [takeGo, List.filterMap_cons]
    split
    · rename_i l hl
      simp only [hl]
      rw [ih _ hn.2]
      congr 1
      have gen : ∀ l : List Nat, i ∉ l →
          l.filterMap (fun j => if j = i then none else slots j) = l.filterMap slots := by
        intro l
        induction l with
        | nil => intro _; rfl
        | cons j l ihl =>
          intro hj
          have hji : j ≠ i := fun e => hj (e ▸ List.mem_cons_self)
          simp only [List.filterMap_cons, hji, ite_false]
          rw [ihl (fun h => hj (List.mem_cons_of_mem _ h))]
      exact gen is hn.1
    · rename_i hl
      simp only [hl]
      exact ih _ hn.2

theorem range'_filterMap {α : Type} (l : List α) :
    ∀ (n s : Nat), s + n = l.length → (List.range' s n).filterMap (fun i => l[i]?) = l.drop s := by
  intro n
  induction n with
  | zero => intro s h; simp [List.drop_eq_nil_of_le (by omega : l.length ≤ s)]
  | succ n ih =>
    intro s h
    have hs : s < l.length := by omega
    rw [List.range'_succ, List.filterMap_cons, List.getElem?_eq_getElem hs]
    simp only
    rw [ih (s + 1) (by omega), List.drop_eq_getElem_cons hs]

theorem range_filterMap {α : Type} (l : List α) : (List.range l.length).filterMap (fun i => l[i]?) = l := by
  rw [List.range_eq_range', range'_filterMap l l.length 0 (by omega)]
  simp

/-- **P2.** `Page::from_lines`: every recognized line ends up in the page exactly once (for every
heuristic choice of the reading order). -/
theorem page_lines_exactly_once {α : Type} (B : Nat → BBox) (H : Heur) (lines : List α)
    (hv : ∀ i < lines.length, Valid (B i)) :
    (fromLines lines (readingOrder B H lines.length).flatten.flatten).Perm lines := by
  have hp := readingOrder_perm B H lines.length hv
  have hn : ((readingOrder B H lines.length).flatten.flatten).Nodup := hp.nodup_iff.mpr List.nodup_range
  unfold fromLines
  rw [takeGo_eq _ _ hn]
  have := List.Perm.filterMap (fun i => lines[i]?) hp
  rwa [range_filterMap] at this

/-! ## 3. CTC decoding -/

/-- Greedy CTC selection of `ctc::decode`: keep `best` if not blank and not equal to the previous
step's argmax. Entries are (time step, class). -/
def ctcSel : Option Nat → Nat → List Nat → List (Nat × Nat)
  | _, _, [] => []
  | prev, s, b :: bs => (if b ≠ 0 ∧ prev ≠ some b then [(s, b)] else []) ++ ctcSel (some b) (s + 1) bs

/-- Textbook CTC collapse, first half: merge runs of equal labels. -/
def dedupC : Option Nat → List Nat → List Nat
  | _, [] => []
  | p, b :: bs => (if p = some b then [] else [b]) ++ dedupC (some b) bs

theorem ctcSel_spec : ∀ (bs : List Nat) (prev : Option Nat) (s : Nat),
    (ctcSel prev s bs).map Prod.snd = (dedupC prev bs).filter (fun b => b ≠ 0) := by
  intro bs
  induction bs with
  | nil => intro _ _; rfl
  | cons b bs ih =>
    intro prev s
    simp only [ctcSel, dedupC, List.map_append, List.filter_append, ih]
    by_cases h1 : prev = some b <;> by_cases h2 : b = 0 <;> simp [h1, h2]

theorem ctcSel_steps : ∀ (bs : List Nat) (prev : Option Nat) (s : Nat),
    List.Pairwise (· < ·) ((ctcSel prev s bs).map Prod.fst) ∧
      ∀ x ∈ (ctcSel prev s bs).map Prod.fst, s ≤ x ∧ x < s + bs.length := by
  intro bs
  induction bs with
  | nil => intro _ _; simp [ctcSel]
  | cons b bs ih =>
    intro prev s
    obtain ⟨hp, hb⟩ := ih (some b) (s + 1)
    simp only [ctcSel, List.map_append]
    split
    · simp only [List.map_cons, List.map_nil, List.singleton_append, List.pairwise_cons, List.mem_cons,
        forall_eq_or_imp, List.length_cons]
      refine ⟨⟨fun x hx => (hb x hx).1, hp⟩, ⟨by omega, by omega⟩, fun x hx => ?_⟩
      have := hb x hx; omega
    · simp only [List.map_nil, List.nil_append, List.length_cons]
      exact ⟨hp, fun x hx => by have := hb x hx; omega⟩

/-- Row argmax of `decode` (first maximum, strict `>`; `lo` is `f32::MIN`). -/
def argmaxAux : Nat → Nat → Int → List Int → Nat
  | _, best, _, [] => best
  | k, best, bp, p :: ps => if bp < p then argmaxAux (k + 1) k p ps else argmaxAux (k + 1) best bp ps

def argmax (lo : Int) (row : List Int) : Nat := argmaxAux 0 0 lo row

theorem argmaxAux_lt : ∀ (ps : List Int) (k best : Nat) (bp : Int), best < k + ps.length →
    argmaxAux k best bp ps < k + ps.length := by
  intro ps
  induction ps with
  | nil => intro k best bp h; simpa [argmaxAux] using h
  | cons p ps ih =>
    intro k best bp h
    simp only [argmaxAux, List.length_cons]
    split
    · have := ih (k + 1) k p (by omega); omega
    · have := ih (k + 1) best bp (by simp at h; omega); omega

/-- **P3.** `ctc::decode`: the kept characters are exactly the textbook CTC collapse of the argmax
sequence (merge repeats, drop blanks); every kept class is a real class `1 <= k < classes` (so
`charset.get(k)` hits when the caller has checked `classes == charset.len()`); the time steps are
strictly increasing and inside `0..t`, so `word_info`'s `col - chars[i-1].0` never underflows. -/
theorem decode_spec (rows : List (List Int)) (classes : Nat) (lo : Int)
    (hrows : ∀ r ∈ rows, r.length = classes) :
    let bests := rows.map (argmax lo)
    let sel := ctcSel none 0 bests
    sel.map Prod.snd = (dedupC none bests).filter (fun b => b ≠ 0) ∧
      (∀ e ∈ sel, 1 ≤ e.2 ∧ e.2 < classes) ∧
      List.Pairwise (· < ·) (sel.map Prod.fst) ∧ (∀ x ∈ sel.map Prod.fst, x < rows.length) := by
  intro bests sel
  have hspec := ctcSel_spec bests none 0
  obtain ⟨hp, hb⟩ := ctcSel_steps bests none 0
  refine ⟨hspec, ?_, hp, fun x hx => by have := hb x hx; simpa [bests] using this.2⟩
  intro e he
  have hm : e.2 ∈ (dedupC none bests).filter (fun b => b ≠ 0) := by
    rw [← hspec]; exact List.mem_map.mpr ⟨e, he, rfl⟩
  rw [List.mem_filter] at hm
  have hnz : e.2 ≠ 0 := by simpa using hm.2
  -- every element of `dedupC` is one of the argmax values
  have sub : ∀ (l : List Nat) (p : Option Nat) (x : Nat), x ∈ dedupC p l → x ∈ l := by
    intro l
    induction l with
    | nil => intro p x h; simp [dedupC] at h
    | cons b l ih =>
      intro p x h
      simp only [dedupC, List.mem_append] at h
      rcases h with h | h
      · split at h <;> simp at h; simp [h]
      · exact List.mem_cons_of_mem _ (ih _ _ h)
  obtain ⟨r, hr, hrx⟩ := List.mem_map.mp (sub bests none e.2 hm.1)
  refine ⟨by omega, ?_⟩
  rw [← hrx, ← hrows r hr]
  have hne : r ≠ [] := by
    intro h0; rw [h0] at hrx; simp [argmax, argmaxAux] at hrx; exact hnz hrx.symm
  have := argmaxAux_lt r 0 0 lo (by cases r with | nil => exact absurd rfl hne | cons _ _ => simp)
  simpa [argmax] using this

/-- `word_info`: whitespace closes the current word and is dropped; a script change or a gap of
more than five steps (`brk`, a free predicate) closes it and starts a new one. -/
def wordsAux (brk : Nat → Bool) : List Nat → List (Nat × Bool) → List (List Nat)
  | cur, [] => if cur = [] then [] else [cur]
  | cur, (c, sp) :: rest =>
    if sp then (if cur = [] then [] else [cur]) ++ wordsAux brk [] rest
    else if brk c then (if cur = [] then [] else [cur]) ++ wordsAux brk [c] rest
    else wordsAux brk (cur ++ [c]) rest

theorem wordsAux_sub (brk : Nat → Bool) : ∀ (chars : List (Nat × Bool)) (cur : List Nat),
    (wordsAux brk cur chars).flatten.Sublist (cur ++ chars.map Prod.fst) ∧
      ∀ w ∈ wordsAux brk cur chars, w ≠ [] := by
  intro chars
  induction chars with
  | nil => intro cur; by_cases h : cur = [] <;> simp [wordsAux, h]
  | cons e rest ih =>
    intro cur
    obtain ⟨c, sp⟩ := e
    simp only [wordsAux, List.map_cons]
    split
    · obtain ⟨h1, h2⟩ := ih []
      refine ⟨?_, ?_⟩
      · rw [List.flatten_append]
        apply List.Sublist.append
        · by_cases h : cur = [] <;> simp [h]
        · exact h1.trans (by simp)
      · intro w hw
        rcases List.mem_append.mp hw with hw | hw
        · by_cases h : cur = [] <;> simp [h] at hw; rw [hw]; exact h
        · exact h2 w hw
    · split
      · obtain ⟨h1, h2⟩ := ih [c]
        refine ⟨?_, ?_⟩
        · rw [List.flatten_append]
          apply List.Sublist.append
          · by_cases h : cur = [] <;> simp [h]
          · simpa using h1
        · intro w hw
          rcases List.mem_append.mp hw with hw | hw
          · by_cases h : cur = [] <;> simp [h] at hw; rw [hw]; exact h
          · exact h2 w hw
      · obtain ⟨h1, h2⟩ := ih (cur ++ [c])
        exact ⟨by simpa using h1, h2⟩

/-- **P4.** Every word of `word_info` is non-empty and its columns strictly increase, so
`word_spans`' `cols[len-1] - cols[0]` is never negative and the divisor `len - 1` is only used
for words with at least two characters. -/
theorem words_sorted (brk : Nat → Bool) (chars : List (Nat × Bool))
    (hs : List.Pairwise (· < ·) (chars.map Prod.fst)) :
    ∀ w ∈ wordsAux brk [] chars, w ≠ [] ∧ List.Pairwise (· < ·) w := by
  obtain ⟨h1, h2⟩ := wordsAux_sub brk chars []
  intro w hw
  refine ⟨h2 w hw, ?_⟩
  have hf : List.Pairwise (· < ·) (wordsAux brk [] chars).flatten := hs.sublist (by simpa using h1)
  exact hf.sublist (List.sublist_flatten_of_mem hw)

/-- DE-HTR `decode`: emitted iff not blank, not the previous argmax, and inside the alphabet
(`alphabet.get(best - 1)`); `prev` starts at 0 and follows every step. -/
def htrSel (A : Nat) : Nat → List Nat → List Nat
  | _, [] => []
  | prev, b :: bs => (if b ≠ 0 ∧ b ≠ prev ∧ b - 1 < A then [b] else []) ++ htrSel A b bs

theorem htrSel_spec (A : Nat) : ∀ (bs : List Nat) (prev : Nat),
    htrSel A prev bs = (dedupC (some prev) bs).filter (fun b => b ≠ 0 ∧ b - 1 < A) := by
  intro bs
  induction bs with
  | nil => intro _; rfl
  | cons b bs ih =>
    intro prev
    simp only [htrSel, dedupC, List.filter_append, ih]
    by_cases h1 : prev = b
    · subst h1; simp
    · have h1' : b ≠ prev := fun e => h1 e.symm
      by_cases h2 : b = 0 <;> by_cases h3 : b - 1 < A <;> simp [h1, h1', h2, h3]

/-! ## 4. `split_wide`: wide handwriting lines are cut into pieces that add up -/

/-- `clamp(v, lo, hi)` for `lo <= hi`. -/
def clampN (v lo hi : Nat) : Nat := max lo (min v hi)

/-- `split_wide` on widths: `pick w` is `lo + best` (lightest column, free). -/
def splitWide (maxW : Nat) (pick : Nat → Nat) (w : Nat) : List Nat :=
  if h : w ≤ maxW ∨ w < 8 then [w] else
  let c := clampN (pick w / 4 * 4) 4 (w - 4)
  have : c < w := by simp only [c, clampN]; omega
  have : w - c < w := by simp only [c, clampN]; omega
  splitWide maxW pick c ++ splitWide maxW pick (w - c)
termination_by w

/-- `prepare`: width padded with white columns to a multiple of 4 (at least 4). -/
def prepareWidth (w : Nat) : Nat := let w := max w 4; w + (4 - w % 4) % 4

/-- **P5.** `split_wide` terminates; the pieces add up to the line width (no column lost or
doubled); every piece is at most `max_w` wide (for `max_w >= 7`, here 1024); every piece is at
least 4 wide and, for an input from `prepare`, a multiple of 4. -/
theorem split_wide_spec (maxW : Nat) (hmax : 7 ≤ maxW) (pick : Nat → Nat) :
    ∀ w, 4 ≤ w → w % 4 = 0 →
      (splitWide maxW pick w).sum = w ∧ ∀ p ∈ splitWide maxW pick w, p ≤ maxW ∧ 4 ≤ p ∧ p % 4 = 0 := by
  intro w
  refine Nat.strongRecOn w ?_
  intro w ih
  · intro h4 hm
    unfold splitWide
    split
    · rename_i h
      refine ⟨by simp, ?_⟩
      intro p hp; simp at hp; subst hp; omega
    · rename_i h
      simp only
      have hc1 : clampN (pick w / 4 * 4) 4 (w - 4) < w := by simp only [clampN]; omega
      have hc2 : 4 ≤ clampN (pick w / 4 * 4) 4 (w - 4) := by simp only [clampN]; omega
      have hc3 : clampN (pick w / 4 * 4) 4 (w - 4) % 4 = 0 := by simp only [clampN]; omega
      obtain ⟨s1, p1⟩ := ih _ hc1 hc2 hc3
      obtain ⟨s2, p2⟩ := ih (w - clampN (pick w / 4 * 4) 4 (w - 4)) (by omega) (by simp only [clampN] at *; omega)
        (by omega)
      refine ⟨by rw [List.sum_append, s1, s2]; omega, ?_⟩
      intro p hp
      rcases List.mem_append.mp hp with hp | hp
      · exact p1 p hp
      · exact p2 p hp

theorem prepare_width (w : Nat) : prepareWidth w % 4 = 0 ∧ 4 ≤ prepareWidth w ∧ prepareWidth w < max w 4 + 4 := by
  simp only [prepareWidth]; omega

/-! ## 5. `rot90_ccw`: indices in bounds, four turns are the identity -/

structure Img (α : Type) where
  w : Nat
  h : Nat
  px : Nat → Nat → α

/-- `new[ny][nx] = old[nx][w-1-ny]`, new size `(h, w)`: pixel `(x, y)` of the result is pixel
`(w-1-y, x)` of the input. -/
def rot {α : Type} (I : Img α) : Img α := { w := I.h, h := I.w, px := fun x y => I.px (I.w - 1 - y) x }

/-- The source and target offsets of `rot90_ccw` are inside the buffers. -/
theorem rot_index_bounds (w h ny nx : Nat) (hy : ny < w) (hx : nx < h) :
    nx * w + (w - 1 - ny) < w * h ∧ ny * h + nx < w * h := by
  constructor
  · have : nx * w + (w - 1 - ny) < (nx + 1) * w := by rw [Nat.succ_mul]; omega
    have h2 : (nx + 1) * w ≤ h * w := Nat.mul_le_mul_right w hx
    rw [Nat.mul_comm w h]; omega
  · have : ny * h + nx < (ny + 1) * h := by rw [Nat.succ_mul]; omega
    have h2 : (ny + 1) * h ≤ w * h := Nat.mul_le_mul_right h hy
    omega

/-- **P6.** Four quarter turns give the image back (so `rotate_cw(90)` then `rotate_cw(270)`,
and `rotate_cw(180)` twice, are the identity, as the unit test checks for one image). -/
theorem rot_four {α : Type} (I : Img α) (x y : Nat) (hx : x < I.w) (hy : y < I.h) :
    (rot (rot (rot (rot I)))).w = I.w ∧ (rot (rot (rot (rot I)))).h = I.h ∧
      (rot (rot (rot (rot I)))).px x y = I.px x y := by
  refine ⟨rfl, rfl, ?_⟩
  simp only [rot]
  congr 1 <;> omega

/-! ## 6. Work-raster budget (finding PP-1) -/

/-- `round32`: nearest multiple of 32. -/
def r32 (v : Nat) : Nat := (v + 16) / 32 * 32

def ceil32 (v : Nat) : Nat := (v + 31) / 32 * 32

/-- `bound_size` (height, width): `vh vw` are the truncated scaled sides of the down-scale
(`<= max_side`), `uh uw` those of the up-scale (free, capped). -/
def boundSize (minS maxS h w vh vw uh uw : Nat) : Nat × Nat :=
  let c : Nat × Nat := if max h w > maxS then (max (r32 vh) 32, max (r32 vw) 32) else (h, w)
  if min c.1 c.2 < minS then
    let cap := max (r32 maxS) 32
    (min (max (r32 uh) 32) cap, min (max (r32 uw) 32) cap)
  else c

/-- `vertical_pad_rows` (ratio 8, minimum height 30). -/
def padRows (w h : Nat) : Nat :=
  if h ≤ 30 ∨ w > 8 * h then
    let nh := max (w / 8) 30 * 2
    (if nh ≥ h then nh - h else h - nh) / 2
  else 0

def paddedH (w h : Nat) : Nat := h + 2 * padRows w h

/-- `check_work_pixels` before the fix: side `max(side, 2560)`, no rounding. -/
def acceptOld (w h side : Nat) : Bool := decide (w * h ≤ max side 2560 * max side 2560)

/-- After the fix: the side is rounded up to a multiple of 32. -/
def budgetSide (side : Nat) : Nat := ceil32 (max side 2560)

def acceptNew (w h side : Nat) : Bool := decide (w * h ≤ budgetSide side * budgetSide side)

namespace Finding

/-- **PP-1 (counterexample).** `PAPERRUST_PPOCR_MAX_SIDE=3000` (allowed: 960..=4096), a
4000 x 4000 page: `bound_size` gives 3008 x 3008 (3000 rounds to 3008), no padding, and the old
budget 3000 x 3000 refused the page with `TooLarge`. The fixed check accepts it. -/
theorem square_page_refused :
    boundSize 30 3000 4000 4000 3000 3000 0 0 = (3008, 3008) ∧ padRows 3008 3008 = 0 ∧
      acceptOld 3008 3008 3000 = false ∧ acceptNew 3008 3008 3000 = true := by
  decide

end Finding

theorem r32_le_ceil32 (v : Nat) : r32 v ≤ ceil32 v := by simp only [r32, ceil32]; omega

theorem r32_mono {a b : Nat} (h : a ≤ b) : r32 a ≤ r32 b := by
  simp only [r32]; exact Nat.mul_le_mul_right 32 (Nat.div_le_div_right (by omega))

theorem ceil32_mono {a b : Nat} (h : a ≤ b) : ceil32 a ≤ ceil32 b := by
  simp only [ceil32]; exact Nat.mul_le_mul_right 32 (Nat.div_le_div_right (by omega))

theorem r32_of_mul (v : Nat) (h : v % 32 = 0) : r32 v = v := by simp only [r32]; omega

theorem le_ceil32 (v : Nat) : v ≤ ceil32 v := by simp only [ceil32]; omega

theorem ceil32_mul (v : Nat) : ceil32 v % 32 = 0 := by simp only [ceil32]; omega

theorem paddedH_le (w h S : Nat) (hw : w ≤ S) (hh : h ≤ S) (hS : 60 ≤ S) : paddedH w h ≤ S := by
  simp only [paddedH, padRows]
  split
  · rename_i hc
    have hd : w / 8 ≤ S / 8 := Nat.div_le_div_right hw
    have hnh : h ≤ max (w / 8) 30 * 2 := by omega
    simp only [ge_iff_le, hnh, ite_true]
    omega
  · omega

/-- **PP-1 (after the fix).** For every input size and every `max_side`: the output of
`bound_size` plus vertical padding passes the work-raster budget, and so does the detector
input when no up-scale is needed (ratio 1, both sides rounded with `round32`). Before the fix this
failed for `max_side` values whose `round32` is above them (2576..4096 with remainder >= 16). -/
theorem budget_accepts_bounded (minS maxS h w vh vw uh uw : Nat) (hvh : vh ≤ maxS) (hvw : vw ≤ maxS) :
    let r := boundSize minS maxS h w vh vw uh uw
    let ph := paddedH r.2 r.1
    acceptNew r.2 ph maxS = true ∧ acceptNew (r32 r.2) (r32 ph) (max maxS 736) = true := by
  intro r ph
  have hS : budgetSide (max maxS 736) = budgetSide maxS := by
    simp only [budgetSide]; congr 1; omega
  have hSge : 2560 ≤ budgetSide maxS := by
    have := le_ceil32 (max maxS 2560); simp only [budgetSide]; omega
  have hcap : max (r32 maxS) 32 ≤ budgetSide maxS := by
    have a := r32_le_ceil32 maxS
    have b : ceil32 maxS ≤ budgetSide maxS := ceil32_mono (by omega)
    omega
  have hsides : r.1 ≤ budgetSide maxS ∧ r.2 ≤ budgetSide maxS := by
    simp only [r, boundSize]
    have e1 := r32_mono hvh
    have e2 := r32_mono hvw
    have hm : maxS ≤ budgetSide maxS := Nat.le_trans (Nat.le_trans (Nat.le_max_left maxS 2560) (le_ceil32 _)) (Nat.le_refl _)
    split <;> split <;> simp_all <;> omega
  have hph : ph ≤ budgetSide maxS := paddedH_le _ _ _ hsides.2 hsides.1 (by omega)
  have hmul : budgetSide maxS % 32 = 0 := ceil32_mul _
  constructor
  · simp only [acceptNew, decide_eq_true_eq]
    exact Nat.mul_le_mul hsides.2 hph
  · simp only [acceptNew, decide_eq_true_eq]
    rw [hS]
    have a := r32_mono hsides.2
    have b := r32_mono hph
    rw [r32_of_mul _ hmul] at a b
    exact Nat.mul_le_mul a b

end PaperRustProof.Ppocr

#print axioms PaperRustProof.Ppocr.rows_perm
#print axioms PaperRustProof.Ppocr.cut_perm
#print axioms PaperRustProof.Ppocr.readingOrder_perm
#print axioms PaperRustProof.Ppocr.page_lines_exactly_once
#print axioms PaperRustProof.Ppocr.decode_spec
#print axioms PaperRustProof.Ppocr.words_sorted
#print axioms PaperRustProof.Ppocr.htrSel_spec
#print axioms PaperRustProof.Ppocr.split_wide_spec
#print axioms PaperRustProof.Ppocr.prepare_width
#print axioms PaperRustProof.Ppocr.rot_index_bounds
#print axioms PaperRustProof.Ppocr.rot_four
#print axioms PaperRustProof.Ppocr.Finding.square_page_refused
#print axioms PaperRustProof.Ppocr.budget_accepts_bounded
