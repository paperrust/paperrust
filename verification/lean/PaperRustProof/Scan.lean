/-
  pl-scan: scanner intake (eSCL scan button, SMTP device intake).

  Rust modelled (crates/pl-scan/src):
  * `xml.rs`   : `parse` (stack parser with `MAX_DEPTH = 32`, `MAX_NODES = 20_000`, DOCTYPE refused)
  * `escl.rs`  : `Status::job` (finding S-1, before and after the fix), `Client::read_limited`,
                 the same-origin test of `Client::create_job`, `ScanSettings::resolve`
  * `job.rs`   : the page loop of `run_scan_budgeted` (page/byte limits, memory charge,
                 `MAX_NOT_READY`, flatbed), `MemoryBudget::take`/`give_back` with `Reservation`,
                 `ScanJob::cancel`/`commit` (a confirmed cancel never ends with an imported scan)
  * `token.rs` : the rejection sampling of `generate` (uniform characters)
  * `smtp.rs`  : the session state machine of `command` (EHLO/STARTTLS/AUTH/MAIL/RCPT/DATA/RSET),
                 `Conn::line` (line length bound)

  Modelling assumptions:
  * XML: only the event kinds matter (start, empty, end, text, doctype); a node is represented by
    its depth and its number of nodes, which is all the limits speak about.
  * Strings of `Status::job` are lists of characters.
  * Scan loop: the device's answers are a list; whether the shared memory budget has room at a
    page (another job may have used it) is part of the answer. Jam/status reads after `Done` are
    not modelled (they only turn a success into an error).
  * Memory budget: a fixed maximum (the registry sets it at every job start; a lowered maximum
    only blocks new charges, which the code handles and is not modelled further).
  * Cancel/commit: every operation runs under the `view` lock, i.e. atomically; the trace of
    operations is arbitrary (any interleaving of the HTTP cancel and the job task).
  * SMTP: device lookups, IP checks and the re-check at DATA are inputs of the commands; I/O
    errors (close) are not modelled; `require_tls` is fixed per session.
-/

namespace PaperRustProof.Scan

/-! ## 1. XML parser: depth and node limits -/

inductive Ev where
  | start | empty | stop | text | doctype
deriving DecidableEq

/-- A finished node: its depth and its number of nodes. -/
structure Sm where
  d : Nat
  s : Nat

def finish (cs : List Sm) : Sm := ⟨1 + (cs.map Sm.d).foldr max 0, 1 + (cs.map Sm.s).sum⟩

def MAXD : Nat := 32
def MAXN : Nat := 20000

/-- `xml::parse`: the stack holds the children of the open elements (top first). -/
def parse : List (List Sm) → Nat → List Ev → Option Sm
  | _, _, [] => none
  | _, _, .doctype :: _ => none
  | st, n, .text :: es => parse st n es
  | st, n, .start :: es => if n + 1 > MAXN ∨ st.length ≥ MAXD then none else parse ([] :: st) (n + 1) es
  | st, n, .empty :: es =>
    if n + 1 > MAXN ∨ st.length ≥ MAXD then none else
    match st with
    | [] => some ⟨1, 1⟩
    | f :: fs => parse ((⟨1, 1⟩ :: f) :: fs) (n + 1) es
  | st, n, .stop :: es =>
    match st with
    | [] => none
    | [f] => some (finish f)
    | f :: g :: fs => parse ((finish f :: g) :: fs) n es

/-- Children of the top frame have depth at most `b`, those of the next frame at most `b + 1`, … -/
def okStack : Nat → List (List Sm) → Prop
  | _, [] => True
  | b, f :: fs => (∀ c ∈ f, c.d ≤ b) ∧ okStack (b + 1) fs

def total (st : List (List Sm)) : Nat := (st.map (fun f => (f.map Sm.s).sum + 1)).sum

theorem total_push (st : List (List Sm)) : total ([] :: st) = total st + 1 := by
  simp [total]; omega

theorem total_child (c : Sm) (f : List Sm) (fs : List (List Sm)) :
    total ((c :: f) :: fs) = total (f :: fs) + c.s := by
  simp [total]; omega

theorem total_finish (f g : List Sm) (fs : List (List Sm)) :
    total ((finish f :: g) :: fs) = total (f :: g :: fs) := by
  simp [total, finish]; omega

