/-
  pl-matching: automatic matching of tags, correspondents, document types, storage paths and
  workflow triggers.

  Rust modelled (crates/pl-matching/src):
  * `matching.rs`  : `matches` (NONE / ANY / ALL / LITERAL / REGEX / FUZZY / AUTO, blank match
                     text, unknown algorithm), `filter_single` (`match_correspondents`,
                     `match_document_types`, `match_storage_paths`), `match_tags`,
                     `MatchDocument::suggestion_content`
  * `pyre.rs`      : `findterms`, `BoundedSearch::is_match`
  * `fuzz.rs`      : the windows of `partial_ratio_impl` and the call pattern of `partial_ratio`
  * `workflow.rs`  : `consumable_document_matches_workflow`,
                     `existing_document_matches_workflow`, `prefilter_matches`,
                     `document_matches_workflow`
  * `dates/dp_fresh.rs` : the month/year sums of `apply_delta` (finding M-1)

  Modelling assumptions:
  * Strings are lists of characters. The regex engines are not modelled: "keyword fragment
    found in the content" (`word_search`), "regex found" (`safe_regex_search`), "fuzzy score not
    zero" (`partial_ratio(..) != 0.0`), `fnmatch` and the prefilter regex are given predicates;
    the case flag is passed to them exactly as the code passes it.
  * Object ids are integers; tag and foreign-key filters are lists of ids.
  * `i64` is the range -2^63 .. 2^63-1; a float-to-integer cast saturates.
  * Not modelled: log texts and "reason" strings, the regex translation (`regex_compat.rs`),
    its timeout and helper threads, `fnmatch.rs`, the bit-parallel LCS of `fuzz.rs` and all
    float arithmetic, the pattern cache, the date parser except the two sums named above.
-/

namespace PaperRustProof.Matching

/-! ## 1. `matches` -/

/-- What `matches` needs to know about the outside world. -/
structure Env where
  /-- `pyre::py_strip(match_text).is_empty()` -/
  blank : Bool
  /-- fragments of `split_match(match_text)` -/
  words : List Nat
  /-- `word_search(fragment, content, insensitive)` -/
  wordFound : Nat → Bool → Bool
  /-- `word_search(escape(match_text), content, insensitive)` -/
  literalFound : Bool → Bool
  /-- `safe_regex_search(match_text, content, insensitive).is_some()` -/
  regexFound : Bool → Bool
  /-- `partial_ratio(strip(match), strip(content), 90) != 0` after optional lower-casing -/
  fuzzyFound : Bool → Bool

/-- `matches(m, doc)`: `none` = `Err(UnsupportedMatchingAlgorithm)`. -/
def matchesModel (e : Env) (algorithm : Int) (insensitive : Bool) : Option Bool :=
  if e.blank then some false
  else if algorithm = 0 then some false
  else if algorithm = 2 then some (e.words.all (fun w => e.wordFound w insensitive))
  else if algorithm = 1 then some (e.words.any (fun w => e.wordFound w insensitive))
  else if algorithm = 3 then some (e.literalFound insensitive)
  else if algorithm = 4 then some (e.regexFound insensitive)
  else if algorithm = 5 then some (e.fuzzyFound insensitive)
  else if algorithm = 6 then some false
  else none

/-- **M1.** The decision of `matches` for every algorithm: an object with a blank match text
never matches, whatever the algorithm; NONE and AUTO never match by text; ALL needs every
keyword, ANY at least one, LITERAL / REGEX / FUZZY exactly their one search, each with the
object's own case setting; an unknown algorithm number is an error and never a match. -/
theorem matches_decision (e : Env) (algorithm : Int) (ins : Bool) :
    (e.blank = true → matchesModel e algorithm ins = some false) ∧
      (e.blank = false →
        (algorithm = 0 ∨ algorithm = 6 → matchesModel e algorithm ins = some false) ∧
        (algorithm = 2 → (matchesModel e algorithm ins = some true ↔ ∀ w ∈ e.words, e.wordFound w ins = true)) ∧
        (algorithm = 1 → (matchesModel e algorithm ins = some true ↔ ∃ w ∈ e.words, e.wordFound w ins = true)) ∧
        (algorithm = 3 → matchesModel e algorithm ins = some (e.literalFound ins)) ∧
        (algorithm = 4 → matchesModel e algorithm ins = some (e.regexFound ins)) ∧
        (algorithm = 5 → matchesModel e algorithm ins = some (e.fuzzyFound ins)) ∧
        ((algorithm < 0 ∨ 6 < algorithm) → matchesModel e algorithm ins = none)) := by
  refine ⟨fun hb => by simp [matchesModel, hb], fun hb => ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_⟩⟩
  · intro h
    rcases h with h | h <;> subst h <;> simp [matchesModel, hb]
  · intro h; subst h
    simp [matchesModel, hb]
  · intro h; subst h
    simp [matchesModel, hb]
  · intro h; subst h; simp [matchesModel, hb]
  · intro h; subst h; simp [matchesModel, hb]
  · intro h; subst h; simp [matchesModel, hb]
  · intro h
    have h0 : algorithm ≠ 0 := by omega
    have h1 : algorithm ≠ 1 := by omega
    have h2 : algorithm ≠ 2 := by omega
    have h3 : algorithm ≠ 3 := by omega
    have h4 : algorithm ≠ 4 := by omega
    have h5 : algorithm ≠ 5 := by omega
    have h6 : algorithm ≠ 6 := by omega
    simp [matchesModel, hb, h0, h1, h2, h3, h4, h5, h6]

/-! ## 2. Keywords of a match text (`findterms`) -/

/-- Characters up to the next `"` (exclusive) and the rest starting at that quote. -/
def untilQuote : List Char → List Char × List Char
  | [] => ([], [])
  | c :: cs => if c = '"' then ([], c :: cs) else (c :: (untilQuote cs).1, (untilQuote cs).2)

