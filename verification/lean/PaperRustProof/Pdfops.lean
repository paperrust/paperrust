/-
  pl-pdfops: PDF page operations for bulk editing (rotate, delete pages, split/edit, merge),
  barcode separation, TIFF to PDF.

  Rust modelled (crates/pl-pdfops/src):
  * `ops.rs`      : `require_positive`, `remove_pages` (sort, dedup, check, descending removal),
                    `build_pdfs` (all checks before the first `make_dst`), `validate_page_operations`,
                    `page_specs_for`
  * `pdf.rs`      : `effective_rotation` (clamp to `int`, not a multiple of 90 → 0), `rotate_page`
                    (`angle` must fit into `int` and be a multiple of 90, `(new + 360) % 360`),
                    the `/Count` update of `remove_page_from_tree` (finding D-1, before and after
                    the fix)
  * `barcodes.rs` : `separate_pages` (which pages go into which document, `retain` of empty
                    documents, the cap `MAX_SPLIT_DOCUMENTS` of audit AUD-4)
  * `convert.rs`  : `img2pdf_dpi_from` (dpi used as a divisor), the orientation → `/Rotate` map of
                    `convert_from_tiff_to_pdf`

  Modelling assumptions:
  * Page objects are natural numbers (object ids); `page_ids` is the list in document order.
    Removing a page from the page tree removes that object from the list (`List.erase`); the page
    tree is assumed to show every page object once (`Nodup`). Inherited attributes, resources and
    the copying of objects are not modelled.
  * `i64` values are `Int`; Rust's `%` on `i64` is the truncated remainder (`rrem` below), the
    same as C's `%` that qpdf uses.
  * The output vector of `page_specs_for` is a function from index to list (a `Vec` of fixed
    length `output_count`; `get_mut(i)` succeeds exactly for `i < output_count`).
  * File I/O (`load`, `save`, `make_dst`) succeeds unless stated; `build_pdfs` is modelled up to
    the calls of `make_dst`.
  * `py_round` of the dpi is given as an integer.
-/

namespace PaperRustProof.Pdfops

/-! ## 1. `validate_page_operations` and `page_specs_for` -/

structure Op where
  page : Int
  rotate : Option Int
  doc : Option Int

def docIdx (o : Op) : Int := o.doc.getD 0

/-- `iter().max().unwrap_or(0)` -/
def maxI : List Int → Int
  | [] => 0
  | [x] => x
  | x :: y :: ys => max x (maxI (y :: ys))

def validate (ops : List Op) (single : Bool) : Except String Nat :=
  if ops.isEmpty then .error "Output document index is out of bounds"
  else if single = true ∧ maxI (ops.map docIdx) > 0 then .error "Multiple output documents specified"
  else if ops.any (fun o => decide (docIdx o < 0 ∨ docIdx o ≥ ops.length)) then
    .error "Output document index is out of bounds"
  else .ok (maxI (ops.map docIdx) + 1).toNat

theorem maxI_ge (l : List Int) : ∀ x ∈ l, x ≤ maxI l := by
  induction l with
  | nil => intro x hx; simp at hx
  | cons a t ih =>
    intro x hx
    cases t with
    | nil => simp at hx; subst hx; simp [maxI]
    | cons b u =>
      simp only [maxI]
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · omega
      · have := ih x (by simpa using hx); omega

theorem maxI_mem (l : List Int) (h : l ≠ []) : maxI l ∈ l := by
  induction l with
  | nil => exact absurd rfl h
  | cons a t ih =>
    cases t with
    | nil => simp [maxI]
    | cons b u =>
      simp only [maxI]
      have := ih (by simp)
      by_cases hab : a ≤ maxI (b :: u)
      · rw [Int.max_eq_right hab]; exact List.mem_cons_of_mem a this
      · rw [Int.max_eq_left (by omega)]; simp

/-- **E1.** Accepted operations name between 1 and `len(operations)` outputs, every operation's
    output index lies in `[0, output_count)`, and with `single_output` there is exactly one
    output. -/
