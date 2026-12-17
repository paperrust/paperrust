/-
  pl-store: the repository over PostgreSQL behind the v2 API.

  (pl-store builds no storage paths; file names and the media root are in pl-templating / pl-files /
  pl-core and are covered in `Templating.lean` and `Files.lean`.)

  Rust modelled (crates/pl-store/src):
  * `perm.rs`      : `require`, `access`
  * `lib.rs`       : `visible_ids_sql_for` (the model-permission gate)
  * `legacy.rs`    : `check_rev`, `locked_write`
  * `objects.rs`   : the limit of `list`, the keyset page (`limit + 1`, `more`, `truncate`,
                     `next_cursor`), `like_pattern`
  * `documents.rs` : the limit of `query`, the same keyset page
  * `sync.rs`      : `tag_rule`, `view_params`
  * `rules.rs`     : the `set` closure of `to_params`
  * `textcache.rs` : `HitSet::with_layout` / `contains` / `in_set` (bitmask), `ranges`

  Modelling assumptions:
  * `User::has_perm` is a given function. Object grants (guardian / grant index) are booleans
    per object and action, as `grants` returns them.
  * `locked_write`: the advisory lock is held (two writers of one object run one after the other);
    reading `rev` under the lock gives `none` when the object is gone. A successful v1 write
    raises `rev` by one (trigger of the sync capture).
  * Keyset paging: the rows of a list are a strictly increasing list of keys (the key is the pair
    (sort value, id); ids are unique, and PostgreSQL uses one order for `ORDER BY` and for the
    cursor comparison). The table does not change between pages.
  * The bitmask is a function (byte index, bit index) → bit; `bitmap[i / 8] |= 1 << (i % 8)` sets
    one of them. PostgreSQL `get_bit(bytea, n)` reads byte `n / 8`, bit `n % 8`.
  * `ranges`: block numbers are natural numbers; a range covers `lo ≤ block < hi`, an absent bound
    is open (`range_query`).
  * Not modelled: the SQL builders (`docsql.rs`), row visibility itself (pl-authz, see
    `Authz.lean`), the snapshot test of the text cache (`xmin` / `age`), `cursor_value` (date
    parsing), `map_error`, identity creation (`ident.rs`), the data model stages.
-/

namespace PaperRustProof.Store

/-! ## 1. Permissions -/

structure User where
  id : Nat
  active : Bool
  superuser : Bool
  hasPerm : String → Bool

/-- `perm::require`. -/
def require (u : User) (perm : String) : Bool := u.active && u.hasPerm perm

/-- `visible_ids_sql_for`: the set a side-table query (timeline) may join against. -/
def visibleIds (u : User) (viewPerm : String) (visible : List Nat) : List Nat :=
  if require u viewPerm then visible else []

/-- `perm::access` for one action: `modelPerm` = `user.has_perm(model.perm(action))`, `grant` = the
object permission from `grants`. -/
def objAccess (u : User) (modelPerm : Bool) (owner : Option Nat) (grant : Bool) : Bool :=
  if !modelPerm then false
  else if u.superuser || owner.isNone || owner == some u.id then true
  else grant

/-- **ST1.** `can_change` / `can_delete` are reported exactly when the user holds the model
permission and is superuser, or the object has no owner, or it is their own, or an object
permission was granted. Without the model permission an owner or a superuser flag does not help;
and an inactive user or one without the view permission gets an empty id set for side tables. -/
theorem access_spec (u : User) (modelPerm : Bool) (owner : Option Nat) (grant : Bool) (perm : String)
    (visible : List Nat) :
    (objAccess u modelPerm owner grant = true ↔
      modelPerm = true ∧ (u.superuser = true ∨ owner = none ∨ owner = some u.id ∨ grant = true)) ∧
    ((u.active = false ∨ u.hasPerm perm = false) → visibleIds u perm visible = []) := by
  constructor
  · unfold objAccess
    cases modelPerm <;> cases hs : u.superuser <;> cases owner <;> cases grant <;> simp
  · intro h
    unfold visibleIds require
    rcases h with h | h <;> simp [h]

