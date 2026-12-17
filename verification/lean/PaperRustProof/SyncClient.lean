/-
  pl-sync-client: the client side of the change feed (bootstrap, following, reconciliation) and
  the file cache (paths, resumed downloads, eviction).

  Rust modelled (crates/pl-sync-client/src):
  * `engine.rs` : `initial_metadata` (the paging loop, before and after the fix),
                  `bootstrap_restart`, `apply_page` (delete / upsert-if-revision-differs),
                  `follow_feed` (apply the page, then store the cursor), `full_reconcile`
                  (drop what the server no longer lists, fetch what differs)
  * `store.rs`  : the `has_detail` rule of the document upsert
  * `files.rs`  : `FileCache::path_for`, `FileCache::rebase`, `parse_content_range` (the final
                  condition), `resume_matches`, `FileCache::make_room`

  Modelling assumptions:
  * The local replica is a function key ↦ entry (key = kind and id as one number); an entry is
    the revision and the revision whose detail is stored (`has_detail` = "there is one").
  * One page of the feed has at most one entry per object (the server log is compacted:
    `UNIQUE(kind, local_id)`).
  * The server in the bootstrap finding is the page rule proven in `Sync.lean`, restated here in
    the smallest form (seq numbers only) so that this file stands alone.
  * Paths are lists of characters; the split of a stored path at `/` and `\` (`rsplit` + dropping
    empty segments) is given as the list of segments from the end. `variant` is one of the fixed
    names of the code (non-empty, letters/digits/`-`/`_` only).
  * `u64` is a natural number with saturation at 2^64 − 1 where the code saturates.
  * Not modelled: SQLite transactions, HTTP, the selection rules (which documents are kept
    offline), retention by age, pending deletes, concurrency of several downloads (the `gate`
    mutex is taken as given), file system behaviour.
-/

namespace PaperRustProof.SyncClient

/-! ## 1. Bootstrap through the feed -/

/-- The server as far as the client sees it: `seq` values of the (compacted) log in ascending
order, `min_cursor`, the highest cursor it accepts, and the page size. -/
structure Srv where
  rows : List Int
  minCursor : Int
  logMax : Int
  upper : Int
  limit : Nat

def lastD : List Int → Int → Int
  | [], d => d
  | x :: t, _ => lastD t x

/-- One request: `none` = `410 CursorExpired`, otherwise (next cursor, more follow). -/
def Srv.changes (s : Srv) (after : Option Int) : Option (Int × Bool) :=
  let page (c : Int) : Int × Bool :=
    let m := s.rows.filter (fun q => decide (c < q))
    if s.limit < m.length then (lastD (m.take s.limit) c, true)
    else (max (max s.logMax s.minCursor) c, false)
  match after with
  | none => some (page 0)
  | some c => if c < s.minCursor ∨ c > s.upper then none else some (page c)

inductive Outcome where
  | done (cursor : Int)
  | expired
  | outOfFuel
deriving DecidableEq

/-- `bootstrap_restart`. -/
def bootstrapRestart (continuation restarted : Bool) (floor : Option Int) : Option Int :=
  if continuation && !restarted then floor else none

/-- The loop of `initial_metadata` after the fix. Result: outcome and "restarted" (= the caller
must run the full reconciliation before the cursor is stored). -/
def bootNew (s : Srv) (floor : Option Int) : Nat → Option Int → Bool → Outcome × Bool
  | 0, _, r => (.outOfFuel, r)
  | n + 1, cur, r =>
    match s.changes cur with
    | none =>
      match bootstrapRestart cur.isSome r floor with
      | some f => bootNew s floor n (some f) true
      | none => (.expired, r)
    | some (next, more) => if more then bootNew s floor n (some next) r else (.done next, r)

namespace Finding

/-- The loop of `initial_metadata` before the fix: `remote.changes(cursor).await?`. -/
def bootOld (s : Srv) : Nat → Option Int → Outcome
  | 0, _ => .outOfFuel
  | n + 1, cur =>
    match s.changes cur with
    | none => .expired
    | some (next, more) => if more then bootOld s n (some next) else .done next

/-- Three objects below `min_cursor = 5` (a tombstone with seq 5 was removed by retention), page
size 1 (in production: more than 1000 metadata objects, page size 1000). -/
def srv : Srv := ⟨[1, 2, 3], 5, 3, 5, 1⟩

/-- **Finding SC-1.** The first page is delivered with cursor 1 and "more follow"; the request
with that cursor is refused (cursor below `min_cursor`). The old loop gave up with that error and
had stored nothing, so every later sync started the same way: the replica could never be set up,
however often it was tried. -/
theorem bootstrap_never_completes (n : Nat) : bootOld srv (n + 2) none = .expired := by
  rfl

end Finding

/-- **SC1 (the input of the finding on the fixed code).** The loop restarts once from
`min_cursor`, reaches the end of the feed and reports that a reconciliation is due. -/
theorem bootstrap_completes : bootNew Finding.srv (some 5) 3 none false = (.done 5, true) := by
  rfl

/-- **SC2 (restart rule).** A restart happens only for a continuation request, only once per
run, and only from the `min_cursor` the server announced; a refused first request (no cursor) or
a second refusal is reported as an error. Hence the loop cannot spin. -/
theorem restart_rule (continuation restarted : Bool) (floor : Option Int) (f : Int) :
    (bootstrapRestart continuation restarted floor = some f ↔
      (continuation = true ∧ restarted = false ∧ floor = some f)) ∧
      bootstrapRestart continuation true floor = none ∧
      bootstrapRestart false restarted floor = none := by
  cases continuation <;> cases restarted <;> simp [bootstrapRestart]

/-- **SC2.** The cursor used for the restart is accepted by a server whose `min_cursor` has not
moved since it was announced. -/
theorem restart_cursor_accepted (s : Srv) (h : s.minCursor ≤ s.upper) :
    s.changes (some s.minCursor) ≠ none := by
  simpa [Srv.changes] using h

/-! ## 2. The replica: pages and reconciliation -/

structure Entry where
  rev : Nat
  /-- revision whose detail (content, notes, …) is stored; `none` = `has_detail = 0` -/
  detailRev : Option Nat
deriving DecidableEq

/-- `has_detail = detail ? 1 : (old.rev == new.rev ? old.has_detail : 0)` (`store.rs`). -/
def upsert (old : Option Entry) (rev : Nat) (detail : Bool) : Entry :=
  if detail then ⟨rev, some rev⟩
  else
    match old with
    | some e => if e.rev = rev then ⟨rev, e.detailRev⟩ else ⟨rev, none⟩
    | none => ⟨rev, none⟩

structure Change where
  key : Nat
  rev : Nat
  deleted : Bool

/-- `apply_page` for one entry, seen from the object it names: a tombstone removes it; otherwise
it is written only if the local revision differs (the feed carries no detail). -/
def step (old : Option Entry) (c : Change) : Option Entry :=
  if c.deleted then none
  else
    match old with
    | some e => if e.rev = c.rev then some e else some (upsert old c.rev false)
    | none => some (upsert old c.rev false)

abbrev Replica := Nat → Option Entry

def applyChange (st : Replica) (c : Change) : Replica :=
  fun k => if k = c.key then step (st k) c else st k

def applyPage (st : Replica) (p : List Change) : Replica := p.foldl applyChange st

/-- The entry of a page that names object `k`. -/
def pageAt (p : List Change) (k : Nat) : Option Change := p.find? (fun c => c.key == k)

/-- The stored detail belongs to the stored revision. -/
def DetailOk (e : Option Entry) : Prop :=
  ∀ x, e = some x → (x.detailRev = none ∨ x.detailRev = some x.rev)

theorem pageAt_none_of_not_mem (p : List Change) (k : Nat) (h : ∀ c, c ∈ p → c.key ≠ k) :
    pageAt p k = none := by
  unfold pageAt
  apply List.find?_eq_none.mpr
  intro c hc
  simpa using h c hc

/-- **SC3 (what a page does).** After a page is applied, every object the page names is in the
state the page says (gone for a tombstone, at the revision of the entry otherwise), computed from
its own previous entry only; every other object is untouched. -/
theorem apply_page_spec : ∀ (p : List Change) (st : Replica) (k : Nat),
    p.Pairwise (fun a b => a.key ≠ b.key) →
    applyPage st p k = (match pageAt p k with
      | some c => step (st k) c
      | none => st k)
  | [], _, _, _ => rfl
  | c :: t, st, k, hd => by
    have hp := List.pairwise_cons.mp hd
    have ih := apply_page_spec t (applyChange st c) k hp.2
    have hfold : applyPage st (c :: t) k = applyPage (applyChange st c) t k := rfl
    rw [hfold, ih]
    by_cases hk : c.key = k
    · have hnone : pageAt t k = none :=
        pageAt_none_of_not_mem t k (fun d hdm h => hp.1 d hdm (by rw [hk, h]))
      have hhead : pageAt (c :: t) k = some c := by simp [pageAt, hk]
      rw [hnone, hhead]
      simp [applyChange, hk]
    · have htail : pageAt (c :: t) k = pageAt t k := by simp [pageAt, hk]
      have hst : applyChange st c k = st k := by
        have hk' : ¬ k = c.key := fun h => hk h.symm
        simp [applyChange, hk']
      rw [htail, hst]

theorem step_idem (o : Option Entry) (c : Change) : step (step o c) c = step o c := by
  unfold step
  cases hdel : c.deleted with
  | true => simp
  | false =>
    cases o with
    | none => simp [upsert]
    | some e =>
      by_cases hr : e.rev = c.rev
      · simp [hr]
      · simp [hr, upsert]

/-- **SC4 (resume after an interruption, nothing applied twice with effect).** `follow_feed`
stores the cursor only after the page is applied. If the client dies in between, the next run
receives the same entries again: applying a page a second time changes nothing. -/
theorem replay_is_harmless (p : List Change) (st : Replica)
    (hd : p.Pairwise (fun a b => a.key ≠ b.key)) :
    applyPage (applyPage st p) p = applyPage st p := by
  funext k
  rw [apply_page_spec p (applyPage st p) k hd, apply_page_spec p st k hd]
  cases pageAt p k with
  | none => rfl
  | some c => exact step_idem (st k) c

/-- **SC5 (revision reached).** For an entry of the page that is not a tombstone the replica
holds exactly its revision afterwards; for a tombstone the object is gone. -/
theorem page_revision (p : List Change) (st : Replica) (c : Change)
    (hd : p.Pairwise (fun a b => a.key ≠ b.key)) (hc : pageAt p c.key = some c) :
    (c.deleted = true → applyPage st p c.key = none) ∧
      (c.deleted = false → (applyPage st p c.key).map (·.rev) = some c.rev) := by
  rw [apply_page_spec p st c.key hd, hc]
  constructor
  · intro h; simp [step, h]
  · intro h
    cases ho : st c.key with
    | none => simp [step, h, upsert]
    | some e =>
      by_cases hr : e.rev = c.rev
      · simp [step, h, hr]
      · simp [step, h, hr, upsert]

theorem upsert_detail_ok (old : Option Entry) (rev : Nat) (detail : Bool) (h : DetailOk old) :
    DetailOk (some (upsert old rev detail)) := by
  intro x hx
  cases hx
  unfold upsert
  cases detail with
  | true => simp
  | false =>
    cases old with
    | none => simp
    | some e =>
      by_cases hr : e.rev = rev
      · have := h e rfl
        simp only [hr, ite_true, Bool.false_eq_true, ite_false]
        rw [hr] at this
        exact this
      · simp [hr]

/-- **SC6 (no stale detail).** Whatever is written – a feed entry, a batch answer without
detail, a detail answer – the stored detail always belongs to the stored revision: a document
whose revision changed is never shown with the content of the old revision marked as current. -/
theorem detail_never_stale (p : List Change) (st : Replica)
    (hd : p.Pairwise (fun a b => a.key ≠ b.key)) (h : ∀ k, DetailOk (st k)) (k : Nat) :
    DetailOk (applyPage st p k) := by
  rw [apply_page_spec p st k hd]
  cases pageAt p k with
  | none => exact h k
  | some c =>
    show DetailOk (step (st k) c)
    unfold step
    cases hdel : c.deleted with
    | true => intro x hx; simp at hx
    | false =>
      cases ho : st k with
      | none => simpa using upsert_detail_ok none c.rev false (by intro x hx; cases hx)
      | some e =>
        have hk := h k
        rw [ho] at hk
        by_cases hr : e.rev = c.rev
        · simpa [hr] using hk
        · simpa [hr] using upsert_detail_ok (some e) c.rev false hk

/-- `full_reconcile` seen from one object: `remote` = the revision in the server's id list
(`none` = not listed: deleted or no longer visible). `detail` = whether the fetched answer
carries detail. -/
def reconcile (remote : Nat → Option Nat) (detail : Bool) (st : Replica) : Replica :=
  fun k =>
    match remote k with
    | none => none
    | some r =>
      match st k with
      | some e => if e.rev = r then some e else some (upsert (st k) r detail)
      | none => some (upsert (st k) r detail)

theorem upsert_rev (old : Option Entry) (rev : Nat) (detail : Bool) : (upsert old rev detail).rev = rev := by
  unfold upsert
  cases detail with
  | true => simp
  | false =>
    cases old with
    | none => simp
    | some e => by_cases hr : e.rev = rev <;> simp [hr]

/-- **SC7 (reconciliation).** After a full reconciliation the replica holds exactly the objects
the server lists, each at the listed revision – whatever it held before. This is what makes the
restart of SC1 safe: entries the feed could not deliver (below `min_cursor`) and deletions whose
tombstone is gone are both repaired before the cursor is stored. -/
theorem reconcile_spec (remote : Nat → Option Nat) (detail : Bool) (st : Replica) (k : Nat) :
    (reconcile remote detail st k).map (·.rev) = remote k := by
  unfold reconcile
  cases hr : remote k with
  | none => rfl
  | some r =>
    cases ho : st k with
    | none => simp [upsert_rev]
    | some e =>
      by_cases he : e.rev = r
      · simp [he]
      · simp [he, upsert_rev]

/-! ## 3. Paths of the file cache -/

/-- Character allowed by `path_for` for the document part. -/
def okc (c : Char) : Bool := c.isAlphanum || c == '-' || c == '_'

/-- Character allowed by `rebase`. -/
def plainChar (c : Char) : Bool := c.isAlphanum || c == '-' || c == '_' || c == '.'

/-- `plain` in `rebase`. -/
def plain (s : List Char) : Bool :=
  decide (s ≠ ['.']) && decide (s ≠ ['.', '.']) && s.all plainChar

/-- `if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }`. -/
def safeChar (c : Char) : Char := if c.isAlphanum || c == '-' then c else '_'

/-- `path_for`: (shard directory, file name) under the cache root. -/
def pathFor (doc variant : List Char) : List Char × List Char :=
  let safe := doc.map safeChar
  let shard := safe.take 2
  (if shard.isEmpty then ['_', '_'] else shard, safe ++ '.' :: variant)

/-- `rebase`: `segs` = the non-empty segments of the stored path, last first. -/
def rebase (segs : List (List Char)) : Option (List Char × List Char) :=
  match segs with
  | name :: shard :: _ => if plain name && plain shard then some (shard, name) else none
  | _ => none

theorem safeChar_ok (c : Char) : okc (safeChar c) = true := by
  unfold safeChar
  split
  · rename_i h
    unfold okc
    simp only [Bool.or_eq_true] at h ⊢
    exact Or.inl h
  · decide

theorem okc_plain (c : Char) (h : okc c = true) : plainChar c = true := by
  unfold okc at h
  unfold plainChar
  simp only [Bool.or_eq_true] at h ⊢
  exact Or.inl h

theorem okc_not_dot (c : Char) (h : okc c = true) : c ≠ '.' := by
  intro hc
  subst hc
  revert h
  decide

/-- **SC8 (a component that passes `plain` cannot leave its directory).** It is not `.` or `..`
and contains no path separator and no drive/stream colon. -/
theorem plain_is_safe (s : List Char) (h : plain s = true) :
    s ≠ ['.'] ∧ s ≠ ['.', '.'] ∧ ∀ c, c ∈ s → c ≠ '/' ∧ c ≠ '\\' ∧ c ≠ ':' := by
  unfold plain at h
  simp only [Bool.and_eq_true, decide_eq_true_eq] at h
  refine ⟨h.1.1, h.1.2, ?_⟩
  intro c hc
  have hp : plainChar c = true := List.all_eq_true.mp h.2 c hc
  refine ⟨?_, ?_, ?_⟩ <;> (intro hx; subst hx; revert hp; decide)

theorem name_not_dots (safe variant : List Char) (hne : variant ≠ [])
    (hv : ∀ c, c ∈ variant → okc c = true) :
    safe ++ '.' :: variant ≠ ['.'] ∧ safe ++ '.' :: variant ≠ ['.', '.'] := by
  cases variant with
  | nil => exact absurd rfl hne
  | cons v vs =>
    have hvd : v ≠ '.' := okc_not_dot v (hv v List.mem_cons_self)
    cases safe with
    | nil =>
      constructor
      · intro h; simp at h
      · intro h
        simp at h
        exact hvd h.1
    | cons a t =>
      constructor
      · intro h
        have := congrArg List.length h
        simp at this
      · intro h
        have := congrArg List.length h
        simp at this
        omega

/-- **SC9 (path of a cached file).** For every document key, whatever characters it contains
(`../`, absolute paths, drive letters, empty), `path_for` gives a non-empty shard directory and a
file name that both pass `plain`: the file lies exactly two levels below the cache root. -/
theorem path_for_plain (doc variant : List Char) (hne : variant ≠ [])
    (hv : ∀ c, c ∈ variant → okc c = true) :
    plain (pathFor doc variant).1 = true ∧ plain (pathFor doc variant).2 = true ∧
      (pathFor doc variant).1 ≠ [] := by
  have hsafe : ∀ c, c ∈ doc.map safeChar → okc c = true := by
    intro c hc
    obtain ⟨d, _, hd⟩ := List.mem_map.mp hc
    rw [← hd]
    exact safeChar_ok d
  -- shard
  have hshard : ∀ c, c ∈ (pathFor doc variant).1 → okc c = true := by
    intro c hc
    unfold pathFor at hc
    simp only at hc
    split at hc
    · have : c = '_' := by simpa using hc
      rw [this]; decide
    · exact hsafe c (List.mem_of_mem_take hc)
  have hshard_ne : (pathFor doc variant).1 ≠ [] := by
    unfold pathFor
    simp only
    split
    · intro h; cases h
    · rename_i h
      intro h2
      rw [h2] at h
      exact h rfl
  have hnd : ∀ s : List Char, s ≠ [] → (∀ c, c ∈ s → okc c = true) → plain s = true := by
    intro s hs hok
    unfold plain
    simp only [Bool.and_eq_true, decide_eq_true_eq]
    refine ⟨⟨?_, ?_⟩, List.all_eq_true.mpr (fun c hc => okc_plain c (hok c hc))⟩
    · intro h; rw [h] at hok
      exact okc_not_dot '.' (hok '.' List.mem_cons_self) rfl
    · intro h; rw [h] at hok
      exact okc_not_dot '.' (hok '.' List.mem_cons_self) rfl
  refine ⟨hnd _ hshard_ne hshard, ?_, hshard_ne⟩
  have hn := name_not_dots (doc.map safeChar) variant hne hv
  show plain (doc.map safeChar ++ '.' :: variant) = true
  unfold plain
  simp only [Bool.and_eq_true, decide_eq_true_eq]
  refine ⟨⟨hn.1, hn.2⟩, List.all_eq_true.mpr ?_⟩
  intro c hc
  rcases List.mem_append.mp hc with h1 | h1
  · exact okc_plain c (hsafe c h1)
  · rcases List.mem_cons.mp h1 with h2 | h2
    · rw [h2]; decide
    · exact okc_plain c (hv c h2)

/-- **SC10 (stored paths).** `rebase` returns only components that pass `plain` (so a row with
a manipulated path – `..`, a separator-free trick, an absolute path – resolves below the cache
root or not at all), and it finds every path `path_for` produced, under whatever root it was
stored. -/
theorem rebase_spec (segs : List (List Char)) :
    (∀ shard name, rebase segs = some (shard, name) → plain shard = true ∧ plain name = true) ∧
      (∀ doc variant rootSegs, variant ≠ [] → (∀ c, c ∈ variant → okc c = true) →
        rebase ((pathFor doc variant).2 :: (pathFor doc variant).1 :: rootSegs) =
          some (pathFor doc variant)) := by
  constructor
  · intro shard name h
    unfold rebase at h
    split at h
    · rename_i n s _
      by_cases hp : (plain n && plain s) = true
      · simp only [hp, ite_true, Option.some.injEq, Prod.mk.injEq] at h
        rw [Bool.and_eq_true] at hp
        rw [← h.1, ← h.2]
        exact ⟨hp.2, hp.1⟩
      · simp [hp] at h
    · cases h
  · intro doc variant rootSegs hne hv
    obtain ⟨h1, h2, _⟩ := path_for_plain doc variant hne hv
    simp [rebase, h1, h2]

/-! ## 4. Resumed downloads -/

/-- The last line of `parse_content_range`: `a <= b && total.is_none_or(|t| b < t)`. -/
def rangeOk (a b : Nat) (total : Option Nat) : Bool :=
  decide (a ≤ b) &&
    (match total with
     | none => true
     | some t => decide (b < t))

/-- `resume_matches`. `cr` = the parsed `Content-Range` (absent or unparsable = `none`),
`etagDiffers` = the answer carries an ETag other than the one of the partial file. -/
def resumeMatches (have_ : Nat) (cr : Option (Nat × Nat × Option Nat)) (etagDiffers : Bool) :
    Option (Option Nat) :=
  match cr with
  | none => none
  | some (a, b, total) =>
    if rangeOk a b total then
      if decide (a ≠ have_) || etagDiffers ||
          (match total with
           | some t => decide (b + 1 ≠ t)
           | none => false) then none
      else some total
    else none

/-- **SC11 (a `206` is only appended if it continues the partial file).** If the answer is
accepted: it starts exactly at the byte after the partial file (no gap, no overlap), it is for
the same version of the file, and when the server states the total size, the answer ends exactly
there. The addition `end + 1` is only evaluated when `end < total`, so it cannot overflow. -/
theorem resume_spec (have_ a b : Nat) (total : Option Nat) (etagDiffers : Bool) (r : Option Nat)
    (h : resumeMatches have_ (some (a, b, total)) etagDiffers = some r) :
    a = have_ ∧ have_ ≤ b ∧ etagDiffers = false ∧ r = total ∧
      (∀ t, total = some t → b + 1 = t ∧ (t < 18446744073709551616 → b + 1 < 18446744073709551616)) := by
  by_cases hok : rangeOk a b total = true
  · have hok' := hok
    unfold rangeOk at hok'
    simp only [Bool.and_eq_true, decide_eq_true_eq] at hok'
    by_cases ha : a = have_
    · subst ha
      cases etagDiffers with
      | true => simp [resumeMatches, hok] at h
      | false =>
        cases total with
        | none =>
          have hc : resumeMatches a (some (a, b, none)) false = some none := by
            simp [resumeMatches, hok]
          rw [hc] at h
          exact ⟨rfl, by omega, rfl, (Option.some.inj h).symm, fun t ht => by cases ht⟩
        | some t =>
          by_cases hb : b + 1 = t
          · have hc : resumeMatches a (some (a, b, some t)) false = some (some t) := by
              simp [resumeMatches, hok, hb]
            rw [hc] at h
            refine ⟨rfl, by omega, rfl, (Option.some.inj h).symm, ?_⟩
            intro t' ht'
            cases ht'
            exact ⟨hb, fun _ => by omega⟩
          · simp [resumeMatches, hok, hb] at h
    · simp [resumeMatches, hok, ha] at h
  · simp [resumeMatches, hok] at h

theorem resume_none (have_ : Nat) (etagDiffers : Bool) : resumeMatches have_ none etagDiffers = none := rfl

/-! ## 5. Room in the cache -/

/-- `u64::MAX`. -/
def U : Nat := 18446744073709551615

/-- `saturating_add`. -/
def satAdd (a b : Nat) : Nat := min (a + b) U

/-- `used.saturating_add(need) <= max`. -/
def fits (max need used : Nat) : Bool := decide (satAdd used need ≤ max)

/-- The loop over `replica.evictable()` (least recently used first). A file is (size, the file
could be deleted). Result: bytes used afterwards, number of files a deletion was tried on. -/
def evict (max need : Nat) : Nat → List (Nat × Bool) → Nat × Nat
  | used, [] => (used, 0)
  | used, f :: fs =>
    if fits max need used then (used, 0)
    else
      let r := evict max need (if f.2 then used - f.1 else used) fs
      (r.1, r.2 + 1)

/-- `make_room`: (Ok, number of files tried). -/
def makeRoom (max need used : Nat) (files : List (Nat × Bool)) : Bool × Nat :=
  if fits max need used then (true, 0)
  else
    let r := evict max need used files
    (fits max need r.1, r.2)

theorem fits_iff (max need used : Nat) (hmax : max < U) :
    fits max need used = true ↔ used + need ≤ max := by
  unfold fits satAdd
  simp only [decide_eq_true_eq]
  omega

theorem evict_le (max need : Nat) : ∀ (fs : List (Nat × Bool)) (used : Nat),
    (evict max need used fs).1 ≤ used
  | [], _ => Nat.le_refl _
  | f :: fs, used => by
    unfold evict
    split
    · exact Nat.le_refl _
    · simp only
      cases hf : f.2 with
      | true =>
        have ih := evict_le max need fs (used - f.1)
        simp only [ite_true]
        omega
      | false =>
        have ih := evict_le max need fs used
        simp only [Bool.false_eq_true, ite_false]
        omega

/-- **SC12 (the size limit holds).** `make_room` answers Ok only if the bytes counted as used
(files, pending deletes, running downloads) plus the new file really fit under the limit – no
saturation can fake it – and the count never grows by evicting. When there is room from the
start, no file is touched. -/
theorem make_room_sound (max need used : Nat) (files : List (Nat × Bool)) (hmax : max < U) :
    ((makeRoom max need used files).1 = true →
        ∃ used', used' ≤ used ∧ used' + need ≤ max) ∧
      (used + need ≤ max → makeRoom max need used files = (true, 0)) := by
  constructor
  · intro h
    unfold makeRoom at h
    split at h
    · rename_i hf
      exact ⟨used, Nat.le_refl _, (fits_iff max need used hmax).mp hf⟩
    · exact ⟨(evict max need used files).1, evict_le max need files used,
        (fits_iff max need _ hmax).mp h⟩
  · intro h
    have hf := (fits_iff max need used hmax).mpr h
    simp [makeRoom, hf]

theorem evict_stops (max need used : Nat) (fs : List (Nat × Bool)) (h : fits max need used = true) :
    evict max need used fs = (used, 0) := by
  cases fs with
  | nil => rfl
  | cons f fs => simp [evict, h]

theorem evict_complete (max need : Nat) (hmax : max < U) : ∀ (fs : List (Nat × Bool)) (used : Nat),
    (∀ f, f ∈ fs → f.2 = true) → used - (fs.map (·.1)).sum + need ≤ max →
    fits max need (evict max need used fs).1 = true
  | [], used, _, h => by
    apply (fits_iff max need _ hmax).mpr
    simpa [evict] using h
  | f :: fs, used, hall, h => by
    unfold evict
    split
    · rename_i hf; exact hf
    · have hf2 : f.2 = true := hall f List.mem_cons_self
      simp only [hf2, ite_true]
      apply evict_complete max need hmax fs (used - f.1) (fun g hg => hall g (List.mem_cons_of_mem _ hg))
      simp only [List.map_cons, List.sum_cons] at h
      omega

/-- **SC13 (eviction is enough when it can be).** If the evictable files can all be deleted and
removing them would make room, `make_room` answers Ok; and it stops deleting as soon as there is
room (`evict_stops`), so no file is removed without need. -/
theorem make_room_complete (max need used : Nat) (files : List (Nat × Bool)) (hmax : max < U)
    (hall : ∀ f, f ∈ files → f.2 = true) (h : used - (files.map (·.1)).sum + need ≤ max) :
    (makeRoom max need used files).1 = true := by
  unfold makeRoom
  split
  · rfl
  · exact evict_complete max need hmax files used hall h

end PaperRustProof.SyncClient

#print axioms PaperRustProof.SyncClient.Finding.bootstrap_never_completes
#print axioms PaperRustProof.SyncClient.bootstrap_completes
#print axioms PaperRustProof.SyncClient.restart_rule
#print axioms PaperRustProof.SyncClient.restart_cursor_accepted
#print axioms PaperRustProof.SyncClient.apply_page_spec
#print axioms PaperRustProof.SyncClient.replay_is_harmless
#print axioms PaperRustProof.SyncClient.page_revision
#print axioms PaperRustProof.SyncClient.detail_never_stale
#print axioms PaperRustProof.SyncClient.reconcile_spec
#print axioms PaperRustProof.SyncClient.plain_is_safe
#print axioms PaperRustProof.SyncClient.path_for_plain
#print axioms PaperRustProof.SyncClient.rebase_spec
#print axioms PaperRustProof.SyncClient.resume_spec
#print axioms PaperRustProof.SyncClient.make_room_sound
#print axioms PaperRustProof.SyncClient.evict_stops
#print axioms PaperRustProof.SyncClient.make_room_complete
