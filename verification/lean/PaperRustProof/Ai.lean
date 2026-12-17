/-
  pl-ai: retrieval permissions, SQL filter budget, context budget, chunk merging, rate limits,
  bounded reads, index bounds.

  Rust modelled (crates/pl-ai/src):
  * `chat.rs`            : `permitted_documents_filter`, `retain_permitted`, `document_references`
  * `server/chat.rs`     : `run` (retrieval part: filters, query, post-filters, live check,
                           references), `throttle` (AUD-4a, uses `Budget`)
  * `server/mcp_index.rs`: `LlmIndexKnowledge::semantic` (filters, query, post-filters, live check)
  * `mcp/knowledge.rs`   : `retrieve` (citations only from documents `get_document` returns)
  * `vector_store.rs`    : `DocFilter`, `build_where` (before and after fix AI-1), `query`
                           (`WHERE ... AND k = ?`, `take(top_k)`)
  * `tokenizer.rs`       : `PromptHelper::available_chunk_size`, `splitter`, `rag_chunk_overlap`,
                           `SentenceSplitter::new/for_index`, `split_text_metadata_aware`,
                           `SentenceSplitter::merge` (the whole loop incl. `close`)
  * `mcp/ratelimit.rs`   : `prune`, `RateLimiter::check_at`, `Budget::try_take_at`
  * `llm.rs`             : `read_body_limited`, the size cap of `stream_chat`
  * `node.rs`            : `py_find` (bounds of `start_char_idx` / `end_char_idx`)
  * `similarity.rs`      : the transposition loop of `jaro` (`while !b_m[k] { k += 1 }`)

  Modelling assumptions:
  * Document ids are natural numbers; sets (`HashSet`) are lists, membership is `∈`.
  * The vec0 index is a list of rows in distance order; a row has the SQL column `document_id`
    (`col`) and the `document_id` parsed from its node metadata (`mid`, `TextNode::document_id`,
    `None` if missing or unparsable). `query` keeps the rows whose column passes every filter
    and takes the first `k` (sqlite-vec's KNN with `k = ?` plus `rows.take(top_k)`).
  * SQL `IN` / `NOT IN` with inline placeholders and with `json_each(?)` mean the same; only the
    number of bound parameters differs (that is what AI-1 is about).
  * Database answers are free parameters: `data::doc_titles` / `live_doc_ids` return some subset
    of the ids they are asked for (they select `WHERE id = ANY($1)`).
  * Token counts are given per split (`count_tokens` of each split); the merge works on these
    numbers like the code (`cur_len` is the running sum, every update adds or subtracts exactly
    the pushed or popped size, so it is modelled as the sum of `cur`). Whether the tokenizer is
    additive over concatenation is not modelled.
  * Times are natural numbers (seconds or `Instant` ticks), requests come in non-decreasing time
    (`Instant` is monotonic); the window is positive (60 s, 3600 s).
-/

namespace PaperRustProof.Ai

/-! ## 1. Retrieval: a user never gets a passage of a document they may not see -/

structure Row where
  col : Nat
  mid : Option Nat
deriving DecidableEq

inductive DocFilter where
  | inL (l : List Nat)
  | notIn (l : List Nat)
  | ne (x : Nat)
  | eq (x : Nat)

def passes : DocFilter → Nat → Bool
  | .inL l, d => decide (d ∈ l)
  | .notIn l, d => !decide (d ∈ l)
  | .ne x, d => d != x
  | .eq x, d => d == x

/-- `VecStore::query`: rows in distance order, all filters (AND) on the column, first `k`. -/
def query (rows : List Row) (k : Nat) (fs : List DocFilter) : List Row :=
  (rows.filter (fun r => fs.all (fun f => passes f r.col))).take k

/-- `chat::permitted_documents_filter(indexed, permitted)`. -/
def permittedFilter (indexed permitted : List Nat) : DocFilter :=
  if permitted.length ≤ (indexed.filter (fun d => !decide (d ∈ permitted))).length then .inL permitted
  else .notIn (indexed.filter (fun d => !decide (d ∈ permitted)))

/-- `chat::retain_permitted(hits, set)`: keep hits whose metadata id is in the set. -/
def retain (hits : List Row) (s : List Nat) : List Row :=
  hits.filter (fun h => match h.mid with
    | some d => decide (d ∈ s)
    | none => false)

theorem mem_retain {hits : List Row} {s : List Nat} {h : Row} :
    h ∈ retain hits s ↔ h ∈ hits ∧ ∃ d, h.mid = some d ∧ d ∈ s := by
  unfold retain
  rw [List.mem_filter]
  constructor
  · rintro ⟨h1, h2⟩
    refine ⟨h1, ?_⟩
    cases hm : h.mid with
    | none => rw [hm] at h2; simp at h2
    | some d => rw [hm] at h2; exact ⟨d, rfl, by simpa using h2⟩
  · rintro ⟨h1, d, hm, hd⟩
    refine ⟨h1, ?_⟩
    rw [hm]; simpa using hd

theorem retain_sub {hits : List Row} {s : List Nat} {h : Row} (hm : h ∈ retain hits s) : h ∈ hits :=
  (mem_retain.mp hm).1

/-- The metadata ids of the hits (`filter_map(|h| h.node.document_id())`). -/
def ids (hits : List Row) : List Nat := hits.filterMap Row.mid

/-- `server::chat::run`, retrieval part. `docs`: the documents the request may use (one checked
document, or `permitted_doc_ids(user)`); `trashed`, `indexed` (the snapshot under the read lock),
`titles` (`data::doc_titles`) are free parameters. Result: the hits whose text goes to the model. -/
def chatHits (rows : List Row) (unrestricted : Bool) (docs trashed indexed : List Nat)
    (titles : List Nat → List Nat) : List Row :=
  if docs = [] then [] else
  let filters := if unrestricted then [DocFilter.notIn trashed] else [permittedFilter indexed docs]
  let top0 := query rows 5 filters
  let top := if unrestricted then top0 else retain top0 docs
  let allowedIds := (ids top).filter (fun c => decide (c ∈ docs))
  let live := titles allowedIds
  retain top live

/-- **A1.** Every passage that reaches the model belongs to a document the request may use and
that still exists: whatever the index holds (stale entries, rows whose column and metadata
disagree, documents indexed after the snapshot), whichever filter was chosen, restricted or not. -/
theorem chat_passages_permitted (rows : List Row) (unrestricted : Bool) (docs trashed indexed : List Nat)
    (titles : List Nat → List Nat) (htitles : ∀ l x, x ∈ titles l → x ∈ l) :
    ∀ h ∈ chatHits rows unrestricted docs trashed indexed titles,
      ∃ d, h.mid = some d ∧ d ∈ docs ∧
        d ∈ titles (((ids (if unrestricted then query rows 5 [DocFilter.notIn trashed]
          else retain (query rows 5 [permittedFilter indexed docs]) docs))).filter (fun c => decide (c ∈ docs))) := by
  intro h hh
  unfold chatHits at hh
  split at hh
  · simp at hh
  · rename_i hne
    simp only at hh
    obtain ⟨_, d, hm, hd⟩ := mem_retain.mp hh
    refine ⟨d, hm, ?_, ?_⟩
    · have := htitles _ _ hd
      rw [List.mem_filter] at this
      simpa using this.2
    · cases unrestricted <;> simpa using hd

/-- The same as a short statement: the model never sees text of a document outside `docs`. -/
theorem chat_never_leaks (rows : List Row) (unrestricted : Bool) (docs trashed indexed : List Nat)
    (titles : List Nat → List Nat) (htitles : ∀ l x, x ∈ titles l → x ∈ l) (h : Row)
    (hh : h ∈ chatHits rows unrestricted docs trashed indexed titles) :
    ∃ d, h.mid = some d ∧ d ∈ docs := by
  obtain ⟨d, hm, hd, _⟩ := chat_passages_permitted rows unrestricted docs trashed indexed titles htitles h hh
  exact ⟨d, hm, hd⟩

/-- **A2.** The SQL filter alone is exact on the snapshot: for a document that was indexed when
the filter was chosen, it passes exactly if permitted. An `IN` filter never passes anything else;
a `NOT IN` filter passes every document indexed later (the reason for the post-filter). -/
theorem permitted_filter_spec (indexed permitted : List Nat) (d : Nat) :
    (d ∈ indexed → (passes (permittedFilter indexed permitted) d = true ↔ d ∈ permitted)) ∧
    (∀ l, permittedFilter indexed permitted = .inL l → (passes (.inL l) d = true → d ∈ permitted)) ∧
    (∀ l, permittedFilter indexed permitted = .notIn l → d ∉ indexed → passes (.notIn l) d = true) := by
  unfold permittedFilter
  refine ⟨?_, ?_, ?_⟩
  · intro hi
    split <;> simp [passes, List.mem_filter, hi]
  · intro l hl hp
    split at hl
    · cases hl; simpa [passes] using hp
    · cases hl
  · intro l hl hni
    split at hl
    · cases hl
    · cases hl; simp [passes, List.mem_filter, hni]

/-- Sharpness: without `retain_permitted` the `NOT IN` filter would let a document indexed after
the snapshot through. Snapshot {1, 2, 3}, permitted {1, 2} (so `NOT IN [3]` is chosen); document 9
was indexed later and is not permitted. -/
theorem not_in_needs_post_filter :
    query [⟨9, some 9⟩] 5 [permittedFilter [1, 2, 3] [1, 2]] = [⟨9, some 9⟩] ∧
    retain (query [⟨9, some 9⟩] 5 [permittedFilter [1, 2, 3] [1, 2]]) [1, 2] = [] := by
  decide

/-- Filters of `LlmIndexKnowledge::semantic`: unrestricted → `NOT IN trashed`; restricted → the
permitted filter first (`filters.insert(0, ..)` under the read lock); `document_ids` → `IN r` last. -/
def semFilters (unrestricted : Bool) (trashed permitted indexed : List Nat) (restrict : Option (List Nat)) :
    List DocFilter :=
  let f0 := if unrestricted then [DocFilter.notIn trashed] else []
  let f1 := match restrict with
    | some r => f0 ++ [DocFilter.inL r]
    | none => f0
  if unrestricted then f1 else permittedFilter indexed permitted :: f1

theorem semFilters_restrict (unrestricted : Bool) (trashed permitted indexed r : List Nat) :
    DocFilter.inL r ∈ semFilters unrestricted trashed permitted indexed (some r) := by
  cases unrestricted <;> simp [semFilters]

/-- The hits after the query and the permitted post-filter (inside the blocking task). -/
def semPre (rows : List Row) (k : Nat) (unrestricted : Bool) (trashed permitted indexed : List Nat)
    (restrict : Option (List Nat)) : List Row :=
  if unrestricted then query rows k (semFilters unrestricted trashed permitted indexed restrict)
  else retain (query rows k (semFilters unrestricted trashed permitted indexed restrict)) permitted

/-- `LlmIndexKnowledge::semantic` (MCP `ask_documents` and `/rs/api/v2/ask`): the passages.
`live` = `data::live_doc_ids`. -/
def semanticHits (rows : List Row) (k : Nat) (unrestricted : Bool) (trashed permitted indexed : List Nat)
    (restrict : Option (List Nat)) (live : List Nat → List Nat) : List Row :=
  let hits := semPre rows k unrestricted trashed permitted indexed restrict
  retain hits (live (ids hits))

theorem mem_query {rows : List Row} {k : Nat} {fs : List DocFilter} {h : Row} (hm : h ∈ query rows k fs) :
    h ∈ rows ∧ ∀ f ∈ fs, passes f h.col = true := by
  unfold query at hm
  have := List.mem_of_mem_take hm
  rw [List.mem_filter] at this
  exact ⟨this.1, by simpa using this.2⟩

/-- **A3.** MCP passages: from a live document; for a restricted user from a permitted one (by
the post-filter, independent of the SQL filter); with `document_ids` given, the row's column is
one of them (`IN` in SQL; equal to the passage id for rows written by `insert_rows`, where column
and metadata come from the same `ref_doc_id`). -/
theorem semantic_passages_permitted (rows : List Row) (k : Nat) (unrestricted : Bool)
    (trashed permitted indexed : List Nat) (restrict : Option (List Nat)) (live : List Nat → List Nat)
    (hlive : ∀ l x, x ∈ live l → x ∈ l) :
    ∀ h ∈ semanticHits rows k unrestricted trashed permitted indexed restrict live,
      ∃ d, h.mid = some d ∧ d ∈ ids (semPre rows k unrestricted trashed permitted indexed restrict) ∧
        (unrestricted = false → d ∈ permitted) ∧
        (∀ r, restrict = some r → h.col ∈ r) ∧ (h.mid = some h.col → ∀ r, restrict = some r → d ∈ r) := by
  intro h hh
  unfold semanticHits at hh
  obtain ⟨hin, d, hm, hdl⟩ := mem_retain.mp hh
  have hq : h ∈ query rows k (semFilters unrestricted trashed permitted indexed restrict) := by
    unfold semPre at hin
    cases unrestricted with
    | true => simpa using hin
    | false => exact retain_sub (by simpa using hin)
  have hcol : ∀ r, restrict = some r → h.col ∈ r := by
    intro r hr
    subst hr
    have := (mem_query hq).2 (DocFilter.inL r) (semFilters_restrict _ _ _ _ _)
    simpa [passes] using this
  refine ⟨d, hm, hlive _ _ hdl, ?_, hcol, ?_⟩
  · intro hu
    subst hu
    unfold semPre at hin
    simp only [Bool.false_eq_true, ↓reduceIte] at hin
    obtain ⟨_, d', hm', hd'⟩ := mem_retain.mp hin
    rw [hm] at hm'
    cases hm'
    exact hd'
  · intro hmc r hr
    rw [hm] at hmc
    cases hmc
    exact hcol r hr

/-- `knowledge::retrieve`: index passages and full-text hits become citations only if
`get_document(actor, id)` returns the document (`visible`); then sorted and truncated. -/
def citations (sem full : List Nat) (visible : Nat → Bool) (maxP : Nat) : List Nat :=
  ((sem.filter visible) ++ (full.filter (fun d => !decide (d ∈ sem) && visible d))).take maxP

/-- **A4.** Every citation of `ask_documents` is a document the asking user can open, there are
at most `max_passages`, and none comes from the index alone without that check. -/
theorem citations_visible (sem full : List Nat) (visible : Nat → Bool) (maxP : Nat) :
    (∀ d ∈ citations sem full visible maxP, visible d = true) ∧ (citations sem full visible maxP).length ≤ maxP := by
  unfold citations
  refine ⟨?_, List.length_take_le _ _⟩
  intro d hd
  have := List.mem_of_mem_take hd
  rw [List.mem_append] at this
  rcases this with h | h
  · exact (List.mem_filter.mp h).2
  · have := (List.mem_filter.mp h).2
    simp at this
    exact this.2

/-! ### Chat references -/

/-- `document_references`: hits in order, only allowed ids (the live, permitted titles), each id
once, stop at `MAX_CHAT_REFERENCES` = 5. `out` doubles as the `seen` set (an id is inserted into
`seen` exactly when it is pushed). -/
def refsGo (allowed : List Nat) : List (Option Nat) → List Nat → List Nat
  | [], out => out
  | none :: ns, out => refsGo allowed ns out
  | some d :: ns, out =>
    if d ∈ allowed then
      if d ∈ out then refsGo allowed ns out
      else if (out ++ [d]).length ≥ 5 then out ++ [d] else refsGo allowed ns (out ++ [d])
    else refsGo allowed ns out

def references (nodes : List (Option Nat)) (allowed : List Nat) : List Nat := refsGo allowed nodes []

theorem refsGo_spec (allowed : List Nat) :
    ∀ (ns : List (Option Nat)) (out : List Nat), out.Nodup → (∀ x ∈ out, x ∈ allowed) → out.length < 5 →
      (refsGo allowed ns out).Nodup ∧ (∀ x ∈ refsGo allowed ns out, x ∈ allowed) ∧
      (refsGo allowed ns out).length ≤ 5 := by
  intro ns
  induction ns with
  | nil => intro out h1 h2 h3; simp only [refsGo]; exact ⟨h1, h2, by omega⟩
  | cons n ns ih =>
    intro out h1 h2 h3
    cases n with
    | none => exact ih out h1 h2 h3
    | some d =>
      simp only [refsGo]
      by_cases ha : d ∈ allowed
      · simp only [ha, ↓reduceIte]
        by_cases ho : d ∈ out
        · simp only [ho, ↓reduceIte]; exact ih out h1 h2 h3
        · simp only [ho, ↓reduceIte]
          have hn : (out ++ [d]).Nodup := by
            rw [List.nodup_append]
            refine ⟨h1, List.nodup_cons.mpr ⟨by simp, List.nodup_nil⟩, ?_⟩
            intro a ha' b hb
            simp at hb
            subst hb
            intro e; subst e; exact ho ha'
          have hal : ∀ x ∈ out ++ [d], x ∈ allowed := by
            intro x hx
            rw [List.mem_append] at hx
            rcases hx with hx | hx
            · exact h2 x hx
            · simp at hx; subst hx; exact ha
          have hl : (out ++ [d]).length = out.length + 1 := by simp
          split
          · exact ⟨hn, hal, by omega⟩
          · exact ih _ hn hal (by omega)
      · simp only [ha, ↓reduceIte]; exact ih out h1 h2 h3

/-- **A5.** The reference trailer names at most five documents, each once, all of them allowed
(live and permitted). -/
theorem references_spec (nodes : List (Option Nat)) (allowed : List Nat) :
    (references nodes allowed).Nodup ∧ (∀ x ∈ references nodes allowed, x ∈ allowed) ∧
      (references nodes allowed).length ≤ 5 :=
  refsGo_spec allowed nodes [] List.nodup_nil (by simp) (by simp)

/-! ## 2. SQL parameter budget of `build_where` (finding AI-1) -/

/-- `MAX_IN_VALUES`. -/
def MAXIN : Nat := 32700
/-- `SQLITE_MAX_VARIABLE_NUMBER` of the bundled SQLite (default since 3.32; libsqlite3-sys sets it
only from the environment variable of the same name, which the build does not set). -/
def SQLITE_MAX : Nat := 32766

inductive Param where
  | int (x : Nat)
  | json (l : List Nat)

namespace Finding

/-- `build_where` before the fix: a list goes to JSON only if it alone is longer than
`MAX_IN_VALUES`. `p` = parameters bound so far. -/
def bwOld : List DocFilter → List Param → List Param
  | [], p => p
  | .inL v :: fs, p | .notIn v :: fs, p =>
    if v = [] then bwOld fs p
    else if v.length > MAXIN then bwOld fs (p ++ [.json v])
    else bwOld fs (p ++ v.map .int)
  | .eq x :: fs, p | .ne x :: fs, p => bwOld fs (p ++ [.int x])

/-- **AI-1 (before the fix).** `semantic` binds the permitted filter and then the `ask`
restriction. A restricted user whose shorter list has 32 700 ids, asking about 500 documents
(the maximum of `/rs/api/v2/ask`), needs 33 202 SQLite variables (with the embedding and `k`): more
than SQLite allows, so the query fails and the semantic search is lost. Any lists of these
lengths do it; the permitted filter is `IN permitted` whenever the permitted ids are the shorter
list, so this is reachable with 32 700 permitted and at least 32 700 other indexed documents. -/
theorem old_exceeds_sqlite_limit (perm r : List Nat) (hp : perm.length = 32700) (hr : r.length = 500) :
    2 + (bwOld [.inL perm, .inL r] []).length = 33202 ∧ 2 + (bwOld [.inL perm, .inL r] []).length > SQLITE_MAX := by
  have hp0 : perm ≠ [] := by intro h; subst h; simp at hp
  have hr0 : r ≠ [] := by intro h; subst h; simp at hr
  simp [bwOld, hp0, hr0, hp, hr, MAXIN, SQLITE_MAX]

theorem permitted_filter_is_in (indexed perm : List Nat)
    (h : perm.length ≤ (indexed.filter (fun d => !decide (d ∈ perm))).length) :
    permittedFilter indexed perm = .inL perm := by
  simp [permittedFilter, h]

end Finding

/-- `build_where` after the fix (`vector_store.rs`): a list stays inline only if all parameters
bound so far plus this list fit into `MAX_IN_VALUES`. -/
def bw : List DocFilter → List Param → List Param
  | [], p => p
  | .inL v :: fs, p | .notIn v :: fs, p =>
    if v = [] then bw fs p
    else if p.length + v.length > MAXIN then bw fs (p ++ [.json v])
    else bw fs (p ++ v.map .int)
  | .eq x :: fs, p | .ne x :: fs, p => bw fs (p ++ [.int x])

theorem bw_bound : ∀ (fs : List DocFilter) (p : List Param) (j : Nat), p.length ≤ MAXIN + j →
    (bw fs p).length ≤ MAXIN + j + fs.length := by
  intro fs
  induction fs with
  | nil => intro p j h; simp [bw]; omega
  | cons f fs ih =>
    intro p j h
    cases f with
    | inL v =>
      simp only [bw]
      split
      · have := ih p j h; simp; omega
      · split
        · have := ih (p ++ [.json v]) (j + 1) (by simp; omega); simp; omega
        · rename_i h2; have := ih (p ++ v.map .int) (j + 1) (by simp; omega); simp; omega
    | notIn v =>
      simp only [bw]
      split
      · have := ih p j h; simp; omega
      · split
        · have := ih (p ++ [.json v]) (j + 1) (by simp; omega); simp; omega
        · rename_i h2; have := ih (p ++ v.map .int) (j + 1) (by simp; omega); simp; omega
    | eq x => have := ih (p ++ [.int x]) (j + 1) (by simp; omega); simp [bw]; omega
    | ne x => have := ih (p ++ [.int x]) (j + 1) (by simp; omega); simp [bw]; omega

/-- **A6 (AI-1 fixed).** `build_where` binds at most `MAX_IN_VALUES` plus one parameter per
filter; with the embedding and `k` the query stays within SQLite's limit for up to 64 filters
(the code uses at most two). The case of the finding now needs 32 701 parameters. -/
theorem query_params_within_limit (fs : List DocFilter) (h : fs.length ≤ 64) :
    2 + (bw fs []).length ≤ SQLITE_MAX := by
  have := bw_bound fs [] 0 (by simp)
  simp [MAXIN, SQLITE_MAX] at *
  omega

theorem fixed_case (perm r : List Nat) (hp : perm.length = 32700) (hr : r.length = 500) :
    (bw [.inL perm, .inL r] []).length = 32701 := by
  have hp0 : perm ≠ [] := by intro h; subst h; simp at hp
  have hr0 : r ≠ [] := by intro h; subst h; simp at hr
  simp [bw, hp0, hr0, hp, hr, MAXIN]

/-- Lists that already fitted before stay inline: the fix changes nothing for one filter. -/
theorem single_filter_unchanged (f : DocFilter) : bw [f] [] = Finding.bwOld [f] [] := by
  cases f <;> simp [bw, Finding.bwOld]

/-! ## 3. Context budget: prompt, chunks and answer fit into the context window -/

/-- `PromptHelper::available_chunk_size` + `splitter`: `none` = `SplitError`. Inputs are the
`usize` values; `avail` is computed in `i64` (no wrap for real sizes). -/
def chunkSize (ctx prompt numOut n pad : Nat) (limit : Option Nat) : Option Nat :=
  if ctx < prompt + numOut then none   -- "Calculated available context size .. was not non-negative."
  else
    let r : Int := ((ctx - prompt - numOut) / max n 1 : Nat) - (pad : Int)
    let r := match limit with
      | some l => min r (l : Int)
      | none => r
    if r ≤ 0 then none else some r.toNat   -- "Chunk size .. is not positive."

/-- **A7.** When the helper gives a chunk size, `n` chunks of at most that many tokens, their
padding, the prompt (template + system prompt) and the reserved answer (`num_output`) together
never exceed the context window; the size is positive and never above `chunk_size_limit`. -/
theorem chunk_budget (ctx prompt numOut n pad cs : Nat) (limit : Option Nat) (hn : 1 ≤ n)
    (h : chunkSize ctx prompt numOut n pad limit = some cs) :
    prompt + n * (cs + pad) + numOut ≤ ctx ∧ 0 < cs ∧ (∀ l, limit = some l → cs ≤ l) := by
  unfold chunkSize at h
  split at h
  · cases h
  · rename_i hge
    simp only at h
    have hmax : max n 1 = n := by omega
    rw [hmax] at h
    have hdiv : n * ((ctx - prompt - numOut) / n) ≤ ctx - prompt - numOut := Nat.mul_div_le _ _
    cases limit with
    | none =>
      simp only at h
      split at h
      · cases h
      · rename_i hpos
        cases h
        refine ⟨?_, by omega, by simp⟩
        have e : (((((ctx - prompt - numOut) / n : Nat) : Int) - (pad : Int)).toNat + pad) ≤ (ctx - prompt - numOut) / n := by omega
        have := Nat.mul_le_mul_left n e
        omega
    | some l =>
      simp only at h
      split at h
      · cases h
      · rename_i hpos
        cases h
        refine ⟨?_, by omega, ?_⟩
        · have e : ((min ((((ctx - prompt - numOut) / n : Nat) : Int) - (pad : Int)) (l : Int)).toNat + pad)
              ≤ (ctx - prompt - numOut) / n := by omega
          have := Nat.mul_le_mul_left n e
          omega
        · intro l' hl; cases hl; omega

/-- `rag_chunk_overlap(chunk_size)` = `min(200, chunk_size - 1)` (saturating). -/
def ragOverlap (cs : Nat) : Nat := min 200 (cs - 1)

/-- `SentenceSplitter::new`: refuses `overlap > chunk_size`. -/
def splitterOk (cs ov : Nat) : Bool := !decide (ov > cs)

/-- `split_text_metadata_aware`: `none` = "Metadata length (..) is longer than chunk size". -/
def metaAware (cs ml : Nat) : Option Nat := if ml ≥ cs then none else some (cs - ml)

/-- **A8.** `SentenceSplitter::for_index` never refuses its own overlap (also for chunk size 0);
the overlap is below the chunk size whenever that is positive. The metadata-aware size never
underflows: it is positive, and metadata plus a chunk of that size fit into the chunk size. -/
theorem overlap_and_metadata (cs ml r : Nat) :
    splitterOk cs (ragOverlap cs) = true ∧ (0 < cs → ragOverlap cs < cs) ∧
    (metaAware cs ml = some r → 0 < r ∧ r + ml = cs) := by
  refine ⟨?_, ?_, ?_⟩
  · simp [splitterOk, ragOverlap]; omega
  · intro h; simp [ragOverlap]; omega
  · intro h; unfold metaAware at h; split at h
    · cases h
    · cases h; omega

/-! ## 4. `SentenceSplitter::merge`: terminates, respects the chunk size, loses no split -/

/-- Sum of the token sizes of the splits with these indexes (`cur_len`). -/
def tot (sz : Nat → Nat) : List Nat → Nat
  | [] => 0
  | x :: xs => sz x + tot sz xs

theorem tot_append (sz : Nat → Nat) (a b : List Nat) : tot sz (a ++ b) = tot sz a + tot sz b := by
  induction a with
  | nil => simp [tot]
  | cons x xs ih => simp [tot, ih]; omega

/-- The inner `while` of `close`: walk `last` from the end and keep a suffix with sum ≤ overlap.
`rev` = the not yet visited part of `last`, reversed. -/
def takeBack (sz : Nat → Nat) (ov : Nat) : List Nat → Nat → List Nat → List Nat
  | [], _, out => out
  | x :: xs, acc, out => if acc + sz x ≤ ov then takeBack sz ov xs (acc + sz x) (x :: out) else out

def tailFit (sz : Nat → Nat) (ov : Nat) (cur : List Nat) : List Nat := takeBack sz ov cur.reverse 0 []

theorem takeBack_spec (sz : Nat → Nat) (ov : Nat) (cur : List Nat) :
    ∀ (rev : List Nat) (acc : Nat) (out : List Nat), rev.reverse ++ out = cur → tot sz out = acc → acc ≤ ov →
      (∃ pre, pre ++ takeBack sz ov rev acc out = cur) ∧ tot sz (takeBack sz ov rev acc out) ≤ ov := by
  intro rev
  induction rev with
  | nil => intro acc out h1 h2 h3; simp at h1; exact ⟨⟨[], by simp [takeBack, h1]⟩, by simp [takeBack]; omega⟩
  | cons x xs ih =>
    intro acc out h1 h2 h3
    simp only [takeBack]
    split
    · apply ih
      · rw [← h1]; simp
      · simp [tot]; omega
      · assumption
    · exact ⟨⟨(x :: xs).reverse, h1⟩, by omega⟩

/-- **A9a.** What `close` carries into the next chunk is a suffix of the chunk just closed and its
token sum is at most `chunk_overlap`. -/
theorem overlap_carried (sz : Nat → Nat) (ov : Nat) (cur : List Nat) :
    (∃ pre, pre ++ tailFit sz ov cur = cur) ∧ tot sz (tailFit sz ov cur) ≤ ov :=
  takeBack_spec sz ov cur cur.reverse 0 [] (by simp) (by simp [tot]) (Nat.zero_le _)

/-- The pop loop: `while !cur.is_empty() && cur_len + s.token_size > chunk_size { cur.remove(0) }`. -/
def dropFit (sz : Nat → Nat) (cs s : Nat) : List Nat → List Nat
  | [] => []
  | x :: xs => if tot sz (x :: xs) + s > cs then dropFit sz cs s xs else x :: xs

theorem dropFit_spec (sz : Nat → Nat) (cs s : Nat) :
    ∀ l, (dropFit sz cs s l = [] ∨ tot sz (dropFit sz cs s l) + s ≤ cs) ∧ (∀ x ∈ dropFit sz cs s l, x ∈ l) := by
  intro l
  induction l with
  | nil => simp [dropFit]
  | cons x xs ih =>
    simp only [dropFit]
    split
    · exact ⟨ih.1, fun y hy => List.mem_cons_of_mem _ (ih.2 y hy)⟩
    · exact ⟨Or.inr (by omega), fun y hy => hy⟩

/-- Loop state: emitted chunks (as split indexes), `cur`, `new_chunk`, `idx`. -/
structure St where
  chunks : List (List Nat)
  cur : List Nat
  newChunk : Bool
  idx : Nat

inductive Out where
  | done (chunks : List (List Nat))
  | error            -- "Single token exceeded chunk size"
  | fuel             -- the model ran out of steps (shown impossible)

/-- `close(...)`. -/
def close (sz : Nat → Nat) (ov : Nat) (st : St) (cur : List Nat) : St :=
  ⟨st.chunks ++ [cur], tailFit sz ov cur, true, st.idx⟩

/-- `cur` after the pop loop of the `else` branch (`cur1`). -/
def popFor (sz : Nat → Nat) (cs s : Nat) (newChunk : Bool) (cur : List Nat) : List Nat :=
  if newChunk = true ∧ tot sz cur + s > cs then dropFit sz cs s cur else cur

theorem popFor_old (sz : Nat → Nat) (cs s : Nat) (cur : List Nat) : popFor sz cs s false cur = cur := by
  simp [popFor]

theorem popFor_new (sz : Nat → Nat) (cs s : Nat) (cur : List Nat) :
    popFor sz cs s true cur = [] ∨ tot sz (popFor sz cs s true cur) + s ≤ cs := by
  unfold popFor
  by_cases h : tot sz cur + s > cs
  · simp only [h, and_self, ↓reduceIte]; exact (dropFit_spec sz cs s cur).1
  · simp only [h, and_false, ↓reduceIte]; right; omega

theorem popFor_sub (sz : Nat → Nat) (cs s : Nat) (nc : Bool) (cur : List Nat) :
    ∀ x ∈ popFor sz cs s nc cur, x ∈ cur := by
  intro x hx
  unfold popFor at hx
  split at hx
  · exact (dropFit_spec sz cs s cur).2 x hx
  · exact hx

/-- One iteration of `while idx < splits.len()` (split `idx` has size `sz idx`, flag `sent idx`). -/
def step (sz : Nat → Nat) (sent : Nat → Bool) (cs ov : Nat) (st : St) : Option St :=
  if sz st.idx > cs then none
  else if tot sz st.cur + sz st.idx > cs ∧ st.newChunk = false then some (close sz ov st st.cur)
  else if sent st.idx = true ∨ tot sz (popFor sz cs (sz st.idx) st.newChunk st.cur) + sz st.idx ≤ cs ∨ st.newChunk = true then
    some ⟨st.chunks, popFor sz cs (sz st.idx) st.newChunk st.cur ++ [st.idx], false, st.idx + 1⟩
  else some (close sz ov st (popFor sz cs (sz st.idx) st.newChunk st.cur))

def run (sz : Nat → Nat) (sent : Nat → Bool) (cs ov len : Nat) : Nat → St → Out
  | 0, _ => .fuel
  | f + 1, st =>
    if st.idx < len then
      match step sz sent cs ov st with
      | none => .error
      | some st' => run sz sent cs ov len f st'
    else .done (if st.newChunk then st.chunks else st.chunks ++ [st.cur])

/-- `merge(splits, chunk_size)` with a budget of `2 * len + 1` steps. -/
def merge (sz : Nat → Nat) (sent : Nat → Bool) (cs ov len : Nat) : Out :=
  run sz sent cs ov len (2 * len + 1) ⟨[], [], true, 0⟩

/-- Invariant of the loop. -/
def Inv (sz : Nat → Nat) (cs len : Nat) (st : St) : Prop :=
  st.idx ≤ len ∧
  (∀ c ∈ st.chunks, tot sz c ≤ cs ∧ c ≠ []) ∧
  (st.newChunk = false → tot sz st.cur ≤ cs ∧ st.cur ≠ []) ∧
  (∀ i, i < st.idx → (∃ c ∈ st.chunks, i ∈ c) ∨ (i ∈ st.cur ∧ st.newChunk = false)) ∧
  (∀ x ∈ st.cur, x < st.idx)

def measure (len : Nat) (st : St) : Nat := 2 * (len - st.idx) + (if st.newChunk then 0 else 1)

theorem close_spec (sz : Nat → Nat) (ov cs len : Nat) (st : St) (hinv : Inv sz cs len st)
    (hnc : st.newChunk = false) : Inv sz cs len (close sz ov st st.cur) ∧
      measure len (close sz ov st st.cur) < measure len st := by
  obtain ⟨hidx, hch, hcur, hcov, hlow⟩ := hinv
  obtain ⟨hcs, hne⟩ := hcur hnc
  refine ⟨⟨hidx, ?_, by simp [close], ?_, ?_⟩, ?_⟩
  · intro c hc'
    simp only [close, List.mem_append, List.mem_singleton] at hc'
    rcases hc' with hc' | hc'
    · exact hch c hc'
    · subst hc'; exact ⟨hcs, hne⟩
  · intro i hi
    left
    simp only [close] at hi ⊢
    rcases hcov i hi with ⟨c, hc', hic⟩ | ⟨hic, _⟩
    · exact ⟨c, by simp [hc'], hic⟩
    · exact ⟨st.cur, by simp, hic⟩
  · intro x hx
    simp only [close] at hx ⊢
    obtain ⟨pre, hpre⟩ := (overlap_carried sz ov st.cur).1
    exact hlow x (by rw [← hpre]; exact List.mem_append_right _ hx)
  · simp [measure, close, hnc]

theorem step_spec (sz : Nat → Nat) (sent : Nat → Bool) (cs ov len : Nat) (st st' : St)
    (hinv : Inv sz cs len st) (hlt : st.idx < len) (hs : step sz sent cs ov st = some st') :
    Inv sz cs len st' ∧ measure len st' < measure len st := by
  unfold step at hs
  split at hs
  · cases hs
  · rename_i hsz
    split at hs
    · rename_i hc
      cases hs
      exact close_spec sz ov cs len st hinv hc.2
    · rename_i hc
      split at hs
      · -- push the split
        cases hs
        obtain ⟨hidx, hch, hcur, hcov, hlow⟩ := hinv
        refine ⟨⟨by simp; omega, hch, ?_, ?_, ?_⟩, ?_⟩
        · intro _
          refine ⟨?_, by simp⟩
          rw [tot_append]
          simp only [tot]
          cases hn : st.newChunk with
          | true =>
            rcases popFor_new sz cs (sz st.idx) st.cur with h0 | h0
            · rw [h0]; simp [tot]; omega
            · omega
          | false =>
            rw [popFor_old]
            rw [hn] at hc
            simp at hc
            omega
        · intro i hi
          simp only at hi ⊢
          by_cases hie : i = st.idx
          · right; subst hie; simp
          · have hi' : i < st.idx := by omega
            rcases hcov i hi' with h | ⟨hic, hnc⟩
            · left; exact h
            · right
              rw [hnc, popFor_old]
              simp [hic]
        · intro x hx
          simp only at hx ⊢
          rw [List.mem_append] at hx
          rcases hx with hx | hx
          · have := hlow x (popFor_sub sz cs (sz st.idx) st.newChunk st.cur x hx); omega
          · simp at hx; omega
        · simp only [measure]
          split <;> omega
      · -- close with the popped chunk: needs `new_chunk = false`, then `cur1 = cur`
        rename_i hno
        cases hs
        have hnc : st.newChunk = false := by
          cases h : st.newChunk
          · rfl
          · rw [h] at hno; simp at hno
        rw [hnc, popFor_old]
        exact close_spec sz ov cs len st hinv hnc

/-- What a finished merge guarantees. -/
def Good (sz : Nat → Nat) (cs len : Nat) : Out → Prop
  | .fuel => False
  | .error => True
  | .done chunks => (∀ c ∈ chunks, tot sz c ≤ cs ∧ c ≠ []) ∧ (∀ i, i < len → ∃ c ∈ chunks, i ∈ c)

theorem run_spec (sz : Nat → Nat) (sent : Nat → Bool) (cs ov len : Nat) :
    ∀ (f : Nat) (st : St), Inv sz cs len st → measure len st < f →
      Good sz cs len (run sz sent cs ov len f st) := by
  intro f
  induction f with
  | zero => intro st _ h; omega
  | succ f ih =>
    intro st hinv hm
    simp only [run]
    split
    · rename_i hlt
      split
      · simp [Good]
      · rename_i st' hs
        have := step_spec sz sent cs ov len st st' hinv hlt hs
        exact ih st' this.1 (by omega)
    · rename_i hge
      obtain ⟨hidx, hch, hcur, hcov, _⟩ := hinv
      have heq : st.idx = len := by omega
      simp only [Good]
      split
      · rename_i hn
        refine ⟨hch, ?_⟩
        intro i hi
        rcases hcov i (by omega) with h | ⟨_, h⟩
        · exact h
        · rw [hn] at h; cases h
      · rename_i hn
        have hn' : st.newChunk = false := by simpa using hn
        refine ⟨?_, ?_⟩
        · intro c hc
          rw [List.mem_append] at hc
          rcases hc with hc | hc
          · exact hch c hc
          · simp at hc; subst hc; exact hcur hn'
        · intro i hi
          rcases hcov i (by omega) with ⟨c, hc, hic⟩ | ⟨hic, _⟩
          · exact ⟨c, by simp [hc], hic⟩
          · exact ⟨st.cur, by simp, hic⟩

/-- **A9.** `SentenceSplitter::merge` always ends within `2·n + 1` iterations (no endless loop:
every iteration either takes the next split or closes a chunk, and a close is always followed by
a take); unless a single split is larger than the chunk size (an error), every chunk is
non-empty and has at most `chunk_size` tokens, and every split is in some chunk (no text is lost
before the final `strip`, which only removes white space). -/
theorem merge_spec (sz : Nat → Nat) (sent : Nat → Bool) (cs ov len : Nat) :
    Good sz cs len (merge sz sent cs ov len) := by
  apply run_spec
  · refine ⟨by simp, by simp, by simp, ?_, by simp⟩
    intro i hi; simp at hi
  · simp [measure]

/-- The error case is exactly a split larger than the chunk size. -/
theorem merge_error_only_oversized (sz : Nat → Nat) (sent : Nat → Bool) (cs ov : Nat) (st : St) :
    step sz sent cs ov st = none ↔ sz st.idx > cs := by
  unfold step
  constructor
  · intro h; split at h
    · assumption
    · split at h
      · cases h
      · split at h <;> cases h
  · intro h; simp [h]

/-! ## 5. Rate limits: the sliding window never lets more than the limit through -/

/-- `prune(q, now, window)`: pop from the front while `now - t ≥ window`. -/
def prune (w now : Nat) : List Nat → List Nat
  | [] => []
  | t :: ts => if t + w ≤ now then prune w now ts else t :: ts

/-- `RateLimiter::check_at` for one key (also `throttle` of the chat, AUD-4a, via `Budget` with
`n = 1`): state after the call and whether the request was accepted. -/
def check (w lim now : Nat) (q : List Nat) : List Nat × Bool :=
  let q := prune w now q
  if q.length ≥ lim then (q, false) else (q ++ [now], true)

/-- A run over requests at the given times: queue and the accepted times. -/
def runReq (w lim : Nat) : List Nat → List Nat → List Nat → List Nat × List Nat
  | [], q, acc => (q, acc)
  | now :: ts, q, acc =>
    let r := check w lim now q
    runReq w lim ts r.1 (if r.2 then acc ++ [now] else acc)

theorem prune_eq_filter (w now : Nat) :
    ∀ q : List Nat, q.Pairwise (· ≤ ·) → prune w now q = q.filter (fun t => decide (now < t + w)) := by
  intro q
  induction q with
  | nil => simp [prune]
  | cons t ts ih =>
    intro hs
    rw [List.pairwise_cons] at hs
    simp only [prune, List.filter_cons]
    by_cases h : t + w ≤ now
    · simp only [h, ↓reduceIte]
      have : ¬ now < t + w := by omega
      simp only [this, decide_false]
      exact ih hs.2
    · simp only [h, ↓reduceIte]
      have : now < t + w := by omega
      simp only [this, decide_true, ↓reduceIte]
      congr 1
      symm
      rw [List.filter_eq_self]
      intro a ha
      have := hs.1 a ha
      simp; omega

/-- Invariant: the queue is exactly the accepted times inside the window at the last time seen,
sorted, and all accepted times are not after `now`. -/
theorem runReq_spec (w lim : Nat) (hw : 0 < w) :
    ∀ (ts : List Nat) (q acc : List Nat) (now0 : Nat),
      ts.Pairwise (· ≤ ·) → (∀ t ∈ ts, now0 ≤ t) → (∀ a ∈ acc, a ≤ now0) → acc.Pairwise (· ≤ ·) →
      q = acc.filter (fun t => decide (now0 < t + w)) → q.length ≤ lim →
      ∀ last, (ts = [] → last = now0) → (ts ≠ [] → last = ts.getLast?.getD now0) →
        (runReq w lim ts q acc).1 = (runReq w lim ts q acc).2.filter (fun t => decide (last < t + w)) ∧
        ((runReq w lim ts q acc).2.filter (fun t => decide (last < t + w))).length ≤ lim := by
  intro ts
  induction ts with
  | nil =>
    intro q acc now0 _ _ _ _ hq hl last h1 _
    have := h1 rfl; subst this
    simp only [runReq]; exact ⟨hq, hq ▸ hl⟩
  | cons now ts ih =>
    intro q acc now0 hts hge hacc hsort hq hl last h1 h2
    rw [List.pairwise_cons] at hts
    have hn0 : now0 ≤ now := hge now (by simp)
    have haccn : ∀ a ∈ acc, a ≤ now := fun a ha => by have := hacc a ha; omega
    have hqs : q.Pairwise (· ≤ ·) := by rw [hq]; exact hsort.filter _
    have hpr : prune w now q = acc.filter (fun t => decide (now < t + w)) := by
      rw [prune_eq_filter w now q hqs, hq, List.filter_filter]
      congr 1; funext t
      by_cases h : now < t + w
      · have : now0 < t + w := by omega
        simp [h, this]
      · simp [h]
    have hlast : (ts = [] → last = now) ∧ (ts ≠ [] → last = ts.getLast?.getD now) := by
      refine ⟨fun he => ?_, fun hne => ?_⟩
      · subst he; simpa using h2 (by simp)
      · have := h2 (by simp)
        rw [this]
        cases ts with
        | nil => exact absurd rfl hne
        | cons a as => simp [List.getLast?_cons]
    simp only [runReq, check]
    by_cases hfull : (prune w now q).length ≥ lim
    · have hpl : (prune w now q).length ≤ q.length := by
        rw [prune_eq_filter w now q hqs]; exact List.length_filter_le _ _
      simp only [hfull, ↓reduceIte]
      exact ih _ acc now hts.2 (fun t ht => hts.1 t ht) haccn hsort hpr (by omega) last hlast.1 hlast.2
    · simp only [hfull, ↓reduceIte]
      apply ih _ (acc ++ [now]) now hts.2 (fun t ht => hts.1 t ht)
      · intro a ha; rw [List.mem_append] at ha; rcases ha with ha | ha
        · exact haccn a ha
        · simp at ha; omega
      · rw [List.pairwise_append]
        refine ⟨hsort, List.pairwise_singleton _ _, ?_⟩
        intro a ha b hb; simp at hb; subst hb; exact haccn a ha
      · rw [hpr, List.filter_append]; simp [show now < now + w by omega]
      · simp; omega
      · exact hlast.1
      · exact hlast.2

/-- **A10.** For any sequence of requests of one key at non-decreasing times: at every point in
time, at most `limit` accepted requests lie in the window before it (`now - t < window`); the
queue the limiter keeps is exactly that set. (Stopping the sequence at any request gives the
statement for every window.) The key table being full only rejects more. -/
theorem sliding_window_respected (w lim : Nat) (hw : 0 < w) (ts : List Nat) (hts : ts.Pairwise (· ≤ ·))
    (now : Nat) (hnow : ts.getLast? = some now) :
    ((runReq w lim ts [] []).2.filter (fun t => decide (now < t + w))).length ≤ lim := by
  cases ts with
  | nil => simp at hnow
  | cons t0 rest =>
    have := runReq_spec w lim hw (t0 :: rest) [] [] t0 hts (by
        intro t ht
        rw [List.pairwise_cons] at hts
        rcases List.mem_cons.mp ht with h | h
        · omega
        · exact hts.1 t h) (by simp) List.Pairwise.nil (by simp) (Nat.zero_le _) now
      (by intro h; cases h) (by intro _; rw [hnow]; rfl)
    exact this.2

/-- `Budget::try_take_at`: all or nothing. -/
def tryTake (w lim now n : Nat) (q : List Nat) : List Nat × Bool :=
  if (prune w now q).length + n > lim then (prune w now q, false)
  else (prune w now q ++ List.replicate n now, true)

/-- **A11.** `try_take` either takes all `n` units or none; after taking, the window holds at most
`limit` units, and more than `limit` units are never taken at once. -/
theorem try_take_spec (w lim now n : Nat) (q : List Nat) :
    ((tryTake w lim now n q).2 = true → (tryTake w lim now n q).1 = prune w now q ++ List.replicate n now ∧
        (tryTake w lim now n q).1.length ≤ lim) ∧
    ((tryTake w lim now n q).2 = false → (tryTake w lim now n q).1 = prune w now q) ∧
    (n > lim → (tryTake w lim now n q).2 = false) := by
  unfold tryTake
  refine ⟨?_, ?_, ?_⟩
  · intro h; split at h
    · simp_all
    · rename_i hle; simp only [hle, ↓reduceIte]; simp; omega
  · intro h; split at h
    · rename_i hgt; simp [hgt]
    · simp_all
  · intro hn; split
    · rfl
    · omega

/-! ## 6. Bounded reads of model responses -/

/-- `read_body_limited(resp, max)`: `Content-Length` first, then chunk by chunk. `none` = TooLarge. -/
def readGo (max : Nat) : List (List Nat) → List Nat → Option (List Nat)
  | [], out => some out
  | c :: cs, out => if out.length + c.length > max then none else readGo max cs (out ++ c)

def readLimited (max : Nat) (contentLength : Option Nat) (chunks : List (List Nat)) : Option (List Nat) :=
  match contentLength with
  | some n => if n > max then none else readGo max chunks []
  | none => readGo max chunks []

theorem readLimited_go (max : Nat) :
    ∀ (cs : List (List Nat)) (out r : List Nat), out.length ≤ max → readGo max cs out = some r →
      r.length ≤ max ∧ r = out ++ cs.flatten := by
  intro cs
  induction cs with
  | nil => intro out r h1 h2; simp [readGo] at h2; subst h2; simp; exact h1
  | cons c cs ih =>
    intro out r h1 h2
    simp only [readGo] at h2
    split at h2
    · cases h2
    · rename_i hle
      have := ih (out ++ c) r (by simp; omega) h2
      exact ⟨this.1, by rw [this.2]; simp⟩

/-- **A12.** A response body is never kept beyond `MAX_RESPONSE_BYTES` (16 MiB): a body that is
returned is the whole body, and it has at most `max` bytes. (`stream_chat` applies the same cap
to the running total of a streamed answer.) -/
theorem read_limited_spec (max : Nat) (cl : Option Nat) (chunks : List (List Nat)) (r : List Nat)
    (h : readLimited max cl chunks = some r) : r.length ≤ max ∧ r = chunks.flatten := by
  have key : readGo max chunks [] = some r → r.length ≤ max ∧ r = chunks.flatten := fun h' => by
    have := readLimited_go max chunks [] r (Nat.zero_le _) h'
    simpa using this
  unfold readLimited at h
  cases cl with
  | none => exact key h
  | some n =>
    by_cases hn : n > max
    · simp [hn] at h
    · simp only [hn, ↓reduceIte] at h; exact key h

/-! ## 7. Index bounds -/

/-- `node::py_find(hay, needle, start)` (Python `str.find`). -/
def pyFind (hay needle : List Nat) (start : Nat) : Option Nat :=
  if needle = [] then (if start ≤ hay.length then some start else none)
  else if needle.length > hay.length then none
  else (List.range' start (hay.length - needle.length + 1 - start)).find?
    (fun i => decide ((hay.drop i).take needle.length = needle))

/-- **A13.** `start_char_idx` / `end_char_idx` of a node always lie inside the document text:
when `py_find` finds the chunk at `s`, then `start ≤ s` and `s + len(chunk) ≤ len(text)`, and the
text really contains the chunk there. -/
theorem py_find_bounds (hay needle : List Nat) (start s : Nat) (h : pyFind hay needle start = some s) :
    start ≤ s ∧ s + needle.length ≤ hay.length ∧ (hay.drop s).take needle.length = needle := by
  unfold pyFind at h
  split at h
  · rename_i hn; subst hn; split at h
    · cases h; simp_all
    · cases h
  · split at h
    · cases h
    · rename_i hn hl
      have hmem := List.mem_of_find?_eq_some h
      have hp := List.find?_some h
      rw [List.mem_range'_1] at hmem
      simp at hp
      exact ⟨hmem.1, by omega, hp⟩

/-- Skip the `false` flags of `b_m`, then consume one `true` (`while !b_m[k] { k += 1 }`, then
the access `b[k]` and `k += 1`); `none` = the index would run past the end. -/
def skipF : List Bool → Option (List Bool)
  | [] => none
  | false :: bs => skipF bs
  | true :: bs => some bs

/-- The transposition loop of `jaro`: for every set flag of `a_m`, find the next set flag of `b_m`.
Returns the number of pairs, `none` if an index would be out of range. -/
def walk : List Bool → List Bool → Option Nat
  | [], _ => some 0
  | false :: as, bs => walk as bs
  | true :: as, bs => match skipF bs with
    | none => none
    | some bs' => (walk as bs').map (· + 1)

def cnt : List Bool → Nat
  | [] => 0
  | b :: bs => (if b then 1 else 0) + cnt bs

theorem skipF_spec : ∀ bs : List Bool, 0 < cnt bs → ∃ bs', skipF bs = some bs' ∧ cnt bs' + 1 = cnt bs := by
  intro bs
  induction bs with
  | nil => intro h; simp [cnt] at h
  | cons b bs ih =>
    intro h
    cases b with
    | false => simp [cnt] at h; obtain ⟨bs', h1, h2⟩ := ih h; exact ⟨bs', by simp [skipF, h1], by simp [cnt]; omega⟩
    | true => exact ⟨bs, by simp [skipF], by simp [cnt]; omega⟩

/-- **A14.** In `jaro`, the matching loop sets one flag in `a_m` and one in `b_m` per match, so
both have `matches` set flags; then the transposition loop never indexes `b_m` or `b` out of range
(the `while !b_m[k]` cannot run off the end) and pairs every match. -/
theorem jaro_transpositions_in_bounds : ∀ (as bs : List Bool), cnt as ≤ cnt bs → walk as bs = some (cnt as) := by
  intro as
  induction as with
  | nil => intro bs _; simp [walk, cnt]
  | cons a as ih =>
    intro bs h
    cases a with
    | false => simp only [walk, cnt]; simp at h ⊢; exact ih bs (by simpa [cnt] using h)
    | true =>
      simp [cnt] at h
      obtain ⟨bs', h1, h2⟩ := skipF_spec bs (by omega)
      simp only [walk, h1, cnt]
      rw [ih bs' (by omega)]
      simp; omega

end PaperRustProof.Ai

#print axioms PaperRustProof.Ai.chat_passages_permitted
#print axioms PaperRustProof.Ai.chat_never_leaks
#print axioms PaperRustProof.Ai.permitted_filter_spec
#print axioms PaperRustProof.Ai.not_in_needs_post_filter
#print axioms PaperRustProof.Ai.semantic_passages_permitted
#print axioms PaperRustProof.Ai.citations_visible
#print axioms PaperRustProof.Ai.references_spec
#print axioms PaperRustProof.Ai.Finding.old_exceeds_sqlite_limit
#print axioms PaperRustProof.Ai.Finding.permitted_filter_is_in
#print axioms PaperRustProof.Ai.query_params_within_limit
#print axioms PaperRustProof.Ai.fixed_case
#print axioms PaperRustProof.Ai.single_filter_unchanged
#print axioms PaperRustProof.Ai.chunk_budget
#print axioms PaperRustProof.Ai.overlap_and_metadata
#print axioms PaperRustProof.Ai.overlap_carried
#print axioms PaperRustProof.Ai.merge_spec
#print axioms PaperRustProof.Ai.merge_error_only_oversized
#print axioms PaperRustProof.Ai.sliding_window_respected
#print axioms PaperRustProof.Ai.try_take_spec
#print axioms PaperRustProof.Ai.read_limited_spec
#print axioms PaperRustProof.Ai.py_find_bounds
#print axioms PaperRustProof.Ai.jaro_transpositions_in_bounds