/-! ## 2. `If-Match` and the write under the object lock -/

inductive WriteResult where
  | written
  | revMismatch (current : Nat)
  | notFound
  | writeFailed
deriving DecidableEq

structure WriteOutcome where
  result : WriteResult
  /-- `lock.release().await` ran -/
  released : Bool
  /-- the v1 write was called -/
  called : Bool

/-- `check_rev`. -/
def checkRev (ifMatch : Option Nat) (current : Nat) : Option Nat :=
  match ifMatch with
  | some r => if r ≠ current then some current else none
  | none => none

/-- `locked_write`: `currentRev` = `rev` read after the lock was granted (`none`: object gone),
`writeOk` = the v1 handler succeeded. -/
def lockedWrite (ifMatch : Option Nat) (currentRev : Option Nat) (writeOk : Bool) : WriteOutcome :=
  match currentRev with
  | none => ⟨.notFound, true, false⟩
  | some cur =>
    match checkRev ifMatch cur with
    | some c => ⟨.revMismatch c, true, false⟩
    | none => ⟨if writeOk then .written else .writeFailed, true, true⟩

/-- **ST2.** The v1 write is called only if the object still exists and the caller's `If-Match`
(when given) equals the revision read under the lock; a mismatch reports the current revision
(412); and the lock is released on every path. -/
theorem locked_write_spec (ifMatch currentRev : Option Nat) (writeOk : Bool) :
    (lockedWrite ifMatch currentRev writeOk).released = true ∧
    ((lockedWrite ifMatch currentRev writeOk).called = true ↔
      ∃ cur, currentRev = some cur ∧ (ifMatch = none ∨ ifMatch = some cur)) ∧
    (∀ c, (lockedWrite ifMatch currentRev writeOk).result = .revMismatch c → currentRev = some c) := by
  unfold lockedWrite checkRev
  cases currentRev with
  | none => simp
  | some cur =>
    cases ifMatch with
    | none => cases writeOk <;> simp
    | some r =>
      by_cases h : r = cur
      · subst h; cases writeOk <;> simp
      · simp [h]

/-- Revision after a write attempt (a successful write raises it). -/
def revAfter (rev : Nat) (o : WriteOutcome) : Nat := if o.result = .written then rev + 1 else rev

/-- **ST3.** No lost update: of two writers that both send the same `If-Match`, at most one
writes; the second one is answered with the revision the first one produced. -/
theorem second_writer_is_refused (r rev : Nat) (ok1 ok2 : Bool) :
    let w1 := lockedWrite (some r) (some rev) ok1
    let w2 := lockedWrite (some r) (some (revAfter rev w1)) ok2
    w1.result = .written → w2.result = .revMismatch (rev + 1) ∧ w2.called = false := by
  intro w1 w2 h
  have hr : r = rev := by
    simp only [w1, lockedWrite, checkRev] at h
    by_cases hc : r = rev
    · exact hc
    · simp [hc] at h
  subst hr
  have h1 : revAfter r w1 = r + 1 := by simp [revAfter, h]
  simp only [w2, h1, lockedWrite, checkRev]
  simp

/-! ## 3. Paging -/

/-- `objects::list`: `req.limit` → the limit used. -/
def objLimit (req : Int) : Int := if req ≤ 0 then 100 else (if req ≤ 1000 then req else 1000)

/-- `documents::query`: `none` = field error. -/
def docLimit (req : Option Int) : Option Int :=
  match req with
  | none => some 100
  | some l => if 1 ≤ l ∧ l ≤ 1000 then some l else none

