/-
  pl-workflows: `/api/workflows/`, `/api/workflow_triggers/`, `/api/workflow_actions/` (CRUD only).

  Rust code modelled (crates/pl-workflows/src):
  * cfquery.rs      `validate`, `P::parse_expr`, `parse_logical`, `parse_atom` (depth and atom limits),
                    `categories`, `exprs`, `validate_op`, `run_validation` for `VField::List`
  * serializers.rs  `trigger_validate` (consumption rule), `action_validate` (required parts per type)
  * write.rs        `merge_passwords`, `merge_headers`, `keep_stored_passwords`, `m2m_set`,
                    `update_triggers_and_actions`, `without_foreign_id`, `upsert_actions` (ids and `order`),
                    `orphan_ids`, `prune_detached`, `delete_workflow`, `workflow_update`

  The crate does NOT execute workflows (trigger matching, running actions, scheduled triggers live in
  pl-matching / pl-consumer); nothing about execution is proved here.

  Modelling assumptions:
  * JSON values are small inductive types with just the cases the code distinguishes.
  * A custom field query is a tree: atom (3-element array), `not`, `and`/`or` with a list, or anything
    else. Whether one atom is valid on its own (field exists, operator and value fit) is a Boolean
    carried by the atom; the database lookup of an atom is counted.
  * SQL tables are lists (link table = list of pairs), a statement is a function on them. The link
    table has no duplicate rows (unique constraint), `ON CONFLICT DO NOTHING` is set insertion.
  * `py_set_order` only permutes the ids to insert; the order of insertion does not matter for the
    resulting set and is not modelled.
-/

namespace PaperRustProof.Workflows

/-! ## 1. Custom field query: nesting and size limits (cfquery.rs) -/

inductive Expr
  | atom (valid : Bool)
  | neg (e : Expr)
  | logic (l : List Expr)
  | bad

structure St where
  /-- `P.atoms` -/
  atoms : Nat
  /-- database lookups made so far (`get_custom_field`) -/
  lookups : Nat

mutual
/-- `parse_expr`; `d` = `self.depth` before the `+= 1`. `MAX_DEPTH = 10`, `MAX_ATOMS = 20`. -/
def pExpr (d : Nat) : Expr → St → Bool × St
  | .atom valid, s =>
    if d + 1 > 10 then (false, s)
    else if s.atoms + 1 > 20 then (false, ⟨s.atoms + 1, s.lookups⟩)
    else (valid, ⟨s.atoms + 1, s.lookups + 1⟩)
  | .neg e, s => if d + 1 > 10 then (false, s) else pExpr (d + 1) e s
  | .logic l, s => if d + 1 > 10 then (false, s) else if l.isEmpty then (false, s) else pList (d + 1) l s
  | .bad, s => (false, s)
