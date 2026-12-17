/-
  pl-docfilter: filters and ordering of the document list.

  Rust modelled (crates/pl-docfilter/src):
  * `sql.rs`       : `Cond` (`and`, `or`, `negate`, `apply_to`)
  * `lib.rs`       : `apply` (only `WHERE … AND …`)
  * `filterset.rs` : `apply_filterset`, `apply_filterset_lenient` (form cleaning, then the
                     filters), `int_lookup`, `in_values`, `duplicates_exists`, the `DtDateCmp` arm
                     of `filter_cond`
  * `pyval.rs`     : `PyInt::range_check`, `digits_with_underscores`
  * `cfquery.rs`   : `Parser::parse_expr` / `parse_expr_list` / `parse_logical` / `parse_atom`
                     (depth and atom limits), `collect_keys`, `doc_link_contains_ids`
  * `ordering.rs`  : `valid_terms`, `sort_key` / `field_expr`, the term loop of `apply_ordering`
  * `dates.rs`     : `year_bounds`

  Modelling assumptions:
  * A SQL condition is a function from a row to a three-valued truth value (`none` = NULL); a row
    is returned by `WHERE` exactly if the value is TRUE. A query is the list of its rows; the
    `EXISTS` subqueries are functions on lists.
  * `PyInt::Big` stands for an integer with at least 39 digits (`digits_to_pyint`), so its
    absolute value is at least 10^38. That `digits_to_pyint` computes the written number is
    taken as given.
  * Strings are lists of characters; `ordering` is modelled after `split(',')`, `py_strip` and
    the split of the leading `-` (a term is a pair name/descending).
  * `start_of_local_day(d)` is the first instant whose local date is `>= d` (its doc comment);
    the time zone arithmetic of chrono is not modelled.
  * A custom field query is a tree of atoms, `not` and `and`/`or`; everything `parse_expr_inner`
    refuses for its shape is one constructor `invalid`. Field lookup, operator and value checks
    of an atom are one predicate `ok`.
  * Not modelled: the SQL text itself, date and JSON parsing, text folding, the candidate set of
    `has_duplicates`, the relative date parser.
-/

namespace PaperRustProof.Docfilter

/-! ## 1. `Cond`: conditions are only AND-ed to the query -/

/-- SQL truth value, `none` = NULL. -/
abbrev Tri := Option Bool

def triAnd : Tri → Tri → Tri
  | some false, _ => some false
  | _, some false => some false
  | some true, some true => some true
  | _, _ => none

def triOr : Tri → Tri → Tri
  | some true, _ => some true
  | _, some true => some true
  | some false, some false => some false
  | _, _ => none

def triNot : Tri → Tri
  | some b => some (!b)
  | none => none

/-- `sql::Cond`. -/
inductive Cond (Row : Type) where
  | tt
  | ff
  | expr (e : Row → Tri)

namespace Cond
variable {Row : Type}

def eval : Cond Row → Row → Tri
  | tt, _ => some true
  | ff, _ => some false
  | expr e, r => e r

/-- `Cond::and`. -/
def and : Cond Row → Cond Row → Cond Row
  | ff, _ => ff
  | tt, ff => ff
  | expr _, ff => ff
  | tt, o => o
  | expr a, tt => expr a
  | expr a, expr b => expr (fun r => triAnd (a r) (b r))

/-- `Cond::or`. -/
def or : Cond Row → Cond Row → Cond Row
  | tt, _ => tt
  | ff, tt => tt
  | expr _, tt => tt
  | ff, o => o
  | expr a, ff => expr a
  | expr a, expr b => expr (fun r => triOr (a r) (b r))

/-- `Cond::negate`. -/
def negate : Cond Row → Cond Row
  | tt => ff
  | ff => tt
  | expr e => expr (fun r => triNot (e r))

end Cond

theorem triAnd_true_left (x : Tri) : triAnd (some true) x = x := by
  cases x with
  | none => rfl
  | some b => cases b <;> rfl

theorem triAnd_true_right (x : Tri) : triAnd x (some true) = x := by
  cases x with
  | none => rfl
  | some b => cases b <;> rfl

theorem triAnd_false_right (x : Tri) : triAnd x (some false) = some false := by
  cases x with
  | none => rfl
  | some b => cases b <;> rfl

theorem triOr_false_left (x : Tri) : triOr (some false) x = x := by
  cases x with
  | none => rfl
  | some b => cases b <;> rfl

theorem triOr_false_right (x : Tri) : triOr x (some false) = x := by
  cases x with
  | none => rfl
  | some b => cases b <;> rfl

theorem triOr_true_right (x : Tri) : triOr x (some true) = some true := by
  cases x with
  | none => rfl
  | some b => cases b <;> rfl

/-- **D1.** The shortcuts of `Cond::and`, `Cond::or` and `Cond::negate` (`True`/`False` are
folded away instead of being sent to the database) never change the SQL result: the folded
condition has, on every row, the three-valued value of `a AND b`, `a OR b`, `NOT a`. -/
theorem cond_algebra_sound {Row : Type} (a b : Cond Row) (r : Row) :
    (a.and b).eval r = triAnd (a.eval r) (b.eval r) ∧
      (a.or b).eval r = triOr (a.eval r) (b.eval r) ∧
      a.negate.eval r = triNot (a.eval r) := by
  refine ⟨?_, ?_, ?_⟩
  · cases a <;> cases b <;>
      simp [Cond.and, Cond.eval, triAnd_true_left, triAnd_true_right, triAnd_false_right] <;> rfl
  · cases a <;> cases b <;>
      simp [Cond.or, Cond.eval, triOr_false_left, triOr_false_right, triOr_true_right] <;> rfl
  · cases a <;> rfl

/-- A row passes `WHERE` exactly if the condition is TRUE. -/
def passes (t : Tri) : Bool := t == some true

/-- `Cond::apply_to`: `True` adds nothing, `False` adds `FALSE`, an expression is AND-ed. -/
def applyTo {Row : Type} (c : Cond Row) (rows : List Row) : List Row :=
  match c with
  | .tt => rows
  | .ff => []
  | .expr e => rows.filter (fun r => passes (e r))

theorem applyTo_eq {Row : Type} (c : Cond Row) (rows : List Row) :
    applyTo c rows = rows.filter (fun r => passes (c.eval r)) := by
  cases c with
  | tt =>
    simp only [applyTo, Cond.eval]
    exact (List.filter_eq_self.mpr (fun _ _ => by simp [passes])).symm
  | ff => simp [applyTo, Cond.eval, passes]
  | expr e => rfl

/-- The filter loop of `apply_filterset` followed by the search condition of `apply`. -/
def applyAll {Row : Type} (cs : List (Cond Row)) (rows : List Row) : List Row :=
  cs.foldl (fun acc c => applyTo c acc) rows

theorem applyAll_mem {Row : Type} (cs : List (Cond Row)) (rows : List Row) (r : Row) :
    r ∈ applyAll cs rows ↔ r ∈ rows ∧ ∀ c ∈ cs, passes (c.eval r) = true := by
  induction cs generalizing rows with
  | nil => simp [applyAll]
  | cons c cs ih =>
    have h : applyAll (c :: cs) rows = applyAll cs (applyTo c rows) := rfl
    rw [h, ih, applyTo_eq]
    simp only [List.mem_filter, List.mem_cons, forall_eq_or_imp]
    constructor
    · intro ⟨⟨h1, h2⟩, h3⟩; exact ⟨h1, h2, h3⟩
    · intro ⟨h1, h2, h3⟩; exact ⟨⟨h1, h2⟩, h3⟩

