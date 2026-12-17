/-
  pl-sync: the change feed read by sync clients (cursor, page cut, kinds).

  Rust modelled (crates/pl-sync/src/lib.rs):
  * `Kind::code`, `Kind::from_code`
  * `Bounds::last_seq`, `Bounds::upper`, `Bounds::check`
  * `changes` (the query `seq > $1 AND kind = ANY($2) ORDER BY seq LIMIT limit + 1`, the loop that
    drops rows of unknown kinds, `has_more`, `next_cursor`) with the helper `page_cut`
  * `paperrust_sync_retention` (migrations/0003): `min_cursor = greatest(min_cursor, mx)`
  * section 4 (fix of finding S-2): `Bounds::check(after, floor)`, the bootstrap continuation
    cursor `c3.<tag>.<seq>.<floor>` (pl-domain `format_feed_page_cursor`), and a model over time
    (writes, retention, pages of one client) proving that a client following server cursors from
    a bootstrap misses no change and meets a 410 only after `min_cursor` rose

  Modelling assumptions:
  * `paperrust_sync_log` is a list of rows ordered by `seq` (primary key, so strictly ascending);
    the SQL query is `filter` + `take`. The snapshot is fixed during one call (REPEATABLE READ).
  * `Bounds.logMax` is `max(seq)` of that log: no row has a larger `seq`.
  * `seq` and the kind code are integers (`i64`, `i16`): no arithmetic is done on them, so
    overflow is not a subject.
  * The limit is the clamped one (`1..=1000`), a natural number > 0 where a theorem needs it.
  * Not modelled: the sequencer (which transaction gets which `seq`: visibility order is argued in
    the SQL comments, concurrency belongs to a model checker), triggers, `rebuild`, the permission
    filter of pl-api-v2, the cursor text format (`c1.<seq>`), long poll.
-/

namespace PaperRustProof.Sync

/-! ## 1. Kinds -/

inductive Kind where
  | document | tag | correspondent | documentType | storagePath | customField | savedView | user | group
deriving DecidableEq, Repr

/-- `Kind::ALL`. -/
def Kind.all : List Kind :=
  [.document, .tag, .correspondent, .documentType, .storagePath, .customField, .savedView, .user, .group]

/-- `Kind::code` (`#[repr(i16)]`). -/
def Kind.code : Kind → Int
  | .document => 1 | .tag => 2 | .correspondent => 3 | .documentType => 4 | .storagePath => 5
  | .customField => 6 | .savedView => 7 | .user => 8 | .group => 9

/-- `Kind::from_code`. -/
def Kind.fromCode (c : Int) : Option Kind := Kind.all.find? (fun k => k.code == c)

/-- **S1.** The code of every kind is read back as that kind (stable numbering). -/
theorem kind_roundtrip (k : Kind) : Kind.fromCode k.code = some k := by
  cases k <;> rfl

/-- **S1.** A code is accepted only if it is the code of the kind returned, and such codes are
exactly 1 … 9: every other number in the log is "unknown kind". -/
theorem kind_code_exact (c : Int) (k : Kind) (h : Kind.fromCode c = some k) :
    k.code = c ∧ 1 ≤ c ∧ c ≤ 9 := by
  have hp := List.find?_some h
  have hc : k.code = c := by simpa using hp
  subst hc
  refine ⟨rfl, ?_⟩
  cases k <;> decide

/-! ## 2. Cursor bounds -/

structure Bounds where
  /-- `min_cursor` -/
  minCursor : Int
  /-- highest `seq` still in the log (0 = empty) -/
  logMax : Int
  /-- highest value the sequence ever handed out -/
  seqUpper : Int

/-- `Bounds::last_seq`. -/
def Bounds.lastSeq (b : Bounds) : Int := max b.logMax b.minCursor

/-- `Bounds::upper`. -/
def Bounds.upper (b : Bounds) : Int := max b.seqUpper b.lastSeq

/-- `Bounds::check`: `true` = accepted, `false` = `CursorExpired`. -/
def Bounds.check (b : Bounds) : Option Int → Bool
  | some c => !(decide (c < b.minCursor) || decide (c > b.upper))
  | none => true

/-- **S2.** A cursor is accepted exactly if it lies between `min_cursor` and the highest value
this database can have handed out; a request without cursor is always accepted. -/
theorem check_spec (b : Bounds) (c : Int) :
    b.check (some c) = true ↔ (b.minCursor ≤ c ∧ c ≤ b.upper) := by
  unfold Bounds.check
  by_cases h1 : c < b.minCursor
  · simp [h1] <;> omega
  · by_cases h2 : c > b.upper
    · simp [h1, h2] <;> omega
    · simp [h1, h2] <;> omega

theorem check_none (b : Bounds) : b.check none = true := rfl

/-- **S2.** The end of the feed that is handed out is never below `min_cursor` (PR-165) and is
itself an accepted cursor. -/
theorem end_cursor_valid (b : Bounds) :
    b.minCursor ≤ b.lastSeq ∧ b.check (some b.lastSeq) = true := by
  have h : b.minCursor ≤ b.lastSeq := by unfold Bounds.lastSeq; omega
  refine ⟨h, (check_spec b b.lastSeq).mpr ⟨h, ?_⟩⟩
  unfold Bounds.upper; omega

/-- `paperrust_sync_retention`: `min_cursor = greatest(min_cursor, mx)` when tombstones were
removed (`mx` = largest removed `seq`), unchanged otherwise. -/
def retentionMin (minCursor : Int) : Option Int → Int
  | some mx => max minCursor mx
  | none => minCursor

/-- **S3.** Retention never lowers `min_cursor`, and afterwards it is at least the `seq` of every
removed tombstone: a client that has not seen a removed tombstone (cursor below it) is refused. -/
theorem retention_min_cursor (minCursor : Int) (removed : Option Int) (c : Int) :
    minCursor ≤ retentionMin minCursor removed ∧
      (∀ mx, removed = some mx → c < mx →
        Bounds.check ⟨retentionMin minCursor removed, 0, 0⟩ (some c) = false) := by
  constructor
  · cases removed with
    | none => exact Int.le_refl _
    | some mx =>
      show minCursor ≤ max minCursor mx
      omega
  · intro mx hr hc
    subst hr
    have hlt : c < max minCursor mx := by omega
    simp [Bounds.check, retentionMin, hlt]

