/-
  pl-system: logs, task API gates, worker verdict.

  Rust modelled (crates/pl-system/src):
  * `logs.rs`        : `ALLOWED_LOG_FILES`, `log_file`, the limit handling of `read_log`,
                       `line_ends`, `read_tail` (block loop and the cut of the first line),
                       the final `drain` of `read_log`
  * `py.rs`          : `text_lines` (universal newlines), the result shape of `int`
  * `tasks/query.rs` : `base_condition` (owner part), `ordering` / `apply_ordering`
  * `tasks/mod.rs`   : `acknowledge` (count check, update), `hide_document_data`
  * `tasks/body.rs`  : `acknowledge_finish`
  * `tasks/run.rs`   : `run` (gates), `runnable`
  * `status.rs`      : `worker_verdict`

  Modelling assumptions:
  * A log file is a list of bytes of three kinds: `\n`, `\r`, anything else. `rstrip()` of each
    line and UTF-8 decoding are not modelled (they act on single lines; `read_tail` cuts after an
    ASCII line end, so the kept part starts at a character boundary).
  * The file does not change while `read_tail` reads it (the code fixes the end position first).
  * `py::int` is given by its result: not an integer, or an integer (`i128` overflow counts as
    "not an integer", as in the code).
  * The task table is a list of rows with unique ids (primary key); SQL `WHERE` is `List.filter`,
    `id IN (list)` is membership. The v9 / `task_id` query filters only narrow the base condition
    and are one opaque predicate `extra`.
  * `strip_prefix('-').unwrap_or(t)` is one opaque function used by the check and by the use.
  * Not modelled: the SQL text itself, serialisation, status probes, PEP 440 parsing, the
    application configuration API.
-/

namespace PaperRustProof.System

/-! ## 1. Which file a log key can reach -/

inductive LogFile where
  | paperrust | paperless | mail | celery
deriving DecidableEq

/-- `ALLOWED_LOG_FILES`. -/
def allowed : List (String × LogFile) :=
  [("paperrust", .paperrust), ("paperless", .paperless), ("mail", .mail), ("celery", .celery)]

/-- `log_file`: the file (always `dir.join(<fixed name>)`) a key leads to. `isFile` = `Path::is_file`. -/
def logFile (isFile : LogFile → Bool) (key : String) : Option LogFile :=
  match (allowed.find? (fun p => p.1 == key)).map (·.2) with
  | none => none
  | some f => if key == "paperless" && !isFile f then some .paperrust else some f

/-- **S1.** A log request reaches a file only for one of the four fixed keys; the path is built from
the table entry, never from the key (the result type has no room for it). Any other key, for
example one with `/` or `..`, is "not found". -/
theorem log_key_whitelist (isFile : LogFile → Bool) (key : String) :
    logFile isFile key ≠ none ↔ key ∈ ["paperrust", "paperless", "mail", "celery"] := by
  unfold logFile allowed
  by_cases h1 : key = "paperrust"
  · subst h1; simp [List.find?]
  · by_cases h2 : key = "paperless"
    · subst h2
      cases h : isFile .paperless <;> simp [List.find?, h]
    · by_cases h3 : key = "mail"
      · subst h3; simp [List.find?]
      · by_cases h4 : key = "celery"
        · subst h4; simp [List.find?]
        · have e1 : ("paperrust" == key) = false := by simpa using fun h => h1 h.symm
          have e2 : ("paperless" == key) = false := by simpa using fun h => h2 h.symm
          have e3 : ("mail" == key) = false := by simpa using fun h => h3 h.symm
          have e4 : ("celery" == key) = false := by simpa using fun h => h4 h.symm
          simp [List.find?, e1, e2, e3, e4, h1, h2, h3, h4]

/-- The fallback of the upstream key only ever leads to PaperRust's own log. -/
theorem log_fallback (isFile : LogFile → Bool) (f : LogFile) (h : logFile isFile "paperless" = some f) :
    f = .paperless ∨ f = .paperrust := by
  unfold logFile allowed at h
  cases hf : isFile .paperless <;> simp [List.find?, hf] at h <;> simp [← h]