/-- **ST4.** The page size is always between 1 and 1000, so the casts `(limit + 1) as u64` and
`limit as usize` keep the value; the document query refuses a limit outside that range instead of
clamping it. -/
theorem limit_bounds (req : Int) (oreq : Option Int) :
    (1 ≤ objLimit req ∧ objLimit req ≤ 1000) ∧
      (∀ l, docLimit oreq = some l → 1 ≤ l ∧ l ≤ 1000) ∧
      (∀ l, oreq = some l → (l < 1 ∨ l > 1000) → docLimit oreq = none) := by
  refine ⟨?_, ?_, ?_⟩
  · unfold objLimit
    by_cases h1 : req ≤ 0
    · simp [h1]
    · by_cases h2 : req ≤ 1000 <;> simp [h1, h2] <;> omega
  · intro l h
    unfold docLimit at h
    cases oreq with
    | none => simp at h; omega
    | some v =>
      by_cases hv : 1 ≤ v ∧ v ≤ 1000
      · simp [hv] at h; omega
      · simp [hv] at h
  · rintro l rfl h
    unfold docLimit
    have : ¬ (1 ≤ l ∧ l ≤ 1000) := by omega
    simp [this]

/-- The rows after the cursor (`WHERE (col, id) > cursor`). -/
def remaining (rows : List Nat) (cur : Option Nat) : List Nat :=
  match cur with
  | none => rows
  | some c => rows.filter (fun x => decide (c < x))

/-- One page: the query with the cursor predicate and `LIMIT limit + 1`, then `more`, `truncate`
and `next_cursor` (the key of the last returned row). -/
def page (rows : List Nat) (limit : Nat) (cur : Option Nat) : List Nat × Option Nat :=
  let fetched := (remaining rows cur).take (limit + 1)
  let items := fetched.take limit
  (items, if fetched.length > limit then items.getLast? else none)

/-- A client that follows `next_cursor` until it is absent; the pages concatenated. -/
def walk (rows : List Nat) (limit : Nat) : Nat → Option Nat → List Nat
  | 0, _ => []
  | fuel + 1, cur =>
    match page rows limit cur with
    | (items, none) => items
    | (items, some c) => items ++ walk rows limit fuel (some c)

theorem filter_after (a b : List Nat) (c : Nat) (h : (a ++ c :: b).Pairwise (· < ·)) :
    (a ++ c :: b).filter (fun x => decide (c < x)) = b := by
  rw [List.pairwise_append] at h
  obtain ⟨_, hcb, hacb⟩ := h
  rw [List.pairwise_cons] at hcb
  rw [List.filter_append]
  have h1 : a.filter (fun x => decide (c < x)) = [] := by
    rw [List.filter_eq_nil_iff]
    intro x hx
    have := hacb x hx c List.mem_cons_self
    simp; omega
  have h2 : (c :: b).filter (fun x => decide (c < x)) = b := by
    simp only [List.filter, Nat.lt_irrefl, decide_false]
    rw [List.filter_eq_self]
    intro x hx
    simpa using hcb.1 x hx
  rw [h1, h2, List.nil_append]

theorem page_items (rows : List Nat) (limit : Nat) (cur : Option Nat) : (page rows limit cur).1.length ≤ limit := by
  unfold page
  simp only [List.length_take]
  omega

