/-
  pl-indexer: the writer side of the search index.

  Rust modelled (crates/pl-indexer/src):
  * `dirty.rs`    : `drain_once_checked` (with `clear_seen`), the index effect of one run
                    (`WriteBatch::remove`, `WriteBatch::add_or_update_ids`)
  * `lock.rs`     : `IndexFileLock::acquire_with_retries` (attempts and backoff),
                    `denied_is_access_error`
  * `writer.rs`   : `Indexer::with_retry`, `index_incomplete`, `index_from_other_archive`,
                    `sample_unusable`, the deletion filter of `swap_in`, `is_kept_name`
  * `settings.rs` : `is_segment_file_name`, `is_index_control_name`, `is_index_data_file`,
                    the deletion rule of `wipe_index`
  * `record.rs`   : `newest_version`
  * `doc.rs`      : `is_indexable_date`, `to_u64`

  Modelling assumptions:
  * `paperrust_search_dirty` is a list of rows (document id, seq); a row is identified by the
    pair. The index is the list of document ids it holds. One drain run; what other transactions
    insert while it runs is part of the table the final `DELETE` sees.
  * `db::root_document_ids` + `load_records` is a function `load` giving the root documents (not
    in the trash) of the ids passed; it returns no id twice (`sort` + `dedup`).
  * The outcome of a lock attempt, of a write attempt and of the reader reload is given by the
    environment (a function of the attempt number).
  * File names are strings; "is a segment file / a Whoosh file / listed as managed" and "is a
    kept name" are predicates, except for the segment name syntax, which is modelled on lists of
    characters. `u64`/`usize` are 64 bit.
  * Not modelled: tantivy itself (commit, merge, garbage collection), the SQL that loads a
    document, the document builder apart from the two value checks, the schema fingerprint
    (BLAKE2b), the rebuild as a whole, the triggers that fill the dirty list.
-/

namespace PaperRustProof.Indexer

/-! ## 1. Draining the dirty list -/

/-- A row of `paperrust_search_dirty`: (doc_id, seq). -/
abbrev Row := Int × Nat

/-- Outcome of the write part of a run (`with_retry` around lock, remove, add, commit). -/
inductive WriteResult where
  | ok (indexed : Nat)
  | lockExhausted
  | failed

inductive Status where
  | nothing | drained | deferred | error
deriving DecidableEq

/-- `clear_seen`: delete exactly the pairs seen. -/
def clearSeen (table : List Row) (seen : List Row) : List Row :=
  table.filter (fun r => !decide (r ∈ seen))

/-- `drain_once_checked`: `rows` = the batch read at the start; `table` = the table as the final
`DELETE` finds it (the rows read plus whatever was marked meanwhile). -/
def drainOnce (rows table : List Row) (write : WriteResult) (reloadOk : Bool) : List Row × Status :=
  if rows.isEmpty then (table, .nothing)
  else
    match write with
    | .lockExhausted => (table, .deferred)
    | .failed => (table, .error)
    | .ok _ => if reloadOk then (clearSeen table rows, .drained) else (table, .error)