theorem total_one (f : List Sm) : total [f] = (finish f).s := by
  simp [total, finish]; omega

theorem foldr_max_le (l : List Nat) (b : Nat) (h : ∀ x ∈ l, x ≤ b) : l.foldr max 0 ≤ b := by
  induction l with
  | nil => simp
  | cons x l ih =>
    simp only [List.foldr_cons]
    have := h x (by simp)
    have := ih (fun y hy => h y (by simp [hy]))
    omega

theorem finish_d (f : List Sm) (b : Nat) (h : ∀ c ∈ f, c.d ≤ b) : (finish f).d ≤ 1 + b := by
  simp only [finish]
  have := foldr_max_le (f.map Sm.d) b (by intro x hx; obtain ⟨c, hc, rfl⟩ := List.mem_map.mp hx; exact h c hc)
  omega

/-- **S1.** Whatever the device sends: a parsed eSCL tree has depth at most 32 and at most 20 000
nodes (a deeper or larger document is refused, never half-built). -/
theorem parse_bounds : ∀ (es : List Ev) (st : List (List Sm)) (n : Nat) (r : Sm),
    st.length ≤ MAXD → okStack (MAXD - st.length) st → total st ≤ n → n ≤ MAXN →
      parse st n es = some r → r.d ≤ MAXD ∧ r.s ≤ MAXN := by
  intro es
  induction es with
  | nil => intro st n r _ _ _ _ h; simp [parse] at h
  | cons e es ih =>
    intro st n r hl hok htot hn h
    cases e with
    | doctype => simp [parse] at h
    | text => exact ih st n r hl hok htot hn (by simpa [parse] using h)
    | start =>
      simp only [parse] at h
      split at h
      · simp at h
      · rename_i hc
        refine ih ([] :: st) (n + 1) r (by simp; omega) ?_ ?_ (by omega) h
        · simp only [okStack, List.not_mem_nil, false_implies, implies_true, true_and, List.length_cons]
          have e : MAXD - (st.length + 1) + 1 = MAXD - st.length := by simp only [MAXD] at *; omega
          rw [e]; exact hok
        · rw [total_push]; omega
    | empty =>
      simp only [parse] at h
      split at h
      · simp at h
      · rename_i hc
        cases st with
        | nil => simp at h; subst h; simp [MAXD, MAXN]
        | cons f fs =>
          simp only at h
          refine ih ((⟨1, 1⟩ :: f) :: fs) (n + 1) r (by simpa using hl) ?_ ?_ (by omega) h
          · simp only [okStack, List.length_cons, List.mem_cons, forall_eq_or_imp] at hok ⊢
            exact ⟨⟨by simp only [List.length_cons, MAXD] at hc ⊢; omega, hok.1⟩, hok.2⟩
          · rw [total_child]; simp only; omega
    | stop =>
      simp only [parse] at h
      match st, h with
      | [f], h =>
        simp at h; subst h
        simp only [okStack, List.length_cons, List.length_nil] at hok
        refine ⟨by have := finish_d f _ hok.1; simp only [MAXD] at *; omega, ?_⟩
        rw [total_one] at htot; simp only [MAXN] at *; omega
      | f :: g :: fs, h =>
        simp only at h
        refine ih ((finish f :: g) :: fs) n r (by simp at hl ⊢; omega) ?_ ?_ hn h
        · simp only [okStack, List.length_cons, List.mem_cons, forall_eq_or_imp] at hok ⊢
          obtain ⟨h1, h2, h3⟩ := hok
          have hf := finish_d f _ h1
          have e : MAXD - (fs.length + 1) = MAXD - (fs.length + 1 + 1) + 1 := by
            simp only [List.length_cons, MAXD] at hl; simp only [MAXD]; omega
          refine ⟨⟨by omega, ?_⟩, ?_⟩
          · rw [e]; exact h2
          · rw [e]; exact h3
        · rw [total_finish]; exact htot

theorem parse_top (es : List Ev) (r : Sm) (h : parse [] 0 es = some r) : r.d ≤ 32 ∧ r.s ≤ 20000 :=
  parse_bounds es [] 0 r (by simp [MAXD]) trivial (by simp [total]) (by simp [MAXN]) h

/-! ## 2. `Status::job`: which job a status entry belongs to (finding S-1) -/

def trimEnd (s : List Char) : List Char := (s.reverse.dropWhile (· = '/')).reverse