/-! ## 2. The `limit` parameter -/

/-- `isize::MAX` on a 64-bit target. -/
def isizeMax : Int := 9223372036854775807

inductive Limit where
  | all
  | last (n : Nat)
  | invalid
  | overflow
deriving DecidableEq

/-- `read_log`: `None` = no parameter, `some none` = `py::int` refused it. -/
def parseLimit : Option (Option Int) → Limit
  | none => .all
  | some none => .invalid
  | some (some n) => if n ≥ 1 then (if n > isizeMax then .overflow else .last n.toNat) else .invalid

/-- **S2.** A limit is used exactly for an integer from 1 to `isize::MAX`, and the `as usize` cast
keeps its value; 0, negative numbers and text are a validation error, never "all lines". -/
theorem limit_exact (p : Option (Option Int)) (k : Nat) :
    parseLimit p = .last k ↔ ∃ n : Int, p = some (some n) ∧ 1 ≤ n ∧ n ≤ isizeMax ∧ (k : Int) = n := by
  constructor
  · intro h
    match p, h with
    | some (some n), h =>
      unfold parseLimit at h
      by_cases h1 : n ≥ 1
      · by_cases h2 : n > isizeMax
        · simp [h1, h2] at h
        · simp only [h1, h2, ite_true, ite_false, Limit.last.injEq] at h
          exact ⟨n, rfl, h1, by omega, by omega⟩
      · simp [h1] at h
  · rintro ⟨n, rfl, h1, h2, h3⟩
    unfold parseLimit
    have : ¬ n > isizeMax := by omega
    simp only [ge_iff_le, h1, this, ite_true, ite_false, Limit.last.injEq]
    omega

/-! ## 3. Lines of a file and its tail -/

inductive B where
  | lf
  | cr
  | other (c : Nat)
deriving DecidableEq

/-- `py::text_lines` (without `rstrip`): `cur` = the line being collected, `pc` = the previous byte
was a `\r` (a `\n` right after it belongs to the same line end). -/
def go : List B → List B → Bool → List (List B)
  | [], cur, _ => if cur = [] then [] else [cur]
  | .lf :: rest, cur, pc => if pc then go rest [] false else cur :: go rest [] false
  | .cr :: rest, cur, _ => cur :: go rest [] true
  | .other c :: rest, cur, _ => go rest (cur ++ [.other c]) false

def lines (bs : List B) : List (List B) := go bs [] false

def isLf : Option B → Bool
  | some .lf => true
  | _ => false

/-- `block.get(i + 1).copied().or(next)`: the byte after position `i`. -/
def after (rest : List B) (next : Option B) : Option B :=
  match rest with
  | [] => next
  | x :: _ => some x

/-- `line_ends(block, next)`. -/
def lineEnds : List B → Option B → Nat
  | [], _ => 0
  | b :: rest, next =>
    (if b = .lf ∨ (b = .cr ∧ isLf (after rest next) = false) then 1 else 0) + lineEnds rest next

/-- **S3.** Counting line ends block by block, each block with the first byte of the block after
it, gives the count of the whole: a `\r\n` split by a block border is one line end, not two. -/
theorem line_ends_blocks (a b : List B) :
    lineEnds (a ++ b) none = lineEnds a b.head? + lineEnds b none := by
  induction a with
  | nil => simp [lineEnds]
  | cons x a ih =>
    have hafter : after (a ++ b) none = after a b.head? := by
      cases a with
      | nil => cases b <;> rfl
      | cons y a => rfl
    simp only [List.cons_append, lineEnds, hafter, ih]
    omega

