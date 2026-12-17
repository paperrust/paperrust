/-
  pl-classifier: training and use of the automatic classifier.

  Rust modelled (crates/pl-classifier/src):
  * `model.rs`   : `SingleLabel::predict` (argmax, class -1, threshold),
                   `SingleLabel::predict_proba` / `fit_single` (shape of the outputs),
                   `TagModel::predict` (both binarizers) with the tag plan of `train`,
                   `check_target_cells` and the target matrices of `train` / `fit_single`,
                   `balanced_weights`, the "nothing changed" test of `train`, `le_i32`
                   (`training_hash`), `DocumentClassifier::from_bytes`, `load_classifier`
  * `rng.rs`     : `Rng::below`, `Rng::next_f64` (ranges)
  * `metrics.rs` : `f1`

  Modelling assumptions:
  * Probabilities are modelled as integers (any totally ordered values; only comparisons are
    used). NaN is not modelled: with a NaN probability the Rust code, like numpy, keeps index 0
    and does not apply the threshold.
  * `usize` is 64 bit. Class lists are sorted and free of duplicates (`sort_unstable` + `dedup`),
    modelled as `Nodup`.
  * HMAC verification, JSON parsing and the file system are given results; SHA-256 is not
    modelled.
  * Not modelled: all floating-point arithmetic (Naive Bayes, MLP forward pass and training,
    softmax, Adam), the vectorizer and text preprocessing, the xoshiro generator itself and the
    rejection loop of `below` (ends with probability 1), `save` (partial file, rename).
-/

namespace PaperRustProof.Classifier

/-! ## 1. Single-label prediction: argmax, "none" class, threshold -/

/-- The loop `for (i, &p) in probas.iter().enumerate() { if p > probas[best] { best = i } }`
with the running best index and its value. -/
def argLoop : Nat → Int → Nat → List Int → Nat × Int
  | best, bv, _, [] => (best, bv)
  | best, bv, i, p :: ps => if p > bv then argLoop i p (i + 1) ps else argLoop best bv (i + 1) ps

/-- `best` after the loop (0 for an empty list). -/
def bestIndex : List Int → Nat
  | [] => 0
  | p0 :: ps => (argLoop 0 p0 0 (p0 :: ps)).1

theorem argLoop_spec : ∀ (l : List Int) (best : Nat) (bv : Int) (i : Nat),
    bv ≤ (argLoop best bv i l).2 ∧ (∀ x ∈ l, x ≤ (argLoop best bv i l).2) ∧
      (argLoop best bv i l = (best, bv) ∨
        (i ≤ (argLoop best bv i l).1 ∧ (argLoop best bv i l).1 < i + l.length ∧
          l[(argLoop best bv i l).1 - i]? = some (argLoop best bv i l).2 ∧
          bv < (argLoop best bv i l).2 ∧
          ∀ j x, j < (argLoop best bv i l).1 - i → l[j]? = some x → x < (argLoop best bv i l).2)) := by
  intro l
  induction l with
  | nil => intro best bv i; simp [argLoop]
  | cons p ps ih =>
    intro best bv i
    by_cases hp : p > bv
    · have hstep : argLoop best bv i (p :: ps) = argLoop i p (i + 1) ps := by simp [argLoop, hp]
      rw [hstep]
      obtain ⟨h1, h2, h3⟩ := ih i p (i + 1)
      refine ⟨by omega, ?_, Or.inr ?_⟩
      · intro x hx
        cases hx with
        | head => exact h1
        | tail _ hx => exact h2 x hx
      · rcases h3 with h3 | ⟨a, b, c, d, e⟩
        · rw [h3]
          refine ⟨Nat.le_refl _, by simp, by simp, by simpa using hp, ?_⟩
          intro j x hj; simp at hj
        · refine ⟨by omega, by simp only [List.length_cons]; omega, ?_, by omega, ?_⟩
          · have hidx : (argLoop i p (i + 1) ps).1 - i = ((argLoop i p (i + 1) ps).1 - (i + 1)) + 1 := by omega
            rw [hidx, List.getElem?_cons_succ]
            exact c
          · intro j x hj hx
            cases j with
            | zero =>
              simp only [List.getElem?_cons_zero, Option.some.injEq] at hx
              omega
            | succ j' =>
              rw [List.getElem?_cons_succ] at hx
              exact e j' x (by omega) hx
    · have hstep : argLoop best bv i (p :: ps) = argLoop best bv (i + 1) ps := by simp [argLoop, hp]
      rw [hstep]
      obtain ⟨h1, h2, h3⟩ := ih best bv (i + 1)
      refine ⟨h1, ?_, ?_⟩
      · intro x hx
        cases hx with
        | head => omega
        | tail _ hx => exact h2 x hx
      · rcases h3 with h3 | ⟨a, b, c, d, e⟩
        · exact Or.inl h3
        · refine Or.inr ⟨by omega, by simp only [List.length_cons]; omega, ?_, d, ?_⟩
          · have hidx : (argLoop best bv (i + 1) ps).1 - i = ((argLoop best bv (i + 1) ps).1 - (i + 1)) + 1 := by omega
            rw [hidx, List.getElem?_cons_succ]
            exact c
          · intro j x hj hx
            cases j with
            | zero =>
              simp only [List.getElem?_cons_zero, Option.some.injEq] at hx
              omega
            | succ j' =>
              rw [List.getElem?_cons_succ] at hx
              exact e j' x (by omega) hx

