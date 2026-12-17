/-
  pl-domain: domain core of the native API v2.

  Rust modelled (crates/pl-domain/src):
  * `filter.rs`  : `Pred::and`, `Pred::or`, `Pred::negate`, `Pred::complement`, `Pred::all`, `Pred::any`,
                   `Pred::has_content_text`, `FolderCond::scoped`
  * `query.rs`   : `parse_sort`, `Cond::conjunction` / `Cond::collect`
  * `model.rs`   : `Kind::code` / `from_code` / `as_str` / `parse` / `plural` / `from_plural`,
                   `matching_name` / `matching_code`, `DocInclude::parse`
  * `repo.rs`    : `format_feed_cursor_for`, `parse_feed_cursor`, `parse_feed_cursor_any`,
                   `feed_instance_tag`, `FeedCursor::issued_by`, default body of `Repo::ids_page`

  Modelling assumptions:
  * SQL truth values are `Tri` (TRUE / FALSE / NULL) with the SQL tables for AND, OR, NOT and
    `IS NOT TRUE`. A leaf predicate (`Num`, `Text`, `Tag`, ...) is an opaque atom whose value per
    row is given by a valuation `σ`; `isContent a` says whether the atom is `Text { col: Content }`.
  * Strings are lists over an arbitrary alphabet `C`. The three facts about ASCII the cursor code
    relies on are explicit hypotheses of the theorems (`halnum`, `hdot`, the literal prefixes):
    lower-casing an ASCII letter/digit gives a lower-case letter/digit, such a character is not
    `.`, and `"c1."` is not a prefix of a string starting with `"c2."`.
  * `i64::to_string` / `str::parse::<i64>` are a pair `showN` / `parseN` with
    `parseN (showN n) = some n`; sequence numbers are natural numbers (the code rejects `seq < 0`).
  * `parse_sort`: the argument is the already trimmed text; `DocInclude::parse`: the parts are
    already trimmed and classified.
  * `ids_page`: the uuids are natural numbers in their byte order, `sort_unstable_by_key` yields
    the strictly ascending list (uuids are unique, primary key).
-/

namespace PaperRustProof.Domain

/-! ## 1. `Pred`: the Django-style simplification is exact in SQL's three-valued logic -/

inductive Tri where
  | t
  | f
  | n
deriving DecidableEq, Repr

namespace Tri

def and : Tri → Tri → Tri
  | f, _ => f
  | _, f => f
  | t, t => t
  | _, _ => n

def or : Tri → Tri → Tri
  | t, _ => t
  | _, t => t
  | f, f => f
  | _, _ => n

def not : Tri → Tri
  | t => f
  | f => t
  | n => n

/-- `(x) IS NOT TRUE`. -/
def compl : Tri → Tri
  | t => f
  | _ => t

theorem and_assoc (a b c : Tri) : (a.and b).and c = a.and (b.and c) := by
  cases a <;> cases b <;> cases c <;> rfl

theorem or_assoc (a b c : Tri) : (a.or b).or c = a.or (b.or c) := by
  cases a <;> cases b <;> cases c <;> rfl

theorem and_t (a : Tri) : a.and t = a := by cases a <;> rfl
theorem t_and (a : Tri) : t.and a = a := by cases a <;> rfl
theorem and_f (a : Tri) : a.and f = f := by cases a <;> rfl
theorem f_and (a : Tri) : f.and a = f := by cases a <;> rfl
theorem or_f (a : Tri) : a.or f = a := by cases a <;> rfl
theorem f_or (a : Tri) : f.or a = a := by cases a <;> rfl
theorem or_t (a : Tri) : a.or t = t := by cases a <;> rfl
theorem t_or (a : Tri) : t.or a = t := by cases a <;> rfl

end Tri

/-- `filter::Pred`; every leaf variant is an atom. -/
inductive Pred (A : Type) where
  | tru
  | fls
  | and (l : List (Pred A))
  | or (l : List (Pred A))
  | not (p : Pred A)
  | compl (p : Pred A)
  | atom (a : A)

namespace Pred

variable {A : Type}

mutual
  /-- Value of the predicate for one row (what PostgreSQL computes for the built WHERE). -/
  def eval (σ : A → Tri) : Pred A → Tri
    | tru => Tri.t
    | fls => Tri.f
    | and l => evalAll σ l
    | or l => evalAny σ l
    | not p => (eval σ p).not
    | compl p => (eval σ p).compl
    | atom a => σ a
  def evalAll (σ : A → Tri) : List (Pred A) → Tri
    | [] => Tri.t
    | p :: ps => (eval σ p).and (evalAll σ ps)
  def evalAny (σ : A → Tri) : List (Pred A) → Tri
    | [] => Tri.f
    | p :: ps => (eval σ p).or (evalAny σ ps)
end

theorem evalAll_append (σ : A → Tri) (a b : List (Pred A)) :
    evalAll σ (a ++ b) = (evalAll σ a).and (evalAll σ b) := by
  induction a with
  | nil => simp [evalAll, Tri.t_and]
  | cons x xs ih => simp [evalAll, ih, Tri.and_assoc]

