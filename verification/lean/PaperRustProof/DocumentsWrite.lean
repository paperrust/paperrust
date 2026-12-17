/-
  pl-documents-write: bulk edit, PDF operations, trash.

  Rust modelled (crates/pl-documents-write/src):
  * `perms.rs`        : `has_document_permissions`, `any_not_permitted`, `owns_all_roots`
  * `bulk_edit.rs`    : `Method::needs`, `Method::queueable`, `dedup_keep_order`, `i32s`
  * `pdf_edit.rs`     : `PdfParams::needs`, `parse_split_pages` (+ the page expansion)
  * `bulk_task.rs`    : `should_queue`
  * `selection.rs`    : `all_documents_exist` (the count check of `validate`)
  * `trash_action.rs` : the `documents` check, the restore check
  * `softdelete.rs`   : `empty_trash_rows` (selection of the rows to delete), `ids_as_int4`
  * `coalesce.rs`     : `try_merge` + `MERGE_SQL` (length guard and append)

  Modelling assumptions:
  * SQL: tables are lists of rows, queries are filters/counts. Document ids are unique (primary
    key) and lie in the `integer` range of the column.
  * `permitted : id → Bool` is the result of `pl_authz::objects::permitted_document_ids(user,
    "change_document", include_deleted = false)` (proved in the pl-authz file).
  * `parse_split_pages`: the text is already cut into groups and each bound parsed
    (`py_int_from_str`); a parse failure is the group `none`. Arithmetic is on unbounded
    integers; `checked_add` can only fail when the total would pass the limit anyway.
  * Rust `x as i32` on an `i64` is two's-complement truncation (`wrap32`).
  * Not modelled: the SQL text, the file work after the commit, locking order, audit entries.
-/

namespace PaperRustProof.DocumentsWrite

/-! ## 1. `has_document_permissions` -/

structure User where
  id : Nat
  superuser : Bool
  change : Bool
  add : Bool
  delete : Bool

/-- `OperationNeeds`. -/
structure Needs where
  ownership : Bool := false
  add : Bool := false
  delete : Bool := false
deriving DecidableEq

/-- A document row with its authorizing owner (`CASE WHEN root IS NULL THEN d.owner ELSE r.owner`). -/
structure Doc where
  id : Nat
  deleted : Bool
  authOwner : Option Nat

/-- `any_not_permitted`: a selected row (trash included) outside the permitted ids exists. -/
def anyNotPermitted (docs : List Doc) (permitted : Nat → Bool) (sel : List Nat) : Bool :=
  docs.any (fun d => decide (d.id ∈ sel) && !permitted d.id)

/-- `owns_all_roots`: no selected live row with a foreign authorizing owner. -/
def ownsAllRoots (docs : List Doc) (u : User) (sel : List Nat) : Bool :=
  !docs.any (fun d => decide (d.id ∈ sel) && !d.deleted && d.authOwner.isSome && d.authOwner != some u.id)

/-- The four steps after the superuser shortcut, on the values the queries returned. -/
def permCore (change notPermitted ownsAll own nAdd uAdd nDel uDel : Bool) : Bool :=
  let ok := change && !notPermitted
  let ok := if ok && own then ownsAll else ok
  let ok := if ok && nAdd && !uAdd then false else ok
  let ok := if ok && nDel && !uDel then false else ok
  ok

/-- `has_document_permissions`. -/
def hasDocPerms (docs : List Doc) (permitted : Nat → Bool) (u : User) (sel : List Nat) (n : Needs) : Bool :=
  if u.superuser then true
  else permCore u.change (anyNotPermitted docs permitted sel) (ownsAllRoots docs u sel) n.ownership n.add u.add
    n.delete u.delete

theorem permCore_spec : ∀ change np oa own nAdd uAdd nDel uDel : Bool,
    permCore change np oa own nAdd uAdd nDel uDel = true →
      change = true ∧ np = false ∧ (own = true → oa = true) ∧ (nAdd = true → uAdd = true) ∧
        (nDel = true → uDel = true) := by decide