/-- `for (i, e) in items.iter().enumerate() { self.parse_expr(e)?; }` -/
def pList (d : Nat) : List Expr → St → Bool × St
  | [], s => (true, s)
  | e :: es, s =>
    match pExpr d e s with
    | (true, s') => pList d es s'
    | (false, s') => (false, s')
end

mutual
def depthOf : Expr → Nat
  | .atom _ => 1
  | .neg e => 1 + depthOf e
  | .logic l => 1 + depthList l
  | .bad => 1
def depthList : List Expr → Nat
  | [] => 0
  | e :: es => max (depthOf e) (depthList es)
end

mutual
def atomsOf : Expr → Nat
  | .atom _ => 1
  | .neg e => atomsOf e
  | .logic l => atomsList l
  | .bad => 0
def atomsList : List Expr → Nat
  | [] => 0
  | e :: es => atomsOf e + atomsList es
end

/-- At most 20 lookups so far, never more lookups than atoms seen. -/
def Inv (s : St) : Prop := s.lookups ≤ s.atoms ∧ s.lookups ≤ 20

mutual
theorem pExpr_inv (d : Nat) : ∀ (e : Expr) (s : St), Inv s → Inv (pExpr d e s).2
  | .atom valid, s, h => by
    unfold pExpr
    obtain ⟨h1, h2⟩ := h
    by_cases hd : d + 1 > 10
    · rw [ite_eq_left hd]; exact ⟨h1, h2⟩
    · rw [ite_eq_right hd]
      by_cases ha : s.atoms + 1 > 20
      · rw [ite_eq_left ha]; exact ⟨by show s.lookups ≤ s.atoms + 1; omega, h2⟩
      · rw [ite_eq_right ha]; exact ⟨by show s.lookups + 1 ≤ s.atoms + 1; omega, by show s.lookups + 1 ≤ 20; omega⟩
  | .neg e, s, h => by
    unfold pExpr
    by_cases hd : d + 1 > 10
    · rw [ite_eq_left hd]; exact h
    · rw [ite_eq_right hd]; exact pExpr_inv (d + 1) e s h
  | .logic l, s, h => by
    unfold pExpr
    by_cases hd : d + 1 > 10
    · rw [ite_eq_left hd]; exact h
    · rw [ite_eq_right hd]
      by_cases he : l.isEmpty = true
      · rw [ite_eq_left he]; exact h
      · rw [ite_eq_right he]; exact pList_inv (d + 1) l s h
  | .bad, s, h => by unfold pExpr; exact h
theorem pList_inv (d : Nat) : ∀ (l : List Expr) (s : St), Inv s → Inv (pList d l s).2
  | [], s, h => by unfold pList; exact h
  | e :: es, s, h => by
    unfold pList
    have h1 := pExpr_inv d e s h
    cases hp : pExpr d e s with
    | mk ok s' =>
      rw [hp] at h1
      cases ok with
      | true => exact pList_inv d es s' h1
      | false => exact h1
end

mutual
theorem pExpr_ok (d : Nat) : ∀ (e : Expr) (s : St), (pExpr d e s).1 = true →
    (pExpr d e s).2.atoms = s.atoms + atomsOf e ∧ (pExpr d e s).2.atoms ≤ max 20 s.atoms ∧ d + depthOf e ≤ 10
  | .atom valid, s, h => by
    unfold pExpr at h ⊢
    by_cases hd : d + 1 > 10
    · rw [ite_eq_left hd] at h; cases h
    · rw [ite_eq_right hd] at h ⊢
      by_cases ha : s.atoms + 1 > 20
      · rw [ite_eq_left ha] at h; cases h
      · rw [ite_eq_right ha]
        refine ⟨rfl, ?_, by simp only [depthOf]; omega⟩
        show s.atoms + 1 ≤ max 20 s.atoms
        omega
  | .neg e, s, h => by
    unfold pExpr at h ⊢
    by_cases hd : d + 1 > 10
    · rw [ite_eq_left hd] at h; cases h
    · rw [ite_eq_right hd] at h ⊢
      obtain ⟨a, b, c⟩ := pExpr_ok (d + 1) e s h
      exact ⟨by simp only [atomsOf]; exact a, b, by simp only [depthOf]; omega⟩
  | .logic l, s, h => by
    unfold pExpr at h ⊢
    by_cases hd : d + 1 > 10
    · rw [ite_eq_left hd] at h; cases h
    · rw [ite_eq_right hd] at h ⊢
      by_cases he : l.isEmpty = true
      · rw [ite_eq_left he] at h; cases h
      · rw [ite_eq_right he] at h ⊢
        obtain ⟨a, b, c⟩ := pList_ok (d + 1) l s h
        have c' := c (fun hn => he (by simp [hn]))
        exact ⟨by simp only [atomsOf]; exact a, b, by simp only [depthOf]; omega⟩
  | .bad, s, h => by unfold pExpr at h; cases h
theorem pList_ok (d : Nat) : ∀ (l : List Expr) (s : St), (pList d l s).1 = true →
    (pList d l s).2.atoms = s.atoms + atomsList l ∧ (pList d l s).2.atoms ≤ max 20 s.atoms ∧
    (l ≠ [] → d + depthList l ≤ 10)
  | [], s, _ => by
    unfold pList
    exact ⟨by simp [atomsList], Nat.le_max_right _ _, fun h => absurd rfl h⟩
  | e :: es, s, h => by
    unfold pList at h ⊢
    cases hp : pExpr d e s with
    | mk ok s' =>
      rw [hp] at h
      cases ok with
      | false => simp at h
      | true =>
        have h0 : (pExpr d e s).1 = true := by rw [hp]
        obtain ⟨a, b, c⟩ := pExpr_ok d e s h0
        rw [hp] at a b
        have h' : (pList d es s').1 = true := h
        obtain ⟨a', b', c'⟩ := pList_ok d es s' h'
        show (pList d es s').2.atoms = _ ∧ (pList d es s').2.atoms ≤ _ ∧ _
        have a2 : s'.atoms = s.atoms + atomsOf e := a
        have b2 : s'.atoms ≤ max 20 s.atoms := b
        refine ⟨by simp only [atomsList]; omega, by omega, fun _ => ?_⟩
        simp only [depthList]
        cases es with
        | nil => simp only [depthList]; omega
        | cons x xs => have := c' (by simp); omega
end

/-- `validate`: the parser starts with depth 0 and no atoms. -/
def validate (e : Expr) : Bool × St := pExpr 0 e ⟨0, 0⟩

/-- **Bounded work for any query:** however large or deep the submitted query is, validation makes at
most 20 custom-field lookups in the database. -/
theorem lookups_bounded (e : Expr) : (validate e).2.lookups ≤ 20 :=
  (pExpr_inv 0 e ⟨0, 0⟩ ⟨Nat.le_refl _, Nat.zero_le _⟩).2