/-- Leading non-space characters and the rest. -/
def spanNonSpace (sp : Char → Bool) : List Char → List Char × List Char
  | [] => ([], [])
  | c :: cs => if sp c then ([], c :: cs) else (c :: (spanNonSpace sp cs).1, (spanNonSpace sp cs).2)

/-- `findterms`: the terms of `"([^"]+)"|(\S+)` from left to right (`sp` = Python whitespace). -/
def findterms (sp : Char → Bool) : Nat → List Char → List (List Char)
  | 0, _ => []
  | _, [] => []
  | fuel + 1, c :: cs =>
    if c = '"' ∧ (untilQuote cs).1 ≠ [] ∧ (untilQuote cs).2 ≠ [] then
      (untilQuote cs).1 :: findterms sp fuel ((untilQuote cs).2.drop 1)
    else if sp c then findterms sp fuel cs
    else (c :: (spanNonSpace sp cs).1) :: findterms sp fuel (spanNonSpace sp cs).2

/-- **M2.** A match text that is not blank always yields at least one keyword, so ALL can
never be "true because there was nothing to check": together with M1 an ALL match means that
at least one keyword was really found in the document. -/
theorem nonblank_has_keyword (sp : Char → Bool) :
    ∀ (s : List Char) (fuel : Nat), s.length < fuel → (∃ c ∈ s, sp c = false) →
      findterms sp fuel s ≠ [] := by
  intro s
  induction s with
  | nil => intro fuel _ h; obtain ⟨c, hc, _⟩ := h; cases hc
  | cons c cs ih =>
    intro fuel hf hex
    cases fuel with
    | zero => simp at hf
    | succ f =>
      unfold findterms
      by_cases h1 : c = '"' ∧ (untilQuote cs).1 ≠ [] ∧ (untilQuote cs).2 ≠ []
      · simp [h1]
      · simp only [h1, ite_false]
        by_cases h2 : sp c = true
        · simp only [h2, ite_true]
          apply ih f (by simp at hf; omega)
          obtain ⟨x, hx, hsx⟩ := hex
          cases hx with
          | head => rw [h2] at hsx; cases hsx
          | tail _ hx => exact ⟨x, hx, hsx⟩
        · simp [h2]

/-! ## 3. Keyword search with word boundaries (`BoundedSearch::is_match`) -/

/-- The loop of `is_match`: `findAt pos` = leftmost regex match (start, end) at or after `pos`;
`bd p` = Python `\b` at position `p`; `n` = length of the text. -/
def searchLoop (findAt : Nat → Option (Nat × Nat)) (bd : Nat → Bool) (n : Nat) : Nat → Nat → Bool
  | _, 0 => false
  | pos, fuel + 1 =>
    if pos ≤ n then
      match findAt pos with
      | none => false
      | some (s, e) => if bd s && bd e then true else searchLoop findAt bd n (s + 1) fuel
    else false

theorem searchLoop_spec (matchAt : Nat → Option Nat) (findAt : Nat → Option (Nat × Nat))
    (bd : Nat → Bool) (n : Nat)
    (hsome : ∀ pos s e, findAt pos = some (s, e) →
      pos ≤ s ∧ s ≤ n ∧ matchAt s = some e ∧ ∀ k, pos ≤ k → k < s → matchAt k = none)
    (hnone : ∀ pos, findAt pos = none → ∀ k, pos ≤ k → k ≤ n → matchAt k = none) :
    ∀ (fuel pos : Nat), n + 2 ≤ pos + fuel →
      (searchLoop findAt bd n pos fuel = true ↔
        ∃ s e, pos ≤ s ∧ s ≤ n ∧ matchAt s = some e ∧ bd s = true ∧ bd e = true) := by
  intro fuel
  induction fuel with
  | zero =>
    intro pos h
    simp only [searchLoop, Bool.false_eq_true, false_iff]
    intro ⟨s, e, h1, h2, _⟩
    omega
  | succ f ih =>
    intro pos h
    unfold searchLoop
    by_cases hp : pos ≤ n
    · simp only [hp, ite_true]
      cases hf : findAt pos with
      | none =>
        simp only [Bool.false_eq_true, false_iff]
        intro ⟨s, e, h1, h2, h3, _⟩
        rw [hnone pos hf s h1 h2] at h3
        cases h3
      | some p =>
        obtain ⟨s, e⟩ := p
        obtain ⟨g1, g2, g3, g4⟩ := hsome pos s e hf
        by_cases hb : (bd s && bd e) = true
        · simp only [hb, ite_true, true_iff]
          simp only [Bool.and_eq_true] at hb
          exact ⟨s, e, g1, g2, g3, hb.1, hb.2⟩
        · simp only [hb, Bool.false_eq_true, ite_false]
          rw [ih (s + 1) (by omega)]
          constructor
          · intro ⟨s', e', h1, h2, h3, h4, h5⟩
            exact ⟨s', e', by omega, h2, h3, h4, h5⟩
          · intro ⟨s', e', h1, h2, h3, h4, h5⟩
            refine ⟨s', e', ?_, h2, h3, h4, h5⟩
            apply Classical.byContradiction
            intro hlt
            by_cases heq : s' = s
            · subst heq
              rw [g3] at h3
              simp only [Option.some.injEq] at h3
              subst h3
              simp [h4, h5] at hb
            · have := g4 s' h1 (by omega)
              rw [this] at h3
              cases h3
    · simp only [hp, ite_false, Bool.false_eq_true, false_iff]
      intro ⟨s, e, h1, h2, _⟩
      omega

