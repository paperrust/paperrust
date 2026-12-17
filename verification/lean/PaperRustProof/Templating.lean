/-
  pl-templating: file name templates, sanitising of values, storage paths below the media root.

  Rust modelled (crates/pl-templating/src):
  * `pathvalidate.rs`  : `is_invalid_char`, `sanitize_filename` (replacement, truncation, the
                         `.` / `..` case, trimming; the reserved-name branch by its effect on
                         characters)
  * `filepath.rs`      : `is_safe_relative_path`
  * `file_handling.rs` : `format_filename` (the `-none-` removal and the second path check),
                         the suffixes of `generate_filename`, the loop of
                         `generate_unique_filename`, `delete_empty_directories`
  * `strftime.rs`      : the week number (`%U` / `%W`) and the split of a UTC offset

  Modelling assumptions:
  * Strings are lists of characters. `truncate_bytes` returns a prefix; where it cuts is an
    arbitrary function `cut` (the 255-byte bound itself is the `truncate` theorem in `Files.lean`).
  * Whitespace for the "empty value" test is ASCII whitespace; Unicode whitespace is not modelled
    (it only decides whether the empty string is returned).
  * The reserved-name branch (`CON`, `NUL`, `COM1` …) is a function `under` of which only this is
    used: every character of its result is a character of its input or `_` (it inserts `_`).
  * A path is joined to the media root like `Path::join` / `os.path.join`: a value that starts
    with `/` replaces the root, otherwise the parts between `/` are appended; opening the result
    treats an empty part and `.` as nothing and `..` as "one level up". Symbolic links are not
    modelled. A backslash is refused by `is_safe_relative_path`, so `/` is the only separator on
    every platform.
  * `generate_unique_filename`: `exists k` = a file with the candidate of counter `k` exists,
    `isOld k` = that candidate is the document's current path. The file system does not change
    during the loop (the caller holds the document lock; a race with another writer is not
    covered). The archive shortcut is not modelled.
  * Not modelled: the template engine (minijinja) and its filters, `clean_filepath` (NFC,
    whitespace around `/`), `windows_safe_parts`, the 32 KiB limit of a rendered path, placeholders
    conversion (`convert.rs`), `strftime` directives other than the two calculations named above.
-/

namespace PaperRustProof.Templating

/-! ## 1. Sanitising a value -/

/-- `is_invalid_char`. -/
def invalid (c : Char) : Bool :=
  decide (c.toNat < 32) || decide (c.toNat = 127) || c == '/' || c == ':' || c == '*' || c == '?' || c == '"' ||
    c == '<' || c == '>' || c == '|' || c == '\\'

def isWs (c : Char) : Bool := c == ' ' || (decide (9 ≤ c.toNat) && decide (c.toNat ≤ 13))

/-- `trim_start_matches`. -/
def ltrimP (p : Char → Bool) : List Char → List Char
  | [] => []
  | c :: s => if p c then ltrimP p s else c :: s

/-- `trim_end_matches`. -/
def rtrimP (p : Char → Bool) (s : List Char) : List Char := (ltrimP p s.reverse).reverse

def isSp (c : Char) : Bool := c == ' '
def isSpDot (c : Char) : Bool := c == ' ' || c == '.'

def trimSp (s : List Char) : List Char := rtrimP isSp (ltrimP isSp s)

/-- The trimming at the end of `sanitize_filename` (for a name without leading space and without
trailing space or dot it changes nothing, as in the code, which skips it then). -/
def trim2 (s : List Char) : List Char :=
  if trimSp s = ['.'] ∨ trimSp s = ['.', '.'] then trimSp s else rtrimP isSpDot (trimSp s)

/-- Replacement of invalid characters, then `truncate_bytes`. -/
def core (repl : List Char) (cut : List Char → Nat) (value : List Char) : List Char :=
  (value.flatMap (fun c => if invalid c then repl else [c])).take (cut value)

