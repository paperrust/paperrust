/-
  pl-timeline: timeline entries, the load window, lanes, "Upcoming", withheld answers.

  Rust modelled (crates/pl-timeline/src):
  * `build.rs`   : `items` (grouping key, span), `DateWindow::needs`, `in_range`, `area_keys`,
                   `lanes`, `upcoming`
  * `store.rs`   : `window_sql` (the same condition as `DateWindow::needs`, as a row filter),
                   the `MAX_AREAS` checks of `insert_area` / `replace_areas`
  * `history.rs` : `sources_visible`, `withhold_revoked`, `title_of`
  * `extract.rs` : the confidence arithmetic of `extract`
  * `lib.rs`     : `DateKind::has_span`, `DateKind::is_deadline`

  Modelling assumptions:
  * Dates are integers (days). A date row is (document, kind, date, payload); the payload stands
    for source, confidence, field, phrase, page and reminder, which `items` only copies.
  * The SQL window condition is `List.filter` with `DateWindow::needs`; `created` of a document is
    a function (it comes with the document row, not with the date rows).
  * An entry is the triple (document, kind, date) together with its group of rows and its span.
    The theorems about the window are stated per entry; the sort of the result and the choice of
    the best source inside a group depend only on the group, so equal groups give equal output.
  * `lanes`: the entries are opaque values, areas are numbers, `matches a i` = the rules of area
    `a` match the document of entry `i`. The order of the lanes (sort by `order`, name) is not
    modelled.
  * `extract`: confidence in hundredths as integers; the `f32` rounding of the code is taken as
    exact for these two-decimal values.
  * Not modelled: the regular expressions and date parsing of `extract`, the SQL of `store.rs`,
    locking, suggestions, custom-field mapping (`fields.rs`), the cursor of the conversation list.
-/

namespace PaperRustProof.Timeline

/-! ## 1. Kinds, the window, entries -/

inductive Kind where
  | created | due | cancelBy | validFrom | validUntil | warrantyUntil
deriving DecidableEq

/-- `DateKind::has_span`. -/
def Kind.hasSpan : Kind → Bool
  | .validUntil | .warrantyUntil => true
  | _ => false

/-- `DateKind::is_deadline`. -/
def Kind.isDeadline : Kind → Bool
  | .due | .cancelBy | .validUntil | .warrantyUntil => true
  | _ => false

structure Row where
  doc : Nat
  kind : Kind
  date : Int
  payload : Nat
deriving DecidableEq

structure Window where
  lo : Int
  hi : Int
  spans : Bool

/-- `DateWindow::needs` (`ALWAYS = [ValidFrom]`). -/
def Window.needs (w : Window) (k : Kind) (d : Int) : Bool :=
  (decide (w.lo ≤ d) && decide (d ≤ w.hi)) || decide (k = .validFrom) || (w.spans && k.hasSpan && decide (d > w.hi))

/-- The rows the store loads for a window (`window_sql`). -/
def load (w : Window) (rows : List Row) : List Row := rows.filter (fun r => w.needs r.kind r.date)

/-- The group of an entry: `groups.entry((doc_id, kind, date))`. -/
def group (rows : List Row) (doc : Nat) (kind : Kind) (date : Int) : List Row :=
  rows.filter (fun r => decide (r.doc = doc) && decide (r.kind = kind) && decide (r.date = date))

/-- The `valid_from` dates of a document (the map `valid_from` keeps their minimum). -/
def validFromDates (rows : List Row) (doc : Nat) : List Int :=
  (rows.filter (fun r => decide (r.doc = doc) && decide (r.kind = .validFrom))).map (·.date)

def minOpt : List Int → Option Int
  | [] => none
  | x :: xs => match minOpt xs with
    | none => some x
    | some m => some (if x < m then x else m)

/-- The span of an entry: start = earliest `valid_from` if not after the date, else `created` if
not after the date, else no span. -/
def spanOf (vf : Option Int) (created : Int) (k : Kind) (date : Int) : Option (Int × Int) :=
  if k.hasSpan then
    match vf.filter (fun s => decide (s ≤ date)) with
    | some s => some (s, date)
    | none => if created ≤ date then some (created, date) else none
  else none

structure Item where
  doc : Nat
  kind : Kind
  date : Int
  rows : List Row
  span : Option (Int × Int)
deriving DecidableEq