/-! ## 3. One page of the feed -/

structure Row where
  seq : Int
  /-- kind code as stored (`smallint`) -/
  kind : Int
deriving DecidableEq, Repr

/-- `WHERE seq > $1 AND ($2 IS NULL OR kind = ANY($2))`. -/
def wanted (cursor : Int) (kinds : Option (List Int)) (r : Row) : Bool :=
  decide (cursor < r.seq) &&
    (match kinds with
     | none => true
     | some ks => ks.contains r.kind)

/-- All rows of the log the query selects, in `seq` order. -/
def sel (log : List Row) (cursor : Int) (kinds : Option (List Int)) : List Row :=
  log.filter (wanted cursor kinds)

/-- The rows the query returns: `… ORDER BY seq LIMIT limit + 1`. -/
def readRows (log : List Row) (cursor : Int) (kinds : Option (List Int)) (limit : Nat) : List Row :=
  (sel log cursor kinds).take (limit + 1)

/-- The loop `let Some(kind) = Kind::from_code(code) else { continue }`. -/
def keep (rows : List Row) : List Row := rows.filter (fun r => (Kind.fromCode r.kind).isSome)

/-- `slice.last().copied().unwrap_or(d)` on the `seq` values. -/
def lastD : List Int → Int → Int
  | [], d => d
  | x :: t, _ => lastD t x

structure Page where
  changes : List Row
  nextCursor : Int
  hasMore : Bool

namespace Finding

/-- `changes` before the fix: `has_more` and the cursor were computed from the rows **kept**
after dropping unknown kinds. -/
def changesOld (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int)) : Page :=
  let out := keep (readRows log cursor kinds limit)
  if limit < out.length then
    { changes := out.take limit, hasMore := true, nextCursor := lastD ((out.take limit).map (·.seq)) cursor }
  else
    { changes := out, hasMore := false, nextCursor := max b.lastSeq cursor }

/-- **Finding S-1.** Log: seq 1 (tag), seq 2 (kind code 10, written by a newer version), seq 3
(tag). A client reads with limit 1 from cursor 0. The query returns rows 1 and 2; row 2 is
dropped, one row is left, so the page claimed to be the last one and moved the cursor to the end
of the feed (3). Row 3 was never read and is never delivered: the change is lost. -/
theorem unknown_kind_ends_the_feed_early :
    let log := [⟨1, 2⟩, ⟨2, 10⟩, ⟨3, 2⟩]
    let p := changesOld log ⟨0, 3, 3⟩ 0 1 none
    p.hasMore = false ∧ p.nextCursor = 3 ∧ p.changes = [⟨1, 2⟩] ∧
      (⟨3, 2⟩ : Row) ∈ log ∧ (⟨3, 2⟩ : Row) ∉ p.changes := by
  decide

end Finding

/-- `page_cut` (after the fix): decided on the rows **read**. Returns (rows of the page, more
follow, cursor after the page). -/
def pageCut (read : List Int) (limit : Nat) (cursor lastSeq : Int) : Nat × Bool × Int :=
  if limit < read.length then (limit, true, lastD (read.take limit) cursor)
  else (read.length, false, max lastSeq cursor)

def cutOf (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int)) : Nat × Bool × Int :=
  pageCut ((readRows log cursor kinds limit).map (·.seq)) limit cursor b.lastSeq

/-- `changes` (after the fix) for the cursor value `after.unwrap_or(0)`. -/
def changesFrom (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int)) : Page :=
  { changes := keep ((readRows log cursor kinds limit).take (cutOf log b cursor limit kinds).1)
    hasMore := (cutOf log b cursor limit kinds).2.1
    nextCursor := (cutOf log b cursor limit kinds).2.2 }

/-! ### List lemmas -/

theorem take_take_succ {α : Type} : ∀ (l : List α) (n : Nat), (l.take (n + 1)).take n = l.take n
  | [], n => by simp
  | _ :: _, 0 => by simp
  | a :: t, n + 1 => by simp [take_take_succ t n]