theorem bestIndex_spec (probas : List Int) (hne : probas ≠ []) :
    ∃ pb, probas[bestIndex probas]? = some pb ∧ (∀ x ∈ probas, x ≤ pb) ∧
      ∀ j x, j < bestIndex probas → probas[j]? = some x → x < pb := by
  cases probas with
  | nil => exact absurd rfl hne
  | cons p0 ps =>
    obtain ⟨_, h2, h3⟩ := argLoop_spec (p0 :: ps) 0 p0 0
    show ∃ pb, (p0 :: ps)[(argLoop 0 p0 0 (p0 :: ps)).1]? = some pb ∧ (∀ x ∈ p0 :: ps, x ≤ pb) ∧
      ∀ j x, j < (argLoop 0 p0 0 (p0 :: ps)).1 → (p0 :: ps)[j]? = some x → x < pb
    rcases h3 with h3 | ⟨_, _, c, _, e⟩
    · rw [h3] at h2
      rw [h3]
      refine ⟨p0, by simp, h2, ?_⟩
      intro j x hj; simp at hj
    · simp only [Nat.sub_zero] at c e
      exact ⟨_, c, h2, e⟩

/-- `SingleLabel::predict`: `none` = no suggestion. -/
def predict (classes : List Int) (probas : List Int) (threshold : Int) : Option Int :=
  match classes[bestIndex probas]? with
  | none => none
  | some c =>
    if c = -1 then none
    else if threshold > 0 ∧ (probas[bestIndex probas]?).getD 0 < threshold then none
    else some c

/-- **C1.** A suggested correspondent, type or storage path is always the class with the highest
probability (on a tie the first one), the index used is inside both lists, the class "none"
(-1) is never suggested, and with a threshold above 0 the best probability reached it. -/
theorem prediction_is_best_class (classes probas : List Int) (threshold c : Int)
    (hne : probas ≠ []) (h : predict classes probas threshold = some c) :
    ∃ best pb, best < probas.length ∧ classes[best]? = some c ∧ probas[best]? = some pb ∧
      c ≠ -1 ∧ (∀ x ∈ probas, x ≤ pb) ∧ (∀ j x, j < best → probas[j]? = some x → x < pb) ∧
      (0 < threshold → threshold ≤ pb) := by
  obtain ⟨pb, hpb, hmax, hfirst⟩ := bestIndex_spec probas hne
  unfold predict at h
  cases hc : classes[bestIndex probas]? with
  | none => simp [hc] at h
  | some c' =>
    simp only [hc] at h
    split at h
    · cases h
    · rename_i hc1
      split at h
      · cases h
      · rename_i hth
        simp only [Option.some.injEq] at h
        subst h
        have hlt : bestIndex probas < probas.length := by
          apply Classical.byContradiction
          intro hn
          rw [List.getElem?_eq_none (by omega)] at hpb
          cases hpb
        refine ⟨bestIndex probas, pb, hlt, hc, hpb, hc1, hmax, hfirst, ?_⟩
        intro hpos
        rw [hpb] at hth
        simp only [Option.getD_some] at hth
        omega

