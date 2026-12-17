/-
  pl-documents: read-only `/api/documents/` routes and the document serializer.

  Rust modelled (crates/pl-documents/src):
  * `views.rs`          : `doc_auth` (root resolution), `history` (permission gate), `notes`/`root`
                          (owner-aware object), `resolve_version`, `next_asn` / `next_asn_query`,
                          `drf_int` / `float_as_drf_int` / `strip_decimal_suffix`, `count_available` +
                          the `documents` check of `selection_data_view`
  * `selection_data.rs` : `all_unfiltered_sql` (counting from the label counters), `pred_is_unfiltered`
  * `listing.rs`        : slice arithmetic of `search_list`
  * `serializer.rs`     : `active_fields`, `sanitize_filename`, `public_archive_filename`

  Modelling assumptions:
  * SQL: tables are lists of rows, a query is a filter/count over the list. Document ids are unique
    (primary key), so the list of rows a caller may use (`avail`) has no duplicates.
  * `count_available`: `avail` is the list of ids that are outside the trash and pass
    `permitted_document_ids(user, "view_document")` (pl-authz, proved there).
  * Label counters (`paperrust_label_count` + delta): for one fixed label, the counter of bucket
    `b` is the number of non-deleted documents (versions included) carrying the label whose bucket
    is `b`; the bucket of a document is `COALESCE(owner of its root row, 0)`, the same expression
    the correction query uses. No document is owned by a user with id 0 (hypothesis `howner`).
  * `drf_int`, float branch: a JSON float with zero fraction is given by its mathematical value
    `v : Int`; `f as i64` saturates. String branch: strings are `List Char`, the text is already
    trimmed; `pagination::python_int` is not modelled (pl-core).
  * File names: characters over an alphabet `C` with a UTF-8 width `w c` between 1 and 4.
  * Not modelled: the SQL text itself, pagination (pl-core), full-text search (pl-search).
-/

namespace PaperRustProof.Documents

/-! ## 1. `doc_auth`: the permission object of a version is its root -/

structure Row where
  id : Nat
  root : Option Nat
  owner : Option Nat
  deleted : Bool

structure DocAuth where
  id : Nat
  rootId : Nat
  /-- owner used by `has_perms_owner_aware` (root owner) -/
  ownOwner : Option Nat
  /-- owner of the row itself -/
  ownOwnerSelf : Option Nat
deriving DecidableEq

/-- `doc_auth`: `d LEFT JOIN r ON r.id = d.root_document_id`; `lookup` finds a row by id (trash
included, like the join). -/
def docAuth (lookup : Nat → Option Row) (id : Nat) (includeDeleted : Bool) : Option DocAuth :=
  match lookup id with
  | none => none
  | some d =>
    if !includeDeleted && d.deleted then none
    else
      match d.root.bind lookup with
      | some r => some ⟨d.id, r.id, r.owner, d.owner⟩
      | none => some ⟨d.id, d.id, d.owner, d.owner⟩

/-- A user as the read routes see it. -/
structure User where
  id : Nat
  superuser : Bool
  viewLogentry : Bool

/-- May `u` view the object with this owner (`has_perms_owner_aware` / object permission):
superuser, no owner, own, or an object grant. -/
def canView (u : User) (granted : Bool) (owner : Option Nat) : Bool :=
  u.superuser || owner == none || owner == some u.id || granted

/-- **A1.** For a version whose root row exists, notes/history/root/share-links decide on the
root document: its id and its owner, never the owner stored on the version row. For a root (or a
version whose root row is gone) the document itself is the object. -/
theorem docAuth_uses_root (lookup : Nat → Option Row) (id : Nat) (incl : Bool) (a : DocAuth)
    (h : docAuth lookup id incl = some a) :
    ∃ d, lookup id = some d ∧ a.id = d.id ∧ a.ownOwnerSelf = d.owner ∧
      ((∃ r, d.root.bind lookup = some r ∧ a.rootId = r.id ∧ a.ownOwner = r.owner) ∨
       (d.root.bind lookup = none ∧ a.rootId = d.id ∧ a.ownOwner = d.owner)) := by
  unfold docAuth at h
  cases hd : lookup id with
  | none => simp [hd] at h
  | some d =>
    simp only [hd] at h
    by_cases hdel : (!incl && d.deleted) = true
    · simp [hdel] at h
    · simp only [hdel] at h
      cases hr : d.root.bind lookup with
      | none =>
        simp only [hr] at h
        simp only [Bool.false_eq_true, ite_false, Option.some.injEq] at h
        subst h
        exact ⟨d, rfl, rfl, rfl, Or.inr ⟨hr, rfl, rfl⟩⟩
      | some r =>
        simp only [hr] at h
        simp only [Bool.false_eq_true, ite_false, Option.some.injEq] at h
        subst h
        exact ⟨d, rfl, rfl, rfl, Or.inl ⟨r, hr, rfl, rfl⟩⟩

/-- **A1.** Without `include_deleted` a document in the trash is "not found" (notes, history,
share links, retrieve), whoever asks. -/
theorem docAuth_hides_trash (lookup : Nat → Option Row) (id : Nat) (d : Row)
    (hd : lookup id = some d) (hdel : d.deleted = true) : docAuth lookup id false = none := by
  simp [docAuth, hd, hdel]