/-- **M3.** The keyword search is exact and ends: it reports a hit exactly if the keyword
occurs somewhere in the text with a word boundary before and after it. A first occurrence
inside a longer word ("art" in "party") does not hide a later free-standing one, and the loop
needs at most (text length + 2) rounds. (Used for ANY, ALL and LITERAL; assumption: from one
start position the keyword can end at only one place, which holds for escaped keywords.) -/
theorem keyword_search_exact (matchAt : Nat → Option Nat) (findAt : Nat → Option (Nat × Nat))
    (bd : Nat → Bool) (n : Nat)
    (hsome : ∀ pos s e, findAt pos = some (s, e) →
      pos ≤ s ∧ s ≤ n ∧ matchAt s = some e ∧ ∀ k, pos ≤ k → k < s → matchAt k = none)
    (hnone : ∀ pos, findAt pos = none → ∀ k, pos ≤ k → k ≤ n → matchAt k = none) :
    searchLoop findAt bd n 0 (n + 2) = true ↔
      ∃ s e, s ≤ n ∧ matchAt s = some e ∧ bd s = true ∧ bd e = true := by
  rw [searchLoop_spec matchAt findAt bd n hsome hnone (n + 2) 0 (by omega)]
  constructor
  · intro ⟨s, e, _, h⟩; exact ⟨s, e, h⟩
  · intro ⟨s, e, h⟩; exact ⟨s, e, Nat.zero_le _, h⟩

/-! ## 4. Fuzzy matching: the windows of `partial_ratio` -/

/-- A window of the longer text `s2`: the slice `[lo, hi)` and the index of the character that
is looked up in the pattern's character set first. -/
structure Window where
  lo : Nat
  hi : Nat
  probe : Nat

/-- The three loops of `partial_ratio_impl` for a pattern of length `len1` and a text of length
`len2` (every window, whether the probe skips it or not). -/
def windows (len1 len2 : Nat) : List Window :=
  ((List.range (len1 - 1)).map (fun j => { lo := 0, hi := j + 1, probe := j })) ++
    ((List.range (len2 - len1)).map (fun i => { lo := i, hi := i + len1, probe := i + len1 - 1 })) ++
    ((List.range (len2 - (len2 - len1))).map
      (fun k => { lo := (len2 - len1) + k, hi := len2, probe := (len2 - len1) + k }))

/-- `partial_ratio`: which sequence is passed as pattern (shorter) and which as text. -/
def orient (a b : Nat) : Nat × Nat := if a ≤ b then (a, b) else (b, a)

/-- **M4.** The fuzzy comparison never reads outside the text: `partial_ratio` always passes
the shorter sequence as pattern, and then every window is a valid slice of the text, never
longer than the pattern, its probe index exists, there are fewer than (pattern + text) windows,
and the distance `len(pattern) + len(window) − 2·lcs` cannot go below zero for any common
subsequence length `lcs ≤ min(pattern, window)`. -/
theorem fuzzy_windows_in_bounds (a b : Nat) :
    (orient a b).1 ≤ (orient a b).2 ∧
      (∀ len1 len2, len1 ≤ len2 → 0 < len1 →
        (∀ w ∈ windows len1 len2,
          w.lo ≤ w.hi ∧ w.hi ≤ len2 ∧ w.probe < len2 ∧ w.hi - w.lo ≤ len1 ∧
            ∀ lcs, lcs ≤ min len1 (w.hi - w.lo) → 2 * lcs ≤ len1 + (w.hi - w.lo)) ∧
        (windows len1 len2).length < len1 + len2) := by
  refine ⟨?_, ?_⟩
  · unfold orient; split <;> simp <;> omega
  · intro len1 len2 hle hpos
    refine ⟨?_, ?_⟩
    · intro w hw
      unfold windows at hw
      simp only [List.mem_append, List.mem_map, List.mem_range] at hw
      rcases hw with (⟨j, hj, rfl⟩ | ⟨i, hi, rfl⟩) | ⟨k, hk, rfl⟩
      · refine ⟨by simp, by simp; omega, by simp; omega, by simp; omega, ?_⟩
        intro lcs hl; simp at hl ⊢; omega
      · refine ⟨by simp, by simp; omega, by simp; omega, by simp, ?_⟩
        intro lcs hl; simp at hl ⊢; omega
      · refine ⟨by simp; omega, by simp, by simp; omega, by simp; omega, ?_⟩
        intro lcs hl; simp at hl ⊢; omega
    · unfold windows
      simp only [List.length_append, List.length_map, List.length_range]
      omega

/-! ## 5. Suggestions and automatic assignment -/

structure Obj where
  id : Int
  algorithm : Int

/-- `filter_single`: text match or (classifier prediction and AUTO). `none` = error. -/
def filterSingle (textMatch : Obj → Option Bool) (pred : Option Int) : List Obj → Option (List Obj)
  | [] => some []
  | o :: rest =>
    match textMatch o with
    | none => none
    | some m =>
      match filterSingle textMatch pred rest with
      | none => none
      | some out =>
        if m || (decide (some o.id = pred) && decide (o.algorithm = 6)) then some (o :: out) else some out

/-- `match_tags`: the classifier may predict several ids. -/
def matchTags (textMatch : Obj → Option Bool) (predicted : List Int) : List Obj → Option (List Obj)
  | [] => some []
  | o :: rest =>
    match textMatch o with
    | none => none
    | some m =>
      match matchTags textMatch predicted rest with
      | none => none
      | some out =>
        if m || (decide (o.algorithm = 6) && decide (o.id ∈ predicted)) then some (o :: out) else some out