/-- `trim_end_matches('/').rsplit('/').next()`: the last path segment. -/
def lastSeg (s : List Char) : List Char := ((trimEnd s).reverse.takeWhile (· ≠ '/')).reverse

/-- Before the fix: `uri.trim_end_matches('/').ends_with(tail)`. -/
def matchOld (job uri : List Char) : Bool := !(lastSeg job).isEmpty && (lastSeg job).isSuffixOf (trimEnd uri)

/-- After the fix: the last segments are equal. -/
def matchNew (job uri : List Char) : Bool := !(lastSeg job).isEmpty && decide (lastSeg uri = lastSeg job)

def findJob (m : List Char → List Char → Bool) (job : List Char) : List (List Char × Nat) → Option Nat
  | [] => none
  | (u, st) :: rest => if m job u then some st else findJob m job rest

namespace Finding

/-- **S-1 (counterexample).** Device with numeric job ids lists the older job `/J/21` (state 1 =
aborted with jam) before the running job `/J/1` (state 0). Before the fix the lookup for `/J/1`
returned the state of `/J/21`, so a finished scan could be reported as a paper jam and thrown
away; after the fix it returns its own state. -/
theorem suffix_takes_other_job :
    findJob matchOld ['/', 'J', '/', '1'] [(['/', 'J', '/', '2', '1'], 1), (['/', 'J', '/', '1'], 0)] = some 1 ∧
      findJob matchNew ['/', 'J', '/', '1'] [(['/', 'J', '/', '2', '1'], 1), (['/', 'J', '/', '1'], 0)] = some 0 := by
  decide

end Finding

/-- **S2 (after the fix).** The entry found belongs to a job with exactly the job's last path
segment; an entry with another segment is never taken, wherever it is in the list. -/
theorem findJob_new_sound (job : List Char) :
    ∀ (l : List (List Char × Nat)) (st : Nat), findJob matchNew job l = some st →
      ∃ u, (u, st) ∈ l ∧ lastSeg u = lastSeg job ∧ lastSeg job ≠ [] := by
  intro l
  induction l with
  | nil => intro st h; simp [findJob] at h
  | cons e rest ih =>
    intro st h
    obtain ⟨u, s⟩ := e
    simp only [findJob] at h
    split at h
    · rename_i hm
      simp at h; subst h
      simp only [matchNew, Bool.and_eq_true, Bool.not_eq_true', List.isEmpty_eq_false_iff,
        decide_eq_true_eq] at hm
      exact ⟨u, by simp, hm.2, hm.1⟩
    · obtain ⟨u', hu, h1, h2⟩ := ih st h
      exact ⟨u', by simp [hu], h1, h2⟩

/-! ## 3. Bounded reads and the job URL -/

/-- `read_limited` without `Content-Length`: chunks are appended while the total stays within
`limit`; `none` = `TooLarge`. -/
def readLimited (limit : Nat) : List Nat → List (List Nat) → Option (List Nat)
  | out, [] => some out
  | out, c :: cs => if out.length + c.length > limit then none else readLimited limit (out ++ c) cs

/-- **S3.** `read_limited` returns exactly the whole body if it fits into the limit, otherwise
`TooLarge`: never more than `limit` bytes are kept, never a truncated body. -/
theorem readLimited_spec (limit : Nat) :
    ∀ (cs : List (List Nat)) (out : List Nat), out.length ≤ limit →
      readLimited limit out cs = (if out.length + cs.flatten.length ≤ limit then some (out ++ cs.flatten) else none) := by
  intro cs
  induction cs with
  | nil => intro out h; simp [readLimited, h]
  | cons c cs ih =>
    intro out h
    simp only [readLimited, List.flatten_cons, List.length_append]
    by_cases hc : out.length + c.length > limit
    · simp only [hc, ite_true]
      split
      · exfalso; omega
      · rfl
    · simp only [hc, ite_false]
      rw [ih (out ++ c) (by simp; omega)]
      simp [List.append_assoc, Nat.add_assoc]

structure Origin where
  scheme : Nat
  host : Nat
  port : Nat
deriving DecidableEq

/-- `create_job`: the `Location` is accepted only with the base's scheme, host and port. -/
def acceptLocation (base job : Origin) : Bool :=
  !(job.scheme != base.scheme || job.host != base.host || job.port != base.port)