/-- **Limits of an accepted query:** an accepted query has at most 20 conditions and nesting depth at
most 10 (what is stored can later be evaluated with bounded effort). -/
theorem accepted_is_small (e : Expr) (h : (validate e).1 = true) : atomsOf e ≤ 20 ∧ depthOf e ≤ 10 := by
  obtain ⟨a, b, c⟩ := pExpr_ok 0 e ⟨0, 0⟩ h
  have a' : (validate e).2.atoms = 0 + atomsOf e := a
  have b' : (validate e).2.atoms ≤ max 20 0 := b
  omega

/-- Sharpness: depth 10 is accepted, depth 11 is not. -/
def nest : Nat → Expr
  | 0 => .atom true
  | n + 1 => .neg (nest n)

theorem depth_limit_sharp : (validate (nest 9)).1 = true ∧ (validate (nest 10)).1 = false := by
  constructor <;> simp [validate, nest, pExpr]

/-! ## 2. Which operator fits which field type (cfquery.rs `validate_op`) -/

inductive DType | string | url | longtext | date | integer | float | boolean | select | monetary | documentlink
deriving DecidableEq

inductive QOp
  | exact | in_ | isnull | exists_ | icontains | istartswith | iendswith | gt | gte | lt | lte | range | contains
  | unknown
deriving DecidableEq

/-- The part before `__` in the operator: none, a date component (`year`, `month`, ...), or other text. -/
inductive Prefix | none | dateComponent | other
deriving DecidableEq

def isBasic : QOp → Bool
  | .exact | .in_ | .isnull | .exists_ => true
  | _ => false
def isString : QOp → Bool
  | .icontains | .istartswith | .iendswith => true
  | _ => false
def isArith : QOp → Bool
  | .gt | .gte | .lt | .lte | .range => true
  | _ => false

/-- `categories(data_type)` joined with `exprs(category)`. -/
def baseSupported : DType → QOp → Bool
  | .string, o | .url, o | .longtext, o => isBasic o || isString o
  | .date, o | .integer, o | .float, o => isBasic o || isArith o
  | .boolean, o | .select, o => isBasic o
  | .monetary, o => isBasic o || isString o || isArith o
  | .documentlink, o => isBasic o || o == .contains

/-- `validate_op`. -/
def opSupported (dt : DType) (p : Prefix) (o : QOp) : Bool :=
  baseSupported dt o && (p == .none || (p == .dateComponent && dt == .date))

/-- **Operator table:** a date component prefix is only accepted on date fields; ordering operators
only on date, integer, float and monetary fields; substring operators only on text and monetary
fields; `contains` only on document links; an unknown operator never. -/
theorem op_table (dt : DType) (p : Prefix) (o : QOp) (h : opSupported dt p o = true) :
    (p ≠ .none → p = .dateComponent ∧ dt = .date) ∧
    (isArith o = true → dt = .date ∨ dt = .integer ∨ dt = .float ∨ dt = .monetary) ∧
    (isString o = true → dt = .string ∨ dt = .url ∨ dt = .longtext ∨ dt = .monetary) ∧
    (o = .contains → dt = .documentlink) ∧ o ≠ .unknown := by
  cases dt <;> cases p <;> cases o <;> simp_all [opSupported, baseSupported, isBasic, isString, isArith]

/-- Every field type supports `exact`, `in`, `isnull` and `exists` (without prefix). -/
theorem basic_ops_everywhere (dt : DType) (o : QOp) (h : isBasic o = true) : opSupported dt .none o = true := by
  cases dt <;> cases o <;> simp_all [opSupported, baseSupported, isBasic]

/-! ## 3. List values of `in` and `range` (cfquery.rs `run_validation`, `VField::List`) -/

/-- `VField::List { child, allow_empty, min_len, max_len }` on a JSON array whose items validate as
given by `childOk`. -/
def listOk {α : Type} (childOk : α → Bool) (allowEmpty : Bool) (minLen maxLen : Option Nat) (items : List α) : Bool :=
  if !allowEmpty && items.isEmpty then false
  else if !items.all childOk then false
  else
    (match maxLen with | some mx => decide (items.length ≤ mx) | none => true) &&
    (match minLen with | some mn => decide (mn ≤ items.length) | none => true)

/-- **`range` takes exactly two valid bounds, `in` at least one valid value.** -/
theorem range_and_in {α : Type} (childOk : α → Bool) (items : List α) :
    (listOk childOk true (some 2) (some 2) items = true → items.length = 2 ∧ ∀ x ∈ items, childOk x = true) ∧
    (listOk childOk false none none items = true → items ≠ [] ∧ ∀ x ∈ items, childOk x = true) := by
  constructor
  · intro h
    unfold listOk at h
    by_cases ha : items.all childOk = true
    · simp [ha] at h
      exact ⟨by omega, fun x hx => List.all_eq_true.mp ha x hx⟩
    · simp [ha] at h
  · intro h
    unfold listOk at h
    by_cases he : items.isEmpty = true
    · simp [he] at h
    · by_cases ha : items.all childOk = true
      · exact ⟨fun hn => he (by simp [hn]), fun x hx => List.all_eq_true.mp ha x hx⟩
      · simp [he, ha] at h

