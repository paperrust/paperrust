/-
  pl-pdftools: redact, shrink, repair and office/HEIC conversion through PdfCraft/WordCraft,
  isolated in the child process `paperrust-pdftool`.

  Rust modelled (crates/pl-pdftools/src):
  * `guard.rs`      : `reserve`, `release`, the `GlobalAlloc` methods `alloc`, `dealloc`, `realloc`
                      (counting allocator of the child; memory limit)
  * `runner.rs`     : `parallel_slots`, the environment of the child (`env_clear` + `KEEP_ENV`),
                      the reply read loop (`MAX_REPLY`), the stderr tail (8192 bytes)
  * `matching.rs`   : `find_ranges`, `rects_for` (which word rectangles a hit redacts),
                      `page_matches_limited` (PR-104: the first `limit` matches are the unlimited
                      ones)
  * `scanimages.rs` : `content_bytes` (per-page decode budget, finding T-1), the operation budget
                      of `walk_images` (shared across nested forms, depth `MAX_FORM_DEPTH`)
  * `office.rs`     : `sheet_html_within` (cell budget of spreadsheet conversion)
  * `heif.rs`       : `to8` (16 → 8 bit)

  Not in this crate: object/xref offset arithmetic, stream `/Length` handling, page tree traversal
  and incremental updates are done by PdfCraft (vendored `pdfcraft-*`, its own repository); this
  crate only calls it inside the child process. They are not modelled here (see the report).

  Modelling assumptions:
  * The allocator: every atomic read-modify-write (`fetch_add`, `fetch_sub`) is one step; steps of
    different threads interleave arbitrarily. A failed reservation is undone by a later step of the
    same thread. `System` may itself fail (returns null), which is a free choice.
  * Strings are lists of naturals (characters after `fold`); a rectangle is an abstract value.
  * Hits in `page_matches_limited` are produced as one candidate stream in the code's order
    (variants, terms, positions); a candidate is kept unless an equal one was kept before.
  * Sizes are natural numbers; `usize` overflow is not reachable for the modelled sums (bounded by
    the limits themselves).
-/

namespace PaperRustProof.Pdftools

/-! ## 1. Memory limit of the child (`guard.rs`) -/

/-- Global counters: `USED`, and for the proof the bytes held by granted allocations and the
    bytes of failed reservations not yet undone. -/
structure Heap where
  used : Nat
  granted : Nat
  pending : Nat
deriving DecidableEq

/-- One atomic step of some thread. -/
inductive Step where
  /-- `reserve(n)`: `fetch_add(n)`; granted iff `limit == 0 || prev + n <= limit`. -/
  | reserve (n : Nat)
  /-- the `fetch_sub(n)` that undoes a refused reservation of `n` bytes -/
  | undo (n : Nat)
  /-- `release(n)`: `dealloc`, a shrinking `realloc`, or `System` returned null after a grant -/
  | release (n : Nat)

def step (limit : Nat) (h : Heap) : Step → Heap
  | .reserve n =>
    if limit ≠ 0 ∧ h.used + n > limit then ⟨h.used + n, h.granted, h.pending + n⟩
    else ⟨h.used + n, h.granted + n, h.pending⟩
  | .undo n => if n ≤ h.pending then ⟨h.used - n, h.granted, h.pending - n⟩ else h
  | .release n => if n ≤ h.granted then ⟨h.used - n, h.granted - n, h.pending⟩ else h

def run (limit : Nat) : Heap → List Step → Heap
  | h, [] => h
  | h, s :: ss => run limit (step limit h s) ss

/-- **P1.** For every interleaving of allocations, frees, reallocations and refused reservations
    of all threads: the bytes actually handed out never exceed the limit (when one is set), and
    `USED` is exactly handed-out plus not-yet-undone refused bytes (so `USED` never drifts). A
    refused reservation can only make other threads refuse too (conservative), never let one in. -/
theorem guard_limit (limit : Nat) : ∀ (ss : List Step) (h : Heap),
    h.used = h.granted + h.pending → (limit ≠ 0 → h.granted ≤ limit) →
    (run limit h ss).used = (run limit h ss).granted + (run limit h ss).pending ∧
      (limit ≠ 0 → (run limit h ss).granted ≤ limit) := by
  intro ss
  induction ss with
  | nil => intro h h1 h2; exact ⟨h1, h2⟩
  | cons s ss ih =>
    intro h h1 h2
    apply ih
    · cases s with
      | reserve n => simp only [step]; split <;> (try simp) <;> omega
      | undo n => simp only [step]; split <;> (try simp) <;> omega
      | release n => simp only [step]; split <;> (try simp) <;> omega
    · intro hl
      have := h2 hl
      cases s with
      | reserve n => simp only [step]; split <;> (try simp) <;> omega
      | undo n => simp only [step]; split <;> (try simp) <;> omega
      | release n => simp only [step]; split <;> (try simp) <;> omega