theorem validate_spec (ops : List Op) (single : Bool) (n : Nat) (h : validate ops single = .ok n) :
    1 ≤ n ∧ n ≤ ops.length ∧ (∀ o ∈ ops, 0 ≤ docIdx o ∧ docIdx o < n) ∧ (single = true → n = 1) := by
  unfold validate at h
  split at h; · simp at h
  rename_i hne
  split at h; · simp at h
  rename_i hsingle
  split at h; · simp at h
  rename_i hany
  simp only [Except.ok.injEq] at h
  subst h
  have hne' : ops.map docIdx ≠ [] := by simpa using hne
  have hm := maxI_mem _ hne'
  simp only [List.mem_map] at hm
  obtain ⟨o0, ho0, hmo⟩ := hm
  simp only [List.any_eq_true, decide_eq_true_eq, not_exists, not_and] at hany
  have h0 := hany o0 ho0
  have hall : ∀ o ∈ ops, docIdx o ≤ maxI (ops.map docIdx) :=
    fun o ho => maxI_ge _ _ (List.mem_map_of_mem ho)
  refine ⟨by omega, by omega, fun o ho => ?_, fun hs => ?_⟩
  · have := hany o ho; have := hall o ho; omega
  · have : ¬ maxI (ops.map docIdx) > 0 := fun hp => hsingle ⟨hs, hp⟩
    omega

structure Spec where
  page : Int
  rotate : Int
deriving DecidableEq

def specOf (o : Op) : Spec := ⟨o.page, o.rotate.getD 0⟩

/-- `page_specs_for`: `out.get_mut(op.doc_idx() as usize)` (a negative index becomes a huge
    `usize` and is dropped, like any index `≥ output_count`). -/
def specsFor (n : Nat) : List Op → (Nat → List Spec) → (Nat → List Spec)
  | [], out => out
  | o :: os, out =>
    specsFor n os (fun k => if 0 ≤ docIdx o ∧ (docIdx o).toNat = k ∧ k < n then out k ++ [specOf o] else out k)

theorem specsFor_spec (n : Nat) : ∀ (ops : List Op) (out : Nat → List Spec) (k : Nat), k < n →
    specsFor n ops out k = out k ++ (ops.filter (fun o => decide (docIdx o = k))).map specOf := by
  intro ops
  induction ops with
  | nil => intro out k _; simp [specsFor]
  | cons o os ih =>
    intro out k hk
    simp only [specsFor]
    rw [ih _ k hk]
    by_cases hd : docIdx o = k
    · have : 0 ≤ docIdx o ∧ (docIdx o).toNat = k ∧ k < n := ⟨by omega, by omega, hk⟩
      simp [this, hd]
    · have : ¬ (0 ≤ docIdx o ∧ (docIdx o).toNat = k ∧ k < n) := by omega
      simp [this, hd]

/-- **E2.** After validation, output `k` lists exactly the operations with `doc = k`, in request
    order, each with its page and rotation (0 when absent); every operation lands in the output
    it names (none is dropped). -/
theorem page_specs_exact (ops : List Op) (single : Bool) (n : Nat) (hv : validate ops single = .ok n) :
    (∀ k, k < n → specsFor n ops (fun _ => []) k = (ops.filter (fun o => decide (docIdx o = k))).map specOf) ∧
      ∀ o ∈ ops, specOf o ∈ specsFor n ops (fun _ => []) (docIdx o).toNat := by
  have hin := (validate_spec ops single n hv).2.2.1
  refine ⟨fun k hk => by simpa using specsFor_spec n ops (fun _ => []) k hk, fun o ho => ?_⟩
  obtain ⟨h0, h1⟩ := hin o ho
  rw [specsFor_spec n ops (fun _ => []) _ (by omega)]
  simp only [List.nil_append, List.mem_map, List.mem_filter, decide_eq_true_eq]
  exact ⟨o, ⟨ho, by omega⟩, rfl⟩

/-! ## 2. `build_pdfs`: every output page comes from the named input page -/

/-- `ids[(s.page - 1) as usize]` -/
def pick (ids : List Nat) (s : Spec) : Option Nat := ids[(s.page - 1).toNat]?

/-- `build_pdfs` up to `make_dst`: `(result, number of make_dst calls)`. The result lists per
    output its pages as (source page object, relative rotation). -/
def buildPdfs (ids : List Nat) (outputs : List (List Spec)) : Except String (List (List (Nat × Int))) × Nat :=
  if outputs.any (fun ss => ss.any (fun s => decide (s.page < 1))) then (.error "Page numbers start at 1", 0)
  else if outputs.any (fun ss => ss.any (fun s => decide (s.page > ids.length))) then (.error "Page is out of range", 0)
  else (.ok (outputs.map (fun ss => ss.map (fun s => ((pick ids s).getD 0, s.rotate)))), outputs.length)