/-- Number of probabilities `predict_proba` returns for the estimator `fit_single` builds for
`k` classes: Naive Bayes (`nb = true`): constant for one class, otherwise one per class;
MLP: one logistic output for `k ≤ 2` (reported as `[1-p]` or `[1-p, p]`), softmax with `k`
outputs otherwise. -/
def probaLen (nb : Bool) (k : Nat) : Nat :=
  if nb then (if k = 1 then 1 else k)
  else if k ≤ 2 then (if k = 1 then 1 else 2)
  else k

/-- **C2.** For every model the training builds from at least one document, the estimator
returns exactly one probability per class, so the best index always names a class and a
suggestion is never dropped or shifted by a length mismatch. -/
theorem proba_count_matches_classes (nb : Bool) (k : Nat) (hk : 1 ≤ k) : probaLen nb k = k := by
  unfold probaLen
  cases nb
  · by_cases h2 : k ≤ 2
    · by_cases h1 : k = 1
      · simp [h1]
      · simp only [Bool.false_eq_true, ite_false, h2, ite_true, h1]; omega
    · simp [h2]
  · by_cases h1 : k = 1
    · simp [h1]
    · simp [h1]

/-! ## 2. Tag prediction -/

/-- `TagBinarizer::MultiLabel`: tags whose output is above 0.5 (`over`), in class order. -/
def predictMulti (classes : List Int) (over : List Bool) : List Int :=
  ((classes.zip over).filter (fun p => p.2)).map (fun p => p.1)

/-- `TagBinarizer::Label`: `none` stands for an index panic. -/
def predictLabel (classes : List Int) (over : Bool) : Option (List Int) :=
  match classes with
  | [] => none
  | [c] => some (if c ≠ -1 then [c] else [])
  | c0 :: c1 :: _ => some (if (if over then c1 else c0) ≠ -1 then [if over then c1 else c0] else [])

theorem nodup_two_values (l : List Int) (a b : Int) (hn : l.Nodup)
    (h : ∀ x ∈ l, x = a ∨ x = b) : l.length ≤ 2 := by
  match l, hn, h with
  | [], _, _ => simp
  | [_], _, _ => simp
  | [_, _], _, _ => simp
  | x :: y :: z :: rest, hn, h =>
    simp only [List.nodup_cons, List.mem_cons, not_or] at hn
    have hx := h x (by simp)
    have hy := h y (by simp)
    have hz := h z (by simp)
    obtain ⟨⟨hxy, hxz, _⟩, ⟨hyz, _⟩, _⟩ := hn
    omega