/-- **M5.** What the matcher proposes comes only from the candidates it was given (the caller
passes the objects the user may see), in the same order; an object is proposed exactly if its
own rule matches the text or it is set to AUTO and the classifier named it. A classifier
prediction therefore never selects an object that is not set to AUTO, and never one outside
the candidates. Same for tags. -/
theorem suggestions_only_from_candidates (textMatch : Obj → Option Bool) (pred : Option Int)
    (predicted : List Int) (cands : List Obj) :
    (∀ out, filterSingle textMatch pred cands = some out →
        out.Sublist cands ∧
        ∀ o ∈ cands, (o ∈ out ↔
          (textMatch o = some true ∨ (some o.id = pred ∧ o.algorithm = 6)))) ∧
      (∀ out, matchTags textMatch predicted cands = some out →
        out.Sublist cands ∧
        ∀ o ∈ cands, (o ∈ out ↔
          (textMatch o = some true ∨ (o.algorithm = 6 ∧ o.id ∈ predicted)))) := by
  constructor
  · induction cands with
    | nil =>
      intro out h
      simp only [filterSingle, Option.some.injEq] at h
      subst h
      exact ⟨List.Sublist.refl _, fun o ho => by cases ho⟩
    | cons c rest ih =>
      intro out h
      unfold filterSingle at h
      cases hm : textMatch c with
      | none => simp [hm] at h
      | some m =>
        cases hr : filterSingle textMatch pred rest with
        | none => simp [hm, hr] at h
        | some out' =>
          obtain ⟨ih1, ih2⟩ := ih out' hr
          simp only [hm, hr] at h
          by_cases hc : (m || (decide (some c.id = pred) && decide (c.algorithm = 6))) = true
          · simp only [hc, ite_true, Option.some.injEq] at h
            subst h
            refine ⟨List.Sublist.cons_cons _ ih1, ?_⟩
            intro o ho
            by_cases hoc : o = c
            · subst hoc
              simp only [List.mem_cons, true_or, true_iff]
              simp only [Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq] at hc
              rcases hc with hc | hc
              · left; rw [hm, hc]
              · right; exact hc
            · have ho' : o ∈ rest := by
                cases ho with
                | head => exact absurd rfl hoc
                | tail _ h' => exact h'
              simp only [List.mem_cons, hoc, false_or]
              exact ih2 o ho'
          · simp only [hc, Bool.false_eq_true, ite_false, Option.some.injEq] at h
            subst h
            refine ⟨List.Sublist.cons _ ih1, ?_⟩
            intro o ho
            by_cases hoc : o = c
            · subst hoc
              simp only [Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq, not_or] at hc
              constructor
              · intro hin
                exact (ih2 o (ih1.subset hin)).mp hin
              · intro hh
                rcases hh with hh | hh
                · rw [hm] at hh
                  simp only [Option.some.injEq] at hh
                  exact absurd hh hc.1
                · exact absurd hh hc.2
            · have ho' : o ∈ rest := by
                cases ho with
                | head => exact absurd rfl hoc
                | tail _ h' => exact h'
              exact ih2 o ho'
  · induction cands with
    | nil =>
      intro out h
      simp only [matchTags, Option.some.injEq] at h
      subst h
      exact ⟨List.Sublist.refl _, fun o ho => by cases ho⟩
    | cons c rest ih =>
      intro out h
      unfold matchTags at h
      cases hm : textMatch c with
      | none => simp [hm] at h
      | some m =>
        cases hr : matchTags textMatch predicted rest with
        | none => simp [hm, hr] at h
        | some out' =>
          obtain ⟨ih1, ih2⟩ := ih out' hr
          simp only [hm, hr] at h
          by_cases hc : (m || (decide (c.algorithm = 6) && decide (c.id ∈ predicted))) = true
          · simp only [hc, ite_true, Option.some.injEq] at h
            subst h
            refine ⟨List.Sublist.cons_cons _ ih1, ?_⟩
            intro o ho
            by_cases hoc : o = c
            · subst hoc
              simp only [List.mem_cons, true_or, true_iff]
              simp only [Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq] at hc
              rcases hc with hc | hc
              · left; rw [hm, hc]
              · right; exact hc
            · have ho' : o ∈ rest := by
                cases ho with
                | head => exact absurd rfl hoc
                | tail _ h' => exact h'
              simp only [List.mem_cons, hoc, false_or]
              exact ih2 o ho'
          · simp only [hc, Bool.false_eq_true, ite_false, Option.some.injEq] at h
            subst h
            refine ⟨List.Sublist.cons _ ih1, ?_⟩
            intro o ho
            by_cases hoc : o = c
            · subst hoc
              simp only [Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq, not_or] at hc
              constructor
              · intro hin
                exact (ih2 o (ih1.subset hin)).mp hin
              · intro hh
                rcases hh with hh | hh
                · rw [hm] at hh
                  simp only [Option.some.injEq] at hh
                  exact absurd hh hc.1
                · exact absurd hh hc.2
            · have ho' : o ∈ rest := by
                cases ho with
                | head => exact absurd rfl hoc
                | tail _ h' => exact h'
              exact ih2 o ho'

/-- `suggestion_content` on the length: `n` characters in, characters out. -/
def suggestionLength (n : Nat) : Nat :=
  if n = 0 ∨ n ≤ 1200000 then n else (min 800000 n) + 1 + (n - (n - 200000))

/-- **M6.** The text handed to the classifier is the whole content up to 1 200 000 characters;
a longer one is cut to its first 800 000 and last 200 000 characters with one space between
(exactly 1 000 001 characters), the two parts do not overlap, and the start of the tail
`n − 200 000` cannot go below zero. -/
theorem suggestion_crop_exact (n : Nat) :
    (n ≤ 1200000 → suggestionLength n = n) ∧
      (1200000 < n → suggestionLength n = 1000001 ∧ 200000 ≤ n ∧ 800000 ≤ n - 200000) := by
  unfold suggestionLength
  constructor
  · intro h; simp [h]
  · intro h
    have h1 : ¬ (n = 0 ∨ n ≤ 1200000) := by omega
    simp only [h1, ite_false]
    omega

/-! ## 6. Workflow triggers -/