/-! ## 4. Consumption triggers need a filter (serializers.rs `trigger_validate`) -/

/-- A field of the validated attributes: key missing, `null`, or a value (`true` = empty string). -/
inductive Fld | absent | null | value (empty : Bool)
deriving DecidableEq

/-- `""` becomes `null` (first loop of `trigger_validate`). -/
def normalize : Fld → Fld
  | .value true => .null
  | f => f

def absentOrNull : Fld → Bool
  | .absent | .null => true
  | .value _ => false

/-- `trigger_validate`, consumption rule: `true` = accepted. -/
def triggerOk (isConsumption : Bool) (mailrule filename path : Fld) : Bool :=
  !(isConsumption && mailrule == .absent && absentOrNull (normalize filename) && absentOrNull (normalize path))

/-- **Consumption rule:** an accepted consumption trigger carries the key `filter_mailrule`, or a
non-empty file name filter, or a non-empty path filter. -/
theorem consumption_needs_filter (mailrule filename path : Fld) (h : triggerOk true mailrule filename path = true) :
    mailrule ≠ .absent ∨ filename = .value false ∨ path = .value false := by
  rcases mailrule with _ | _ | m <;> rcases filename with _ | _ | (_ | _) <;>
    rcases path with _ | _ | (_ | _) <;> simp_all [triggerOk, absentOrNull, normalize]

/-- Sharpness (same in paperless-ngx, `"filter_mailrule" not in attrs`): the key with value `null`
is enough, so a consumption trigger without any real filter is accepted when the client sends
`"filter_mailrule": null`. -/
theorem null_mailrule_is_enough : triggerOk true .null .absent .absent = true := by decide

/-- Other trigger types are never rejected by this rule. -/
theorem other_types_pass (mailrule filename path : Fld) : triggerOk false mailrule filename path = true := by
  simp [triggerOk]

/-! ## 5. Required parts of an action (serializers.rs `action_validate`) -/

inductive AType | assignment | removal | email | webhook | passwordRemoval | ai | other
deriving DecidableEq

structure ActionIn where
  ty : AType
  hasEmailKey : Bool
  hasWebhookKey : Bool
  /-- `passwords` as a list of strings (`none`: missing or not a list); `true` = blank after strip -/
  passwords : Option (List Bool)
  /-- `ai_suggestion_fields` (`none`: missing or not a list); `true` = a known field name -/
  aiFields : Option (List Bool)

/-- The type checks at the end of `action_validate` (`true` = accepted; the 500 for unhashable
entries counts as not accepted). -/
def actionOk (a : ActionIn) : Bool :=
  !(a.ty == .email && !a.hasEmailKey) &&
  !(a.ty == .webhook && !a.hasWebhookKey) &&
  !(a.ty == .passwordRemoval &&
      !(match a.passwords with | some l => !l.isEmpty && l.all (fun blank => !blank) | none => false)) &&
  !(a.ty == .ai && !(match a.aiFields with | some l => !l.isEmpty && l.all id | none => false))