theorem location_same_origin (base job : Origin) (h : acceptLocation base job = true) : job = base := by
  cases base; cases job
  simp only [acceptLocation, Bool.not_eq_true', Bool.or_eq_false_iff, bne_eq_false_iff_eq] at h
  obtain ⟨⟨h1, h2⟩, h3⟩ := h
  subst h1 h2 h3; rfl

/-! ## 4. The scan loop: limits hold for every imported batch -/

inductive Resp where
  /-- `200`: an answer of `bytes` bytes with `n` physical pages; `room`: the shared budget had
  room for it. -/
  | page (bytes n : Nat) (room : Bool)
  | notReady
  | done
  | failed

inductive Out where
  | ok (pages answers bytes charged : Nat)
  | tooManyPages | jobTooLarge | memoryBudget | timeout | noPage | failed | noAnswer
deriving DecidableEq

structure Lim where
  maxPages : Nat
  maxJob : Nat

/-- The loop of `run_scan_budgeted` after `create_job` (`k` answers kept, `pc` pages, `tb`
bytes, `m` bytes charged to the memory budget, `nr` `503`s in a row). -/
def scanLoop (L : Lim) (flat : Bool) : Nat → Nat → Nat → Nat → Nat → List Resp → Out
  | _, _, _, _, _, [] => .noAnswer
  | k, pc, tb, m, nr, r :: rs =>
    match r with
    | .page b n room =>
      if pc + n > L.maxPages then .tooManyPages
      else if tb + b > L.maxJob then .jobTooLarge
      else if !room then .memoryBudget
      else if flat then .ok (k + 1) (pc + n) (tb + b) (m + 2 * b)
      else scanLoop L flat (k + 1) (pc + n) (tb + b) (m + 2 * b) 0 rs
    | .notReady => if nr + 1 > 600 then .timeout else scanLoop L flat k pc tb m (nr + 1) rs
    | .done => if k = 0 then .noPage else .ok k pc tb m
    | .failed => .failed

/-- **S4.** A batch that is handed on never has more pages than `max_pages`, never more bytes
than `max_job_bytes`, and exactly `MEMORY_FACTOR` (2) times its bytes are charged to the shared
budget; a flatbed job has exactly one answer; at least one answer. -/
theorem scan_ok_within_limits (L : Lim) (flat : Bool) :
    ∀ (rs : List Resp) (k pc tb m nr : Nat), pc ≤ L.maxPages → tb ≤ L.maxJob → m = 2 * tb → (flat → k = 0) →
      ∀ k' pc' tb' m', scanLoop L flat k pc tb m nr rs = .ok k' pc' tb' m' →
        pc' ≤ L.maxPages ∧ tb' ≤ L.maxJob ∧ m' = 2 * tb' ∧ 1 ≤ k' ∧ (flat → k' = 1) := by
  intro rs
  induction rs with
  | nil => intro k pc tb m nr _ _ _ _ k' pc' tb' m' h; simp [scanLoop] at h
  | cons r rs ih =>
    intro k pc tb m nr hp ht hm hf k' pc' tb' m' h
    cases r with
    | page b n room =>
      simp only [scanLoop] at h
      split at h; · simp at h
      split at h; · simp at h
      split at h; · simp at h
      split at h
      · rename_i h1 h2 h3 h4
        simp only [Out.ok.injEq] at h
        obtain ⟨rfl, rfl, rfl, rfl⟩ := h
        exact ⟨by omega, by omega, by omega, by omega, fun hfl => by have := hf hfl; omega⟩
      · rename_i h1 h2 h3 h4
        exact ih (k + 1) (pc + n) (tb + b) (m + 2 * b) 0 (by omega) (by omega) (by omega)
          (fun hfl => absurd hfl (by simpa using h4)) k' pc' tb' m' h
    | notReady =>
      simp only [scanLoop] at h
      split at h; · simp at h
      exact ih k pc tb m (nr + 1) hp ht hm hf k' pc' tb' m' h
    | done =>
      simp only [scanLoop] at h
      split at h; · simp at h
      rename_i hk
      simp only [Out.ok.injEq] at h
      obtain ⟨rfl, rfl, rfl, rfl⟩ := h
      exact ⟨hp, ht, hm, by omega, fun hfl => absurd (hf hfl) hk⟩
    | failed => simp [scanLoop] at h