/-- **D2 (no parameter widens visibility).** Whatever conditions the filter and search
parameters produce, the filtered list is a part of the unfiltered one, and after the visibility
filter of the caller (`vis`, applied by pl-documents) every returned row is a row the caller
may see and that was in the query before. A filter can only remove rows. -/
theorem filters_only_narrow {Row : Type} (cs : List (Cond Row)) (rows : List Row)
    (vis : Row → Bool) (r : Row) (h : r ∈ (applyAll cs rows).filter vis) :
    r ∈ rows ∧ vis r = true ∧ ∀ c ∈ cs, c.eval r = some true := by
  have h' := List.mem_filter.mp h
  have h2 := (applyAll_mem cs rows r).mp h'.1
  refine ⟨h2.1, h'.2, ?_⟩
  intro c hc
  have := h2.2 c hc
  simpa [passes] using this

/-- A negated condition never returns a row the condition itself returns (NULL stays out on both
sides). -/
theorem negate_excludes {Row : Type} (c : Cond Row) (r : Row)
    (h : passes (c.negate.eval r) = true) : passes (c.eval r) = false := by
  rw [(cond_algebra_sound c c r).2.2] at h
  cases hc : c.eval r with
  | none => simp [passes]
  | some b => cases b <;> simp_all [passes, triNot]

/-! ## 2. The form: strict (list endpoint) and lenient (bulk selection) -/

theorem all_congr_mem {α : Type} (l : List α) (f g : α → Bool) (h : ∀ a ∈ l, f a = g a) :
    l.all f = l.all g := by
  induction l with
  | nil => rfl
  | cons a l ih =>
    simp only [List.all_cons]
    rw [h a (List.mem_cons_self ..), ih (fun x hx => h x (List.mem_cons_of_mem _ hx))]

theorem filterMap_congr_mem {α β : Type} (l : List α) (f g : α → Option β)
    (h : ∀ a ∈ l, f a = g a) : l.filterMap f = l.filterMap g := by
  induction l with
  | nil => rfl
  | cons a l ih =>
    simp only [List.filterMap_cons]
    rw [h a (List.mem_cons_self ..), ih (fun x hx => h x (List.mem_cons_of_mem _ hx))]

section Form
variable {Row Spec Cleaned : Type}

/-- The two loops of `apply_filterset`: clean every filter; any error → HTTP 400 and no filter
at all; otherwise the conditions of the cleaned values (`Skip` = `none`). -/
def applyStrict (clean : Spec → Option String → Option (Option Cleaned))
    (cond : Spec → Cleaned → Cond Row) (defs : List (String × Spec))
    (params : String → Option String) (rows : List Row) : Option (List Row) :=
  if defs.all (fun d => (clean d.2 (params d.1)).isSome) then
    some (applyAll (defs.filterMap (fun d =>
      match clean d.2 (params d.1) with
      | some (some v) => some (cond d.2 v)
      | _ => none)) rows)
  else none

/-- `apply_filterset_lenient`: a filter whose value does not clean is dropped. -/
def applyLenient (clean : Spec → Option String → Option (Option Cleaned))
    (cond : Spec → Cleaned → Cond Row) (defs : List (String × Spec))
    (params : String → Option String) (rows : List Row) : List Row :=
  applyAll (defs.filterMap (fun d =>
    match clean d.2 (params d.1) with
    | some (some v) => some (cond d.2 v)
    | _ => none)) rows

/-- **D3.** Only the parameters named in the filter table are read: two requests that agree on
those names give the same result, whatever else they carry. And both variants only narrow:
every row of the result was in the query. -/
theorem unknown_parameters_have_no_effect
    (clean : Spec → Option String → Option (Option Cleaned)) (cond : Spec → Cleaned → Cond Row)
    (defs : List (String × Spec)) (p q : String → Option String) (rows : List Row)
    (hagree : ∀ d ∈ defs, p d.1 = q d.1) :
    applyStrict clean cond defs p rows = applyStrict clean cond defs q rows ∧
      applyLenient clean cond defs p rows = applyLenient clean cond defs q rows ∧
      (∀ r ∈ applyLenient clean cond defs p rows, r ∈ rows) ∧
      (∀ out, applyStrict clean cond defs p rows = some out → ∀ r ∈ out, r ∈ rows) := by
  have hall : defs.all (fun d => (clean d.2 (p d.1)).isSome) =
      defs.all (fun d => (clean d.2 (q d.1)).isSome) := by
    apply all_congr_mem
    intro d hd; rw [hagree d hd]
  have hmap : defs.filterMap (fun d =>
        match clean d.2 (p d.1) with
        | some (some v) => some (cond d.2 v)
        | _ => none) =
      defs.filterMap (fun d =>
        match clean d.2 (q d.1) with
        | some (some v) => some (cond d.2 v)
        | _ => none) := by
    apply filterMap_congr_mem
    intro d hd; rw [hagree d hd]
  refine ⟨?_, ?_, ?_, ?_⟩
  · unfold applyStrict; rw [hall, hmap]
  · unfold applyLenient; rw [hmap]
  · intro r hr; exact ((applyAll_mem _ rows r).mp hr).1
  · intro out hout r hr
    unfold applyStrict at hout
    split at hout
    · cases hout; exact ((applyAll_mem _ rows r).mp hr).1
    · cases hout

/-- **D4.** The strict form applies a filter only when every value cleaned (one bad value means
400 and nothing is filtered); when it does, strict and lenient agree. -/
theorem strict_all_or_nothing
    (clean : Spec → Option String → Option (Option Cleaned)) (cond : Spec → Cleaned → Cond Row)
    (defs : List (String × Spec)) (p : String → Option String) (rows : List Row) :
    (∀ out, applyStrict clean cond defs p rows = some out →
        (∀ d ∈ defs, clean d.2 (p d.1) ≠ none) ∧ out = applyLenient clean cond defs p rows) ∧
      ((∃ d ∈ defs, clean d.2 (p d.1) = none) → applyStrict clean cond defs p rows = none) := by
  constructor
  · intro out h
    unfold applyStrict at h
    split at h
    · rename_i hall
      cases h
      refine ⟨?_, rfl⟩
      intro d hd hnone
      have := List.all_eq_true.mp hall d hd
      simp [hnone] at this
    · cases h
  · intro ⟨d, hd, hnone⟩
    unfold applyStrict
    split
    · rename_i hall
      have := List.all_eq_true.mp hall d hd
      simp [hnone] at this
    · rfl

end Form

/-! ## 3. Integer lookups (`PyInt::range_check`, `int_lookup`, `in_values`) -/

/-- `pyval::PyInt`. -/
inductive PyInt where
  | small (v : Int)
  | big (negative : Bool)

/-- The integer a `PyInt` stands for: `Big` is any number of 39 or more digits with that sign. -/
def PyInt.denotes : PyInt → Int → Prop
  | .small v, x => x = v
  | .big true, x => x ≤ -100000000000000000000000000000000000000
  | .big false, x => x ≥ 100000000000000000000000000000000000000

inductive RangeCheck where
  | inRange (x : Int)
  | underflow
  | overflow

