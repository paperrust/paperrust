/-
  pl-search: request rules, paging and permission filtering of the full-text search.

  Rust modelled (crates/pl-search/src):
  * `views.rs`   : `validate_search_params`, `get_query_and_mode`, `autocomplete_limit`,
                   the page offset of `document_search_with`, `first_rank`,
                   `SearchResultPage::slice`, `native_window` (fast path), `intersect_and_order`
                   and the page of the exact path
  * `backend.rs` : `build_permission_filter`, `apply_permission_filter` / `final_query`,
                   `AclPatch` / `acl_filter`, `search_window` (window of the ranking),
                   `more_like_this_window` (window without the source document)
  * `db.rs`      : `more_like_lookup` (the permission decision), `more_like_outcome`
  * `wc/parser/plugins.rs`   : `do_groups` (the nesting stack)
  * `wc/parser/times.rs`     : `is_leap`, `days_in_month`, `py_datetime`, `Adt::floor`,
                               `Adt::ceil`, `relative_days`
  * `wc/parser/dateparse.rs` : `add_months_date`

  Modelling assumptions:
  * `usize` is 64 bit; `saturating_*` and a checked `+` are modelled on natural numbers.
  * The index is a list of documents; a tantivy query is a predicate on a document;
    `Occur::Must`/`MustNot`/`Should` and `DisjunctionMaxQuery` are and / and-not / or.
    Document ids in the index are not negative (`u64` field).
  * A ranking is a list of ids; `TopDocs::with_limit(k)` returns its first `k` entries (the
    total order of tantivy's `TopNComputer`, see the doc comment of `search_window`), `Count`
    its length.
  * `FilteredDocuments` (the ORM set of pl-documents with permission and filters) is a predicate
    `inFiltered`; `ids_in(ids)` returns the ids of the set among `ids`.
  * Calendar functions of chrono are not modelled; a date is (year, month, day, …) with the
    validation `py_datetime` performs itself. Integer overflow of the checked `i64` operations in
    `add_months_date` is an error there and outside the model (unbounded integers).
  * Not modelled: the query language itself (tagging, field names, emit), tokenizers, highlight
    generation (tantivy's `SnippetGenerator`), the autocomplete term scan, global search, SQL.
-/

namespace PaperRustProof.Search

/-! ## 1. Which search parameters may be combined -/

/-- `validate_search_params` on the four flags "parameter present" (`text`, `title_search`,
`query`, `more_like_id`): more than one is allowed only for text+query and title_search+query. -/
def validateParams (text title query mlt : Bool) : Bool :=
  let n := text.toNat + title.toNat + query.toNat + mlt.toNat
  if n > 1 then
    (text && query && !title && !mlt) || (title && query && !text && !mlt)
  else true

inductive Mode where
  | text | title | query
deriving DecidableEq

/-- `get_query_and_mode`: the mode and whether `query` is used as an additional filter. -/
def queryAndMode (text title query : Bool) : Option (Mode × Bool) :=
  if text then some (.text, query)
  else if title then some (.title, query)
  else if query then some (.query, false)
  else none

/-- **S1.** A request that passes the parameter check is of one of five kinds: one of `text`,
`title_search`, `query`, `more_like_id` alone, or `query` as a filter next to `text` or
`title_search`. In particular `more_like_id` is never combined with a text search, and `text`
never with `title_search`, so the mode chosen by `get_query_and_mode` drops no parameter that
was sent: `query` is the main query when alone and the filter query exactly when it comes with
`text` or `title_search`. -/
theorem search_params_exclusive (text title query mlt : Bool)
    (h : validateParams text title query mlt = true) :
    (mlt = true → text = false ∧ title = false ∧ query = false) ∧
      (text = true → title = false) ∧
      (mlt = false → (text || title || query) = true →
        (queryAndMode text title query).map (·.2) = some (query && (text || title))) := by
  revert h
  cases text <;> cases title <;> cases query <;> cases mlt <;> decide

/-- `_MAX_QUERY_LENGTH`. -/
def maxQueryLength : Nat := 4096

/-- The length loop of `get_query_and_mode` over the query and the optional filter query
(lengths in code points): `false` = `QueryTooLongError`. -/
def lengthsOk (raw : Nat) (filter : Option Nat) : Bool :=
  decide (raw ≤ maxQueryLength) &&
    (match filter with
     | none => true
     | some f => decide (f ≤ maxQueryLength))

/-- **S2.** No query text longer than 4096 characters reaches the parser, neither the main query
nor the filter query. -/
theorem query_length_bounded (raw : Nat) (filter : Option Nat) (h : lengthsOk raw filter = true) :
    raw ≤ 4096 ∧ ∀ f, filter = some f → f ≤ 4096 := by
  unfold lengthsOk maxQueryLength at h
  simp only [Bool.and_eq_true, decide_eq_true_eq] at h
  refine ⟨h.1, ?_⟩
  intro f hf
  subst hf
  simpa using h.2

/-! ## 2. Page arithmetic -/

/-- `usize::MAX` on a 64-bit target. -/
def usizeMax : Nat := 18446744073709551615

def satAdd (a b : Nat) : Nat := if a + b ≤ usizeMax then a + b else usizeMax
def satMul (a b : Nat) : Nat := if a * b ≤ usizeMax then a * b else usizeMax

/-- A plain `a + b` on `usize`: `none` = overflow (panic in a build with overflow checks). -/
def checkedAdd (a b : Nat) : Option Nat := if a + b ≤ usizeMax then some (a + b) else none

/-- `page_num.saturating_sub(1).saturating_mul(page_size)`. -/
def pageOffset (pageNum pageSize : Nat) : Nat := satMul (pageNum - 1) pageSize

namespace Finding

/-- **Finding S-1.** `document_search_with` computed the rank of the first hit as
`page_offset + 1`. With `page=18446744073709551615` and the default page size 25 the offset
saturates at `usize::MAX` and the addition overflows: a panic inside the request in a build with
overflow checks (debug builds, tests), before the paginator could answer 404. -/
theorem first_rank_overflows :
    pageOffset usizeMax 25 = usizeMax ∧ checkedAdd (pageOffset usizeMax 25) 1 = none := by
  decide

end Finding

/-- `first_rank` (the fix). -/
def firstRank (pageOffset : Nat) : Nat := satAdd pageOffset 1

/-- **S3 (fix of S-1).** `first_rank` never overflows, and it is exact wherever a hit exists: if
the page starting at `off` is not empty (in a ranking that fits in memory), the rank is
`off + 1`. -/
theorem first_rank_safe (off : Nat) (ids : List Int) (hlen : ids.length ≤ usizeMax) :
    1 ≤ firstRank off ∧ firstRank off ≤ usizeMax ∧
      (ids.drop off ≠ [] → firstRank off = off + 1) := by
  unfold firstRank satAdd
  refine ⟨?_, ?_, ?_⟩
  · split <;> simp [usizeMax] <;> omega
  · split <;> omega
  · intro hne
    have hlt : off < ids.length := by
      apply Classical.byContradiction
      intro hc
      exact hne (List.drop_eq_nil_of_le (by omega))
    have : off + 1 ≤ usizeMax := by omega
    simp [this]

theorem take_take_le (l : List Int) : ∀ (s w : Nat), s ≤ w → (l.take w).take s = l.take s := by
  induction l with
  | nil => intro s w _; simp
  | cons a t ih =>
    intro s w h
    cases s with
    | zero => simp
    | succ s' =>
      cases w with
      | zero => omega
      | succ w' => simp [ih s' w' (by omega)]

theorem window_page (o : Nat) : ∀ (l : List Int) (s w : Nat), o + s ≤ w →
    ((l.take w).drop o).take s = (l.drop o).take s := by
  induction o with
  | zero =>
    intro l s w h
    simpa using take_take_le l s w (by omega)
  | succ o ih =>
    intro l s w h
    cases l with
    | nil => simp
    | cons a t =>
      cases w with
      | zero => omega
      | succ w' =>
        simp only [List.take_succ_cons, List.drop_succ_cons]
        exact ih t s w' (by omega)

/-- **S4.** Saturating page arithmetic never changes the page served: for every page number and
page size, the slice taken at the saturated offset is the slice at the true offset
`(page − 1) · size` (both are empty once the true offset is beyond `usize`), and ranking only
the first `offset + size` hits (the window of the fast path, itself saturating) gives the same
page as ranking all hits. -/
theorem page_slice_exact (ranking : List Int) (pageNum size : Nat)
    (hlen : ranking.length ≤ usizeMax) :
    (ranking.drop (pageOffset pageNum size)).take size =
        (ranking.drop ((pageNum - 1) * size)).take size ∧
      ((ranking.take (satAdd (pageOffset pageNum size) size)).drop (pageOffset pageNum size)).take size =
        (ranking.drop ((pageNum - 1) * size)).take size := by
  have h1 : (ranking.drop (pageOffset pageNum size)).take size =
      (ranking.drop ((pageNum - 1) * size)).take size := by
    unfold pageOffset satMul
    split
    · rfl
    · rw [List.drop_eq_nil_of_le (by omega), List.drop_eq_nil_of_le (by omega)]
  refine ⟨h1, ?_⟩
  rw [← h1]
  unfold satAdd
  split
  · exact window_page _ ranking size _ (Nat.le_refl _)
  · have ht : ranking.take usizeMax = ranking := List.take_of_length_le hlen
    rw [ht]

/-- A hit of a served page: id and 1-based rank. -/
abbrev Hit := Int × Nat

/-- `SearchHit::stub(id, start + i + 1)` over a slice. -/
def stubs : List Int → Nat → List Hit
  | [], _ => []
  | id :: rest, k => (id, k + 1) :: stubs rest (k + 1)

structure Page where
  orderedIds : List Int
  hits : List Hit
  pageOffset : Nat

/-- `SearchResultPage::slice`. The Rust indexing `hits[..n]` needs `n ≤ hits.len()` and
`ordered_ids[start..end]` needs `start ≤ end ≤ ordered_ids.len()`; `sliceBounds` states them. -/
def slice (p : Page) (start stop : Nat) : List Hit :=
  if start = p.pageOffset then p.hits.take (min (stop - start) p.hits.length)
  else
    let e := min stop p.orderedIds.length
    if start ≥ e then [] else stubs ((p.orderedIds.drop start).take (e - start)) start

/-- The index ranges `slice` uses (`none` where it does not index). -/
def sliceBounds (p : Page) (start stop : Nat) : Option (Nat × Nat × Nat) :=
  if start = p.pageOffset then some (0, min (stop - start) p.hits.length, p.hits.length)
  else
    let e := min stop p.orderedIds.length
    if start ≥ e then none else some (start, e, p.orderedIds.length)

theorem stubs_spec : ∀ (l : List Int) (k : Nat),
    (stubs l k).map (·.1) = l ∧ (stubs l k).length = l.length ∧
      ∀ i (h : i < (stubs l k).length), ((stubs l k)[i]).2 = k + i + 1 := by
  intro l
  induction l with
  | nil => intro k; simp [stubs]
  | cons a t ih =>
    intro k
    obtain ⟨h1, h2, h3⟩ := ih (k + 1)
    refine ⟨by simp [stubs, h1], by simp [stubs, h2], ?_⟩
    intro i hi
    cases i with
    | zero => simp [stubs]
    | succ j =>
      simp only [stubs, List.getElem_cons_succ]
      have := h3 j (by simpa [stubs] using hi)
      omega

/-- **S5.** `slice` never indexes out of bounds, returns at most `stop − start` hits, and away
from the prefetched page returns exactly the ids `ordered_ids[start..stop]` in order, the hit at
position `i` with rank `start + i + 1`. -/
theorem slice_spec (p : Page) (start stop : Nat) :
    (∀ a b len, sliceBounds p start stop = some (a, b, len) → a ≤ b ∧ b ≤ len) ∧
      (slice p start stop).length ≤ stop - start ∧
      (start ≠ p.pageOffset →
        (slice p start stop).map (·.1) = (p.orderedIds.drop start).take (stop - start) ∧
        ∀ i (h : i < (slice p start stop).length), ((slice p start stop)[i]).2 = start + i + 1) := by
  refine ⟨?_, ?_, ?_⟩
  · intro a b len h
    unfold sliceBounds at h
    split at h
    · simp only [Option.some.injEq, Prod.mk.injEq] at h
      omega
    · simp only at h
      split at h
      · cases h
      · simp only [Option.some.injEq, Prod.mk.injEq] at h
        omega
  · unfold slice
    split
    · simp only [List.length_take]; omega
    · simp only
      split
      · simp
      · rw [(stubs_spec _ _).2.1]
        simp only [List.length_take, List.length_drop]; omega
  · intro hne
    unfold slice
    simp only [hne, ite_false]
    split
    · rename_i hge
      refine ⟨?_, by intro i h; simp at h⟩
      simp only [List.map_nil]
      symm
      apply List.eq_nil_of_length_eq_zero
      simp only [List.length_take, List.length_drop]
      omega
    · rename_i hlt
      refine ⟨?_, ?_⟩
      · rw [(stubs_spec _ _).1]
        apply List.ext_getElem
        · simp only [List.length_take, List.length_drop]; omega
        · intro i h1 h2
          simp
      · intro i h
        exact (stubs_spec _ _).2.2 i h

/-! ## 3. Permission filter of the index and its request-time correction -/

/-- The permission columns of a document in the index. -/
structure IndexDoc where
  id : Int
  owner : Option Int
  viewers : List Int
  viewerGroups : List Int

structure SearchUser where
  id : Int
  groupIds : List Int

/-- `build_permission_filter`: no owner, or owner, or viewer, or member of a viewer group. -/
def permFilter (u : SearchUser) (d : IndexDoc) : Bool :=
  d.owner.isNone || d.owner == some u.id || decide (u.id ∈ d.viewers) ||
    u.groupIds.any (fun g => decide (g ∈ d.viewerGroups))

/-- `final_query` + `search_ids`: the hits are the documents matching the user query, the
optional filter query and, unless `user` is `None` (superuser), the permission filter. -/
def searchHits (docs : List IndexDoc) (q : IndexDoc → Bool) (fq : Option (IndexDoc → Bool))
    (user : Option SearchUser) : List IndexDoc :=
  docs.filter (fun d =>
    q d &&
      (match fq with
       | none => true
       | some f => f d) &&
      (match user with
       | none => true
       | some u => permFilter u d))

/-- **S6.** Whatever the query and the filter query are, every hit returned for a user who is not
a superuser has no owner, or is owned by the user, or grants view to the user or to one of the
user's groups (as stored in the index). Query text cannot switch the permission filter off: it is
a separate `Must` clause. -/
theorem hits_pass_permission_filter (docs : List IndexDoc) (q : IndexDoc → Bool)
    (fq : Option (IndexDoc → Bool)) (u : SearchUser) (d : IndexDoc)
    (h : d ∈ searchHits docs q fq (some u)) :
    d ∈ docs ∧ q d = true ∧
      (d.owner = none ∨ d.owner = some u.id ∨ u.id ∈ d.viewers ∨
        ∃ g ∈ u.groupIds, g ∈ d.viewerGroups) := by
  unfold searchHits at h
  have h' := List.mem_filter.mp h
  simp only [Bool.and_eq_true] at h'
  refine ⟨h'.1, h'.2.1.1, ?_⟩
  have hp := h'.2.2
  unfold permFilter at hp
  simp only [Bool.or_eq_true, decide_eq_true_eq, List.any_eq_true, Option.isNone_iff_eq_none,
    beq_iff_eq] at hp
  rcases hp with ((h1 | h2) | h3) | h4
  · exact Or.inl h1
  · exact Or.inr (Or.inl h2)
  · exact Or.inr (Or.inr (Or.inl h3))
  · exact Or.inr (Or.inr (Or.inr h4))

/-- `backend::AclPatch`. -/
inductive AclPatch where
  | index
  | patch (deny allow : List Int)
  | only (ids : List Int)

/-- `acl_filter` applied to a document: `perm` is the verdict of the index columns
(`build_permission_filter`), `id` the document id (not negative). -/
def aclMatch (acl : AclPatch) (perm : Bool) (id : Int) : Bool :=
  match acl with
  | .index => perm
  | .only ids => if ids.isEmpty then false else decide (id ∈ ids)
  | .patch deny allow =>
    let base := if deny.isEmpty then perm else perm && !decide (id ∈ deny)
    if allow.isEmpty then base else base || decide (id ∈ allow)

/-- **S7.** Autocomplete with a pending permission change: let `dirty` be the documents whose
index columns may be stale and `visible` what the database says right now. If the index is right
for every document that is not dirty, then with `deny = dirty` and
`allow = dirty ∩ visible` the corrected filter lets a document through exactly if the database
says the user may see it; and with `Only(visible ids)` the index columns are not consulted at
all. A stale index entry never decides. -/
theorem acl_patch_follows_database (indexPerm visible : Int → Bool) (deny allow only : List Int)
    (hclean : ∀ id, id ∉ deny → indexPerm id = visible id)
    (hallow : ∀ id, id ∈ allow ↔ id ∈ deny ∧ visible id = true)
    (honly : ∀ id, id ∈ only ↔ visible id = true) (id : Int) :
    aclMatch (.patch deny allow) (indexPerm id) id = visible id ∧
      (∀ p, aclMatch (.only only) p id = visible id) := by
  constructor
  · unfold aclMatch
    by_cases hd : id ∈ deny
    · have hdne : deny.isEmpty = false := by
        cases deny with
        | nil => cases hd
        | cons _ _ => rfl
      by_cases hv : visible id = true
      · have ha : id ∈ allow := (hallow id).mpr ⟨hd, hv⟩
        have hane : allow.isEmpty = false := by
          cases allow with
          | nil => cases ha
          | cons _ _ => rfl
        simp [hdne, hane, hd, ha, hv]
      · have ha : id ∉ allow := fun h => hv ((hallow id).mp h).2
        have hv' : visible id = false := by simpa using hv
        by_cases hane : allow.isEmpty = true
        · simp [hdne, hane, hd, hv']
        · simp [hdne, hane, hd, ha, hv']
    · have hc := hclean id hd
      have ha : id ∉ allow := fun h => hd ((hallow id).mp h).1
      by_cases hdne : deny.isEmpty = true <;> by_cases hane : allow.isEmpty = true <;>
        simp [hdne, hane, hd, ha, hc]
  · intro p
    unfold aclMatch
    by_cases hv : visible id = true
    · have hm : id ∈ only := (honly id).mpr hv
      have hne : only.isEmpty = false := by
        cases only with
        | nil => cases hm
        | cons _ _ => rfl
      simp [hne, hm, hv]
    · have hm : id ∉ only := fun h => hv ((honly id).mp h)
      have hv' : visible id = false := by simpa using hv
      by_cases hne : only.isEmpty = true
      · simp [hne, hv']
      · simp [hne, hm, hv']

/-! ## 4. The result list: exact path and fast path -/

/-- `_TANTIVY_INTERSECT_THRESHOLD`. -/
def intersectThreshold : Nat := 5000

/-- `FilteredDocuments::ids_in(ids)`: the ids of the ORM set among `ids`, in ORM order
(`filteredOrder` = the whole ORM set in its order). -/
def idsIn (filteredOrder ids : List Int) : List Int := filteredOrder.filter (fun x => decide (x ∈ ids))

/-- `intersect_and_order`. -/
def intersectAndOrder (allIds filteredOrder : List Int) (useTantivySort : Bool) : List Int :=
  if allIds.isEmpty then []
  else if useTantivySort then
    let visible := if allIds.length ≤ intersectThreshold then idsIn filteredOrder allIds else filteredOrder
    allIds.filter (fun x => decide (x ∈ visible))
  else idsIn filteredOrder allIds

/-- **S8.** The exact path returns exactly the index hits that are in the ORM set of the caller
(permission filter and document filters of pl-documents): nothing outside that set, nothing of
it dropped. With index order the result is the ranking with the other ids removed, whether the
small-list or the large-list branch (threshold 5000) ran; with ORM order it is the ORM order. -/
theorem intersect_and_order_exact (allIds filteredOrder : List Int) (useTantivySort : Bool) :
    (∀ x, x ∈ intersectAndOrder allIds filteredOrder useTantivySort ↔
        x ∈ allIds ∧ x ∈ filteredOrder) ∧
      (useTantivySort = true → intersectAndOrder allIds filteredOrder useTantivySort =
        allIds.filter (fun x => decide (x ∈ filteredOrder))) ∧
      (useTantivySort = false → intersectAndOrder allIds filteredOrder useTantivySort =
        filteredOrder.filter (fun x => decide (x ∈ allIds))) := by
  have hsort : intersectAndOrder allIds filteredOrder true =
      allIds.filter (fun x => decide (x ∈ filteredOrder)) := by
    unfold intersectAndOrder
    cases allIds with
    | nil => simp
    | cons a t =>
      simp only [List.isEmpty_cons, Bool.false_eq_true, ite_false, ite_true]
      split
      · apply List.filter_congr
        intro x hx
        apply decide_eq_decide.mpr
        simp only [idsIn, List.mem_filter, decide_eq_true_eq]
        exact ⟨fun h => h.1, fun h => ⟨h, hx⟩⟩
      · rfl
  have horm : intersectAndOrder allIds filteredOrder false =
      filteredOrder.filter (fun x => decide (x ∈ allIds)) := by
    unfold intersectAndOrder
    cases allIds with
    | nil => simp
    | cons a t => simp [idsIn]
  refine ⟨?_, fun h => by subst h; exact hsort, fun h => by subst h; exact horm⟩
  intro x
  cases useTantivySort with
  | true => rw [hsort]; simp [List.mem_filter]
  | false => rw [horm]; simp [List.mem_filter]; exact And.comm

/-- `native_window` after the guards (engine, active user, no filter parameter, clean dirty list,
fresh reader): `ranking` = the index hits with the index permission filter; `window` as passed
to `search_window`. `none` = fall back to the exact path. Result: (ordered ids, page, total). -/
def nativeWindow (ranking : List Int) (window : Option Nat) (off size : Nat)
    (inFiltered : Int → Bool) : Option (List Int × List Int × Nat) :=
  let ids :=
    match window with
    | none => ranking
    | some w => ranking.take (min w ranking.length)
  let page := (ids.drop off).take size
  if page.all inFiltered then some (ids, page, ranking.length) else none

/-- The page and count of the exact path with index order. -/
def exactPage (ranking : List Int) (off size : Nat) (inFiltered : Int → Bool) : List Int × Nat :=
  let ordered := ranking.filter inFiltered
  ((ordered.drop off).take size, ordered.length)

/-- **S9.** The fast path (`PAPERRUST_SEARCH_ENGINE=native`):
* it never serves a document outside the ORM set of the caller, even with a stale index: every
  id of the page it returns was confirmed by the database (`ids_in`), otherwise it falls back;
* when every index hit is in the ORM set (the index is in step), it does not fall back, and page
  and hit count are those of the exact path, for the window "up to the end of the page" as well
  as for the complete list. `off` is any page offset. -/
theorem fast_path_safe_and_exact (ranking : List Int) (off size : Nat)
    (inFiltered : Int → Bool) (hlen : ranking.length ≤ usizeMax) :
    (∀ window ids page total,
        nativeWindow ranking window off size inFiltered = some (ids, page, total) →
        ∀ x ∈ page, inFiltered x = true ∧ x ∈ ranking) ∧
      ((∀ x ∈ ranking, inFiltered x = true) →
        ∀ window, (window = none ∨ window = some (satAdd off size)) →
        ∃ ids, nativeWindow ranking window off size inFiltered =
          some (ids, (exactPage ranking off size inFiltered).1, (exactPage ranking off size inFiltered).2)) := by
  have htake : ranking.take ranking.length = ranking := List.take_of_length_le (Nat.le_refl _)
  constructor
  · intro window ids page total h x hx
    have key : ∀ (l : List Int), (∀ y ∈ l, y ∈ ranking) →
        (if ((l.drop off).take size).all inFiltered then
            some (l, (l.drop off).take size, ranking.length)
          else none) = some (ids, page, total) →
        inFiltered x = true ∧ x ∈ ranking := by
      intro l hl h
      split at h
      · rename_i hall
        simp only [Option.some.injEq, Prod.mk.injEq] at h
        obtain ⟨_, hpage, _⟩ := h
        subst hpage
        exact ⟨List.all_eq_true.mp hall x hx,
          hl x (List.mem_of_mem_drop (List.mem_of_mem_take hx))⟩
      · cases h
    cases window with
    | none => exact key ranking (fun y hy => hy) h
    | some w => exact key _ (fun y hy => List.mem_of_mem_take hy) h
  · intro hsync window hw
    have hfilter : ranking.filter inFiltered = ranking :=
      List.filter_eq_self.mpr hsync
    have hpage : ((match window with
          | none => ranking
          | some w => ranking.take (min w ranking.length)).drop off).take size =
        (ranking.drop off).take size := by
      rcases hw with hw | hw <;> subst hw
      · rfl
      · show ((ranking.take (min (satAdd off size) ranking.length)).drop off).take size = _
        unfold satAdd
        split
        · by_cases hle : off + size ≤ ranking.length
          · rw [Nat.min_eq_left hle]
            exact window_page _ ranking size _ (Nat.le_refl _)
          · rw [Nat.min_eq_right (by omega), htake]
        · rw [Nat.min_eq_right (by omega), htake]
    unfold nativeWindow exactPage
    simp only [hfilter]
    rw [hpage]
    have hall : ((ranking.drop off).take size).all inFiltered = true := by
      apply List.all_eq_true.mpr
      intro x hx
      exact hsync x (List.mem_of_mem_drop (List.mem_of_mem_take hx))
    simp only [hall, ite_true]
    exact ⟨_, rfl⟩

/-! ## 5. More like this -/

/-- `more_like_this_ids` without a limit: the ranking without the source document. -/
def moreLikeAll (ranking : List Int) (docId : Int) : List Int :=
  ranking.filter (fun x => !(x == docId))

/-- `more_like_this_window` with `window = Some(w)`: rank `w + 1` hits (the source document may
be among them), drop the source, cut to `w`. -/
def moreLikeWindow (ranking : List Int) (docId : Int) (w : Nat) : List Int :=
  ((ranking.take (min (satAdd w 1) ranking.length)).filter (fun x => !(x == docId))).take w

theorem filter_ne_self_of_not_mem (l : List Int) (s : Int) (h : s ∉ l) :
    l.filter (fun x => !(x == s)) = l := by
  apply List.filter_eq_self.mpr
  intro x hx
  have : x ≠ s := fun e => h (e ▸ hx)
  simpa using this

theorem mlt_window_aux (s : Int) : ∀ (l : List Int) (w : Nat), l.Nodup →
    ((l.take (w + 1)).filter (fun x => !(x == s))).take w = (l.filter (fun x => !(x == s))).take w := by
  intro l
  induction l with
  | nil => intro w _; simp
  | cons a t ih =>
    intro w hnd
    have hnd' := List.nodup_cons.mp hnd
    by_cases ha : a = s
    · subst ha
      have h1 : t.filter (fun x => !(x == a)) = t := filter_ne_self_of_not_mem t a hnd'.1
      have h2 : (t.take w).filter (fun x => !(x == a)) = t.take w :=
        filter_ne_self_of_not_mem _ a (fun h => hnd'.1 (List.mem_of_mem_take h))
      simp only [List.take_succ_cons, List.filter_cons, beq_self_eq_true, Bool.not_true,
        Bool.false_eq_true, ite_false, h1, h2]
      exact take_take_le t w w (Nat.le_refl _)
    · have hne : (!(a == s)) = true := by simpa using ha
      cases w with
      | zero => simp
      | succ w' =>
        simp only [List.take_succ_cons, List.filter_cons, hne, ite_true]
        rw [ih w' hnd'.2]

/-- **S10.** The window variant of "more like this" returns the first `w` entries of the full
list without the source document, wherever the source document stands in the ranking (ids in a
ranking are distinct). -/
theorem more_like_window_is_prefix (ranking : List Int) (docId : Int) (w : Nat)
    (hnd : ranking.Nodup) (hlen : ranking.length ≤ usizeMax) :
    moreLikeWindow ranking docId w = (moreLikeAll ranking docId).take w ∧
      docId ∉ moreLikeWindow ranking docId w := by
  have htake : ranking.take ranking.length = ranking := List.take_of_length_le (Nat.le_refl _)
  have heq : moreLikeWindow ranking docId w = (moreLikeAll ranking docId).take w := by
    unfold moreLikeWindow moreLikeAll satAdd
    split
    · by_cases hle : w + 1 ≤ ranking.length
      · rw [Nat.min_eq_left hle]
        exact mlt_window_aux docId ranking w hnd
      · rw [Nat.min_eq_right (by omega), htake]
    · rw [Nat.min_eq_right (by omega), htake]
  refine ⟨heq, ?_⟩
  rw [heq]
  intro h
  have := List.mem_of_mem_take h
  unfold moreLikeAll at this
  have h2 := (List.mem_filter.mp this).2
  simp at h2

inductive MoreLike where
  | ok (root : Int)
  | invalid
deriving DecidableEq

/-- `more_like_lookup` + `more_like_outcome`: `doc` = (root id, owner of the root) of the
non-deleted document, `none` if there is none; `user` = `None` on the list path of a superuser;
`grant` = guardian's answer for a foreign owned document. -/
def moreLikeLookup (doc : Option (Int × Option Int))
    (user : Option (Int × Bool × Bool)) (grant : Bool) : MoreLike :=
  match doc with
  | none => .invalid
  | some (root, owner) =>
    let allowed :=
      match user with
      | none => true
      | some (uid, active, superuser) =>
        match owner with
        | none => true
        | some o => if o = uid then true else if !active then false else if superuser then true else grant
    if allowed then .ok root else .invalid

/-- **S11.** `more_like_id` for a document the caller may not see answers exactly like an id that
does not exist; an ordinary active user gets a result only for a document without owner, an own
one, or one with a view grant. -/
theorem more_like_hidden_is_missing (root uid : Int) (owner : Option Int) (grant : Bool) :
    (owner ≠ none → owner ≠ some uid → grant = false →
        moreLikeLookup (some (root, owner)) (some (uid, true, false)) grant =
          moreLikeLookup none (some (uid, true, false)) grant) ∧
      (∀ r, moreLikeLookup (some (root, owner)) (some (uid, true, false)) grant = .ok r →
        r = root ∧ (owner = none ∨ owner = some uid ∨ grant = true)) := by
  constructor
  · intro h1 h2 h3
    cases owner with
    | none => exact absurd rfl h1
    | some o =>
      have : o ≠ uid := fun e => h2 (by rw [e])
      simp [moreLikeLookup, this, h3]
  · intro r h
    cases owner with
    | none =>
      simp [moreLikeLookup] at h
      exact ⟨h.symm, Or.inl rfl⟩
    | some o =>
      by_cases ho : o = uid
      · subst ho
        simp [moreLikeLookup] at h
        exact ⟨h.symm, Or.inr (Or.inl rfl)⟩
      · cases grant with
        | true =>
          simp [moreLikeLookup, ho] at h
          exact ⟨h.symm, Or.inr (Or.inr rfl)⟩
        | false => simp [moreLikeLookup, ho] at h

/-! ## 6. Autocomplete limit -/

/-- `AUTOCOMPLETE_MAX_LIMIT`. -/
def autocompleteMax : Nat := 100

/-- `autocomplete_limit`: `raw` = the parameter (`none` = absent) after `py_int`
(`some none` = not an integer); result `none` = 400 "Invalid limit". -/
def autocompleteLimit (raw : Option (Option Int)) : Option Nat :=
  match raw with
  | none => some 10
  | some none => none
  | some (some l) =>
    if l > 0 then some (min (if l.toNat ≤ usizeMax then l.toNat else usizeMax) autocompleteMax)
    else none

/-- **S12.** The number of words an autocomplete request asks for is always between 1 and 100
(10 without the parameter); zero, a negative number or a non-number is refused, a huge number is
cut to 100 and never wraps. -/
theorem autocomplete_limit_bounded (raw : Option (Option Int)) (n : Nat)
    (h : autocompleteLimit raw = some n) :
    1 ≤ n ∧ n ≤ 100 ∧ (raw = none → n = 10) ∧
      (∀ l, raw = some (some l) → 0 < l ∧ (l ≤ 100 → (n : Int) = l) ∧ (l > 100 → n = 100)) := by
  unfold autocompleteLimit autocompleteMax usizeMax at h
  cases raw with
  | none =>
    simp only [Option.some.injEq] at h
    subst h
    exact ⟨by omega, by omega, fun _ => rfl, by intro l hl; cases hl⟩
  | some o =>
    cases o with
    | none => cases h
    | some l =>
      simp only at h
      split at h
      · rename_i hpos
        simp only [Option.some.injEq] at h
        have ht : (l.toNat : Int) = l := Int.toNat_of_nonneg (by omega)
        have key : 1 ≤ n ∧ n ≤ 100 ∧ (l ≤ 100 → (n : Int) = l) ∧ (l > 100 → n = 100) := by
          split at h <;> omega
        refine ⟨key.1, key.2.1, (fun hc => by cases hc), ?_⟩
        intro l' hl'
        simp only [Option.some.injEq] at hl'
        subst hl'
        exact ⟨hpos, key.2.2.1, key.2.2.2⟩
      · cases h

/-! ## 7. Group nesting of the query parser (`do_groups`) -/

/-- `MAX_GROUP_NESTING_DEPTH`. -/
def maxNesting : Nat := 200

inductive Tok where
  | open | close | other

structure GState where
  /-- `stack.len()` -/
  stack : Nat
  /-- `overflow_depth` -/
  overflow : Nat
  /-- a "too deep" error node was emitted -/
  errors : Nat

/-- One round of the loop of `do_groups`. -/
def gStep (s : GState) : Tok → GState
  | .open =>
    if s.overflow > 0 ∨ s.stack ≥ maxNesting then { s with overflow := s.overflow + 1 }
    else { s with stack := s.stack + 1 }
  | .close =>
    if s.overflow > 0 then
      if s.overflow - 1 = 0 then { s with overflow := 0, errors := s.errors + 1 }
      else { s with overflow := s.overflow - 1 }
    else if s.stack > 1 then { s with stack := s.stack - 1 }
    else s
  | .other => s

def gRun (s : GState) (toks : List Tok) : GState := toks.foldl gStep s

/-- **S13.** For every query text, however many parentheses it has and however unbalanced, the
group stack of the parser holds between 1 and 200 groups at every moment: the nesting of the
syntax tree handed to the later (recursive) passes is bounded, and a closing parenthesis without
an opening one never pops the root group. -/
theorem group_nesting_bounded (toks : List Tok) :
    1 ≤ (gRun ⟨1, 0, 0⟩ toks).stack ∧ (gRun ⟨1, 0, 0⟩ toks).stack ≤ 200 := by
  have inv : ∀ (toks : List Tok) (s : GState), 1 ≤ s.stack ∧ s.stack ≤ maxNesting →
      1 ≤ (gRun s toks).stack ∧ (gRun s toks).stack ≤ maxNesting := by
    intro toks
    induction toks with
    | nil => intro s h; exact h
    | cons t ts ih =>
      intro s h
      have hstep : 1 ≤ (gStep s t).stack ∧ (gStep s t).stack ≤ maxNesting := by
        cases t with
        | «open» =>
          simp only [gStep]
          split
          · exact h
          · show 1 ≤ s.stack + 1 ∧ s.stack + 1 ≤ maxNesting
            omega
        | close =>
          simp only [gStep]
          split
          · split <;> exact h
          · split
            · show 1 ≤ s.stack - 1 ∧ s.stack - 1 ≤ maxNesting
              omega
            · exact h
        | other => exact h
      exact ih (gStep s t) hstep
  have := inv toks ⟨1, 0, 0⟩ (by simp [maxNesting])
  simpa [maxNesting] using this

/-! ## 8. Date arithmetic of date queries -/

/-- `is_leap`. -/
def isLeap (y : Int) : Bool := (y % 4 == 0 && y % 100 != 0) || y % 400 == 0

/-- `days_in_month` (0 stands for the `Err` of an invalid month). -/
def dim (y m : Int) : Int :=
  if m = 1 ∨ m = 3 ∨ m = 5 ∨ m = 7 ∨ m = 8 ∨ m = 10 ∨ m = 12 then 31
  else if m = 4 ∨ m = 6 ∨ m = 9 ∨ m = 11 then 30
  else if m = 2 then (if isLeap y then 29 else 28)
  else 0

theorem dim_range (y m : Int) (h : 1 ≤ m ∧ m ≤ 12) : 28 ≤ dim y m ∧ dim y m ≤ 31 := by
  unfold dim
  split
  · omega
  · split
    · omega
    · split
      · split <;> omega
      · omega

theorem dim_jan_dec (y : Int) : dim y 1 = 31 ∧ dim y 12 = 31 := by
  constructor <;> simp [dim]

/-- `add_months_date(y, m, d, months)`: (year, month, day) or `none` (`DErr::Value`). -/
def addMonths (y m d months : Int) : Option (Int × Int × Int) :=
  let total := y * 12 + (m - 1) + months
  let ny := total / 12
  let nm := total % 12 + 1
  if ¬(1 ≤ ny ∧ ny ≤ 9999) then none
  else some (ny, nm, min d (dim ny nm))

/-- **S14.** Month arithmetic of relative dates ("3 months ago", "next year"): the result is a
real calendar date in the years 1 to 9999, exactly `months` months away from the start month
(counting months as `year·12 + month`), with the day kept or, where the target month is shorter,
cut to its last day; years outside 1…9999 are an error and never wrap. -/
theorem add_months_exact (y m d months ny nm nd : Int) (hm : 1 ≤ m ∧ m ≤ 12) (hd : 1 ≤ d)
    (h : addMonths y m d months = some (ny, nm, nd)) :
    1 ≤ ny ∧ ny ≤ 9999 ∧ 1 ≤ nm ∧ nm ≤ 12 ∧ ny * 12 + nm = y * 12 + m + months ∧
      1 ≤ nd ∧ nd ≤ dim ny nm ∧ nd ≤ d ∧ (d ≤ dim ny nm → nd = d) ∧
      (months = 0 → ny = y ∧ nm = m) := by
  unfold addMonths at h
  simp only at h
  split at h
  · cases h
  · rename_i hy
    simp only [Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨h1, h2, h3⟩ := h
    have hnm : 1 ≤ nm ∧ nm ≤ 12 := by omega
    have hdim := dim_range ny nm hnm
    rw [h1, h2] at h3
    refine ⟨by omega, by omega, hnm.1, hnm.2, by omega, by omega, by omega, by omega, by omega, ?_⟩
    intro h0; omega

/-- `relative_days(current_wday, wday, dir)`. -/
def relativeDays (cur wday dir : Int) : Int :=
  if cur = wday then 7 * dir
  else if dir = 1 then (wday + 7 - cur) % 7
  else -((cur + 7 - wday) % 7)

/-- **S15.** "next <weekday>" / "last <weekday>": the day offset lands on the wanted weekday and
is the nearest one strictly in the asked direction, 1 to 7 days ahead for `dir = 1` and 1 to 7
days back for `dir = −1` (the same weekday means a full week, never today). -/
theorem relative_days_exact (cur wday dir : Int) (hc : 0 ≤ cur ∧ cur < 7) (hw : 0 ≤ wday ∧ wday < 7)
    (hdir : dir = 1 ∨ dir = -1) :
    (cur + relativeDays cur wday dir) % 7 = wday ∧
      (dir = 1 → 1 ≤ relativeDays cur wday dir ∧ relativeDays cur wday dir ≤ 7) ∧
      (dir = -1 → -7 ≤ relativeDays cur wday dir ∧ relativeDays cur wday dir ≤ -1) := by
  rcases hdir with h | h <;> subst h
  · have hr : relativeDays cur wday 1 = if cur = wday then 7 else (wday + 7 - cur) % 7 := by
      unfold relativeDays; split <;> simp
    rw [hr]
    refine ⟨?_, fun _ => ?_, fun h => absurd h (by omega)⟩ <;> split <;> omega
  · have hr : relativeDays cur wday (-1) = if cur = wday then -7 else -((cur + 7 - wday) % 7) := by
      unfold relativeDays; split <;> simp
    rw [hr]
    refine ⟨?_, fun h => absurd h (by omega), fun _ => ?_⟩ <;> split <;> omega

/-- A point in time as `py_datetime` checks it. -/
structure DT where
  year : Int
  month : Int
  day : Int
  hour : Int
  minute : Int
  second : Int
  micro : Int

/-- `py_datetime`. -/
def pyDatetime (y m d h mi s us : Int) : Option DT :=
  if 1 ≤ y ∧ y ≤ 9999 ∧ 1 ≤ m ∧ m ≤ 12 ∧ 1 ≤ d ∧ d ≤ dim y m ∧ 0 ≤ h ∧ h ≤ 23 ∧
      0 ≤ mi ∧ mi ≤ 59 ∧ 0 ≤ s ∧ s ≤ 59 ∧ 0 ≤ us ∧ us ≤ 999999 then
    some ⟨y, m, d, h, mi, s, us⟩
  else none

/-- `times::Adt` (an "ambiguous datetime": a missing unit is `none`). -/
structure Adt where
  year : Option Int
  month : Option Int
  day : Option Int
  hour : Option Int
  minute : Option Int
  second : Option Int
  micro : Option Int

/-- `Adt::floor`. -/
def Adt.floor (a : Adt) : Option DT :=
  match a.year with
  | none => none
  | some y =>
    pyDatetime y (a.month.getD 1) (a.day.getD 1) (a.hour.getD 0) (a.minute.getD 0)
      (a.second.getD 0) (a.micro.getD 0)

/-- `Adt::ceil`. -/
def Adt.ceil (a : Adt) : Option DT :=
  match a.year with
  | none => none
  | some y =>
    pyDatetime y (a.month.getD 12) (a.day.getD (dim y (a.month.getD 12))) (a.hour.getD 23)
      (a.minute.getD 59) (a.second.getD 59) (a.micro.getD 999999)

theorem getD_between (o : Option Int) (lo hi : Int) (hlh : lo ≤ hi)
    (h : lo ≤ o.getD lo ∧ o.getD lo ≤ hi) :
    lo ≤ o.getD hi ∧ o.getD hi ≤ hi ∧ o.getD lo ≤ o.getD hi ∧ (∀ v, o = some v → o.getD hi = v ∧ o.getD lo = v) ∧
      (o = none → o.getD lo = lo ∧ o.getD hi = hi) := by
  cases o with
  | none => simp; omega
  | some v => simp at h ⊢; omega

/-- **S16.** The range of a date value (`created:2024`, `added:2024-02`, …): whenever the start
of the period exists, its end exists too, lies in the same year and is not before the start in
any unit; every unit the user wrote is kept in both; a missing month runs from January to
December, a missing day from the 1st to the last day of that month (29 February in leap years),
a missing time from 00:00:00.000000 to 23:59:59.999999. -/
theorem date_range_covers_period (a : Adt) (f : DT) (hf : a.floor = some f) :
    ∃ c, a.ceil = some c ∧ f.year = c.year ∧ f.month ≤ c.month ∧ f.day ≤ c.day ∧
      f.hour ≤ c.hour ∧ f.minute ≤ c.minute ∧ f.second ≤ c.second ∧ f.micro ≤ c.micro ∧
      (∀ v, a.month = some v → f.month = v ∧ c.month = v) ∧
      (a.month = none → f.month = 1 ∧ c.month = 12) ∧
      (∀ v, a.day = some v → f.day = v ∧ c.day = v) ∧
      (a.day = none → f.day = 1 ∧ c.day = dim c.year c.month) ∧
      (a.hour = none → a.minute = none → a.second = none → a.micro = none →
        f.hour = 0 ∧ f.minute = 0 ∧ f.second = 0 ∧ f.micro = 0 ∧
        c.hour = 23 ∧ c.minute = 59 ∧ c.second = 59 ∧ c.micro = 999999) := by
  unfold Adt.floor at hf
  cases hy : a.year with
  | none => simp [hy] at hf
  | some y =>
    simp only [hy] at hf
    unfold pyDatetime at hf
    split at hf
    · rename_i hc
      simp only [Option.some.injEq] at hf
      subst hf
      obtain ⟨hy1, hy2, hm1, hm2, hd1, hd2, hh1, hh2, hmi1, hmi2, hs1, hs2, hu1, hu2⟩ := hc
      have hmo := getD_between a.month 1 12 (by omega) ⟨hm1, hm2⟩
      have hho := getD_between a.hour 0 23 (by omega) ⟨hh1, hh2⟩
      have hmin := getD_between a.minute 0 59 (by omega) ⟨hmi1, hmi2⟩
      have hse := getD_between a.second 0 59 (by omega) ⟨hs1, hs2⟩
      have hmc := getD_between a.micro 0 999999 (by omega) ⟨hu1, hu2⟩
      have hdimc := dim_range y (a.month.getD 12) ⟨hmo.1, hmo.2.1⟩
      -- the day of the end
      have hday : 1 ≤ a.day.getD (dim y (a.month.getD 12)) ∧
          a.day.getD (dim y (a.month.getD 12)) ≤ dim y (a.month.getD 12) ∧
          a.day.getD 1 ≤ a.day.getD (dim y (a.month.getD 12)) := by
        cases hdy : a.day with
        | none => simp; omega
        | some d =>
          simp only [hdy, Option.getD_some] at hd1 hd2 ⊢
          cases hmth : a.month with
          | none =>
            simp only [hmth, Option.getD_none] at hd2 ⊢
            rw [(dim_jan_dec y).1] at hd2
            rw [(dim_jan_dec y).2]
            omega
          | some m =>
            simp only [hmth, Option.getD_some] at hd2 ⊢
            omega
      refine ⟨⟨y, a.month.getD 12, a.day.getD (dim y (a.month.getD 12)), a.hour.getD 23,
        a.minute.getD 59, a.second.getD 59, a.micro.getD 999999⟩, ?_, rfl, hmo.2.2.1, hday.2.2,
        hho.2.2.1, hmin.2.2.1, hse.2.2.1, hmc.2.2.1, ?_, ?_, ?_, ?_, ?_⟩
      · unfold Adt.ceil pyDatetime
        simp only [hy]
        have hcond : 1 ≤ y ∧ y ≤ 9999 ∧ 1 ≤ a.month.getD 12 ∧ a.month.getD 12 ≤ 12 ∧
            1 ≤ a.day.getD (dim y (a.month.getD 12)) ∧
            a.day.getD (dim y (a.month.getD 12)) ≤ dim y (a.month.getD 12) ∧
            0 ≤ a.hour.getD 23 ∧ a.hour.getD 23 ≤ 23 ∧ 0 ≤ a.minute.getD 59 ∧ a.minute.getD 59 ≤ 59 ∧
            0 ≤ a.second.getD 59 ∧ a.second.getD 59 ≤ 59 ∧ 0 ≤ a.micro.getD 999999 ∧
            a.micro.getD 999999 ≤ 999999 :=
          ⟨hy1, hy2, hmo.1, hmo.2.1, hday.1, hday.2.1, hho.1, hho.2.1, hmin.1, hmin.2.1, hse.1,
            hse.2.1, hmc.1, hmc.2.1⟩
        split
        · rfl
        · rename_i hneg; exact absurd hcond hneg
      · intro v hv
        have := hmo.2.2.2.1 v hv
        exact ⟨this.2, this.1⟩
      · intro hn
        exact hmo.2.2.2.2 hn
      · intro v hv
        simp [hv]
      · intro hn
        simp [hn]
      · intro h1 h2 h3 h4
        simp [h1, h2, h3, h4]
    · cases hf

end PaperRustProof.Search

#print axioms PaperRustProof.Search.search_params_exclusive
#print axioms PaperRustProof.Search.query_length_bounded
#print axioms PaperRustProof.Search.Finding.first_rank_overflows
#print axioms PaperRustProof.Search.first_rank_safe
#print axioms PaperRustProof.Search.page_slice_exact
#print axioms PaperRustProof.Search.slice_spec
#print axioms PaperRustProof.Search.hits_pass_permission_filter
#print axioms PaperRustProof.Search.acl_patch_follows_database
#print axioms PaperRustProof.Search.intersect_and_order_exact
#print axioms PaperRustProof.Search.fast_path_safe_and_exact
#print axioms PaperRustProof.Search.more_like_window_is_prefix
#print axioms PaperRustProof.Search.more_like_hidden_is_missing
#print axioms PaperRustProof.Search.autocomplete_limit_bounded
#print axioms PaperRustProof.Search.group_nesting_bounded
#print axioms PaperRustProof.Search.add_months_exact
#print axioms PaperRustProof.Search.relative_days_exact
#print axioms PaperRustProof.Search.date_range_covers_period