/-- At most 600 `503` answers in a row: the 601st ends the job. -/
theorem not_ready_bounded (L : Lim) (flat : Bool) (k pc tb m : Nat) (rs : List Resp) :
    scanLoop L flat k pc tb m 0 (List.replicate 601 .notReady ++ rs) = .timeout := by
  have gen : ∀ j nr, nr + j = 600 →
      scanLoop L flat k pc tb m nr (List.replicate (j + 1) .notReady ++ rs) = .timeout := by
    intro j
    induction j with
    | zero =>
      intro nr h
      simp only [List.replicate_succ, List.replicate_zero, List.cons_append, List.nil_append, scanLoop]
      split
      · rfl
      · omega
    | succ j ih =>
      intro nr h
      simp only [List.replicate_succ, List.cons_append, scanLoop]
      split
      · omega
      · exact ih (nr + 1) (by omega)
  exact gen 600 0 rfl

/-! ## 5. The shared memory budget -/

/-- `MemoryBudget::take` + `Reservation::grow`. -/
def grow (max : Nat) (used : Nat) (res : List Nat) (i b : Nat) : Bool × Nat × List Nat :=
  if used + b ≤ max ∧ i < res.length then (true, used + b, res.modify i (· + b)) else (false, used, res)

/-- `Drop for Reservation`: `give_back`. -/
def release (used : Nat) (res : List Nat) (i : Nat) : Nat × List Nat :=
  (used - res.getD i 0, res.eraseIdx i)

inductive MOp where
  | grow (i b : Nat)
  | drop (i : Nat)
  | open_

def mstep (max : Nat) : Nat × List Nat → MOp → Nat × List Nat
  | (u, r), .grow i b => let x := grow max u r i b; (x.2.1, x.2.2)
  | (u, r), .drop i => release u r i
  | (u, r), .open_ => (u, r ++ [0])

theorem sum_modify_add (b : Nat) : ∀ (r : List Nat) (i : Nat), i < r.length → (r.modify i (· + b)).sum = r.sum + b := by
  intro r
  induction r with
  | nil => intro i h; simp at h
  | cons x r ih =>
    intro i h
    cases i with
    | zero => simp [List.modify]; omega
    | succ i =>
      have := ih i (by simp at h; omega)
      simp only [List.modify_succ_cons, List.sum_cons]; omega

theorem sum_eraseIdx : ∀ (r : List Nat) (i : Nat), (r.eraseIdx i).sum + r.getD i 0 = r.sum := by
  intro r
  induction r with
  | nil => intro i; simp
  | cons x r ih =>
    intro i
    cases i with
    | zero => simp; omega
    | succ i => have := ih i; simp only [List.eraseIdx_cons_succ, List.sum_cons, List.getD_cons_succ]; omega

/-- **S5.** Under any interleaving of jobs growing, starting and dropping their reservations, the
budget's counter equals the sum of what the running jobs hold, and it never exceeds the maximum
(no overflow, nothing evicted, nothing lost when a job ends). -/
theorem budget_invariant (max : Nat) :
    ∀ (ops : List MOp) (u : Nat) (r : List Nat), u = r.sum → u ≤ max →
      let s := ops.foldl (mstep max) (u, r)
      s.1 = s.2.sum ∧ s.1 ≤ max := by
  intro ops
  induction ops with
  | nil => intro u r h1 h2; exact ⟨h1, h2⟩
  | cons op ops ih =>
    intro u r h1 h2
    simp only [List.foldl_cons]
    cases op with
    | grow i b =>
      simp only [mstep, grow]
      split
      · rename_i hc
        dsimp only
        exact ih _ _ (by rw [sum_modify_add b r i hc.2]; omega) hc.1
      · exact ih _ _ h1 h2
    | drop i =>
      simp only [mstep, release]
      have := sum_eraseIdx r i
      exact ih _ _ (by omega) (by omega)
    | open_ =>
      simp only [mstep]
      exact ih _ _ (by simp [h1]) h2

/-! ## 6. Cancel versus hand-over -/

structure JobSt where
  running : Bool
  committed : Bool
  cancelReq : Bool

inductive JOp where
  | cancel | commit | finish

/-- One atomic step (under the `view` lock) and its answer. -/
def jstep (s : JobSt) : JOp → JobSt × Bool
  | .cancel => if s.running && !s.committed then ({ s with cancelReq := true }, true) else (s, false)
  | .commit => if s.cancelReq then (s, false) else ({ s with committed := true }, true)
  | .finish => ({ s with running := false }, true)