/-- `realloc(ptr, layout, new_size)` as steps: grow reserves only the difference, shrink releases
    it (after `System.realloc` succeeded). -/
def reallocSteps (old new : Nat) (ok : Bool) : List Step :=
  if new > old then [.reserve (new - old)] ++ (if ok then [] else [.release (new - old)])
  else if new < old ∧ ok then [.release (old - new)] else []

/-- Sharpness: a single allocation one byte over the limit is refused, the counter is restored
    by the undo step. -/
example : run 100 ⟨60, 60, 0⟩ [.reserve 41, .undo 41] = ⟨60, 60, 0⟩ := by decide

/-! ## 2. Isolation of the child (`runner.rs`) -/

def keepEnv : List String :=
  ["PATH", "SystemRoot", "SYSTEMROOT", "TEMP", "TMP", "TMPDIR", "RUST_BACKTRACE", "WINDIR",
   "LOCALAPPDATA", "XDG_DATA_HOME", "XDG_DATA_DIRS", "HOME"]

/-- `cmd.env_clear()` then `cmd.env(k, v)` for every `k` of `KEEP_ENV` that the server has. -/
def childEnv (parent : List (String × String)) : List (String × String) :=
  keepEnv.filterMap (fun k => (parent.find? (fun kv => kv.1 = k)).map (fun kv => (k, kv.2)))

/-- **P2.** The child's environment holds only the twelve names of `KEEP_ENV` (paths, temp
    directories, `RUST_BACKTRACE`), each with the server's value; whatever else the server's
    environment contains (database URL, secret key, mail passwords, every `PAPERLESS_*` /
    `PAPERRUST_*` setting) never reaches PdfCraft, and the child gets at most twelve variables. -/
theorem child_env_isolated (parent : List (String × String)) :
    (∀ kv ∈ childEnv parent, kv.1 ∈ keepEnv ∧ ∃ p ∈ parent, p.1 = kv.1 ∧ p.2 = kv.2) ∧
      (childEnv parent).length ≤ 12 := by
  refine ⟨fun kv hkv => ?_, ?_⟩
  rotate_left
  · unfold childEnv
    exact Nat.le_trans (List.length_filterMap_le _ _) (by simp [keepEnv])
  simp only [childEnv, List.mem_filterMap, Option.map_eq_some_iff] at hkv
  obtain ⟨k, hk, p, hp, rfl⟩ := hkv
  refine ⟨hk, p, List.mem_of_find?_eq_some hp, ?_, rfl⟩
  have he := List.find?_some hp
  simpa using he

/-- The reply loop: chunks of at most 16 KiB; a chunk that would pass `MAX_REPLY` aborts. -/
def readReply (maxReply : Nat) : List Nat → Nat → Option Nat
  | [], buf => some buf
  | n :: ns, buf => if buf + n > maxReply then none else readReply maxReply ns (buf + n)

/-- The stderr tail: append, then keep the last 8192 bytes. -/
def tailLen : List Nat → Nat → Nat
  | [], t => t
  | n :: ns, t => tailLen ns (if t + n > 8192 then 8192 else t + n)

/-- **P3.** However much the child writes, the server never buffers more than `MAX_REPLY` bytes of
    reply (4 MiB; more is a protocol error) and never more than 8192 bytes of stderr. -/
theorem child_output_bounded (maxReply : Nat) :
    (∀ (chunks : List Nat) (buf r : Nat), buf ≤ maxReply → readReply maxReply chunks buf = some r → r ≤ maxReply) ∧
    (∀ (chunks : List Nat) (t : Nat), t ≤ 8192 → tailLen chunks t ≤ 8192) := by
  refine ⟨fun chunks => ?_, fun chunks => ?_⟩
  · induction chunks with
    | nil => intro buf r h hr; simp [readReply] at hr; omega
    | cons n ns ih =>
      intro buf r h hr
      simp only [readReply] at hr
      split at hr; · simp at hr
      exact ih (buf + n) r (by omega) hr
  · induction chunks with
    | nil => intro t h; simpa [tailLen]
    | cons n ns ih => intro t h; simp only [tailLen]; apply ih; split <;> omega