/-- **C3.** Suggested tags are always tags the model was trained on: with several tags exactly
those whose output is above 0.5; with a single tag the class list built by the training (the
tag and/or "none", from at least one document) has one or two entries, so the lookup cannot
fail, and "none" (-1) is never returned as a tag. -/
theorem tag_prediction_safe (classes : List Int) (over : List Bool) (p : Bool) (tag : Int) :
    (∀ x ∈ predictMulti classes over, x ∈ classes ∧ (x, true) ∈ classes.zip over) ∧
      (classes ≠ [] → classes.Nodup → (∀ x ∈ classes, x = tag ∨ x = -1) →
        ∃ out, predictLabel classes p = some out ∧ (-1 : Int) ∉ out ∧ ∀ x ∈ out, x ∈ classes) := by
  constructor
  · intro x hx
    unfold predictMulti at hx
    simp only [List.mem_map, List.mem_filter] at hx
    obtain ⟨⟨a, b⟩, ⟨hmem, hb⟩, rfl⟩ := hx
    simp only at hb
    subst hb
    exact ⟨(List.of_mem_zip hmem).1, hmem⟩
  · intro hne hn hval
    have hlen := nodup_two_values classes tag (-1) hn hval
    match classes, hne, hlen with
    | [], hne, _ => exact absurd rfl hne
    | [c], _, _ =>
      by_cases hc : c = -1
      · exact ⟨[], by simp [predictLabel, hc], by simp, by simp⟩
      · exact ⟨[c], by simp [predictLabel, hc], by simpa using fun h => hc h.symm, by simp⟩
    | [c0, c1], _, _ =>
      cases p with
      | false =>
        by_cases hc : c0 = -1
        · exact ⟨[], by simp [predictLabel, hc], by simp, by simp⟩
        · exact ⟨[c0], by simp [predictLabel, hc], by simpa using fun h => hc h.symm, by simp⟩
      | true =>
        by_cases hc : c1 = -1
        · exact ⟨[], by simp [predictLabel, hc], by simp, by simp⟩
        · exact ⟨[c1], by simp [predictLabel, hc], by simpa using fun h => hc h.symm, by simp⟩
    | _ :: _ :: _ :: _, _, hlen => simp at hlen

/-! ## 3. Training: sizes and indices -/

def usizeMax : Nat := 18446744073709551615
def maxTargetCells : Nat := 268435456

/-- `check_target_cells(rows, classes)`: `true` = `Ok(())`. -/
def checkTargetCells (rows classes : Nat) : Bool :=
  decide (rows * classes ≤ usizeMax) && decide (rows * classes ≤ maxTargetCells)

/-- **C4.** A dense target matrix is only built after the size check: its cell count
`documents × classes` is at most 2^28 (so the multiplication cannot overflow and at most 1 GiB
is allocated), every write `y[i·k + c]` with `i < documents`, `c < k` lies inside it, and the
check made in `train` for a single-label model (`documents × (n + 1)` for `n` distinct objects)
covers the matrix really built, which has at most `n + 1` classes. -/
theorem target_matrix_bounded (rows classes k i c : Nat)
    (hcheck : checkTargetCells rows classes = true) (hk : k ≤ classes) (hi : i < rows) (hc : c < k) :
    rows * classes ≤ 268435456 ∧ rows * k ≤ 268435456 ∧ i * k + c < rows * k := by
  unfold checkTargetCells maxTargetCells at hcheck
  simp only [Bool.and_eq_true, decide_eq_true_eq] at hcheck
  have h1 : rows * k ≤ rows * classes := Nat.mul_le_mul_left _ hk
  have h2 : (i + 1) * k ≤ rows * k := Nat.mul_le_mul_right _ hi
  have h3 : (i + 1) * k = i * k + k := Nat.succ_mul i k
  refine ⟨hcheck.2, by omega, by omega⟩

/-- **C5.** The class weights "balanced" never divide by zero: every document's class occurs
at least once (its own row), and at least one class is present, so the divisor
`present × count(class)` is positive for every row. -/
theorem balanced_weights_defined (classOfRow : List Nat) (present : Nat) (c : Nat)
    (hc : c ∈ classOfRow) (hp : present = (classOfRow.eraseDups).length) :
    0 < classOfRow.count c ∧ 0 < present ∧ 0 < present * classOfRow.count c := by
  have h1 : 0 < classOfRow.count c := List.count_pos_iff.mpr hc
  have h2 : 0 < present := by
    subst hp
    cases classOfRow with
    | nil => cases hc
    | cons a l => simp [List.eraseDups_cons]
  exact ⟨h1, h2, Nat.mul_pos h2 h1⟩

/-! ## 4. When training is skipped; the label hash -/

/-- The "nothing changed" test of `train`: `true` = return `Ok(false)` without retraining. -/
def skipTraining (lastChange : Option Int) (latest : Int) (hashEqual languageEqual : Bool) : Bool :=
  (match lastChange with | some t => decide (t ≥ latest) | none => false) && hashEqual && languageEqual

