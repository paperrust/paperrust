/-
  pl-files: download, preview, thumbnail, share links, bulk download (ZIP).

  Rust modelled (crates/pl-files/src):
  * `files.rs`       : `guarded_conditional_view` (order: authorize, validators, precondition, view)
  * `conditional.rs` : `evaluate` (the four precondition steps), `finish` (which answers carry
                       validators)
  * `share.rs`       : `inner` (document link and bundle), `creator_may_share`,
                       `bundle_absolute_path` (finding F-1, before and after the fix)
  * `naming.rs`      : `django_content_disposition` (quoted form), the ASCII fallback of
                       `serve_file_disposition`, `url_quote`, `truncate_utf8`, `public_filename`
                       (before `sanitize_filename`)
  * `bulk.rs`        : `UniqueNames::unique` (counter with memo), `plan` (names of one archive),
                       the size budget of `build_zip`
  * `zipw.rs`        : the 32-bit / ZIP64 choice for sizes and offsets, the local-header check,
                       `SkipRange::write`

  pl-files has no HTTP `Range` handling (files are always sent whole), so there is no range
  arithmetic to prove.

  Modelling assumptions:
  * `authorize` and `view` are given by their result (`Returned` / `Raised` with a status, the view
    with or without file bytes). Model permissions and row visibility themselves are pl-authz.
  * An ETag is (weak flag, value); the empty ETag and "no ETag" are the same (as in `evaluate`).
    A date of 0 counts as absent (as in the code). Header parsing is not modelled.
  * Strings are lists of characters; a "reader" of a quoted-string follows RFC 9110 (a backslash
    makes the next character literal, an unescaped `"` ends the value).
  * `url_quote` works on bytes (numbers below 256); `%XX` is the pair (high, low) of hex digits.
  * `truncate_utf8`: every character has a byte width given by a function (1 to 4 in UTF-8; the
    proof needs no bound).
  * `UniqueNames`: names are compared after the normalisation `name_taken` applies; `taken k` =
    the candidate with counter `k` is in the set. `u32` saturation of the counter is not modelled
    (it needs more than four thousand million equal names in one archive).
  * Paths (F-1) are lists of components (`..`, `.`, a name). `resolve` is where the operating
    system ends up when it opens the path (`..` drops the last component); symbolic links are not
    modelled (with an existing target the code canonicalizes and compares real paths).
  * Not modelled: `sanitize_filename` (same rules as pl-templating, see `Templating.lean`),
    the ZIP byte layout and compression, MIME types, thumbnails, the SQL of `db.rs`.
-/

namespace PaperRustProof.Files

/-! ## 1. Permission before bytes, and conditional requests -/

inductive Hdr where
  | absent
  | star
  | tags (l : List (Bool × Nat))
deriving DecidableEq

inductive Decision where
  | proceed | notModified | failed
deriving DecidableEq

/-- `Some(t)` with `t != 0`. -/
def nz : Option Nat → Option Nat
  | some 0 => none
  | x => x

/-- Step 1 fails: `If-Match` given and not satisfied (strong comparison). -/
def fail1 (im : Hdr) (etag : Option (Bool × Nat)) : Bool :=
  match im with
  | .absent => false
  | .star => etag.isNone
  | .tags l => match etag with
    | none => true
    | some e => e.1 || !decide (e ∈ l)

/-- Step 2 fails: no `If-Match`, `If-Unmodified-Since` given and the file is newer or undated. -/
def fail2 (im : Hdr) (ius lm : Option Nat) : Bool :=
  match im with
  | .absent => match nz ius with
    | none => false
    | some t => match nz lm with
      | some m => !decide (m ≤ t)
      | none => true
  | _ => false

/-- Step 3 fails: `If-None-Match` given and matched (weak comparison). -/
def fail3 (inm : Hdr) (etag : Option (Bool × Nat)) : Bool :=
  match inm with
  | .absent => false
  | .star => etag.isSome
  | .tags l => match etag with
    | none => false
    | some e => l.any (fun t => t.2 == e.2)

/-- Step 4 fails: no `If-None-Match`, `If-Modified-Since` given and the file is not newer. -/
def fail4 (inm : Hdr) (ims lm : Option Nat) : Bool :=
  match inm with
  | .absent => match nz ims, nz lm with
    | some t, some m => decide (m ≤ t)
    | _, _ => false
  | _ => false

/-- `conditional::evaluate`; `safe` = GET or HEAD. -/
def evaluate (safe : Bool) (im : Hdr) (ius : Option Nat) (inm : Hdr) (ims : Option Nat)
    (etag : Option (Bool × Nat)) (lm : Option Nat) : Decision :=
  if fail1 im etag then .failed
  else if fail2 im ius lm then .failed
  else if fail3 inm etag then (if safe then .notModified else .failed)
  else if safe && fail4 inm ims lm then .notModified
  else .proceed