/-- Foreign-key part of a trigger for one relation (correspondent, type or storage path). -/
structure FkFilter where
  any : List Int
  exact : Option Int
  notIn : List Int

/-- The three checks of `existing_document_matches_workflow` for one relation (each one an
early `return false`; written as a conjunction of the negated conditions). -/
def fkExisting (value : Option Int) (f : FkFilter) : Bool :=
  !(!f.any.isEmpty && !(match value with | some v => decide (v ∈ f.any) | none => false)) &&
    !(match f.exact with | some e => decide (value ≠ some e) | none => false) &&
    !(match value with | some v => decide (v ≠ 0) && decide (v ∈ f.notIn) | none => false)

/-- `fk_ok` of `prefilter_matches`. -/
def fkPrefilter (value : Option Int) (f : FkFilter) : Bool :=
  !(!f.any.isEmpty && !(match value with | some v => decide (v ∈ f.any) | none => false)) &&
    !(match f.exact with | some e => decide (value ≠ some e) | none => false) &&
    !(match value with | some v => decide (v ∈ f.notIn) | none => false)

structure Trigger where
  triggerType : Int
  algorithm : Int
  hasTags : List Int
  hasAllTags : List Int
  hasNotTags : List Int
  corr : FkFilter
  dtype : FkFilter
  spath : FkFilter
  /-- `filter_custom_field_query` set and not empty -/
  hasCfQuery : Bool
  /-- `filter_filename` set and not empty -/
  hasFilename : Bool

structure Doc where
  tags : List Int
  corr : Option Int
  dtype : Option Int
  spath : Option Int
  hasOriginalFilename : Bool

/-- Outside results for one (document, trigger) pair. -/
structure Ext where
  /-- `matches(trigger, document)`; `none` = unsupported algorithm -/
  content : Option Bool
  /-- custom field evaluator: `none` = no evaluator or invalid query -/
  cf : Option Bool
  /-- `fnmatch(lower(original_filename), lower(filter_filename))` -/
  fnmatch : Bool
  /-- `iregex_search(filename_prefilter_regex(filter), original_filename)` -/
  iregex : Bool

/-- `existing_document_matches_workflow` (the boolean; `none` = error). -/
def existingMatches (d : Doc) (t : Trigger) (x : Ext) : Option Bool :=
  if t.algorithm > 0 ∧ x.content = none then none
  else if t.algorithm > 0 ∧ x.content = some false then some false
  else if !t.hasTags.isEmpty && !t.hasTags.any (fun i => decide (i ∈ d.tags)) then some false
  else if !t.hasAllTags.isEmpty && !t.hasAllTags.all (fun i => decide (i ∈ d.tags)) then some false
  else if !t.hasNotTags.isEmpty && t.hasNotTags.any (fun i => decide (i ∈ d.tags)) then some false
  else if !fkExisting d.corr t.corr then some false
  else if !fkExisting d.dtype t.dtype then some false
  else if !fkExisting d.spath t.spath then some false
  else if t.hasCfQuery && !(x.cf == some true) then some false
  else if t.hasFilename && d.hasOriginalFilename && !x.fnmatch then some false
  else some true

/-- `prefilter_matches`. -/
def prefilterMatches (d : Doc) (t : Trigger) (x : Ext) : Bool :=
  if !t.hasTags.isEmpty && !t.hasTags.any (fun i => decide (i ∈ d.tags)) then false
  else if !t.hasAllTags.isEmpty && !t.hasAllTags.all (fun i => decide (i ∈ d.tags)) then false
  else if t.hasNotTags.any (fun i => decide (i ∈ d.tags)) then false
  else if !fkPrefilter d.corr t.corr || !fkPrefilter d.dtype t.dtype || !fkPrefilter d.spath t.spath then false
  else if t.hasCfQuery && !(x.cf == some true) then false
  else if t.hasFilename && (!d.hasOriginalFilename || !x.iregex) then false
  else true