/-- **C6.** Training is skipped only if the stored model saw every document change (its time is
not older than the newest change), the label hash is the same and the language is the same. A
newer document, any changed label or a changed language always retrains; a model that was never
trained always trains. -/
theorem skip_only_when_unchanged (lastChange : Option Int) (latest : Int) (hashEqual languageEqual : Bool) :
    skipTraining lastChange latest hashEqual languageEqual = true ↔
      (∃ t, lastChange = some t ∧ latest ≤ t) ∧ hashEqual = true ∧ languageEqual = true := by
  unfold skipTraining
  cases lastChange with
  | none => simp
  | some t => simp [Bool.and_eq_true, and_assoc]

/-- `le_i32(v)`: the four bytes as the number `v mod 2^32`; `none` = `LabelOutOfRange`. -/
def leI32 (v : Int) : Option Int :=
  if -2147483648 ≤ v ∧ v ≤ 2147483647 then some (v % 4294967296) else none

/-- **C7.** Every label enters the hash unambiguously: a label outside the 32-bit range stops
the training with an error instead of being cut off, and two different labels inside the range
never give the same four bytes ("none" = -1 included). -/
theorem label_encoding_injective (v w : Int) :
    ((v < -2147483648 ∨ 2147483647 < v) → leI32 v = none) ∧
      (∀ a, leI32 v = some a → leI32 w = some a → v = w) := by
  constructor
  · intro h
    unfold leI32
    have : ¬ (-2147483648 ≤ v ∧ v ≤ 2147483647) := by omega
    simp [this]
  · intro a hv hw
    unfold leI32 at hv hw
    split at hv <;> simp only [Option.some.injEq, reduceCtorEq] at hv
    split at hw <;> simp only [Option.some.injEq, reduceCtorEq] at hw
    omega

/-! ## 5. Loading a model file -/

inductive LoadError where
  | corrupt | incompatible (v : Nat) | io
deriving DecidableEq

/-- What `from_bytes` sees of a file. -/
structure FileView where
  len : Nat
  signatureOk : Bool
  magicOk : Bool
  /-- version field of the JSON (`none` = not parsable) -/
  version : Option Nat
  /-- the whole model parses -/
  bodyOk : Bool

/-- `DocumentClassifier::from_bytes` (`FORMAT_VERSION = 1`, `HMAC_SIZE = 32`): `none` = model. -/
def fromBytes (f : FileView) : Option LoadError :=
  if f.len ≤ 32 then some .corrupt
  else if !f.signatureOk then some .corrupt
  else if !f.magicOk then some .corrupt
  else
    match f.version with
    | none => some .corrupt
    | some v => if v ≠ 1 then some (.incompatible v) else if !f.bodyOk then some .corrupt else none

/-- `load_classifier`: (file deleted, model returned). `readOk = false` = IO error on reading. -/
def loadClassifier (exists_ readOk : Bool) (f : FileView) : Bool × Bool :=
  if !exists_ then (false, false)
  else if !readOk then (false, false)
  else
    match fromBytes f with
    | none => (false, true)
    | some .io => (false, false)
    | some _ => (true, false)