/-! ## 2. `history`: never shown for a document the caller could not open -/

/-- The gate of `history` after `doc_auth`: `true` = 403. -/
def historyRefused (u : User) (a : DocAuth) : Bool :=
  !u.viewLogentry || (a.ownOwner.isSome && a.ownOwner != some u.id && !u.superuser)

/-- **A2.** Whoever gets the audit history of a document has `auditlog.view_logentry` and is the
owner of the root document, or the document has no owner, or is a superuser. Each of these may
also view the document, whatever the grants say. -/
theorem history_only_for_viewers (u : User) (a : DocAuth) (granted : Bool)
    (h : historyRefused u a = false) :
    u.viewLogentry = true ∧ (u.superuser = true ∨ a.ownOwner = none ∨ a.ownOwner = some u.id) ∧
      canView u granted a.ownOwner = true := by
  unfold historyRefused at h
  cases hv : u.viewLogentry <;> cases hs : u.superuser <;> cases ho : a.ownOwner with
  | none => simp_all [canView]
  | some o =>
    by_cases hou : o = u.id
    · simp_all [canView]
    · simp_all [canView]

/-- Sharpness: an object grant is not enough for the history (as upstream). A foreign document
shared with the caller can be viewed, its history is refused. -/
theorem history_refused_for_shared_foreign :
    ∃ (u : User) (a : DocAuth), canView u true a.ownOwner = true ∧ historyRefused u a = true :=
  ⟨⟨2, false, true⟩, ⟨7, 7, some 1, some 1⟩, by decide, by decide⟩

/-! ## 3. `selection_data` (POST): the count check means "all exist, all visible, none twice" -/

/-- `count_available`: `SELECT count(id) … WHERE id IN (ids) AND <not deleted> AND <visible>`. -/
def countAvailable (avail ids : List Nat) : Nat := (avail.filter (fun d => decide (d ∈ ids))).length

theorem filter_cons_split (l : List Nat) (x : Nat) (xs : List Nat) :
    (l.filter (fun d => decide (d ∈ x :: xs))).length =
      (l.filter (fun d => decide (d ∈ xs))).length +
        (l.filter (fun d => decide (d = x) && !decide (d ∈ xs))).length := by
  induction l with
  | nil => rfl
  | cons d ds ih =>
    simp only [List.filter_cons]
    by_cases h1 : d = x
    · subst h1
      by_cases h2 : d ∈ xs <;> simp [h2] at ih ⊢ <;> omega
    · by_cases h2 : d ∈ xs <;> simp [h1, h2] at ih ⊢ <;> omega