/-- **M7.** A trigger for existing documents matches only if every configured condition holds:
the content rule (if an algorithm is set; AUTO and a blank text never match, see M1), one of
the "any" tags, all of the "all" tags, none of the excluded tags, the three relation filters,
the custom-field query (a missing evaluator or an invalid query counts as "does not match")
and the file name pattern. A document that fails any one of them never triggers. -/
theorem existing_trigger_needs_every_condition (d : Doc) (t : Trigger) (x : Ext)
    (h : existingMatches d t x = some true) :
    (t.algorithm > 0 → x.content = some true) ∧
      (t.hasTags ≠ [] → ∃ i ∈ t.hasTags, i ∈ d.tags) ∧
      (∀ i ∈ t.hasAllTags, i ∈ d.tags) ∧
      (∀ i ∈ t.hasNotTags, i ∉ d.tags) ∧
      fkExisting d.corr t.corr = true ∧ fkExisting d.dtype t.dtype = true ∧
      fkExisting d.spath t.spath = true ∧
      (t.hasCfQuery = true → x.cf = some true) ∧
      (t.hasFilename = true → d.hasOriginalFilename = true → x.fnmatch = true) := by
  unfold existingMatches at h
  split at h; · cases h
  rename_i h0
  split at h; · cases h
  rename_i h1
  split at h; · cases h
  rename_i h2
  split at h; · cases h
  rename_i h3
  split at h; · cases h
  rename_i h4
  split at h; · cases h
  rename_i h5
  split at h; · cases h
  rename_i h6
  split at h; · cases h
  rename_i h7
  split at h; · cases h
  rename_i h8
  split at h; · cases h
  rename_i h9
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro ha
    cases hc : x.content with
    | none => exact absurd ⟨ha, hc⟩ h0
    | some b =>
      cases b with
      | false => exact absurd ⟨ha, hc⟩ h1
      | true => rfl
  · intro hne
    have : t.hasTags.isEmpty = false := by
      cases ht : t.hasTags with
      | nil => exact absurd ht hne
      | cons _ _ => rfl
    simp only [this, Bool.not_false, Bool.true_and, Bool.not_eq_true', Bool.not_eq_false] at h2
    simpa using h2
  · intro i hi
    have : t.hasAllTags.isEmpty = false := by
      cases ht : t.hasAllTags with
      | nil => rw [ht] at hi; cases hi
      | cons _ _ => rfl
    simp only [this, Bool.not_false, Bool.true_and, Bool.not_eq_true', Bool.not_eq_false] at h3
    have := List.all_eq_true.mp h3 i hi
    simpa using this
  · intro i hi hin
    have : t.hasNotTags.isEmpty = false := by
      cases ht : t.hasNotTags with
      | nil => rw [ht] at hi; cases hi
      | cons _ _ => rfl
    simp only [this, Bool.not_false, Bool.true_and, Bool.not_eq_true] at h4
    have h4' := List.any_eq_false.mp h4 i hi
    simp [hin] at h4'
  · simpa using h5
  · simpa using h6
  · simpa using h7
  · intro hq
    simp only [hq, Bool.true_and, Bool.not_eq_true', Bool.not_eq_false, beq_iff_eq] at h8
    simpa using h8
  · intro hf ho
    simp only [hf, ho, Bool.true_and, Bool.not_eq_true', Bool.not_eq_false] at h9
    simpa using h9

theorem fk_existing_implies_prefilter (value : Option Int) (f : FkFilter)
    (hz : value ≠ some 0) (h : fkExisting value f = true) : fkPrefilter value f = true := by
  unfold fkExisting at h
  simp only [Bool.and_eq_true] at h
  obtain ⟨⟨h1, h2⟩, h3⟩ := h
  unfold fkPrefilter
  rw [h1, h2]
  cases value with
  | none => rfl
  | some v =>
    have hv : v ≠ 0 := fun hv => hz (by rw [hv])
    simp only [ne_eq, hv, not_false_eq_true, decide_true, Bool.true_and] at h3
    simp only [Bool.and_self, Bool.true_and]
    exact h3

/-- **M8.** The database prefilter used for scheduled and bulk runs never drops a document the
exact check would accept, with one stated exception: a trigger with a file name pattern and a
document without an original file name (the exact check lets it pass, the prefilter requires a
name; same as upstream). Conditions: ids are not 0, and the prefilter regex accepts every name
the exact `fnmatch` accepts. -/
theorem prefilter_keeps_matching_documents (d : Doc) (t : Trigger) (x : Ext)
    (hids : d.corr ≠ some 0 ∧ d.dtype ≠ some 0 ∧ d.spath ≠ some 0)
    (hname : t.hasFilename = true → d.hasOriginalFilename = true)
    (hregex : x.fnmatch = true → x.iregex = true)
    (h : existingMatches d t x = some true) : prefilterMatches d t x = true := by
  obtain ⟨_, c2, c3, c4, c5, c6, c7, c8, c9⟩ := existing_trigger_needs_every_condition d t x h
  unfold prefilterMatches
  have e1 : (!t.hasTags.isEmpty && !t.hasTags.any (fun i => decide (i ∈ d.tags))) = false := by
    cases ht : t.hasTags with
    | nil => rfl
    | cons a l =>
      obtain ⟨i, hi, hin⟩ := c2 (by rw [ht]; simp)
      rw [ht] at hi
      have : (a :: l).any (fun i => decide (i ∈ d.tags)) = true :=
        List.any_eq_true.mpr ⟨i, hi, by simpa using hin⟩
      simp [this]
  have e2 : (!t.hasAllTags.isEmpty && !t.hasAllTags.all (fun i => decide (i ∈ d.tags))) = false := by
    have : t.hasAllTags.all (fun i => decide (i ∈ d.tags)) = true :=
      List.all_eq_true.mpr (fun i hi => by simpa using c3 i hi)
    simp [this]
  have e3 : t.hasNotTags.any (fun i => decide (i ∈ d.tags)) = false :=
    List.any_eq_false.mpr (fun i hi => by simpa using c4 i hi)
  have f1 := fk_existing_implies_prefilter d.corr t.corr hids.1 c5
  have f2 := fk_existing_implies_prefilter d.dtype t.dtype hids.2.1 c6
  have f3 := fk_existing_implies_prefilter d.spath t.spath hids.2.2 c7
  simp only [e1, e2, e3, f1, f2, f3, Bool.false_eq_true, ite_false, Bool.not_true, Bool.or_self]
  have e4 : (t.hasCfQuery && !(x.cf == some true)) = false := by
    cases hq : t.hasCfQuery with
    | false => rfl
    | true => simp [c8 hq]
  have e5 : (t.hasFilename && (!d.hasOriginalFilename || !x.iregex)) = false := by
    cases hf : t.hasFilename with
    | false => rfl
    | true =>
      have ho := hname hf
      have := hregex (c9 hf ho)
      simp [ho, this]
  simp [e4, e5]

/-- Conditions of `consumable_document_matches_workflow` (each already evaluated). -/
structure ConsumeChecks where
  sourcesEmpty : Bool
  sourceListed : Bool
  mailruleSet : Bool
  mailruleEqual : Bool
  filenameSet : Bool
  filenameMatches : Bool
  pathSet : Bool
  pathMatches : Bool

/-- `consumable_document_matches_workflow`: the flag starts true and each failed check clears it. -/
def consumableMatches (c : ConsumeChecks) : Bool :=
  let m0 := true
  let m1 := if !c.sourcesEmpty && !c.sourceListed then false else m0
  let m2 := if c.mailruleSet && !c.mailruleEqual then false else m1
  let m3 := if c.filenameSet && !c.filenameMatches then false else m2
  if c.pathSet && !c.pathMatches then false else m3

/-- **M9.** A consumption trigger matches a new file exactly if all of its set conditions hold:
source listed (or no sources configured), the mail rule, the file name pattern and the path
pattern. A later check that passes never repairs an earlier one that failed. -/
theorem consumption_trigger_needs_every_condition (c : ConsumeChecks) :
    consumableMatches c = true ↔
      (c.sourcesEmpty = true ∨ c.sourceListed = true) ∧
      (c.mailruleSet = true → c.mailruleEqual = true) ∧
      (c.filenameSet = true → c.filenameMatches = true) ∧
      (c.pathSet = true → c.pathMatches = true) := by
  obtain ⟨a, b, c1, d, e, f, g, h⟩ := c
  cases a <;> cases b <;> cases c1 <;> cases d <;> cases e <;> cases f <;> cases g <;> cases h <;> decide

/-- Result of checking one trigger: matched / not matched / error. -/
inductive Check where
  | matched | unmatched | error
deriving DecidableEq

/-- The loop of `document_matches_workflow` over the triggers of the requested type. -/
def wfLoop (check : Trigger → Check) : List Trigger → Bool → Option Bool
  | [], last => some last
  | t :: rest, _ =>
    match check t with
    | .error => none
    | .matched => some true
    | .unmatched => wfLoop check rest false

/-- `document_matches_workflow`: `none` = error (unsupported type, wrong document kind,
unsupported algorithm). -/
def documentMatchesWorkflow (check : Trigger → Check) (triggers : List Trigger) (ty : Int) : Option Bool :=
  let selected := triggers.filter (fun t => decide (t.triggerType = ty))
  if selected.isEmpty then some false else wfLoop check selected true

theorem wfLoop_true (check : Trigger → Check) : ∀ (l : List Trigger) (last : Bool),
    wfLoop check l last = some true → (l = [] ∧ last = true) ∨ ∃ t ∈ l, check t = .matched := by
  intro l
  induction l with
  | nil => intro last h; simp only [wfLoop, Option.some.injEq] at h; exact Or.inl ⟨rfl, h⟩
  | cons t rest ih =>
    intro last h
    unfold wfLoop at h
    cases hc : check t with
    | error => simp [hc] at h
    | matched => exact Or.inr ⟨t, by simp, hc⟩
    | unmatched =>
      simp only [hc] at h
      rcases ih false h with ⟨_, hf⟩ | ⟨u, hu, hm⟩
      · cases hf
      · exact Or.inr ⟨u, List.mem_cons_of_mem _ hu, hm⟩

theorem wfLoop_false (check : Trigger → Check) : ∀ (l : List Trigger) (last : Bool),
    wfLoop check l last = some false → ∀ t ∈ l, check t = .unmatched := by
  intro l
  induction l with
  | nil => intro _ _ t ht; cases ht
  | cons t rest ih =>
    intro last h u hu
    unfold wfLoop at h
    cases hc : check t with
    | error => simp [hc] at h
    | matched => simp [hc] at h
    | unmatched =>
      simp only [hc] at h
      cases hu with
      | head => exact hc
      | tail _ hu => exact ih false h u hu

/-- **M10.** A workflow runs for a document only if one of its triggers of the requested type
really matched it: a workflow without a trigger of that type never runs, a trigger of another
type never counts, and "did not run" means every trigger of that type was checked and none
matched. An error while checking is reported as an error, never as a match. -/
theorem workflow_runs_only_on_matching_trigger (check : Trigger → Check) (triggers : List Trigger)
    (ty : Int) :
    (documentMatchesWorkflow check triggers ty = some true →
        ∃ t ∈ triggers, t.triggerType = ty ∧ check t = .matched) ∧
      (documentMatchesWorkflow check triggers ty = some false →
        ∀ t ∈ triggers, t.triggerType = ty → check t = .unmatched) ∧
      ((∀ t ∈ triggers, t.triggerType ≠ ty) → documentMatchesWorkflow check triggers ty = some false) := by
  unfold documentMatchesWorkflow
  refine ⟨?_, ?_, ?_⟩
  · intro h
    by_cases he : (triggers.filter (fun t => decide (t.triggerType = ty))).isEmpty = true
    · simp [he] at h
    · simp only [he, Bool.false_eq_true, ite_false] at h
      rcases wfLoop_true check _ true h with ⟨hnil, _⟩ | ⟨t, ht, hm⟩
      · rw [hnil] at he; exact absurd rfl he
      · have := List.mem_filter.mp ht
        exact ⟨t, this.1, by simpa using this.2, hm⟩
  · intro h t ht hty
    by_cases he : (triggers.filter (fun t => decide (t.triggerType = ty))).isEmpty = true
    · have hmem : t ∈ triggers.filter (fun t => decide (t.triggerType = ty)) :=
        List.mem_filter.mpr ⟨ht, by simpa using hty⟩
      rw [List.isEmpty_iff] at he
      rw [he] at hmem
      cases hmem
    · simp only [he, Bool.false_eq_true, ite_false] at h
      exact wfLoop_false check _ true h t (List.mem_filter.mpr ⟨ht, by simpa using hty⟩)
  · intro h
    have : triggers.filter (fun t => decide (t.triggerType = ty)) = [] := by
      rw [List.filter_eq_nil_iff]
      intro t ht
      simpa using h t ht
    simp [this]

/-! ## 7. Finding M-1: relative dates with absurd offsets -/

def i64Min : Int := -9223372036854775808
def i64Max : Int := 9223372036854775807

/-- `x as i64` for a whole-valued float: saturating. -/
def satCast (x : Int) : Int := if x < i64Min then i64Min else if x > i64Max then i64Max else x

def inI64 (x : Int) : Bool := decide (i64Min ≤ x ∧ x ≤ i64Max)

/-- `a.checked_add(b)`. -/
def checkedAdd (a b : Int) : Option Int := if inI64 (a + b) then some (a + b) else none

/-- Fixed `apply_delta`, month and year part: `month0` = month of "now" (0..11), result =
(year, month 1..12) or `none` ("no date"). -/
def monthYear (year month0 years months : Int) : Option (Int × Int) :=
  match checkedAdd month0 (satCast months) with
  | none => none
  | some total =>
    match checkedAdd year (satCast years) with
    | none => none
    | some y1 =>
      match checkedAdd y1 (total / 12) with
      | none => none
      | some y => if 1 ≤ y ∧ y ≤ 9999 then some (y, total % 12 + 1) else none

namespace Finding

/-- **M-1 (before the fix).** `now.month0() as i64 + months as i64` was an unchecked `i64` sum:
in November (`month0 = 10`) a text such as "99999999999999999999 months" (the cast saturates
at `i64::MAX`) makes the true sum leave the `i64` range, which is a panic in a build with
overflow checks. The year sum `now.year() + years as i64` has the same problem. -/
theorem month_sum_overflows :
    inI64 (10 + satCast 99999999999999999999) = false ∧
      inI64 (2026 + satCast 99999999999999999999) = false := by decide

end Finding

/-- **M11 (after the fix M-1).** With checked sums no intermediate value leaves `i64`: either
the function reports "no date", or the result is the exact calendar arithmetic (months carried
into years with floor division), the year lies in 1..9999 and the month in 1..12. Offsets small
enough to give a valid year are never refused. -/
theorem relative_month_year_safe (year month0 years months : Int)
    (hm : 0 ≤ month0 ∧ month0 ≤ 11) :
    (∀ y m, monthYear year month0 years months = some (y, m) →
        1 ≤ y ∧ y ≤ 9999 ∧ 1 ≤ m ∧ m ≤ 12 ∧
          y = year + satCast years + (month0 + satCast months) / 12 ∧
          m = (month0 + satCast months) % 12 + 1) ∧
      (-1000000 ≤ years ∧ years ≤ 1000000 → -1000000 ≤ months ∧ months ≤ 1000000 →
        1 ≤ year + years + (month0 + months) / 12 → year + years + (month0 + months) / 12 ≤ 9999 →
        monthYear year month0 years months =
          some (year + years + (month0 + months) / 12, (month0 + months) % 12 + 1)) := by
  constructor
  · intro y m h
    unfold monthYear at h
    cases h1 : checkedAdd month0 (satCast months) with
    | none => simp [h1] at h
    | some total =>
      cases h2 : checkedAdd year (satCast years) with
      | none => simp [h1, h2] at h
      | some y1 =>
        cases h3 : checkedAdd y1 (total / 12) with
        | none => simp [h1, h2, h3] at h
        | some y' =>
          simp only [h1, h2, h3] at h
          split at h
          · rename_i hr
            simp only [Option.some.injEq, Prod.mk.injEq] at h
            obtain ⟨e1, e2⟩ := h
            unfold checkedAdd at h1 h2 h3
            split at h1 <;> simp only [Option.some.injEq, reduceCtorEq] at h1
            split at h2 <;> simp only [Option.some.injEq, reduceCtorEq] at h2
            split at h3 <;> simp only [Option.some.injEq, reduceCtorEq] at h3
            subst h1; subst h2; subst h3; subst e1; subst e2
            refine ⟨hr.1, hr.2, by omega, by omega, rfl, rfl⟩
          · cases h
  · intro hyr hmo hlo hhi
    have s1 : satCast years = years := by
      unfold satCast i64Min i64Max
      have a : ¬ years < -9223372036854775808 := by omega
      have b : ¬ years > 9223372036854775807 := by omega
      simp [a, b]
    have s2 : satCast months = months := by
      unfold satCast i64Min i64Max
      have a : ¬ months < -9223372036854775808 := by omega
      have b : ¬ months > 9223372036854775807 := by omega
      simp [a, b]
    unfold monthYear
    rw [s1, s2]
    have c1 : checkedAdd month0 months = some (month0 + months) := by
      unfold checkedAdd inI64 i64Min i64Max
      have : -9223372036854775808 ≤ month0 + months ∧ month0 + months ≤ 9223372036854775807 := by omega
      simp [this]
    have c2 : checkedAdd year years = some (year + years) := by
      unfold checkedAdd inI64 i64Min i64Max
      have : -9223372036854775808 ≤ year + years ∧ year + years ≤ 9223372036854775807 := by omega
      simp [this]
    have c3 : checkedAdd (year + years) ((month0 + months) / 12) = some (year + years + (month0 + months) / 12) := by
      unfold checkedAdd inI64 i64Min i64Max
      have : -9223372036854775808 ≤ year + years + (month0 + months) / 12 ∧
          year + years + (month0 + months) / 12 ≤ 9223372036854775807 := by omega
      simp [this]
    simp [c1, c2, c3, hlo, hhi]

end PaperRustProof.Matching

#print axioms PaperRustProof.Matching.matches_decision
#print axioms PaperRustProof.Matching.nonblank_has_keyword
#print axioms PaperRustProof.Matching.keyword_search_exact
#print axioms PaperRustProof.Matching.fuzzy_windows_in_bounds
#print axioms PaperRustProof.Matching.suggestions_only_from_candidates
#print axioms PaperRustProof.Matching.suggestion_crop_exact
#print axioms PaperRustProof.Matching.existing_trigger_needs_every_condition
#print axioms PaperRustProof.Matching.prefilter_keeps_matching_documents
#print axioms PaperRustProof.Matching.consumption_trigger_needs_every_condition
#print axioms PaperRustProof.Matching.workflow_runs_only_on_matching_trigger
#print axioms PaperRustProof.Matching.Finding.month_sum_overflows
#print axioms PaperRustProof.Matching.relative_month_year_safe
