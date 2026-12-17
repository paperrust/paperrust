/-
  pl-consumer: the sequential rules of document ingestion.

  The locking between two concurrent consume tasks (ASN, checksum, tag) is covered by the TLA+
  model in `verification/parallel-ingest` and is NOT repeated here. This file is about one task.

  Rust modelled (crates/pl-consumer/src):
  * `consumer.rs` : `consume_file_inner` (plugin list and loop), `able_to_run`, `preflight`
                    (duplicate decision), `reject_duplicate`, `asn_check`, `asn_out_of_range`,
                    `barcode` (separator map, ASN from a barcode), `workflow_trigger`,
                    `run_consumer` (cleanup after a failed store), `remove_unreferenced`,
                    `consumed_original_action`
  * `data.rs`     : `merge_set`, `DocumentMetadataOverrides::update`
  * `db.rs`       : `find_asn` (range shortcut), the `as i32` binding of the ASN in
                    `insert_document` / `update_document_fields`

  Modelling assumptions:
  * One task, a fixed database state during the plugin loop (`taken` = ASNs in use, trash
    included). What a concurrent task may change in between is the subject of the TLA+ model.
  * A plugin either continues with a new state or ends the task (error, `Stopped`, `Duplicate`);
    which of the two is given by the environment `Env` for the plugins whose inner work is not
    modelled (file checks, collation, barcode detection, workflow matching). The barcode plugin
    may deliver any integer as ASN.
  * Rust `x as i32` on an `i64` is two's-complement truncation (`wrap32`).
  * `std::fs::remove_file` on a file this task wrote succeeds (the code ignores its error).
  * Checksums are compared after case folding; `FileStamp` is a pair (size, mtime).
  * Not modelled: parsing/OCR, the SQL of the store transaction, file name templates, date
    parsing (pl-core / pl-ocr), the pre/post consume scripts.
-/

namespace PaperRustProof.Consumer

/-! ## 1. ASN range -/