theorem evalAny_append (σ : A → Tri) (a b : List (Pred A)) :
    evalAny σ (a ++ b) = (evalAny σ a).or (evalAny σ b) := by
  induction a with
  | nil => simp [evalAny, Tri.f_or]
  | cons x xs ih => simp [evalAny, ih, Tri.or_assoc]

/-- `Pred::and` (same arms, same order). -/
def mkAnd : Pred A → Pred A → Pred A
  | fls, _ => fls
  | _, fls => fls
  | tru, o => o
  | o, tru => o
  | and a, and b => and (a ++ b)
  | and a, o => and (a ++ [o])
  | a, b => and [a, b]

/-- `Pred::or`. -/
def mkOr : Pred A → Pred A → Pred A
  | tru, _ => tru
  | _, tru => tru
  | fls, o => o
  | o, fls => o
  | or a, or b => or (a ++ b)
  | or a, o => or (a ++ [o])
  | a, b => or [a, b]

/-- `Pred::negate`. -/
def negate : Pred A → Pred A
  | tru => fls
  | fls => tru
  | p => not p

/-- `Pred::complement`. -/
def complement : Pred A → Pred A
  | tru => fls
  | fls => tru
  | p => compl p

/-- `Pred::all`: `fold(Pred::True, Pred::and)`. -/
def all (l : List (Pred A)) : Pred A := l.foldl mkAnd tru

/-- `Pred::any`: `fold(Pred::False, Pred::or)`. -/
def any (l : List (Pred A)) : Pred A := l.foldl mkOr fls

/-- **D1.** `a.and(b)` has exactly the SQL value of `a AND b` for every row, NULL included. -/
theorem eval_mkAnd (σ : A → Tri) (p q : Pred A) :
    eval σ (mkAnd p q) = (eval σ p).and (eval σ q) := by
  cases p <;> cases q <;>
    simp [mkAnd, eval, evalAll, evalAll_append, Tri.and_t, Tri.t_and, Tri.and_f, Tri.f_and]

/-- **D2.** `a.or(b)` has exactly the SQL value of `a OR b`. -/
theorem eval_mkOr (σ : A → Tri) (p q : Pred A) :
    eval σ (mkOr p q) = (eval σ p).or (eval σ q) := by
  cases p <;> cases q <;>
    simp [mkOr, eval, evalAny, evalAny_append, Tri.or_t, Tri.t_or, Tri.or_f, Tri.f_or]

/-- **D3.** `negate` is SQL `NOT` (NULL stays NULL). -/
theorem eval_negate (σ : A → Tri) (p : Pred A) : eval σ (negate p) = (eval σ p).not := by
  cases p <;> simp [negate, eval, Tri.not]

/-- **D3.** `complement` is `IS NOT TRUE`. -/
theorem eval_complement (σ : A → Tri) (p : Pred A) : eval σ (complement p) = (eval σ p).compl := by
  cases p <;> simp [complement, eval, Tri.compl]

theorem eval_foldl_mkAnd (σ : A → Tri) (l : List (Pred A)) (acc : Pred A) :
    eval σ (l.foldl mkAnd acc) = (eval σ acc).and (evalAll σ l) := by
  induction l generalizing acc with
  | nil => simp [evalAll, Tri.and_t]
  | cons x xs ih => simp [List.foldl, ih, eval_mkAnd, evalAll, Tri.and_assoc]

theorem eval_foldl_mkOr (σ : A → Tri) (l : List (Pred A)) (acc : Pred A) :
    eval σ (l.foldl mkOr acc) = (eval σ acc).or (evalAny σ l) := by
  induction l generalizing acc with
  | nil => simp [evalAny, Tri.or_f]
  | cons x xs ih => simp [List.foldl, ih, eval_mkOr, evalAny, Tri.or_assoc]

/-- **D4.** `Pred::all(items)` is the AND of all items (empty list: TRUE), `Pred::any` the OR
(empty list: FALSE), whatever constants and nestings the fold meets on the way. -/
theorem eval_all (σ : A → Tri) (l : List (Pred A)) : eval σ (all l) = evalAll σ l := by
  simp [all, eval_foldl_mkAnd, eval, Tri.t_and]

theorem eval_any (σ : A → Tri) (l : List (Pred A)) : eval σ (any l) = evalAny σ l := by
  simp [any, eval_foldl_mkOr, eval, Tri.f_or]

/-- **D5 (v2 `not`).** A row is selected by `complement p` exactly if it is not selected by `p`:
the two result sets partition the documents, also for rows where `p` is NULL. -/
theorem complement_selects_rest (σ : A → Tri) (p : Pred A) :
    eval σ (complement p) = Tri.t ↔ eval σ p ≠ Tri.t := by
  rw [eval_complement]
  cases eval σ p <;> simp [Tri.compl]

/-- Sharpness of D5: SQL `NOT` (`negate`) is not the set complement. A row for which the atom is
NULL is selected neither by `p` nor by `negate p`. This is why v2 `not` uses `complement`. -/
theorem negate_is_not_the_complement :
    ∃ (σ : Unit → Tri) (p : Pred Unit), eval σ p ≠ Tri.t ∧ eval σ (negate p) ≠ Tri.t :=
  ⟨fun _ => Tri.n, atom (), by simp [eval], by simp [negate, eval, Tri.not]⟩