theorem walk_complete (rows : List Nat) (limit : Nat) (hs : rows.Pairwise (· < ·)) (hl : 1 ≤ limit) :
    ∀ fuel (done rem : List Nat) (cur : Option Nat), rows = done ++ rem → rem.length < fuel →
      ((cur = none ∧ done = []) ∨ ∃ d c, done = d ++ [c] ∧ cur = some c) →
      walk rows limit fuel cur = rem := by
  intro fuel
  induction fuel with
  | zero => intro done rem cur _ h; omega
  | succ fuel ih =>
    intro done rem cur hrows hfuel hcur
    have hrem : remaining rows cur = rem := by
      rcases hcur with ⟨rfl, rfl⟩ | ⟨d, c, rfl, rfl⟩
      · simpa [remaining] using hrows
      · simp only [remaining]
        have hr : rows = d ++ c :: rem := by rw [hrows]; simp
        rw [hr]
        exact filter_after d rem c (hr ▸ hs)
    have hmin : min limit (limit + 1) = limit := by omega
    by_cases hmore : rem.length > limit
    · have hlen : min (limit + 1) rem.length > limit := by omega
      have hpage : page rows limit cur = (rem.take limit, (rem.take limit).getLast?) := by
        unfold page
        simp [hrem, List.take_take, List.length_take, hmin, hlen]
      cases hlast : (rem.take limit).getLast? with
      | none =>
        rw [List.getLast?_eq_none_iff] at hlast
        have : (rem.take limit).length = 0 := by rw [hlast]; rfl
        rw [List.length_take] at this
        omega
      | some c =>
        obtain ⟨d, hd⟩ := List.getLast?_eq_some_iff.mp hlast
        have hrows' : rows = (done ++ rem.take limit) ++ rem.drop limit := by
          rw [List.append_assoc, List.take_append_drop]; exact hrows
        have := ih (done ++ rem.take limit) (rem.drop limit) (some c) hrows'
          (by rw [List.length_drop]; omega)
          (Or.inr ⟨done ++ d, c, by rw [hd, List.append_assoc], rfl⟩)
        unfold walk
        rw [hpage, hlast]
        simp only
        rw [this, List.take_append_drop]
    · have hlen : ¬ min (limit + 1) rem.length > limit := by omega
      have hpage : page rows limit cur = (rem.take limit, none) := by
        unfold page
        simp [hrem, List.take_take, List.length_take, hmin, hlen]
      unfold walk
      rw [hpage]
      simp only
      exact List.take_of_length_le (by omega)

/-- **ST5.** Keyset paging is complete and free of duplicates: a client that starts without a
cursor and follows `next_cursor` receives every row of the list exactly once and in order, in
pages of at most `limit` rows, and the last page carries no cursor. This holds for every limit of
at least 1 and for lists of any length, including a length that is a multiple of the limit. -/
theorem paging_returns_every_row_once (rows : List Nat) (limit : Nat) (hs : rows.Pairwise (· < ·)) (hl : 1 ≤ limit) :
    walk rows limit (rows.length + 1) none = rows ∧ ∀ cur, (page rows limit cur).1.length ≤ limit :=
  ⟨walk_complete rows limit hs hl (rows.length + 1) [] rows none rfl (by omega) (Or.inl ⟨rfl, rfl⟩),
    page_items rows limit⟩

/-! ## 4. `sync/resolve`: tags and saved views -/

inductive Mode where
  | any | all
deriving DecidableEq

/-- `tag_rule`: `map t` = the id of a known, live tag. `none` = the part matches nothing. -/
def tagRule (tags : List Nat) (map : Nat → Option Nat) (mode : Mode) : Option (Mode × List Nat) :=
  let known := tags.filterMap map
  if known.isEmpty || (decide (mode = .all) && decide (known.length ≠ tags.length)) then none else some (mode, known)

theorem filterMap_full (f : Nat → Option Nat) (l : List Nat) :
    (l.filterMap f).length ≤ l.length ∧ ((l.filterMap f).length = l.length → ∀ x ∈ l, f x ≠ none) := by
  induction l with
  | nil => simp
  | cons x l ih =>
    cases hx : f x with
    | none =>
      simp only [List.filterMap_cons, hx, List.length_cons]
      refine ⟨by omega, fun h => by omega⟩
    | some y =>
      simp only [List.filterMap_cons, hx, List.length_cons]
      refine ⟨by omega, fun h z hz => ?_⟩
      rcases List.mem_cons.mp hz with rfl | hz'
      · rw [hx]; simp
      · exact ih.2 (by omega) z hz'