/-- The entry `items` builds for a key from the loaded rows. -/
def itemOf (created : Nat → Int) (rows : List Row) (doc : Nat) (kind : Kind) (date : Int) : Item :=
  { doc, kind, date, rows := group rows doc kind date,
    span := spanOf (minOpt (validFromDates rows doc)) (created doc) kind date }

/-- `in_range`. -/
def inRange (i : Item) (lo hi : Int) : Bool :=
  (decide (lo ≤ i.date) && decide (i.date ≤ hi)) ||
    (match i.span with
     | some (s, e) => decide (s ≤ hi) && decide (e ≥ lo)
     | none => false)

/-- An entry exists in the loaded rows (its group is not empty). -/
def present (rows : List Row) (doc : Nat) (kind : Kind) (date : Int) : Prop :=
  ∃ r ∈ rows, r.doc = doc ∧ r.kind = kind ∧ r.date = date

theorem group_load (w : Window) (rows : List Row) (doc : Nat) (kind : Kind) (date : Int)
    (h : w.needs kind date = true) : group (load w rows) doc kind date = group rows doc kind date := by
  unfold group load
  rw [List.filter_filter]
  apply List.filter_congr
  intro r _
  by_cases hk : r.doc = doc ∧ r.kind = kind ∧ r.date = date
  · obtain ⟨h1, h2, h3⟩ := hk
    simp [h1, h2, h3, h]
  · by_cases h1 : r.doc = doc <;> by_cases h2 : r.kind = kind <;> by_cases h3 : r.date = date <;>
      simp [h1, h2, h3] <;> exact absurd ⟨h1, h2, h3⟩ hk

theorem validFrom_load (w : Window) (rows : List Row) (doc : Nat) :
    validFromDates (load w rows) doc = validFromDates rows doc := by
  unfold validFromDates load
  rw [List.filter_filter]
  congr 1
  apply List.filter_congr
  intro r _
  by_cases h2 : r.kind = .validFrom
  · simp [h2, Window.needs]
  · simp [h2]

theorem item_load (created : Nat → Int) (w : Window) (rows : List Row) (doc : Nat) (kind : Kind) (date : Int)
    (h : w.needs kind date = true) :
    itemOf created (load w rows) doc kind date = itemOf created rows doc kind date := by
  unfold itemOf
  rw [group_load w rows doc kind date h, validFrom_load]

theorem present_load (w : Window) (rows : List Row) (doc : Nat) (kind : Kind) (date : Int) :
    present (load w rows) doc kind date ↔ present rows doc kind date ∧ w.needs kind date = true := by
  unfold present load
  constructor
  · rintro ⟨r, hr, h1, h2, h3⟩
    rw [List.mem_filter] at hr
    exact ⟨⟨r, hr.1, h1, h2, h3⟩, by rw [← h2, ← h3]; exact hr.2⟩
  · rintro ⟨⟨r, hr, h1, h2, h3⟩, hn⟩
    exact ⟨r, List.mem_filter.mpr ⟨hr, by rw [h2, h3]; exact hn⟩, h1, h2, h3⟩

/-- **TL3.** A span never runs backwards and only term kinds have one: it ends on the entry's date
and starts at a `valid_from` date of the document or at its document date, never after the end. -/
theorem span_wellformed (vf : Option Int) (created : Int) (k : Kind) (date s e : Int)
    (h : spanOf vf created k date = some (s, e)) :
    k.hasSpan = true ∧ e = date ∧ s ≤ e ∧ (vf = some s ∨ s = created) := by
  unfold spanOf at h
  cases hk : k.hasSpan with
  | false => simp [hk] at h
  | true =>
    simp only [hk, ite_true] at h
    cases vf with
    | none =>
      by_cases hc : created ≤ date
      · simp [Option.filter, hc] at h
        obtain ⟨h1, h2⟩ := h
        exact ⟨rfl, h2.symm, by omega, Or.inr h1.symm⟩
      · simp [Option.filter, hc] at h
    | some v =>
      by_cases hv : v ≤ date
      · simp [Option.filter, hv] at h
        obtain ⟨h1, h2⟩ := h
        exact ⟨rfl, h2.symm, by omega, Or.inl (by rw [h1])⟩
      · by_cases hc : created ≤ date
        · simp [Option.filter, hv, hc] at h
          obtain ⟨h1, h2⟩ := h
          exact ⟨rfl, h2.symm, by omega, Or.inr h1.symm⟩
        · simp [Option.filter, hv, hc] at h