def jrun : JobSt → List JOp → List (JOp × Bool)
  | _, [] => []
  | s, o :: os => let x := jstep s o; (o, x.2) :: jrun x.1 os

theorem cancelReq_blocks_commit : ∀ (os : List JOp) (s : JobSt), s.cancelReq = true →
    ∀ e ∈ jrun s os, e.1 = .commit → e.2 = false := by
  intro os
  induction os with
  | nil => intro s _ e he; simp [jrun] at he
  | cons o os ih =>
    intro s hc e he
    simp only [jrun, List.mem_cons] at he
    rcases he with rfl | he
    · intro ho; cases o <;> simp_all [jstep]
    · refine ih _ ?_ e he
      cases o <;> simp only [jstep] <;> (try split) <;> simp_all

theorem committed_blocks_cancel : ∀ (os : List JOp) (s : JobSt), s.committed = true →
    ∀ e ∈ jrun s os, e.1 = .cancel → e.2 = false := by
  intro os
  induction os with
  | nil => intro s _ e he; simp [jrun] at he
  | cons o os ih =>
    intro s hc e he
    simp only [jrun, List.mem_cons] at he
    rcases he with rfl | he
    · intro ho; cases o <;> simp_all [jstep]
    · refine ih _ ?_ e he
      cases o <;> simp only [jstep] <;> (try split) <;> simp_all

/-- **S6.** In every interleaving of cancel requests and the job task: if a cancel was confirmed
(`true`, the UI says "cancelled"), no commit succeeded, i.e. the scan is never handed to the
consumer (for jobs that start neither committed nor cancelled). -/
theorem confirmed_cancel_never_imported :
    ∀ (os : List JOp) (s : JobSt), s.committed = false → s.cancelReq = false →
      ¬((∃ e ∈ jrun s os, e.1 = .cancel ∧ e.2 = true) ∧ (∃ e ∈ jrun s os, e.1 = .commit ∧ e.2 = true)) := by
  intro os
  induction os with
  | nil => intro s _ _; simp [jrun]
  | cons o os ih =>
    intro s h1 h2 ⟨⟨e1, he1, c1, t1⟩, ⟨e2, he2, c2, t2⟩⟩
    simp only [jrun, List.mem_cons] at he1 he2
    cases o with
    | cancel =>
      by_cases hok : (s.running && !s.committed) = true
      · -- confirmed now: every later commit fails, and this step is no commit
        have hst : (jstep s .cancel).1.cancelReq = true := by simp [jstep, hok]
        rcases he2 with rfl | he2
        · simp at c2
        · have := cancelReq_blocks_commit os _ hst e2 he2 c2; simp_all
      · have hs : jstep s .cancel = (s, false) := by simp [jstep, hok]
        rw [hs] at he1 he2
        rcases he1 with rfl | he1
        · simp at t1
        rcases he2 with rfl | he2
        · simp at c2
        exact ih s h1 h2 ⟨⟨e1, he1, c1, t1⟩, ⟨e2, he2, c2, t2⟩⟩
    | commit =>
      have hs : jstep s .commit = ({ s with committed := true }, true) := by simp [jstep, h2]
      rw [hs] at he1 he2
      rcases he1 with rfl | he1
      · simp at c1
      · have := committed_blocks_cancel os _ rfl e1 he1 c1; simp_all
    | finish =>
      rcases he1 with rfl | he1
      · simp at c1
      rcases he2 with rfl | he2
      · simp at c2
      exact ih _ (by simp [jstep, h1]) (by simp [jstep, h2]) ⟨⟨e1, he1, c1, t1⟩, ⟨e2, he2, c2, t2⟩⟩

/-! ## 7. Scan settings -/

/-- `ScanSettings::resolve`, resolution part: `none` = `Unsupported`. -/
def resolveRes (caps : List Nat) : Option Nat → Option Nat
  | some r => if caps = [] ∨ r ∈ caps then some r else none
  | none =>
    if caps = [] ∨ 300 ∈ caps then some 300
    else some (((caps.reverse.find? (· < 300)).orElse fun _ => caps.head?).getD 300)