theorem map_take' {α β : Type} (f : α → β) : ∀ (l : List α) (n : Nat), (l.map f).take n = (l.take n).map f
  | [], n => by simp
  | _ :: _, 0 => by simp
  | a :: t, n + 1 => by simp only [List.map_cons, List.take_succ_cons, map_take' f t n]

/-- `lastD` on the `seq` column is the `seq` of the last row. -/
def lastSeqD : List Row → Int → Int
  | [], d => d
  | r :: t, _ => lastSeqD t r.seq

theorem lastD_map : ∀ (l : List Row) (d : Int), lastD (l.map (·.seq)) d = lastSeqD l d
  | [], _ => rfl
  | r :: t, _ => lastD_map t r.seq

theorem lastSeqD_cases : ∀ (l : List Row) (d : Int),
    (l = [] ∧ lastSeqD l d = d) ∨ ∃ x, x ∈ l ∧ lastSeqD l d = x.seq
  | [], _ => Or.inl ⟨rfl, rfl⟩
  | r :: t, d => by
    have hdef : lastSeqD (r :: t) d = lastSeqD t r.seq := rfl
    rw [hdef]
    rcases lastSeqD_cases t r.seq with ⟨_, h⟩ | ⟨x, hx, h⟩
    · exact Or.inr ⟨r, List.mem_cons_self, h⟩
    · exact Or.inr ⟨x, List.mem_cons_of_mem _ hx, h⟩

/-- In a list ordered by `seq` the last row has the largest `seq`. -/
theorem le_lastSeqD : ∀ (l : List Row) (d : Int), l.Pairwise (fun a b => a.seq < b.seq) →
    ∀ r, r ∈ l → r.seq ≤ lastSeqD l d
  | [], _, _, r, hr => by cases hr
  | a :: t, d, hs, r, hr => by
    have hdef : lastSeqD (a :: t) d = lastSeqD t a.seq := rfl
    rw [hdef]
    have hp := List.pairwise_cons.mp hs
    rcases lastSeqD_cases t a.seq with ⟨ht, h⟩ | ⟨x, hx, h⟩
    · subst ht
      have hra : r = a := by simpa using hr
      rw [h, hra]
      exact Int.le_refl _
    · rcases List.mem_cons.mp hr with h1 | h1
      · have hlt := hp.1 x hx
        rw [h, h1]
        omega
      · exact le_lastSeqD t a.seq hp.2 r h1

/-- A row of an ordered list is among the first `n`, or comes after all of them. -/
theorem mem_take_or_gt (m : List Row) (hs : m.Pairwise (fun a b => a.seq < b.seq)) (n : Nat) (r : Row)
    (hr : r ∈ m) : r ∈ m.take n ∨ ∀ x, x ∈ m.take n → x.seq < r.seq := by
  have e := List.take_append_drop n m
  have hs' : (m.take n ++ m.drop n).Pairwise (fun a b => a.seq < b.seq) := by rw [e]; exact hs
  have hr' : r ∈ m.take n ++ m.drop n := by rw [e]; exact hr
  rcases List.mem_append.mp hr' with h1 | h2
  · exact Or.inl h1
  · exact Or.inr (fun x hx => (List.pairwise_append.mp hs').2.2 x hx r h2)

theorem sel_sorted (log : List Row) (cursor : Int) (kinds : Option (List Int))
    (hs : log.Pairwise (fun a b => a.seq < b.seq)) :
    (sel log cursor kinds).Pairwise (fun a b => a.seq < b.seq) :=
  hs.sublist List.filter_sublist

theorem mem_sel (log : List Row) (cursor : Int) (kinds : Option (List Int)) (r : Row) :
    r ∈ sel log cursor kinds ↔ (r ∈ log ∧ wanted cursor kinds r = true) := by
  unfold sel; exact List.mem_filter

theorem wanted_gt (cursor : Int) (kinds : Option (List Int)) (r : Row) (h : wanted cursor kinds r = true) :
    cursor < r.seq := by
  unfold wanted at h
  simp only [Bool.and_eq_true, decide_eq_true_eq] at h
  exact h.1

/-! ### The two shapes of a page -/

theorem cutOf_more (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int))
    (h : limit < (sel log cursor kinds).length) :
    cutOf log b cursor limit kinds = (limit, true, lastSeqD ((sel log cursor kinds).take limit) cursor) := by
  have hl : limit < (((sel log cursor kinds).take (limit + 1)).map (·.seq)).length := by
    rw [List.length_map, List.length_take]; omega
  unfold cutOf pageCut readRows
  rw [ite_eq_left hl, map_take', take_take_succ, lastD_map]

theorem cutOf_last (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int))
    (h : ¬ limit < (sel log cursor kinds).length) :
    cutOf log b cursor limit kinds = ((sel log cursor kinds).length, false, max b.lastSeq cursor) := by
  have ht : (sel log cursor kinds).take (limit + 1) = sel log cursor kinds :=
    List.take_of_length_le (by omega)
  unfold cutOf pageCut readRows
  rw [ht, List.length_map, ite_eq_right h]

theorem changes_more (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int))
    (h : limit < (sel log cursor kinds).length) :
    changesFrom log b cursor limit kinds =
      { changes := keep ((sel log cursor kinds).take limit), hasMore := true,
        nextCursor := lastSeqD ((sel log cursor kinds).take limit) cursor } := by
  unfold changesFrom
  rw [cutOf_more log b cursor limit kinds h]
  simp only [readRows, take_take_succ]

theorem changes_last (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int))
    (h : ¬ limit < (sel log cursor kinds).length) :
    changesFrom log b cursor limit kinds =
      { changes := keep (sel log cursor kinds), hasMore := false, nextCursor := max b.lastSeq cursor } := by
  have ht : (sel log cursor kinds).take (limit + 1) = sel log cursor kinds :=
    List.take_of_length_le (by omega)
  unfold changesFrom
  rw [cutOf_last log b cursor limit kinds h]
  simp only [readRows, ht, List.take_length]

/-! ### Main theorems about a page -/

/-- **S4 (nothing twice, nothing foreign).** Every entry of a page is a row of the log that the
query selects (after the cursor, of a requested kind), has a known kind, and lies at or below the
cursor handed out with the page. -/
theorem page_rows_spec (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int))
    (hs : log.Pairwise (fun a b => a.seq < b.seq)) (hmax : ∀ r, r ∈ log → r.seq ≤ b.logMax)
    (r : Row) (hr : r ∈ (changesFrom log b cursor limit kinds).changes) :
    r ∈ log ∧ wanted cursor kinds r = true ∧ (Kind.fromCode r.kind).isSome = true ∧
      cursor < r.seq ∧ r.seq ≤ (changesFrom log b cursor limit kinds).nextCursor := by
  by_cases h : limit < (sel log cursor kinds).length
  · rw [changes_more log b cursor limit kinds h] at hr ⊢
    simp only [keep] at hr
    obtain ⟨hrt, hk⟩ := List.mem_filter.mp hr
    obtain ⟨hlog, hw⟩ := (mem_sel log cursor kinds r).mp (List.mem_of_mem_take hrt)
    refine ⟨hlog, hw, hk, wanted_gt cursor kinds r hw, ?_⟩
    exact le_lastSeqD _ cursor ((sel_sorted log cursor kinds hs).sublist (List.take_sublist _ _)) r hrt
  · rw [changes_last log b cursor limit kinds h] at hr ⊢
    simp only [keep] at hr
    obtain ⟨hrt, hk⟩ := List.mem_filter.mp hr
    obtain ⟨hlog, hw⟩ := (mem_sel log cursor kinds r).mp hrt
    refine ⟨hlog, hw, hk, wanted_gt cursor kinds r hw, ?_⟩
    have h1 := hmax r hlog
    show r.seq ≤ max b.lastSeq cursor
    unfold Bounds.lastSeq
    omega