/-- An entry that lies in the range (by its date or by its span) is one the window with `spans`
loads. -/
theorem in_range_needs (created : Nat → Int) (rows : List Row) (doc : Nat) (kind : Kind) (date lo hi : Int)
    (h : inRange (itemOf created rows doc kind date) lo hi = true) :
    (Window.mk lo hi true).needs kind date = true := by
  unfold inRange itemOf at h
  unfold Window.needs
  simp only at h ⊢
  by_cases hd : lo ≤ date ∧ date ≤ hi
  · simp [hd.1, hd.2]
  · have hspan : (match spanOf (minOpt (validFromDates rows doc)) (created doc) kind date with
        | some (s, e) => decide (s ≤ hi) && decide (e ≥ lo)
        | none => false) = true := by
      by_cases h1 : lo ≤ date <;> by_cases h2 : date ≤ hi <;> simp [h1, h2] at h hd ⊢ <;> first | exact h | omega
    cases hsp : spanOf (minOpt (validFromDates rows doc)) (created doc) kind date with
    | none => simp [hsp] at hspan
    | some se =>
      obtain ⟨s, e⟩ := se
      obtain ⟨hk, he, _, _⟩ := span_wellformed _ _ _ _ _ _ hsp
      simp only [hsp, Bool.and_eq_true, decide_eq_true_eq] at hspan
      have : date > hi := by
        apply Classical.byContradiction
        intro hn
        exact hd ⟨by omega, by omega⟩
      simp [hk, this]

/-- **TL1 (main).** Loading only the rows of the window (audit PR-357) changes nothing for the
timeline: (a) every entry that is in the range `[lo, hi]` with all rows loaded, by its date or by
its span, is also there with the window and is the same entry (same sources, same span);
(b) the window never produces an entry, or a different entry, that the full load does not have. -/
theorem window_keeps_timeline (created : Nat → Int) (rows : List Row) (lo hi : Int)
    (doc : Nat) (kind : Kind) (date : Int) :
    let w : Window := ⟨lo, hi, true⟩
    (present rows doc kind date → inRange (itemOf created rows doc kind date) lo hi = true →
      present (load w rows) doc kind date ∧
        itemOf created (load w rows) doc kind date = itemOf created rows doc kind date) ∧
    (present (load w rows) doc kind date →
      present rows doc kind date ∧
        itemOf created (load w rows) doc kind date = itemOf created rows doc kind date) := by
  intro w
  constructor
  · intro hp hr
    have hn := in_range_needs created rows doc kind date lo hi hr
    exact ⟨(present_load w rows doc kind date).mpr ⟨hp, hn⟩, item_load created w rows doc kind date hn⟩
  · intro hp
    obtain ⟨hp', hn⟩ := (present_load w rows doc kind date).mp hp
    exact ⟨hp', item_load created w rows doc kind date hn⟩

/-- **TL2.** The same for "Upcoming", which loads without spans: every entry whose date lies in
the range is loaded and identical, span included (the `valid_from` rows are always loaded). -/
theorem window_keeps_upcoming (created : Nat → Int) (rows : List Row) (lo hi : Int)
    (doc : Nat) (kind : Kind) (date : Int) (hp : present rows doc kind date) (h1 : lo ≤ date) (h2 : date ≤ hi) :
    let w : Window := ⟨lo, hi, false⟩
    present (load w rows) doc kind date ∧
      itemOf created (load w rows) doc kind date = itemOf created rows doc kind date := by
  intro w
  have hn : w.needs kind date = true := by simp [Window.needs, w, h1, h2]
  exact ⟨(present_load w rows doc kind date).mpr ⟨hp, hn⟩, item_load created w rows doc kind date hn⟩

/-- Sharpness: the timeline needs `spans`. A term that ends after the range but began before its
end is in the range through its span, and a window without `spans` would not load it. -/
theorem spans_flag_is_needed :
    let rows : List Row := [⟨1, .validUntil, 20, 0⟩]
    let created : Nat → Int := fun _ => 0
    inRange (itemOf created rows 1 .validUntil 20) 5 10 = true ∧
      load ⟨5, 10, false⟩ rows = [] ∧ load ⟨5, 10, true⟩ rows = rows := by
  decide

/-! ## 2. Lanes -/

structure LaneQuery where
  /-- `want(area uuid)` -/
  wantArea : Nat → Bool
  /-- `want("other")` -/
  wantOther : Bool
  limit : Nat

/-- The second filter of `lanes`: one of the entry's area keys is wanted. -/
def keyWanted (areas : List Nat) (m : Nat → ι → Bool) (q : LaneQuery) (i : ι) : Bool :=
  if areas.any (fun a => m a i) then areas.any (fun a => m a i && q.wantArea a) else q.wantOther