mutual
  /-- `Pred::has_content_text`. -/
  def hasContent (isContent : A → Bool) : Pred A → Bool
    | tru => false
    | fls => false
    | and l => hasContentAny isContent l
    | or l => hasContentAny isContent l
    | not p => hasContent isContent p
    | compl p => hasContent isContent p
    | atom a => isContent a
  def hasContentAny (isContent : A → Bool) : List (Pred A) → Bool
    | [] => false
    | p :: ps => hasContent isContent p || hasContentAny isContent ps
end

theorem hasContentAny_append (ic : A → Bool) (a b : List (Pred A)) :
    hasContentAny ic (a ++ b) = (hasContentAny ic a || hasContentAny ic b) := by
  induction a with
  | nil => simp [hasContentAny]
  | cons x xs ih => simp [hasContentAny, ih, Bool.or_assoc]

/-- **D6.** The "full scan over the content" flag is never invented by combining: the AND of two
predicates has it only if one of them has it. (It may be lost when a constant FALSE wins; then
no scan happens at all.) -/
theorem hasContent_mkAnd (ic : A → Bool) (p q : Pred A) :
    hasContent ic (mkAnd p q) = true → hasContent ic p = true ∨ hasContent ic q = true := by
  cases p <;> cases q <;>
    (try simp [mkAnd, hasContent, hasContentAny, hasContentAny_append]) <;> (try grind)

end Pred

/-! ### `FolderCond::scoped` wraps once -/

inductive FolderCond where
  | inn (ids : List Int)
  | tree (ids : List Int)
  | any
  | scoped (cond : FolderCond) (user : Int) (subjects : List Int)

/-- `FolderCond::scoped`. -/
def FolderCond.scope (c : FolderCond) (user : Int) (subjects : List Int) : FolderCond :=
  match c with
  | .scoped c' u s => .scoped c' u s
  | c' => .scoped c' user subjects

/-- **D7.** A folder condition scoped to a caller keeps that caller: scoping it again for another
user changes nothing, so a later caller cannot widen (or swap) the visibility check. -/
theorem scope_idempotent (c : FolderCond) (u v : Int) (s t : List Int) :
    (c.scope u s).scope v t = c.scope u s := by
  cases c <;> rfl

/-! ## 2. `Kind`: stable codes and names round-trip -/

inductive Kind where
  | document | tag | correspondent | documentType | storagePath | customField | savedView | user | group
deriving DecidableEq, Repr

def Kind.all : List Kind :=
  [.document, .tag, .correspondent, .documentType, .storagePath, .customField, .savedView, .user, .group]

def Kind.code : Kind → Int
  | .document => 1 | .tag => 2 | .correspondent => 3 | .documentType => 4 | .storagePath => 5
  | .customField => 6 | .savedView => 7 | .user => 8 | .group => 9

def Kind.fromCode (c : Int) : Option Kind := Kind.all.find? (fun k => k.code == c)

def Kind.asStr : Kind → String
  | .document => "document" | .tag => "tag" | .correspondent => "correspondent"
  | .documentType => "document_type" | .storagePath => "storage_path" | .customField => "custom_field"
  | .savedView => "saved_view" | .user => "user" | .group => "group"

def Kind.parse (s : String) : Option Kind := Kind.all.find? (fun k => k.asStr == s)

def Kind.plural : Kind → String
  | .document => "documents" | .tag => "tags" | .correspondent => "correspondents"
  | .documentType => "document_types" | .storagePath => "storage_paths" | .customField => "custom_fields"
  | .savedView => "saved_views" | .user => "users" | .group => "groups"

def Kind.fromPlural (s : String) : Option Kind := Kind.all.find? (fun k => k.plural == s)

/-- **D8.** Every kind survives the trip through its sync code, its name and its list path. -/
theorem kind_roundtrip (k : Kind) :
    Kind.fromCode k.code = some k ∧ Kind.parse k.asStr = some k ∧ Kind.fromPlural k.plural = some k := by
  cases k <;> decide

/-- A code read from `paperrust_sync_object.kind` maps to at most the kind that writes this code. -/
theorem fromCode_sound (c : Int) (k : Kind) (h : Kind.fromCode c = some k) : k.code = c := by
  have := List.find?_some h
  simpa using this

/-- **D8.** The codes are 1..9 and pairwise different (two kinds never share a feed code). -/
theorem code_injective (a b : Kind) (h : a.code = b.code) : a = b := by
  cases a <;> cases b <;> first | rfl | (exact absurd h (by decide))

theorem code_range (k : Kind) : 1 ≤ k.code ∧ k.code ≤ 9 := by
  cases k <;> decide

/-! ### Matching algorithm names -/

def matchingNames : List String := ["none", "any", "all", "literal", "regex", "fuzzy", "auto"]

/-- `matching_name(code: i16)`: `MATCHING_ALGORITHMS.get(code as usize)`; a negative code becomes a
huge index and misses. -/
def matchingName (code : Int) : String :=
  if 0 ≤ code then (matchingNames[code.toNat]?).getD "none" else "none"

/-- `matching_code`. -/
def matchingCode (name : String) : Option Nat := matchingNames.findIdx? (· == name)