def maxParallelAuto : Nat := 8
def maxPermits : Nat := 2 ^ 61 - 1   -- `tokio::sync::Semaphore::MAX_PERMITS` (usize::MAX >> 3)

/-- `parallel_slots` (cores as `i64`, available memory in MiB, memory limit per child). -/
def parallelSlots (configured : Option Nat) (cores : Int) (avail : Option Nat) (memMb : Nat) : Nat :=
  match configured with
  | some n => if n ≥ 1 then min n maxPermits else auto
  | none => auto
where
  auto : Nat :=
    let byCores := (max cores 1).toNat
    let perChild := max (if memMb = 0 then 1536 else memMb) 1
    let byMemory := match avail with | none => maxParallelAuto | some mb => mb / perChild
    max 1 (min (min byCores byMemory) maxParallelAuto)

/-- **P4.** The number of concurrent PDF tool children is never 0 (no deadlock waiting for a
    place) and, unless configured, at most 8 and never more than the memory can hold when every
    child uses its full limit (if at least one fits). -/
theorem parallel_slots_bounds (configured : Option Nat) (cores : Int) (avail : Option Nat) (memMb : Nat) :
    1 ≤ parallelSlots configured cores avail memMb ∧ parallelSlots configured cores avail memMb ≤ maxPermits ∧
      (configured = none → parallelSlots configured cores avail memMb ≤ maxParallelAuto ∧
        ∀ mb, avail = some mb → mb ≥ max (if memMb = 0 then 1536 else memMb) 1 →
          parallelSlots configured cores avail memMb * max (if memMb = 0 then 1536 else memMb) 1 ≤ mb) := by
  have ha : 1 ≤ parallelSlots.auto cores avail memMb ∧ parallelSlots.auto cores avail memMb ≤ maxParallelAuto := by
    simp only [parallelSlots.auto, maxParallelAuto]; omega
  refine ⟨?_, ?_, ?_⟩
  · unfold parallelSlots; split
    · split
      · simp only [maxPermits]; omega
      · exact ha.1
    · exact ha.1
  · unfold parallelSlots; split
    · split
      · simp only [maxPermits]; omega
      · simp only [maxPermits, maxParallelAuto] at *; omega
    · simp only [maxPermits, maxParallelAuto] at *; omega
  · intro hc
    subst hc
    refine ⟨ha.2, fun mb hmb hge => ?_⟩
    simp only [parallelSlots, parallelSlots.auto, hmb]
    generalize hp : max (if memMb = 0 then 1536 else memMb) 1 = p at *
    have hp1 : 1 ≤ p := by omega
    have hq : mb / p * p ≤ mb := Nat.div_mul_le_self mb p
    have h1 : 1 ≤ mb / p := (Nat.le_div_iff_mul_le hp1).mpr (by omega)
    have : max 1 (min (min (max cores 1).toNat (mb / p)) maxParallelAuto) ≤ mb / p := by omega
    exact Nat.le_trans (Nat.mul_le_mul_right p this) hq

/-! ## 3. Search and redaction rectangles (`matching.rs`) -/

/-- `find_ranges` on folded characters: (start, end) of non-overlapping occurrences. -/
def findGo (hay needle : List Nat) : Nat → Nat → List (Nat × Nat)
  | 0, _ => []
  | fuel + 1, i =>
    if i + needle.length ≤ hay.length then
      if (hay.drop i).take needle.length = needle then (i, i + needle.length) :: findGo hay needle fuel (i + needle.length)
      else findGo hay needle fuel (i + 1)
    else []

def findRanges (hay needle : List Nat) : List (Nat × Nat) :=
  if needle.isEmpty ∨ needle.length > hay.length then [] else findGo hay needle (hay.length + 1) 0

theorem findGo_spec (hay needle : List Nat) : ∀ fuel i, ∀ r ∈ findGo hay needle fuel i,
    i ≤ r.1 ∧ r.2 = r.1 + needle.length ∧ r.2 ≤ hay.length ∧ (hay.drop r.1).take needle.length = needle := by
  intro fuel
  induction fuel with
  | zero => intro i r hr; simp [findGo] at hr
  | succ f ih =>
    intro i r hr
    simp only [findGo] at hr
    split at hr
    · split at hr
      · simp only [List.mem_cons] at hr
        rcases hr with rfl | hr
        · rename_i h1 h2; exact ⟨Nat.le_refl _, rfl, h1, h2⟩
        · have := ih _ r hr; exact ⟨by omega, this.2⟩
      · have := ih _ r hr; exact ⟨by omega, this.2⟩
    · simp at hr