/-- **F2.** Conditional requests follow RFC 9110 §13.2.2: (a) without conditional headers the
view runs; (b) 304 is only ever answered to GET/HEAD; (c) `If-Modified-Since` is ignored when
`If-None-Match` is present, (d) `If-Unmodified-Since` when `If-Match` is present; (e) a weak ETag
or a missing one never satisfies `If-Match` with a tag list; (f) an `If-None-Match` that names the
current ETag gives 304 on GET/HEAD when nothing before it failed. -/
theorem evaluate_spec (safe : Bool) (im inm : Hdr) (ius ims ims' ius' : Option Nat)
    (etag : Option (Bool × Nat)) (lm : Option Nat) :
    evaluate safe .absent none .absent none etag lm = .proceed ∧
    (evaluate safe im ius inm ims etag lm = .notModified → safe = true) ∧
    (inm ≠ .absent → evaluate safe im ius inm ims etag lm = evaluate safe im ius inm ims' etag lm) ∧
    (im ≠ .absent → evaluate safe im ius inm ims etag lm = evaluate safe im ius' inm ims etag lm) ∧
    (∀ l, im = .tags l → (etag = none ∨ ∃ v, etag = some (true, v)) →
      evaluate safe im ius inm ims etag lm = .failed) ∧
    (∀ l w v, inm = .tags l → etag = some (w, v) → (w, v) ∈ l → im = .absent → ius = none →
      evaluate true im ius inm ims etag lm = .notModified) := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_⟩
  · simp [evaluate, fail1, fail2, fail3, fail4, nz]
  · intro h
    cases safe with
    | true => rfl
    | false =>
      exfalso
      revert h
      unfold evaluate
      cases fail1 im etag <;> cases fail2 im ius lm <;> cases fail3 inm etag <;> simp
  · intro h
    have h4 : ∀ x, fail4 inm x lm = false := by
      intro x; cases inm with
      | absent => exact absurd rfl h
      | star => rfl
      | tags l => rfl
    simp [evaluate, h4]
  · intro h
    have h2 : ∀ x, fail2 im x lm = false := by
      intro x; cases im with
      | absent => exact absurd rfl h
      | star => rfl
      | tags l => rfl
    simp [evaluate, h2]
  · rintro l rfl h
    rcases h with rfl | ⟨v, rfl⟩ <;> simp [evaluate, fail1]
  · rintro l w v rfl rfl hmem rfl rfl
    have h3 : fail3 (.tags l) (some (w, v)) = true := by
      simp only [fail3, List.any_eq_true]
      exact ⟨(w, v), hmem, by simp⟩
    simp [evaluate, fail1, fail2, nz, h3]

inductive Gate where
  | ok
  | returned (status : Nat)
  | raised (status : Nat)

inductive View where
  | returned (status : Nat) (bytes : Bool)
  | raised (status : Nat)

structure Out where
  status : Nat
  /-- file content in the body -/
  bytes : Bool
  /-- `ETag` / `Last-Modified` attached -/
  validators : Bool
deriving DecidableEq

/-- `finish`: validators only on 2xx and 304 answers to GET/HEAD. -/
def finish (status : Nat) (bytes safe hasValidators : Bool) : Out :=
  ⟨status, bytes, hasValidators && safe && (decide (200 ≤ status ∧ status < 300) || decide (status = 304))⟩

/-- `guarded_conditional_view`. The validators are read from the file only after `authorize`. -/
def guarded (gate : Gate) (safe : Bool) (dec : Decision) (view : View) : Out :=
  match gate with
  | .returned st => finish st false safe false
  | .raised st => ⟨st, false, false⟩
  | .ok =>
    match dec with
    | .notModified => finish 304 false safe true
    | .failed => ⟨412, false, false⟩
    | .proceed =>
      match view with
      | .returned st bytes => finish st bytes safe true
      | .raised st => ⟨st, false, false⟩

/-- **F1.** Permission before bytes: when the permission check does not pass, the answer is
exactly the refusal (401/403/404), without file content and without `ETag` / `Last-Modified`; the
view does not run and the precondition result (304 or 412) is not used. So a caller without
access cannot learn from conditional headers whether or when a file changed. -/
theorem refusal_reveals_nothing (gate : Gate) (safe : Bool) (dec dec' : Decision) (view view' : View) :
    (∀ st, (gate = .returned st ∨ gate = .raised st) →
      guarded gate safe dec view = ⟨st, false, false⟩ ∧
        guarded gate safe dec view = guarded gate safe dec' view') ∧
    ((guarded gate safe dec view).bytes = true → gate = .ok ∧ dec = .proceed) := by
  constructor
  · rintro st (rfl | rfl) <;> simp [guarded, finish]
  · intro h
    cases gate with
    | returned st => simp [guarded, finish] at h
    | raised st => simp [guarded] at h
    | ok =>
      cases dec with
      | proceed => exact ⟨rfl, rfl⟩
      | notModified => simp [guarded, finish] at h
      | failed => simp [guarded] at h

/-! ## 2. Share links -/

structure Creator where
  found : Bool
  /-- `documents.view_document` -/
  hasView : Bool
  unrestricted : Bool
  /-- the shared document(s) are in the creator's visible set now -/
  permitted : Bool

/-- `creator_may_share`. -/
def creatorMayShare (owner : Option Creator) : Bool :=
  match owner with
  | none => false
  | some c => c.found && c.hasView && (c.unrestricted || c.permitted)

inductive ShareOut where
  | redirectNotFound | redirectExpired | preparing202 | unavailable503 | notFound | file
deriving DecidableEq

/-- `inner`, document link: `link` = `none` or `some expired`. -/
def shareDoc (link : Option Bool) (owner : Option Creator) (fileOpens : Bool) : ShareOut :=
  match link with
  | none => .redirectNotFound
  | some true => .redirectExpired
  | some false =>
    if creatorMayShare owner then (if fileOpens then .file else .notFound) else .redirectNotFound

inductive BundleStatus where
  | pending | processing | failed | ready
deriving DecidableEq

/-- `inner`, bundle: `pathOk` = `bundle_absolute_path` accepted the stored name. -/
def shareBundle (bundle : Option (Bool × BundleStatus)) (owner : Option Creator) (pathOk fileOpens : Bool) : ShareOut :=
  match bundle with
  | none => .redirectNotFound
  | some (true, _) => .redirectExpired
  | some (false, st) =>
    if creatorMayShare owner then
      match st with
      | .pending | .processing => .preparing202
      | .failed => .unavailable503
      | .ready => if pathOk && fileOpens then .file else .unavailable503
    else .redirectNotFound

/-- **F3.** A public share link hands out file content only while the link exists, has not
expired, and the user who created it still exists, still holds the document view permission and
may still see the shared document(s); a bundle in addition only when it is finished and its
stored file name passed the path check. -/
theorem share_link_gate (link : Option Bool) (bundle : Option (Bool × BundleStatus)) (owner : Option Creator)
    (pathOk fileOpens : Bool) :
    (shareDoc link owner fileOpens = .file →
      link = some false ∧ ∃ c, owner = some c ∧ c.found = true ∧ c.hasView = true ∧
        (c.unrestricted = true ∨ c.permitted = true)) ∧
    (shareBundle bundle owner pathOk fileOpens = .file →
      bundle = some (false, .ready) ∧ pathOk = true ∧ ∃ c, owner = some c ∧ c.found = true ∧ c.hasView = true ∧
        (c.unrestricted = true ∨ c.permitted = true)) := by
  have hc : creatorMayShare owner = true → ∃ c, owner = some c ∧ c.found = true ∧ c.hasView = true ∧
      (c.unrestricted = true ∨ c.permitted = true) := by
    intro h
    cases owner with
    | none => simp [creatorMayShare] at h
    | some c =>
      simp only [creatorMayShare, Bool.and_eq_true, Bool.or_eq_true] at h
      exact ⟨c, rfl, h.1.1, h.1.2, h.2⟩
  constructor
  · intro h
    match link, h with
    | some false, h =>
      unfold shareDoc at h
      by_cases hm : creatorMayShare owner = true
      · exact ⟨rfl, hc hm⟩
      · simp [hm] at h
  · intro h
    match bundle, h with
    | some (false, st), h =>
      unfold shareBundle at h
      by_cases hm : creatorMayShare owner = true
      · cases st <;> simp [hm] at h
        exact ⟨rfl, h.1, hc hm⟩
      · simp [hm] at h

/-! ## 3. Finding F-1: the stored file name of a bundle -/

inductive Comp where
  | parent
  | cur
  | normal (n : Nat)
deriving DecidableEq

/-- Where opening a path ends up: `..` drops the last component. -/
def resolve : List Nat → List Comp → List Nat
  | acc, [] => acc
  | acc, .parent :: r => resolve acc.dropLast r
  | acc, .cur :: r => resolve acc r
  | acc, .normal n :: r => resolve (acc ++ [n]) r

/-- `Path::starts_with`: a comparison of components, `..` is a component like any other. -/
def lexStartsWith (p base : List Comp) : Bool := decide (p.take base.length = base)

/-- `bundle_absolute_path` after the fix: only names and `.`. -/
def acceptNew (rel : List Comp) : Bool :=
  decide (rel ≠ []) && rel.all (fun c => decide (c ≠ .parent))

namespace Finding

/-- `bundle_absolute_path` before the fix, for a target that cannot be canonicalized (the file is
missing, or the volume does not support it): `config::resolve` keeps `dir/<name>` as it is, and
the check is `abs.starts_with(bundle_dir)`. -/
def acceptOld (base : List Nat) (rel : List Comp) : Bool :=
  decide (rel ≠ []) && lexStartsWith (base.map .normal ++ rel) (base.map .normal)

/-- The old check was no check on that path: every non-empty relative name passed. -/
theorem old_check_accepts_everything (base : List Nat) (rel : List Comp) (h : rel ≠ []) :
    acceptOld base rel = true := by
  simp [acceptOld, lexStartsWith, h]

/-- **F-1 (counterexample).** With bundle directory `/1/2` the stored name `../3` was accepted and
opens `/1/3`, outside the bundle directory. -/
theorem old_check_leaves_bundle_dir :
    acceptOld [1, 2] [.parent, .normal 3] = true ∧ resolve [1, 2] [.parent, .normal 3] = [1, 3] ∧
      acceptNew [.parent, .normal 3] = false := by
  decide

end Finding

theorem resolve_stays (rel : List Comp) :
    ∀ base, rel.all (fun c => decide (c ≠ .parent)) = true → ∃ tail, resolve base rel = base ++ tail := by
  induction rel with
  | nil => intro base _; exact ⟨[], by simp [resolve]⟩
  | cons c rel ih =>
    intro base h
    simp only [List.all_cons, Bool.and_eq_true, decide_eq_true_eq] at h
    cases c with
    | parent => exact absurd rfl h.1
    | cur => exact ih base h.2
    | normal n =>
      obtain ⟨tail, ht⟩ := ih (base ++ [n]) h.2
      exact ⟨n :: tail, by simp [resolve, ht]⟩

/-- **F4 (after the fix).** A stored bundle name that is accepted opens a path below the bundle
directory, whatever the directory and whether or not the target exists. -/
theorem accepted_name_stays_in_bundle_dir (base : List Nat) (rel : List Comp) (h : acceptNew rel = true) :
    ∃ tail, resolve base rel = base ++ tail := by
  unfold acceptNew at h
  simp only [Bool.and_eq_true] at h
  exact resolve_stays rel base h.2

/-! ## 4. `Content-Disposition` -/

/-- `.replace('\\', "\\\\")`. -/
def escBackslash (s : List Char) : List Char := s.flatMap (fun c => if c = '\\' then ['\\', '\\'] else [c])

/-- `.replace('"', "\\\"")`. -/
def escQuote (s : List Char) : List Char := s.flatMap (fun c => if c = '"' then ['\\', '"'] else [c])

/-- The text between the quotes of `filename="…"` in `django_content_disposition`. -/
def quoted (s : List Char) : List Char := escQuote (escBackslash s)

/-- A reader of a quoted-string, started after the opening quote: (value, rest of the header). -/
def readQuoted : List Char → Option (List Char × List Char)
  | [] => none
  | c :: r =>
    if c = '"' then some ([], r)
    else if c = '\\' then
      match r with
      | [] => none
      | d :: r' => (readQuoted r').map (fun p => (d :: p.1, p.2))
    else (readQuoted r).map (fun p => (c :: p.1, p.2))

theorem quoted_cons (c : Char) (s : List Char) :
    quoted (c :: s) = (if c = '\\' then ['\\', '\\'] else if c = '"' then ['\\', '"'] else [c]) ++ quoted s := by
  unfold quoted escQuote escBackslash
  rw [List.flatMap_cons, List.flatMap_append]
  by_cases h1 : c = '\\'
  · subst h1; rfl
  · by_cases h2 : c = '"'
    · subst h2; rfl
    · simp [h1, h2]

theorem readQuoted_plain (c : Char) (r : List Char) (h1 : c ≠ '"') (h2 : c ≠ '\\') :
    readQuoted (c :: r) = (readQuoted r).map (fun p => (c :: p.1, p.2)) := by
  cases r <;> simp [readQuoted, h1, h2]

theorem readQuoted_esc (d : Char) (r : List Char) :
    readQuoted ('\\' :: d :: r) = (readQuoted r).map (fun p => (d :: p.1, p.2)) := by
  simp [readQuoted]

theorem readQuoted_close (r : List Char) : readQuoted ('"' :: r) = some ([], r) := by
  cases r <;> simp [readQuoted]

/-- **F5.** A file name cannot break out of the quoted `filename="…"` parameter: whatever
characters it has (quotes, backslashes, semicolons), a reader gets back exactly the name, and the
header continues exactly where the code closed the quote. No part of a name is read as another
header parameter. -/
theorem quoted_filename_round_trip (s rest : List Char) :
    readQuoted (quoted s ++ '"' :: rest) = some (s, rest) := by
  induction s with
  | nil => exact readQuoted_close rest
  | cons c s ih =>
    rw [quoted_cons]
    by_cases h1 : c = '\\'
    · subst h1
      simp only [↓reduceIte, List.cons_append, List.nil_append]
      rw [readQuoted_esc, ih]
      rfl
    · by_cases h2 : c = '"'
      · subst h2
        simp only [Char.reduceEq, ↓reduceIte, List.cons_append, List.nil_append]
        rw [readQuoted_esc, ih]
        rfl
      · simp only [h1, h2, ↓reduceIte, List.cons_append, List.nil_append]
        rw [readQuoted_plain c _ h2 h1, ih]
        rfl

/-- The ASCII fallback of `serve_file_disposition`: `,`, `\` and `"` become `_`. -/
def fallbackName (s : List Char) : List Char :=
  s.map (fun c => if c = ',' ∨ c = '\\' ∨ c = '"' then '_' else c)

/-- **F6.** The ASCII fallback name written between plain quotes has no quote and no backslash,
so it ends where the code ends it. -/
theorem fallback_has_no_quote (s : List Char) : ∀ c ∈ fallbackName s, c ≠ '"' ∧ c ≠ '\\' ∧ c ≠ ',' := by
  intro c hc
  unfold fallbackName at hc
  obtain ⟨d, _, rfl⟩ := List.mem_map.mp hc
  by_cases h : d = ',' ∨ d = '\\' ∨ d = '"'
  · simp [h]
  · simp only [h, ↓reduceIte]
    refine ⟨fun e => h (Or.inr (Or.inr e)), fun e => h (Or.inr (Or.inl e)), fun e => h (Or.inl e)⟩

/-- `url_quote`: bytes kept as they are (ASCII letters, digits, `_ . - ~ /`). -/
def safeByte (b : Nat) : Bool :=
  (decide (48 ≤ b) && decide (b ≤ 57)) || (decide (65 ≤ b) && decide (b ≤ 90)) || (decide (97 ≤ b) && decide (b ≤ 122)) ||
    decide (b = 95) || decide (b = 46) || decide (b = 45) || decide (b = 126) || decide (b = 47)

inductive Tok where
  | lit (b : Nat)
  | pct (hi lo : Nat)

def urlQuote (s : List Nat) : List Tok := s.map (fun b => if safeByte b then .lit b else .pct (b / 16) (b % 16))

def urlUnquote (t : List Tok) : List Nat :=
  t.map (fun x => match x with
    | .lit b => b
    | .pct hi lo => 16 * hi + lo)

/-- **F7.** `filename*=utf-8''…`: the value decodes back to exactly the bytes of the name; every
byte written as itself is a letter, a digit or one of `_ . - ~ /` (so never a quote, semicolon,
space, percent sign, CR, LF or a byte above 127); every other byte is `%` with two hex digits. -/
theorem url_quote_exact (s : List Nat) (hb : ∀ b ∈ s, b < 256) :
    urlUnquote (urlQuote s) = s ∧
    (∀ t ∈ urlQuote s, match t with
      | .lit b => safeByte b = true ∧ b ≠ 34 ∧ b ≠ 59 ∧ b ≠ 32 ∧ b ≠ 37 ∧ b ≠ 13 ∧ b ≠ 10 ∧ b < 127
      | .pct hi lo => hi < 16 ∧ lo < 16) := by
  constructor
  · unfold urlUnquote urlQuote
    rw [List.map_map]
    have : ∀ b : Nat, ((fun x => match x with
        | Tok.lit b => b
        | Tok.pct hi lo => 16 * hi + lo) ∘ (fun b => if safeByte b then Tok.lit b else Tok.pct (b / 16) (b % 16))) b = b := by
      intro b
      simp only [Function.comp]
      cases safeByte b
      · simp only [Bool.false_eq_true, ↓reduceIte]; omega
      · simp
    rw [List.map_congr_left (fun b _ => this b), List.map_id']
  · intro t ht
    unfold urlQuote at ht
    obtain ⟨b, hbm, rfl⟩ := List.mem_map.mp ht
    cases hs : safeByte b with
    | true =>
      simp only [↓reduceIte]
      refine ⟨hs, ?_⟩
      simp only [safeByte, Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq] at hs
      omega
    | false =>
      simp only [Bool.false_eq_true, ↓reduceIte]
      have := hb b hbm
      omega

/-! ## 5. Length of a public file name -/

section Length
variable {α : Type} (w : α → Nat)

/-- Bytes of a string (`str::len`). -/
def bytes : List α → Nat
  | [] => 0
  | c :: s => w c + bytes s

/-- `truncate_utf8(s, max)`: the longest prefix of whole characters with at most `max` bytes. -/
def truncate : List α → Nat → List α
  | [], _ => []
  | c :: s, m => if w c ≤ m then c :: truncate s (m - w c) else []

theorem bytes_append (a b : List α) : bytes w (a ++ b) = bytes w a + bytes w b := by
  induction a with
  | nil => simp [bytes]
  | cons c a ih => simp [bytes, ih]; omega

theorem truncate_spec (s : List α) : ∀ m, bytes w (truncate w s m) ≤ m ∧
    (∃ t, s = truncate w s m ++ t) ∧ (bytes w s ≤ m → truncate w s m = s) := by
  induction s with
  | nil => intro m; simp [truncate, bytes]
  | cons c s ih =>
    intro m
    by_cases h : w c ≤ m
    · obtain ⟨h1, ⟨t, h2⟩, h3⟩ := ih (m - w c)
      simp only [truncate, h, ↓reduceIte, bytes]
      refine ⟨by omega, ⟨t, by rw [List.cons_append, ← h2]⟩, ?_⟩
      intro hb
      rw [h3 (by omega)]
    · simp only [truncate, h, ↓reduceIte, bytes]
      refine ⟨by omega, ⟨c :: s, rfl⟩, ?_⟩
      intro hb
      omega

/-- `public_filename` before sanitising: `tail` = `_NN` + extension (or the extension alone). -/
def publicName (doc tail : List α) : List α := truncate w doc (255 - bytes w tail) ++ tail

/-- **F8.** A name inside a ZIP or a download has at most 255 bytes, and what is cut is always the
document part: the counter and the extension are kept whole (so two names made distinct by their
counter stay distinct), no character is cut in half, and a name that fits is not shortened. -/
theorem public_name_length (doc tail : List α) (ht : bytes w tail ≤ 255) :
    bytes w (publicName w doc tail) ≤ 255 ∧
      (∃ head rest, publicName w doc tail = head ++ tail ∧ doc = head ++ rest) ∧
      (bytes w doc + bytes w tail ≤ 255 → publicName w doc tail = doc ++ tail) := by
  obtain ⟨h1, ⟨t, h2⟩, h3⟩ := truncate_spec w doc (255 - bytes w tail)
  unfold publicName
  refine ⟨by rw [bytes_append]; omega, ⟨_, t, rfl, h2⟩, ?_⟩
  intro h
  rw [h3 (by omega)]

end Length

/-! ## 6. Unique names in one archive -/

/-- The loop of `UniqueNames::unique` from a start counter: the first counter whose candidate is
free. `fuel` bounds the recursion. -/
def search (taken : Nat → Bool) : Nat → Nat → Option Nat
  | 0, _ => none
  | fuel + 1, c => if taken c then search taken fuel (c + 1) else some c

theorem search_spec (taken : Nat → Bool) :
    ∀ fuel c r, search taken fuel c = some r → c ≤ r ∧ taken r = false ∧ ∀ k, c ≤ k → k < r → taken k = true := by
  intro fuel
  induction fuel with
  | zero => intro c r h; simp [search] at h
  | succ fuel ih =>
    intro c r h
    unfold search at h
    cases ht : taken c with
    | true =>
      simp only [ht, ↓reduceIte] at h
      obtain ⟨h1, h2, h3⟩ := ih (c + 1) r h
      refine ⟨by omega, h2, ?_⟩
      intro k hk1 hk2
      by_cases hk : k = c
      · rw [hk]; exact ht
      · exact h3 k (by omega) hk2
    | false =>
      simp only [ht, Bool.false_eq_true, ↓reduceIte, Option.some.injEq] at h
      subst h
      exact ⟨Nat.le_refl _, ht, fun k h1 h2 => by omega⟩

theorem search_finds (taken : Nat → Bool) (r : Nat) (hfree : taken r = false) :
    ∀ n c, c + n = r → (∀ k, c ≤ k → k < r → taken k = true) → search taken (n + 1) c = some r := by
  intro n
  induction n with
  | zero =>
    intro c hc _
    have : c = r := by omega
    subst this
    simp [search, hfree]
  | succ n ih =>
    intro c hc hall
    have ht : taken c = true := hall c (Nat.le_refl _) (by omega)
    unfold search
    simp only [ht, ↓reduceIte]
    exact ih (c + 1) (by omega) (fun k h1 h2 => hall k (by omega) h2)

/-- **F9.** The remembered start counter (`next`, audit PR-134) changes no result: if every
counter below `next` is taken, as it is after earlier calls, the search from `next` returns the
same counter as the search from 0, that counter is free and every smaller one is taken; and after
the returned name is added and `next` set behind it, every counter below the new `next` is taken
again. -/
theorem memo_changes_nothing (taken : Nat → Bool) (next fuel r : Nat)
    (hinv : ∀ k, k < next → taken k = true) (h : search taken fuel next = some r) :
    taken r = false ∧ (∀ k, k < r → taken k = true) ∧ search taken (r + 1) 0 = some r ∧
      ∀ k, k < r + 1 → (taken k || decide (k = r)) = true := by
  obtain ⟨h1, h2, h3⟩ := search_spec taken fuel next r h
  have hall : ∀ k, k < r → taken k = true := by
    intro k hk
    by_cases hkn : k < next
    · exact hinv k hkn
    · exact h3 k (by omega) hk
  refine ⟨h2, hall, search_finds taken r h2 r 0 (by omega) (fun k _ hk => hall k hk), ?_⟩
  intro k hk
  by_cases hkr : k = r
  · simp [hkr]
  · simp [hall k (by omega)]

/-- `plan`: one name per document, each added to the set. A document is its candidate function
(counter → name). `none` = the fuel ran out. -/
def plan {ν : Type} [DecidableEq ν] (fuel : Nat) : List (Nat → ν) → List ν → Option (List ν)
  | [], _ => some []
  | cand :: rest, names =>
    match search (fun k => decide (cand k ∈ names)) fuel 0 with
    | none => none
    | some r => (plan fuel rest (cand r :: names)).map (cand r :: ·)

/-- **F10.** The entry names of one archive are pairwise different and none repeats a name that
was already in the set, for any documents, titles and folder layout. -/
theorem archive_names_distinct {ν : Type} [DecidableEq ν] (fuel : Nat) (docs : List (Nat → ν)) :
    ∀ (names out : List ν), plan fuel docs names = some out → out.Nodup ∧ ∀ n ∈ out, n ∉ names := by
  induction docs with
  | nil =>
    intro names out h
    simp only [plan, Option.some.injEq] at h
    subst h
    simp
  | cons cand rest ih =>
    intro names out h
    unfold plan at h
    cases hs : search (fun k => decide (cand k ∈ names)) fuel 0 with
    | none => simp [hs] at h
    | some r =>
      simp only [hs] at h
      cases hp : plan fuel rest (cand r :: names) with
      | none => simp [hp] at h
      | some out' =>
        simp only [hp, Option.map_some, Option.some.injEq] at h
        subst h
        obtain ⟨hn, hfresh⟩ := ih (cand r :: names) out' hp
        have hfree : cand r ∉ names := by
          have := (search_spec _ fuel 0 r hs).2.1
          simpa using this
        refine ⟨List.nodup_cons.mpr ⟨?_, hn⟩, ?_⟩
        · intro hmem
          exact hfresh (cand r) hmem List.mem_cons_self
        · intro n hn'
          rcases List.mem_cons.mp hn' with rfl | hn''
          · exact hfree
          · intro hmem
            exact hfresh n hn'' (List.mem_cons_of_mem _ hmem)

/-! ## 7. ZIP numbers -/

/-- `ZIP64_LIMIT`. -/
def zipLimit : Nat := 2147483647

/-- A size or offset in the central directory: the 32-bit field and the ZIP64 extra value. -/
def field (v : Nat) : Nat × Option Nat :=
  if v > zipLimit then (4294967295, some v) else (v % 4294967296, none)

def readField (p : Nat × Option Nat) : Nat :=
  match p.2 with
  | some v => v
  | none => p.1

/-- The local header of an entry written without ZIP64: refused (`none`) if a size turned out
larger than the limit, else the two `as u32` values. -/
def localSizes (size csize : Nat) : Option (Nat × Nat) :=
  if size > zipLimit ∨ csize > zipLimit then none else some (size % 4294967296, csize % 4294967296)

/-- The entry count of the end record: 16-bit field and "ZIP64 record needed". -/
def endCount (n : Nat) : Nat × Bool := if n > 65535 then (65535, true) else (n, false)

/-- **F11.** No size, offset or count is ever cut by a cast: a reader of the central directory
gets back the exact value (from the 32-bit field or from the ZIP64 field); a local header without
ZIP64 is written only with the exact sizes; and an archive with more than 65535 entries always
gets the ZIP64 end record. -/
theorem zip_numbers_exact (v size csize n : Nat) :
    readField (field v) = v ∧
    (∀ a b, localSizes size csize = some (a, b) → a = size ∧ b = csize) ∧
    ((endCount n).2 = false → (endCount n).1 = n ∧ n < 65536) := by
  refine ⟨?_, ?_, ?_⟩
  · unfold field readField zipLimit
    by_cases h : v > 2147483647
    · simp [h]
    · simp only [h, ↓reduceIte]
      omega
  · intro a b h
    unfold localSizes zipLimit at h
    by_cases hc : size > 2147483647 ∨ csize > 2147483647
    · simp [hc] at h
    · simp only [hc, ↓reduceIte, Option.some.injEq, Prod.mk.injEq] at h
      omega
  · unfold endCount
    by_cases h : n > 65535
    · simp [h]
    · simp only [h, ↓reduceIte]
      intro _
      exact ⟨trivial, by omega⟩

def u64Max : Nat := 18446744073709551615

def total : List Nat → Nat
  | [] => 0
  | x :: xs => x + total xs

/-- The size budget of `build_zip`: `total.saturating_add(len)`, refused before the file is
written. `none` = `TooLarge`. -/
def budget (max : Nat) : List Nat → Nat → Option Nat
  | [], t => some t
  | x :: xs, t =>
    let t' := min (t + x) u64Max
    if max ≠ 0 ∧ t' > max then none else budget max xs t'

/-- **F12.** With a size limit set, an archive that is built never holds more source bytes than
the limit; the sum cannot wrap around. -/
theorem budget_respected (max : Nat) (hmax : max ≠ 0) (hlt : max < u64Max) (sizes : List Nat) :
    ∀ t r, t ≤ max → budget max sizes t = some r → r = t + total sizes ∧ r ≤ max := by
  induction sizes with
  | nil =>
    intro t r ht h
    simp only [budget, Option.some.injEq] at h
    subst h
    simp [total, ht]
  | cons x xs ih =>
    intro t r ht h
    unfold budget at h
    simp only at h
    by_cases hc : max ≠ 0 ∧ min (t + x) u64Max > max
    · simp [hc] at h
    · simp only [hc, ↓reduceIte] at h
      have hle : min (t + x) u64Max ≤ max := by
        apply Classical.byContradiction
        intro hn
        exact hc ⟨hmax, by omega⟩
      have heq : min (t + x) u64Max = t + x := by omega
      obtain ⟨h1, h2⟩ := ih (min (t + x) u64Max) r hle h
      refine ⟨?_, h2⟩
      rw [h1, heq]
      simp only [total]
      omega

/-! ## 8. `SkipRange`: cutting a byte range out of a stream -/

/-- `SkipRange::write` for one buffer that starts at stream offset `start`; `[lo, hi)` is cut. -/
def skipChunk (lo hi start : Nat) (buf : List α) : List α :=
  if start + buf.length ≤ lo ∨ start ≥ hi then buf
  else buf.take (min (lo - start) buf.length) ++ buf.drop (min (hi - start) buf.length)

/-- A stream written in buffers. -/
def skipRun (lo hi : Nat) : Nat → List (List α) → List α
  | _, [] => []
  | pos, c :: cs => skipChunk lo hi pos c ++ skipRun lo hi (pos + c.length) cs

theorem skipChunk_eq (lo hi start : Nat) (buf : List α) (h : lo ≤ hi) :
    skipChunk lo hi start buf = buf.take (lo - start) ++ buf.drop (hi - start) := by
  unfold skipChunk
  by_cases hc : start + buf.length ≤ lo ∨ start ≥ hi
  · simp only [hc, ↓reduceIte]
    rcases hc with h1 | h1
    · rw [List.take_of_length_le (by omega), List.drop_eq_nil_of_le (by omega), List.append_nil]
    · have e1 : lo - start = 0 := by omega
      have e2 : hi - start = 0 := by omega
      rw [e1, e2]
      simp
  · simp only [hc, ↓reduceIte]
    have t : buf.take (min (lo - start) buf.length) = buf.take (lo - start) := by
      by_cases hl : lo - start ≤ buf.length
      · rw [Nat.min_eq_left hl]
      · rw [Nat.min_eq_right (by omega), List.take_of_length_le (Nat.le_refl _), List.take_of_length_le (by omega)]
    have d : buf.drop (min (hi - start) buf.length) = buf.drop (hi - start) := by
      by_cases hl : hi - start ≤ buf.length
      · rw [Nat.min_eq_left hl]
      · rw [Nat.min_eq_right (by omega), List.drop_eq_nil_of_le (Nat.le_refl _), List.drop_eq_nil_of_le (by omega)]
    rw [t, d]

/-- **F13.** However the writer above splits its output into buffers, the stream that comes out
is the whole stream with exactly the bytes `lo ≤ offset < hi` removed: nothing else is lost, and
a buffer border inside or at the edge of the range changes nothing. -/
theorem skip_range_exact (lo hi : Nat) (h : lo ≤ hi) (chunks : List (List α)) :
    ∀ pos, skipRun lo hi pos chunks = chunks.flatten.take (lo - pos) ++ chunks.flatten.drop (hi - pos) := by
  induction chunks with
  | nil => intro pos; simp [skipRun]
  | cons c cs ih =>
    intro pos
    simp only [skipRun, List.flatten_cons]
    rw [ih, skipChunk_eq lo hi pos c h, List.take_append, List.drop_append]
    have e1 : lo - (pos + c.length) = lo - pos - c.length := by omega
    have e2 : hi - (pos + c.length) = hi - pos - c.length := by omega
    rw [e1, e2]
    by_cases ha : lo - pos ≤ c.length
    · have z : lo - pos - c.length = 0 := by omega
      rw [z]
      simp
    · have z : c.drop (hi - pos) = [] := List.drop_eq_nil_of_le (by omega)
      rw [z]
      simp

end PaperRustProof.Files

#print axioms PaperRustProof.Files.refusal_reveals_nothing
#print axioms PaperRustProof.Files.evaluate_spec
#print axioms PaperRustProof.Files.share_link_gate
#print axioms PaperRustProof.Files.Finding.old_check_accepts_everything
#print axioms PaperRustProof.Files.Finding.old_check_leaves_bundle_dir
#print axioms PaperRustProof.Files.accepted_name_stays_in_bundle_dir
#print axioms PaperRustProof.Files.quoted_filename_round_trip
#print axioms PaperRustProof.Files.fallback_has_no_quote
#print axioms PaperRustProof.Files.url_quote_exact
#print axioms PaperRustProof.Files.public_name_length
#print axioms PaperRustProof.Files.memo_changes_nothing
#print axioms PaperRustProof.Files.archive_names_distinct
#print axioms PaperRustProof.Files.zip_numbers_exact
#print axioms PaperRustProof.Files.budget_respected
#print axioms PaperRustProof.Files.skip_range_exact