/-- **D9.** The seven upstream codes survive the trip; any other stored code (negative or too
large) reads as `none`, never as a name the write side would reject. -/
theorem matching_roundtrip :
    (∀ i : Fin 7, matchingCode (matchingName (i.val : Int)) = some i.val) := by
  decide

theorem matching_name_always_known (code : Int) : (matchingCode (matchingName code)).isSome = true := by
  unfold matchingName
  by_cases h : 0 ≤ code
  · rw [ite_eq_left h]
    by_cases h7 : code.toNat < 7
    · have : ∀ n : Fin 7, (matchingCode ((matchingNames[n.val]?).getD "none")).isSome = true := by decide
      exact this ⟨code.toNat, h7⟩
    · have hnone : matchingNames[code.toNat]? = none := by
        apply List.getElem?_eq_none
        simp [matchingNames]; omega
      rw [hnone]; decide
  · rw [ite_eq_right h]; decide

/-! ## 3. `parse_sort` -/

/-- `SORT_FIELDS`. -/
def sortFields : List String := ["created", "added", "modified", "title", "id"]

/-- `parse_sort` on the trimmed text (`None` → `DEFAULT_SORT = "-created"`). The text is given as
its characters; `-` is stripped once. -/
def parseSort (s : Option (List Char)) : Option (String × Bool) :=
  let cs := s.getD "-created".toList
  let (desc, name) := match cs with
    | '-' :: n => (true, n)
    | n => (false, n)
  (sortFields.find? (fun f => f.toList == name)).map (fun f => (f, desc))

/-- **D10.** Whatever the client sends as `sort`, the field handed to the SQL builder is one of the
five allowed columns, and it is the name the client wrote (minus one leading `-`). -/
theorem parseSort_whitelist (s : Option (List Char)) (f : String) (d : Bool)
    (h : parseSort s = some (f, d)) : f ∈ sortFields := by
  unfold parseSort at h
  simp only [Option.map_eq_some_iff] at h
  obtain ⟨f', hf, heq⟩ := h
  have := List.mem_of_find?_eq_some hf
  simp only [Prod.mk.injEq] at heq
  rw [← heq.1]; exact this

theorem parseSort_default : parseSort none = some ("created", true) := by decide

/-- A doubled minus is not a sort order (`--created` is rejected, not read as ascending). -/
theorem parseSort_double_minus (n : List Char) : parseSort (some ('-' :: '-' :: n)) = none := by
  unfold parseSort
  have : sortFields.find? (fun f => f.toList == '-' :: n) = none := by
    simp [sortFields, List.find?]
  simp [this]

/-! ## 4. `DocInclude::parse` -/

inductive Part where
  | empty | content | notes | sharing | other
deriving DecidableEq

structure DocInclude where
  content : Bool := false
  notes : Bool := false
  sharing : Bool := false
deriving DecidableEq

/-- The loop of `DocInclude::parse`: the first unknown part ends it with an error. -/
def includeLoop : DocInclude → List Part → Option DocInclude
  | i, [] => some i
  | i, .empty :: ps => includeLoop i ps
  | i, .content :: ps => includeLoop { i with content := true } ps
  | i, .notes :: ps => includeLoop { i with notes := true } ps
  | i, .sharing :: ps => includeLoop { i with sharing := true } ps
  | _, .other :: _ => none

def includeParse (ps : List Part) : Option DocInclude := includeLoop {} ps

theorem includeLoop_spec : ∀ (ps : List Part) (i r : DocInclude), includeLoop i ps = some r →
    Part.other ∉ ps ∧ (r.content = (i.content || decide (Part.content ∈ ps))) ∧
      (r.notes = (i.notes || decide (Part.notes ∈ ps))) ∧ (r.sharing = (i.sharing || decide (Part.sharing ∈ ps)))
  | [], i, r, h => by simp [includeLoop] at h; subst h; simp
  | p :: ps, i, r, h => by
    cases p with
    | empty =>
      obtain ⟨h1, h2, h3, h4⟩ := includeLoop_spec ps i r (by simpa [includeLoop] using h)
      simp [h1, h2, h3, h4]
    | content =>
      obtain ⟨h1, h2, h3, h4⟩ := includeLoop_spec ps _ r (by simpa [includeLoop] using h)
      simp [h1, h2, h3, h4]
    | notes =>
      obtain ⟨h1, h2, h3, h4⟩ := includeLoop_spec ps _ r (by simpa [includeLoop] using h)
      simp [h1, h2, h3, h4]
    | sharing =>
      obtain ⟨h1, h2, h3, h4⟩ := includeLoop_spec ps _ r (by simpa [includeLoop] using h)
      simp [h1, h2, h3, h4]
    | other => simp [includeLoop] at h

/-- **D11.** `include=` gives a document part exactly if the client named it: content, notes and
sharing data are never added by another part, by repetition or by order, and one unknown part
rejects the whole request. -/
theorem include_exact (ps : List Part) (r : DocInclude) (h : includeParse ps = some r) :
    Part.other ∉ ps ∧ (r.content = true ↔ Part.content ∈ ps) ∧ (r.notes = true ↔ Part.notes ∈ ps) ∧
      (r.sharing = true ↔ Part.sharing ∈ ps) := by
  obtain ⟨h1, h2, h3, h4⟩ := includeLoop_spec ps {} r h
  refine ⟨h1, ?_, ?_, ?_⟩
  · rw [h2]; simp
  · rw [h3]; simp
  · rw [h4]; simp