/-- **S5 (no change lost).** Every row of the log that the query selects, has a known kind and
lies at or below the cursor handed out with the page is in the page. Together with S4: the page
is exactly the selected, known rows in `(cursor, next_cursor]`, so a client that continues at
`next_cursor` has skipped nothing. -/
theorem no_change_lost (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int))
    (hs : log.Pairwise (fun a b => a.seq < b.seq)) (hl : 0 < limit)
    (r : Row) (hlog : r ∈ log) (hw : wanted cursor kinds r = true)
    (hk : (Kind.fromCode r.kind).isSome = true)
    (hle : r.seq ≤ (changesFrom log b cursor limit kinds).nextCursor) :
    r ∈ (changesFrom log b cursor limit kinds).changes := by
  have hsel : r ∈ sel log cursor kinds := (mem_sel log cursor kinds r).mpr ⟨hlog, hw⟩
  by_cases h : limit < (sel log cursor kinds).length
  · rw [changes_more log b cursor limit kinds h] at hle ⊢
    simp only [keep]
    rcases mem_take_or_gt _ (sel_sorted log cursor kinds hs) limit r hsel with h1 | h2
    · exact List.mem_filter.mpr ⟨h1, hk⟩
    · exfalso
      rcases lastSeqD_cases ((sel log cursor kinds).take limit) cursor with ⟨he, _⟩ | ⟨x, hx, hxe⟩
      · have hlen : ((sel log cursor kinds).take limit).length = min limit (sel log cursor kinds).length :=
          List.length_take
        rw [he] at hlen
        have h0 : ([] : List Row).length = 0 := rfl
        omega
      · have hlt := h2 x hx
        simp only [hxe] at hle
        omega
  · rw [changes_last log b cursor limit kinds h]
    simp only [keep]
    exact List.mem_filter.mpr ⟨hsel, hk⟩

/-- **S6 (cursor monotonic).** The cursor handed out is never behind the one received; when the
page announces more, it is strictly ahead (the client makes progress, no endless loop). -/
theorem cursor_monotonic (log : List Row) (b : Bounds) (cursor : Int) (limit : Nat) (kinds : Option (List Int))
    (hl : 0 < limit) :
    cursor ≤ (changesFrom log b cursor limit kinds).nextCursor ∧
      ((changesFrom log b cursor limit kinds).hasMore = true →
        cursor < (changesFrom log b cursor limit kinds).nextCursor) := by
  by_cases h : limit < (sel log cursor kinds).length
  · rw [changes_more log b cursor limit kinds h]
    have hgt : cursor < lastSeqD ((sel log cursor kinds).take limit) cursor := by
      rcases lastSeqD_cases ((sel log cursor kinds).take limit) cursor with ⟨he, _⟩ | ⟨x, hx, hxe⟩
      · have hlen : ((sel log cursor kinds).take limit).length = min limit (sel log cursor kinds).length :=
          List.length_take
        rw [he] at hlen
        have h0 : ([] : List Row).length = 0 := rfl
        omega
      · rw [hxe]
        exact wanted_gt cursor kinds x ((mem_sel log cursor kinds x).mp (List.mem_of_mem_take hx)).2
    exact ⟨Int.le_of_lt hgt, fun _ => hgt⟩
  · rw [changes_last log b cursor limit kinds h]
    refine ⟨?_, fun hm => ?_⟩
    · show cursor ≤ max b.lastSeq cursor
      omega
    · cases hm

/-- **S7 (end of the feed).** A page that announces no more entries contains every selected row
of a known kind after the cursor; its cursor is at least the highest `seq` of the log and at
least `min_cursor`, and it is accepted on the next request if the cursor received was. -/
theorem last_page_complete (log : List Row) (b : Bounds) (after : Option Int) (limit : Nat)
    (kinds : Option (List Int)) (h0 : 0 ≤ b.minCursor) (hok : b.check after = true)
    (hmore : (changesFrom log b (after.getD 0) limit kinds).hasMore = false) :
    (∀ r, r ∈ log → wanted (after.getD 0) kinds r = true → (Kind.fromCode r.kind).isSome = true →
        r ∈ (changesFrom log b (after.getD 0) limit kinds).changes) ∧
      b.logMax ≤ (changesFrom log b (after.getD 0) limit kinds).nextCursor ∧
      b.check (some (changesFrom log b (after.getD 0) limit kinds).nextCursor) = true := by
  by_cases h : limit < (sel log (after.getD 0) kinds).length
  · rw [changes_more log b _ limit kinds h] at hmore
    cases hmore
  · rw [changes_last log b _ limit kinds h]
    refine ⟨fun r hlog hw hk => ?_, ?_, ?_⟩
    · simp only [keep]
      exact List.mem_filter.mpr ⟨(mem_sel log _ kinds r).mpr ⟨hlog, hw⟩, hk⟩
    · show b.logMax ≤ max b.lastSeq (after.getD 0)
      unfold Bounds.lastSeq; omega
    · have hc : b.minCursor ≤ after.getD 0 ∨ after = none := by
        cases after with
        | none => exact Or.inr rfl
        | some c => exact Or.inl ((check_spec b c).mp hok).1
      have hu : after.getD 0 ≤ b.upper := by
        cases after with
        | none =>
          show (0 : Int) ≤ b.upper
          unfold Bounds.upper Bounds.lastSeq; omega
        | some c => exact ((check_spec b c).mp hok).2
      apply (check_spec b _).mpr
      show b.minCursor ≤ max b.lastSeq (after.getD 0) ∧ max b.lastSeq (after.getD 0) ≤ b.upper
      have hlu : b.lastSeq ≤ b.upper := by unfold Bounds.upper; omega
      have hml : b.minCursor ≤ b.lastSeq := by unfold Bounds.lastSeq; omega
      omega