/-- **S7.** The resolution sent to the scanner is one the device announced (when it announced
any); a requested one is either honoured exactly or refused; without a request 300 dpi is used if
possible. The scan area is at most A4 and never zero. -/
theorem resolve_supported (caps : List Nat) (req : Option Nat) (r : Nat) (h : resolveRes caps req = some r) :
    (caps ≠ [] → r ∈ caps) ∧ (∀ q, req = some q → r = q) ∧ (req = none → (caps = [] ∨ 300 ∈ caps) → r = 300) := by
  cases req with
  | some q =>
    simp only [resolveRes] at h
    split at h
    · rename_i hc
      simp at h; subst h
      refine ⟨fun hne => by rcases hc with hc | hc; exact absurd hc hne; exact hc, by simp, by simp⟩
    · simp at h
  | none =>
    simp only [resolveRes] at h
    split at h
    · rename_i hc
      simp at h; subst h
      refine ⟨fun hne => by rcases hc with hc | hc; exact absurd hc hne; exact hc, by simp, fun _ _ => rfl⟩
    · rename_i hc
      refine ⟨fun hne => ?_, by simp, fun _ h2 => absurd h2 hc⟩
      simp only [Option.some.injEq] at h
      cases hf : caps.reverse.find? (· < 300) with
      | some x =>
        simp [hf] at h; subst h
        exact List.mem_reverse.mp (List.mem_of_find?_eq_some hf)
      | none =>
        cases caps with
        | nil => exact absurd rfl hne
        | cons c cs => rw [hf] at h; simp at h; subst h; simp

theorem area_bounds (maxW : Nat) : 1 ≤ max (min maxW 2480) 1 ∧ max (min maxW 2480) 1 ≤ 2480 := by omega

/-! ## 8. Device tokens: uniform characters -/

/-- **S8.** `generate` keeps a random byte only below 252 = 7 · 36 and takes it modulo 36: every
one of the 36 characters comes from exactly 7 byte values (no modulo bias). -/
theorem token_uniform : ∀ r < 36, ((List.range 252).filter (fun b => b % 36 = r)).length = 7 := by
  decide

/-! ## 9. SMTP session: no message without TLS (when required) and a checked device -/

structure Sess where
  helo : Bool
  tls : Bool
  authed : Bool
  device : Bool
  mailFrom : Bool
  rcpt : Nat

inductive Cmd where
  | ehlo
  /-- STARTTLS with a configured certificate and a successful handshake. -/
  | starttls
  /-- AUTH: `found` = token known and device IP allowed. -/
  | auth (found : Bool)
  /-- MAIL FROM: `sizeOk` = declared SIZE within the limit. -/
  | mail (sizeOk : Bool)
  /-- RCPT TO: `found` = token in the address known and IP allowed; `same` = same device as
  already identified. -/
  | rcpt (found same : Bool)
  /-- DATA: `recheck` = the token's device is still active, the same, and the IP allowed. -/
  | data (recheck : Bool)
  | rset

/-- One command of `command`; the Boolean is `true` when `receive` (delivery) runs. -/
def cstep (reqTls : Bool) (s : Sess) : Cmd → Sess × Bool
  | .ehlo => ({ s with helo := true, mailFrom := false, rcpt := 0 }, false)
  | .starttls => if s.tls then (s, false) else (⟨false, true, false, false, false, 0⟩, false)
  | .auth found =>
    if !s.helo || s.authed || (reqTls && !s.tls) || s.mailFrom then (s, false)
    else if found then ({ s with authed := true, device := true }, false) else (s, false)
  | .mail sizeOk =>
    if !s.helo || (reqTls && !s.tls) || s.mailFrom || !sizeOk then (s, false)
    else ({ s with mailFrom := true, rcpt := 0, device := s.authed && s.device }, false)
  | .rcpt found same =>
    if !s.mailFrom || s.rcpt ≥ 20 then (s, false)
    else if s.authed then ({ s with rcpt := s.rcpt + 1 }, false)
    else if found && (!s.device || same) then ({ s with device := true, rcpt := s.rcpt + 1 }, false)
    else (s, false)
  | .data recheck =>
    if !s.mailFrom || s.rcpt = 0 || !s.device then (s, false)
    else if recheck then ({ s with mailFrom := false, rcpt := 0, device := s.authed && s.device }, true)
    else ({ s with mailFrom := false, rcpt := 0, device := false, authed := false }, false)
  | .rset => ({ s with mailFrom := false, rcpt := 0, device := s.authed && s.device }, false)