theorem include_rejects_unknown (ps : List Part) (h : Part.other ∈ ps) : includeParse ps = none := by
  cases hr : includeParse ps with
  | none => rfl
  | some r => exact absurd h (include_exact ps r hr).1

/-! ## 5. `Cond::conjunction`: the flattened leaves mean the same as the tree -/

/-- `query::Cond`; every leaf variant (`Text`, `Tags`, ...) is an atom. -/
inductive Cond (A : Type) where
  | all (l : List (Cond A))
  | any (l : List (Cond A))
  | not (c : Cond A)
  | leaf (a : A)

namespace Cond

variable {A : Type}

mutual
  /-- `Cond::collect` (the output vector is returned instead of filled; `none` = 501). -/
  def collect : Cond A → Option (List A)
    | all l => collectList l
    | any _ => none
    | not _ => none
    | leaf a => some [a]
  def collectList : List (Cond A) → Option (List A)
    | [] => some []
    | c :: cs => match collect c with
      | none => none
      | some xs => match collectList cs with
        | none => none
        | some ys => some (xs ++ ys)
end

mutual
  /-- Two-valued meaning of a condition tree (leaves decided by `σ`). -/
  def holds (σ : A → Bool) : Cond A → Bool
    | all l => holdsAll σ l
    | any l => holdsAny σ l
    | not c => !(holds σ c)
    | leaf a => σ a
  def holdsAll (σ : A → Bool) : List (Cond A) → Bool
    | [] => true
    | c :: cs => holds σ c && holdsAll σ cs
  def holdsAny (σ : A → Bool) : List (Cond A) → Bool
    | [] => false
    | c :: cs => holds σ c || holdsAny σ cs
end

mutual
  theorem collect_sound (σ : A → Bool) : ∀ (c : Cond A) (xs : List A), collect c = some xs →
      holds σ c = xs.all σ
    | all l, xs, h => by
      rw [collect] at h
      rw [holds]; exact collectList_sound σ l xs h
    | any _, _, h => by simp [collect] at h
    | not _, _, h => by simp [collect] at h
    | leaf a, xs, h => by
      simp [collect] at h; subst h; simp [holds]
  theorem collectList_sound (σ : A → Bool) : ∀ (l : List (Cond A)) (xs : List A),
      collectList l = some xs → holdsAll σ l = xs.all σ
    | [], xs, h => by simp [collectList] at h; subst h; simp [holdsAll]
    | c :: cs, xs, h => by
      rw [collectList] at h
      cases hc : collect c with
      | none => rw [hc] at h; simp at h
      | some ys =>
        rw [hc] at h
        cases hcs : collectList cs with
        | none => rw [hcs] at h; simp at h
        | some zs =>
          rw [hcs] at h
          simp only [Option.some.injEq] at h
          subst h
          rw [holdsAll, collect_sound σ c ys hc, collectList_sound σ cs zs hcs, List.all_append]
end

/-- **D12.** When `conjunction` succeeds, a document matches the condition tree exactly if it
matches every returned leaf: nothing is dropped and nothing added by flattening nested `all`. -/
theorem conjunction_exact (σ : A → Bool) (c : Cond A) (xs : List A) (h : collect c = some xs) :
    holds σ c = true ↔ ∀ a ∈ xs, σ a = true := by
  rw [collect_sound σ c xs h, List.all_eq_true]

/-- **D12.** `any` and `not` are never silently read as AND: a tree whose top is one of them is
refused (501), also when it sits inside an `all`. -/
theorem conjunction_refuses_any_not (pre post : List (Cond A)) (l : List (Cond A)) (c : Cond A) :
    collect (all (pre ++ any l :: post)) = none ∧ collect (all (pre ++ not c :: post)) = none := by
  have key : ∀ (x : Cond A), collect x = none → ∀ pre : List (Cond A), collectList (pre ++ x :: post) = none := by
    intro x hx pre
    induction pre with
    | nil => simp [collectList, hx]
    | cons p ps ih =>
      simp only [List.cons_append, collectList, ih]
      cases collect p <;> rfl
  exact ⟨by rw [collect]; exact key _ (by simp [collect]) pre, by rw [collect]; exact key _ (by simp [collect]) pre⟩

end Cond

/-! ## 6. Feed cursors: round trip and binding to the issuing instance -/

section Cursor

variable {C : Type} [DecidableEq C]

/-- `str::strip_prefix`. -/
def stripPrefix : List C → List C → Option (List C)
  | [], s => some s
  | _ :: _, [] => none
  | p :: ps, c :: cs => if p = c then stripPrefix ps cs else none

theorem stripPrefix_append (p s : List C) : stripPrefix p (p ++ s) = some s := by
  induction p with
  | nil => rfl
  | cons x xs ih => simp [stripPrefix, ih]

/-- `str::split_once(dot)`: split at the first `dot`. -/
def splitOnce (dot : C) : List C → Option (List C × List C)
  | [] => none
  | c :: cs => if c = dot then some ([], cs) else (splitOnce dot cs).map (fun (a, b) => (c :: a, b))