/-- **I1.** A mark in the dirty list is removed only by a run that read exactly this mark
(same document and same `seq`), committed the index and reloaded the readers. A document marked
again while the run was working (a new `seq`) keeps its row; a run that could not get the lock,
whose write failed or whose reader reload failed removes nothing; no run adds a row. -/
theorem dirty_mark_survives_until_indexed (rows table : List Row) (write : WriteResult)
    (reloadOk : Bool) (r : Row) :
    (r ∈ (drainOnce rows table write reloadOk).1 → r ∈ table) ∧
      (r ∈ table → r ∉ rows → r ∈ (drainOnce rows table write reloadOk).1) ∧
      (r ∈ table → r ∉ (drainOnce rows table write reloadOk).1 →
        r ∈ rows ∧ reloadOk = true ∧ (∃ n, write = .ok n) ∧
          (drainOnce rows table write reloadOk).2 = .drained) := by
  unfold drainOnce
  by_cases he : rows.isEmpty = true
  · simp only [he, ite_true]
    exact ⟨fun h => h, fun h _ => h, fun h1 h2 => absurd h1 h2⟩
  · simp only [he, Bool.false_eq_true, ite_false]
    cases write with
    | lockExhausted => exact ⟨fun h => h, fun h _ => h, fun h1 h2 => absurd h1 h2⟩
    | failed => exact ⟨fun h => h, fun h _ => h, fun h1 h2 => absurd h1 h2⟩
    | ok n =>
      cases reloadOk with
      | false =>
        simp only [Bool.false_eq_true, ite_false]
        exact ⟨fun h => h, fun h _ => h, fun h1 h2 => absurd h1 h2⟩
      | true =>
        simp only [ite_true, clearSeen, List.mem_filter, Bool.not_eq_true', decide_eq_false_iff_not]
        refine ⟨fun h => h.1, fun h1 h2 => ⟨h1, h2⟩, ?_⟩
        intro h1 h2
        refine ⟨?_, trivial, ⟨n, rfl⟩, trivial⟩
        apply Classical.byContradiction
        intro hn
        exact h2 ⟨h1, hn⟩

/-- The index after the write part of a successful run: every noted id `>= 0` is removed, then
the documents `load` returns for the noted ids `> 0` are written (each as remove + add). -/
def indexAfter (index : List Int) (ids : List Int) (load : List Int → List Int) : List Int :=
  let removed := ids.filter (fun i => decide (i ≥ 0))
  let loaded := load (ids.filter (fun i => decide (i > 0)))
  (index.filter (fun d => !decide (d ∈ removed) && !decide (d ∈ loaded))) ++ loaded

/-- **I2.** After a committed run the index agrees with the database for every noted document:
a noted document (id not negative) is in the index exactly if the database returned it as a live
root document, so a document moved to the trash or deleted is gone and one whose owner or grants
changed is rewritten; documents that were not noted and not rewritten are untouched; and no
document is in the index twice if it was not before. -/
theorem drain_brings_index_in_step (index ids : List Int) (load : List Int → List Int)
    (hload : (load (ids.filter (fun i => decide (i > 0)))).Nodup) (hindex : index.Nodup) (d : Int) :
    (d ∈ ids → 0 ≤ d →
        (d ∈ indexAfter index ids load ↔ d ∈ load (ids.filter (fun i => decide (i > 0))))) ∧
      (d ∉ ids → d ∉ load (ids.filter (fun i => decide (i > 0))) →
        (d ∈ indexAfter index ids load ↔ d ∈ index)) ∧
      (indexAfter index ids load).Nodup := by
  refine ⟨?_, ?_, ?_⟩
  · intro hd hpos
    unfold indexAfter
    simp only [List.mem_append, List.mem_filter, Bool.and_eq_true, Bool.not_eq_true',
      decide_eq_false_iff_not, decide_eq_true_eq]
    constructor
    · intro h
      cases h with
      | inl h => exact absurd ⟨hd, hpos⟩ h.2.1
      | inr h => exact h
    · intro h; exact Or.inr h
  · intro hd hl
    unfold indexAfter
    simp only [List.mem_append, List.mem_filter, Bool.and_eq_true, Bool.not_eq_true',
      decide_eq_false_iff_not, decide_eq_true_eq]
    constructor
    · intro h
      cases h with
      | inl h => exact h.1
      | inr h => exact absurd h hl
    · intro h
      exact Or.inl ⟨h, fun hc => hd hc.1, hl⟩
  · unfold indexAfter
    rw [List.nodup_append]
    refine ⟨List.Nodup.sublist List.filter_sublist hindex, hload, ?_⟩
    intro a ha b hb hab
    subst hab
    have := (List.mem_filter.mp ha).2
    simp only [Bool.and_eq_true, Bool.not_eq_true', decide_eq_false_iff_not] at this
    exact this.2 hb

/-! ## 2. The writer lock: attempts and backoff -/

/-- `LOCK_RETRY_ATTEMPTS`. -/
def lockAttempts : Nat := 4

/-- Upper bound (seconds) of the random sleep after attempt `a`: `min(10, 1 · 2^a)`. -/
def backoffUpper (a : Nat) : Nat := min 10 (2 ^ a)

/-- The loop of `acquire_with_retries` from attempt `a` on, with `fuel` rounds left:
(attempt that got the lock, attempts made, sum of the sleep bounds). -/
def lockLoop (got : Nat → Bool) : Nat → Nat → Option Nat × Nat × Nat
  | _, 0 => (none, 0, 0)
  | a, fuel + 1 =>
    if got a then (some a, 1, 0)
    else if a = lockAttempts - 1 then (none, 1, 0)
    else
      let r := lockLoop got (a + 1) fuel
      (r.1, r.2.1 + 1, r.2.2 + backoffUpper a)

/-- `acquire_with_retries` (`for attempt in 0..LOCK_RETRY_ATTEMPTS`). -/
def acquireWithRetries (got : Nat → Bool) : Option Nat × Nat × Nat := lockLoop got 0 lockAttempts

/-- **I3.** Getting the writer lock always ends: at most 4 attempts (each bounded by its
timeout), at most 3 sleeps of at most 1, 2 and 4 seconds (7 seconds in total, the 10-second cap
is never reached); the lock is reported as taken exactly if one of the 4 attempts got it (the
first such attempt), otherwise the caller gets `LockExhausted` after exactly 4 attempts. -/
theorem lock_retries_bounded (got : Nat → Bool) :
    let r := acquireWithRetries got
    r.2.1 ≤ 4 ∧ r.2.2 ≤ 7 ∧
      (∀ a, r.1 = some a → a < 4 ∧ got a = true ∧ (∀ k, k < a → got k = false) ∧ r.2.1 = a + 1) ∧
      (r.1 = none → (∀ k, k < 4 → got k = false) ∧ r.2.1 = 4) := by
  simp only [acquireWithRetries, lockAttempts]
  cases h0 : got 0 <;> cases h1 : got 1 <;> cases h2 : got 2 <;> cases h3 : got 3 <;>
    simp [lockLoop, lockAttempts, backoffUpper, h0, h1, h2, h3] <;>
    (try (intro k hk
          have : k = 0 ∨ k = 1 ∨ k = 2 ∨ k = 3 := by omega
          rcases this with h | h | h | h <;> simp [h, h0, h1, h2, h3])) <;>
    (try omega)

/-- `denied_is_access_error`. -/
def deniedIsAccessError (windows sawBusy timedOut : Bool) : Bool :=
  if windows then timedOut && !sawBusy else true

/-- **I4.** A lock file that cannot be opened ("permission denied") is reported as an access
error and not mistaken for a busy lock: at once on Unix; on Windows exactly when a whole timeout
passed with nothing but "access denied". As long as the lock was seen held, or the timeout still
runs, it stays contention there. -/
theorem denied_lock_file_rule (windows sawBusy timedOut : Bool) :
    (windows = false → deniedIsAccessError windows sawBusy timedOut = true) ∧
      (windows = true →
        (deniedIsAccessError windows sawBusy timedOut = true ↔ timedOut = true ∧ sawBusy = false)) := by
  cases windows <;> cases sawBusy <;> cases timedOut <;> decide

/-! ## 3. Retrying a write on transient file errors -/

/-- `WRITE_ATTEMPTS`. -/
def writeAttempts : Nat := 5

inductive Res where
  | ok | transient | fatal
deriving DecidableEq

/-- `Indexer::with_retry`: `op attempt` is the outcome of the whole write operation in that
attempt; result and number of attempts made. -/
def withRetry (op : Nat → Res) : Nat → Nat → Res × Nat
  | attempt, 0 => (op attempt, attempt + 1)
  | attempt, fuel + 1 =>
    match op attempt with
    | .transient =>
      if attempt + 1 < writeAttempts then withRetry op (attempt + 1) fuel
      else (.transient, attempt + 1)
    | r => (r, attempt + 1)

theorem withRetry_spec (op : Nat → Res) : ∀ (fuel attempt : Nat),
    attempt < writeAttempts → writeAttempts ≤ attempt + fuel + 1 →
    attempt < (withRetry op attempt fuel).2 ∧ (withRetry op attempt fuel).2 ≤ writeAttempts ∧
      (withRetry op attempt fuel).1 = op ((withRetry op attempt fuel).2 - 1) ∧
      (∀ k, attempt ≤ k → k + 1 < (withRetry op attempt fuel).2 → op k = .transient) ∧
      ((withRetry op attempt fuel).1 = .transient → (withRetry op attempt fuel).2 = writeAttempts) := by
  intro fuel
  induction fuel with
  | zero =>
    intro attempt h1 h2
    simp only [withRetry]
    refine ⟨by omega, by omega, by simp, ?_, ?_⟩
    · intro k hk1 hk2; omega
    · intro _; omega
  | succ f ih =>
    intro attempt h1 h2
    cases hop : op attempt with
    | transient =>
      by_cases hlt : attempt + 1 < writeAttempts
      · have hstep : withRetry op attempt (f + 1) = withRetry op (attempt + 1) f := by
          simp [withRetry, hop, hlt]
        rw [hstep]
        obtain ⟨p1, p2, p3, p4, p5⟩ := ih (attempt + 1) hlt (by omega)
        refine ⟨by omega, p2, p3, ?_, p5⟩
        intro k hk1 hk2
        by_cases hk : k = attempt
        · subst hk; exact hop
        · exact p4 k (by omega) hk2
      · have hstep : withRetry op attempt (f + 1) = (.transient, attempt + 1) := by
          simp [withRetry, hop, hlt]
        rw [hstep]
        refine ⟨by simp, by simp; omega, by simp [hop], ?_, ?_⟩
        · intro k hk1 hk2; simp at hk2; omega
        · intro _; simp; omega
    | ok =>
      have hstep : withRetry op attempt (f + 1) = (.ok, attempt + 1) := by
        simp [withRetry, hop]
      rw [hstep]
      refine ⟨by simp, by simp; omega, by simp [hop], ?_, ?_⟩
      · intro k hk1 hk2; simp at hk2; omega
      · intro h; simp at h
    | fatal =>
      have hstep : withRetry op attempt (f + 1) = (.fatal, attempt + 1) := by
        simp [withRetry, hop]
      rw [hstep]
      refine ⟨by simp, by simp; omega, by simp [hop], ?_, ?_⟩
      · intro k hk1 hk2; simp at hk2; omega
      · intro h; simp at h

/-- **I5.** A write operation is tried at most 5 times and only repeated after a transient file
error: the result is the outcome of the last attempt made, every attempt before it failed
transiently, a success or a permanent error ends the loop at once, and a transient error is
handed to the caller only after the 5th attempt (the caller then defers the document instead of
dropping the change). -/
theorem write_retry_bounded (op : Nat → Res) :
    1 ≤ (withRetry op 0 writeAttempts).2 ∧ (withRetry op 0 writeAttempts).2 ≤ 5 ∧
      (withRetry op 0 writeAttempts).1 = op ((withRetry op 0 writeAttempts).2 - 1) ∧
      (∀ k, k + 1 < (withRetry op 0 writeAttempts).2 → op k = .transient) ∧
      ((withRetry op 0 writeAttempts).1 = .transient → (withRetry op 0 writeAttempts).2 = 5) := by
  obtain ⟨p1, p2, p3, p4, p5⟩ := withRetry_spec op writeAttempts 0 (by simp [writeAttempts]) (by omega)
  exact ⟨by omega, p2, p3, fun k hk => p4 k (by omega) hk, p5⟩

/-! ## 4. When `reindex --if-needed` rebuilds -/

def u64Max : Nat := 18446744073709551615

/-- `x.saturating_mul(2)` on 64 bit. -/
def satDouble (x : Nat) : Nat := if 2 * x ≤ u64Max then 2 * x else u64Max

/-- `index_incomplete(in_index: u64, in_db: i64)`. -/
def indexIncomplete (inIndex : Nat) (inDb : Int) : Bool :=
  let db := if 0 ≤ inDb then inDb.toNat else 0
  decide (db > 0) && (inIndex == 0 || decide (satDouble inIndex < db))

/-- `index_from_other_archive(sampled, matched)`. -/
def indexFromOtherArchive (sampled matched : Nat) : Bool :=
  decide (sampled > 0) && decide (satDouble matched < sampled)

/-- `sample_unusable(in_index, sampled)`. -/
def sampleUnusable (inIndex sampled : Nat) : Bool := decide (inIndex > 0) && sampled == 0

/-- **I6.** The rebuild decisions are the stated rules for all 64-bit inputs, the saturating
doubling never changes the outcome: the index is incomplete exactly if the database has
documents and the index holds fewer than half of them (an empty index included; a negative or
zero count from the database never triggers); it belongs to another archive exactly if fewer
than half of a non-empty sample match; an index with documents but without a readable sample is
never accepted as current. -/
theorem rebuild_decisions_exact (inIndex sampled matched : Nat) (inDb : Int)
    (h1 : inIndex ≤ u64Max) (h2 : inDb ≤ 9223372036854775807) (h3 : sampled ≤ u64Max)
    (h4 : matched ≤ u64Max) :
    (indexIncomplete inIndex inDb = true ↔ 0 < inDb ∧ 2 * (inIndex : Int) < inDb) ∧
      (indexFromOtherArchive sampled matched = true ↔ 0 < sampled ∧ 2 * matched < sampled) ∧
      (sampleUnusable inIndex sampled = true ↔ 0 < inIndex ∧ sampled = 0) := by
  unfold u64Max at h1 h3 h4
  refine ⟨?_, ?_, ?_⟩
  · unfold indexIncomplete satDouble u64Max
    simp only [Bool.and_eq_true, Bool.or_eq_true, decide_eq_true_eq, beq_iff_eq]
    by_cases hd : 0 ≤ inDb
    · have ht : (inDb.toNat : Int) = inDb := Int.toNat_of_nonneg hd
      simp only [hd, ite_true]
      split <;> omega
    · simp only [hd, ite_false]
      omega
  · unfold indexFromOtherArchive satDouble u64Max
    simp only [Bool.and_eq_true, decide_eq_true_eq]
    split <;> omega
  · unfold sampleUnusable
    simp

/-! ## 5. Which files a rebuild or a wipe may delete -/

def lockFile : String := ".tantivy.lock"

/-- `is_index_control_name`. -/
def isIndexControlName (name : String) : Bool :=
  name == "meta.json" || name == ".managed.json" || name == ".tantivy-writer.lock" ||
    name == ".tantivy-meta.lock" || name == ".index_settings.json" || name == ".rebuilding"

/-- `is_index_data_file`: `seg` = segment file by name, `whoosh` = Whoosh leftover by name,
`managed` = listed in the old `.managed.json`. -/
def isIndexDataFile (seg whoosh managed : String → Bool) (name : String) : Bool :=
  name != lockFile && (seg name || managed name || whoosh name)

structure Entry where
  name : String
  isFile : Bool
  isDir : Bool

/-- The filter of `swap_in` for "old files" to delete after the switch. -/
def swapDeletes (seg whoosh managed kept : String → Bool) (newFiles : List String) (e : Entry) : Bool :=
  e.isFile && !decide (e.name ∈ newFiles) && !kept e.name && isIndexDataFile seg whoosh managed e.name

/-- What `wipe_index` removes: among directories only the own staging directory; among other
entries the control files and the index data files. -/
def wipeDeletes (seg whoosh managed : String → Bool) (e : Entry) : Bool :=
  if e.isDir then e.name == ".rebuild-staging"
  else isIndexControlName e.name || isIndexDataFile seg whoosh managed e.name

/-- **I7.** Neither a finished rebuild nor a wipe of the index deletes anything that is not
provably part of a search index: a directory other than the own staging directory is never
removed (and by the rebuild none at all), a file that is neither a control file, a segment file,
a Whoosh file nor listed as managed by the old index stays, the files of the new index stay, and
the writer lock file `.tantivy.lock` (possibly held at that moment) is never deleted. -/
theorem index_dir_cleanup_is_confined (seg whoosh managed kept : String → Bool)
    (newFiles : List String) (e : Entry) :
    (swapDeletes seg whoosh managed kept newFiles e = true →
        e.isFile = true ∧ e.name ∉ newFiles ∧ kept e.name = false ∧ e.name ≠ ".tantivy.lock" ∧
          (seg e.name = true ∨ managed e.name = true ∨ whoosh e.name = true)) ∧
      (wipeDeletes seg whoosh managed e = true →
        (e.isDir = true → e.name = ".rebuild-staging") ∧
        (e.isDir = false → e.name ≠ ".tantivy.lock" ∧
          (isIndexControlName e.name = true ∨ seg e.name = true ∨ managed e.name = true ∨
            whoosh e.name = true))) := by
  constructor
  · intro h
    unfold swapDeletes isIndexDataFile lockFile at h
    simp only [Bool.and_eq_true, Bool.not_eq_true', decide_eq_false_iff_not, Bool.or_eq_true,
      bne_iff_ne, ne_eq] at h
    obtain ⟨⟨⟨h1, h2⟩, h3⟩, h4, h5⟩ := h
    refine ⟨h1, h2, h3, h4, ?_⟩
    rcases h5 with (h5 | h5) | h5
    · exact Or.inl h5
    · exact Or.inr (Or.inl h5)
    · exact Or.inr (Or.inr h5)
  · intro h
    unfold wipeDeletes at h
    constructor
    · intro hd
      simp only [hd, ite_true, beq_iff_eq] at h
      exact h
    · intro hd
      simp only [hd, Bool.false_eq_true, ite_false, Bool.or_eq_true] at h
      constructor
      · intro hname
        rw [hname] at h
        rcases h with h | h
        · exact absurd h (by decide)
        · simp [isIndexDataFile, lockFile] at h
      · rcases h with h | h
        · exact Or.inl h
        · unfold isIndexDataFile at h
          simp only [Bool.and_eq_true, Bool.or_eq_true] at h
          rcases h.2 with (h5 | h5) | h5
          · exact Or.inr (Or.inl h5)
          · exact Or.inr (Or.inr (Or.inl h5))
          · exact Or.inr (Or.inr (Or.inr h5))

/-- Lower-case hex digit (`b.is_ascii_digit() || (b'a'..=b'f').contains(&b)`). -/
def isHex (c : Char) : Bool := c.isDigit || (decide ('a' ≤ c) && decide (c ≤ 'f'))

/-- `str::split_once('.')`. -/
def splitOnceDot : List Char → Option (List Char × List Char)
  | [] => none
  | c :: cs =>
    if c = '.' then some ([], cs)
    else
      match splitOnceDot cs with
      | none => none
      | some (a, b) => some (c :: a, b)

/-- The component test of `is_segment_file_name`. -/
def isComponent (rest : List Char) : Bool :=
  rest == "idx".toList || rest == "pos".toList || rest == "term".toList || rest == "store".toList ||
    rest == "store.temp".toList || rest == "fast".toList || rest == "fieldnorm".toList ||
    (decide (rest.length > 4) && rest.drop (rest.length - 4) == ".del".toList &&
      (rest.take (rest.length - 4)).all Char.isDigit)

/-- `is_segment_file_name`. -/
def isSegmentFileName (name : List Char) : Bool :=
  match splitOnceDot name with
  | none => false
  | some (id, rest) => decide (id.length = 32) && id.all isHex && isComponent rest

theorem splitOnceDot_spec : ∀ (name id rest : List Char), splitOnceDot name = some (id, rest) →
    name = id ++ '.' :: rest := by
  intro name
  induction name with
  | nil => intro id rest h; simp [splitOnceDot] at h
  | cons c cs ih =>
    intro id rest h
    unfold splitOnceDot at h
    by_cases hc : c = '.'
    · simp only [hc, ite_true, Option.some.injEq, Prod.mk.injEq] at h
      obtain ⟨h1, h2⟩ := h
      subst h1; subst h2; subst hc; rfl
    · simp only [hc, ite_false] at h
      cases hs : splitOnceDot cs with
      | none => simp [hs] at h
      | some p =>
        obtain ⟨a, b⟩ := p
        simp only [hs, Option.some.injEq, Prod.mk.injEq] at h
        obtain ⟨h1, h2⟩ := h
        subst h1; subst h2
        rw [ih a b hs]; rfl

theorem isComponent_length (rest : List Char) (h : isComponent rest = true) : 3 ≤ rest.length := by
  unfold isComponent at h
  simp only [Bool.or_eq_true, Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq] at h
  rcases h with ((((((h | h) | h) | h) | h) | h) | h) | h
  all_goals first
    | (rw [h]; decide)
    | omega

/-- **I8.** A file is taken for a tantivy segment file only if its name is 32 lower-case hex
digits, a dot and a component of at least three characters (so at least 36 characters): no
ordinary file such as `scan.pdf`, `notes.txt` or `backup.tar.gz` can be deleted as one. -/
theorem segment_name_shape (name : List Char) (h : isSegmentFileName name = true) :
    ∃ id rest, name = id ++ '.' :: rest ∧ id.length = 32 ∧ (∀ c ∈ id, isHex c = true) ∧
      3 ≤ rest.length ∧ 36 ≤ name.length := by
  unfold isSegmentFileName at h
  cases hs : splitOnceDot name with
  | none => simp [hs] at h
  | some p =>
    obtain ⟨id, rest⟩ := p
    simp only [hs, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true] at h
    have hname := splitOnceDot_spec name id rest hs
    have hlen := isComponent_length rest h.2
    refine ⟨id, rest, hname, h.1.1, h.1.2, hlen, ?_⟩
    rw [hname]
    simp only [List.length_append, List.length_cons]
    omega

/-! ## 6. Which version supplies the content -/

structure Version where
  id : Int
  versionIndex : Option Int

/-- `a ≤ b` in the order `version_index DESC NULLS LAST, id DESC` read as "b is newer or equal":
the key is (has an index, index or 0, id), compared lexicographically. -/
def sqlLe (a b : Version) : Bool :=
  let ka := (a.versionIndex.isSome, a.versionIndex.getD 0, a.id)
  let kb := (b.versionIndex.isSome, b.versionIndex.getD 0, b.id)
  (!ka.1 && kb.1) || (ka.1 == kb.1 && (decide (ka.2.1 < kb.2.1) || (ka.2.1 == kb.2.1 && decide (ka.2.2 ≤ kb.2.2))))

/-- `Iterator::max_by`: the last of the greatest elements. -/
def maxBy (le : Version → Version → Bool) : List Version → Option Version
  | [] => none
  | v :: rest =>
    match maxBy le rest with
    | none => some v
    | some m => if le m v && !le v m then some v else some m

/-- `newest_version(versions, VersionPick::Sql)`. -/
def newestSql (versions : List Version) : Option Version := maxBy sqlLe versions

theorem sqlLe_total (a b : Version) : sqlLe a b = true ∨ sqlLe b a = true := by
  unfold sqlLe
  cases a.versionIndex <;> cases b.versionIndex <;> simp <;> omega

theorem sqlLe_trans (a b c : Version) (h1 : sqlLe a b = true) (h2 : sqlLe b c = true) :
    sqlLe a c = true := by
  unfold sqlLe at *
  cases ha : a.versionIndex <;> cases hb : b.versionIndex <;> cases hc : c.versionIndex <;>
    simp [ha, hb, hc] at h1 h2 ⊢ <;> omega

theorem maxBy_cons_some (le : Version → Version → Bool) (v m : Version) (rest : List Version)
    (hm : maxBy le rest = some m) :
    maxBy le (v :: rest) = if le m v && !le v m then some v else some m := by
  simp only [maxBy, hm]

theorem maxBy_spec : ∀ (l : List Version),
    (l = [] → maxBy sqlLe l = none) ∧
      (l ≠ [] → ∃ m, maxBy sqlLe l = some m ∧ m ∈ l ∧ ∀ v ∈ l, sqlLe v m = true) := by
  intro l
  induction l with
  | nil => exact ⟨fun _ => rfl, fun h => absurd rfl h⟩
  | cons v rest ih =>
    refine ⟨(fun h => by cases h), fun _ => ?_⟩
    cases rest with
    | nil =>
      refine ⟨v, by simp [maxBy], by simp, ?_⟩
      intro x hx
      simp only [List.mem_singleton] at hx
      subst hx
      rcases sqlLe_total x x with h | h <;> exact h
    | cons w rest' =>
      obtain ⟨m, hm, hmem, hmax⟩ := ih.2 (by simp)
      by_cases hc : (sqlLe m v && !sqlLe v m) = true
      · refine ⟨v, by rw [maxBy_cons_some _ _ _ _ hm, hc]; rfl, by simp, ?_⟩
        simp only [Bool.and_eq_true] at hc
        intro x hx
        cases hx with
        | head => rcases sqlLe_total v v with h | h <;> exact h
        | tail _ hx => exact sqlLe_trans x m v (hmax x hx) hc.1
      · refine ⟨m, by rw [maxBy_cons_some _ _ _ _ hm]; simp only [hc]; rfl, List.mem_cons_of_mem _ hmem, ?_⟩
        intro x hx
        cases hx with
        | head =>
          rcases sqlLe_total v m with h | h
          · exact h
          · simp only [Bool.and_eq_true, Bool.not_eq_true', not_and, Bool.not_eq_false] at hc
            exact hc h
        | tail _ hx => exact hmax x hx

/-- **I9.** The version whose content is indexed (`version_index DESC NULLS LAST, id DESC`): it
is one of the versions, there is one whenever the list is not empty, a version with an index is
never beaten by one without, among indexed versions none has a higher index, and with equal
index none has a higher id. -/
theorem newest_version_is_maximal (versions : List Version) :
    (versions = [] → newestSql versions = none) ∧
      (versions ≠ [] → ∃ m, newestSql versions = some m ∧ m ∈ versions ∧
        ∀ v ∈ versions,
          (v.versionIndex.isSome = true → m.versionIndex.isSome = true) ∧
          (∀ i j, v.versionIndex = some i → m.versionIndex = some j →
            i ≤ j ∧ (i = j → v.id ≤ m.id)) ∧
          (v.versionIndex = none → m.versionIndex = none → v.id ≤ m.id)) := by
  refine ⟨(maxBy_spec versions).1, ?_⟩
  intro hne
  obtain ⟨m, hm, hmem, hmax⟩ := (maxBy_spec versions).2 hne
  refine ⟨m, hm, hmem, ?_⟩
  intro v hv
  have h := hmax v hv
  unfold sqlLe at h
  refine ⟨?_, ?_, ?_⟩
  · intro hs
    cases hvi : v.versionIndex <;> cases hmi : m.versionIndex <;> simp [hvi, hmi] at h hs ⊢
  · intro i j hi hj
    simp [hi, hj] at h
    omega
  · intro hi hj
    simp [hi, hj] at h
    omega

/-! ## 7. Values written to the index -/

/-- `is_indexable_date` on the whole seconds since the epoch. -/
def isIndexableDate (secs : Int) : Bool :=
  decide (-9223372036854775808 ≤ secs * 1000000000 ∧ secs * 1000000000 ≤ 9223372036854775807)

/-- `to_u64`: `none` = `InvalidValue("negative value …")`. -/
def toU64 (v : Int) : Option Nat := if 0 ≤ v then some v.toNat else none

/-- **I10.** A `created` date is written exactly if its midnight lies within ±9 223 372 036
seconds of 1970 (years 1678 to 2261), and then its nanosecond value fits the 64-bit field, so
writing it cannot fail; outside the range the document is indexed without the date instead of
with a wrapped one. An id, ASN, page count or owner is written as the same number; a negative
one is refused, never reinterpreted as a huge unsigned value. -/
theorem index_values_exact (secs v : Int) :
    (isIndexableDate secs = true ↔ -9223372036 ≤ secs ∧ secs ≤ 9223372036) ∧
      (∀ n, toU64 v = some n → (n : Int) = v) ∧ (v < 0 → toU64 v = none) := by
  refine ⟨?_, ?_, ?_⟩
  · unfold isIndexableDate
    simp only [decide_eq_true_eq]
    omega
  · intro n h
    unfold toU64 at h
    split at h
    · rename_i hv
      simp only [Option.some.injEq] at h
      rw [← h]; exact Int.toNat_of_nonneg hv
    · cases h
  · intro h
    unfold toU64
    have : ¬ (0 ≤ v) := by omega
    simp [this]

end PaperRustProof.Indexer

#print axioms PaperRustProof.Indexer.dirty_mark_survives_until_indexed
#print axioms PaperRustProof.Indexer.drain_brings_index_in_step
#print axioms PaperRustProof.Indexer.lock_retries_bounded
#print axioms PaperRustProof.Indexer.denied_lock_file_rule
#print axioms PaperRustProof.Indexer.write_retry_bounded
#print axioms PaperRustProof.Indexer.rebuild_decisions_exact
#print axioms PaperRustProof.Indexer.index_dir_cleanup_is_confined
#print axioms PaperRustProof.Indexer.segment_name_shape
#print axioms PaperRustProof.Indexer.newest_version_is_maximal
#print axioms PaperRustProof.Indexer.index_values_exact