/-- **W1.** A bulk or PDF operation is let through for a non-superuser only if the user has the
model permission `change_document`, every selected document row is one the user may change, and
— where the operation asks for it — every selected live document belongs (through its root) to
the user or to nobody, and the user holds `add_document` / `delete_document`. -/
theorem perms_sound (docs : List Doc) (permitted : Nat → Bool) (u : User) (sel : List Nat) (n : Needs)
    (hsu : u.superuser = false) (h : hasDocPerms docs permitted u sel n = true) :
    u.change = true ∧
    (∀ d ∈ docs, d.id ∈ sel → permitted d.id = true) ∧
    (n.ownership = true → ∀ d ∈ docs, d.id ∈ sel → d.deleted = false →
      d.authOwner = none ∨ d.authOwner = some u.id) ∧
    (n.add = true → u.add = true) ∧ (n.delete = true → u.delete = true) := by
  unfold hasDocPerms at h
  rw [hsu] at h
  obtain ⟨h1, h2, h3, h4, h5⟩ := permCore_spec _ _ _ _ _ _ _ _ (by simpa using h)
  refine ⟨h1, ?_, ?_, h4, h5⟩
  · intro d hd hsel
    have := (List.any_eq_false.mp h2) d hd
    simpa [hsel] using this
  · intro hown d hd hsel hlive
    have hoa := h3 hown
    simp only [ownsAllRoots, Bool.not_eq_true'] at hoa
    have := (List.any_eq_false.mp hoa) d hd
    cases ho : d.authOwner with
    | none => exact Or.inl rfl
    | some o =>
      right
      simp [hsel, hlive, ho] at this
      rw [this]

/-- **W1.** One foreign document in the selection refuses the whole request: there is no partial
execution for the part the user may change. -/
theorem perms_one_foreign_refuses (docs : List Doc) (permitted : Nat → Bool) (u : User) (sel : List Nat)
    (n : Needs) (hsu : u.superuser = false) (d : Doc) (hd : d ∈ docs) (hsel : d.id ∈ sel)
    (hforeign : permitted d.id = false) : hasDocPerms docs permitted u sel n = false := by
  cases h : hasDocPerms docs permitted u sel n with
  | false => rfl
  | true =>
    have := (perms_sound docs permitted u sel n hsu h).2.1 d hd hsel
    rw [hforeign] at this; cases this

/-! ## 2. What each operation asks for -/

inductive Method where
  | setCorrespondent | setDocumentType | setStoragePath | addTag | removeTag | modifyTags
  | modifyCustomFields | setPermissions | delete | reprocess | runWorkflow
deriving DecidableEq

/-- `Method::needs`. -/
def Method.needs : Method → Needs
  | .delete => { ownership := true, delete := true }
  | m => { ownership := (m = .setPermissions || m = .runWorkflow) }

/-- `Method::queueable`. -/
def Method.queueable : Method → Bool
  | .setCorrespondent | .setDocumentType | .setStoragePath | .addTag | .removeTag | .modifyTags
  | .modifyCustomFields | .setPermissions => true
  | _ => false

/-- **W2.** Deleting, changing permissions and running a workflow by hand are owner-only; deleting
also needs `delete_document`. No bulk method creates documents. -/
theorem method_needs :
    (Method.delete.needs.ownership = true ∧ Method.delete.needs.delete = true) ∧
    Method.setPermissions.needs.ownership = true ∧ Method.runWorkflow.needs.ownership = true ∧
    ∀ m : Method, m.needs.add = false ∧ (m.needs.delete = true → m = .delete) := by
  refine ⟨by decide, by decide, by decide, ?_⟩
  intro m; cases m <;> decide

/-- `PdfParams` (only the switches `needs` looks at). -/
inductive PdfParams where
  | rotate
  | deletePages
  | merge (deleteOriginals : Bool)
  | split (deleteOriginals : Bool)
  | editPdf (deleteOriginal updateDocument : Bool)
  | removePassword (deleteOriginal updateDocument : Bool)

/-- `PdfParams::needs`. -/
def PdfParams.needs : PdfParams → Needs
  | .rotate | .deletePages => { ownership := true }
  | .merge d | .split d => { ownership := d, add := true, delete := d }
  | .editPdf d u | .removePassword d u => { ownership := true, add := !u, delete := d && !u }

/-- The operation ends with the selected originals in the trash. -/
def PdfParams.removesOriginal : PdfParams → Bool
  | .merge d | .split d => d
  | .editPdf d u | .removePassword d u => d && !u
  | _ => false

/-- The operation hands new files to the consumer as new documents. -/
def PdfParams.createsDocument : PdfParams → Bool
  | .merge _ | .split _ => true
  | .editPdf _ u | .removePassword _ u => !u
  | _ => false

/-- The operation replaces the file of the selected document itself (new version). -/
def PdfParams.changesInPlace : PdfParams → Bool
  | .rotate | .deletePages => true
  | .editPdf _ u | .removePassword _ u => u
  | _ => false

/-- **W3.** For every PDF operation and every combination of its switches: whatever removes an
original needs `delete_document` and ownership, whatever creates a document needs
`add_document`, whatever replaces the file in place needs ownership. No switch combination
gets a destructive effect with fewer rights. -/
theorem pdf_needs_cover_effects (p : PdfParams) :
    (p.removesOriginal = true → p.needs.delete = true ∧ p.needs.ownership = true) ∧
    (p.createsDocument = true → p.needs.add = true) ∧
    (p.changesInPlace = true → p.needs.ownership = true) := by
  cases p <;> simp [PdfParams.removesOriginal, PdfParams.createsDocument, PdfParams.changesInPlace,
    PdfParams.needs] <;> intros <;> simp_all

/-- `should_queue`. -/
def shouldQueue (m : Method) (docCount minDocs : Nat) (hasQueue kwargsOk : Bool) : Bool :=
  hasQueue && kwargsOk && m.queueable && decide (minDocs > 0) && decide (docCount ≥ minDocs)

/-- **W4.** Only pure metadata methods move to the background, only with a queue, only from the
configured size on, and never with the switch at 0. In particular `delete`, `reprocess` and
`run_workflow` always run inside the request. -/
theorem should_queue_spec (m : Method) (docCount minDocs : Nat) (hasQueue kwargsOk : Bool)
    (h : shouldQueue m docCount minDocs hasQueue kwargsOk = true) :
    hasQueue = true ∧ kwargsOk = true ∧ m.queueable = true ∧ 0 < minDocs ∧ minDocs ≤ docCount ∧
      m ≠ .delete ∧ m ≠ .reprocess ∧ m ≠ .runWorkflow := by
  simp only [shouldQueue, Bool.and_eq_true, decide_eq_true_eq] at h
  obtain ⟨⟨⟨⟨h1, h2⟩, h3⟩, h4⟩, h5⟩ := h
  refine ⟨h1, h2, h3, h4, h5, ?_, ?_, ?_⟩ <;> intro e <;> subst e <;> simp [Method.queueable] at h3

/-! ## 3. The count checks: "all exist, none twice" -/

/-- `SELECT count(id) … WHERE id IN (ids) AND <condition>`; `avail` = ids of the rows that meet the
condition. -/
def countIn (avail ids : List Int) : Nat := (avail.filter (fun d => decide (d ∈ ids))).length

theorem filter_cons_split (l : List Int) (x : Int) (xs : List Int) :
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

theorem filter_single (avail : List Int) (hn : avail.Nodup) (x : Int) (xs : List Int) :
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

theorem countIn_le (avail : List Int) (hn : avail.Nodup) :
    ∀ ids : List Int, countIn avail ids ≤ ids.length ∧
      (countIn avail ids = ids.length ↔ (ids.Nodup ∧ ∀ i ∈ ids, i ∈ avail))
  | [] => by simp [countIn]
  | x :: xs => by
    obtain ⟨hle, hiff⟩ := countIn_le avail hn xs
    have hsplit := filter_cons_split avail x xs
    have hone := filter_single avail hn x xs
    unfold countIn at hle hiff ⊢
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

/-- **W5 (`all_documents_exist`).** The `documents` list of bulk_edit / PDF operations passes
exactly if every id is a document outside the trash and no id is named twice. So no operation
later runs over an id that is missing, in the trash, or doubled. -/
theorem selection_check_exact (live : List Int) (hn : live.Nodup) (ids : List Int) :
    countIn live ids = ids.length ↔ (ids.Nodup ∧ ∀ i ∈ ids, i ∈ live) :=
  (countIn_le live hn ids).2

/-! ## 4. Trash: which rows `restore` and `empty` may touch -/

def inInt4 (i : Int) : Bool := decide (-2147483648 ≤ i ∧ i ≤ 2147483647)

/-- `ids.iter().filter_map(|i| i32::try_from(*i).ok())` (`ids_as_int4`, `i32s`, trash handler). -/
def idsAsInt4 (ids : List Int) : List Int := ids.filter inInt4

/-- The `documents` check of `POST /api/trash/`: count of trash rows among the int4 ids, compared
with the length of the list as sent. -/
def trashCheck (trash ids : List Int) : Bool := decide (countIn trash (idsAsInt4 ids) = ids.length)

theorem countIn_int4 (trash ids : List Int) (hr : ∀ d ∈ trash, inInt4 d = true) :
    countIn trash (idsAsInt4 ids) = countIn trash ids := by
  unfold countIn idsAsInt4
  congr 1
  apply List.filter_congr
  intro d hd
  simp [List.mem_filter, hr d hd]

/-- **W6.** `POST /api/trash/` with a `documents` list is accepted exactly if every id is a
document in the trash and none is named twice. An id outside the `integer` range is dropped
before the query and therefore fails the count: it is rejected, never mapped to another id. -/
theorem trash_check_exact (trash : List Int) (hn : trash.Nodup) (hr : ∀ d ∈ trash, inInt4 d = true)
    (ids : List Int) :
    trashCheck trash ids = true ↔ (ids.Nodup ∧ ∀ i ∈ ids, i ∈ trash) := by
  unfold trashCheck
  rw [decide_eq_true_eq, countIn_int4 trash ids hr]
  exact (countIn_le trash hn ids).2

/-- The restore check: `restorable` = ids of trash rows that are roots or whose root is not in
the trash; `restored.len() != ids.len()` → 400. -/
def restoreAccepted (restorable ids : List Int) : Bool := decide (countIn restorable (idsAsInt4 ids) = ids.length)

/-- **W7.** `restore` goes ahead only if every named document can be restored on its own: none
of them is a version whose root is still in the trash. Otherwise nothing is restored (the check
comes before the first `restore_document`). -/
theorem restore_all_or_nothing (restorable : List Int) (hn : restorable.Nodup)
    (hr : ∀ d ∈ restorable, inInt4 d = true) (ids : List Int) :
    restoreAccepted restorable ids = true ↔ (ids.Nodup ∧ ∀ i ∈ ids, i ∈ restorable) := by
  unfold restoreAccepted
  rw [decide_eq_true_eq, countIn_int4 restorable ids hr]
  exact (countIn_le restorable hn ids).2

/-- Rust `x as i32` for an `i64`: keep the low 32 bits, read as signed. -/
def wrap32 (i : Int) : Int := (i + 2147483648) % 4294967296 - 2147483648

/-- `empty_trash_rows` after the fix: `IN_TRASH_SQL` bound with `ids_as_int4(doc_ids)`. -/
def emptySelected (trash ids : List Int) : List Int := trash.filter (fun d => decide (d ∈ idsAsInt4 ids))

namespace Finding

/-- `empty_trash_rows` before the fix: `doc_ids.iter().map(|i| *i as i32)`. -/
def emptySelectedOld (trash ids : List Int) : List Int := trash.filter (fun d => decide (d ∈ ids.map wrap32))

/-- **Finding DW-1.** The task `documents.tasks.empty_trash(doc_ids=[4294967301])` deleted
document 5 for good, a document nobody named: `4294967301 as i32` is `5`. (The HTTP route
checks the list first, see W6; the task entry `tasks::empty_trash_inner` passes its kwargs on
unchecked.) -/
theorem wrapping_id_deletes_other_document :
    emptySelectedOld [5] [4294967301] = [5] ∧ (5 : Int) ∉ [(4294967301 : Int)] := by decide

end Finding

/-- **W8 (fix of DW-1).** `empty` permanently deletes exactly the documents that are named and in
the trash: nothing that was not named, nothing outside the trash, and nothing named is skipped. -/
theorem empty_deletes_only_named (trash ids : List Int) (hr : ∀ d ∈ trash, inInt4 d = true) (d : Int) :
    d ∈ emptySelected trash ids ↔ (d ∈ ids ∧ d ∈ trash) := by
  simp only [emptySelected, idsAsInt4, List.mem_filter, decide_eq_true_eq]
  constructor
  · rintro ⟨h1, h2, _⟩; exact ⟨h2, h1⟩
  · rintro ⟨h1, h2⟩; exact ⟨h2, h1, hr d h2⟩

/-- **W8.** The fixed code on the input of the finding deletes nothing. -/
theorem wrapping_id_fixed : emptySelected [5] [4294967301] = [] := by decide

/-! ## 5. `parse_split_pages` -/

def maxGroups : Nat := 5000
def maxPages : Int := 50000

/-- The loop over the groups; a group is `(first, last)` or `none` (bound not parseable). -/
def splitLoop (pageCount : Int) : List (Option (Int × Int)) → List (Int × Int) → Int → Option (List (Int × Int))
  | [], acc, _ => some acc
  | none :: _, _, _ => none
  | some (f, l) :: gs, acc, total =>
    if ¬(1 ≤ f ∧ f ≤ l ∧ l ≤ pageCount) then none
    else if acc.length ≥ maxGroups ∨ total + (l - f + 1) > maxPages then none
    else splitLoop pageCount gs (acc ++ [(f, l)]) (total + (l - f + 1))

def pagesOf (rs : List (Int × Int)) : Int := (rs.map (fun r => r.2 - r.1 + 1)).foldr (· + ·) 0

theorem pagesOf_append (a b : List (Int × Int)) : pagesOf (a ++ b) = pagesOf a + pagesOf b := by
  induction a with
  | nil => simp [pagesOf]
  | cons x xs ih =>
    have h1 : pagesOf ((x :: xs) ++ b) = (x.2 - x.1 + 1) + pagesOf (xs ++ b) := rfl
    have h2 : pagesOf (x :: xs) = (x.2 - x.1 + 1) + pagesOf xs := rfl
    omega

theorem splitLoop_spec (pc : Int) : ∀ (gs : List (Option (Int × Int))) (acc : List (Int × Int)) (total : Int)
    (rs : List (Int × Int)), splitLoop pc gs acc total = some rs →
    acc.length ≤ maxGroups → total = pagesOf acc → total ≤ maxPages →
    (∀ r ∈ acc, 1 ≤ r.1 ∧ r.1 ≤ r.2 ∧ r.2 ≤ pc) →
    rs.map some = acc.map some ++ gs ∧ rs.length ≤ maxGroups ∧ pagesOf rs ≤ maxPages ∧
      (∀ r ∈ rs, 1 ≤ r.1 ∧ r.1 ≤ r.2 ∧ r.2 ≤ pc)
  | [], acc, total, rs, h, hlen, htot, hmax, hv => by
    simp only [splitLoop, Option.some.injEq] at h
    subst h
    exact ⟨by simp, hlen, by omega, hv⟩
  | none :: _, _, _, _, h, _, _, _, _ => by simp [splitLoop] at h
  | some (f, l) :: gs, acc, total, rs, h, hlen, htot, hmax, hv => by
    unfold splitLoop at h
    by_cases hb : 1 ≤ f ∧ f ≤ l ∧ l ≤ pc
    · rw [ite_eq_right (fun hn => hn hb)] at h
      by_cases hlim : acc.length ≥ maxGroups ∨ total + (l - f + 1) > maxPages
      · rw [ite_eq_left hlim] at h; simp at h
      · rw [ite_eq_right hlim] at h
        have hlen' : (acc ++ [(f, l)]).length ≤ maxGroups := by
          have : ¬ acc.length ≥ maxGroups := fun e => hlim (Or.inl e)
          simp; omega
        have htot' : total + (l - f + 1) = pagesOf (acc ++ [(f, l)]) := by
          rw [pagesOf_append, htot]; simp [pagesOf]
        have hmax' : total + (l - f + 1) ≤ maxPages := by
          have : ¬ (total + (l - f + 1) > maxPages) := fun e => hlim (Or.inr e)
          omega
        have hv' : ∀ r ∈ acc ++ [(f, l)], 1 ≤ r.1 ∧ r.1 ≤ r.2 ∧ r.2 ≤ pc := by
          intro r hr
          rcases List.mem_append.mp hr with hr | hr
          · exact hv r hr
          · simp at hr; subst hr; exact hb
        obtain ⟨h1, h2, h3, h4⟩ := splitLoop_spec pc gs (acc ++ [(f, l)]) _ rs h hlen' htot' hmax' hv'
        exact ⟨by simpa using h1, h2, h3, h4⟩
    · rw [ite_eq_left hb] at h; simp at h

/-- `parse_split_pages` on the parsed groups. -/
def parseSplit (pageCount : Int) (gs : List (Option (Int × Int))) : Option (List (Int × Int)) :=
  splitLoop pageCount gs [] 0

/-- **W9 (PR-223).** If `split` accepts a `pages` text, the ranges are exactly the groups the
client wrote, in order (none dropped, none merged); every range lies inside the document
(`1 ≤ first ≤ last ≤ page_count`); there are at most 5000 groups and at most 50000 pages in
total. One bad group rejects the whole request. -/
theorem split_pages_spec (pc : Int) (gs : List (Option (Int × Int))) (rs : List (Int × Int))
    (h : parseSplit pc gs = some rs) :
    rs.map some = gs ∧ rs.length ≤ 5000 ∧ pagesOf rs ≤ 50000 ∧
      ∀ r ∈ rs, 1 ≤ r.1 ∧ r.1 ≤ r.2 ∧ r.2 ≤ pc := by
  have := splitLoop_spec pc gs [] 0 rs h (by simp) rfl (by decide) (by simp)
  simpa [maxGroups, maxPages] using this

/-- `(first..=last).collect()`. -/
def expand (r : Int × Int) : List Int := (List.range (r.2 - r.1 + 1).toNat).map (fun (k : Nat) => r.1 + Int.ofNat k)

/-- **W9.** The page list built for an accepted range has `last − first + 1` entries, all of them
pages of the document; so the memory used for all lists together is bounded by the 50000 of W9. -/
theorem expand_spec (pc : Int) (r : Int × Int) (hv : 1 ≤ r.1 ∧ r.1 ≤ r.2 ∧ r.2 ≤ pc) :
    ((expand r).length : Int) = r.2 - r.1 + 1 ∧ ∀ p ∈ expand r, 1 ≤ p ∧ p ≤ pc := by
  refine ⟨by simp [expand]; omega, ?_⟩
  intro p hp
  simp only [expand, List.mem_map, List.mem_range] at hp
  obtain ⟨k, hk, rfl⟩ := hp
  simp only [Int.ofNat_eq_natCast]
  omega

/-! ## 6. `dedup_keep_order` -/

/-- `ids.into_iter().filter(|id| seen.insert(*id))` with the set `seen` as a list. -/
def dedup : List Int → List Int → List Int
  | _, [] => []
  | seen, x :: xs => if x ∈ seen then dedup seen xs else x :: dedup (x :: seen) xs

theorem dedup_mem : ∀ (l seen : List Int) (x : Int), x ∈ dedup seen l ↔ (x ∈ l ∧ x ∉ seen)
  | [], _, _ => by simp [dedup]
  | y :: ys, seen, x => by
    unfold dedup
    by_cases hy : y ∈ seen
    · rw [ite_eq_left hy, dedup_mem ys seen x]
      constructor
      · rintro ⟨h1, h2⟩; exact ⟨List.mem_cons_of_mem _ h1, h2⟩
      · rintro ⟨h1, h2⟩
        rcases List.mem_cons.mp h1 with rfl | h1
        · exact absurd hy h2
        · exact ⟨h1, h2⟩
    · rw [ite_eq_right hy, List.mem_cons, dedup_mem ys (y :: seen) x]
      by_cases hxy : x = y
      · subst hxy; simp [hy]
      · simp [hxy]

theorem dedup_nodup : ∀ (l seen : List Int), (dedup seen l).Nodup
  | [], _ => by simp [dedup]
  | y :: ys, seen => by
    unfold dedup
    by_cases hy : y ∈ seen
    · rw [ite_eq_left hy]; exact dedup_nodup ys seen
    · rw [ite_eq_right hy]
      refine List.nodup_cons.mpr ⟨?_, dedup_nodup ys (y :: seen)⟩
      intro hm
      exact ((dedup_mem ys (y :: seen) y).mp hm).2 (by simp)

/-- **W10.** The id list handed to the follow-up work (reprocess sources, delete with versions)
names every id of the input exactly once: nothing is lost and no document is processed twice. -/
theorem dedup_spec (l : List Int) : (dedup [] l).Nodup ∧ ∀ x, x ∈ dedup [] l ↔ x ∈ l := by
  refine ⟨dedup_nodup l [], ?_⟩
  intro x
  rw [dedup_mem]; simp

/-! ## 7. Coalescing into a waiting `bulk_update_documents` task -/

def maxIds : Nat := 20000

/-- `try_merge` + `MERGE_SQL`: `waiting` = the id list of the newest matching queued task, if any.
`some merged` = the task's new list, `none` = enqueue a new task. -/
def tryMerge (waiting : Option (List Int)) (ids : List Int) : Option (List Int) :=
  if ids = [] ∨ ids.length > maxIds then none
  else match waiting with
    | none => none
    | some old => if old.length + ids.length ≤ maxIds then some (old ++ ids) else none

/-- **W11.** When ids are folded into a waiting task, that task afterwards names every id it named
before and every new id (none lost), in order, and never more than 20000. Otherwise the caller
enqueues a task of its own, so the ids are never dropped. -/
theorem merge_keeps_all_ids (waiting : Option (List Int)) (ids merged : List Int)
    (h : tryMerge waiting ids = some merged) :
    ∃ old, waiting = some old ∧ merged = old ++ ids ∧ merged.length ≤ 20000 ∧ ids ≠ [] := by
  unfold tryMerge at h
  by_cases hc : ids = [] ∨ ids.length > maxIds
  · rw [ite_eq_left hc] at h; simp at h
  · rw [ite_eq_right hc] at h
    cases waiting with
    | none => simp at h
    | some old =>
      by_cases hl : old.length + ids.length ≤ maxIds
      · simp only [ite_eq_left hl, Option.some.injEq] at h
        subst h
        exact ⟨old, rfl, rfl, by simpa [maxIds] using hl, fun e => hc (Or.inl e)⟩
      · simp [ite_eq_right hl] at h

end PaperRustProof.DocumentsWrite

#print axioms PaperRustProof.DocumentsWrite.perms_sound
#print axioms PaperRustProof.DocumentsWrite.perms_one_foreign_refuses
#print axioms PaperRustProof.DocumentsWrite.method_needs
#print axioms PaperRustProof.DocumentsWrite.pdf_needs_cover_effects
#print axioms PaperRustProof.DocumentsWrite.should_queue_spec
#print axioms PaperRustProof.DocumentsWrite.selection_check_exact
#print axioms PaperRustProof.DocumentsWrite.trash_check_exact
#print axioms PaperRustProof.DocumentsWrite.restore_all_or_nothing
#print axioms PaperRustProof.DocumentsWrite.Finding.wrapping_id_deletes_other_document
#print axioms PaperRustProof.DocumentsWrite.empty_deletes_only_named
#print axioms PaperRustProof.DocumentsWrite.wrapping_id_fixed
#print axioms PaperRustProof.DocumentsWrite.split_pages_spec
#print axioms PaperRustProof.DocumentsWrite.expand_spec
#print axioms PaperRustProof.DocumentsWrite.dedup_spec
#print axioms PaperRustProof.DocumentsWrite.merge_keeps_all_ids