theorem splitOnce_first (dot : C) (a b : List C) (h : dot ∉ a) : splitOnce dot (a ++ dot :: b) = some (a, b) := by
  induction a with
  | nil => simp [splitOnce]
  | cons x xs ih =>
    have hx : x ≠ dot := fun e => h (by simp [e])
    have hxs : dot ∉ xs := fun e => h (by simp [e])
    simp [splitOnce, hx, ih hxs]

structure FeedCursor (C : Type) where
  seq : Nat
  inst : Option (List C)
deriving DecidableEq

/-- The parameters of the cursor code: literal prefixes, the separator, the character classes and
the number codec. -/
structure CursorEnv (C : Type) where
  p1 : List C
  p2 : List C
  dot : C
  alnum : C → Bool
  lower : C → C
  tagChar : C → Bool
  showN : Nat → List C
  parseN : List C → Option Nat

variable (E : CursorEnv C)

/-- `feed_instance_tag`. -/
def instanceTag (uuid : List C) : List C := ((uuid.filter E.alnum).take 12).map E.lower

/-- `format_feed_cursor_for`. -/
def formatFor (uuid : List C) (seq : Nat) : List C :=
  if instanceTag E uuid = [] then E.p1 ++ E.showN seq
  else E.p2 ++ (instanceTag E uuid ++ E.dot :: E.showN seq)

/-- `parse_feed_cursor`. -/
def parseOld (s : List C) : Option Nat := (stripPrefix E.p1 s).bind E.parseN

/-- `parse_feed_cursor_any`. -/
def parseAny (s : List C) : Option (FeedCursor C) :=
  match parseOld E s with
  | some seq => some ⟨seq, none⟩
  | none =>
    match (stripPrefix E.p2 s).bind (splitOnce E.dot) with
    | none => none
    | some (tag, rest) =>
      if tag = [] ∨ 12 < tag.length ∨ tag.all E.tagChar = false then none
      else (E.parseN rest).map (fun seq => ⟨seq, some tag⟩)

/-- `FeedCursor::issued_by`. -/
def issuedBy (c : FeedCursor C) (server : List C) : Bool :=
  match c.inst with
  | none => true
  | some t => decide (t = instanceTag E server)

omit [DecidableEq C] in
theorem instanceTag_len (uuid : List C) : (instanceTag E uuid).length ≤ 12 := by
  simp [instanceTag]; omega