/-- **E3.** `build_pdfs` either fails before any target is created (no `make_dst` call: an error
    leaves nothing behind), or every output page `i` of output `j` is the source page named by
    `outputs[j][i].page` (1-based, always in range), with the requested relative rotation, in
    the requested order (repetitions allowed). -/
theorem build_pdfs_error (ids : List Nat) (outputs : List (List Spec)) (e : String) (calls : Nat)
    (h : buildPdfs ids outputs = (.error e, calls)) : calls = 0 := by
  unfold buildPdfs at h
  split at h
  · simp only [Prod.mk.injEq] at h; exact h.2.symm
  · split at h
    · simp only [Prod.mk.injEq] at h; exact h.2.symm
    · simp at h

theorem build_pdfs_ok (ids : List Nat) (outputs : List (List Spec)) (res : List (List (Nat × Int))) (calls : Nat)
    (h : buildPdfs ids outputs = (.ok res, calls)) :
    calls = outputs.length ∧ res.length = outputs.length ∧
      ∀ j (hj : j < outputs.length) i (hi : i < outputs[j].length),
        1 ≤ outputs[j][i].page ∧ outputs[j][i].page ≤ ids.length ∧
        ∃ (hr : j < res.length) (hri : i < res[j].length),
          pick ids outputs[j][i] = some (res[j][i]).1 ∧ (res[j][i]).2 = outputs[j][i].rotate := by
  unfold buildPdfs at h
  split at h; · simp at h
  split at h; · simp at h
  rename_i h1 h2
  simp only [Prod.mk.injEq, Except.ok.injEq] at h
  obtain ⟨rfl, rfl⟩ := h
  simp only [List.any_eq_true, decide_eq_true_eq, not_exists, not_and] at h1 h2
  refine ⟨rfl, by simp, fun j hj i hi => ?_⟩
  have hm : outputs[j] ∈ outputs := List.getElem_mem hj
  have hs : outputs[j][i] ∈ outputs[j] := List.getElem_mem hi
  have p1 := h1 _ hm _ hs
  have p2 := h2 _ hm _ hs
  refine ⟨by omega, by omega, by simp [hj], by simp [hi], ?_, by simp⟩
  simp only [List.getElem_map, pick]
  have h' : (outputs[j][i].page - 1).toNat < ids.length := by omega
  rw [List.getElem?_eq_getElem h']
  rfl

/-! ## 3. `remove_pages` -/

/-- `remove_pages` on the page list: `pages` deduplicated and sorted, then from the highest down:
    a page number past the end is `IndexError`, otherwise its object leaves the tree. -/
def removeLoop (ids : List Nat) : List Int → List Nat → Except String (List Nat)
  | [], cur => .ok cur
  | p :: ps, cur =>
    match ids[(p - 1).toNat]? with
    | none => .error "Accessing nonexistent PDF page number"
    | some id => removeLoop ids ps (cur.erase id)

/-- `desc` is the deduplicated list sorted descending (the code's `unique.iter().rev()`). -/
def removePages (ids : List Nat) (desc : List Int) : Except String (List Nat) :=
  if desc.any (fun p => decide (p < 1)) then .error "Page numbers start at 1"
  else removeLoop ids desc ids

theorem filter_true_eq (l : List Nat) : l.filter (fun _ => true) = l := by
  induction l with
  | nil => rfl
  | cons a t ih => simp [ih]

theorem removeLoop_spec (ids : List Nat) : ∀ (ps : List Int) (cur : List Nat), cur.Nodup →
    (∀ p ∈ ps, 1 ≤ p ∧ p ≤ ids.length) →
      removeLoop ids ps cur = .ok (cur.filter (fun x => decide (x ∉ ps.map (fun p => ids[(p - 1).toNat]!)))) := by
  intro ps
  induction ps with
  | nil => intro cur _ _; simp only [removeLoop, List.map_nil, List.not_mem_nil, not_false_eq_true, decide_true]; rw [filter_true_eq]
  | cons p ps ih =>
    intro cur hn hp
    have h1 := hp p (by simp)
    have hlt : (p - 1).toNat < ids.length := by omega
    simp only [removeLoop, List.getElem?_eq_getElem hlt]
    rw [ih (cur.erase ids[(p - 1).toNat]) (hn.erase _) (fun q hq => hp q (by simp [hq]))]
    rw [List.Nodup.erase_eq_filter hn, List.filter_filter]
    congr 1
    apply List.filter_congr
    intro x _
    simp only [List.map_cons, List.mem_cons, getElem!_pos ids (p - 1).toNat hlt]
    by_cases hx : x = ids[(p - 1).toNat]
    · simp [hx]
    · have hx' : (x != ids[(p - 1).toNat]) = true := by simpa using hx
      have hx'' : decide (x = ids[(p - 1).toNat]) = false := by simpa using hx
      rw [hx']
      simp only [Bool.and_true, hx, false_or, decide_not]

/-- **E4.** `remove_pages` keeps exactly the pages whose objects were not selected, in their
    original order; a page number below 1 fails before the file is opened, and a page number past
    the end fails before any page is removed (the highest number is checked first). -/
theorem remove_pages_spec (ids : List Nat) (desc : List Int) (hn : ids.Nodup)
    (hsorted : ∀ hd tl, desc = hd :: tl → ∀ q ∈ desc, q ≤ hd) :
    ((∀ p ∈ desc, 1 ≤ p ∧ p ≤ ids.length) →
      removePages ids desc = .ok (ids.filter (fun x => decide (x ∉ desc.map (fun p => ids[(p - 1).toNat]!))))) ∧
    ((∃ p ∈ desc, p < 1) → removePages ids desc = .error "Page numbers start at 1") ∧
    ((∀ p ∈ desc, 1 ≤ p) → (∃ p ∈ desc, p > ids.length) →
      ∃ hd tl, desc = hd :: tl ∧ hd > ids.length ∧ removePages ids desc = .error "Accessing nonexistent PDF page number") := by
  refine ⟨fun hall => ?_, fun ⟨p, hp, hlt⟩ => ?_, fun hpos ⟨p, hp, hgt⟩ => ?_⟩
  · unfold removePages
    have : ¬ desc.any (fun p => decide (p < 1)) = true := by
      simp only [List.any_eq_true, decide_eq_true_eq, not_exists, not_and]
      intro q hq; have := hall q hq; omega
    simp only [this, Bool.false_eq_true, ↓reduceIte]
    exact removeLoop_spec ids desc ids hn hall
  · unfold removePages
    have : desc.any (fun p => decide (p < 1)) = true := by
      simp only [List.any_eq_true, decide_eq_true_eq]; exact ⟨p, hp, hlt⟩
    simp [this]
  · match desc, hsorted, hpos, hp with
    | hd :: tl, hs, hpos, hp =>
      have hhd : hd > ids.length := by
        have := hs hd tl rfl p hp
        omega
      refine ⟨hd, tl, rfl, hhd, ?_⟩
      unfold removePages
      have : ¬ (hd :: tl).any (fun p => decide (p < 1)) = true := by
        simp only [List.any_eq_true, decide_eq_true_eq, not_exists, not_and]
        intro q hq; have := hpos q hq; omega
      simp only [this, Bool.false_eq_true, ↓reduceIte, removeLoop]
      have : ids[(hd - 1).toNat]? = none := by
        rw [List.getElem?_eq_none_iff]; omega
      rw [this]

/-! ## 4. Rotation (`pdf.rs`, `rotate_page`) -/

/-- Rust's `%` on `i64` (truncated remainder) for a positive divisor. -/
def rrem (x m : Int) : Int := if 0 ≤ x then x % m else -((-x) % m)

def i32Min : Int := -2147483648
def i32Max : Int := 2147483647

/-- `effective_rotation`: the stored value (any `i64`, `Real` cast), clamped to `int`, 0 unless a
    multiple of 90. -/
def effRot (stored : Int) : Int :=
  let v := max i32Min (min stored i32Max)
  if rrem v 90 ≠ 0 then 0 else v

/-- `rotate_page(angle, relative)`: `none` = `Runtime` error. -/
def rotatePage (stored angle : Int) (relative : Bool) : Option Int :=
  if angle < i32Min ∨ angle > i32Max then none
  else if rrem angle 90 ≠ 0 then none
  else
    let new := if relative then angle + effRot stored else angle
    some (rrem (new + 360) 360)

/-- **E5.** A rotation is accepted only for angles that are multiples of 90 inside the `int`
    range; the written `/Rotate` is then a multiple of 90 in `(-360, 360)`, congruent to the old
    effective rotation plus the angle modulo 360, and the arithmetic stays far inside `i64`
    whatever `/Rotate` the PDF stored. -/
theorem rotate_spec (stored angle : Int) (relative : Bool) (r : Int)
    (h : rotatePage stored angle relative = some r) :
    rrem angle 90 = 0 ∧ i32Min ≤ angle ∧ angle ≤ i32Max ∧
      -360 < r ∧ r < 360 ∧ r % 90 = 0 ∧
      (r - ((if relative then effRot stored else 0) + angle)) % 360 = 0 ∧
      -(2 ^ 63) < (if relative then angle + effRot stored else angle) + 360 ∧
      (if relative then angle + effRot stored else angle) + 360 < 2 ^ 63 := by
  unfold rotatePage at h
  split at h; · simp at h
  rename_i hr
  split at h; · simp at h
  rename_i h90
  simp only [Option.some.injEq] at h
  subst h
  have he : i32Min ≤ effRot stored ∧ effRot stored ≤ i32Max ∧ rrem (effRot stored) 90 = 0 := by
    unfold effRot
    simp only
    split
    · simp [rrem, i32Min, i32Max]
    · rename_i hv; unfold i32Min i32Max at *; refine ⟨by omega, by omega, by omega⟩
  unfold rrem i32Min i32Max at *
  simp only [ne_eq, Decidable.not_not] at h90
  obtain ⟨e1, e2, e3⟩ := he
  cases relative <;> simp only [Bool.false_eq_true, ↓reduceIte] <;>
    refine ⟨by omega, by omega, by omega, ?_, ?_, ?_, ?_, ?_, ?_⟩ <;>
    (try split) <;> (try split at e3) <;> (try split at h90) <;> omega

/-- Sharpness (same as qpdf): a relative turn by −450° of an upright page writes −90. -/
example : rotatePage 0 (-450) true = some (-90) := by decide

/-! ## 5. `/Count` when a page is removed — finding D-1 -/

def i64Min : Int := -2 ^ 63
def i64Max : Int := 2 ^ 63 - 1

/-- Before the fix: `c - 1` (debug: panic below `i64::MIN`; release: wrap). -/
def countOld (c : Int) : Int := (c - 1 + 2 ^ 63) % 2 ^ 64 - 2 ^ 63
def countOldPanics (c : Int) : Prop := c - 1 < i64Min

/-- After the fix: `c.saturating_sub(1)`. -/
def countNew (c : Int) : Int := max i64Min (c - 1)

namespace Finding

/-- **D-1 (before the fix).** A page tree node with `/Count -9223372036854775808` (a valid
    integer that lopdf parses) made `remove_page_from_tree` panic in a debug build and write
    `/Count 9223372036854775807` in a release build. -/
theorem count_min_overflows : countOldPanics i64Min ∧ countOld i64Min = i64Max := by
  unfold countOldPanics countOld i64Min i64Max
  exact ⟨by decide, by decide⟩

end Finding

/-- **E6.** After the fix the new `/Count` is always a valid `i64`, equals `c - 1` for every
    `c > i64::MIN`, and never jumps up. -/
theorem count_fixed (c : Int) (h0 : i64Min ≤ c) (h1 : c ≤ i64Max) :
    i64Min ≤ countNew c ∧ countNew c ≤ i64Max ∧ (c > i64Min → countNew c = c - 1) ∧ countNew c ≤ c := by
  unfold countNew i64Min i64Max at *
  refine ⟨by omega, by omega, fun _ => by omega, by omega⟩

/-! ## 6. Barcode separation (`barcodes.rs`, `separate_pages`) -/

/-- The page loop: `cur` is the last document (`documents.last_mut()`); a separator page starts
    a new document that holds the page (`keep`) or not. -/
def splitDocs (sp : Nat → Option Bool) : List Nat → List Nat → List (List Nat)
  | [], cur => [cur]
  | i :: is, cur =>
    match sp i with
    | none => splitDocs sp is (cur ++ [i])
    | some keep => cur :: splitDocs sp is (if keep then [i] else [])

def maxSplit : Nat := 500

/-- `separate_pages` up to saving: `retain(non-empty)`, then the cap of AUD-4. -/
def separate (sp : Nat → Option Bool) (pages : List Nat) : Except String (List (List Nat)) :=
  let docs := (splitDocs sp pages []).filter (fun d => !d.isEmpty)
  if docs.length > maxSplit then .error "Barcode separation would create too many documents"
  else .ok docs

theorem splitDocs_flatten (sp : Nat → Option Bool) : ∀ (pages cur : List Nat),
    (splitDocs sp pages cur).flatten = cur ++ pages.filter (fun i => decide (sp i ≠ some false)) := by
  intro pages
  induction pages with
  | nil => intro cur; simp [splitDocs]
  | cons i is ih =>
    intro cur
    simp only [splitDocs]
    split
    · rename_i hs
      rw [ih]; simp [hs]
    · rename_i keep hs
      simp only [List.flatten_cons]
      rw [ih]
      cases keep <;> simp [hs]

theorem flatten_filter_nonempty (l : List (List Nat)) :
    (l.filter (fun d => !d.isEmpty)).flatten = l.flatten := by
  induction l with
  | nil => rfl
  | cons d ds ih =>
    cases d with
    | nil => simp [ih]
    | cons x xs => simp [ih]

/-- **E7.** Barcode separation never loses, duplicates or reorders a page: the documents, read
    one after the other, are exactly the source pages without the separator pages that are not
    kept; no document is empty; and at most 500 documents are produced, otherwise nothing is
    written. -/
theorem separate_spec (sp : Nat → Option Bool) (pages : List Nat) :
    (∀ docs, separate sp pages = .ok docs →
      docs.flatten = pages.filter (fun i => decide (sp i ≠ some false)) ∧
        (∀ d ∈ docs, d ≠ []) ∧ docs.length ≤ 500) ∧
    (∀ e, separate sp pages = .error e →
      ((splitDocs sp pages []).filter (fun d => !d.isEmpty)).length > 500) := by
  unfold separate maxSplit
  simp only
  split
  · rename_i h
    exact ⟨fun _ hd => by simp at hd, fun _ _ => h⟩
  · rename_i h
    refine ⟨fun docs hd => ?_, fun _ he => by simp at he⟩
    simp only [Except.ok.injEq] at hd
    subst hd
    refine ⟨?_, ?_, by omega⟩
    · rw [flatten_filter_nonempty, splitDocs_flatten]; simp
    · intro d hd
      simp only [List.mem_filter] at hd
      intro hnil; subst hnil; simp at hd

/-! ## 7. TIFF → PDF (`convert.rs`) -/

/-- `img2pdf_dpi_from` after `py_round` (`(rx, ry)`); `none` input = (96, 96). -/
def dpiFrom (r : Option (Int × Int)) : Int × Int :=
  match r with
  | none => (96, 96)
  | some (0, 0) | some (1, 1) => (96, 96)
  | some (a, b) => (max a 1, max b 1)

/-- Orientation tag → `/Rotate` (mirrored orientations are corrected in the pixels → 0). -/
def orientRot (o : Nat) : Int :=
  match o with
  | 3 => 180 | 6 => 90 | 8 => 270 | _ => 0

/-- **E8.** The dpi that `pages_to_pdf` divides by is at least 1 for every TIFF (no division by
    zero, no negative page size), and the `/Rotate` written for a frame is always 0, 90, 180 or
    270. -/
theorem convert_safe (r : Option (Int × Int)) (o : Nat) :
    1 ≤ (dpiFrom r).1 ∧ 1 ≤ (dpiFrom r).2 ∧
      (orientRot o = 0 ∨ orientRot o = 90 ∨ orientRot o = 180 ∨ orientRot o = 270) := by
  refine ⟨?_, ?_, ?_⟩
  · unfold dpiFrom; split <;> simp <;> omega
  · unfold dpiFrom; split <;> simp <;> omega
  · unfold orientRot; split <;> simp

/-! ## Axioms -/

#print axioms validate_spec
#print axioms page_specs_exact
#print axioms build_pdfs_error
#print axioms build_pdfs_ok
#print axioms remove_pages_spec
#print axioms rotate_spec
#print axioms Finding.count_min_overflows
#print axioms count_fixed
#print axioms separate_spec
#print axioms convert_safe

end PaperRustProof.Pdfops