/-- `ASN_MAX` (upstream's validator bound, 2^32 − 1). -/
def asnMax : Int := 4294967295
/-- `ASN_MAX_STORABLE` (`i32::MAX`, the bound of the column). -/
def asnMaxStorable : Int := 2147483647

/-- Rust `x as i32` for an `i64`. -/
def wrap32 (i : Int) : Int := (i + 2147483648) % 4294967296 - 2147483648

/-- `asn_out_of_range` (after the fix): `some upper` = refused, with the bound named in the log. -/
def asnOutOfRange (asn : Int) : Option Int :=
  if ¬(0 ≤ asn ∧ asn ≤ asnMax) then some asnMax
  else if asn > asnMaxStorable then some asnMaxStorable
  else none

namespace Finding

/-- The range test of `asn_check` before the fix: `!(ASN_MIN..=ASN_MAX).contains(&asn)`. -/
def rangeOkOld (asn : Int) : Bool := decide (0 ≤ asn ∧ asn ≤ asnMax)

/-- `db::find_asn`: an ASN outside `integer` "cannot exist" and is reported free without a query. -/
def findAsn (taken : List Int) (asn : Int) : Bool :=
  if -2147483648 ≤ asn ∧ asn ≤ 2147483647 then decide (asn ∈ taken) else false

/-- **Finding C-1.** ASN 3000000000 (from the upload form or an ASN barcode) passed the range
check, was reported as free, and was then written as `asn as i32` = −1294967296: a different,
negative number that the column's CHECK refuses. The task failed only at the very end, after
parsing and OCR, with a database error instead of "ASN out of range". -/
theorem asn_above_int4_reaches_the_store :
    rangeOkOld 3000000000 = true ∧ findAsn [] 3000000000 = false ∧
      wrap32 3000000000 = -1294967296 ∧ wrap32 3000000000 ≠ 3000000000 := by decide

end Finding

/-- **C1 (fix of C-1).** `asn_check` lets an ASN through exactly if it lies in `[0, 2^31 − 1]`, and
for such an ASN the narrowing cast of the write is exact: the number stored is the number
checked. -/
theorem asn_range_exact (asn : Int) :
    asnOutOfRange asn = none ↔ (0 ≤ asn ∧ asn ≤ 2147483647) := by
  unfold asnOutOfRange asnMax asnMaxStorable
  by_cases h1 : 0 ≤ asn ∧ asn ≤ 4294967295
  · by_cases h2 : asn > 2147483647
    · simp [h1, h2] <;> omega
    · simp [h1, h2] <;> omega
  · simp [h1] <;> omega

theorem wrap32_exact (asn : Int) (h : 0 ≤ asn ∧ asn ≤ 2147483647) : wrap32 asn = asn := by
  unfold wrap32; omega

/-- The input of the finding is refused by the fixed check. -/
theorem finding_input_refused : asnOutOfRange 3000000000 = some asnMaxStorable := by decide

/-! ## 2. The plugin loop -/

inductive Plugin where
  | preflight | asnCheck | collate | barcode | workflowTrigger | consumer
deriving DecidableEq

/-- The plugin list of a new document. -/
def newDocument : List Plugin :=
  [.preflight, .asnCheck, .collate, .barcode, .asnCheck, .workflowTrigger, .consumer]

/-- The plugin list of a new version of an existing document. -/
def newVersion : List Plugin := [.preflight, .consumer]

/-- What the unmodelled parts of the plugins decide. -/
structure Env where
  preflightOk : Bool
  collateOk : Bool
  barcodeOk : Bool
  workflowOk : Bool
  ableCollate : Bool
  ableBarcode : Bool
  /-- ASN read from a barcode (any integer `digits.parse::<i64>()` can give) -/
  barcodeAsn : Option Int
  skipAsnIfExists : Bool
  /-- ASNs in use (trash included), as `find_asn` sees them -/
  taken : List Int

structure St where
  /-- `st.metadata.asn` -/
  asn : Option Int
  /-- the consumer plugin ran and stored a document -/
  stored : Bool
  /-- the ASN written by `apply_overrides` -/
  storedAsn : Option Int

/-- `asn_check`. -/
def asnCheck (taken : List Int) (s : St) : Option St :=
  match s.asn with
  | none => some s
  | some a => if (asnOutOfRange a).isSome then none else if a ∈ taken then none else some s

/-- One plugin: `none` = the task ends here (error, `Stopped` or `Duplicate`). -/
def step (e : Env) : Plugin → St → Option St
  | .preflight, s => if e.preflightOk then some s else none
  | .asnCheck, s => asnCheck e.taken s
  | .collate, s => if e.collateOk then some s else none
  | .barcode, s =>
    if e.barcodeOk then
      match e.barcodeAsn with
      | none => some s
      | some a => if e.skipAsnIfExists && decide (a ∈ e.taken) then some s else some { s with asn := some a }
    else none
  -- `st.metadata.update(&r.overrides)`: `update` has no line for `asn` (see section 5)
  | .workflowTrigger, s => if e.workflowOk then some s else none
  | .consumer, s => some { s with stored := true, storedAsn := s.asn }

/-- `able_to_run`. -/
def able (e : Env) : Plugin → Bool
  | .collate => e.ableCollate
  | .barcode => e.ableBarcode
  | _ => true

/-- The `for p in plugins` loop of `consume_file_inner`. -/
def runPlugins (e : Env) : List Plugin → St → Option St
  | [], s => some s
  | p :: ps, s =>
    if able e p then
      match step e p s with
      | none => none
      | some s' => runPlugins e ps s'
    else runPlugins e ps s

theorem run_cons_able (e : Env) (p : Plugin) (ps : List Plugin) (s r : St) (ha : able e p = true)
    (h : runPlugins e (p :: ps) s = some r) : ∃ s', step e p s = some s' ∧ runPlugins e ps s' = some r := by
  unfold runPlugins at h
  rw [ha] at h
  cases hs : step e p s with
  | none => simp [hs] at h
  | some s' => exact ⟨s', rfl, by simpa [hs] using h⟩

theorem run_cons_any (e : Env) (p : Plugin) (ps : List Plugin) (s r : St)
    (h : runPlugins e (p :: ps) s = some r) : ∃ s', runPlugins e ps s' = some r := by
  cases ha : able e p with
  | true =>
    obtain ⟨s', _, h'⟩ := run_cons_able e p ps s r ha h
    exact ⟨s', h'⟩
  | false =>
    unfold runPlugins at h
    rw [ha] at h
    exact ⟨s, by simpa using h⟩

theorem asnCheck_some (taken : List Int) (s s' : St) (h : asnCheck taken s = some s') :
    s' = s ∧ ∀ a, s.asn = some a → 0 ≤ a ∧ a ≤ 2147483647 ∧ a ∉ taken := by
  unfold asnCheck at h
  cases ha : s.asn with
  | none =>
    simp only [ha, Option.some.injEq] at h
    exact ⟨h.symm, by intro a h'; cases h'⟩
  | some a =>
    simp only [ha] at h
    by_cases h1 : (asnOutOfRange a).isSome = true
    · rw [ite_eq_left h1] at h; cases h
    · rw [ite_eq_right h1] at h
      by_cases h2 : a ∈ taken
      · rw [ite_eq_left h2] at h; cases h
      · rw [ite_eq_right h2] at h
        simp only [Option.some.injEq] at h
        refine ⟨h.symm, ?_⟩
        intro b hb
        simp only [Option.some.injEq] at hb
        subst hb
        have hnone : asnOutOfRange a = none := by
          cases hx : asnOutOfRange a with
          | none => rfl
          | some _ => simp [hx] at h1
        have := (asn_range_exact a).mp hnone
        exact ⟨this.1, this.2, h2⟩

/-- **C2.** For a new document: a document is stored only if every plugin before the consumer
went through (preflight and the workflow trigger in particular), and the ASN written with it is
the one the second `asn_check` saw: it lies in `[0, 2^31 − 1]`, is not in use, and the cast of
the write does not change it. This holds whatever ASN came with the upload and whatever a
barcode delivered, with or without `skip_asn_if_exists`: nothing after the last check changes
the ASN. -/
theorem stored_asn_was_checked (e : Env) (asn0 : Option Int) (s : St)
    (h : runPlugins e newDocument ⟨asn0, false, none⟩ = some s) :
    s.stored = true ∧ e.preflightOk = true ∧ e.workflowOk = true ∧
      ∀ a, s.storedAsn = some a → 0 ≤ a ∧ a ≤ 2147483647 ∧ a ∉ e.taken ∧ wrap32 a = a := by
  unfold newDocument at h
  obtain ⟨s1, hpre, h⟩ := run_cons_able e _ _ _ _ rfl h
  obtain ⟨s2, _, h⟩ := run_cons_able e _ _ _ _ rfl h
  obtain ⟨s3, h⟩ := run_cons_any e _ _ _ _ h
  obtain ⟨s4, h⟩ := run_cons_any e _ _ _ _ h
  obtain ⟨s5, hchk, h⟩ := run_cons_able e _ _ _ _ rfl h
  obtain ⟨s6, hwf, h⟩ := run_cons_able e _ _ _ _ rfl h
  obtain ⟨s7, hcons, h⟩ := run_cons_able e _ _ _ _ rfl h
  simp only [runPlugins, Option.some.injEq] at h
  subst h
  obtain ⟨h54, hvalid⟩ := asnCheck_some e.taken s4 s5 hchk
  subst h54
  have hpreOk : e.preflightOk = true := by
    cases hp : e.preflightOk with
    | true => rfl
    | false => simp [step, hp] at hpre
  have hwfOk : e.workflowOk = true ∧ s6 = s5 := by
    cases hp : e.workflowOk with
    | true => simpa [step, hp] using hwf.symm
    | false => simp [step, hp] at hwf
  obtain ⟨hw, h65⟩ := hwfOk
  subst h65
  simp only [step, Option.some.injEq] at hcons
  subst hcons
  refine ⟨rfl, hpreOk, hw, ?_⟩
  intro a ha
  obtain ⟨h1, h2, h3⟩ := hvalid a ha
  exact ⟨h1, h2, h3, wrap32_exact a ⟨h1, h2⟩⟩

/-- **C3.** Nothing is stored when the preflight fails (file missing, not a regular file, rejected
duplicate, directories): for a new document and for a new version alike, the consumer plugin is
never reached. -/
theorem no_document_without_preflight (e : Env) (s0 : St) (hp : e.preflightOk = false) :
    runPlugins e newDocument s0 = none ∧ runPlugins e newVersion s0 = none := by
  constructor <;> simp [runPlugins, newDocument, newVersion, able, step, hp]

/-- **C3.** The same for an ASN that is out of range or in use at the first check: the task ends
before collation, barcode detection and parsing. -/
theorem no_document_with_bad_asn (e : Env) (a : Int) (hp : e.preflightOk = true)
    (hbad : ¬(0 ≤ a ∧ a ≤ 2147483647) ∨ a ∈ e.taken) :
    runPlugins e newDocument ⟨some a, false, none⟩ = none := by
  have hchk : asnCheck e.taken ⟨some a, false, none⟩ = none := by
    unfold asnCheck
    simp only
    by_cases h1 : (asnOutOfRange a).isSome = true
    · rw [ite_eq_left h1]
    · rw [ite_eq_right h1]
      have hnone : asnOutOfRange a = none := by
        cases hx : asnOutOfRange a with
        | none => rfl
        | some _ => simp [hx] at h1
      have hr := (asn_range_exact a).mp hnone
      rcases hbad with hb | hb
      · exact absurd hr hb
      · rw [ite_eq_left hb]
  simp [runPlugins, newDocument, able, step, hp, hchk]

/-! ## 3. Duplicate decision of the preflight -/

structure Dup where
  id : Nat
  inTrash : Bool

inductive DupDecision where
  /-- go on (possibly with the warning "Consuming duplicate") -/
  | consume
  /-- `reject_duplicate`: the input file is deleted, the task reports the duplicate -/
  | reject (duplicateOf : Nat) (inTrash : Bool)
deriving DecidableEq

/-- The `if !dups.is_empty()` block of `preflight` with `reject_duplicate`. -/
def duplicateDecision (dups : List Dup) (deleteDuplicates : Bool) : DupDecision :=
  match dups with
  | [] => .consume
  | first :: _ => if deleteDuplicates then .reject first.id (dups.any (·.inTrash)) else .consume

/-- **C4.** The input file is deleted as a duplicate only if a document with the same content
exists AND `CONSUMER_DELETE_DUPLICATES` is on. The task then names the first such document, and
says "in the trash" exactly if one of them is in the trash. With the switch off the file is
always consumed. -/
theorem duplicate_decision_spec (dups : List Dup) (del : Bool) :
    (del = false → duplicateDecision dups del = .consume) ∧
    (dups = [] → duplicateDecision dups del = .consume) ∧
    ∀ i t, duplicateDecision dups del = .reject i t →
      del = true ∧ (∃ first rest, dups = first :: rest ∧ i = first.id) ∧
        (t = true ↔ ∃ d ∈ dups, d.inTrash = true) := by
  refine ⟨?_, ?_, ?_⟩
  · intro h; subst h; cases dups <;> simp [duplicateDecision]
  · intro h; subst h; rfl
  · intro i t h
    cases dups with
    | nil => simp [duplicateDecision] at h
    | cons first rest =>
      cases del with
      | false => simp [duplicateDecision] at h
      | true =>
        simp only [duplicateDecision, ite_true, DupDecision.reject.injEq] at h
        obtain ⟨h1, h2⟩ := h
        refine ⟨rfl, ⟨first, rest, rfl, h1.symm⟩, ?_⟩
        rw [← h2, List.any_eq_true]

/-! ## 4. Barcode separators -/

/-- A detected barcode: zero-based page and what its value matches. -/
structure Code where
  page : Nat
  isSeparator : Bool
  isAsn : Bool
  isTag : Bool

structure BarcodeCfg where
  enabled : Bool
  retain : Bool
  enableAsn : Bool
  tagSplit : Bool
  enableTag : Bool

/-- The `separators.insert(page, retain)` calls of `barcode`, in order (a later insert for the
same page replaces the earlier one). -/
def separatorInserts (b : BarcodeCfg) (codes : List Code) : List (Nat × Bool) :=
  if b.enabled then
    (codes.filter (fun c => c.isSeparator && (!b.retain || decide (c.page > 0)))).map (fun c => (c.page, b.retain))
      ++ (if b.enableAsn then (codes.filter (fun c => c.isAsn && c.page != 0)).map (fun c => (c.page, true)) else [])
      ++ (if b.tagSplit && b.enableTag then (codes.filter (fun c => c.isTag && c.page != 0)).map (fun c => (c.page, true))
          else [])
  else []

/-- **C5.** Every split point is a page on which a barcode was really found, and the first page is
never a split point that keeps its page: a split cannot produce an empty first document. With
barcodes switched off nothing is split. -/
theorem separators_spec (b : BarcodeCfg) (codes : List Code) :
    (b.enabled = false → separatorInserts b codes = []) ∧
    ∀ p r, (p, r) ∈ separatorInserts b codes → (∃ c ∈ codes, c.page = p) ∧ ¬(p = 0 ∧ r = true) := by
  refine ⟨by intro h; simp [separatorInserts, h], ?_⟩
  intro p r h
  unfold separatorInserts at h
  cases hb : b.enabled with
  | false => simp [hb] at h
  | true =>
    simp only [hb, ite_true, List.mem_append] at h
    rcases h with (h | h) | h
    · simp only [List.mem_map, List.mem_filter, Prod.mk.injEq] at h
      obtain ⟨c, ⟨hc, hcond⟩, rfl, rfl⟩ := h
      refine ⟨⟨c, hc, rfl⟩, ?_⟩
      rintro ⟨h0, hr⟩
      simp [h0, hr] at hcond
    · cases ha : b.enableAsn with
      | false => simp [ha] at h
      | true =>
        simp only [ha, ite_true, List.mem_map, List.mem_filter, Prod.mk.injEq] at h
        obtain ⟨c, ⟨hc, hcond⟩, rfl, rfl⟩ := h
        refine ⟨⟨c, hc, rfl⟩, ?_⟩
        rintro ⟨h0, _⟩
        simp [h0] at hcond
    · cases ht : (b.tagSplit && b.enableTag) with
      | false => simp [ht] at h
      | true =>
        simp only [ht, ite_true, List.mem_map, List.mem_filter, Prod.mk.injEq] at h
        obtain ⟨c, ⟨hc, hcond⟩, rfl, rfl⟩ := h
        refine ⟨⟨c, hc, rfl⟩, ?_⟩
        rintro ⟨h0, _⟩
        simp [h0] at hcond

/-! ## 5. Overrides: `merge_set` and `update` -/

/-- Insert into a strictly ascending list (what `sort_unstable` + `dedup` amount to). -/
def ins (x : Int) : List Int → List Int
  | [] => [x]
  | y :: ys => if x < y then x :: y :: ys else if x = y then y :: ys else y :: ins x ys

/-- `d.sort_unstable(); d.dedup();` -/
def norm (l : List Int) : List Int := l.foldr ins []

theorem mem_ins (a x : Int) : ∀ l : List Int, a ∈ ins x l ↔ a = x ∨ a ∈ l
  | [] => by simp [ins]
  | y :: ys => by
    unfold ins
    by_cases h1 : x < y
    · rw [ite_eq_left h1]; simp
    · rw [ite_eq_right h1]
      by_cases h2 : x = y
      · rw [ite_eq_left h2]; subst h2; simp
      · rw [ite_eq_right h2, List.mem_cons, mem_ins a x ys, List.mem_cons]
        constructor
        · rintro (h | h | h)
          · exact Or.inr (Or.inl h)
          · exact Or.inl h
          · exact Or.inr (Or.inr h)
        · rintro (h | h | h)
          · exact Or.inr (Or.inl h)
          · exact Or.inl h
          · exact Or.inr (Or.inr h)

theorem sorted_ins (x : Int) : ∀ l : List Int, l.Pairwise (· < ·) → (ins x l).Pairwise (· < ·)
  | [], _ => by simp [ins]
  | y :: ys, hp => by
    have hy := List.pairwise_cons.mp hp
    unfold ins
    by_cases h1 : x < y
    · rw [ite_eq_left h1]
      refine List.pairwise_cons.mpr ⟨?_, hp⟩
      intro a ha
      rcases List.mem_cons.mp ha with ha | ha
      · omega
      · have := hy.1 a ha; omega
    · rw [ite_eq_right h1]
      by_cases h2 : x = y
      · rw [ite_eq_left h2]; exact hp
      · rw [ite_eq_right h2]
        refine List.pairwise_cons.mpr ⟨?_, sorted_ins x ys hy.2⟩
        intro a ha
        rcases (mem_ins a x ys).mp ha with ha | ha
        · omega
        · exact hy.1 a ha

theorem mem_norm (a : Int) : ∀ l : List Int, a ∈ norm l ↔ a ∈ l
  | [] => by simp [norm]
  | x :: xs => by
    have ih := mem_norm a xs
    unfold norm at ih ⊢
    rw [List.foldr_cons, mem_ins, ih, List.mem_cons]

theorem sorted_norm : ∀ l : List Int, (norm l).Pairwise (· < ·)
  | [] => by simp [norm]
  | x :: xs => by
    have ih := sorted_norm xs
    unfold norm at ih ⊢
    rw [List.foldr_cons]
    exact sorted_ins x _ ih

/-- `merge_set`. -/
def mergeSet : Option (List Int) → Option (List Int) → Option (List Int)
  | none, o => o
  | some d, some o => some (norm (d ++ o))
  | some d, none => some d

/-- **C6.** Tags, view/change users and groups from a later source (workflow) are added to the
ones already set: nothing set before is removed, nothing else appears, and the merged list holds
each id once. A side without a value changes nothing. -/
theorem merge_set_spec (d o : List Int) :
    mergeSet none (some o) = some o ∧ mergeSet (some d) none = some d ∧
    ∃ r, mergeSet (some d) (some o) = some r ∧ r.Pairwise (· < ·) ∧ ∀ x, x ∈ r ↔ (x ∈ d ∨ x ∈ o) := by
  refine ⟨rfl, rfl, norm (d ++ o), rfl, sorted_norm _, ?_⟩
  intro x
  rw [mem_norm, List.mem_append]

/-- The fields of `DocumentMetadataOverrides` whose merge rule is modelled (the others follow one
of these four rules). -/
structure Overrides where
  title : Option Nat
  ownerId : Option Int
  asn : Option Int
  skipAsnIfExists : Bool
  tagIds : Option (List Int)

/-- `DocumentMetadataOverrides::update`. -/
def Overrides.update (a b : Overrides) : Overrides :=
  { title := if b.title.isSome then b.title else a.title
    ownerId := if b.ownerId.isSome then b.ownerId else a.ownerId
    asn := a.asn
    skipAsnIfExists := if b.skipAsnIfExists then true else a.skipAsnIfExists
    tagIds := mergeSet a.tagIds b.tagIds }

/-- **C7.** Applying workflow overrides never changes the ASN (this is what makes the second
`asn_check` the last word, see C2), never clears a value that was set (a missing value on the
workflow side keeps the old one), and never switches `skip_asn_if_exists` off. -/
theorem update_spec (a b : Overrides) :
    (a.update b).asn = a.asn ∧
    (b.title = none → (a.update b).title = a.title) ∧ (b.title.isSome = true → (a.update b).title = b.title) ∧
    (b.ownerId = none → (a.update b).ownerId = a.ownerId) ∧
    (a.skipAsnIfExists = true → (a.update b).skipAsnIfExists = true) := by
  refine ⟨rfl, ?_, ?_, ?_, ?_⟩
  · intro h; simp [Overrides.update, h]
  · intro h; simp [Overrides.update, h]
  · intro h; simp [Overrides.update, h]
  · intro h; simp [Overrides.update, h]

/-! ## 6. No half-stored document: the files of a failed store -/

inductive StoreFail where
  /-- `StoreFail::Error`; the flag is `is_db_unavailable_text(e)` -/
  | error (dbUnavailable : Bool)
  | duplicate
  | asnExists

/-- The `Err(f)` arm after the store loop of `run_consumer`. Returns (files left on disk, files
noted for the next delivery). `noteOk` = `write_pending_files` succeeded. -/
def afterFailedStore {F : Type} (f : StoreFail) (hasTaskId noteOk : Bool) (written : List F) : List F × List F :=
  let ambiguous := (match f with | .error true => true | _ => false) && hasTaskId
  if ambiguous then (written, if noteOk then written else []) else ([], [])

/-- **C8.** After a store that failed, no file of the attempt is left behind unaccounted: either
every written file is removed (rolled-back transaction: plain error, duplicate found while
storing, ASN taken while storing, or no task to come back), or — only when the connection broke
so that it is open whether the COMMIT happened — the files stay and each one is noted for the
next delivery of the task, which removes it unless a stored document refers to it (C9). -/
theorem failed_store_leaves_no_stray_file {F : Type} (f : StoreFail) (hasTaskId : Bool) (written : List F) :
    (∀ g ∈ (afterFailedStore f hasTaskId true written).1, g ∈ (afterFailedStore f hasTaskId true written).2) ∧
    (f = .duplicate ∨ f = .asnExists ∨ f = .error false ∨ hasTaskId = false →
      ∀ noteOk, afterFailedStore f hasTaskId noteOk written = ([], [])) := by
  constructor
  · cases f with
    | error b => cases b <;> cases hasTaskId <;> simp [afterFailedStore]
    | duplicate => simp [afterFailedStore]
    | asnExists => simp [afterFailedStore]
  · intro h noteOk
    rcases h with h | h | h | h <;> subst h <;> first
      | rfl
      | (cases f with
         | error b => cases b <;> rfl
         | duplicate => rfl
         | asnExists => rfl)

inductive PendingCheck where
  | referenced | unreferenced | unknown
deriving DecidableEq

inductive RemoveResult where
  | ok | notFound | failed
deriving DecidableEq

/-- `remove_unreferenced`, the files it deletes. -/
def unrefDeleted {F : Type} : List (F × PendingCheck × RemoveResult) → List F
  | [] => []
  | (f, .unreferenced, .ok) :: es => f :: unrefDeleted es
  | _ :: es => unrefDeleted es

/-- `remove_unreferenced`, the entries that stay in the note. -/
def unrefRemaining {F : Type} : List (F × PendingCheck × RemoveResult) → List F
  | [] => []
  | (f, .unknown, _) :: es => f :: unrefRemaining es
  | (f, .unreferenced, .failed) :: es => f :: unrefRemaining es
  | _ :: es => unrefRemaining es

/-- **C9.** When a redelivered task settles the noted files of its earlier attempt: a file a stored
document refers to is never deleted; a file whose check failed is never deleted and stays noted;
a file that could not be removed stays noted. So neither a document loses its file nor a stray
file drops out of the note. -/
theorem pending_files_settled {F : Type} : ∀ (es : List (F × PendingCheck × RemoveResult)),
    (∀ f, f ∈ unrefDeleted es → (f, PendingCheck.unreferenced, RemoveResult.ok) ∈ es) ∧
    (∀ f c r, (f, c, r) ∈ es → c = .unknown ∨ (c = .unreferenced ∧ r = .failed) → f ∈ unrefRemaining es)
  | [] => by simp [unrefDeleted]
  | (g, c, r) :: es => by
    obtain ⟨ih1, ih2⟩ := pending_files_settled es
    constructor
    · intro f hf
      cases c <;> cases r <;> simp only [unrefDeleted, List.mem_cons] at hf <;>
        first
        | exact List.mem_cons_of_mem _ (ih1 f hf)
        | (rcases hf with hf | hf
           · subst hf; simp
           · exact List.mem_cons_of_mem _ (ih1 f hf))
    · intro f c' r' hmem hcond
      rcases List.mem_cons.mp hmem with heq | hmem'
      · simp only [Prod.mk.injEq] at heq
        obtain ⟨rfl, rfl, rfl⟩ := heq
        rcases hcond with hc | ⟨hc, hr⟩
        · subst hc; simp [unrefRemaining]
        · subst hc; subst hr; simp [unrefRemaining]
      · have := ih2 f c' r' hmem' hcond
        cases c <;> cases r <;> simp [unrefRemaining, this]

/-! ## 7. `consumed_original_action`: when the input file is deleted -/

/-- `std::fs::symlink_metadata(path)`. -/
inductive Meta where
  | notFound
  | error
  | found (isRegularFile : Bool) (len mtime : Nat)

/-- `compute_checksum(path)`. -/
inductive Sum where
  | ok (c : Nat)
  | notFound
  | error

inductive OriginalAction where
  | delete | keep | missing
deriving DecidableEq

/-- `consumed_original_action`. -/
def consumedOriginalAction (m : Meta) (stamp : Option (Nat × Nat)) (checksum : Option Nat) (cur : Sum) :
    OriginalAction :=
  match m with
  | .notFound => .missing
  | .error => .keep
  | .found isFile len mtime =>
    if !isFile then .keep
    else if (match stamp with
        | some (l, t) => l != len || t != mtime
        | none => false) then .keep
    else
      match checksum with
      | none => if stamp.isSome then .delete else .keep
      | some sum =>
        match cur with
        | .ok c => if c = sum then .delete else .keep
        | .notFound => .missing
        | .error => .keep

/-- **C10 (PR-208, PR-014).** After the document is stored, the input path is deleted only if it
still is the consumed file: a regular file (a link is never followed), with the size and time
noted when the working copy was made, and with the bytes of the preflight checksum; and at
least one of the two identities must be known. A file a scanner put at the same path meanwhile
stays. -/
theorem original_deleted_only_if_unchanged (m : Meta) (stamp : Option (Nat × Nat)) (checksum : Option Nat)
    (cur : Sum) (h : consumedOriginalAction m stamp checksum cur = .delete) :
    ∃ len mtime, m = .found true len mtime ∧
      (∀ l t, stamp = some (l, t) → l = len ∧ t = mtime) ∧
      (∀ sum, checksum = some sum → cur = .ok sum) ∧
      (stamp.isSome = true ∨ checksum.isSome = true) := by
  cases m with
  | notFound => simp [consumedOriginalAction] at h
  | error => simp [consumedOriginalAction] at h
  | found isFile len mtime =>
    cases isFile with
    | false => simp [consumedOriginalAction] at h
    | true =>
      refine ⟨len, mtime, rfl, ?_⟩
      cases stamp with
      | none =>
        cases checksum with
        | none => simp [consumedOriginalAction] at h
        | some sum =>
          cases cur with
          | ok c =>
            by_cases hc : c = sum
            · subst hc; simp
            · simp [consumedOriginalAction, hc] at h
          | notFound => simp [consumedOriginalAction] at h
          | error => simp [consumedOriginalAction] at h
      | some st =>
        obtain ⟨l, t⟩ := st
        by_cases hst : l = len ∧ t = mtime
        · obtain ⟨rfl, rfl⟩ := hst
          cases checksum with
          | none => simp
          | some sum =>
            cases cur with
            | ok c =>
              by_cases hc : c = sum
              · subst hc; simp
              · simp [consumedOriginalAction, hc] at h
            | notFound => simp [consumedOriginalAction] at h
            | error => simp [consumedOriginalAction] at h
        · have hne : (l != len || t != mtime) = true := by
            by_cases h1 : l = len
            · have h2 : t ≠ mtime := fun e => hst ⟨h1, e⟩
              simp [h1, h2]
            · simp [h1]
          simp [consumedOriginalAction, hne] at h

end PaperRustProof.Consumer

#print axioms PaperRustProof.Consumer.Finding.asn_above_int4_reaches_the_store
#print axioms PaperRustProof.Consumer.asn_range_exact
#print axioms PaperRustProof.Consumer.wrap32_exact
#print axioms PaperRustProof.Consumer.finding_input_refused
#print axioms PaperRustProof.Consumer.stored_asn_was_checked
#print axioms PaperRustProof.Consumer.no_document_without_preflight
#print axioms PaperRustProof.Consumer.no_document_with_bad_asn
#print axioms PaperRustProof.Consumer.duplicate_decision_spec
#print axioms PaperRustProof.Consumer.separators_spec
#print axioms PaperRustProof.Consumer.merge_set_spec
#print axioms PaperRustProof.Consumer.update_spec
#print axioms PaperRustProof.Consumer.failed_store_leaves_no_stray_file
#print axioms PaperRustProof.Consumer.pending_files_settled
#print axioms PaperRustProof.Consumer.original_deleted_only_if_unchanged