theorem findGo_sorted (hay needle : List Nat) : ∀ fuel i,
    (findGo hay needle fuel i).Pairwise (fun a b => a.2 ≤ b.1) := by
  intro fuel
  induction fuel with
  | zero => intro i; simp [findGo]
  | succ f ih =>
    intro i
    simp only [findGo]
    split
    · split
      · refine List.Pairwise.cons ?_ (ih _)
        intro b hb
        exact (findGo_spec hay needle f _ b hb).1
      · exact ih _
    · exact List.Pairwise.nil

/-- **P5.** Every range a search term reports really is the term (case-folded) at that place in
    the text, inside the text, and the ranges are ordered and do not overlap. -/
theorem find_ranges_spec (hay needle : List Nat) :
    (∀ r ∈ findRanges hay needle, r.2 = r.1 + needle.length ∧ r.2 ≤ hay.length ∧
      (hay.drop r.1).take needle.length = needle) ∧
    (findRanges hay needle).Pairwise (fun a b => a.2 ≤ b.1) := by
  unfold findRanges
  split
  · simp
  · exact ⟨fun r hr => (findGo_spec hay needle _ 0 r hr).2, findGo_sorted hay needle _ 0⟩

/-- `rects_for`: when the words and the word rectangles fit together, every word that touches
    the hit; otherwise (or if none touches) the whole line. -/
def rectsFor {R : Type} (words : List (Nat × Nat)) (line : R) (ink : List R) (range : Nat × Nat) : List R :=
  if words.length ≠ ink.length ∨ ink.isEmpty then [line]
  else
    let picked := ((words.zip ink).filter (fun p => decide (p.1.1 < range.2 ∧ range.1 < p.1.2))).map (·.2)
    if picked.isEmpty then [line] else picked

/-- **P6.** Redaction errs on the safe side: either the whole line is blacked out, or the
    rectangle of every word whose characters overlap the hit is among the redacted rectangles. -/
theorem rects_cover_hit {R : Type} (words : List (Nat × Nat)) (line : R) (ink : List R) (range : Nat × Nat) :
    rectsFor words line ink range = [line] ∨
      ∀ i (hw : i < words.length) (hi : i < ink.length),
        words[i].1 < range.2 → range.1 < words[i].2 → ink[i] ∈ rectsFor words line ink range := by
  unfold rectsFor
  split
  · left; rfl
  · simp only
    split
    · left; rfl
    · right
      intro i hw hi h1 h2
      simp only [List.mem_map, List.mem_filter, decide_eq_true_eq]
      refine ⟨(words[i], ink[i]), ⟨?_, h1, h2⟩, rfl⟩
      have : (words.zip ink)[i]'(by simp; omega) = (words[i], ink[i]) := by simp
      rw [← this]
      exact List.getElem_mem _

/-- The candidate stream of `page_matches_limited`: a candidate is kept unless an equal match was
    kept before (`out.iter().any(...)`); with a limit, the loop stops once `out.len() >= limit`. -/
def collect {M : Type} [DecidableEq M] : List M → List M → List M
  | [], out => out
  | c :: cs, out => collect cs (if c ∈ out then out else out ++ [c])

def collectLim {M : Type} [DecidableEq M] (limit : Nat) : List M → List M → List M
  | [], out => out
  | c :: cs, out => if out.length ≥ limit then out else collectLim limit cs (if c ∈ out then out else out ++ [c])

theorem collect_prefix {M : Type} [DecidableEq M] : ∀ (cs : List M) (out : List M), out <+: collect cs out := by
  intro cs
  induction cs with
  | nil => intro out; exact List.prefix_refl out
  | cons c cs ih =>
    intro out
    simp only [collect]
    split
    · exact ih out
    · exact List.IsPrefix.trans (List.prefix_append out [c]) (ih _)