def Inv (reqTls : Bool) (s : Sess) : Prop :=
  (s.mailFrom = true → s.helo = true ∧ (reqTls = false ∨ s.tls = true)) ∧ (s.rcpt > 0 → s.mailFrom = true) ∧
    (s.authed = true → s.device = true)

def crun (reqTls : Bool) : Sess → List Cmd → List (Sess × Cmd × Bool)
  | _, [] => []
  | s, c :: cs => let x := cstep reqTls s c; (s, c, x.2) :: crun reqTls x.1 cs

theorem cstep_inv (reqTls : Bool) (s : Sess) (c : Cmd) (h : Inv reqTls s) : Inv reqTls (cstep reqTls s c).1 := by
  obtain ⟨helo, tls, authed, device, mailFrom, rcpt⟩ := s
  simp only [Inv] at h ⊢
  cases c <;> simp only [cstep] <;> repeat' split
  all_goals simp_all
  all_goals (cases reqTls <;> simp_all)

/-- **S9.** In every SMTP session (any order of commands, any lookup results): a message is
delivered only after EHLO, inside a MAIL transaction that started under TLS when TLS is
required, with at least one accepted recipient, an identified device, and a successful re-check of
the device's token at DATA time. -/
theorem delivery_guarded (reqTls : Bool) :
    ∀ (cs : List Cmd) (s : Sess), Inv reqTls s → ∀ e ∈ crun reqTls s cs, e.2.2 = true →
      e.1.helo = true ∧ (reqTls = false ∨ e.1.tls = true) ∧ e.1.rcpt > 0 ∧ e.1.device = true ∧
        e.2.1 = .data true := by
  intro cs
  induction cs with
  | nil => intro s _ e he; simp [crun] at he
  | cons c cs ih =>
    intro s hs e he hd
    simp only [crun, List.mem_cons] at he
    rcases he with rfl | he
    · obtain ⟨helo, tls, authed, device, mailFrom, rcpt⟩ := s
      simp only [Inv] at hs
      cases c with
      | data recheck =>
        cases mailFrom <;> cases device <;> cases recheck <;> simp only [cstep] at hd ⊢ <;>
          (repeat' split at hd) <;> simp_all <;> omega
      | _ => simp only [cstep] at hd; (repeat' split at hd) <;> simp_all
    · exact ih _ (cstep_inv reqTls s c hs) e he hd

/-- `Conn::line`: a line is kept only while it fits into `max + 2` bytes (with CRLF); a longer
line is consumed to its end and reported as too long. `none` = `TooLong`. -/
def lineRead (max : Nat) : List Nat → List (List Nat) → Option (List Nat)
  | out, [] => some out
  | out, c :: cs => if out.length + c.length > max + 2 then none else lineRead max (out ++ c) cs

/-- **S10.** A command line held in memory is never longer than `MAX_LINE + 2` bytes. -/
theorem line_bounded (max : Nat) :
    ∀ (cs : List (List Nat)) (out l : List Nat), out.length ≤ max + 2 → lineRead max out cs = some l → l.length ≤ max + 2 := by
  intro cs
  induction cs with
  | nil => intro out l h1 h2; simp [lineRead] at h2; subst h2; exact h1
  | cons c cs ih =>
    intro out l h1 h2
    simp only [lineRead] at h2
    split at h2
    · simp at h2
    · exact ih (out ++ c) l (by simp; omega) h2

end PaperRustProof.Scan

#print axioms PaperRustProof.Scan.parse_bounds
#print axioms PaperRustProof.Scan.parse_top
#print axioms PaperRustProof.Scan.Finding.suffix_takes_other_job
#print axioms PaperRustProof.Scan.findJob_new_sound
#print axioms PaperRustProof.Scan.readLimited_spec
#print axioms PaperRustProof.Scan.location_same_origin
#print axioms PaperRustProof.Scan.scan_ok_within_limits
#print axioms PaperRustProof.Scan.not_ready_bounded
#print axioms PaperRustProof.Scan.budget_invariant
#print axioms PaperRustProof.Scan.confirmed_cancel_never_imported
#print axioms PaperRustProof.Scan.resolve_supported
#print axioms PaperRustProof.Scan.area_bounds
#print axioms PaperRustProof.Scan.token_uniform
#print axioms PaperRustProof.Scan.delivery_guarded
#print axioms PaperRustProof.Scan.line_bounded