/-- `PyInt::range_check`. -/
def rangeCheck (v : PyInt) (min max : Int) : RangeCheck :=
  match v with
  | .small v => if v < min then .underflow else if v > max then .overflow else .inRange v
  | .big true => .underflow
  | .big false => .overflow

inductive Cmp where
  | exact | gt | gte | lt | lte

/-- `column <op> x` on a non-NULL column value. -/
def cmpHolds : Cmp → Int → Int → Bool
  | .exact, c, x => decide (c = x)
  | .gt, c, x => decide (c > x)
  | .gte, c, x => decide (c ≥ x)
  | .lt, c, x => decide (c < x)
  | .lte, c, x => decide (c ≤ x)

/-- `int_lookup` (and `int_compare` of `cfquery.rs`, the same table). The row is the value of the
column. -/
def intLookup (op : Cmp) (v : PyInt) (min max : Int) : Cond Int :=
  match rangeCheck v min max with
  | .inRange x => .expr (fun c => some (cmpHolds op c x))
  | .underflow =>
    match op with
    | .exact => .ff
    | .gt => .tt
    | .gte => .tt
    | .lt => .ff
    | .lte => .ff
  | .overflow =>
    match op with
    | .exact => .ff
    | .gt => .ff
    | .gte => .ff
    | .lt => .tt
    | .lte => .tt

/-- **D5.** A number filter (`id`, `archive_serial_number__gt`, `owner__id`, …) answers the
comparison with the number the client wrote, for every number however large: the value is never
wrapped or clamped into the column range. For a column value `c` inside the column range
`[min, max]` (a 32-bit range) the condition is TRUE exactly if `c <op> x` holds for the written
integer `x`. -/
theorem int_lookup_exact (op : Cmp) (v : PyInt) (x min max c : Int) (hden : v.denotes x)
    (hmin : -9223372036854775808 ≤ min) (hmax : max ≤ 9223372036854775807)
    (hc : min ≤ c ∧ c ≤ max) :
    (intLookup op v min max).eval c = some (cmpHolds op c x) := by
  cases v with
  | small w =>
    simp only [PyInt.denotes] at hden
    subst hden
    unfold intLookup rangeCheck
    by_cases h1 : x < min
    · simp only [h1, ite_true]
      cases op <;> simp [Cond.eval, cmpHolds] <;> omega
    · by_cases h2 : x > max
      · simp only [h1, h2, ite_true, ite_false]
        cases op <;> simp [Cond.eval, cmpHolds] <;> omega
      · simp only [h1, h2, ite_false]
        rfl
  | big neg =>
    cases neg with
    | true =>
      simp only [PyInt.denotes] at hden
      unfold intLookup rangeCheck
      cases op <;> simp [Cond.eval, cmpHolds] <;> omega
    | false =>
      simp only [PyInt.denotes] at hden
      unfold intLookup rangeCheck
      cases op <;> simp [Cond.eval, cmpHolds] <;> omega

/-- `in_values`: the entries of an `__in` list that fit into the column range. -/
def inValues (list : List (Option PyInt)) (min max : Int) : List Int :=
  list.filterMap (fun o =>
    match o with
    | none => none
    | some v =>
      match rangeCheck v min max with
      | .inRange x => some x
      | _ => none)

/-- **D6.** The values an `__in` filter compares with are exactly the written numbers that lie
in the column range; an empty entry or a number outside the range is dropped, never changed
into another number. -/
theorem in_values_exact (list : List (Option PyInt)) (min max x : Int) :
    x ∈ inValues list min max ↔ some (PyInt.small x) ∈ list ∧ min ≤ x ∧ x ≤ max := by
  unfold inValues
  rw [List.mem_filterMap]
  constructor
  · intro ⟨o, ho, h⟩
    cases o with
    | none => simp at h
    | some v =>
      cases v with
      | small w =>
        simp only [rangeCheck] at h
        by_cases h1 : w < min
        · simp [h1] at h
        · by_cases h2 : w > max
          · simp [h1, h2] at h
          · simp only [h1, h2, ite_false, Option.some.injEq] at h
            subst h
            exact ⟨ho, by omega, by omega⟩
      | big neg => cases neg <;> simp [rangeCheck] at h
  · intro ⟨hmem, h1, h2⟩
    refine ⟨some (PyInt.small x), hmem, ?_⟩
    have h1' : ¬ x < min := by omega
    have h2' : ¬ x > max := by omega
    simp [rangeCheck, h1', h2']

/-! ## 4. `digits_with_underscores` (Python `int()` digit rules) -/

/-- The loop of `digits_with_underscores`; `prev` = the previous character was a digit. -/
def dwu : List Char → Bool → Option (List Char)
  | [], prev => if prev then some [] else none
  | c :: cs, prev =>
    if c.isDigit then (dwu cs true).map (c :: ·)
    else if c == '_' && prev then dwu cs false
    else none

/-- `digits_with_underscores`. -/
def digitsWithUnderscores (s : List Char) : Option (List Char) :=
  if s.isEmpty then none else dwu s false

theorem digit_ne_underscore (c : Char) (h : c.isDigit = true) : (c == '_') = false := by
  by_cases hc : c = '_'
  · subst hc; exact absurd h (by decide)
  · simpa using hc

theorem dwu_spec (s : List Char) : ∀ (prev : Bool) (out : List Char), dwu s prev = some out →
    out = s.filter (fun c => !(c == '_')) ∧ (∀ c ∈ out, c.isDigit = true) ∧
      (prev = false → out ≠ []) := by
  induction s with
  | nil =>
    intro prev out h
    cases prev with
    | true => simp [dwu] at h; subst h; simp
    | false => simp [dwu] at h
  | cons c cs ih =>
    intro prev out h
    unfold dwu at h
    by_cases hd : c.isDigit = true
    · simp only [hd, ite_true] at h
      cases hr : dwu cs true with
      | none => simp [hr] at h
      | some o =>
        simp only [hr, Option.map_some, Option.some.injEq] at h
        subst h
        obtain ⟨h1, h2, _⟩ := ih true o hr
        refine ⟨?_, ?_, ?_⟩
        · simp [List.filter, digit_ne_underscore c hd, ← h1]
        · intro x hx
          cases hx with
          | head => exact hd
          | tail _ hx => exact h2 x hx
        · intro _; simp
    · simp only [hd] at h
      by_cases hu : (c == '_' && prev) = true
      · simp only [hu, ite_true] at h
        obtain ⟨h1, h2, _⟩ := ih false out h
        have hcu : (c == '_') = true := by
          cases hx : (c == '_') with
          | true => rfl
          | false => simp [hx] at hu
        have hprev : prev = true := by
          cases prev with
          | true => rfl
          | false => simp at hu
        refine ⟨?_, h2, ?_⟩
        · simp [List.filter, hcu, ← h1]
        · intro hp; rw [hp] at hprev; cases hprev
      · simp [hu] at h

theorem dwu_digits (s : List Char) (hs : ∀ c ∈ s, c.isDigit = true) : dwu s true = some s := by
  induction s with
  | nil => rfl
  | cons c cs ih =>
    have hc := hs c (List.mem_cons_self ..)
    have := ih (fun x hx => hs x (List.mem_cons_of_mem _ hx))
    simp [dwu, hc, this]