def finishS (reserved : List Char → Bool) (under : List Char → List Char) (s : List Char) : List Char :=
  if s.all isWs then []
  else if reserved s then under s
  else if s = ['.'] ∨ s = ['.', '.'] then s
  else trim2 s

/-- `sanitize_filename(value, replacement)`. -/
def sanitize (repl : List Char) (cut : List Char → Nat) (reserved : List Char → Bool)
    (under : List Char → List Char) (value : List Char) : List Char :=
  if value.all isWs then [] else finishS reserved under (core repl cut value)

theorem ltrim_mem (p : Char → Bool) (s : List Char) : ∀ c ∈ ltrimP p s, c ∈ s := by
  induction s with
  | nil => intro c h; simp [ltrimP] at h
  | cons x s ih =>
    intro c h
    unfold ltrimP at h
    cases hp : p x with
    | true =>
      simp only [hp, ↓reduceIte] at h
      exact List.mem_cons_of_mem _ (ih c h)
    | false =>
      simp only [hp, Bool.false_eq_true, ↓reduceIte] at h
      exact h

theorem rtrim_mem (p : Char → Bool) (s : List Char) : ∀ c ∈ rtrimP p s, c ∈ s := by
  intro c h
  unfold rtrimP at h
  rw [List.mem_reverse] at h
  exact List.mem_reverse.mp (ltrim_mem p _ c h)

theorem trim2_mem (s : List Char) : ∀ c ∈ trim2 s, c ∈ s := by
  intro c h
  have hsp : ∀ c ∈ trimSp s, c ∈ s := fun c h => ltrim_mem _ _ c (rtrim_mem _ _ c h)
  unfold trim2 at h
  by_cases hd : trimSp s = ['.'] ∨ trimSp s = ['.', '.']
  · simp only [hd, ↓reduceIte] at h
    exact hsp c h
  · simp only [hd, ↓reduceIte] at h
    exact hsp c (rtrim_mem _ _ c h)