omit [DecidableEq C] in
theorem instanceTag_chars (halnum : ∀ c, E.alnum c = true → E.tagChar (E.lower c) = true) (uuid : List C) :
    ∀ c ∈ instanceTag E uuid, E.tagChar c = true := by
  intro c hc
  simp only [instanceTag, List.mem_map] at hc
  obtain ⟨d, hd, rfl⟩ := hc
  have hd' : d ∈ uuid.filter E.alnum := List.mem_of_mem_take hd
  exact halnum d (List.mem_filter.mp hd').2

/-- **D13 (round trip).** A cursor this server issues is read back with the same sequence number
and the server's own tag; the split at the first `.` cannot cut inside the tag. Hypotheses: the
ASCII facts and the number codec (see the header), and that `"c1."` does not start a `"c2."`
cursor. -/
theorem cursor_roundtrip
    (halnum : ∀ c, E.alnum c = true → E.tagChar (E.lower c) = true)
    (hdot : ∀ c, E.tagChar c = true → c ≠ E.dot)
    (hnum : ∀ n, E.parseN (E.showN n) = some n)
    (hpre : ∀ s, stripPrefix E.p1 (E.p2 ++ s) = none)
    (uuid : List C) (seq : Nat) :
    parseAny E (formatFor E uuid seq) =
      some ⟨seq, if instanceTag E uuid = [] then none else some (instanceTag E uuid)⟩ := by
  unfold formatFor
  by_cases ht : instanceTag E uuid = []
  · simp [ht, parseAny, parseOld, stripPrefix_append, hnum]
  · have hchars := instanceTag_chars E halnum uuid
    have hnodot : E.dot ∉ instanceTag E uuid := fun hm => hdot _ (hchars _ hm) rfl
    have hall : (instanceTag E uuid).all E.tagChar = true := List.all_eq_true.mpr hchars
    have hlen := instanceTag_len E uuid
    simp only [ite_eq_right ht, parseAny, parseOld, hpre, Option.bind_none, stripPrefix_append, Option.bind_some,
      splitOnce_first E.dot _ _ hnodot]
    rw [ite_eq_right (by simp [ht, hall]; omega)]
    simp [hnum]

/-- **D14 (PR-007).** A cursor issued by server `a` is accepted on server `b` exactly if both have
the same instance tag (or `a` has no usable identity and issued the old format). In particular a
client that is pointed at another instance gets "cursor expired" and resyncs instead of reading
that instance's feed from a foreign position. -/
theorem cursor_bound_to_instance
    (halnum : ∀ c, E.alnum c = true → E.tagChar (E.lower c) = true)
    (hdot : ∀ c, E.tagChar c = true → c ≠ E.dot)
    (hnum : ∀ n, E.parseN (E.showN n) = some n)
    (hpre : ∀ s, stripPrefix E.p1 (E.p2 ++ s) = none)
    (a b : List C) (seq : Nat) (c : FeedCursor C) (h : parseAny E (formatFor E a seq) = some c) :
    c.seq = seq ∧ (issuedBy E c b = true ↔ (instanceTag E a = [] ∨ instanceTag E a = instanceTag E b)) := by
  rw [cursor_roundtrip E halnum hdot hnum hpre] at h
  simp only [Option.some.injEq] at h
  subst h
  refine ⟨rfl, ?_⟩
  by_cases ht : instanceTag E a = []
  · simp [issuedBy, ht]
  · simp [issuedBy, ht]

/-- **D14.** An old `c1.` cursor (issued before the upgrade) keeps working on every server. -/
theorem old_cursor_accepted_everywhere (s server : List C) (seq : Nat) (h : parseOld E s = some seq) :
    ∃ c, parseAny E s = some c ∧ c.seq = seq ∧ issuedBy E c server = true :=
  ⟨⟨seq, none⟩, by simp [parseAny, h], rfl, rfl⟩

/-- **D15.** Whatever text a client sends as cursor: an accepted instance tag is non-empty, at most
12 characters long and consists of tag characters only (nothing else reaches the comparison). -/
theorem parsed_tag_wellformed (s : List C) (c : FeedCursor C) (t : List C)
    (h : parseAny E s = some c) (ht : c.inst = some t) :
    t ≠ [] ∧ t.length ≤ 12 ∧ t.all E.tagChar = true := by
  unfold parseAny at h
  split at h
  · simp only [Option.some.injEq] at h; subst h; simp at ht
  · split at h
    · simp at h
    · rename_i tag rest _
      by_cases hc : tag = [] ∨ 12 < tag.length ∨ tag.all E.tagChar = false
      · rw [ite_eq_left hc] at h; simp at h
      · rw [ite_eq_right hc] at h
        simp only [Option.map_eq_some_iff] at h
        obtain ⟨n, _, rfl⟩ := h
        simp only [Option.some.injEq] at ht
        subst ht
        refine ⟨fun e => hc (Or.inl e), ?_, ?_⟩
        · exact Nat.le_of_not_lt (fun e => hc (Or.inr (Or.inl e)))
        · cases hb : tag.all E.tagChar with
          | true => rfl
          | false => exact absurd (Or.inr (Or.inr hb)) hc

end Cursor

/-! ## 7. `Repo::ids_page` (default body): paging loses and repeats nothing -/

/-- `after.is_none_or(|a| u > a)`. -/
def isAfter (after : Option Nat) (u : Nat) : Bool :=
  match after with
  | none => true
  | some a => decide (a < u)

/-- `all.into_iter().filter(|u| after.is_none_or(|a| u > a)).take(limit)` on the sorted listing. -/
def idsPage (sorted : List Nat) (after : Option Nat) (limit : Nat) : List Nat :=
  (sorted.filter (isAfter after)).take limit

theorem idsPage_bounds (sorted : List Nat) (after : Option Nat) (limit : Nat) :
    (idsPage sorted after limit).length ≤ limit ∧
      ∀ u ∈ idsPage sorted after limit, u ∈ sorted ∧ ∀ a, after = some a → a < u := by
  refine ⟨by simp [idsPage]; omega, ?_⟩
  intro u hu
  have hf := List.mem_filter.mp (List.mem_of_mem_take hu)
  refine ⟨hf.1, ?_⟩
  intro a ha
  subst ha
  simpa [isAfter] using hf.2

theorem le_getLast_of_pairwise : ∀ (xs : List Nat) (h : xs ≠ []), xs.Pairwise (· < ·) →
    ∀ x ∈ xs, x ≤ xs.getLast h
  | [x], _, _, y, hy => by simp at hy; subst hy; simp
  | x :: y :: ys, _, hp, z, hz => by
    have hp' : (y :: ys).Pairwise (· < ·) := (List.pairwise_cons.mp hp).2
    have hlast : (x :: y :: ys).getLast (by simp) = (y :: ys).getLast (by simp) := by simp
    rw [hlast]
    rcases List.mem_cons.mp hz with rfl | hz'
    · have h1 : z < y := (List.pairwise_cons.mp hp).1 y (by simp)
      have h2 := le_getLast_of_pairwise (y :: ys) (by simp) hp' y (by simp)
      omega
    · exact le_getLast_of_pairwise (y :: ys) (by simp) hp' z hz'

theorem filter_gt_last (xs ys : List Nat) (hne : xs ≠ []) (hp : (xs ++ ys).Pairwise (· < ·)) :
    (xs ++ ys).filter (fun u => decide (xs.getLast hne < u)) = ys := by
  have hpa := List.pairwise_append.mp hp
  rw [List.filter_append]
  have h1 : xs.filter (fun u => decide (xs.getLast hne < u)) = [] := by
    apply List.filter_eq_nil_iff.mpr
    intro x hx
    have := le_getLast_of_pairwise xs hne hpa.1 x hx
    simp; omega
  have h2 : ys.filter (fun u => decide (xs.getLast hne < u)) = ys := by
    apply List.filter_eq_self.mpr
    intro y hy
    have := hpa.2.2 (xs.getLast hne) (List.getLast_mem hne) y hy
    simpa using this
  rw [h1, h2]; rfl

/-- **D16 (PR-013).** Streaming the id listing page by page is complete and free of repeats: for a
strictly ascending listing, a non-empty page followed by "everything after its last uuid" is
exactly "everything after the previous position". Continuing with `after = last` therefore
visits every visible id exactly once, in order. -/
theorem idsPage_step (sorted : List Nat) (hs : sorted.Pairwise (· < ·)) (after : Option Nat) (limit : Nat)
    (hne : idsPage sorted after limit ≠ []) :
    idsPage sorted after limit ++
        sorted.filter (fun u => decide ((idsPage sorted after limit).getLast hne < u)) =
      sorted.filter (isAfter after) := by
  let rest := sorted.filter (isAfter after)
  have hrest : rest.Pairwise (· < ·) := hs.sublist List.filter_sublist
  have hsplit : rest = rest.take limit ++ rest.drop limit := (List.take_append_drop limit rest).symm
  have hpage : idsPage sorted after limit = rest.take limit := rfl
  -- everything after the last uuid of the page, taken from `rest`, is the dropped tail
  have htail : rest.filter (fun u => decide ((rest.take limit).getLast (hpage ▸ hne) < u)) = rest.drop limit := by
    have hp : (rest.take limit ++ rest.drop limit).Pairwise (· < ·) := by rw [← hsplit]; exact hrest
    have := filter_gt_last (rest.take limit) (rest.drop limit) (hpage ▸ hne) hp
    rw [← hsplit] at this
    exact this
  -- from `sorted` it is the same set: the last uuid of the page is itself after `after`
  have hlast_mem : (rest.take limit).getLast (hpage ▸ hne) ∈ rest :=
    List.mem_of_mem_take (List.getLast_mem _)
  have hsame : sorted.filter (fun u => decide ((rest.take limit).getLast (hpage ▸ hne) < u)) =
      rest.filter (fun u => decide ((rest.take limit).getLast (hpage ▸ hne) < u)) := by
    show _ = (sorted.filter _).filter _
    rw [List.filter_filter]
    apply List.filter_congr
    intro u _
    have hl := (List.mem_filter.mp hlast_mem).2
    cases after with
    | none => simp [isAfter]
    | some a =>
      simp only [isAfter, decide_eq_true_eq] at hl
      by_cases hu : (rest.take limit).getLast (hpage ▸ hne) < u
      · have : a < u := by omega
        simp [isAfter, hu, this]
      · simp [hu]
  show rest.take limit ++ sorted.filter (fun u => decide ((rest.take limit).getLast (hpage ▸ hne) < u)) = rest
  rw [hsame, htail]
  exact hsplit.symm

/-- **D16.** A page shorter than the limit is the last one: nothing is left after it. -/
theorem idsPage_short_is_last (sorted : List Nat) (after : Option Nat) (limit : Nat)
    (h : (idsPage sorted after limit).length < limit) :
    idsPage sorted after limit =
      sorted.filter (isAfter after) := by
  unfold idsPage at h ⊢
  apply List.take_of_length_le
  simp only [List.length_take] at h
  omega

end PaperRustProof.Domain

open PaperRustProof.Domain in
#print axioms Pred.eval_mkAnd
open PaperRustProof.Domain in
#print axioms Pred.eval_mkOr
open PaperRustProof.Domain in
#print axioms Pred.eval_negate
open PaperRustProof.Domain in
#print axioms Pred.eval_complement
open PaperRustProof.Domain in
#print axioms Pred.eval_all
open PaperRustProof.Domain in
#print axioms Pred.eval_any
open PaperRustProof.Domain in
#print axioms Pred.complement_selects_rest
open PaperRustProof.Domain in
#print axioms Pred.negate_is_not_the_complement
open PaperRustProof.Domain in
#print axioms Pred.hasContent_mkAnd
#print axioms PaperRustProof.Domain.scope_idempotent
#print axioms PaperRustProof.Domain.kind_roundtrip
#print axioms PaperRustProof.Domain.fromCode_sound
#print axioms PaperRustProof.Domain.code_injective
#print axioms PaperRustProof.Domain.matching_roundtrip
#print axioms PaperRustProof.Domain.matching_name_always_known
#print axioms PaperRustProof.Domain.parseSort_whitelist
#print axioms PaperRustProof.Domain.parseSort_double_minus
#print axioms PaperRustProof.Domain.include_exact
#print axioms PaperRustProof.Domain.include_rejects_unknown
#print axioms PaperRustProof.Domain.Cond.conjunction_exact
#print axioms PaperRustProof.Domain.Cond.conjunction_refuses_any_not
#print axioms PaperRustProof.Domain.cursor_roundtrip
#print axioms PaperRustProof.Domain.cursor_bound_to_instance
#print axioms PaperRustProof.Domain.old_cursor_accepted_everywhere
#print axioms PaperRustProof.Domain.parsed_tag_wellformed
#print axioms PaperRustProof.Domain.idsPage_bounds
#print axioms PaperRustProof.Domain.idsPage_step
#print axioms PaperRustProof.Domain.idsPage_short_is_last