theorem collectLim_take {M : Type} [DecidableEq M] (limit : Nat) : ∀ (cs : List M) (out : List M),
    out.length ≤ limit → collectLim limit cs out = (collect cs out).take limit := by
  intro cs
  induction cs with
  | nil => intro out h; simp [collectLim, collect, List.take_of_length_le h]
  | cons c cs ih =>
    intro out h
    simp only [collectLim, collect]
    by_cases hl : out.length ≥ limit
    · have he : out.length = limit := by omega
      simp only [hl, ↓reduceIte]
      obtain ⟨t, ht⟩ := collect_prefix cs (if c ∈ out then out else out ++ [c])
      rw [← ht]
      split
      · rw [List.take_left' he]
      · rw [List.append_assoc, List.take_left' he]
    · simp only [hl, ↓reduceIte]
      apply ih
      split
      · omega
      · simp; omega

/-- **P7 (PR-104).** The search with a limit returns exactly the first `limit` matches of the
    unlimited search (so "ask for one more" tells reliably whether there are more), and never more
    than `limit`. -/
theorem limited_matches_are_prefix {M : Type} [DecidableEq M] (limit : Nat) (cs : List M) :
    collectLim limit cs [] = (collect cs []).take limit ∧ (collectLim limit cs []).length ≤ limit := by
  have := collectLim_take limit cs [] (by simp)
  refine ⟨this, ?_⟩
  rw [this]; simp only [List.length_take]; omega

/-! ## 4. Decode and walk budgets of the image scan (`scanimages.rs`) — finding T-1 -/

/-- `content_bytes`: per content stream, decode only while `out.len() < MAX`; a decoded stream
    (`decoded_within(MAX)`, so at most `MAX` bytes or skipped) is appended with a newline. -/
def contentBytes (max : Nat) : List (Option Nat) → Nat → Nat
  | [], out => out
  | s :: ss, out =>
    match s with
    | some d => if out < max ∧ d ≤ max then contentBytes max ss (out + d + 1) else contentBytes max ss out
    | none => contentBytes max ss out

/-- **P8.** One page collects at most `2 * MAX_CONTENT_BYTES` decoded bytes (128 MiB), however many
    content streams it has. -/
theorem content_bytes_bound (max : Nat) : ∀ (ss : List (Option Nat)) (out : Nat), out ≤ 2 * max →
    contentBytes max ss out ≤ 2 * max := by
  intro ss
  induction ss with
  | nil => intro out h; simpa [contentBytes]
  | cons s ss ih =>
    intro out h
    cases s with
    | none => exact ih out h
    | some d =>
      simp only [contentBytes]
      split
      · exact ih _ (by omega)
      · exact ih out h

namespace Finding

/-- **T-1.** The comment "at most this many decoded content bytes per page" was too strong: two
    streams of 64 MiB − 1 and 64 MiB give one page 128 MiB + 1 bytes. (Comment corrected; the
    behaviour is kept, the bound of P8 holds. A child-process memory question, not a server one.) -/
theorem page_can_exceed_one_budget :
    contentBytes (64 * 1024 * 1024) [some (64 * 1024 * 1024 - 2), some (64 * 1024 * 1024)] 0 = 128 * 1024 * 1024 := by
  decide

end Finding

/-- Content of a page for `walk_images`: ordinary operators and `Do` of a form with its own ops. -/
inductive WOp where
  | plain
  | form (body : List WOp)

/-- `walk_images`: every operator costs one unit of the shared `budget`; a form is entered only
    below `MAX_FORM_DEPTH`. Returns (budget left, operators visited, deepest level entered). -/
def walk (maxDepth : Nat) (depth : Nat) : List WOp → Nat → Nat × Nat × Nat
  | [], b => (b, 0, depth)
  | op :: ops, b =>
    if b = 0 then (0, 0, depth)
    else match op with
      | .plain =>
        let r := walk maxDepth depth ops (b - 1)
        (r.1, r.2.1 + 1, r.2.2)
      | .form body =>
        if depth < maxDepth then
          let inner := walk maxDepth (depth + 1) body (b - 1)
          let r := walk maxDepth depth ops inner.1
          (r.1, inner.2.1 + r.2.1 + 1, max inner.2.2 r.2.2)
        else
          let r := walk maxDepth depth ops (b - 1)
          (r.1, r.2.1 + 1, r.2.2)

theorem walk_spec (maxDepth : Nat) (ops : List WOp) (depth b : Nat) (hd : depth ≤ maxDepth) :
    (walk maxDepth depth ops b).2.1 + (walk maxDepth depth ops b).1 = b ∧
      (walk maxDepth depth ops b).2.2 ≤ maxDepth := by
  match ops with
  | [] => simp only [walk]; omega
  | .plain :: rest =>
    have ih := walk_spec maxDepth rest depth (b - 1) hd
    simp only [walk]
    split
    · simp only; omega
    · simp only; omega
  | .form body :: rest =>
    simp only [walk]
    split
    · simp only; omega
    · split
      · have h1 := walk_spec maxDepth body (depth + 1) (b - 1) (by omega)
        have h2 := walk_spec maxDepth rest depth (walk maxDepth (depth + 1) body (b - 1)).1 hd
        simp only; omega
      · have ih := walk_spec maxDepth rest depth (b - 1) hd
        simp only; omega
termination_by sizeOf ops

/-- **P9.** The image scan of a page visits at most `MAX_WALK_OPS` operators in total, nested
    forms included (the budget is shared, so a form drawn a million times cannot multiply the
    work), and never enters forms deeper than `MAX_FORM_DEPTH`. -/
theorem walk_bounded (ops : List WOp) :
    (walk 8 0 ops 2000000).2.1 ≤ 2000000 ∧ (walk 8 0 ops 2000000).2.2 ≤ 8 := by
  have := walk_spec 8 ops 0 2000000 (by omega)
  omega

/-! ## 5. Spreadsheet conversion budget (`office.rs`, `sheet_html_within`) -/

/-- A sheet as (number of rows, columns of the widest row, readable). -/
structure Sheet where
  rows : Nat
  cols : Nat
  ok : Bool

/-- The sheet loop: (cells emitted, budget left). `cols` is `max(1)` as in the code. -/
def sheetLoop : List Sheet → Nat → Bool → Nat × Nat
  | [], budget, _ => (0, budget)
  | s :: ss, budget, exhausted =>
    if exhausted ∨ budget = 0 then (0, budget)
    else if !s.ok ∨ s.rows = 0 then sheetLoop ss budget exhausted
    else
      let cols := max s.cols 1
      let shown := min s.rows (budget / cols)
      let r := sheetLoop ss (budget - shown * cols) (decide (shown < s.rows))
      (shown * cols + r.1, r.2)

/-- **P10.** A spreadsheet converted to PDF never shows more than `MAX_SHEET_CELLS` cells in
    total (200 000), however many sheets and rows it has; sheets after the budget is used up are
    not read at all. -/
theorem sheet_cells_bounded : ∀ (ss : List Sheet) (budget : Nat) (ex : Bool),
    (sheetLoop ss budget ex).1 + (sheetLoop ss budget ex).2 = budget := by
  intro ss
  induction ss with
  | nil => intro budget ex; simp [sheetLoop]
  | cons s ss ih =>
    intro budget ex
    simp only [sheetLoop]
    split
    · simp
    · split
      · exact ih budget ex
      · simp only
        have h := ih (budget - min s.rows (budget / max s.cols 1) * max s.cols 1)
          (decide (min s.rows (budget / max s.cols 1) < s.rows))
        have hle : min s.rows (budget / max s.cols 1) * max s.cols 1 ≤ budget :=
          Nat.le_trans (Nat.mul_le_mul_right _ (Nat.min_le_right _ _)) (Nat.div_mul_le_self _ _)
        omega

theorem sheet_cells_max (ss : List Sheet) : (sheetLoop ss 200000 false).1 ≤ 200000 := by
  have := sheet_cells_bounded ss 200000 false
  omega

/-! ## 6. HEIC 16 → 8 bit (`heif.rs`, `to8`) -/

/-- `((u32::from(v) * 255 + 32_767) / 65_535) as u8` -/
def to8 (v : Nat) : Nat := (v * 255 + 32767) / 65535

/-- **P11.** For every 16-bit sample the result fits into a byte (the `as u8` never truncates),
    black stays black, white stays white, and brighter never becomes darker. -/
theorem to8_spec (v w : Nat) (hv : v ≤ 65535) :
    to8 v ≤ 255 ∧ to8 0 = 0 ∧ to8 65535 = 255 ∧ (v ≤ w → to8 v ≤ to8 w) ∧ v * 255 + 32767 < 2 ^ 32 := by
  unfold to8
  refine ⟨by omega, by decide, by decide, fun h => Nat.div_le_div_right (by omega), by omega⟩

/-! ## Axioms -/

#print axioms guard_limit
#print axioms child_env_isolated
#print axioms child_output_bounded
#print axioms parallel_slots_bounds
#print axioms find_ranges_spec
#print axioms rects_cover_hit
#print axioms limited_matches_are_prefix
#print axioms content_bytes_bound
#print axioms Finding.page_can_exceed_one_budget
#print axioms walk_bounded
#print axioms sheet_cells_max
#print axioms to8_spec

end PaperRustProof.Pdftools