/-- **ST6.** The tag part of a selection never widens the result: every id handed to the filter
belongs to a requested tag, and in mode `all` the filter is built only if every requested tag is
known. One unknown or deleted tag makes the part match nothing instead of being dropped. -/
theorem tag_rule_spec (tags : List Nat) (map : Nat → Option Nat) (mode m : Mode) (ids : List Nat)
    (h : tagRule tags map mode = some (m, ids)) :
    m = mode ∧ ids ≠ [] ∧ (∀ i ∈ ids, ∃ t ∈ tags, map t = some i) ∧
      (mode = .all → ∀ t ∈ tags, map t ≠ none) := by
  unfold tagRule at h
  simp only at h
  by_cases hc : ((tags.filterMap map).isEmpty || (decide (mode = .all) && decide ((tags.filterMap map).length ≠ tags.length))) = true
  · rw [ite_eq_left hc] at h; cases h
  · rw [ite_eq_right hc] at h
    simp only [Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    simp only [Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq, not_or, not_and] at hc
    refine ⟨rfl, ?_, ?_, ?_⟩
    · intro he; exact hc.1 (by rw [he]; rfl)
    · intro i hi
      obtain ⟨t, ht, hm⟩ := List.mem_filterMap.mp hi
      exact ⟨t, ht, hm⟩
    · intro hall
      have := hc.2 hall
      exact (filterMap_full map tags).2 (by omega)

/-- `view_params`: a view is its id and `to_params` (`none` = `NotImplemented`, the only error
`to_params` returns). Result `none` = the first such error is returned (501). -/
def viewParams (views : List (Nat × Option Nat)) (otherParts : Bool) : Option (List Nat × List Nat) :=
  let out := views.filterMap (·.2)
  let skipped := (views.filter (fun v => v.2.isNone)).map (·.1)
  if !skipped.isEmpty && out.isEmpty && !otherParts then none else some (out, skipped)

/-- **ST7.** A saved view that cannot be evaluated never silently shrinks a selection to nothing:
the request fails exactly when at least one view was skipped, no view could be evaluated and no
documents or tags were requested besides. In every other case each view is either evaluated or
named in `skipped_saved_views`. -/
theorem view_params_spec (views : List (Nat × Option Nat)) (otherParts : Bool) :
    (viewParams views otherParts = none ↔
      views ≠ [] ∧ (∀ v ∈ views, v.2 = none) ∧ otherParts = false) ∧
    (∀ out skipped, viewParams views otherParts = some (out, skipped) →
      out.length + skipped.length = views.length ∧ ∀ v ∈ views, v.2 = none → v.1 ∈ skipped) := by
  have hsplit : ∀ vs : List (Nat × Option Nat),
      (vs.filterMap (·.2)).length + ((vs.filter (fun v => v.2.isNone)).map (·.1)).length = vs.length := by
    intro vs
    induction vs with
    | nil => rfl
    | cons v vs ih =>
      obtain ⟨i, o⟩ := v
      cases o <;> simp [List.filter] at ih ⊢ <;> omega
  constructor
  · unfold viewParams
    simp only
    constructor
    · intro h
      by_cases hc : (!((views.filter (fun v => v.2.isNone)).map (·.1)).isEmpty && (views.filterMap (·.2)).isEmpty && !otherParts) = true
      · simp only [Bool.and_eq_true, Bool.not_eq_true', List.isEmpty_iff] at hc
        obtain ⟨⟨h1, h2⟩, h3⟩ := hc
        refine ⟨?_, ?_, h3⟩
        · intro he; subst he; simp at h1
        · intro v hv
          cases hv2 : v.2 with
          | none => rfl
          | some p =>
            have : p ∈ views.filterMap (·.2) := List.mem_filterMap.mpr ⟨v, hv, hv2⟩
            rw [h2] at this; cases this
      · rw [ite_eq_right hc] at h; cases h
    · rintro ⟨hne, hall, ho⟩
      have h2 : views.filterMap (·.2) = [] := by
        rw [List.filterMap_eq_nil_iff]
        intro v hv; exact hall v hv
      have h1 : ((views.filter (fun v => v.2.isNone)).map (·.1)).isEmpty = false := by
        cases views with
        | nil => exact absurd rfl hne
        | cons v vs =>
          have := hall v List.mem_cons_self
          simp [List.filter, this]
      simp [h1, h2, ho]
  · intro out skipped h
    unfold viewParams at h
    simp only at h
    by_cases hc : (!((views.filter (fun v => v.2.isNone)).map (·.1)).isEmpty && (views.filterMap (·.2)).isEmpty && !otherParts) = true
    · rw [ite_eq_left hc] at h; cases h
    · rw [ite_eq_right hc] at h
      simp only [Option.some.injEq, Prod.mk.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      refine ⟨hsplit views, ?_⟩
      intro v hv hn
      exact List.mem_map.mpr ⟨v, List.mem_filter.mpr ⟨hv, by simp [hn]⟩, rfl⟩

/-! ## 5. Filter rules of a saved view → query parameters -/

/-- The `set` closure of `rules::to_params`: replace the value of the first entry with this key,
or append. -/
def setKV : List (String × String) → String → String → List (String × String)
  | [], k, v => [(k, v)]
  | (k', v') :: rest, k, v => if k' = k then (k', v) :: rest else (k', v') :: setKV rest k v

theorem setKV_keys (ps : List (String × String)) (k v : String) :
    (setKV ps k v).map (·.1) = if k ∈ ps.map (·.1) then ps.map (·.1) else ps.map (·.1) ++ [k] := by
  induction ps with
  | nil => simp [setKV]
  | cons p ps ih =>
    obtain ⟨k', v'⟩ := p
    by_cases h : k' = k
    · subst h; simp [setKV]
    · have hne : ¬ k = k' := fun e => h e.symm
      simp only [setKV, h, ite_false, List.map_cons, ih, List.mem_cons, hne, false_or]
      by_cases hm : k ∈ ps.map (·.1) <;> simp [hm]

theorem nodup_snoc (l : List String) (k : String) (hl : l.Nodup) (hk : k ∉ l) : (l ++ [k]).Nodup := by
  induction l with
  | nil => simp
  | cons x l ih =>
    rw [List.nodup_cons] at hl
    simp only [List.cons_append, List.nodup_cons, List.mem_append, List.mem_singleton, not_or]
    refine ⟨⟨hl.1, fun e => hk (by rw [e]; exact List.mem_cons_self)⟩, ih hl.2 (fun h => hk (List.mem_cons_of_mem _ h))⟩

/-- **ST8.** However many rules a saved view has and whichever keys they write, the parameter
list handed to the document filter names every key once, and after a `set` the key carries the
value just written (a later rule of the same kind replaces the earlier one instead of adding a
second, contradictory parameter). -/
theorem params_keys_unique (ops : List (String × String)) :
    ((ops.foldl (fun ps kv => setKV ps kv.1 kv.2) []).map (·.1)).Nodup ∧
      ∀ ps k v, (k, v) ∈ setKV ps k v := by
  constructor
  · suffices h : ∀ ps : List (String × String), (ps.map (·.1)).Nodup →
        ((ops.foldl (fun ps kv => setKV ps kv.1 kv.2) ps).map (·.1)).Nodup from h [] (by simp)
    induction ops with
    | nil => intro ps h; exact h
    | cons op ops ih =>
      intro ps h
      apply ih
      rw [setKV_keys]
      by_cases hm : op.1 ∈ ps.map (·.1)
      · rw [ite_eq_left hm]; exact h
      · rw [ite_eq_right hm]; exact nodup_snoc _ _ h hm
  · intro ps k v
    induction ps with
    | nil => simp [setKV]
    | cons p ps ih =>
      obtain ⟨k', v'⟩ := p
      by_cases h : k' = k
      · subst h; simp [setKV]
      · simp only [setKV, h, ite_false]
        exact List.mem_cons_of_mem _ ih

/-! ## 6. `name_contains`: the LIKE pattern -/

def isSpecial (c : Char) : Bool := c == '%' || c == '_' || c == '\\'

/-- The body of `like_pattern` (between the two `%`). -/
def esc (s : List Char) : List Char := s.flatMap (fun c => if isSpecial c then ['\\', c] else [c])

/-- How LIKE reads a pattern body: a backslash makes the next character literal. `none` = the
pattern has an unescaped wildcard. -/
def literalOf : List Char → Option (List Char)
  | [] => some []
  | c :: r =>
    if c = '\\' then
      match r with
      | [] => none
      | d :: r' => (literalOf r').map (d :: ·)
    else if c = '%' ∨ c = '_' then none
    else (literalOf r).map (c :: ·)

theorem literalOf_plain (c : Char) (r : List Char) (h1 : c ≠ '\\') (h2 : ¬ (c = '%' ∨ c = '_')) :
    literalOf (c :: r) = (literalOf r).map (c :: ·) := by
  cases r <;> simp [literalOf, h1, h2]

/-- **ST9.** The text a user types into the name filter is matched literally: in the pattern
PostgreSQL receives, every `%`, `_` and `\` of the input is escaped, there is no wildcard besides
the two outer `%`, and the literal LIKE reads back is exactly the input. -/
theorem like_pattern_is_literal (s : List Char) : literalOf (esc s) = some s := by
  induction s with
  | nil => rfl
  | cons c s ih =>
    unfold esc at ih ⊢
    rw [List.flatMap_cons]
    by_cases hc : isSpecial c = true
    · simp only [hc, ite_true, List.cons_append, List.nil_append, literalOf, ih, Option.map_some]
    · have hc' : isSpecial c = false := by simpa using hc
      have h1 : c ≠ '\\' := by
        intro e; subst e; simp [isSpecial] at hc'
      have h2 : ¬ (c = '%' ∨ c = '_') := by
        rintro (e | e) <;> subst e <;> simp [isSpecial] at hc'
      simp only [hc', Bool.false_eq_true, ite_false, List.cons_append, List.nil_append]
      rw [literalOf_plain _ _ h1 h2, ih]
      rfl

/-! ## 7. Text hit cache: the bitmask and the block ranges -/

/-- `MAX_ID`. -/
def maxId : Int := 67108864

/-- `HitSet::with_layout`: refused for a negative id or one from `MAX_ID` on. -/
def accepted (ids : List Int) : Bool := ids.all (fun i => decide (0 ≤ i) && decide (i < maxId))

abbrev Bitmap := Nat → Nat → Bool

/-- `bitmap[i / 8] |= 1 << (i % 8)`. -/
def setBit (bm : Bitmap) (i : Nat) : Bitmap :=
  fun byte bit => bm byte bit || (decide (byte = i / 8) && decide (bit = i % 8))

def build (ids : List Nat) : Bitmap := ids.foldl setBit (fun _ _ => false)

/-- `HitSet::contains` / `get_bit` in `in_set`. -/
def contains (bm : Bitmap) (id : Nat) : Bool := bm (id / 8) (id % 8)

theorem foldl_setBit (ids : List Nat) :
    ∀ (bm : Bitmap) (a b : Nat), (ids.foldl setBit bm) a b = (bm a b || ids.any (fun i => decide (a = i / 8) && decide (b = i % 8))) := by
  induction ids with
  | nil => intro bm a b; simp
  | cons i ids ih =>
    intro bm a b
    simp only [List.foldl_cons, ih, setBit, List.any_cons, Bool.or_assoc]

/-- **ST10.** The bitmask is exact: a row id is found in it if and only if it is one of the hit
ids (no two ids share a bit); every write stays inside the allocated `max / 8 + 1` bytes; and the
SQL guard `id < nbits` is true for every hit id, so no hit is cut off. -/
theorem bitmap_exact (ids : List Nat) (id mx : Nat) :
    (contains (build ids) id = true ↔ id ∈ ids) ∧
      ((∀ i ∈ ids, i ≤ mx) → ∀ i ∈ ids, i / 8 < mx / 8 + 1 ∧ i < 8 * (mx / 8 + 1)) := by
  constructor
  · unfold contains build
    rw [foldl_setBit]
    simp only [Bool.false_or, List.any_eq_true, Bool.and_eq_true, decide_eq_true_eq]
    constructor
    · rintro ⟨i, hi, h1, h2⟩
      have : id = i := by omega
      rw [this]; exact hi
    · intro h; exact ⟨id, h, rfl, rfl⟩
  · intro h i hi
    have := h i hi
    omega

/-- Lower bound of range `i` of `n` over `blocks` blocks (`blocks * i / n`). -/
def bound (blocks n i : Nat) : Nat := blocks * i / n

/-- Block `b` lies in range `i` of `ranges(blocks, n)`: the first range has no lower bound, the
last no upper bound. -/
def covers (blocks n i b : Nat) : Prop :=
  (i = 0 ∨ bound blocks n i ≤ b) ∧ (i + 1 = n ∨ b < bound blocks n (i + 1))

theorem covers_exists (blocks n b : Nat) :
    ∀ m, m < n → (m + 1 = n ∨ b < bound blocks n (m + 1)) → ∃ i, i ≤ m ∧ covers blocks n i b := by
  intro m
  induction m with
  | zero => intro _ h; exact ⟨0, Nat.le_refl 0, Or.inl rfl, h⟩
  | succ m ih =>
    intro hm h
    by_cases hb : bound blocks n (m + 1) ≤ b
    · exact ⟨m + 1, Nat.le_refl _, Or.inr hb, h⟩
    · obtain ⟨i, hi, hc⟩ := ih (by omega) (Or.inr (by omega))
      exact ⟨i, by omega, hc⟩

theorem bound_mono (blocks n i j : Nat) (h : i ≤ j) : bound blocks n i ≤ bound blocks n j :=
  Nat.div_le_div_right (Nat.mul_le_mul_left blocks h)

/-- **ST11.** The parallel build of the hit set reads every block of the table exactly once: for
any number of connections `n ≥ 1` and any table size, every block number, including blocks
appended after the size was read, lies in exactly one of the `n` ranges. -/
theorem ranges_partition (blocks n b : Nat) (hn : 1 ≤ n) :
    ∃ i, i < n ∧ covers blocks n i b ∧ ∀ j, j < n → covers blocks n j b → j = i := by
  obtain ⟨i, hi, hc⟩ := covers_exists blocks n b (n - 1) (by omega) (Or.inl (by omega))
  refine ⟨i, by omega, hc, ?_⟩
  intro j hj hcj
  apply Classical.byContradiction
  intro hne
  rcases Nat.lt_or_gt_of_ne hne with hlt | hgt
  · -- j < i
    have h1 : b < bound blocks n (j + 1) := by
      rcases hcj.2 with h | h
      · omega
      · exact h
    have h2 : bound blocks n i ≤ b := by
      rcases hc.1 with h | h
      · omega
      · exact h
    have := bound_mono blocks n (j + 1) i (by omega)
    omega
  · have h1 : b < bound blocks n (i + 1) := by
      rcases hc.2 with h | h
      · omega
      · exact h
    have h2 : bound blocks n j ≤ b := by
      rcases hcj.1 with h | h
      · omega
      · exact h
    have := bound_mono blocks n (i + 1) j (by omega)
    omega

end PaperRustProof.Store

#print axioms PaperRustProof.Store.access_spec
#print axioms PaperRustProof.Store.locked_write_spec
#print axioms PaperRustProof.Store.second_writer_is_refused
#print axioms PaperRustProof.Store.limit_bounds
#print axioms PaperRustProof.Store.paging_returns_every_row_once
#print axioms PaperRustProof.Store.tag_rule_spec
#print axioms PaperRustProof.Store.view_params_spec
#print axioms PaperRustProof.Store.params_keys_unique
#print axioms PaperRustProof.Store.like_pattern_is_literal
#print axioms PaperRustProof.Store.bitmap_exact
#print axioms PaperRustProof.Store.ranges_partition