/-- **An accepted action has what its type needs:** e-mail data for an e-mail action, webhook data
for a webhook action, at least one password and no blank one for password removal, at least one
field and only known ones for AI suggestions. -/
theorem action_complete (a : ActionIn) (h : actionOk a = true) :
    (a.ty = .email → a.hasEmailKey = true) ∧
    (a.ty = .webhook → a.hasWebhookKey = true) ∧
    (a.ty = .passwordRemoval → ∃ l, a.passwords = some l ∧ l ≠ [] ∧ ∀ b ∈ l, b = false) ∧
    (a.ty = .ai → ∃ l, a.aiFields = some l ∧ l ≠ [] ∧ ∀ b ∈ l, b = true) := by
  obtain ⟨ty, he, hw, pw, ai⟩ := a
  simp only [actionOk, Bool.and_eq_true, Bool.not_eq_true', Bool.and_eq_false_iff, beq_eq_false_iff_ne,
    ne_eq, Bool.not_eq_false'] at h
  obtain ⟨⟨⟨h1, h2⟩, h3⟩, h4⟩ := h
  refine ⟨fun e => ?_, fun e => ?_, fun e => ?_, fun e => ?_⟩
  · rcases h1 with h1 | h1
    · exact absurd e (by simpa using h1)
    · exact h1
  · rcases h2 with h2 | h2
    · exact absurd e (by simpa using h2)
    · exact h2
  · rcases h3 with h3 | h3
    · exact absurd e (by simpa using h3)
    · cases pw with
      | none => simp at h3
      | some l =>
        simp only [Bool.and_eq_true, Bool.not_eq_true', List.all_eq_true] at h3
        exact ⟨l, rfl, fun hn => by simp [hn] at h3, fun b hb => by simpa using h3.2 b hb⟩
  · rcases h4 with h4 | h4
    · exact absurd e (by simpa using h4)
    · cases ai with
      | none => simp at h4
      | some l =>
        simp only [Bool.and_eq_true, Bool.not_eq_true', List.all_eq_true] at h4
        exact ⟨l, rfl, fun hn => by simp [hn] at h4, fun b hb => by simpa using h4.2 b hb⟩

/-! ## 6. Stored secrets and the mask (write.rs `merge_passwords`, `merge_headers`) -/

/-- One entry: the mask the readers get instead of a secret, or a real value. -/
inductive Sec | mask | val (n : Nat)
deriving DecidableEq

/-- `merge_passwords` for two arrays: `None` when the lengths differ. -/
def mergePw (new stored : List Sec) : Option (List Sec) :=
  if new.length = stored.length then
    some (List.zipWith (fun n o => if n = .mask then o else n) new stored)
  else none

theorem zipWith_keep : ∀ (new stored : List Sec), new.length = stored.length →
    (List.zipWith (fun n o => if n = Sec.mask then o else n) new stored).length = new.length ∧
    (∀ (i : Nat) (n o : Sec), new[i]? = some n → stored[i]? = some o →
      (List.zipWith (fun n o => if n = Sec.mask then o else n) new stored)[i]? = some (if n = .mask then o else n)) ∧
    (Sec.mask ∉ stored → Sec.mask ∉ List.zipWith (fun n o => if n = Sec.mask then o else n) new stored)
  | [], [], _ => by simp
  | n :: ns, o :: os, h => by
    have hl : ns.length = os.length := by simpa using h
    obtain ⟨a, b, c⟩ := zipWith_keep ns os hl
    refine ⟨by simp [a], ?_, ?_⟩
    · intro i n' o' hn ho
      cases i with
      | zero =>
        simp only [List.getElem?_cons_zero, Option.some.injEq] at hn ho
        subst hn; subst ho; simp
      | succ i =>
        simp only [List.getElem?_cons_succ] at hn ho
        simpa using b i n' o' hn ho
    · intro hs
      have hs1 : Sec.mask ≠ o := fun e => hs (by simp [e])
      have hs2 : Sec.mask ∉ os := fun e => hs (by simp [e])
      simp only [List.zipWith_cons_cons, List.mem_cons, not_or]
      refine ⟨?_, c hs2⟩
      by_cases hm : n = .mask
      · rw [ite_eq_left hm]; exact hs1
      · rw [ite_eq_right hm]; exact fun e => hm e.symm
  | [], _ :: _, h => by simp at h
  | _ :: _, [], h => by simp at h

/-- **Masked passwords keep their stored value by position:** the stored list keeps its length, a
masked entry gets the stored password of the same position, every other entry is what the client
sent; and if the database holds no mask, the saved list holds none (the mask text is never stored
as a password). A list of another length is refused. -/
theorem merge_passwords_spec (new stored : List Sec) :
    (new.length ≠ stored.length → mergePw new stored = none) ∧
    ∀ out, mergePw new stored = some out →
      out.length = stored.length ∧
      (∀ (i : Nat) (n o : Sec), new[i]? = some n → stored[i]? = some o → out[i]? = some (if n = .mask then o else n)) ∧
      (Sec.mask ∉ stored → Sec.mask ∉ out) := by
  constructor
  · intro h; simp [mergePw, h]
  · intro out h
    unfold mergePw at h
    by_cases hl : new.length = stored.length
    · rw [ite_eq_left hl] at h
      have ho : List.zipWith (fun n o => if n = Sec.mask then o else n) new stored = out := by simpa using h
      subst ho
      obtain ⟨a, b, c⟩ := zipWith_keep new stored hl
      exact ⟨by omega, b, c⟩
    · rw [ite_eq_right hl] at h; cases h

def lookup (k : Nat) : List (Nat × Sec) → Option Sec
  | [] => none
  | (k', v) :: rest => if k' = k then some v else lookup k rest

/-- `merge_headers`: a masked value takes the stored value of the same header name; `None` when a
masked name has no stored value. -/
def mergeHdr (stored : List (Nat × Sec)) : List (Nat × Sec) → Option (List (Nat × Sec))
  | [] => some []
  | (k, v) :: rest =>
    match (if v = .mask then lookup k stored else some v), mergeHdr stored rest with
    | some v', some rest' => some ((k, v') :: rest')
    | _, _ => none

theorem lookup_mem : ∀ (k : Nat) (l : List (Nat × Sec)) (v : Sec), lookup k l = some v → (k, v) ∈ l
  | _, [], _, h => by simp [lookup] at h
  | k, (k', v') :: rest, v, h => by
    unfold lookup at h
    by_cases hk : k' = k
    · rw [ite_eq_left hk] at h
      have : v' = v := by simpa using h
      subst this; subst hk; simp
    · rw [ite_eq_right hk] at h
      exact List.mem_cons_of_mem _ (lookup_mem k rest v h)

/-- **Masked header values keep the stored value of the same name:** names and their order stay as
sent, an unmasked value is the client's, a masked one is the stored value under that very name
(never the value of another header), and no mask is stored if none was stored before. -/
theorem merge_headers_spec (stored : List (Nat × Sec)) : ∀ (new out : List (Nat × Sec)),
    mergeHdr stored new = some out →
    out.map Prod.fst = new.map Prod.fst ∧
    (∀ k v, (k, v) ∈ out → (k, v) ∈ new ∧ v ≠ .mask ∨ ((k, Sec.mask) ∈ new ∧ lookup k stored = some v)) ∧
    ((∀ k, (k, Sec.mask) ∉ stored) → ∀ k, (k, Sec.mask) ∉ out)
  | [], out, h => by
    have : out = [] := by simpa [mergeHdr] using h.symm
    subst this; simp
  | (k, v) :: rest, out, h => by
    unfold mergeHdr at h
    cases hv : (if v = .mask then lookup k stored else some v) with
    | none => rw [hv] at h; cases h
    | some v' =>
      cases hr : mergeHdr stored rest with
      | none => rw [hv, hr] at h; cases h
      | some rest' =>
        rw [hv, hr] at h
        have ho : (k, v') :: rest' = out := by simpa using h
        subst ho
        obtain ⟨a, b, c⟩ := merge_headers_spec stored rest rest' hr
        have hhead : (v' = v ∧ v ≠ .mask) ∨ (v = .mask ∧ lookup k stored = some v') := by
          by_cases hm : v = .mask
          · rw [ite_eq_left hm] at hv; exact Or.inr ⟨hm, hv⟩
          · rw [ite_eq_right hm] at hv
            exact Or.inl ⟨by simpa using hv.symm, hm⟩
        refine ⟨by simp [a], ?_, ?_⟩
        · intro k2 v2 hmem
          rcases List.mem_cons.mp hmem with heq | hmem
          · have h1 : k2 = k := congrArg Prod.fst heq
            have h2 : v2 = v' := congrArg Prod.snd heq
            subst h1; subst h2
            rcases hhead with ⟨e, hm⟩ | ⟨hm, hl⟩
            · subst e; exact Or.inl ⟨by simp, hm⟩
            · subst hm; exact Or.inr ⟨by simp, hl⟩
          · rcases b k2 v2 hmem with ⟨x, y⟩ | ⟨x, y⟩
            · exact Or.inl ⟨List.mem_cons_of_mem _ x, y⟩
            · exact Or.inr ⟨List.mem_cons_of_mem _ x, y⟩
        · intro hs k2 hmem
          rcases List.mem_cons.mp hmem with heq | hmem
          · have h1 : k2 = k := congrArg Prod.fst heq
            have h2 : Sec.mask = v' := congrArg Prod.snd heq
            subst h1
            rcases hhead with ⟨e, hm⟩ | ⟨_, hl⟩
            · exact hm (by rw [← e, ← h2])
            · rw [← h2] at hl; exact hs k2 (lookup_mem k2 stored _ hl)
          · exact c hs k2 hmem

/-! ## 7. `ManyRelatedManager.set` (write.rs `m2m_set`) -/

/-- The loop over the requested ids: an id found in `old` is taken out of `old` (it stays linked),
any other is collected for insertion. Returns (rows to delete, rows to insert). -/
def scan : List Nat → List Nat → List Nat → List Nat × List Nat
  | old, [], new => (old, new)
  | old, i :: is, new => if i ∈ old then scan (old.erase i) is new else scan old is (new ++ [i])

/-- Links after `m2m_set`: the old ones without the deleted, plus the inserted (as a set). -/
def linksAfter (old ids : List Nat) : List Nat :=
  (old.filter (fun x => !(scan old ids []).1.contains x)) ++ (scan old ids []).2

theorem scan_spec : ∀ (ids old new : List Nat), old.Nodup →
    (∀ x, x ∈ (scan old ids new).1 ↔ x ∈ old ∧ x ∉ ids) ∧
    (∀ x, x ∈ (scan old ids new).2 → x ∈ new ∨ x ∈ ids) ∧
    (∀ x, x ∈ ids → x ∈ old ∨ x ∈ (scan old ids new).2) ∧
    (∀ x, x ∈ new → x ∈ (scan old ids new).2)
  | [], old, new, _ => by simp [scan]
  | i :: is, old, new, hnd => by
    unfold scan
    by_cases hi : i ∈ old
    · rw [ite_eq_left hi]
      obtain ⟨a, b, c, d⟩ := scan_spec is (old.erase i) new (hnd.erase i)
      refine ⟨fun x => ?_, fun x hx => ?_, fun x hx => ?_, d⟩
      · rw [a x, hnd.mem_erase_iff]
        simp only [List.mem_cons, not_or]
        constructor
        · rintro ⟨⟨h1, h2⟩, h3⟩; exact ⟨h2, h1, h3⟩
        · rintro ⟨h2, h1, h3⟩; exact ⟨⟨h1, h2⟩, h3⟩
      · rcases b x hx with h | h
        · exact Or.inl h
        · exact Or.inr (List.mem_cons_of_mem _ h)
      · rcases List.mem_cons.mp hx with h | h
        · subst h; exact Or.inl hi
        · rcases c x h with h' | h'
          · exact Or.inl ((hnd.mem_erase_iff).mp h').2
          · exact Or.inr h'
    · rw [ite_eq_right hi]
      obtain ⟨a, b, c, d⟩ := scan_spec is old (new ++ [i]) hnd
      refine ⟨fun x => ?_, fun x hx => ?_, fun x hx => ?_, fun x hx => d x (by simp [hx])⟩
      · rw [a x]
        simp only [List.mem_cons, not_or]
        constructor
        · rintro ⟨h1, h2⟩; exact ⟨h1, fun e => hi (e ▸ h1), h2⟩
        · rintro ⟨h1, _, h2⟩; exact ⟨h1, h2⟩
      · rcases b x hx with h | h
        · rcases List.mem_append.mp h with h | h
          · exact Or.inl h
          · exact Or.inr (by simp at h; simp [h])
        · exact Or.inr (List.mem_cons_of_mem _ h)
      · rcases List.mem_cons.mp hx with h | h
        · subst h; exact Or.inr (d x (by simp))
        · exact c x h

/-- **`set` gives exactly the requested links:** afterwards an id is linked if and only if it was
requested (duplicates in the request do no harm); only surplus links are deleted and nothing that
was requested is deleted. -/
theorem m2m_set_exact (old ids : List Nat) (hnd : old.Nodup) :
    (∀ x, x ∈ linksAfter old ids ↔ x ∈ ids) ∧
    (∀ x, x ∈ (scan old ids []).1 → x ∈ old ∧ x ∉ ids) := by
  obtain ⟨a, b, c, _⟩ := scan_spec ids old [] hnd
  refine ⟨fun x => ?_, fun x hx => (a x).mp hx⟩
  unfold linksAfter
  simp only [List.mem_append, List.mem_filter, Bool.not_eq_true', List.contains_eq_mem, decide_eq_false_iff_not]
  constructor
  · rintro (⟨h1, h2⟩ | h)
    · apply Classical.byContradiction
      intro hn
      exact h2 ((a x).mpr ⟨h1, hn⟩)
    · rcases b x h with h' | h'
      · simp at h'
      · exact h'
  · intro hx
    rcases c x hx with h | h
    · exact Or.inl ⟨h, fun hm => ((a x).mp hm).2 hx⟩
    · exact Or.inr h

/-! ## 8. Ids sent inside a workflow (write.rs `update_triggers_and_actions`, `upsert_actions`) -/

/-- What happens to one nested trigger/action: an existing row is updated or a new one is created. -/
inductive Write | update (id : Nat) | create
deriving DecidableEq

/-- `t.get("id").filter(|i| own.contains(i))` / `without_foreign_id`: the id is used only if the row
already belongs to this workflow (`own`; empty on create). -/
def writeFor (own : List Nat) (sent : Option Nat) : Write :=
  match sent with
  | some i => if i ∈ own then .update i else .create
  | none => .create

/-- **Saving a workflow never changes rows of another one (PR-176):** every row that is updated
belongs to the workflow being saved; on create nothing existing is updated at all. -/
theorem updates_stay_inside (own : List Nat) (sent : List (Option Nat)) :
    (∀ i, Write.update i ∈ sent.map (writeFor own) → i ∈ own) ∧
    (∀ w ∈ sent.map (writeFor []), w = Write.create) := by
  constructor
  · intro i h
    obtain ⟨s, _, hs⟩ := List.mem_map.mp h
    cases s with
    | none => simp [writeFor] at hs
    | some j =>
      by_cases hj : j ∈ own
      · simp only [writeFor, ite_eq_left hj, Write.update.injEq] at hs; exact hs ▸ hj
      · simp [writeFor, hj] at hs
  · intro w h
    obtain ⟨s, _, hs⟩ := List.mem_map.mp h
    cases s <;> simp [writeFor] at hs <;> exact hs.symm

/-- `cols.push(("order", index))` in `upsert_actions`: the action at position `index` gets that order. -/
def withOrder {α : Type} : List α → Nat → List (α × Nat)
  | [], _ => []
  | a :: as, i => (a, i) :: withOrder as (i + 1)

/-- **Action order:** the stored `order` values are 0, 1, 2, ... in the order of the request, so the
actions run in the order the client sent them. -/
theorem order_is_position {α : Type} : ∀ (l : List α) (i : Nat),
    (withOrder l i).map Prod.fst = l ∧ (withOrder l i).map Prod.snd = List.range' i l.length
  | [], _ => by simp [withOrder]
  | a :: as, i => by
    obtain ⟨h1, h2⟩ := order_is_position as (i + 1)
    simp [withOrder, h1, h2, List.range'_succ]

/-! ## 9. Pruning detached triggers and actions (write.rs `prune_detached`, `delete_workflow`) -/

/-- Link table `documents_workflow_triggers` / `_actions`: (workflow, trigger or action). -/
abbrev Links := List (Nat × Nat)

/-- `orphan_ids(..., Some(candidates))` minus the else-branch actions (`keep`). -/
def pruned (links : Links) (keep cands : List Nat) : List Nat :=
  cands.filter (fun t => !links.any (fun l => l.2 == t) && !keep.contains t)

/-- **Pruning touches only what the request detached and nobody uses:** a deleted row was among the
candidates, no workflow links to it, and it is not an action of an "else" branch. -/
theorem prune_only_unused (links : Links) (keep cands : List Nat) (t : Nat) (h : t ∈ pruned links keep cands) :
    t ∈ cands ∧ (∀ w, (w, t) ∉ links) ∧ t ∉ keep := by
  obtain ⟨h1, h2⟩ := List.mem_filter.mp h
  simp only [Bool.and_eq_true, Bool.not_eq_true', List.any_eq_false, beq_iff_eq, List.contains_eq_mem,
    decide_eq_false_iff_not] at h2
  exact ⟨h1, fun w hm => h2.1 (w, t) hm rfl, h2.2⟩

/-- `delete_workflow(wf)`: the links of `wf` go, then what only `wf` used is pruned. Returns the
remaining links and the deleted trigger/action ids. -/
def deleteWorkflow (links : Links) (keep : List Nat) (wf : Nat) : Links × List Nat :=
  let before := (links.filter (fun l => l.1 == wf)).map Prod.snd
  let links' := links.filter (fun l => !(l.1 == wf))
  (links', pruned links' keep before)

/-- **Deleting a workflow keeps what others use:** a trigger or action that another workflow links
to survives, links of other workflows are untouched, and no remaining link points to a deleted row. -/
theorem delete_workflow_spares_shared (links : Links) (keep : List Nat) (wf : Nat) :
    (∀ w t, w ≠ wf → (w, t) ∈ links → (w, t) ∈ (deleteWorkflow links keep wf).1 ∧
      t ∉ (deleteWorkflow links keep wf).2) ∧
    (∀ w t, (w, t) ∈ (deleteWorkflow links keep wf).1 → t ∉ (deleteWorkflow links keep wf).2) ∧
    (∀ t, t ∈ (deleteWorkflow links keep wf).2 → (wf, t) ∈ links) := by
  have hkeepLink : ∀ w t, w ≠ wf → (w, t) ∈ links → (w, t) ∈ links.filter (fun l => !(l.1 == wf)) := by
    intro w t hw hm
    exact List.mem_filter.mpr ⟨hm, by simp [hw]⟩
  refine ⟨fun w t hw hm => ⟨hkeepLink w t hw hm, fun hp => ?_⟩, fun w t hm hp => ?_, fun t hp => ?_⟩
  · exact (prune_only_unused _ keep _ t hp).2.1 w (hkeepLink w t hw hm)
  · exact (prune_only_unused _ keep _ t hp).2.1 w hm
  · have := (prune_only_unused _ keep _ t hp).1
    obtain ⟨l, hl, rfl⟩ := List.mem_map.mp this
    obtain ⟨h1, h2⟩ := List.mem_filter.mp hl
    have : l.1 = wf := by simpa using h2
    rw [← this]; exact h1

end PaperRustProof.Workflows

open PaperRustProof.Workflows in
#print axioms lookups_bounded
open PaperRustProof.Workflows in
#print axioms accepted_is_small
open PaperRustProof.Workflows in
#print axioms depth_limit_sharp
open PaperRustProof.Workflows in
#print axioms op_table
open PaperRustProof.Workflows in
#print axioms basic_ops_everywhere
open PaperRustProof.Workflows in
#print axioms range_and_in
open PaperRustProof.Workflows in
#print axioms consumption_needs_filter
open PaperRustProof.Workflows in
#print axioms null_mailrule_is_enough
open PaperRustProof.Workflows in
#print axioms action_complete
open PaperRustProof.Workflows in
#print axioms merge_passwords_spec
open PaperRustProof.Workflows in
#print axioms merge_headers_spec
open PaperRustProof.Workflows in
#print axioms m2m_set_exact
open PaperRustProof.Workflows in
#print axioms updates_stay_inside
open PaperRustProof.Workflows in
#print axioms order_is_position
open PaperRustProof.Workflows in
#print axioms prune_only_unused
open PaperRustProof.Workflows in
#print axioms delete_workflow_spares_shared