/-- **T1.** A sanitised value never contains a path separator or any other character that is
invalid in a file name (`/`, `\`, `:`, `*`, `?`, `"`, `<`, `>`, `|`, control characters, NUL),
whatever the input, as long as the replacement text itself has none (the code uses `-`). So a
document title, correspondent or tag cannot add a directory level to a storage path. -/
theorem sanitized_has_no_separator (repl : List Char) (cut : List Char → Nat) (reserved : List Char → Bool)
    (under : List Char → List Char) (value : List Char)
    (hrepl : ∀ c ∈ repl, invalid c = false)
    (hunder : ∀ s c, c ∈ under s → c ∈ s ∨ c = '_') :
    ∀ c ∈ sanitize repl cut reserved under value, invalid c = false ∧ c ≠ '/' ∧ c ≠ '\\' := by
  have hval : ∀ c : Char, invalid c = false → invalid c = false ∧ c ≠ '/' ∧ c ≠ '\\' := by
    intro c h
    refine ⟨h, ?_, ?_⟩ <;> intro e <;> subst e <;> simp [invalid] at h
  have hcore : ∀ c ∈ core repl cut value, invalid c = false := by
    intro c h
    unfold core at h
    obtain ⟨a, _, hc⟩ := List.mem_flatMap.mp (List.mem_of_mem_take h)
    cases hi : invalid a with
    | true =>
      simp only [hi, ↓reduceIte] at hc
      exact hrepl c hc
    | false =>
      simp only [hi, Bool.false_eq_true, ↓reduceIte, List.mem_singleton] at hc
      rw [hc]; exact hi
  intro c h
  apply hval
  unfold sanitize at h
  by_cases h0 : value.all isWs = true
  · simp [h0] at h
  · simp only [h0, Bool.false_eq_true, ↓reduceIte] at h
    unfold finishS at h
    by_cases h1 : (core repl cut value).all isWs = true
    · simp [h1] at h
    · simp only [h1, Bool.false_eq_true, ↓reduceIte] at h
      by_cases h2 : reserved (core repl cut value) = true
      · simp only [h2, ↓reduceIte] at h
        rcases hunder _ c h with hm | rfl
        · exact hcore c hm
        · decide
      · simp only [h2, Bool.false_eq_true, ↓reduceIte] at h
        by_cases h3 : core repl cut value = ['.'] ∨ core repl cut value = ['.', '.']
        · simp only [h3, ↓reduceIte] at h
          exact hcore c h
        · simp only [h3, ↓reduceIte] at h
          exact hcore c (trim2_mem _ c h)

/-- **T2 (sharpness).** Sanitising does not remove `..`: a value that is exactly `..` (or `..`
with a leading space) comes back as `..`. The sanitiser alone does not keep a path below the
media root; that is the job of `is_safe_relative_path` (T3, T4). -/
theorem dotdot_survives_sanitising :
    sanitize ['-'] (fun _ => 255) (fun _ => false) id ['.', '.'] = ['.', '.'] ∧
      sanitize ['-'] (fun _ => 255) (fun _ => false) id [' ', '.', '.'] = ['.', '.'] ∧
      sanitize ['-'] (fun _ => 255) (fun _ => false) id ['a', '/', '.', '.', '/', 'b'] = ['a', '-', '.', '.', '-', 'b'] := by
  decide

/-! ## 2. A relative path stays below the media root -/

/-- `split('/')`. -/
def splitOn (cur : List Char) : List Char → List (List Char)
  | [] => [cur]
  | c :: s => if c = '/' then cur :: splitOn [] s else splitOn (cur ++ [c]) s

/-- `is_safe_relative_path`. -/
def isSafe (v : List Char) : Bool :=
  !decide ('\\' ∈ v) && !decide (Char.ofNat 0 ∈ v) &&
    (decide (v = []) || (decide (v.head? ≠ some '/') && (splitOn [] v).all (fun p => decide (p ≠ ['.', '.']))))

/-- Where opening `parts` below `acc` ends up. -/
def resolve : List (List Char) → List (List Char) → List (List Char)
  | acc, [] => acc
  | acc, p :: r =>
    if p = [] ∨ p = ['.'] then resolve acc r
    else if p = ['.', '.'] then resolve acc.dropLast r
    else resolve (acc ++ [p]) r

/-- `root.join(v)`, opened: an absolute `v` replaces the root. -/
def joinPath (root : List (List Char)) (v : List Char) : List (List Char) :=
  if v.head? = some '/' then resolve [] (splitOn [] v) else resolve root (splitOn [] v)

theorem resolve_stays (parts : List (List Char)) :
    ∀ acc, parts.all (fun p => decide (p ≠ ['.', '.'])) = true → ∃ tail, resolve acc parts = acc ++ tail := by
  induction parts with
  | nil => intro acc _; exact ⟨[], by simp [resolve]⟩
  | cons p r ih =>
    intro acc h
    simp only [List.all_cons, Bool.and_eq_true, decide_eq_true_eq] at h
    unfold resolve
    by_cases h1 : p = [] ∨ p = ['.']
    · simp only [h1, ↓reduceIte]
      exact ih acc h.2
    · simp only [h1, h.1, ↓reduceIte]
      obtain ⟨tail, ht⟩ := ih (acc ++ [p]) h.2
      exact ⟨p :: tail, by rw [ht]; simp⟩

/-- **T3.** A path that passes `is_safe_relative_path` and is joined to the media root is opened
below the media root: for every root and every accepted value the result is the root followed by
further components. The counterexamples show that each part of the check is needed: `..` and an
absolute value leave the root. -/
theorem safe_path_stays_below_root (root : List (List Char)) (v : List Char) (h : isSafe v = true) :
    (∃ tail, joinPath root v = root ++ tail) ∧
      joinPath [['m']] ['.', '.', '/', 'x'] = [['x']] ∧ joinPath [['m']] ['/', 'x'] = [['x']] ∧
      isSafe ['.', '.', '/', 'x'] = false ∧ isSafe ['/', 'x'] = false ∧ isSafe ['a', '\\', '.', '.'] = false := by
  refine ⟨?_, by decide, by decide, by decide, by decide, by decide⟩
  unfold isSafe at h
  simp only [Bool.and_eq_true, Bool.or_eq_true, decide_eq_true_eq] at h
  rcases h.2 with he | ⟨hh, hp⟩
  · subst he
    exact ⟨[], by simp [joinPath, splitOn, resolve]⟩
  · unfold joinPath
    simp only [hh, ↓reduceIte]
    exact resolve_stays _ root hp

/-! ## 3. `format_filename`: removing "none" parts -/

/-- `str::replace(pat, rep)` (`fuel` = length of the text). -/
def replaceAll (pat rep : List Char) : Nat → List Char → List Char
  | 0, s => s
  | _ + 1, [] => []
  | f + 1, c :: s =>
    if pat.isPrefixOf (c :: s) then rep ++ replaceAll pat rep f ((c :: s).drop pat.length)
    else c :: replaceAll pat rep f s

def rep (pat r s : List Char) : List Char := replaceAll pat r s.length s

def NONE : List Char := ['-', 'n', 'o', 'n', 'e', '-']

/-- The `remove_none` chain of `format_filename`. -/
def stripNone (s : List Char) : List Char :=
  let a := rep ('/' :: NONE ++ ['/']) ['/'] s
  let b := rep (' ' :: NONE) [] a
  let c := rep NONE [] b
  rtrimP (· == '/') (ltrimP (· == '/') c)

/-- The path after the removal and after the remaining `-none-` became `none`. -/
def finalForm (removeNone : Bool) (rendered : List Char) : List Char :=
  rep NONE ['n', 'o', 'n', 'e'] (if removeNone then stripNone rendered else rendered)

/-- `format_filename` after rendering: the rendered path was checked once; `none` = `UnsafePath`. -/
def formatFilename (removeNone : Bool) (rendered : List Char) : Option (List Char) :=
  if !isSafe rendered then none
  else if isSafe (finalForm removeNone rendered) then some (finalForm removeNone rendered) else none

/-- The same without the second check (what a single check before the removal would give). -/
def formatFilenameUnchecked (removeNone : Bool) (rendered : List Char) : Option (List Char) :=
  if !isSafe rendered then none else some (finalForm removeNone rendered)

/-- **T4.** A storage path that `format_filename` returns has passed the path check in its final
form, so with T3 it lies below the media root. The second check is needed: the rendered path
`.-none-./x` (dots from the template around an empty value) is harmless, but removing `-none-`
makes it `../x`; one check before the removal would hand out a path that leaves the media root. -/
theorem format_result_is_safe (removeNone : Bool) (rendered v : List Char) (root : List (List Char))
    (h : formatFilename removeNone rendered = some v) :
    isSafe v = true ∧ (∃ tail, joinPath root v = root ++ tail) ∧
      (let r := ['.', '-', 'n', 'o', 'n', 'e', '-', '.', '/', 'x']
       isSafe r = true ∧ formatFilenameUnchecked true r = some ['.', '.', '/', 'x'] ∧
         formatFilename true r = none) := by
  have hs : isSafe v = true := by
    unfold formatFilename at h
    by_cases h1 : isSafe rendered = true
    · simp only [h1, Bool.not_true, Bool.false_eq_true, ↓reduceIte] at h
      by_cases hw : isSafe (finalForm removeNone rendered) = true
      · simp only [hw, ↓reduceIte, Option.some.injEq] at h
        rw [← h]; exact hw
      · simp [hw] at h
    · simp [h1] at h
  exact ⟨hs, (safe_path_stays_below_root root v hs).1, by decide⟩

/-- **T5.** The suffixes `generate_filename` appends to the last path component (`_vN`, `_NN`,
the file type) never turn it into `.`, `..` or nothing and add no directory level: it is enough
that the suffix has one character that is not a dot and no separator. -/
theorem suffix_keeps_component (name suffix : List Char) (c : Char) (hc : c ∈ suffix) (hd : c ≠ '.')
    (hsep : '/' ∉ name ∧ '/' ∉ suffix) :
    name ++ suffix ≠ [] ∧ name ++ suffix ≠ ['.'] ∧ name ++ suffix ≠ ['.', '.'] ∧ '/' ∉ name ++ suffix := by
  have hm : c ∈ name ++ suffix := List.mem_append_right _ hc
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro e; rw [e] at hm; cases hm
  · intro e; rw [e] at hm; simp at hm; exact hd hm
  · intro e; rw [e] at hm; simp at hm; exact hd hm
  · intro hmem
    rcases List.mem_append.mp hmem with h | h
    · exact hsep.1 h
    · exact hsep.2 h

/-! ## 4. The unique-name counter -/

/-- The loop of `generate_unique_filename`; `max` = `MAX_UNIQUE_ATTEMPTS`. `none` = error. -/
def uniq (isOld ex : Nat → Bool) (max : Nat) : Nat → Nat → Option Nat
  | 0, _ => none
  | f + 1, c =>
    if isOld c then some c
    else if ex c then (if c + 1 > max then none else uniq isOld ex max f (c + 1))
    else some c

/-- **T6.** The counter that is returned names a path that is free or is the document's own
current path; every smaller counter named an existing file of another document (so the smallest
possible counter is taken); and it never exceeds the attempt limit. -/
theorem unique_name_is_free (isOld ex : Nat → Bool) (max : Nat) :
    ∀ fuel c r, c ≤ max → uniq isOld ex max fuel c = some r →
      c ≤ r ∧ r ≤ max ∧ (isOld r = true ∨ ex r = false) ∧
        ∀ k, c ≤ k → k < r → ex k = true ∧ isOld k = false := by
  intro fuel
  induction fuel with
  | zero => intro c r _ h; simp [uniq] at h
  | succ fuel ih =>
    intro c r hc h
    unfold uniq at h
    cases ho : isOld c with
    | true =>
      simp only [ho, ↓reduceIte, Option.some.injEq] at h
      subst h
      exact ⟨Nat.le_refl _, hc, Or.inl ho, fun k h1 h2 => by omega⟩
    | false =>
      cases he : ex c with
      | false =>
        simp only [ho, he, Bool.false_eq_true, ↓reduceIte, Option.some.injEq] at h
        subst h
        exact ⟨Nat.le_refl _, hc, Or.inr he, fun k h1 h2 => by omega⟩
      | true =>
        simp only [ho, he, Bool.false_eq_true, ↓reduceIte] at h
        by_cases hm : c + 1 > max
        · simp [hm] at h
        · simp only [hm, ↓reduceIte] at h
          obtain ⟨h1, h2, h3, h4⟩ := ih (c + 1) r (by omega) h
          refine ⟨by omega, h2, h3, ?_⟩
          intro k hk1 hk2
          by_cases hk : k = c
          · rw [hk]; exact ⟨he, ho⟩
          · exact h4 k (by omega) hk2

/-- **T7.** The loop ends: after at most `max + 1` probes it has returned a counter or the error.
More steps than that change nothing, however many files exist. -/
theorem unique_name_terminates (isOld ex : Nat → Bool) (max : Nat) :
    ∀ n c, c + n = max → ∀ fuel, fuel ≥ n + 1 → uniq isOld ex max fuel c = uniq isOld ex max (n + 1) c := by
  intro n
  induction n with
  | zero =>
    intro c hc fuel hf
    cases fuel with
    | zero => omega
    | succ f =>
      have hgt : c + 1 > max := by omega
      simp [uniq, hgt]
  | succ n ih =>
    intro c hc fuel hf
    cases fuel with
    | zero => omega
    | succ f =>
      have hgt : ¬ c + 1 > max := by omega
      have := ih (c + 1) (by omega) f (by omega)
      simp only [uniq, hgt, ↓reduceIte, this]

/-! ## 5. Removing empty directories -/

/-- The loop of `delete_empty_directories`: the directories removed, in order. -/
def delLoop (isEmpty : List Nat → Bool) (root : List Nat) : Nat → List Nat → List (List Nat)
  | 0, _ => []
  | f + 1, dir =>
    if dir = root then []
    else if isEmpty dir then dir :: delLoop isEmpty root f dir.dropLast
    else []

/-- `delete_empty_directories(directory, root)`. -/
def deleteEmpty (isDir isEmpty : List Nat → Bool) (root dir : List Nat) (fuel : Nat) : List (List Nat) :=
  if isDir dir && decide (dir.take root.length = root) then delLoop isEmpty root fuel dir else []

theorem delLoop_spec (isEmpty : List Nat → Bool) (root : List Nat) :
    ∀ fuel rest, ∀ d ∈ delLoop isEmpty root fuel (root ++ rest),
      ∃ r, r ≠ [] ∧ d = root ++ r ∧ isEmpty d = true := by
  intro fuel
  induction fuel with
  | zero => intro rest d h; simp [delLoop] at h
  | succ fuel ih =>
    intro rest d h
    unfold delLoop at h
    by_cases h1 : root ++ rest = root
    · simp [h1] at h
    · have hne : rest ≠ [] := by
        intro e; apply h1; rw [e]; simp
      cases h2 : isEmpty (root ++ rest) with
      | false => simp [h1, h2] at h
      | true =>
        simp only [h1, h2, ↓reduceIte, List.mem_cons] at h
        rcases h with rfl | h
        · exact ⟨rest, hne, rfl, h2⟩
        · rw [List.dropLast_append_of_ne_nil hne] at h
          exact ih rest.dropLast d h

/-- **T8.** Cleaning up after a move or delete removes only directories that are empty and lie
strictly below the given root: the root itself (the media directory) is never removed, and
nothing outside it is touched, whatever directory the caller passes. -/
theorem only_empty_dirs_below_root (isDir isEmpty : List Nat → Bool) (root dir : List Nat) (fuel : Nat) :
    ∀ d ∈ deleteEmpty isDir isEmpty root dir fuel, ∃ r, r ≠ [] ∧ d = root ++ r ∧ isEmpty d = true := by
  intro d h
  unfold deleteEmpty at h
  by_cases hc : (isDir dir && decide (dir.take root.length = root)) = true
  · simp only [hc, ↓reduceIte] at h
    simp only [Bool.and_eq_true, decide_eq_true_eq] at hc
    have hd : dir = root ++ dir.drop root.length := by
      have := (List.take_append_drop root.length dir).symm
      rw [hc.2] at this
      exact this
    rw [hd] at h
    exact delLoop_spec isEmpty root fuel _ d h
  · simp [hc] at h

/-! ## 6. Date formats -/

/-- **T9.** `strftime`: the week number of `%U` / `%W` is between 0 and 53 for every day of a
year, and a UTC offset is split into hours, minutes and seconds without loss, minutes and seconds
below 60. -/
theorem strftime_numbers (yday wday secs : Nat) (hy : yday ≤ 365) (hw : wday ≤ 6) :
    (yday + 7 - wday) / 7 ≤ 53 ∧
      secs / 3600 * 3600 + secs % 3600 / 60 * 60 + secs % 60 = secs ∧ secs % 3600 / 60 < 60 ∧ secs % 60 < 60 := by
  omega

end PaperRustProof.Templating

#print axioms PaperRustProof.Templating.sanitized_has_no_separator
#print axioms PaperRustProof.Templating.dotdot_survives_sanitising
#print axioms PaperRustProof.Templating.safe_path_stays_below_root
#print axioms PaperRustProof.Templating.format_result_is_safe
#print axioms PaperRustProof.Templating.suffix_keeps_component
#print axioms PaperRustProof.Templating.unique_name_is_free
#print axioms PaperRustProof.Templating.unique_name_terminates
#print axioms PaperRustProof.Templating.only_empty_dirs_below_root
#print axioms PaperRustProof.Templating.strftime_numbers