theorem filter_single (avail : List Nat) (hn : avail.Nodup) (x : Nat) (xs : List Nat) :
    (avail.filter (fun d => decide (d = x) && !decide (d ∈ xs))).length =
      if x ∈ avail ∧ x ∉ xs then 1 else 0 := by
  induction avail with
  | nil => simp
  | cons d ds ih =>
    have hnd := List.nodup_cons.mp hn
    have ih' := ih hnd.2
    by_cases h1 : d = x
    · subst h1
      have hnot : ¬ (d ∈ ds ∧ d ∉ xs) := fun h => hnd.1 h.1
      rw [ite_eq_right hnot] at ih'
      by_cases h2 : d ∈ xs
      · simp [List.filter, h2, ih']
      · simp [List.filter, h2, ih']
    · have hx : (x ∈ d :: ds ∧ x ∉ xs) ↔ (x ∈ ds ∧ x ∉ xs) := by
        simp [List.mem_cons, Ne.symm h1]
      simp only [List.filter, h1, decide_false, Bool.false_and]
      rw [ih']
      by_cases hc : x ∈ ds ∧ x ∉ xs
      · rw [ite_eq_left hc, ite_eq_left (hx.mpr hc)]
      · rw [ite_eq_right hc, ite_eq_right (fun h => hc (hx.mp h))]

theorem countAvailable_le (avail : List Nat) (hn : avail.Nodup) :
    ∀ ids : List Nat, countAvailable avail ids ≤ ids.length ∧
      (countAvailable avail ids = ids.length ↔ (ids.Nodup ∧ ∀ i ∈ ids, i ∈ avail))
  | [] => by simp [countAvailable]
  | x :: xs => by
    obtain ⟨hle, hiff⟩ := countAvailable_le avail hn xs
    have hsplit := filter_cons_split avail x xs
    have hone := filter_single avail hn x xs
    unfold countAvailable at hle hiff ⊢
    rw [hsplit, hone]
    by_cases hc : x ∈ avail ∧ x ∉ xs
    · rw [ite_eq_left hc]
      refine ⟨by simp; omega, ?_⟩
      constructor
      · intro h
        have h' : (avail.filter (fun d => decide (d ∈ xs))).length = xs.length := by simp at h; omega
        obtain ⟨hnd, hall⟩ := hiff.mp h'
        refine ⟨List.nodup_cons.mpr ⟨hc.2, hnd⟩, ?_⟩
        intro i hi
        rcases List.mem_cons.mp hi with rfl | hi'
        · exact hc.1
        · exact hall i hi'
      · intro h
        have hnd := List.nodup_cons.mp h.1
        have := hiff.mpr ⟨hnd.2, fun i hi => h.2 i (List.mem_cons_of_mem _ hi)⟩
        simp; omega
    · rw [ite_eq_right hc]
      refine ⟨by simp; omega, ?_⟩
      constructor
      · intro h
        simp at h; omega
      · intro h
        have hnd := List.nodup_cons.mp h.1
        exact absurd ⟨h.2 x (by simp), hnd.1⟩ hc

/-- **A3 (PR-101).** The `documents` list of `POST selection_data/` passes validation exactly if
every id is outside the trash and visible to the caller and no id is named twice. A foreign id, an
id in the trash and a missing id fail the same count and get the same 400: the answer does not
tell whether somebody else's document exists. -/
theorem documents_check_exact (avail : List Nat) (hn : avail.Nodup) (ids : List Nat) :
    countAvailable avail ids = ids.length ↔ (ids.Nodup ∧ ∀ i ∈ ids, i ∈ avail) :=
  (countAvailable_le avail hn ids).2

/-- The count never exceeds the list length, so the `!=` test in the handler is the only way to
fail (no overflow, no "more rows than ids"). -/
theorem countAvailable_bound (avail : List Nat) (hn : avail.Nodup) (ids : List Nat) :
    countAvailable avail ids ≤ ids.length :=
  (countAvailable_le avail hn ids).1

/-! ## 4. `for_all_unfiltered`: counting from the label counters equals counting the selection -/

/-- One document row, seen for one fixed label (a tag, a correspondent, ...). `rootOwner` is the
owner of the root row (`r.owner_id` for a version, the own owner for a root). -/
structure CDoc where
  isVersion : Bool
  deleted : Bool
  rootOwner : Option Int
  hasLabel : Bool
  excluded : Bool
  granted : Bool

/-- `COALESCE(owner, 0) IN (uid, 0)`. -/
def inBuckets (uid : Int) (o : Option Int) : Bool := o.getD 0 == uid || o.getD 0 == 0

def b2n (b : Bool) : Nat := if b then 1 else 0

/-- Contribution of a row to `Σ_B counter` (restricted user: buckets `{uid, 0}`). -/
def cCounter (uid : Int) (d : CDoc) : Nat := b2n (!d.deleted && d.hasLabel && inBuckets uid d.rootOwner)
/-- `adj` part 1: non-deleted versions in the buckets (sign −1). -/
def cVersions (uid : Int) (d : CDoc) : Nat :=
  b2n (d.isVersion && !d.deleted && inBuckets uid d.rootOwner && d.hasLabel)
/-- `adj` part 2: excluded non-deleted roots in the buckets (sign −1). -/
def cExcluded (uid : Int) (d : CDoc) : Nat :=
  b2n (d.excluded && !d.isVersion && !d.deleted && inBuckets uid d.rootOwner && d.hasLabel)
/-- `adj` part 3: shared foreign roots, not excluded (sign +1). -/
def cShared (uid : Int) (d : CDoc) : Nat :=
  b2n (!d.isVersion && !d.deleted && d.rootOwner.isSome && d.rootOwner != some uid && d.granted && !d.excluded
    && d.hasLabel)
/-- The selection itself: visible, non-deleted roots minus the excluded ones, carrying the label
(`Visibility::root_row`: own OR without owner OR shared). -/
def cSel (uid : Int) (d : CDoc) : Nat :=
  b2n (!d.isVersion && !d.deleted && !d.excluded && d.hasLabel
    && (d.rootOwner == none || d.rootOwner == some uid || d.granted))

def total (f : CDoc → Nat) (docs : List CDoc) : Nat := (docs.map f).foldr (· + ·) 0

theorem total_cons (f : CDoc → Nat) (d : CDoc) (ds : List CDoc) : total f (d :: ds) = f d + total f ds := rfl

theorem counter_pointwise (uid : Int) (d : CDoc) (ho : d.rootOwner ≠ some 0) :
    cCounter uid d + cShared uid d = cSel uid d + cVersions uid d + cExcluded uid d := by
  obtain ⟨v, del, o, l, e, g⟩ := d
  cases o with
  | none =>
    cases v <;> cases del <;> cases l <;> cases e <;> cases g <;>
      simp [cCounter, cShared, cSel, cVersions, cExcluded, inBuckets, b2n]
  | some x =>
    have hx : x ≠ 0 := fun h => ho (by simp [h])
    by_cases hxu : x = uid
    · subst hxu
      cases v <;> cases del <;> cases l <;> cases e <;> cases g <;>
        simp [cCounter, cShared, cSel, cVersions, cExcluded, inBuckets, b2n]
    · cases v <;> cases del <;> cases l <;> cases e <;> cases g <;>
        simp [cCounter, cShared, cSel, cVersions, cExcluded, inBuckets, b2n, hx, hxu]

/-- **A4 (PERF-SCALE §13).** For a restricted user and every label: the number `selection_data`
reports from the counters (`Σ counter − versions − excluded roots + shared foreign roots`) is the
number of selected documents carrying the label (visible, non-deleted roots minus the excluded
ones). Stated without subtraction: counter + shared = selection + versions + excluded. -/
theorem counter_formula (uid : Int) (docs : List CDoc)
    (howner : ∀ d ∈ docs, d.rootOwner ≠ some 0) :
    total (cCounter uid) docs + total (cShared uid) docs =
      total (cSel uid) docs + total (cVersions uid) docs + total (cExcluded uid) docs := by
  induction docs with
  | nil => rfl
  | cons d ds ih =>
    have h1 := counter_pointwise uid d (howner d (by simp))
    have h2 := ih (fun x hx => howner x (by simp [hx]))
    simp only [total_cons]
    omega

/-- Superuser variant: all buckets, no shared part. -/
def sCounter (d : CDoc) : Nat := b2n (!d.deleted && d.hasLabel)
def sVersions (d : CDoc) : Nat := b2n (d.isVersion && !d.deleted && d.hasLabel)
def sExcluded (d : CDoc) : Nat := b2n (d.excluded && !d.isVersion && !d.deleted && d.hasLabel)
def sSel (d : CDoc) : Nat := b2n (!d.isVersion && !d.deleted && !d.excluded && d.hasLabel)

/-- **A4.** The same for a superuser (sees every root). -/
theorem counter_formula_superuser (docs : List CDoc) :
    total sCounter docs = total sSel docs + total sVersions docs + total sExcluded docs := by
  induction docs with
  | nil => rfl
  | cons d ds ih =>
    have h1 : sCounter d = sSel d + sVersions d + sExcluded d := by
      obtain ⟨v, del, o, l, e, g⟩ := d
      cases v <;> cases del <;> cases l <;> cases e <;> simp [sCounter, sSel, sVersions, sExcluded, b2n]
    simp only [total_cons]
    omega

/-- Sharpness of the hypothesis `howner`: a document owned by a user with id 0 would sit in the
bucket "no owner" and be counted for everybody although nobody else may see it. (Django user ids
start at 1; `COALESCE(owner, 0)` relies on that.) -/
theorem counter_formula_needs_no_owner_zero :
    ∃ d : CDoc, cCounter 1 d + cShared 1 d ≠ cSel 1 d + cVersions 1 d + cExcluded 1 d :=
  ⟨⟨false, false, some 0, true, false, false⟩, by decide⟩

/-! ### `pred_is_unfiltered`: the counter path is only taken for a filter that selects everything -/

inductive Tri where
  | t | f | n
deriving DecidableEq

def Tri.and : Tri → Tri → Tri
  | .f, _ => .f
  | _, .f => .f
  | .t, .t => .t
  | _, _ => .n

inductive Pred (A : Type) where
  | tru
  | fls
  | and (l : List (Pred A))
  | other (a : A)

mutual
  def Pred.eval {A : Type} (σ : A → Tri) : Pred A → Tri
    | .tru => .t
    | .fls => .f
    | .and l => Pred.evalAll σ l
    | .other a => σ a
  def Pred.evalAll {A : Type} (σ : A → Tri) : List (Pred A) → Tri
    | [] => .t
    | p :: ps => (Pred.eval σ p).and (Pred.evalAll σ ps)
end

mutual
  /-- `pred_is_unfiltered`. -/
  def Pred.unfiltered {A : Type} : Pred A → Bool
    | .tru => true
    | .and l => Pred.unfilteredAll l
    | _ => false
  def Pred.unfilteredAll {A : Type} : List (Pred A) → Bool
    | [] => true
    | p :: ps => Pred.unfiltered p && Pred.unfilteredAll ps
end

mutual
  theorem unfiltered_true {A : Type} (σ : A → Tri) : ∀ p : Pred A, p.unfiltered = true → p.eval σ = .t
    | .tru, _ => rfl
    | .fls, h => by simp [Pred.unfiltered] at h
    | .and l, h => by
      rw [Pred.unfiltered] at h
      rw [Pred.eval]; exact unfilteredAll_true σ l h
    | .other _, h => by simp [Pred.unfiltered] at h
  theorem unfilteredAll_true {A : Type} (σ : A → Tri) :
      ∀ l : List (Pred A), Pred.unfilteredAll l = true → Pred.evalAll σ l = .t
    | [], _ => rfl
    | p :: ps, h => by
      rw [Pred.unfilteredAll, Bool.and_eq_true] at h
      rw [Pred.evalAll, unfiltered_true σ p h.1, unfilteredAll_true σ ps h.2]; rfl
end

/-- **A5.** When `pred_is_unfiltered` says "no filter", the predicate is TRUE for every row under
every valuation of the leaves: the counter shortcut is never taken for a filter that could drop a
document. -/
theorem unfiltered_selects_everything {A : Type} (p : Pred A) (h : p.unfiltered = true) (σ : A → Tri) :
    p.eval σ = .t :=
  unfiltered_true σ p h

/-! ## 5. `next_asn` -/

/-- `MAX(archive_serial_number)` over the rows considered (`None` = no ASN), `+ 1`. -/
def maxAsn : List (Option Nat) → Nat
  | [] => 0
  | none :: xs => maxAsn xs
  | some a :: xs => max a (maxAsn xs)

def nextAsn (asns : List (Option Nat)) : Nat := maxAsn asns + 1

theorem le_maxAsn : ∀ (asns : List (Option Nat)) (a : Nat), some a ∈ asns → a ≤ maxAsn asns
  | [], _, h => by simp at h
  | none :: xs, a, h => by
    have : some a ∈ xs := by simpa using h
    exact le_maxAsn xs a this
  | some b :: xs, a, h => by
    simp only [maxAsn]
    rcases List.mem_cons.mp h with h' | h'
    · simp only [Option.some.injEq] at h'; subst h'; exact Nat.le_max_left _ _
    · exact Nat.le_trans (le_maxAsn xs a h') (Nat.le_max_right _ _)

/-- **A6 (A-109).** The suggested ASN is larger than every ASN among the documents considered, the
trash included; it is 1 when there is none. With `documents.change_document` "considered" is every
document, so saving the suggestion cannot hit the uniqueness of an ASN held in the trash. -/
theorem nextAsn_free (asns : List (Option Nat)) : ∀ a, some a ∈ asns → a < nextAsn asns := by
  intro a h
  have := le_maxAsn asns a h
  unfold nextAsn; omega

theorem nextAsn_empty (asns : List (Option Nat)) (h : ∀ a, some a ∉ asns) : nextAsn asns = 1 := by
  have : maxAsn asns = 0 := by
    induction asns with
    | nil => rfl
    | cons x xs ih =>
      cases x with
      | none => simpa [maxAsn] using ih (fun a ha => h a (by simp [ha]))
      | some b => exact absurd (by simp) (h b)
  simp [nextAsn, this]

/-- The query of `next_asn`: with the right to change documents all rows, otherwise only the rows
the caller may see (`id IN permitted_document_ids(user, "view_document", include_deleted)`). -/
def nextAsnFor (mayChange : Bool) (docs : List (Bool × Option Nat)) : Nat :=
  nextAsn ((docs.filter (fun d => mayChange || d.1)).map (·.2))

/-- **A6 (PR-348).** For a read-only account the answer depends only on the documents it can see:
two archives that agree on those documents give the same number, whatever ASNs other users'
documents carry. -/
theorem nextAsn_readonly_noninterference (docs1 docs2 : List (Bool × Option Nat))
    (h : docs1.filter (·.1) = docs2.filter (·.1)) : nextAsnFor false docs1 = nextAsnFor false docs2 := by
  simp only [nextAsnFor, Bool.false_or]
  rw [h]

/-! ## 6. `drf_int` (ids of `documents` / `excluded_documents`) -/

def i64Max : Int := 9223372036854775807
def i64Min : Int := -9223372036854775808

/-- Rust `f as i64` for an integral float of value `v`: saturating. -/
def castSat (v : Int) : Int := if v > i64Max then i64Max else if v < i64Min then i64Min else v

/-- `strip_decimal_suffix` after the fix: `t.trim_end_matches('0').strip_suffix('.').unwrap_or(t)`. -/
def stripNew (t : List Char) : List Char :=
  match t.reverse.dropWhile (· == '0') with
  | '.' :: rest => rest.reverse
  | _ => t

/-- Float branch after the fix (`float_as_drf_int`): integral and `|f| < 1e16`. -/
def floatNew (v : Int) : Option Int := if -10000000000000000 < v ∧ v < 10000000000000000 then some (castSat v) else none

namespace Finding

/-- `drf_int` before the fix, float branch: `n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)`. -/
def floatOld (v : Int) : Option Int := some (castSat v)

/-- **Finding D-1a.** `1e30` in `documents` / `excluded_documents` was accepted as the id
`9223372036854775807`: a different number than the client sent (DRF rejects it, Python writes
`1e+30`). -/
theorem float_saturates : floatOld (10 ^ 30) = some i64Max ∧ i64Max ≠ 10 ^ 30 := by decide

/-- `drf_int` before the fix, string branch: `t.strip_suffix('.')`, then cut at the FIRST `.` if
only zeros follow. -/
def splitFirstDot : List Char → Option (List Char × List Char)
  | [] => none
  | c :: cs => if c = '.' then some ([], cs) else (splitFirstDot cs).map (fun (a, b) => (c :: a, b))

def stripOld (t : List Char) : List Char :=
  let t1 := match t.reverse with
    | '.' :: r => r.reverse
    | _ => t
  match splitFirstDot t1 with
  | some (a, b) => if b.all (· == '0') then a else t1
  | none => t1

/-- **Finding D-1b.** `"1.."` and `"1.0."` were read as the integer 1: two suffixes were removed
where DRF's `re.sub(r'\.0*\s*$', '', s)` removes one (and then fails on `"1."` / `"1.0"`). -/
theorem double_suffix_accepted :
    stripOld "1..".toList = "1".toList ∧ stripOld "1.0.".toList = "1".toList := by decide

/-- The fixed function leaves a non-number behind in both cases. -/
theorem double_suffix_fixed :
    stripNew "1..".toList = "1.".toList ∧ stripNew "1.0.".toList = "1.0".toList := by decide

end Finding

/-- **A7 (fix of D-1a).** A float is accepted as an id only below 10^16 in magnitude, and then the
id is exactly the number sent: nothing is clamped to another id. -/
theorem floatNew_exact (v r : Int) (h : floatNew v = some r) :
    r = v ∧ -10000000000000000 < v ∧ v < 10000000000000000 := by
  unfold floatNew at h
  by_cases hc : -10000000000000000 < v ∧ v < 10000000000000000
  · rw [ite_eq_left hc] at h
    simp only [Option.some.injEq] at h
    refine ⟨?_, hc⟩
    subst h
    unfold castSat i64Max i64Min
    rw [ite_eq_right (by omega), ite_eq_right (by omega)]
  · rw [ite_eq_right hc] at h; simp at h

theorem dropWhile_zeros (k : Nat) (rest : List Char) (h : ∀ c, rest.head? = some c → c ≠ '0') :
    (List.replicate k '0' ++ rest).dropWhile (· == '0') = rest := by
  induction k with
  | zero =>
    cases rest with
    | nil => rfl
    | cons c cs =>
      have := h c rfl
      simp [this]
  | succ k ih => simp [List.replicate_succ, ih]

/-- **A7 (fix of D-1b).** Exactly one decimal suffix `.000…` is removed: a text `p.000` becomes
`p`, whatever `p` is (so `"1.."` becomes `"1."`, which is no integer). -/
theorem stripNew_suffix (p : List Char) (k : Nat) : stripNew (p ++ '.' :: List.replicate k '0') = p := by
  unfold stripNew
  have hrev : (p ++ '.' :: List.replicate k '0').reverse = List.replicate k '0' ++ '.' :: p.reverse := by
    simp [List.reverse_append, List.reverse_cons, List.reverse_replicate]
  rw [hrev, dropWhile_zeros k _ (by intro c hc; simp at hc; subst hc; decide)]
  simp

/-- **A7.** A text without `.` is never changed: trailing zeros of a plain number stay (`"120"`
is 120, not 12). -/
theorem stripNew_plain (t : List Char) (h : '.' ∉ t) : stripNew t = t := by
  unfold stripNew
  have hsub : ∀ c ∈ t.reverse.dropWhile (· == '0'), c ∈ t := by
    intro c hc
    exact List.mem_reverse.mp ((List.dropWhile_sublist _).subset hc)
  split
  · rename_i rest heq
    exact absurd (hsub '.' (by rw [heq]; simp)) h
  · rfl

/-! ## 7. `resolve_version`: `?version=` cannot read another document -/

/-- The check after the row is fetched: `id != root_id && root != Some(root_id)` → 404. -/
def versionAccepted (rootId : Nat) (r : Row) : Bool := r.id == rootId || r.root == some rootId

/-- **A8.** Content and page count returned for `?version=<id>` come from the requested document
itself or from one of its versions. The id of any other document, visible or not, gives 404. -/
theorem version_in_series (rootId : Nat) (r : Row) :
    versionAccepted rootId r = true ↔ (r.id = rootId ∨ r.root = some rootId) := by
  simp [versionAccepted]

/-! ## 8. `search_list`: the slice of hits is always inside the hit list -/

/-- `start = offset`, `stop = start.saturating_add(page_size).min(count)`. -/
def sliceStop (start pageSize count : Nat) : Nat := min (start + pageSize) count

/-- **A9.** `page.slice(start, stop)`: the end never passes the number of hits, the slice is at
most one page long, and it is a real range whenever the offset is inside the hit list. -/
theorem slice_in_bounds (start pageSize count : Nat) :
    sliceStop start pageSize count ≤ count ∧ sliceStop start pageSize count - start ≤ pageSize ∧
      (start ≤ count → start ≤ sliceStop start pageSize count) := by
  unfold sliceStop
  refine ⟨Nat.min_le_right _ _, ?_, ?_⟩
  · have := Nat.min_le_left (start + pageSize) count; omega
  · intro h; exact Nat.le_min.mpr ⟨Nat.le_add_right _ _, h⟩

/-! ## 9. `active_fields`: which fields a response can carry -/

section Fields

variable {F : Type} [DecidableEq F]

/-- `active_fields`. `allF` = `DOCUMENT_FIELDS`, `perms` = `"permissions"`, `ucc` =
`"user_can_change"`, `shared` = `"is_shared_by_requester"`. -/
def activeFields (allF : List F) (perms ucc shared : F) (requested : Option (List F)) (fullPerms : Bool) : List F :=
  let f := match requested with
    | some l => allF.filter (fun n => decide (n ∈ l))
    | none => allF
  if fullPerms then
    if ucc ∈ f then (f.erase ucc).filter (fun n => n != shared) else f
  else f.filter (fun n => n != perms)

/-- **A10.** The response fields are always a sub-list of `DOCUMENT_FIELDS` in its order, and with
`fields=` only requested names: no query parameter adds a field. -/
theorem activeFields_sublist (allF : List F) (perms ucc shared : F) (requested : Option (List F)) (full : Bool) :
    (activeFields allF perms ucc shared requested full).Sublist allF ∧
      ∀ l, requested = some l → ∀ n ∈ activeFields allF perms ucc shared requested full, n ∈ l := by
  have hbase : ∀ (f : List F), (if full then (if ucc ∈ f then (f.erase ucc).filter (fun n => n != shared) else f)
      else f.filter (fun n => n != perms)).Sublist f := by
    intro f
    by_cases hf : full = true
    · rw [ite_eq_left hf]
      by_cases hu : ucc ∈ f
      · rw [ite_eq_left hu]; exact List.filter_sublist.trans List.erase_sublist
      · rw [ite_eq_right hu]; exact List.Sublist.refl _
    · rw [ite_eq_right hf]; exact List.filter_sublist
  cases requested with
  | none =>
    refine ⟨hbase allF, ?_⟩
    intro l hl; cases hl
  | some l =>
    refine ⟨(hbase _).trans List.filter_sublist, ?_⟩
    intro l' hl' n hn
    simp only [Option.some.injEq] at hl'
    subst hl'
    have := (hbase (allF.filter (fun n => decide (n ∈ l)))).subset hn
    simpa using (List.mem_filter.mp this).2

/-- **A10.** The grant lists (`permissions`: who may view/change) are only part of a response
asked for with `full_perms`; a plain request never carries them, whatever `fields=` says. -/
theorem permissions_only_with_full_perms (allF : List F) (perms ucc shared : F) (requested : Option (List F)) :
    perms ∉ activeFields allF perms ucc shared requested false := by
  simp [activeFields]

end Fields

/-! ## 10. File names: `sanitize_filename`, `public_archive_filename` -/

section Names

variable {C : Type}

def byteLen (w : C → Nat) (l : List C) : Nat := (l.map w).foldr (· + ·) 0

theorem byteLen_append (w : C → Nat) (a b : List C) : byteLen w (a ++ b) = byteLen w a + byteLen w b := by
  induction a with
  | nil => simp [byteLen]
  | cons x xs ih =>
    have h1 : byteLen w ((x :: xs) ++ b) = w x + byteLen w (xs ++ b) := rfl
    have h2 : byteLen w (x :: xs) = w x + byteLen w xs := rfl
    omega

/-- `while s.len() > 255 { s.pop(); }` with fuel. -/
def popLoop (w : C → Nat) : Nat → List C → List C
  | 0, l => l
  | k + 1, l => if byteLen w l > 255 then popLoop w k l.dropLast else l

theorem popLoop_le (w : C → Nat) : ∀ (k : Nat) (l : List C), l.length ≤ k → byteLen w (popLoop w k l) ≤ 255
  | 0, l, h => by
    have : l = [] := List.eq_nil_of_length_eq_zero (by omega)
    subst this; simp [popLoop, byteLen]
  | k + 1, l, h => by
    unfold popLoop
    by_cases hc : byteLen w l > 255
    · rw [ite_eq_left hc]
      exact popLoop_le w k l.dropLast (by simp; omega)
    · rw [ite_eq_right hc]; omega

theorem popLoop_id (w : C → Nat) (k : Nat) (l : List C) (h : byteLen w l ≤ 255) : popLoop w k l = l := by
  cases k with
  | zero => rfl
  | succ k => unfold popLoop; rw [ite_eq_right (by omega)]

theorem popLoop_sublist (w : C → Nat) : ∀ (k : Nat) (l : List C), (popLoop w k l).Sublist l
  | 0, l => List.Sublist.refl l
  | k + 1, l => by
    unfold popLoop
    by_cases hc : byteLen w l > 255
    · rw [ite_eq_left hc]; exact (popLoop_sublist w k l.dropLast).trans (List.dropLast_sublist l)
    · rw [ite_eq_right hc]; exact List.Sublist.refl l

/-- `sanitize_filename`: map forbidden characters to `-`, then pop while longer than 255 bytes. -/
def sanitize (w : C → Nat) (bad : C → Bool) (dash : C) (name : List C) : List C :=
  let s := name.map (fun c => if bad c then dash else c)
  popLoop w s.length s

/-- **A11.** A sanitized name has at most 255 bytes and contains no path separator, no control
character and none of `: * ? " < > |` (`bad`), given that `-` itself is not forbidden. -/
theorem sanitize_safe (w : C → Nat) (bad : C → Bool) (dash : C) (hdash : bad dash = false) (name : List C) :
    byteLen w (sanitize w bad dash name) ≤ 255 ∧ ∀ c ∈ sanitize w bad dash name, bad c = false := by
  refine ⟨popLoop_le w _ _ (Nat.le_refl _), ?_⟩
  intro c hc
  have hm := (popLoop_sublist w _ _).subset hc
  simp only [List.mem_map] at hm
  obtain ⟨d, _, rfl⟩ := hm
  by_cases hb : bad d = true
  · simp [hb, hdash]
  · simp [hb]

/-- `bytes[..min(n)]` + `decode(errors="ignore")`: the longest prefix of whole characters within `n`
bytes. -/
def takeBytes (w : C → Nat) : Nat → List C → List C
  | _, [] => []
  | n, c :: cs => if w c ≤ n then c :: takeBytes w (n - w c) cs else []

theorem takeBytes_le (w : C → Nat) : ∀ (n : Nat) (l : List C), byteLen w (takeBytes w n l) ≤ n
  | _, [] => by simp [takeBytes, byteLen]
  | n, c :: cs => by
    unfold takeBytes
    by_cases h : w c ≤ n
    · rw [ite_eq_left h]
      have := takeBytes_le w (n - w c) cs
      have h2 : byteLen w (c :: takeBytes w (n - w c) cs) = w c + byteLen w (takeBytes w (n - w c) cs) := rfl
      omega
    · rw [ite_eq_right h]; simp [byteLen]

theorem byteLen_map_le (w : C → Nat) (bad : C → Bool) (dash : C) (hw : ∀ c, w dash ≤ w c) :
    ∀ l : List C, byteLen w (l.map (fun c => if bad c then dash else c)) ≤ byteLen w l
  | [] => Nat.le_refl _
  | c :: cs => by
    have ih := byteLen_map_le w bad dash hw cs
    have h1 : byteLen w ((c :: cs).map (fun c => if bad c then dash else c)) =
        w (if bad c then dash else c) + byteLen w (cs.map (fun c => if bad c then dash else c)) := rfl
    have h2 : byteLen w (c :: cs) = w c + byteLen w cs := rfl
    have h3 : w (if bad c then dash else c) ≤ w c := by
      by_cases hb : bad c = true
      · simp [hb, hw c]
      · simp [hb]
    omega

/-- `public_archive_filename`: `sanitize(head ++ ".pdf")` with `head` cut to 251 bytes. -/
def archiveName (w : C → Nat) (bad : C → Bool) (dash : C) (full tail : List C) : List C :=
  sanitize w bad dash (takeBytes w 251 full ++ tail)

/-- **A12.** The public archive file name always ends in the `.pdf` tail, has at most 255 bytes and
no forbidden character, however long the title and correspondent are and wherever a multi-byte
character falls: the cut never removes part of the extension. (`-` is the narrowest character
and allowed; the tail is 4 bytes of allowed characters.) -/
theorem archiveName_keeps_extension (w : C → Nat) (bad : C → Bool) (dash : C)
    (hdash : bad dash = false) (hw : ∀ c, w dash ≤ w c)
    (full tail : List C) (htail : byteLen w tail = 4) (hclean : ∀ c ∈ tail, bad c = false) :
    ∃ head, archiveName w bad dash full tail = head ++ tail ∧
      byteLen w (archiveName w bad dash full tail) ≤ 255 ∧
      ∀ c ∈ archiveName w bad dash full tail, bad c = false := by
  have hsafe := sanitize_safe w bad dash hdash (takeBytes w 251 full ++ tail)
  refine ⟨(takeBytes w 251 full).map (fun c => if bad c then dash else c), ?_, hsafe.1, hsafe.2⟩
  have htailmap : tail.map (fun c => if bad c then dash else c) = tail := by
    have h : tail.map (fun c => if bad c then dash else c) = tail.map id :=
      List.map_congr_left (fun c hc => by simp [hclean c hc])
    simpa using h
  unfold archiveName sanitize
  simp only [List.map_append, htailmap]
  apply popLoop_id
  rw [byteLen_append, htail]
  have h1 := byteLen_map_le w bad dash hw (takeBytes w 251 full)
  have h2 := takeBytes_le w 251 full
  omega

end Names

end PaperRustProof.Documents

#print axioms PaperRustProof.Documents.docAuth_uses_root
#print axioms PaperRustProof.Documents.docAuth_hides_trash
#print axioms PaperRustProof.Documents.history_only_for_viewers
#print axioms PaperRustProof.Documents.history_refused_for_shared_foreign
#print axioms PaperRustProof.Documents.documents_check_exact
#print axioms PaperRustProof.Documents.countAvailable_bound
#print axioms PaperRustProof.Documents.counter_formula
#print axioms PaperRustProof.Documents.counter_formula_superuser
#print axioms PaperRustProof.Documents.counter_formula_needs_no_owner_zero
#print axioms PaperRustProof.Documents.unfiltered_selects_everything
#print axioms PaperRustProof.Documents.nextAsn_free
#print axioms PaperRustProof.Documents.nextAsn_empty
#print axioms PaperRustProof.Documents.nextAsn_readonly_noninterference
#print axioms PaperRustProof.Documents.Finding.float_saturates
#print axioms PaperRustProof.Documents.Finding.double_suffix_accepted
#print axioms PaperRustProof.Documents.Finding.double_suffix_fixed
#print axioms PaperRustProof.Documents.floatNew_exact
#print axioms PaperRustProof.Documents.stripNew_suffix
#print axioms PaperRustProof.Documents.stripNew_plain
#print axioms PaperRustProof.Documents.version_in_series
#print axioms PaperRustProof.Documents.slice_in_bounds
#print axioms PaperRustProof.Documents.activeFields_sublist
#print axioms PaperRustProof.Documents.permissions_only_with_full_perms
#print axioms PaperRustProof.Documents.sanitize_safe
#print axioms PaperRustProof.Documents.archiveName_keeps_extension