/-- The block loop of `read_tail`: `pos` = start of the part read so far, `ends` = line ends seen.
Returns the final `pos`. `fuel` only bounds the recursion. -/
def tailLoop (blk wanted : Nat) (file : List B) : Nat → Nat → Nat → Nat
  | 0, pos, _ => pos
  | fuel + 1, pos, ends =>
    if pos > 0 ∧ ends < wanted then
      let take := min blk pos
      let pos' := pos - take
      let block := (file.drop pos').take take
      let next := (file.drop pos).head?
      tailLoop blk wanted file fuel pos' (ends + lineEnds block next)
    else pos

theorem tailLoop_spec (blk wanted : Nat) (file : List B) (hblk : 1 ≤ blk) :
    ∀ fuel pos ends, pos ≤ fuel → pos ≤ file.length → ends = lineEnds (file.drop pos) none →
      tailLoop blk wanted file fuel pos ends = 0 ∨
        wanted ≤ lineEnds (file.drop (tailLoop blk wanted file fuel pos ends)) none := by
  intro fuel
  induction fuel with
  | zero =>
    intro pos ends h _ _
    left
    simp only [tailLoop]
    omega
  | succ fuel ih =>
    intro pos ends hf hlen hends
    unfold tailLoop
    by_cases hc : pos > 0 ∧ ends < wanted
    · simp only [hc, and_self, ite_true]
      apply ih
      · omega
      · omega
      · have hsplit : file.drop (pos - min blk pos)
            = (file.drop (pos - min blk pos)).take (min blk pos) ++ file.drop pos := by
          have h1 := (List.take_append_drop (min blk pos) (file.drop (pos - min blk pos))).symm
          rw [List.drop_drop] at h1
          have h2 : pos - min blk pos + min blk pos = pos := by omega
          rw [h2] at h1
          exact h1
        have e := line_ends_blocks ((file.drop (pos - min blk pos)).take (min blk pos)) (file.drop pos)
        rw [← hsplit] at e
        rw [e, ← hends]
        omega
    · simp only [hc, ite_false]
      by_cases hp : pos > 0
      · right
        have : ¬ ends < wanted := fun h => hc ⟨hp, h⟩
        omega
      · left; omega

/-- The cut of `read_tail` when the start of the file was not reached: drop the first, possibly
partial, line together with its line end. -/
def cutTail : List B → List B
  | [] => []
  | .lf :: r => r
  | .cr :: r => match r with
    | .lf :: r' => r'
    | _ => r
  | .other _ :: r => cutTail r

/-- `read_tail(path, n)`. -/
def readTail (blk n : Nat) (file : List B) : List B :=
  let p := tailLoop blk (n + 1) file (file.length + 1) file.length 0
  if p > 0 then cutTail (file.drop p) else file.drop p

/-- Python `deque(maxlen=n)` / the `drain` of `read_log`. -/
def lastN (n : Nat) (l : List α) : List α := l.drop (l.length - n)

/-- `read_log` with a limit. -/
def readLogLimited (blk n : Nat) (file : List B) : List (List B) := lastN n (lines (readTail blk n file))

theorem go_append (xs ys : List B) :
    ∀ cur pc, ∃ pre cur' pc', go (xs ++ ys) cur pc = pre ++ go ys cur' pc' := by
  induction xs with
  | nil => intro cur pc; exact ⟨[], cur, pc, rfl⟩
  | cons x xs ih =>
    intro cur pc
    cases x with
    | lf =>
      cases pc with
      | true =>
        obtain ⟨pre, c, p, h⟩ := ih [] false
        exact ⟨pre, c, p, by simp [go, h]⟩
      | false =>
        obtain ⟨pre, c, p, h⟩ := ih [] false
        exact ⟨cur :: pre, c, p, by simp [go, h]⟩
    | cr =>
      obtain ⟨pre, c, p, h⟩ := ih [] true
      exact ⟨cur :: pre, c, p, by simp [go, h]⟩
    | other k =>
      obtain ⟨pre, c, p, h⟩ := ih (cur ++ [.other k]) false
      exact ⟨pre, c, p, by simp [go, h]⟩

theorem go_pc_irrelevant (r cur : List B) (h : isLf r.head? = false) : go r cur true = go r cur false := by
  cases r with
  | nil => simp [go]
  | cons b r =>
    cases b with
    | lf => simp [isLf] at h
    | cr => simp [go]
    | other k => simp [go]

theorem go_cut (t : List B) : ∀ cur pc, ∃ pre, go t cur pc = pre ++ go (cutTail t) [] false := by
  induction t with
  | nil => intro cur pc; exact ⟨go [] cur pc, by simp [cutTail, go]⟩
  | cons b t ih =>
    intro cur pc
    cases b with
    | lf =>
      cases pc with
      | true => exact ⟨[], by simp [go, cutTail]⟩
      | false => exact ⟨[cur], by simp [go, cutTail]⟩
    | cr =>
      cases t with
      | nil => exact ⟨[cur], by simp [go, cutTail]⟩
      | cons b2 t2 =>
        cases b2 with
        | lf => exact ⟨[cur], by simp [go, cutTail]⟩
        | cr => exact ⟨[cur], by simp [go, cutTail]⟩
        | other k => exact ⟨[cur], by simp [go, cutTail]⟩
    | other k =>
      obtain ⟨pre, h⟩ := ih (cur ++ [.other k]) false
      exact ⟨pre, by simp [go, cutTail, h]⟩

theorem lines_ge_ends (r : List B) :
    ∀ cur pc, lineEnds r none ≤ (go r cur pc).length + (if pc && isLf r.head? then 1 else 0) := by
  induction r with
  | nil => intro cur pc; simp [lineEnds]
  | cons b r ih =>
    intro cur pc
    cases b with
    | lf =>
      have h := ih [] false
      cases pc <;> simp [go, lineEnds, isLf, after] at h ⊢ <;> omega
    | cr =>
      have h := ih [] true
      cases r with
      | nil => simp [go, lineEnds, isLf, after]
      | cons b2 r2 =>
        cases b2 <;> simp [go, lineEnds, isLf, after] at h ⊢ <;> omega
    | other k =>
      have h := ih (cur ++ [.other k]) false
      simp [go, lineEnds, isLf, after] at h ⊢
      omega

theorem cut_ends (t : List B) : lineEnds t none ≤ lineEnds (cutTail t) none + 1 := by
  induction t with
  | nil => simp [lineEnds]
  | cons b t ih =>
    cases b with
    | lf => simp [lineEnds, cutTail]; omega
    | cr =>
      cases t with
      | nil => simp [lineEnds, cutTail, isLf, after]
      | cons b2 t2 =>
        cases b2 <;> simp [lineEnds, cutTail, isLf, after] <;> omega
    | other k => simp [lineEnds, cutTail]; exact ih

theorem lastN_append (n : Nat) (pre s : List α) (h : n ≤ s.length) : lastN n (pre ++ s) = lastN n s := by
  unfold lastN
  rw [List.drop_append, List.length_append]
  have h1 : pre.drop (pre.length + s.length - n) = [] := List.drop_eq_nil_of_le (by omega)
  have h2 : pre.length + s.length - n - pre.length = s.length - n := by omega
  rw [h1, h2, List.nil_append]

/-- **S4 (main).** Reading a log with `?limit=n` through the tail reader returns exactly the last
`n` lines the whole file has: for every file content (any mix of `\n`, `\r\n` and lone `\r`, with
or without a final line end), every `n` and every block size of at least one byte. In particular
a block border inside a `\r\n`, and a cut that lands between `\r` and `\n`, lose or invent no line. -/
theorem tail_equals_full_read (blk n : Nat) (file : List B) (hblk : 1 ≤ blk) :
    readLogLimited blk n file = lastN n (lines file) := by
  unfold readLogLimited readTail
  have hspec := tailLoop_spec blk (n + 1) file hblk (file.length + 1) file.length 0
    (by omega) (by omega) (by simp [lineEnds])
  generalize tailLoop blk (n + 1) file (file.length + 1) file.length 0 = p at hspec
  by_cases hp : p > 0
  · simp only [hp, ite_true]
    have hends : n + 1 ≤ lineEnds (file.drop p) none := by
      cases hspec with
      | inl h => omega
      | inr h => exact h
    have hfile : file = file.take p ++ file.drop p := (List.take_append_drop p file).symm
    obtain ⟨pre1, cur, pc, h1⟩ := go_append (file.take p) (file.drop p) [] false
    obtain ⟨pre2, h2⟩ := go_cut (file.drop p) cur pc
    have hlines : lines file = (pre1 ++ pre2) ++ lines (cutTail (file.drop p)) := by
      unfold lines
      rw [List.append_assoc, ← h2, ← h1, ← hfile]
    have hlen : n ≤ (lines (cutTail (file.drop p))).length := by
      have a := lines_ge_ends (cutTail (file.drop p)) [] false
      have b := cut_ends (file.drop p)
      simp at a
      unfold lines
      omega
    rw [hlines, lastN_append n _ _ hlen]
  · have : p = 0 := by omega
    subst this
    simp

/-- **S5.** The answer never has more lines than the limit. -/
theorem limited_length (blk n : Nat) (file : List B) : (readLogLimited blk n file).length ≤ n := by
  unfold readLogLimited lastN
  rw [List.length_drop]
  omega

/-! ## 4. Tasks: who sees and acknowledges what -/

structure User where
  id : Nat
  isStaff : Bool
  isSuperuser : Bool

structure Task where
  id : Nat
  owner : Option Nat
  acknowledged : Bool
deriving DecidableEq

/-- `base_condition`: the owner part, and `extra` for the query filters that only narrow it. -/
def base (u : User) (extra : Task → Bool) (t : Task) : Bool :=
  (u.isStaff || t.owner == some u.id || t.owner == none) && extra t

inductive Ack where
  | all
  | tasks (ids : List Nat)

/-- `acknowledge_finish`: `tasks` = not given / field error / id list, `all` = field error or value,
`dbErr` = the count check failed. `none` = 400. -/
def ackFinish (tasks : Option (Option (List Nat))) (all : Option Bool) (dbErr : Bool) : Option Ack :=
  let fieldErr := (match tasks with | some none => true | some (some _) => dbErr | none => false) || all.isNone
  if fieldErr then none
  else match all.getD false, tasks with
    | true, some (some _) => none
    | false, none => none
    | true, _ => some .all
    | false, some (some ids) => some (.tasks ids)
    | false, some none => none

/-- `acknowledge`: `none` = 400 (nothing written), `some rows` = the table after the update. -/
def acknowledge (u : User) (extra : Task → Bool) (rows : List Task)
    (tasks : Option (Option (List Nat))) (all : Option Bool) : Option (List Task) :=
  let dbErr := match tasks with
    | some (some ids) => (rows.filter (fun t => base u extra t && ids.contains t.id)).length != ids.length
    | _ => false
  match ackFinish tasks all dbErr with
  | none => none
  | some .all =>
    some (rows.map (fun t => if base u extra t && !t.acknowledged then { t with acknowledged := true } else t))
  | some (.tasks ids) =>
    some (rows.map (fun t => if base u extra t && ids.contains t.id then { t with acknowledged := true } else t))

theorem filter_or_length (p q : α → Bool) (l : List α) :
    (l.filter (fun x => p x || q x)).length ≤ (l.filter p).length + (l.filter q).length := by
  induction l with
  | nil => simp
  | cons x l ih =>
    cases hp : p x <;> cases hq : q x <;> simp [List.filter, hp, hq] <;> omega

theorem unique_id_count (rows : List Task) (p : Task → Bool) (i : Nat) (hn : (rows.map (·.id)).Nodup) :
    (rows.filter (fun t => p t && decide (t.id = i))).length ≤ 1 := by
  induction rows with
  | nil => simp
  | cons t rows ih =>
    rw [List.map_cons, List.nodup_cons] at hn
    by_cases h : (p t && decide (t.id = i)) = true
    · have hnone : rows.filter (fun t => p t && decide (t.id = i)) = [] := by
        rw [List.filter_eq_nil_iff]
        intro s hs hps
        simp only [Bool.and_eq_true, decide_eq_true_eq] at h hps
        exact hn.1 (List.mem_map.mpr ⟨s, hs, by omega⟩)
      simp [List.filter, h, hnone]
    · have h' : (p t && decide (t.id = i)) = false := by simpa using h
      simp only [List.filter, h']
      exact ih hn.2

theorem count_all_visible (rows : List Task) (p : Task → Bool) (hn : (rows.map (·.id)).Nodup) :
    ∀ ids : List Nat, (rows.filter (fun t => p t && ids.contains t.id)).length ≤ ids.length ∧
      ((rows.filter (fun t => p t && ids.contains t.id)).length = ids.length →
        ∀ i ∈ ids, ∃ t ∈ rows, t.id = i ∧ p t = true) := by
  intro ids
  induction ids with
  | nil => simp
  | cons i ids ih =>
    have hfun : (fun t : Task => p t && (i :: ids).contains t.id)
        = (fun t => (p t && decide (t.id = i)) || (p t && ids.contains t.id)) := by
      funext t
      cases p t <;> simp
    rw [hfun]
    have h1 := filter_or_length (fun t => p t && decide (t.id = i)) (fun t => p t && ids.contains t.id) rows
    have h2 := unique_id_count rows p i hn
    refine ⟨by simp only [List.length_cons]; omega, ?_⟩
    intro heq j hj
    simp only [List.length_cons] at heq
    have hrest : (rows.filter (fun t => p t && ids.contains t.id)).length = ids.length := by omega
    have hone : (rows.filter (fun t => p t && decide (t.id = i))).length = 1 := by omega
    rcases List.mem_cons.mp hj with rfl | hj'
    · cases hf : rows.filter (fun t => p t && decide (t.id = j)) with
      | nil => simp [hf] at hone
      | cons t _ =>
        have hm : t ∈ rows.filter (fun t => p t && decide (t.id = j)) := by rw [hf]; exact List.mem_cons_self
        rw [List.mem_filter] at hm
        simp only [Bool.and_eq_true, decide_eq_true_eq] at hm
        exact ⟨t, hm.1, hm.2.2, hm.2.1⟩
    · exact ih.2 hrest j hj'

/-- **S6.** Acknowledging: (a) every task whose flag changes lies inside the caller's base
condition (a user who is not staff: own tasks and tasks without owner, and only within the
request's query filters); (b) with an id list, the request goes through only if **every** id names
a task inside that condition (otherwise 400 and nothing is written), for ids given once or twice
alike; (c) rows keep their id and owner. -/
theorem acknowledge_spec (u : User) (extra : Task → Bool) (rows rows' : List Task)
    (tasks : Option (Option (List Nat))) (all : Option Bool)
    (hn : (rows.map (·.id)).Nodup) (h : acknowledge u extra rows tasks all = some rows') :
    rows'.length = rows.length ∧
    (∀ k (hk : k < rows.length) (hk' : k < rows'.length),
      rows'[k].id = rows[k].id ∧ rows'[k].owner = rows[k].owner ∧
        (rows'[k] ≠ rows[k] → base u extra rows[k] = true)) ∧
    (∀ ids, tasks = some (some ids) → ∀ i ∈ ids, ∃ t ∈ rows, t.id = i ∧ base u extra t = true) := by
  unfold acknowledge at h
  generalize hdb : (match tasks with
    | some (some ids) => (rows.filter (fun t => base u extra t && ids.contains t.id)).length != ids.length
    | _ => false) = dbErr at h
  cases hfin : ackFinish tasks all dbErr with
  | none => simp [hfin] at h
  | some target =>
    have hids : ∀ ids, tasks = some (some ids) → ∀ i ∈ ids, ∃ t ∈ rows, t.id = i ∧ base u extra t = true := by
      intro ids ht
      subst ht
      simp only at hdb
      cases hd : dbErr with
      | true => simp [ackFinish, hd] at hfin
      | false =>
        rw [hd] at hdb
        have heq : (rows.filter (fun t => base u extra t && ids.contains t.id)).length = ids.length := by
          simpa using hdb
        exact (count_all_visible rows (base u extra) hn ids).2 heq
    cases target with
    | all =>
      simp only [hfin, Option.some.injEq] at h
      subst h
      refine ⟨by simp, ?_, hids⟩
      intro k hk hk'
      simp only [List.getElem_map]
      split
      · rename_i hc
        simp only [Bool.and_eq_true] at hc
        exact ⟨rfl, rfl, fun _ => hc.1⟩
      · exact ⟨rfl, rfl, fun h => absurd rfl h⟩
    | tasks ids =>
      simp only [hfin, Option.some.injEq] at h
      subst h
      refine ⟨by simp, ?_, hids⟩
      intro k hk hk'
      simp only [List.getElem_map]
      split
      · rename_i hc
        simp only [Bool.and_eq_true] at hc
        exact ⟨rfl, rfl, fun _ => hc.1⟩
      · exact ⟨rfl, rfl, fun h => absurd rfl h⟩

/-- **S7.** `acknowledge_finish`: exactly one of "all" and "an id list" is acted on, never both,
never neither, and never with a field error. -/
theorem ack_finish_spec (tasks : Option (Option (List Nat))) (all : Option Bool) (dbErr : Bool) :
    (ackFinish tasks all dbErr = some .all ↔ tasks = none ∧ all = some true) ∧
    (∀ ids, ackFinish tasks all dbErr = some (.tasks ids) ↔
      tasks = some (some ids) ∧ dbErr = false ∧ all = some false) := by
  constructor
  · rcases tasks with _ | _ | ids <;> rcases all with _ | _ | _ <;> cases dbErr <;> simp [ackFinish]
  · intro ids
    rcases tasks with _ | _ | ids' <;> rcases all with _ | _ | _ <;> cases dbErr <;> simp [ackFinish]

/-- `hide_document_data`: `docs d` = `none` (document gone), `some viewable`. -/
def hideDocumentData (taskOwner : Option Nat) (userId : Nat) (refs : List Nat) (docs : Nat → Option Bool) : Bool :=
  refs.any (fun d => match docs d with
    | some viewable => !viewable
    | none => taskOwner != some userId)

/-- **S8.** A caller who is not staff gets the document data of a task (file name, document id,
result) only if every document the task points at is one they may view now, or is gone and the
task is their own. One document they may not view hides the data of the whole task. -/
theorem document_data_shown_iff (taskOwner : Option Nat) (userId : Nat) (refs : List Nat) (docs : Nat → Option Bool) :
    hideDocumentData taskOwner userId refs docs = false ↔
      ∀ d ∈ refs, docs d = some true ∨ (docs d = none ∧ taskOwner = some userId) := by
  unfold hideDocumentData
  rw [Bool.eq_false_iff, Ne, List.any_eq_true]
  constructor
  · intro h d hd
    cases hdoc : docs d with
    | none =>
      right
      refine ⟨rfl, ?_⟩
      apply Classical.byContradiction
      intro hne
      exact h ⟨d, hd, by simp [hdoc, hne]⟩
    | some v =>
      cases v with
      | true => left; rfl
      | false => exact absurd ⟨d, hd, by simp [hdoc]⟩ h
  · rintro h ⟨d, hd, hx⟩
    rcases h d hd with h1 | ⟨h1, h2⟩
    · simp [h1] at hx
    · simp [h1, h2] at hx

/-! ## 5. Running a task by hand, ordering, worker verdict -/

inductive RunResult where
  | forbidden
  | invalid
  | queued (name : String)
deriving DecidableEq

/-- `runnable`. -/
def runnable (taskType : String) : Option String :=
  if taskType = "train_classifier" then some "documents.tasks.train_classifier"
  else if taskType = "sanity_check" then some "documents.tasks.sanity_check"
  else if taskType = "llm_index" then some "documents.tasks.llmindex_index"
  else none

/-- `run`: `modelPerm` = `require_model_perms(PAPERLESS_TASK)` passes. -/
def run (modelPerm superuser : Bool) (taskType : String) : RunResult :=
  if !modelPerm then .forbidden
  else if !superuser then .forbidden
  else match runnable taskType with
    | none => .invalid
    | some n => .queued n

/-- **S9.** A task is queued by hand only by a superuser who also holds the model permission, and
only one of the three fixed task names; the request body cannot name any other function. -/
theorem run_gate (modelPerm superuser : Bool) (taskType name : String)
    (h : run modelPerm superuser taskType = .queued name) :
    modelPerm = true ∧ superuser = true ∧
      name ∈ ["documents.tasks.train_classifier", "documents.tasks.sanity_check", "documents.tasks.llmindex_index"] := by
  unfold run at h
  cases modelPerm <;> cases superuser <;> simp at h
  unfold runnable at h
  refine ⟨rfl, rfl, ?_⟩
  by_cases h1 : taskType = "train_classifier"
  · simp [h1] at h; simp [← h]
  · by_cases h2 : taskType = "sanity_check"
    · simp [h2] at h; simp [← h]
    · by_cases h3 : taskType = "llm_index"
      · simp [h3] at h; simp [← h]
      · simp [h1, h2, h3] at h

/-- `ordering`: `terms` = the trimmed parts of `?ordering=` (`none` = no or empty parameter);
`col` = `strip_prefix('-').unwrap_or(t)`, the column name `apply_ordering` hands to SQL. -/
def ordering (fields : List String) (col : String → String) (terms : Option (List String)) : List String :=
  match terms with
  | none => ["-date_created"]
  | some ts =>
    let ok := ts.filter (fun t => fields.contains (col t))
    if ok.isEmpty then ["-date_created"] else ok

/-- **S10.** Every sort term that reaches the SQL builder names a column of the fixed list, for
any `?ordering=` value: the same function decides the check and the column name. -/
theorem ordering_whitelisted (fields : List String) (col : String → String) (terms : Option (List String))
    (hdefault : col "-date_created" ∈ fields) :
    ordering fields col terms ≠ [] ∧ ∀ t ∈ ordering fields col terms, col t ∈ fields := by
  unfold ordering
  cases terms with
  | none => simp [hdefault]
  | some ts =>
    simp only
    by_cases he : (ts.filter (fun t => fields.contains (col t))).isEmpty = true
    · rw [ite_eq_left he]
      simp [hdefault]
    · rw [ite_eq_right he]
      refine ⟨fun h => he (by rw [h]; rfl), ?_⟩
      intro t ht
      rw [List.mem_filter] at ht
      simpa using ht.2

structure QueueStats where
  running : Nat
  stale : Nat
  overdue : Nat
  freshHeartbeats : Nat
  listeners : Nat

/-- `worker_verdict`: `true` = "OK". -/
def workerOk (s : QueueStats) : Bool :=
  let alive := s.listeners > 0 || s.freshHeartbeats > 0 || s.running > s.stale
  if s.stale > 0 then false else if !alive then false else if s.overdue > 0 then false else true

/-- **S11.** The status page reports the worker as OK only when no running task has lost its
worker, a worker is connected (listening, a fresh heartbeat, or a live running task) and nothing
has been overdue in the queue. -/
theorem worker_ok_iff (s : QueueStats) :
    workerOk s = true ↔
      s.stale = 0 ∧ (s.listeners > 0 ∨ s.freshHeartbeats > 0 ∨ s.running > 0) ∧ s.overdue = 0 := by
  unfold workerOk
  by_cases h1 : s.stale > 0
  · simp [h1]; omega
  · have h0 : s.stale = 0 := by omega
    by_cases h2 : s.overdue > 0 <;> by_cases h3 : s.listeners > 0 <;> by_cases h4 : s.freshHeartbeats > 0 <;>
      by_cases h5 : s.running > 0 <;> simp [h0, h2, h3, h4, h5] <;> omega

end PaperRustProof.System

#print axioms PaperRustProof.System.log_key_whitelist
#print axioms PaperRustProof.System.log_fallback
#print axioms PaperRustProof.System.limit_exact
#print axioms PaperRustProof.System.line_ends_blocks
#print axioms PaperRustProof.System.tail_equals_full_read
#print axioms PaperRustProof.System.limited_length
#print axioms PaperRustProof.System.acknowledge_spec
#print axioms PaperRustProof.System.ack_finish_spec
#print axioms PaperRustProof.System.document_data_shown_iff
#print axioms PaperRustProof.System.run_gate
#print axioms PaperRustProof.System.ordering_whitelisted
#print axioms PaperRustProof.System.worker_ok_iff