theorem dwu_trailing_underscore (s : List Char) : ∀ prev, dwu (s ++ ['_']) prev = none := by
  induction s with
  | nil =>
    intro prev
    cases prev <;> simp [dwu] <;> decide
  | cons c cs ih =>
    intro prev
    simp only [List.cons_append, dwu]
    by_cases hd : c.isDigit = true
    · simp [hd, ih]
    · by_cases hu : (c == '_' && prev) = true
      · simp [hd, hu, ih]
      · simp [hd, hu]

/-- **D7.** What the digit parser of `py_int` accepts: the result is the input without its
underscores, is not empty and consists of ASCII digits only (so a sign, a blank, a letter or a
second sign inside is refused); plain digits come back unchanged; a leading, a trailing and a
doubled underscore are refused, as in Python. -/
theorem digits_with_underscores_spec (s : List Char) :
    (∀ out, digitsWithUnderscores s = some out →
        out = s.filter (fun c => !(c == '_')) ∧ out ≠ [] ∧ ∀ c ∈ out, c.isDigit = true) ∧
      (s ≠ [] → (∀ c ∈ s, c.isDigit = true) → digitsWithUnderscores s = some s) ∧
      digitsWithUnderscores ('_' :: s) = none ∧
      digitsWithUnderscores (s ++ ['_']) = none ∧
      (∀ t, digitsWithUnderscores (s ++ '_' :: '_' :: t) = none) := by
  refine ⟨?_, ?_, ?_, ?_, ?_⟩
  · intro out h
    unfold digitsWithUnderscores at h
    split at h
    · cases h
    · obtain ⟨h1, h2, h3⟩ := dwu_spec s false out h
      exact ⟨h1, h3 rfl, h2⟩
  · intro hne hs
    cases s with
    | nil => exact absurd rfl hne
    | cons c cs =>
      have hc := hs c (List.mem_cons_self ..)
      have := dwu_digits cs (fun x hx => hs x (List.mem_cons_of_mem _ hx))
      simp [digitsWithUnderscores, dwu, hc, this]
  · have : ('_' : Char).isDigit = false := by decide
    simp [digitsWithUnderscores, dwu, this]
  · unfold digitsWithUnderscores
    split
    · rfl
    · exact dwu_trailing_underscore s false
  · intro t
    have key : ∀ (u : List Char) (prev : Bool), dwu (u ++ '_' :: '_' :: t) prev = none := by
      intro u
      induction u with
      | nil =>
        intro prev
        have h0 : ('_' : Char).isDigit = false := by decide
        cases prev <;> simp [dwu, h0]
      | cons c cs ih =>
        intro prev
        simp only [List.cons_append, dwu]
        by_cases hd : c.isDigit = true
        · simp [hd, ih]
        · by_cases hu : (c == '_' && prev) = true
          · simp [hd, hu, ih]
          · simp [hd, hu]
    unfold digitsWithUnderscores
    split
    · rfl
    · exact key s false

/-! ## 5. `has_duplicates` never shows a hidden duplicate -/

structure Doc where
  id : Int
  /-- `root_document_id IS NULL` -/
  isRoot : Bool
  checksum : String
  /-- `archive_checksum` (NULL = `none`) -/
  archive : Option String

/-- `NULLIF(archive_checksum, '')`. -/
def nonemptyArchive (d : Doc) : Option String := d.archive.filter (fun a => a != "")

/-- SQL `a = b` on nullable values, as a `WHERE` test. -/
def eqNull (a b : Option String) : Bool :=
  match a, b with
  | some x, some y => x == y
  | _, _ => false

/-- The checksum disjunction of `duplicates_exists`. -/
def sharesChecksum (dup d : Doc) : Bool :=
  dup.checksum == d.checksum || eqNull (some dup.checksum) (nonemptyArchive d) ||
    eqNull dup.archive (some d.checksum) || eqNull dup.archive (nonemptyArchive d)

/-- `duplicates_exists`: `EXISTS (… dup …)`; the permission subquery is left out only for an
unrestricted caller. -/
def duplicatesExists (unrestricted : Bool) (visible : Int → Bool) (docs : List Doc) (d : Doc) : Bool :=
  docs.any (fun dup =>
    dup.isRoot && dup.id != d.id && (unrestricted || visible dup.id) && sharesChecksum dup d)