/-- **C8.** A model file is used only if it is longer than the signature, its signature over
the whole payload is valid, the magic and format version are right and the body parses; the
signature is checked before anything of the content is interpreted, and a wrong version is
reported as such. The file is deleted (to be trained again) exactly when it was read and
rejected; a missing or unreadable file is never deleted, and a deleted file is never used. -/
theorem model_file_checked_before_use (exists_ readOk : Bool) (f : FileView) :
    (fromBytes f = none ↔
        32 < f.len ∧ f.signatureOk = true ∧ f.magicOk = true ∧ f.version = some 1 ∧ f.bodyOk = true) ∧
      (f.signatureOk = false → fromBytes f = some .corrupt) ∧
      (∀ v, 32 < f.len → f.signatureOk = true → f.magicOk = true → f.version = some v → v ≠ 1 →
        fromBytes f = some (.incompatible v)) ∧
      ((loadClassifier exists_ readOk f).2 = true ↔ exists_ = true ∧ readOk = true ∧ fromBytes f = none) ∧
      ((loadClassifier exists_ readOk f).1 = true ↔
        exists_ = true ∧ readOk = true ∧ fromBytes f ≠ none) := by
  have hio : fromBytes f ≠ some .io := by
    unfold fromBytes
    split; · simp
    split; · simp
    split; · simp
    split
    · simp
    · split
      · simp
      · split <;> simp
  refine ⟨?_, ?_, ?_, ?_, ?_⟩
  · unfold fromBytes
    obtain ⟨len, s, m, v, b⟩ := f
    simp only
    by_cases hl : len ≤ 32
    · simp [hl]; omega
    · cases s <;> cases m <;> cases v with
      | none => simp [hl]
      | some n =>
        by_cases hn : n = 1 <;> cases b <;> simp [hl, hn] <;> omega
  · intro hs
    unfold fromBytes
    simp only [hs, Bool.not_false, ite_true]
    split <;> rfl
  · intro v hl hs hm hv hne
    unfold fromBytes
    have : ¬ f.len ≤ 32 := by omega
    simp [this, hs, hm, hv, hne]
  · unfold loadClassifier
    cases exists_ <;> cases readOk <;> simp
    cases hfb : fromBytes f with
    | none => simp
    | some e => cases e <;> simp
  · unfold loadClassifier
    cases exists_ <;> cases readOk <;> simp
    cases hfb : fromBytes f with
    | none => simp
    | some e =>
      cases e with
      | io => exact absurd hfb hio
      | corrupt => simp
      | incompatible v => simp

/-! ## 6. Number ranges of the helpers -/

/-- `f1(tp, fp, fn)`: numerator and denominator; `none` = the guarded case `d == 0` (result 0). -/
def f1Parts (tp fp fn : Nat) : Option (Nat × Nat) :=
  if 2 * tp + fp + fn = 0 then none else some (2 * tp, 2 * tp + fp + fn)

/-- **C9.** The helpers stay in range: the random index of `Rng::below(n)` is the high half of
`x · n` for a 64-bit `x` and therefore always below `n` (shuffling never indexes outside the
list); `next_f64` is built from 53 bits and therefore in [0, 1); the F1 score never divides by
zero and never exceeds 1. -/
theorem helper_ranges (x n tp fp fn : Nat) (hx : x < 18446744073709551616) (hn : 0 < n) :
    (x * n) / 18446744073709551616 < n ∧
      x / 2048 < 9007199254740992 ∧
      (∀ num den, f1Parts tp fp fn = some (num, den) → 0 < den ∧ num ≤ den) ∧
      (f1Parts tp fp fn = none → tp = 0 ∧ fp = 0 ∧ fn = 0) := by
  refine ⟨?_, by omega, ?_, ?_⟩
  · apply (Nat.div_lt_iff_lt_mul (by decide : 0 < 18446744073709551616)).mpr
    have h : x * n < 18446744073709551616 * n := Nat.mul_lt_mul_of_pos_right hx hn
    rw [Nat.mul_comm n]
    exact h
  · intro num den h
    unfold f1Parts at h
    split at h
    · cases h
    · simp only [Option.some.injEq, Prod.mk.injEq] at h
      omega
  · intro h
    unfold f1Parts at h
    split at h
    · omega
    · cases h

end PaperRustProof.Classifier

#print axioms PaperRustProof.Classifier.prediction_is_best_class
#print axioms PaperRustProof.Classifier.proba_count_matches_classes
#print axioms PaperRustProof.Classifier.tag_prediction_safe
#print axioms PaperRustProof.Classifier.target_matrix_bounded
#print axioms PaperRustProof.Classifier.balanced_weights_defined
#print axioms PaperRustProof.Classifier.skip_only_when_unchanged
#print axioms PaperRustProof.Classifier.label_encoding_injective
#print axioms PaperRustProof.Classifier.model_file_checked_before_use
#print axioms PaperRustProof.Classifier.helper_ranges