/-- **S8 (never applied twice).** Two consecutive pages (the second requested with the cursor of
the first, the log may have grown in between) have no entry with the same `seq` in common: what
the first page delivered is at or below its cursor, what the second delivers is above it. -/
theorem consecutive_pages_disjoint (log log' : List Row) (b b' : Bounds) (cursor : Int) (limit limit' : Nat)
    (kinds kinds' : Option (List Int))
    (hs : log.Pairwise (fun a b => a.seq < b.seq)) (hmax : ∀ r, r ∈ log → r.seq ≤ b.logMax)
    (hs' : log'.Pairwise (fun a b => a.seq < b.seq)) (hmax' : ∀ r, r ∈ log' → r.seq ≤ b'.logMax)
    (r r' : Row) (hr : r ∈ (changesFrom log b cursor limit kinds).changes)
    (hr' : r' ∈ (changesFrom log' b' (changesFrom log b cursor limit kinds).nextCursor limit' kinds').changes) :
    r.seq < r'.seq := by
  have h1 := (page_rows_spec log b cursor limit kinds hs hmax r hr).2.2.2.2
  have h2 := (page_rows_spec log' b' _ limit' kinds' hs' hmax' r' hr').2.2.2.1
  omega

/-- The input of finding S-1 on the fixed code: the page ends at row 1 and announces more; the
next page starts after 1 and reaches row 3. -/
theorem finding_input_fixed :
    let log : List Row := [⟨1, 2⟩, ⟨2, 10⟩, ⟨3, 2⟩]
    let p := changesFrom log ⟨0, 3, 3⟩ 0 1 none
    p.hasMore = true ∧ p.nextCursor = 1 ∧ p.changes = [⟨1, 2⟩] := by
  decide

namespace Finding

/-- **Finding S-2 (fixed, see section 4).** The log holds one entry per object, so entries older
than the last removed tombstone lie below `min_cursor`. Log: seq 1, 2, 3 (tags); retention removed
the tombstone with seq 5, `min_cursor = 5`. A new client starts without cursor and limit 1: the
first page hands out cursor 1 with "more follow" – and before the fix that cursor was refused by
`Bounds::check` on the very next request (`410`). A client that restarts without cursor gets the
same page and the same cursor again (`changesFrom` is a function of the log): 410 forever. -/
theorem bootstrap_cursor_is_refused :
    let b : Bounds := ⟨5, 3, 5⟩
    let p := changesFrom [⟨1, 2⟩, ⟨2, 2⟩, ⟨3, 2⟩] b 0 1 none
    b.check none = true ∧ p.hasMore = true ∧ p.nextCursor = 1 ∧ b.check (some p.nextCursor) = false := by
  decide

end Finding

/-! ## 4. Bootstrap continuation cursors (fix of finding S-2)

Rust: `Bounds::check(after, floor)` and `changes_with_floor` (crates/pl-sync/src/lib.rs),
`format_feed_page_cursor` / `parse_feed_cursor_any` (`c3.<tag>.<seq>.<floor>`,
crates/pl-domain/src/repo.rs), the handler `changes` (crates/pl-api-v2/src/sync.rs).
-/

/-- `Bounds::check` after the fix of S-2 for a cursor `c` that may carry a `floor`
(`c3.<tag>.<seq>.<floor>`): accepted if `min_cursor ≤ c`, or if the floor is still current
(`min_cursor ≤ floor ≤ upper`); never beyond `upper`. -/
def acceptCursor (minCursor upper c : Int) : Option Int → Bool
  | none => decide (minCursor ≤ c) && decide (c ≤ upper)
  | some f => (decide (minCursor ≤ c) || (decide (minCursor ≤ f) && decide (f ≤ upper))) && decide (c ≤ upper)

/-- The cursor handed out with a page (`format_feed_page_cursor`): it carries the page's
`min_cursor` as floor exactly when it lies below it. -/
def issue (minCursor c : Int) : Int × Option Int :=
  if c < minCursor then (c, some minCursor) else (c, none)

/-- A cursor handed out with floor `m` (`m ≤ upper`, `c ≤ upper`) is accepted exactly while
`min_cursor ≤ max m c`. -/
theorem accept_issue_iff (minC upper m c : Int) (hm : m ≤ upper) (hc : c ≤ upper) :
    acceptCursor minC upper (issue m c).1 (issue m c).2 = true ↔ minC ≤ max m c := by
  unfold issue
  by_cases h : c < m
  · rw [ite_eq_left h]
    simp only [acceptCursor, Bool.and_eq_true, Bool.or_eq_true, decide_eq_true_eq]
    omega
  · rw [ite_eq_right h]
    simp only [acceptCursor, Bool.and_eq_true, decide_eq_true_eq]
    omega

/-- `Bounds::check(after, floor)`. -/
def Bounds.checkFloor (b : Bounds) : Option Int → Option Int → Bool
  | none, _ => true
  | some c, fl => acceptCursor b.minCursor b.upper c fl

/-- **S9 (old cursors unchanged).** A cursor without floor (`c1.`, `c2.`, every cursor stored by
a client before the fix) is judged exactly as before. -/
theorem checkFloor_plain (b : Bounds) (after : Option Int) : b.checkFloor after none = b.check after := by
  cases after with
  | none => rfl
  | some c =>
    simp only [Bounds.checkFloor, acceptCursor, Bounds.check]
    by_cases h1 : b.minCursor ≤ c <;> by_cases h2 : c ≤ b.upper <;>
      simp [h1, h2] <;> omega

/-- **S9.** The input of finding S-2 on the fixed code: the first page hands out cursor 1 with the
floor 5 (`c3.<tag>.1.5`), and that cursor is accepted on the next request. -/
theorem finding_s2_input_fixed :
    let b : Bounds := ⟨5, 3, 5⟩
    let p := changesFrom [⟨1, 2⟩, ⟨2, 2⟩, ⟨3, 2⟩] b 0 1 none
    issue b.minCursor p.nextCursor = (1, some 5) ∧ b.checkFloor (some 1) (some 5) = true := by
  decide

/-! ### A client following server cursors

A model over time with the compacted log (one row per object), writes, retention and the pages
of one client. A page from cursor `c` to `c'` delivers exactly the rows with `c < seq ≤ c'`
(that is S4 + S5 for `changesFrom`, here for all kinds and known kinds), `c ≤ c'` (S6) and
`c' ≤ upper`; the last page reaches every row (S7). Retention removes any set of tombstones and
sets `min_cursor` to at least every removed `seq` and never lower (S3; the real rule
`greatest(min_cursor, max removed)` is one instance). New rows get `seq = upper + 1`. -/

namespace Boot

/-- A log row: object, `seq`, tombstone flag (`op = 'd'`). -/
structure Entry where
  obj : Nat
  seq : Int
  del : Bool
deriving DecidableEq, Repr

/-- What a row tells a replica: a live object at revision `seq`, or absent. -/
def view (r : Entry) : Option Int := if r.del then none else some r.seq

/-- Server state: the compacted log, `min_cursor`, the sequence value (`upper`). -/
structure Server where
  log : List Entry
  minCursor : Int
  upper : Int

/-- One row per object (primary key `(kind, local_id)`), `0 < seq ≤ upper`, `0 ≤ min_cursor ≤ upper`. -/
def Server.WF (s : Server) : Prop :=
  (∀ r, r ∈ s.log → ∀ r', r' ∈ s.log → r.obj = r'.obj → r = r') ∧
  (∀ r, r ∈ s.log → 0 < r.seq ∧ r.seq ≤ s.upper) ∧ 0 ≤ s.minCursor ∧ s.minCursor ≤ s.upper

/-- The server's state of object `o` in the replica's terms. -/
def serverView (log : List Entry) (o : Nat) : Option Int :=
  match log.find? (fun r => r.obj == o) with
  | some r => view r
  | none => none

/-- A write (upsert or delete): the object's row is replaced by a row with the next `seq`. -/
def Server.write (s : Server) (o : Nat) (d : Bool) : Server :=
  { log := s.log.filter (fun r => r.obj != o) ++ [⟨o, s.upper + 1, d⟩], minCursor := s.minCursor, upper := s.upper + 1 }

/-- Retention: removes the tombstones selected by `p`, `min_cursor := m'`. -/
def Server.retain (s : Server) (p : Entry → Bool) (m' : Int) : Server :=
  { log := s.log.filter (fun r => !(p r && r.del)), minCursor := m', upper := s.upper }

/-- `paperrust_sync_retention`: `min_cursor` never lower, and at least every removed `seq`. -/
def RetainOk (s : Server) (p : Entry → Bool) (m' : Int) : Prop :=
  s.minCursor ≤ m' ∧ m' ≤ s.upper ∧ ∀ r, r ∈ s.log → p r = true → r.del = true → r.seq ≤ m'

abbrev Replica := Nat → Option Int

def inWin (c c' : Int) (o : Nat) (r : Entry) : Bool :=
  r.obj == o && decide (c < r.seq) && decide (r.seq ≤ c')

/-- The client applies a page: every row with `c < seq ≤ c'` (S4, S5). -/
def applyWin (log : List Entry) (c c' : Int) (rep : Replica) : Replica := fun o =>
  match log.find? (inWin c c' o) with
  | some r => view r
  | none => rep o

/-- Invariant of a client at cursor `c` whose cursor chain has floor `m`: rows up to `c` are
mirrored, objects without row are absent, and an object the replica holds whose row lies above
`c` has a row above `m` (it changed after it was delivered). -/
def Inv (s : Server) (rep : Replica) (c m : Int) : Prop :=
  (∀ r, r ∈ s.log → r.seq ≤ c → rep r.obj = view r) ∧
  (∀ o, (∀ r, r ∈ s.log → r.obj ≠ o) → rep o = none) ∧
  (∀ r, r ∈ s.log → c < r.seq → rep r.obj ≠ none → m < r.seq)

theorem find_some {α : Type} (p : α → Bool) : ∀ (l : List α) (a : α), l.find? p = some a → a ∈ l ∧ p a = true
  | [], _, h => by simp at h
  | x :: t, a, h => by
    cases hx : p x
    · simp only [List.find?, hx] at h
      have := find_some p t a h
      exact ⟨List.mem_cons_of_mem _ this.1, this.2⟩
    · simp only [List.find?, hx, Option.some.injEq] at h
      subst h
      exact ⟨List.mem_cons_self, hx⟩

theorem find_none {α : Type} (p : α → Bool) : ∀ (l : List α), l.find? p = none → ∀ x, x ∈ l → p x = false
  | [], _, _, hx => by cases hx
  | y :: t, h, x, hx => by
    cases hy : p y
    · simp only [List.find?, hy] at h
      rcases List.mem_cons.mp hx with e | e
      · subst e; exact hy
      · exact find_none p t h x e
    · simp only [List.find?, hy] at h
      cases h

theorem view_del (r : Entry) (h : r.del = true) : view r = none := by simp [view, h]

theorem wf_write (s : Server) (o : Nat) (d : Bool) (hs : s.WF) : (s.write o d).WF := by
  obtain ⟨hu, hb, h0, hmu⟩ := hs
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro r hr r' hr' he
    simp only [Server.write, List.mem_append, List.mem_filter, List.mem_singleton, bne_iff_ne, ne_eq] at hr hr'
    rcases hr with ⟨hr1, hr2⟩ | hr <;> rcases hr' with ⟨hr1', hr2'⟩ | hr'
    · exact hu r hr1 r' hr1' he
    · subst hr'; exact absurd he hr2
    · subst hr; exact absurd he.symm hr2'
    · rw [hr, hr']
  · intro r hr
    simp only [Server.write, List.mem_append, List.mem_filter, List.mem_singleton] at hr
    rcases hr with ⟨hr1, _⟩ | hr
    · have := hb r hr1; show 0 < r.seq ∧ r.seq ≤ s.upper + 1; omega
    · subst hr; show 0 < s.upper + 1 ∧ s.upper + 1 ≤ s.upper + 1; omega
  · exact h0
  · show s.minCursor ≤ s.upper + 1; omega

theorem wf_retain (s : Server) (p : Entry → Bool) (m' : Int) (hs : s.WF) (hr : RetainOk s p m') :
    (s.retain p m').WF := by
  obtain ⟨hu, hb, h0, hmu⟩ := hs
  obtain ⟨h1, h2, _⟩ := hr
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro r hr r' hr' he
    simp only [Server.retain, List.mem_filter] at hr hr'
    exact hu r hr.1 r' hr'.1 he
  · intro r hr
    simp only [Server.retain, List.mem_filter] at hr
    exact hb r hr.1
  · show 0 ≤ m'; omega
  · exact h2

theorem inv_write (s : Server) (rep : Replica) (c m : Int) (o : Nat) (d : Bool)
    (hc : c ≤ s.upper) (hm : m ≤ s.upper) (hi : Inv s rep c m) : Inv (s.write o d) rep c m := by
  obtain ⟨i1, i2, i3⟩ := hi
  refine ⟨?_, ?_, ?_⟩
  · intro r hr hle
    simp only [Server.write, List.mem_append, List.mem_filter, List.mem_singleton] at hr
    rcases hr with ⟨hr1, _⟩ | hr
    · exact i1 r hr1 hle
    · subst hr; simp only at hle; omega
  · intro o' hno
    apply i2 o'
    intro r hr he
    have hne : o ≠ o' := by
      intro e
      apply hno ⟨o, s.upper + 1, d⟩ (by simp [Server.write])
      exact e
    apply hno r _ he
    simp only [Server.write, List.mem_append, List.mem_filter, bne_iff_ne, ne_eq]
    left
    refine ⟨hr, ?_⟩
    rw [he]; exact fun e => hne e.symm
  · intro r hr hlt hne
    simp only [Server.write, List.mem_append, List.mem_filter, List.mem_singleton] at hr
    rcases hr with ⟨hr1, _⟩ | hr
    · exact i3 r hr1 hlt hne
    · subst hr; show m < s.upper + 1; omega

theorem inv_retain (s : Server) (rep : Replica) (c m : Int) (p : Entry → Bool) (m' : Int)
    (hi : Inv s rep c m) (hr : RetainOk s p m') (hle : m' ≤ max m c) : Inv (s.retain p m') rep c m := by
  obtain ⟨i1, i2, i3⟩ := hi
  obtain ⟨_, _, hrm⟩ := hr
  refine ⟨?_, ?_, ?_⟩
  · intro r hr hle'
    simp only [Server.retain, List.mem_filter] at hr
    exact i1 r hr.1 hle'
  · intro o hno
    by_cases hex : ∃ r, r ∈ s.log ∧ r.obj = o
    · obtain ⟨r, hr, he⟩ := hex
      have hrem : (p r && r.del) = true := by
        cases hpd : (p r && r.del)
        · exfalso
          apply hno r _ he
          simp only [Server.retain, List.mem_filter, hpd, Bool.not_false, and_true]
          exact hr
        · rfl
      simp only [Bool.and_eq_true] at hrem
      by_cases hs : r.seq ≤ c
      · rw [← he, i1 r hr hs]; exact view_del r hrem.2
      · cases hrep : rep o with
        | none => rfl
        | some v =>
          exfalso
          have h1 := i3 r hr (by omega) (by rw [he, hrep]; simp)
          have h2 := hrm r hr hrem.1 hrem.2
          omega
    · apply i2 o
      intro r hr he
      exact hex ⟨r, hr, he⟩
  · intro r hr hlt hne
    simp only [Server.retain, List.mem_filter] at hr
    exact i3 r hr.1 hlt hne

theorem inv_page (s : Server) (rep : Replica) (c c' m : Int) (hs : s.WF) (hi : Inv s rep c m)
    (hmin : s.minCursor ≤ max m c) (hcc : c ≤ c') : Inv s (applyWin s.log c c' rep) c' s.minCursor := by
  obtain ⟨hu, _, _, _⟩ := hs
  obtain ⟨i1, i2, i3⟩ := hi
  refine ⟨?_, ?_, ?_⟩
  · intro r hr hle
    show (match s.log.find? (inWin c c' r.obj) with | some r => view r | none => rep r.obj) = view r
    cases hf : s.log.find? (inWin c c' r.obj) with
    | some r0 =>
      obtain ⟨h0, hw⟩ := find_some _ _ _ hf
      simp only [inWin, Bool.and_eq_true, beq_iff_eq] at hw
      rw [hu r0 h0 r hr hw.1.1]
    | none =>
      have hn := find_none _ _ hf r hr
      simp only [inWin, beq_self_eq_true, Bool.true_and, Bool.and_eq_false_iff, decide_eq_false_iff_not] at hn
      have hlc : r.seq ≤ c := by omega
      exact i1 r hr hlc
  · intro o hno
    show (match s.log.find? (inWin c c' o) with | some r => view r | none => rep o) = none
    cases hf : s.log.find? (inWin c c' o) with
    | some r0 =>
      obtain ⟨h0, hw⟩ := find_some _ _ _ hf
      simp only [inWin, Bool.and_eq_true, beq_iff_eq] at hw
      exact absurd hw.1.1 (hno r0 h0)
    | none => exact i2 o hno
  · intro r hr hlt hne
    have hne' : (match s.log.find? (inWin c c' r.obj) with | some r => view r | none => rep r.obj) ≠ none := hne
    cases hf : s.log.find? (inWin c c' r.obj) with
    | some r0 =>
      obtain ⟨h0, hw⟩ := find_some _ _ _ hf
      simp only [inWin, Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq] at hw
      have := hu r0 h0 r hr hw.1.1
      subst this
      omega
    | none =>
      rw [hf] at hne'
      have := i3 r hr (by omega) hne'
      omega

theorem inv_init (s : Server) (hs : s.WF) : Inv s (fun _ => none) 0 s.minCursor := by
  obtain ⟨_, hb, _, _⟩ := hs
  refine ⟨?_, ?_, ?_⟩
  · intro r hr hle
    have := hb r hr; omega
  · intro _ _; rfl
  · intro _ _ _ hne; exact absurd rfl hne

/-- States of a client that started without cursor and only sent cursors the server handed
out (`issue m c`), interleaved with any writes and retention runs. Indices: server, replica,
cursor, floor (`min_cursor` of the page that issued the cursor). -/
inductive Reach : Server → Replica → Int → Int → Prop
  | first (s : Server) (c' : Int) (hs : s.WF) (h0 : 0 ≤ c') (hu : c' ≤ s.upper) :
      Reach s (applyWin s.log 0 c' (fun _ => none)) c' s.minCursor
  | write {s : Server} {rep : Replica} {c m : Int} (o : Nat) (d : Bool) :
      Reach s rep c m → Reach (s.write o d) rep c m
  | retain {s : Server} {rep : Replica} {c m : Int} (p : Entry → Bool) (m' : Int) :
      Reach s rep c m → RetainOk s p m' → Reach (s.retain p m') rep c m
  | page {s : Server} {rep : Replica} {c m : Int} (c' : Int) :
      Reach s rep c m → acceptCursor s.minCursor s.upper (issue m c).1 (issue m c).2 = true →
      c ≤ c' → c' ≤ s.upper → Reach s (applyWin s.log c c' rep) c' s.minCursor

/-- **S10.** Along every such run the invariant holds as long as `min_cursor ≤ max m c`, i.e.
as long as the server accepts the client's cursor. -/
theorem reach_inv {s : Server} {rep : Replica} {c m : Int} (h : Reach s rep c m) :
    s.WF ∧ m ≤ s.minCursor ∧ m ≤ s.upper ∧ c ≤ s.upper ∧
      (s.minCursor ≤ max m c → Inv s rep c m) := by
  induction h with
  | first s c' hs h0 hu =>
    refine ⟨hs, Int.le_refl _, hs.2.2.2, hu, fun _ => ?_⟩
    exact inv_page s _ 0 c' s.minCursor hs (inv_init s hs) (by omega) h0
  | write o d _ ih =>
    obtain ⟨hs, h1, h2, h3, h4⟩ := ih
    refine ⟨wf_write _ o d hs, h1, ?_, ?_, fun hle => inv_write _ _ _ _ o d h3 h2 (h4 hle)⟩
    · show _ ≤ _ + 1; omega
    · show _ ≤ _ + 1; omega
  | retain p m' _ hr ih =>
    obtain ⟨hs, h1, h2, h3, h4⟩ := ih
    have hr1 := hr.1
    refine ⟨wf_retain _ p m' hs hr, ?_, h2, h3, fun hle => ?_⟩
    · show _ ≤ m'; omega
    · have hle' : m' ≤ max _ _ := hle
      exact inv_retain _ _ _ _ p m' (h4 (Int.le_trans hr1 hle')) hr hle'
  | page c' _ hacc hcc hcu ih =>
    obtain ⟨hs, _, h2, h3, h4⟩ := ih
    have hmin := (accept_issue_iff _ _ _ _ h2 h3).mp hacc
    exact ⟨hs, Int.le_refl _, hs.2.2.2, hcu, fun _ => inv_page _ _ _ c' _ hs (h4 hmin) hmin hcc⟩

/-- **S11 (no change missed).** A client whose cursor is accepted and covers the whole log holds
exactly the server's state: every live object at its revision, nothing deleted. -/
theorem reach_complete {s : Server} {rep : Replica} {c m : Int} (h : Reach s rep c m)
    (hmin : s.minCursor ≤ max m c) (hall : ∀ r, r ∈ s.log → r.seq ≤ c) :
    ∀ o, rep o = serverView s.log o := by
  obtain ⟨_, _, _, _, hinv⟩ := reach_inv h
  obtain ⟨i1, i2, _⟩ := hinv hmin
  intro o
  unfold serverView
  cases hf : s.log.find? (fun r => r.obj == o) with
  | some r =>
    obtain ⟨hr, hw⟩ := find_some _ _ _ hf
    simp only [beq_iff_eq] at hw
    rw [← hw]; exact i1 r hr (hall r hr)
  | none =>
    apply i2 o
    intro r hr he
    have := find_none _ _ hf r hr
    simp [he] at this

/-- **S11.** The last page of a bootstrap (accepted cursor, reaches every row) leaves the replica
equal to the server, although cursors below `min_cursor` were accepted on the way. -/
theorem bootstrap_complete {s : Server} {rep : Replica} {c m : Int} (h : Reach s rep c m) (c' : Int)
    (hacc : acceptCursor s.minCursor s.upper (issue m c).1 (issue m c).2 = true)
    (hcc : c ≤ c') (hcu : c' ≤ s.upper) (hall : ∀ r, r ∈ s.log → r.seq ≤ c') :
    ∀ o, applyWin s.log c c' rep o = serverView s.log o :=
  reach_complete (Reach.page c' h hacc hcc hcu) (by omega) hall

/-- **S12 (no 410 during an uninterrupted bootstrap).** While `min_cursor` has not risen since the
cursor was issued, the server accepts it. -/
theorem continuation_accepted {s : Server} {rep : Replica} {c m : Int} (h : Reach s rep c m)
    (hsame : s.minCursor ≤ m) :
    acceptCursor s.minCursor s.upper (issue m c).1 (issue m c).2 = true := by
  obtain ⟨_, _, h2, h3, _⟩ := reach_inv h
  exact (accept_issue_iff _ _ _ _ h2 h3).mpr (by omega)

/-- **S12 (no 410 loop).** A server-issued cursor is refused only if retention raised
`min_cursor` above its floor since it was issued. A restart without cursor is always accepted
(`check_none`) and its cursors carry the new floor; the old endless loop (same cursor, same 410,
`Finding.bootstrap_cursor_is_refused`) needs a rise of `min_cursor` between every two pages. -/
theorem refusal_needs_rise {s : Server} {rep : Replica} {c m : Int} (h : Reach s rep c m)
    (href : acceptCursor s.minCursor s.upper (issue m c).1 (issue m c).2 = false) :
    m < s.minCursor := by
  obtain ⟨_, h1, h2, h3, _⟩ := reach_inv h
  by_cases hlt : m < s.minCursor
  · exact hlt
  · have := (accept_issue_iff s.minCursor s.upper m c h2 h3).mpr (by omega)
    rw [this] at href; cases href

end Boot

end PaperRustProof.Sync

#print axioms PaperRustProof.Sync.kind_roundtrip
#print axioms PaperRustProof.Sync.kind_code_exact
#print axioms PaperRustProof.Sync.check_spec
#print axioms PaperRustProof.Sync.end_cursor_valid
#print axioms PaperRustProof.Sync.retention_min_cursor
#print axioms PaperRustProof.Sync.Finding.unknown_kind_ends_the_feed_early
#print axioms PaperRustProof.Sync.page_rows_spec
#print axioms PaperRustProof.Sync.no_change_lost
#print axioms PaperRustProof.Sync.cursor_monotonic
#print axioms PaperRustProof.Sync.last_page_complete
#print axioms PaperRustProof.Sync.consecutive_pages_disjoint
#print axioms PaperRustProof.Sync.finding_input_fixed
#print axioms PaperRustProof.Sync.Finding.bootstrap_cursor_is_refused
#print axioms PaperRustProof.Sync.checkFloor_plain
#print axioms PaperRustProof.Sync.finding_s2_input_fixed
#print axioms PaperRustProof.Sync.accept_issue_iff
#print axioms PaperRustProof.Sync.Boot.reach_inv
#print axioms PaperRustProof.Sync.Boot.reach_complete
#print axioms PaperRustProof.Sync.Boot.bootstrap_complete
#print axioms PaperRustProof.Sync.Boot.continuation_accepted
#print axioms PaperRustProof.Sync.Boot.refusal_needs_rise