/-- **D8.** For a restricted caller `has_duplicates` says "yes" only because of a duplicate the
caller may see, and its answer does not depend on documents the caller may not see: two
databases with the same visible documents give the same answer. A hidden document can be neither
confirmed nor denied through this filter. -/
theorem has_duplicates_sees_only_visible (visible : Int → Bool) (docs docs' : List Doc) (d : Doc) :
    (duplicatesExists false visible docs d = true →
        ∃ dup ∈ docs, visible dup.id = true ∧ dup.id ≠ d.id ∧ dup.isRoot = true ∧
          sharesChecksum dup d = true) ∧
      (docs.filter (fun x => visible x.id) = docs'.filter (fun x => visible x.id) →
        duplicatesExists false visible docs d = duplicatesExists false visible docs' d) := by
  have hfilter : ∀ l : List Doc,
      duplicatesExists false visible l d =
        duplicatesExists false visible (l.filter (fun x => visible x.id)) d := by
    intro l
    induction l with
    | nil => rfl
    | cons a l ih =>
      unfold duplicatesExists at ih ⊢
      by_cases hv : visible a.id = true
      · simp only [List.filter, hv, List.any_cons, ih]
      · have hv' : visible a.id = false := by simpa using hv
        simp only [List.filter, hv', List.any_cons, ih]
        simp
  constructor
  · intro h
    unfold duplicatesExists at h
    obtain ⟨dup, hmem, hp⟩ := List.any_eq_true.mp h
    simp only [Bool.false_or, Bool.and_eq_true, bne_iff_ne, ne_eq] at hp
    exact ⟨dup, hmem, hp.1.2, hp.1.1.2, hp.1.1.1, hp.2⟩
  · intro h
    rw [hfilter docs, hfilter docs', h]

/-! ## 6. Document link `contains`: a hidden document is like a missing one -/

/-- One round of the intersection: the first set, or the previous one cut down. -/
def interStep (acc : Option (List Int)) (vals : List Int) : List Int :=
  match acc with
  | none => vals
  | some prev => prev.filter (fun x => decide (x ∈ vals))

/-- The intersection loop of `doc_link_contains_ids` (`acc`, early `None` on an empty set). -/
def intersectAll : Option (List Int) → List (Int × List Int) → Option (List Int)
  | acc, [] =>
    match acc with
    | none => none
    | some l => if l.isEmpty then none else some l
  | acc, (_, vals) :: rest =>
    if (interStep acc vals).isEmpty then none else intersectAll (some (interStep acc vals)) rest

/-- `doc_link_contains_ids` for one field: `links` are the rows (document id, linked ids) of that
field; `vis` is the caller's visibility (`None` for an unrestricted context). -/
def docLinkContains (vis : Option (Int → Bool)) (links : List (Int × List Int))
    (wanted : List Int) : Option (List Int) :=
  let rows := links.filter (fun l =>
    decide (l.1 ∈ wanted) &&
      (match vis with
       | none => true
       | some v => v l.1))
  if wanted.any (fun w => !(rows.any (fun l => l.1 == w))) then none
  else intersectAll none rows

theorem intersectAll_sound : ∀ (ls : List (Int × List Int)) (acc : Option (List Int))
    (ids : List Int), intersectAll acc ls = some ids →
    ids ≠ [] ∧ (∀ x ∈ ids, ∀ l ∈ ls, x ∈ l.2) ∧ (∀ prev, acc = some prev → ∀ x ∈ ids, x ∈ prev) := by
  intro ls
  induction ls with
  | nil =>
    intro acc ids h
    cases acc with
    | none => simp [intersectAll] at h
    | some l =>
      simp only [intersectAll] at h
      split at h
      · cases h
      · rename_i hne
        simp only [Option.some.injEq] at h
        subst h
        refine ⟨?_, ?_, ?_⟩
        · intro he; rw [he] at hne; simp at hne
        · intro x _ l hl; cases hl
        · intro prev hp x hx
          simp only [Option.some.injEq] at hp
          rw [← hp]; exact hx
  | cons l rest ih =>
    intro acc ids h
    obtain ⟨d, vals⟩ := l
    by_cases he : (interStep acc vals).isEmpty = true
    · simp [intersectAll, he] at h
    · simp only [intersectAll, he] at h
      obtain ⟨hne, hall, hprev⟩ := ih _ ids h
      refine ⟨hne, ?_, ?_⟩
      · intro x hx l hl
        cases hl with
        | head =>
          have := hprev _ rfl x hx
          cases acc with
          | none => exact this
          | some prev =>
            have h2 := (List.mem_filter.mp this).2
            simpa using h2
        | tail _ hl => exact hall x hx l hl
      · intro prev hp x hx
        subst hp
        have := hprev _ rfl x hx
        exact (List.mem_filter.mp this).1

/-- **D9.** `[field, "contains", [ids…]]` with a caller: if one of the ids is a document the
caller may not see, the atom matches nothing, exactly as for an id that does not exist; so the
filter cannot confirm a link of a hidden document. And when it matches, every returned document
id is linked from every wanted document, each of which the caller may see. -/
theorem doc_link_contains_respects_visibility (v : Int → Bool) (links : List (Int × List Int))
    (wanted : List Int) :
    ((∃ w ∈ wanted, v w = false) → docLinkContains (some v) links wanted = none) ∧
      (∀ ids, docLinkContains (some v) links wanted = some ids →
        ids ≠ [] ∧ (∀ w ∈ wanted, v w = true ∧ ∃ l ∈ links, l.1 = w) ∧
          ∀ x ∈ ids, ∀ l ∈ links, l.1 ∈ wanted → v l.1 = true → x ∈ l.2) := by
  constructor
  · intro ⟨w, hw, hv⟩
    unfold docLinkContains
    have : (wanted.any (fun w => !((links.filter (fun l => decide (l.1 ∈ wanted) && v l.1)).any
        (fun l => l.1 == w)))) = true := by
      apply List.any_eq_true.mpr
      refine ⟨w, hw, ?_⟩
      simp only [Bool.not_eq_true']
      apply Bool.eq_false_iff.mpr
      intro hany
      obtain ⟨l, hl, heq⟩ := List.any_eq_true.mp hany
      have hl2 := (List.mem_filter.mp hl).2
      have heq' : l.1 = w := by simpa using heq
      rw [heq'] at hl2
      simp [hv] at hl2
    simp only [this, ite_true]
  · intro ids h
    unfold docLinkContains at h
    simp only at h
    split at h
    · cases h
    · rename_i hno
      obtain ⟨hne, hall, _⟩ := intersectAll_sound _ none ids h
      refine ⟨hne, ?_, ?_⟩
      · intro w hw
        have hw' : (links.filter (fun l => decide (l.1 ∈ wanted) && v l.1)).any
            (fun l => l.1 == w) = true := by
          cases hx : (links.filter (fun l => decide (l.1 ∈ wanted) && v l.1)).any
              (fun l => l.1 == w) with
          | true => rfl
          | false =>
            exfalso
            apply hno
            apply List.any_eq_true.mpr
            exact ⟨w, hw, by simp [hx]⟩
        obtain ⟨l, hl, heq⟩ := List.any_eq_true.mp hw'
        have heq' : l.1 = w := by simpa using heq
        have hl' := List.mem_filter.mp hl
        have hvis : v l.1 = true := by
          have := hl'.2
          simp only [Bool.and_eq_true] at this
          exact this.2
        exact ⟨by rw [← heq']; exact hvis, l, hl'.1, heq'⟩
      · intro x hx l hl hw hv
        apply hall x hx l
        apply List.mem_filter.mpr
        exact ⟨hl, by simp [hw, hv]⟩

/-! ## 7. Custom field query: nesting and atom limits, and the prefetch of the field keys -/

def maxDepth : Nat := 10
def maxAtoms : Nat := 20

mutual
  inductive Expr where
    /-- a three-element list `[key, op, value]` -/
    | atom (key : Nat)
    /-- `["not", e]` -/
    | not (e : Expr)
    /-- `["and" | "or", [e, …]]` -/
    | junction (isAnd : Bool) (es : ExprList)
    /-- any other shape -/
    | invalid
  inductive ExprList where
    | nil
    | cons (e : Expr) (es : ExprList)
end

mutual
  /-- `Parser::parse_expr` with `parse_expr_inner`, `parse_logical`, `parse_atom`: `depth` and
  `atoms` are the counters before the call; the result is the atom counter after it, `none` =
  validation error. `ok key` = the atom's field exists and its operator and value are valid. -/
  def parse (ok : Nat → Bool) (depth atoms : Nat) : Expr → Option Nat
    | .atom k =>
      if depth + 1 > maxDepth then none
      else if atoms + 1 > maxAtoms then none
      else if ok k then some (atoms + 1) else none
    | .not e => if depth + 1 > maxDepth then none else parse ok (depth + 1) atoms e
    | .junction _ es =>
      if depth + 1 > maxDepth then none
      else
        match es with
        | .nil => none
        | .cons e rest =>
          match parse ok (depth + 1) atoms e with
          | none => none
          | some a => parseList ok (depth + 1) a rest
    | .invalid => none
  /-- The loop of `parse_expr_list`. -/
  def parseList (ok : Nat → Bool) (depth atoms : Nat) : ExprList → Option Nat
    | .nil => some atoms
    | .cons e es =>
      match parse ok depth atoms e with
      | none => none
      | some a => parseList ok depth a es
end

mutual
  /-- `collect_keys(expr, depth, atoms, keys)`: returns the atom counter and the keys collected. -/
  def collect (depth atoms : Nat) (keys : List Nat) : Expr → Nat × List Nat
    | .atom k => if depth > maxDepth ∨ atoms > maxAtoms then (atoms, keys) else (atoms + 1, keys ++ [k])
    | .not e => if depth > maxDepth ∨ atoms > maxAtoms then (atoms, keys) else collect (depth + 1) atoms keys e
    | .junction _ es =>
      if depth > maxDepth ∨ atoms > maxAtoms then (atoms, keys) else collectList (depth + 1) atoms keys es
    | .invalid => (atoms, keys)
  def collectList (depth atoms : Nat) (keys : List Nat) : ExprList → Nat × List Nat
    | .nil => (atoms, keys)
    | .cons e es =>
      let r := collect depth atoms keys e
      collectList depth r.1 r.2 es
end

mutual
  /-- All atom keys of an expression, in parser order. -/
  def keysOf : Expr → List Nat
    | .atom k => [k]
    | .not e => keysOf e
    | .junction _ es => keysOfList es
    | .invalid => []
  def keysOfList : ExprList → List Nat
    | .nil => []
    | .cons e es => keysOf e ++ keysOfList es
end

mutual
  /-- Nesting depth as `Parser::depth` counts it. -/
  def depthOf : Expr → Nat
    | .atom _ => 1
    | .not e => depthOf e + 1
    | .junction _ es => depthOfList es + 1
    | .invalid => 1
  def depthOfList : ExprList → Nat
    | .nil => 0
    | .cons e es => max (depthOf e) (depthOfList es)
end

mutual
  theorem parse_spec (ok : Nat → Bool) : ∀ (e : Expr) (d a a' : Nat), parse ok d a e = some a' →
      a < a' ∧ a' ≤ maxAtoms ∧ a' = a + (keysOf e).length ∧ d + depthOf e ≤ maxDepth ∧
        (∀ k ∈ keysOf e, ok k = true) ∧
        ∀ ks, collect (d + 1) a ks e = (a', ks ++ keysOf e)
    | .atom k, d, a, a', h => by
      unfold parse at h
      by_cases h1 : d + 1 > maxDepth
      · simp [h1] at h
      · by_cases h2 : a + 1 > maxAtoms
        · simp [h1, h2] at h
        · by_cases h3 : ok k = true
          · simp only [h1, h2, h3, ite_true, ite_false, Option.some.injEq] at h
            subst h
            have hg : ¬ (d + 1 > maxDepth ∨ a > maxAtoms) := by omega
            refine ⟨by omega, by omega, by simp [keysOf], by simp [depthOf]; omega, ?_, ?_⟩
            · intro x hx; simp [keysOf] at hx; subst hx; exact h3
            · intro ks; simp [collect, hg, keysOf]
          · simp [h1, h2, h3] at h
    | .not e, d, a, a', h => by
      unfold parse at h
      by_cases h1 : d + 1 > maxDepth
      · simp [h1] at h
      · simp only [h1, ite_false] at h
        obtain ⟨p1, p2, p3, p4, p5, p6⟩ := parse_spec ok e (d + 1) a a' h
        have hg : ¬ (d + 1 > maxDepth ∨ a > maxAtoms) := by omega
        refine ⟨p1, p2, by simpa [keysOf] using p3, by simp [depthOf]; omega, by simpa [keysOf] using p5, ?_⟩
        intro ks; simp [collect, hg, keysOf, p6]
    | .junction _ es, d, a, a', h => by
      unfold parse at h
      by_cases h1 : d + 1 > maxDepth
      · simp [h1] at h
      · simp only [h1, ite_false] at h
        cases es with
        | nil => simp at h
        | cons e rest =>
          simp only at h
          cases hp : parse ok (d + 1) a e with
          | none => simp [hp] at h
          | some a1 =>
            simp only [hp] at h
            obtain ⟨p1, p2, p3, p4, p5, p6⟩ := parse_spec ok e (d + 1) a a1 hp
            obtain ⟨q1, q2, q3, q4, q5, q6⟩ := parseList_spec ok rest (d + 1) a1 a' h
            have hg : ¬ (d + 1 > maxDepth ∨ a > maxAtoms) := by omega
            have hbound : a' ≤ maxAtoms := by
              cases rest with
              | nil =>
                simp only [parseList, Option.some.injEq] at h
                omega
              | cons e2 r2 => exact q2 (by intro hc; cases hc)
            refine ⟨by omega, hbound, ?_, ?_, ?_, ?_⟩
            · simp [keysOf, keysOfList]; omega
            · simp only [depthOf, depthOfList]; omega
            · intro k hk
              simp only [keysOf, keysOfList, List.mem_append] at hk
              cases hk with
              | inl hk => exact p5 k hk
              | inr hk => exact q5 k hk
            · intro ks
              simp [collect, hg, collectList, keysOf, keysOfList, p6, q6, List.append_assoc]
    | .invalid, d, a, a', h => by simp [parse] at h
  theorem parseList_spec (ok : Nat → Bool) : ∀ (es : ExprList) (d a a' : Nat),
      parseList ok d a es = some a' →
      a ≤ a' ∧ (es ≠ ExprList.nil → a' ≤ maxAtoms) ∧ a' = a + (keysOfList es).length ∧
        (depthOfList es = 0 ∨ d + depthOfList es ≤ maxDepth) ∧
        (∀ k ∈ keysOfList es, ok k = true) ∧
        ∀ ks, collectList (d + 1) a ks es = (a', ks ++ keysOfList es)
    | .nil, d, a, a', h => by
      simp only [parseList, Option.some.injEq] at h
      subst h
      refine ⟨by omega, by intro hc; exact absurd rfl hc, by simp [keysOfList], Or.inl (by simp [depthOfList]), ?_, ?_⟩
      · intro k hk; simp [keysOfList] at hk
      · intro ks; simp [collectList, keysOfList]
    | .cons e rest, d, a, a', h => by
      unfold parseList at h
      cases hp : parse ok d a e with
      | none => simp [hp] at h
      | some a1 =>
        simp only [hp] at h
        obtain ⟨p1, p2, p3, p4, p5, p6⟩ := parse_spec ok e d a a1 hp
        obtain ⟨q1, q2, q3, q4, q5, q6⟩ := parseList_spec ok rest d a1 a' h
        have hbound : a' ≤ maxAtoms := by
          cases rest with
          | nil =>
            simp only [parseList, Option.some.injEq] at h
            omega
          | cons e2 r2 => exact q2 (by intro hc; cases hc)
        refine ⟨by omega, fun _ => hbound, ?_, ?_, ?_, ?_⟩
        · simp [keysOfList]; omega
        · right
          simp only [depthOfList]
          omega
        · intro k hk
          simp only [keysOfList, List.mem_append] at hk
          cases hk with
          | inl hk => exact p5 k hk
          | inr hk => exact q5 k hk
        · intro ks
          simp [collectList, keysOfList, p6, q6, List.append_assoc]
end

/-- **D10.** A custom field query that parses has at most 20 atoms and nesting depth at most 10
(anything larger is a validation error, however it is nested), every one of its atoms passed the
field/operator/value check, and the keys fetched in advance by `collect_keys` are exactly the keys
of its atoms: the parser never meets a field that was not looked up, and the two walks count the
same atoms. -/
theorem custom_field_query_limits (ok : Nat → Bool) (e : Expr) (n : Nat)
    (h : parse ok 0 0 e = some n) :
    n = (keysOf e).length ∧ 1 ≤ n ∧ n ≤ 20 ∧ depthOf e ≤ 10 ∧ (∀ k ∈ keysOf e, ok k = true) ∧
      collect 1 0 [] e = (n, keysOf e) := by
  obtain ⟨p1, p2, p3, p4, p5, p6⟩ := parse_spec ok e 0 0 n h
  have h6 := p6 []
  simp only [List.nil_append] at h6
  simp only [maxAtoms, maxDepth] at p2 p4
  exact ⟨by omega, by omega, p2, by omega, p5, h6⟩

/-! ## 8. Ordering -/

/-- `DocumentViewSet.ordering_fields`. -/
def orderingFields : List String :=
  ["id", "title", "correspondent__name", "document_type__name", "storage_path__name", "created",
   "modified", "added", "archive_serial_number", "num_notes", "owner", "page_count", "custom_field_"]

inductive SortKey where
  | id | title | created | modified | added | asn | pageCount | owner
  | correspondentName | documentTypeName | storagePathName | numNotes
deriving DecidableEq

/-- `sort_key` (and the names `field_expr` knows; the two tables are the same). -/
def sortKey (name : String) : Option SortKey :=
  if name = "id" then some .id
  else if name = "title" then some .title
  else if name = "created" then some .created
  else if name = "modified" then some .modified
  else if name = "added" then some .added
  else if name = "archive_serial_number" then some .asn
  else if name = "page_count" then some .pageCount
  else if name = "owner" then some .owner
  else if name = "correspondent__name" then some .correspondentName
  else if name = "document_type__name" then some .documentTypeName
  else if name = "storage_path__name" then some .storagePathName
  else if name = "num_notes" then some .numNotes
  else none

inductive Join where
  | correspondent | documentType | storagePath | notes
deriving DecidableEq

/-- The LEFT JOIN a sort expression needs (`field_expr`). -/
def joinOf : SortKey → Option Join
  | .correspondentName => some .correspondent
  | .documentTypeName => some .documentType
  | .storagePathName => some .storagePath
  | .numNotes => some .notes
  | _ => none

/-- `valid_terms`: a term is (name, descending) after `split(',')`, `py_strip` and the `-`. -/
def validTerms (terms : List (String × Bool)) : List (String × Bool) :=
  terms.filter (fun t => decide (t.1 ∈ orderingFields))

/-- The term loop of `apply_ordering` (`joined` = aliases already joined): `none` = the
`FieldError` 500 arm. -/
def orderLoop : List (String × Bool) → List Join → Option (List (SortKey × Bool) × List Join)
  | [], joined => some ([], joined)
  | (name, desc) :: rest, joined =>
    match sortKey name with
    | none => none
    | some k =>
      let joined' :=
        match joinOf k with
        | some j => if j ∈ joined then joined else joined ++ [j]
        | none => joined
      match orderLoop rest joined' with
      | none => none
      | some (ks, js) => some ((k, desc) :: ks, js)

/-- The default of `get_queryset`: `-created, -id`. -/
def defaultOrder : List (SortKey × Bool) := [(.created, true), (.id, true)]

/-- `apply_ordering` when the parameter does not contain `custom_field_`. -/
def applyOrdering (terms : List (String × Bool)) : Option (List (SortKey × Bool) × List Join) :=
  let vt := validTerms terms
  if vt.isEmpty then some (defaultOrder, []) else orderLoop vt []

theorem sortKey_of_whitelisted (name : String) (h : name ∈ orderingFields)
    (hcf : name ≠ "custom_field_") : ∃ k, sortKey name = some k := by
  simp only [orderingFields, List.mem_cons, List.mem_nil_iff, or_false] at h
  rcases h with h | h | h | h | h | h | h | h | h | h | h | h | h <;> subst h <;>
    first
      | exact absurd rfl hcf
      | simp [sortKey]

theorem orderLoop_spec : ∀ (ts : List (String × Bool)) (joined : List Join),
    joined.Nodup → (∀ t ∈ ts, t.1 ∈ orderingFields ∧ t.1 ≠ "custom_field_") →
    ∃ ks js, orderLoop ts joined = some (ks, js) ∧ js.Nodup ∧
      ks.map (fun k => (some k.1, k.2)) = ts.map (fun t => (sortKey t.1, t.2)) ∧
      (∀ j, j ∈ js ↔ j ∈ joined ∨ ∃ k ∈ ks, joinOf k.1 = some j) := by
  intro ts
  induction ts with
  | nil =>
    intro joined hnd _
    exact ⟨[], joined, rfl, hnd, rfl, by simp⟩
  | cons t rest ih =>
    intro joined hnd hall
    obtain ⟨name, desc⟩ := t
    have ht := hall (name, desc) (List.mem_cons_self ..)
    obtain ⟨k, hk⟩ := sortKey_of_whitelisted name ht.1 ht.2
    have hrest : ∀ t ∈ rest, t.1 ∈ orderingFields ∧ t.1 ≠ "custom_field_" :=
      fun t' h' => hall t' (List.mem_cons_of_mem _ h')
    cases hj : joinOf k with
    | none =>
      obtain ⟨ks, js, h1, h2, h3, h4⟩ := ih joined hnd hrest
      refine ⟨(k, desc) :: ks, js, ?_, h2, ?_, ?_⟩
      · simp [orderLoop, hk, hj, h1]
      · simp [hk, h3]
      · intro j
        rw [h4 j]
        constructor
        · intro h
          cases h with
          | inl h => exact Or.inl h
          | inr h =>
            obtain ⟨k', hk', hjk⟩ := h
            exact Or.inr ⟨k', List.mem_cons_of_mem _ hk', hjk⟩
        · intro h
          cases h with
          | inl h => exact Or.inl h
          | inr h =>
            obtain ⟨k', hk', hjk⟩ := h
            cases hk' with
            | head => simp [hj] at hjk
            | tail _ hk' => exact Or.inr ⟨k', hk', hjk⟩
    | some j0 =>
      by_cases hin : j0 ∈ joined
      · obtain ⟨ks, js, h1, h2, h3, h4⟩ := ih joined hnd hrest
        refine ⟨(k, desc) :: ks, js, ?_, h2, ?_, ?_⟩
        · simp [orderLoop, hk, hj, hin, h1]
        · simp [hk, h3]
        · intro j
          rw [h4 j]
          constructor
          · intro h
            cases h with
            | inl h => exact Or.inl h
            | inr h =>
              obtain ⟨k', hk', hjk⟩ := h
              exact Or.inr ⟨k', List.mem_cons_of_mem _ hk', hjk⟩
          · intro h
            cases h with
            | inl h => exact Or.inl h
            | inr h =>
              obtain ⟨k', hk', hjk⟩ := h
              cases hk' with
              | head =>
                simp only [hj, Option.some.injEq] at hjk
                subst hjk; exact Or.inl hin
              | tail _ hk' => exact Or.inr ⟨k', hk', hjk⟩
      · have hnd' : (joined ++ [j0]).Nodup := by
          rw [List.nodup_append]
          refine ⟨hnd, by simp, ?_⟩
          intro a ha b hb
          simp only [List.mem_singleton] at hb
          subst hb
          intro hab; subst hab; exact hin ha
        obtain ⟨ks, js, h1, h2, h3, h4⟩ := ih (joined ++ [j0]) hnd' hrest
        refine ⟨(k, desc) :: ks, js, ?_, h2, ?_, ?_⟩
        · simp [orderLoop, hk, hj, hin, h1]
        · simp [hk, h3]
        · intro j
          rw [h4 j]
          constructor
          · intro h
            cases h with
            | inl h =>
              simp only [List.mem_append, List.mem_singleton] at h
              cases h with
              | inl h => exact Or.inl h
              | inr h => exact Or.inr ⟨(k, desc), List.mem_cons_self .., by rw [h]; exact hj⟩
            | inr h =>
              obtain ⟨k', hk', hjk⟩ := h
              exact Or.inr ⟨k', List.mem_cons_of_mem _ hk', hjk⟩
          · intro h
            cases h with
            | inl h => exact Or.inl (List.mem_append_left _ h)
            | inr h =>
              obtain ⟨k', hk', hjk⟩ := h
              cases hk' with
              | head =>
                simp only [hj, Option.some.injEq] at hjk
                subst hjk; exact Or.inl (by simp)
              | tail _ hk' => exact Or.inr ⟨k', hk', hjk⟩

/-- **D11 (ordering whitelist).** For an `ordering` parameter without `custom_field_`: the
request never ends in the internal `FieldError`; the ORDER BY has exactly one entry per term
whose name is on the whitelist, in the order given and with the direction given, and nothing for
any other term (a column that is not on the list can never be sorted by); with no valid term it
is the default `-created, -id`; and each LEFT JOIN is added once, only for a sort key that needs
it. -/
theorem ordering_whitelist (terms : List (String × Bool))
    (hcf : ∀ t ∈ terms, t.1 ≠ "custom_field_") :
    ∃ ks js, applyOrdering terms = some (ks, js) ∧ js.Nodup ∧
      (validTerms terms = [] → ks = defaultOrder ∧ js = []) ∧
      (validTerms terms ≠ [] →
        ks.map (fun k => (some k.1, k.2)) = (validTerms terms).map (fun t => (sortKey t.1, t.2)) ∧
        ∀ j, j ∈ js ↔ ∃ k ∈ ks, joinOf k.1 = some j) ∧
      (∀ t ∈ validTerms terms, t ∈ terms ∧ t.1 ∈ orderingFields) := by
  have hvt : ∀ t ∈ validTerms terms, t ∈ terms ∧ t.1 ∈ orderingFields := by
    intro t ht
    have := List.mem_filter.mp ht
    exact ⟨this.1, by simpa using this.2⟩
  by_cases he : validTerms terms = []
  · refine ⟨defaultOrder, [], ?_, by simp, fun _ => ⟨rfl, rfl⟩, fun h => absurd he h, hvt⟩
    simp [applyOrdering, he]
  · obtain ⟨ks, js, h1, h2, h3, h4⟩ := orderLoop_spec (validTerms terms) [] (by simp)
      (fun t ht => ⟨(hvt t ht).2, hcf t (hvt t ht).1⟩)
    refine ⟨ks, js, ?_, h2, fun h => absurd h he, fun _ => ⟨h3, ?_⟩, hvt⟩
    · have : (validTerms terms).isEmpty = false := by
        cases hx : validTerms terms with
        | nil => exact absurd hx he
        | cons _ _ => rfl
      simp [applyOrdering, this, h1]
    · intro j; rw [h4 j]; simp

/-! ## 9. Date bounds -/

/-- `year_bounds(year, iso)`: `some year` when bounds exist (the dates themselves are chrono's). -/
def yearBounds (year : Int) (iso : Bool) : Option Int :=
  -- `i32::try_from(year).ok()?`
  if ¬(-2147483648 ≤ year ∧ year ≤ 2147483647) then none
  else if ¬(1 ≤ year ∧ year ≤ 9999) then none
  else if iso && decide (year = 9999) then none
  else some year

/-- **D12.** A `__year` lookup has bounds exactly for the years 1 to 9999 (ISO years: 1 to 9998),
and they are the bounds of the year written: a huge number is refused (400), never reduced
modulo 2^32 to some valid year. -/
theorem year_bounds_exact (year : Int) (iso : Bool) :
    (yearBounds year iso = some year ↔ 1 ≤ year ∧ year ≤ (if iso then 9998 else 9999)) ∧
      (∀ y, yearBounds year iso = some y → y = year) := by
  constructor
  · unfold yearBounds
    cases iso <;> simp <;> omega
  · intro y h
    unfold yearBounds at h
    split at h
    · cases h
    · split at h
      · cases h
      · split at h
        · cases h
        · simp only [Option.some.injEq] at h; exact h.symm

/-- The `DtDateCmp` arm of `filter_cond` for `<col>__date__<op>`: `start d` is
`start_of_local_day(d)`, `next` is `d.succ_opt()` (`none` at the last representable date);
the row is the instant in the column. -/
def dtDateCmp (start : Int → Int) (op : Cmp) (d : Int) (next : Option Int) : Cond Int :=
  match op with
  | .gt =>
    match next with
    | some n => .expr (fun t => some (decide (t ≥ start n)))
    | none => .ff
  | .gte => .expr (fun t => some (decide (t ≥ start d)))
  | .lt => .expr (fun t => some (decide (t < start d)))
  | .lte =>
    match next with
    | some n => .expr (fun t => some (decide (t < start n)))
    | none => .tt
  | .exact => .ff

/-- **D13.** Comparing the local date of a timestamp column with a date through the start of the
local day gives the same rows as comparing the dates: with `dateOf` the local date of an instant
and `start d` the first instant whose local date is `>= d`, the condition for `gt/gte/lt/lte` is
TRUE exactly if `dateOf t <op> d`, also at the last representable date. -/
theorem dt_date_cmp_exact (dateOf start : Int → Int) (dmax : Int)
    (hstart : ∀ d t, start d ≤ t ↔ d ≤ dateOf t) (hmax : ∀ t, dateOf t ≤ dmax)
    (op : Cmp) (hop : op ≠ .exact) (d t : Int) (hd : d ≤ dmax) :
    (dtDateCmp start op d (if d = dmax then none else some (d + 1))).eval t =
      some (cmpHolds op (dateOf t) d) := by
  have h1 := hstart d t
  have h2 := hstart (d + 1) t
  have h3 := hmax t
  cases op with
  | exact => exact absurd rfl hop
  | gt =>
    by_cases he : d = dmax
    · simp only [dtDateCmp, he, ite_true, Cond.eval, cmpHolds]
      have : ¬ dateOf t > dmax := by omega
      simp [this]
    · simp only [dtDateCmp, he, ite_false, Cond.eval, cmpHolds]
      congr 1
      apply decide_eq_decide.mpr
      constructor <;> intro h <;> omega
  | gte =>
    simp only [dtDateCmp, Cond.eval, cmpHolds]
    congr 1
    apply decide_eq_decide.mpr
    constructor <;> intro h <;> omega
  | lt =>
    simp only [dtDateCmp, Cond.eval, cmpHolds]
    congr 1
    apply decide_eq_decide.mpr
    constructor <;> intro h <;> omega
  | lte =>
    by_cases he : d = dmax
    · simp only [dtDateCmp, he, ite_true, Cond.eval, cmpHolds]
      have : dateOf t ≤ dmax := h3
      simp [this]
    · simp only [dtDateCmp, he, ite_false, Cond.eval, cmpHolds]
      congr 1
      apply decide_eq_decide.mpr
      constructor <;> intro h <;> omega

end PaperRustProof.Docfilter

#print axioms PaperRustProof.Docfilter.cond_algebra_sound
#print axioms PaperRustProof.Docfilter.filters_only_narrow
#print axioms PaperRustProof.Docfilter.negate_excludes
#print axioms PaperRustProof.Docfilter.unknown_parameters_have_no_effect
#print axioms PaperRustProof.Docfilter.strict_all_or_nothing
#print axioms PaperRustProof.Docfilter.int_lookup_exact
#print axioms PaperRustProof.Docfilter.in_values_exact
#print axioms PaperRustProof.Docfilter.digits_with_underscores_spec
#print axioms PaperRustProof.Docfilter.has_duplicates_sees_only_visible
#print axioms PaperRustProof.Docfilter.doc_link_contains_respects_visibility
#print axioms PaperRustProof.Docfilter.custom_field_query_limits
#print axioms PaperRustProof.Docfilter.ordering_whitelist
#print axioms PaperRustProof.Docfilter.year_bounds_exact
#print axioms PaperRustProof.Docfilter.dt_date_cmp_exact