/-- `lanes` on the entries already filtered by kind and range: (lanes, truncated). -/
def lanes (areas : List Nat) (m : Nat → ι → Bool) (q : LaneQuery) (cands : List ι) :
    List (Option Nat × List ι) × Bool :=
  let keep0 := cands.filter (keyWanted areas m q)
  let keep := keep0.take q.limit
  let named := (areas.filter q.wantArea).map (fun a => (some a, keep.filter (m a)))
  let other := if q.wantOther then [(none, keep.filter (fun i => !areas.any (fun a => m a i)))] else []
  (named ++ other, decide (keep0.length > q.limit))

/-- The entries kept after the limit. -/
def kept (areas : List Nat) (m : Nat → ι → Bool) (q : LaneQuery) (cands : List ι) : List ι :=
  (cands.filter (keyWanted areas m q)).take q.limit

/-- **TL4.** Lanes: at most `limit` entries are handed out; every one of them is shown in at
least one lane (nothing is counted against the limit and then dropped); a lane shows only kept
entries, in an area lane only entries the area's rules match and in "other" only entries no area
matches; `truncated` is set exactly when more entries qualified than the limit. -/
theorem lanes_spec (areas : List Nat) (m : Nat → ι → Bool) (q : LaneQuery) (cands : List ι) :
    (kept areas m q cands).length ≤ q.limit ∧
    (∀ i ∈ kept areas m q cands, ∃ lane ∈ (lanes areas m q cands).1, i ∈ lane.2) ∧
    (∀ lane ∈ (lanes areas m q cands).1, ∀ i ∈ lane.2,
      i ∈ kept areas m q cands ∧ i ∈ cands ∧
        (match lane.1 with
         | some a => m a i = true ∧ q.wantArea a = true
         | none => ∀ a ∈ areas, m a i = false)) ∧
    ((lanes areas m q cands).2 = true ↔ (cands.filter (keyWanted areas m q)).length > q.limit) := by
  refine ⟨?_, ?_, ?_, ?_⟩
  · unfold kept
    rw [List.length_take]
    omega
  · intro i hi
    have hw : keyWanted areas m q i = true := by
      have := List.mem_of_mem_take hi
      rw [List.mem_filter] at this
      exact this.2
    unfold keyWanted at hw
    by_cases hany : areas.any (fun a => m a i) = true
    · rw [ite_eq_left hany, List.any_eq_true] at hw
      obtain ⟨a, ha, hma⟩ := hw
      simp only [Bool.and_eq_true] at hma
      refine ⟨(some a, (kept areas m q cands).filter (m a)), ?_, ?_⟩
      · unfold lanes kept
        simp only
        apply List.mem_append_left
        exact List.mem_map.mpr ⟨a, List.mem_filter.mpr ⟨ha, hma.2⟩, rfl⟩
      · exact List.mem_filter.mpr ⟨hi, hma.1⟩
    · rw [ite_eq_right hany] at hw
      refine ⟨(none, (kept areas m q cands).filter (fun i => !areas.any (fun a => m a i))), ?_, ?_⟩
      · unfold lanes kept
        simp only [hw, ite_true]
        apply List.mem_append_right
        exact List.mem_singleton.mpr rfl
      · exact List.mem_filter.mpr ⟨hi, by simpa using hany⟩
  · intro lane hl i hi
    unfold lanes at hl
    simp only at hl
    rcases List.mem_append.mp hl with hn | ho
    · obtain ⟨a, ha, rfl⟩ := List.mem_map.mp hn
      simp only at hi ⊢
      rw [List.mem_filter] at hi ha
      refine ⟨hi.1, ?_, hi.2, ha.2⟩
      exact (List.mem_filter.mp (List.mem_of_mem_take hi.1)).1
    · by_cases hwo : q.wantOther = true
      · rw [ite_eq_left hwo, List.mem_singleton] at ho
        subst ho
        simp only at hi ⊢
        rw [List.mem_filter] at hi
        refine ⟨hi.1, (List.mem_filter.mp (List.mem_of_mem_take hi.1)).1, ?_⟩
        intro a ha
        have h2 := hi.2
        simp only [Bool.not_eq_true', List.any_eq_false] at h2
        simpa using h2 a ha
      · rw [ite_eq_right hwo] at ho
        cases ho
  · unfold lanes
    simp

/-! ## 3. "Upcoming" -/

structure Entry where
  kind : Kind
  date : Int
  done : Bool
  snoozedUntil : Option Int

/-- The three filters of `upcoming` (the lane filter is section 2). -/
def upcoming (today days overdueDays : Int) (includeDone : Bool) (all : List Entry) : List Entry :=
  ((all.filter (fun i => i.kind.isDeadline && decide (today - overdueDays ≤ i.date) && decide (i.date ≤ today + days))).filter
      (fun i => includeDone || !i.done)).filter
    (fun i => match i.snoozedUntil with
      | none => true
      | some s => decide (s ≤ today))

/-- **TL5.** "Upcoming" shows exactly the deadlines of the range that are not snoozed past today
and, unless asked for, not done: a done or snoozed entry never appears, and no qualifying entry is
left out. -/
theorem upcoming_spec (today days overdueDays : Int) (includeDone : Bool) (all : List Entry) (i : Entry) :
    i ∈ upcoming today days overdueDays includeDone all ↔
      i ∈ all ∧ i.kind.isDeadline = true ∧ today - overdueDays ≤ i.date ∧ i.date ≤ today + days ∧
        (i.done = true → includeDone = true) ∧ (∀ s, i.snoozedUntil = some s → s ≤ today) := by
  unfold upcoming
  simp only [List.mem_filter, Bool.and_eq_true, decide_eq_true_eq, Bool.or_eq_true, Bool.not_eq_true']
  constructor
  · rintro ⟨⟨⟨h1, ⟨h2, h3⟩, h4⟩, h5⟩, h6⟩
    refine ⟨h1, h2, h3, h4, ?_, ?_⟩
    · intro hd
      rcases h5 with h | h
      · exact h
      · rw [hd] at h; cases h
    · intro s hs
      rw [hs] at h6
      simpa using h6
  · rintro ⟨h1, h2, h3, h4, h5, h6⟩
    refine ⟨⟨⟨h1, ⟨h2, h3⟩, h4⟩, ?_⟩, ?_⟩
    · cases hd : i.done with
      | false => right; rfl
      | true => left; exact h5 hd
    · cases hs : i.snoozedUntil with
      | none => rfl
      | some s => simpa using h6 s hs

/-! ## 4. Stored answers of `/ask` -/

structure Msg where
  isUser : Bool
  content : List Nat
  /-- `legacy_id` of each citation; `none` = a citation without a document id -/
  citations : List (Option Nat)
  /-- document ids in `actions` -/
  actionDocs : List Nat
  withheld : Bool

/-- `sources_visible`. -/
def sourcesVisible (vis : Nat → Bool) (m : Msg) : Bool :=
  m.citations.all (fun c => match c with
    | some i => vis i
    | none => false) && m.actionDocs.all vis

/-- `withhold_revoked` for one message. -/
def withholdOne (vis : Nat → Bool) (m : Msg) : Msg :=
  if m.isUser then m else if sourcesVisible vis m then m else { m with content := [], withheld := true }

def withhold (vis : Nat → Bool) (msgs : List Msg) : List Msg := msgs.map (withholdOne vis)

/-- **TL6.** An answer text is handed out again only if every source and every action document
of that answer is visible to the reader now; a source without a document id counts as not
visible. The reader's own questions are never changed, and an answer that keeps its text is
returned as stored. -/
theorem withheld_unless_all_visible (vis : Nat → Bool) (msgs : List Msg) (m' : Msg) (h : m' ∈ withhold vis msgs) :
    ∃ m ∈ msgs, m'.isUser = m.isUser ∧ m'.citations = m.citations ∧ m'.actionDocs = m.actionDocs ∧
      (m.isUser = true → m' = m) ∧
      (m'.content ≠ [] →
        m' = m ∧ (m.isUser = true ∨
          ((∀ c ∈ m.citations, ∃ i, c = some i ∧ vis i = true) ∧ ∀ d ∈ m.actionDocs, vis d = true))) := by
  unfold withhold at h
  obtain ⟨m, hm, rfl⟩ := List.mem_map.mp h
  refine ⟨m, hm, ?_⟩
  unfold withholdOne
  cases hu : m.isUser with
  | true => simp [hu]
  | false =>
    by_cases hv : sourcesVisible vis m = true
    · simp only [Bool.false_eq_true, ite_false, hv, ite_true, true_and, hu]
      refine ⟨fun h => absurd h (by simp), fun _ => Or.inr ?_⟩
      unfold sourcesVisible at hv
      simp only [Bool.and_eq_true, List.all_eq_true] at hv
      refine ⟨?_, hv.2⟩
      intro c hc
      have := hv.1 c hc
      cases c with
      | none => simp at this
      | some i => exact ⟨i, rfl, this⟩
    · simp [hv]

/-- Without the document view permission (`visible` empty) every answer that has a source loses
its text. -/
theorem nothing_visible_withholds (m : Msg) (hu : m.isUser = false) (hc : m.citations ≠ [] ∨ m.actionDocs ≠ []) :
    (withholdOne (fun _ => false) m).content = [] := by
  unfold withholdOne sourcesVisible
  have : (m.citations.all (fun c => match c with
      | some _ => false
      | none => false) && m.actionDocs.all (fun _ => false)) = false := by
    rcases hc with h | h
    · cases hcit : m.citations with
      | nil => exact absurd hcit h
      | cons c cs => cases c <;> simp
    · cases hact : m.actionDocs with
      | nil => exact absurd hact h
      | cons d ds => simp
  simp [hu, this]

/-- `title_of`: `flat` = the question with whitespace collapsed; `ell` = the character `…`. -/
def titleOf (ell : Char) (flat : List Char) : List Char :=
  if flat.length ≤ 80 then flat else flat.take 79 ++ [ell]

/-- **TL7.** A conversation title never has more than 80 characters, and a short question is its
own title. -/
theorem title_length (ell : Char) (flat : List Char) :
    (titleOf ell flat).length ≤ 80 ∧ (flat.length ≤ 80 → titleOf ell flat = flat) := by
  unfold titleOf
  by_cases h : flat.length ≤ 80
  · simp [h]
  · simp [h, List.length_take]
    omega

/-! ## 5. Bounds -/

/-- `MAX_AREAS`. -/
def maxAreas : Nat := 50

inductive AreaOp where
  | insert
  | delete
  | replace (n : Nat)

/-- Number of areas of one scope after an operation (`insert_area`, `delete_area`,
`replace_areas`); a refused operation leaves the number as it is. -/
def applyOp (count : Nat) : AreaOp → Nat
  | .insert => if count ≥ maxAreas then count else count + 1
  | .delete => count - 1
  | .replace n => if n > maxAreas then count else n

/-- **TL8.** A scope never holds more than 50 life areas, whatever sequence of create, delete and
replace requests arrives (one at a time: the scope lock of `insert_area` is taken as given). -/
theorem areas_bounded (ops : List AreaOp) (count : Nat) (h : count ≤ maxAreas) :
    ops.foldl applyOp count ≤ maxAreas := by
  induction ops generalizing count with
  | nil => exact h
  | cons op ops ih =>
    apply ih
    unfold maxAreas at *
    cases op with
    | insert => by_cases hc : count ≥ 50 <;> simp [applyOp, maxAreas, hc] <;> omega
    | delete => simp only [applyOp]; omega
    | replace n => by_cases hc : n > 50 <;> simp [applyOp, maxAreas, hc] <;> omega

/-- Confidence of a content date in hundredths: `dist` = characters between phrase and date. -/
def confidence (dist : Nat) (generic before : Bool) : Int :=
  let c : Int := 95 - dist - (if generic then 15 else 0) - (if before then 20 else 0)
  if c < 50 then 50 else c

/-- **TL9.** The confidence of a detected date is between 0.50 and 0.95, and a date right after
its phrase, with a specific phrase and not before the document date, has the top value. -/
theorem confidence_bounds (dist : Nat) (generic before : Bool) :
    50 ≤ confidence dist generic before ∧ confidence dist generic before ≤ 95 ∧
      confidence 0 false false = 95 := by
  refine ⟨?_, ?_, by decide⟩ <;> unfold confidence <;> cases generic <;> cases before <;> simp <;> split <;> omega

end PaperRustProof.Timeline

#print axioms PaperRustProof.Timeline.window_keeps_timeline
#print axioms PaperRustProof.Timeline.window_keeps_upcoming
#print axioms PaperRustProof.Timeline.spans_flag_is_needed
#print axioms PaperRustProof.Timeline.span_wellformed
#print axioms PaperRustProof.Timeline.lanes_spec
#print axioms PaperRustProof.Timeline.upcoming_spec
#print axioms PaperRustProof.Timeline.withheld_unless_all_visible
#print axioms PaperRustProof.Timeline.nothing_visible_withholds
#print axioms PaperRustProof.Timeline.title_length
#print axioms PaperRustProof.Timeline.areas_bounded
#print axioms PaperRustProof.Timeline.confidence_bounds
