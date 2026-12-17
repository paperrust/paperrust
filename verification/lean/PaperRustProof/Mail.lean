/-
  pl-mail: which attachments are taken, how mails are fetched in batches, that a mail is consumed
  once, when the mail action may run, OAuth token refresh, and what a response shows of the
  credentials.

  Rust modelled (crates/pl-mail/src):
  * `fetch/criteria.rs` : `fnmatch` (`rec` for `*`, `?` and literal characters),
                          `filename_inclusion_matches`, `filename_exclusion_matches`
  * `fetch/client.rs`   : `plan_batches`
  * `fetch/handler.rs`  : the loop over the fetched mails in `handle_mail_rule` (`seen`,
                          `self.consumed`, the re-check against `processed_uids`, the reservation
                          before the consume tasks are queued)
  * `fetch/db.rs`       : the UIDVALIDITY condition of `processed_uids`, `finalize_processed`
  * `fetch/tasks.rs`    : `record` (what is written when a consume chord ends), `retry_delay`,
                          `moved_target`, `changed_action`, `uidvalidity_mismatch` (the checks
                          before `run_mail_action` touches the mailbox)
  * `oauth.rs`          : `decide`, `expiration_after` (before and after the fix)
  * `accounts.rs`       : `represent` (password field), the choice of the password in the
                          connection test (`only_stars`, `same_target`, `needs_refresh`)

  Modelling assumptions:
  * Characters, UIDs, ids, names and secrets are natural numbers.
  * A pattern is already split into tokens (`*` runs as one token, `?`, literal character); the
    character classes `[seq]` / `[!seq]` are not modelled. Names and patterns are lower case.
  * A mail is (uid, size). `u64` saturates at 2^64 − 1; the batch budget is below that.
  * One "uid" of the dedupe model stands for the pair (folder, uid) of the code. Whether a mail
    yields consume tasks (`handle_message` returns n > 0) is an arbitrary function.
  * Times are whole seconds; chrono's limits (`Duration`, `DateTime`) are parameters.
  * Not modelled: IMAP, MIME parsing, the search criteria string, the queue (pl-queue), the SQL
    itself, concurrency of two workers on one account (the row lock `FOR UPDATE` and the unique
    reservation are taken as given), the file name of the temporary attachment file
    (`pl_templating::sanitize_filename`, another crate).
-/

namespace PaperRustProof.Mail

/-! ## 1. Attachment name filter -/

inductive Tok where
  | star
  | any
  | lit (c : Nat)
deriving DecidableEq

/-- `(ni..=n.len()).any(|k| rec(n, p, k, pj))`: some suffix of the rest of the name matches. -/
def anySuffix (f : List Nat → Bool) : List Nat → Bool
  | [] => f []
  | x :: t => f (x :: t) || anySuffix f t

/-- `rec` of `fnmatch` on the rest of the pattern and the rest of the name. -/
def fnm : List Tok → List Nat → Bool
  | [], n => n.isEmpty
  | .star :: p, n => anySuffix (fnm p) n
  | .any :: p, n =>
    match n with
    | [] => false
    | _ :: t => fnm p t
  | .lit c :: p, n =>
    match n with
    | [] => false
    | x :: t => x == c && fnm p t

theorem anySuffix_iff (f : List Nat → Bool) : ∀ (n : List Nat),
    anySuffix f n = true ↔ ∃ pre suf, n = pre ++ suf ∧ f suf = true
  | [] => by
    constructor
    · intro h; exact ⟨[], [], rfl, h⟩
    · intro ⟨pre, suf, h, hf⟩
      have hs : suf = [] := (List.append_eq_nil_iff.mp h.symm).2
      rw [hs] at hf
      exact hf
  | x :: t => by
    have ih := anySuffix_iff f t
    show (f (x :: t) || anySuffix f t) = true ↔ _
    rw [Bool.or_eq_true, ih]
    constructor
    · intro h
      rcases h with h | ⟨pre, suf, he, hf⟩
      · exact ⟨[], x :: t, rfl, h⟩
      · exact ⟨x :: pre, suf, by rw [he]; rfl, hf⟩
    · intro ⟨pre, suf, he, hf⟩
      cases pre with
      | nil =>
        left
        have : suf = x :: t := he.symm
        rw [this] at hf
        exact hf
      | cons a pre' =>
        right
        have h2 : t = pre' ++ suf := (List.cons.inj he).2
        exact ⟨pre', suf, h2, hf⟩

/-- **M1.** A pattern without wildcards matches exactly the name that is equal to it. -/
theorem fnm_literal : ∀ (s n : List Nat), fnm (s.map Tok.lit) n = true ↔ n = s
  | [], n => by
    show n.isEmpty = true ↔ n = []
    exact List.isEmpty_iff
  | c :: s, [] => by
    show false = true ↔ [] = c :: s
    constructor <;> intro h <;> cases h
  | c :: s, x :: t => by
    have ih := fnm_literal s t
    show (x == c && fnm (s.map Tok.lit) t) = true ↔ x :: t = c :: s
    rw [Bool.and_eq_true, ih]
    constructor
    · intro ⟨h1, h2⟩
      have : x = c := by simpa using h1
      rw [this, h2]
    · intro h
      have h' := List.cons.inj h
      exact ⟨by simp [h'.1], h'.2⟩

/-- **M1.** `*` followed by literal text (`*.pdf`) matches exactly the names that end with that
text; `*` alone matches every name. -/
theorem fnm_star_suffix (s n : List Nat) :
    (fnm (Tok.star :: s.map Tok.lit) n = true ↔ ∃ pre, n = pre ++ s) ∧ fnm [Tok.star] n = true := by
  constructor
  · show anySuffix (fnm (s.map Tok.lit)) n = true ↔ _
    rw [anySuffix_iff]
    constructor
    · intro ⟨pre, suf, he, hf⟩
      exact ⟨pre, by rw [he, (fnm_literal s suf).mp hf]⟩
    · intro ⟨pre, he⟩
      exact ⟨pre, s, he, (fnm_literal s s).mpr rfl⟩
  · show anySuffix (fnm []) n = true
    rw [anySuffix_iff]
    exact ⟨n, [], by simp, rfl⟩

/-- A filter as stored: `none` = NULL, `some pats` = the string split at `,` into patterns
(the empty string is `[[]]`). -/
abbrev Filter := Option (List (List Tok))

def anyPattern (pats : List (List Tok)) (name : List Nat) : Bool :=
  pats.any (fun p => !p.isEmpty && fnm p name)

/-- `filename_inclusion_matches`. -/
def includeMatches (f : Filter) (name : List Nat) : Bool :=
  match f with
  | none => true
  | some pats => if pats = [[]] then true else anyPattern pats name

/-- `filename_exclusion_matches`. -/
def excludeMatches (f : Filter) (name : List Nat) : Bool :=
  match f with
  | none => false
  | some pats => if pats = [[]] then false else anyPattern pats name

/-- An attachment is taken if the inclusion filter matches and the exclusion filter does not. -/
def attachmentTaken (inc exc : Filter) (name : List Nat) : Bool :=
  includeMatches inc name && !excludeMatches exc name

/-- **M2.** Without filters every attachment is taken; an attachment is taken only if it matches
a non-empty inclusion pattern (when an inclusion filter is set) and matches no non-empty exclusion
pattern: exclusion always wins. -/
theorem attachment_filter_spec (inc exc : Filter) (name : List Nat) :
    attachmentTaken none none name = true ∧
      (attachmentTaken inc exc name = true →
        (∀ pats, inc = some pats → pats ≠ [[]] →
          ∃ p, p ∈ pats ∧ p ≠ [] ∧ fnm p name = true) ∧
        (∀ pats p, exc = some pats → pats ≠ [[]] → p ∈ pats → p ≠ [] → fnm p name = false)) := by
  refine ⟨rfl, ?_⟩
  intro h
  unfold attachmentTaken at h
  rw [Bool.and_eq_true] at h
  obtain ⟨hi, he⟩ := h
  constructor
  · intro pats hp hne
    subst hp
    simp only [includeMatches, hne, ↓reduceIte, anyPattern] at hi
    obtain ⟨p, hpm, hpp⟩ := List.any_eq_true.mp hi
    rw [Bool.and_eq_true] at hpp
    refine ⟨p, hpm, ?_, hpp.2⟩
    intro hnil
    rw [hnil] at hpp
    simp at hpp
  · intro pats p hp hne hpm hpne
    subst hp
    simp only [excludeMatches, hne, ↓reduceIte, anyPattern] at he
    cases hf : fnm p name with
    | false => rfl
    | true =>
      exfalso
      have hany : pats.any (fun p => !p.isEmpty && fnm p name) = true := by
        apply List.any_eq_true.mpr
        refine ⟨p, hpm, ?_⟩
        cases p with
        | nil => exact absurd rfl hpne
        | cons a t => simp [hf]
      rw [hany] at he
      simp at he

/-! ## 2. Fetch batches -/

/-- `u64::MAX`. -/
def U : Nat := 18446744073709551615

def satAdd (a b : Nat) : Nat := min (a + b) U

/-- Sum of the sizes of a list of mails (uid, size). -/
def tot (l : List (Nat × Nat)) : Nat := (l.map (·.2)).sum

/-- The loop of `plan_batches` with its state (`cur`, `cur_bytes`); result = (batches still to
be pushed, oversized mails). -/
def planGo (budget maxMail : Nat) : List (Nat × Nat) → List (Nat × Nat) → Nat →
    List (List (Nat × Nat)) × List (Nat × Nat)
  | [], cur, _ => (if cur = [] then [] else [cur], [])
  | m :: ms, cur, cb =>
    if m.2 > maxMail then
      ((planGo budget maxMail ms cur cb).1, m :: (planGo budget maxMail ms cur cb).2)
    else if cur ≠ [] ∧ satAdd cb m.2 > budget then
      (cur :: (planGo budget maxMail ms [m] (satAdd 0 m.2)).1,
        (planGo budget maxMail ms [m] (satAdd 0 m.2)).2)
    else planGo budget maxMail ms (cur ++ [m]) (satAdd cb m.2)

/-- `plan_batches`. -/
def planBatches (budget maxMail : Nat) (ms : List (Nat × Nat)) :
    List (List (Nat × Nat)) × List (Nat × Nat) :=
  planGo budget maxMail ms [] 0

theorem planGo_partition (budget maxMail : Nat) : ∀ (ms cur : List (Nat × Nat)) (cb : Nat),
    (planGo budget maxMail ms cur cb).1.flatten = cur ++ ms.filter (fun m => decide (m.2 ≤ maxMail)) ∧
      (planGo budget maxMail ms cur cb).2 = ms.filter (fun m => decide (maxMail < m.2))
  | [], cur, _ => by
    cases cur <;> simp [planGo]
  | m :: ms, cur, cb => by
    by_cases h1 : m.2 > maxMail
    · have e : planGo budget maxMail (m :: ms) cur cb =
          ((planGo budget maxMail ms cur cb).1, m :: (planGo budget maxMail ms cur cb).2) := by
        simp only [planGo, h1, ↓reduceIte]
      have ih := planGo_partition budget maxMail ms cur cb
      have hn : ¬ m.2 ≤ maxMail := by omega
      have hlt : maxMail < m.2 := h1
      rw [e]
      simp [ih.1, ih.2, hn, hlt]
    · have hle : m.2 ≤ maxMail := by omega
      have hnlt : ¬ maxMail < m.2 := h1
      by_cases h2 : cur ≠ [] ∧ satAdd cb m.2 > budget
      · have e : planGo budget maxMail (m :: ms) cur cb =
            (cur :: (planGo budget maxMail ms [m] (satAdd 0 m.2)).1,
              (planGo budget maxMail ms [m] (satAdd 0 m.2)).2) := by
          simp only [planGo, h1, ↓reduceIte]
          exact ite_eq_left h2
        have ih := planGo_partition budget maxMail ms [m] (satAdd 0 m.2)
        rw [e]
        simp [ih.1, ih.2, hle, hnlt]
      · have e : planGo budget maxMail (m :: ms) cur cb =
            planGo budget maxMail ms (cur ++ [m]) (satAdd cb m.2) := by
          simp only [planGo, h1, h2, ↓reduceIte]
        have ih := planGo_partition budget maxMail ms (cur ++ [m]) (satAdd cb m.2)
        rw [e]
        simp [ih.1, ih.2, hle, hnlt]

/-- **M3 (no mail lost, none fetched twice).** The batches, read one after the other, are
exactly the mails that are not over the per-mail limit, in the order of the UID list; the
oversized list is exactly the others. Every UID is therefore in one batch or reported as too
large, never both and never twice. -/
theorem plan_batches_partition (budget maxMail : Nat) (ms : List (Nat × Nat)) :
    (planBatches budget maxMail ms).1.flatten = ms.filter (fun m => decide (m.2 ≤ maxMail)) ∧
      (planBatches budget maxMail ms).2 = ms.filter (fun m => decide (maxMail < m.2)) := by
  have h := planGo_partition budget maxMail ms [] 0
  simpa [planBatches] using h

theorem tot_append_one (cur : List (Nat × Nat)) (m : Nat × Nat) : tot (cur ++ [m]) = tot cur + m.2 := by
  simp [tot]

theorem planGo_bounded (budget maxMail : Nat) (hb : budget < U) :
    ∀ (ms cur : List (Nat × Nat)) (cb : Nat), cb = min (tot cur) U →
      (cur.length ≤ 1 ∨ tot cur ≤ budget) →
      ∀ b, b ∈ (planGo budget maxMail ms cur cb).1 → b ≠ [] ∧ (b.length ≤ 1 ∨ tot b ≤ budget)
  | [], cur, _, _, hinv, b, hbm => by
    cases cur with
    | nil => simp [planGo] at hbm
    | cons a t =>
      have hb' : b = a :: t := by simpa [planGo] using hbm
      rw [hb']
      exact ⟨(by intro h; cases h), hinv⟩
  | m :: ms, cur, cb, hcb, hinv, b, hbm => by
    by_cases h1 : m.2 > maxMail
    · have e : planGo budget maxMail (m :: ms) cur cb =
          ((planGo budget maxMail ms cur cb).1, m :: (planGo budget maxMail ms cur cb).2) := by
        simp only [planGo, h1, ↓reduceIte]
      rw [e] at hbm
      exact planGo_bounded budget maxMail hb ms cur cb hcb hinv b hbm
    · by_cases h2 : cur ≠ [] ∧ satAdd cb m.2 > budget
      · have e : planGo budget maxMail (m :: ms) cur cb =
            (cur :: (planGo budget maxMail ms [m] (satAdd 0 m.2)).1,
              (planGo budget maxMail ms [m] (satAdd 0 m.2)).2) := by
          simp only [planGo, h1, ↓reduceIte]
          exact ite_eq_left h2
        rw [e] at hbm
        rcases List.mem_cons.mp hbm with hc | ht
        · rw [hc]; exact ⟨h2.1, hinv⟩
        · refine planGo_bounded budget maxMail hb ms [m] (satAdd 0 m.2) ?_ (Or.inl (Nat.le_refl 1)) b ht
          simp [satAdd, tot]
      · have e : planGo budget maxMail (m :: ms) cur cb =
            planGo budget maxMail ms (cur ++ [m]) (satAdd cb m.2) := by
          simp only [planGo, h1, h2, ↓reduceIte]
        rw [e] at hbm
        refine planGo_bounded budget maxMail hb ms (cur ++ [m]) (satAdd cb m.2) ?_ ?_ b hbm
        · rw [tot_append_one]
          unfold satAdd
          omega
        · by_cases hc : cur = []
          · left; rw [hc]; exact Nat.le_refl 1
          · right
            have hs : ¬ satAdd cb m.2 > budget := fun h => h2 ⟨hc, h⟩
            rw [tot_append_one]
            unfold satAdd at hs
            unfold U at hb hcb hs
            omega

/-- **M4 (memory bound of a fetch).** No batch is empty, and a batch is either a single mail
(itself not over the per-mail limit, see M3) or its mails together stay within the byte budget.
The saturating addition cannot hide an overrun. -/
theorem plan_batches_bounded (budget maxMail : Nat) (hb : budget < U) (ms : List (Nat × Nat))
    (b : List (Nat × Nat)) (h : b ∈ (planBatches budget maxMail ms).1) :
    b ≠ [] ∧ (b.length ≤ 1 ∨ tot b ≤ budget) :=
  planGo_bounded budget maxMail hb ms [] 0 (by simp [tot]) (Or.inl (Nat.zero_le 1)) b h

/-! ## 3. A mail is consumed once -/

structure St where
  /-- reservations and finished rows of `paperless_mail_processedmail`: (rule, uid) -/
  processed : List (Nat × Nat)
  /-- `self.consumed`: mails queued by a rule earlier in this run -/
  consumed : List Nat
  /-- consume chords queued in this run: (rule, uid) -/
  queued : List (Nat × Nat)

/-- The body of the loop over the fetched mails. `acc.2` = `seen`. -/
def handleUid (r : Nat) (hasDocs : Nat → Bool) (acc : St × List Nat) (uid : Nat) : St × List Nat :=
  if uid ∈ acc.2 then acc
  else if uid ∈ acc.1.consumed then (acc.1, uid :: acc.2)
  else if (r, uid) ∈ acc.1.processed then (acc.1, uid :: acc.2)
  else if hasDocs uid = true then
    ({ processed := (r, uid) :: acc.1.processed
       consumed := uid :: acc.1.consumed
       queued := (r, uid) :: acc.1.queued }, uid :: acc.2)
  else (acc.1, uid :: acc.2)

structure Rule where
  id : Nat
  /-- the mails the server returns for the rule (may repeat a UID) -/
  fetched : List Nat
  /-- `handle_message` returned n > 0 -/
  hasDocs : Nat → Bool

def runRule (s : St) (r : Rule) : St := (r.fetched.foldl (handleUid r.id r.hasDocs) (s, [])).1

/-- One run over all rules of an account. -/
def run (rules : List Rule) (s : St) : St := rules.foldl runRule s

def Inv (p0 : List (Nat × Nat)) (s : St) : Prop :=
  (∀ p, p ∈ p0 → p ∈ s.processed) ∧
    (∀ q, q ∈ s.queued → q ∉ p0 ∧ q ∈ s.processed ∧ q.2 ∈ s.consumed) ∧
    (s.queued.map (·.2)).Nodup

theorem handleUid_inv (p0 : List (Nat × Nat)) (r : Nat) (hasDocs : Nat → Bool) (acc : St × List Nat)
    (uid : Nat) (h : Inv p0 acc.1) : Inv p0 (handleUid r hasDocs acc uid).1 := by
  unfold handleUid
  split
  · exact h
  · split
    · exact h
    · split
      · exact h
      · split
        · rename_i _ hc hp _
          obtain ⟨h1, h2, h3⟩ := h
          refine ⟨fun p hp0 => List.mem_cons_of_mem _ (h1 p hp0), ?_, ?_⟩
          · intro q hq
            rcases List.mem_cons.mp hq with e | hq'
            · rw [e]
              exact ⟨fun h0 => hp (h1 _ h0), List.mem_cons_self, List.mem_cons_self⟩
            · obtain ⟨a, b, c⟩ := h2 q hq'
              exact ⟨a, List.mem_cons_of_mem _ b, List.mem_cons_of_mem _ c⟩
          · show (((r, uid) :: acc.1.queued).map (·.2)).Nodup
            rw [List.map_cons, List.nodup_cons]
            refine ⟨?_, h3⟩
            intro hm
            obtain ⟨q, hq, e⟩ := List.mem_map.mp hm
            apply hc
            have := (h2 q hq).2.2
            rw [e] at this
            exact this
        · exact h

theorem foldl_handle_inv (p0 : List (Nat × Nat)) (r : Nat) (hasDocs : Nat → Bool) :
    ∀ (l : List Nat) (acc : St × List Nat), Inv p0 acc.1 →
      Inv p0 (l.foldl (handleUid r hasDocs) acc).1
  | [], _, h => h
  | u :: t, acc, h => foldl_handle_inv p0 r hasDocs t _ (handleUid_inv p0 r hasDocs acc u h)

theorem run_inv (p0 : List (Nat × Nat)) : ∀ (rules : List Rule) (s : St), Inv p0 s → Inv p0 (run rules s)
  | [], _, h => h
  | r :: t, s, h => run_inv p0 t (runRule s r) (foldl_handle_inv p0 r.id r.hasDocs r.fetched (s, []) h)

/-- **M5 (once per run).** In one run over an account, whatever the rules, whatever the server
returns (the same UID several times, the same mail for several rules): no mail is queued for
consumption twice; none is queued for a rule that already has a processed-mail row for it; and
every queued mail has its row (the reservation) before its tasks exist. -/
theorem consumed_once_per_run (p0 : List (Nat × Nat)) (rules : List Rule) :
    ((run rules ⟨p0, [], []⟩).queued.map (·.2)).Nodup ∧
      ∀ q, q ∈ (run rules ⟨p0, [], []⟩).queued → q ∉ p0 ∧ q ∈ (run rules ⟨p0, [], []⟩).processed := by
  have h0 : Inv p0 ⟨p0, [], []⟩ :=
    ⟨fun _ hp => hp, fun q hq => (by cases hq), List.Pairwise.nil⟩
  obtain ⟨_, h2, h3⟩ := run_inv p0 rules _ h0
  exact ⟨h3, fun q hq => ⟨(h2 q hq).1, (h2 q hq).2.1⟩⟩

/-- **M6 (once across runs).** A mail queued for a rule in one run is not queued for that rule
again in any later run, whether its consume tasks have finished or not (the reservation is
enough), as long as its row exists. -/
theorem not_consumed_again (p0 : List (Nat × Nat)) (rules rules' : List Rule) (q : Nat × Nat)
    (hq : q ∈ (run rules ⟨p0, [], []⟩).queued) :
    q ∉ (run rules' ⟨(run rules ⟨p0, [], []⟩).processed, [], []⟩).queued := by
  intro h
  have h1 := (consumed_once_per_run p0 rules).2 q hq
  have h2 := (consumed_once_per_run (run rules ⟨p0, [], []⟩).processed rules').2 q h
  exact h2.1 h1.2

/-- The UIDVALIDITY condition of `processed_uids`: `uid_validity = $v OR uid_validity IS NULL`
when the folder's value is known, no condition otherwise. -/
def validityMatches (stored current : Option Int) : Bool :=
  match current with
  | none => true
  | some v =>
    match stored with
    | none => true
    | some s => s == v

/-- **M7.** A row written with the folder's current UIDVALIDITY is found again under the same
value (so M5/M6 apply); a row of another UIDVALIDITY is not: after the server renumbered the
folder, a UID that now names a different mail is not taken for the old one. -/
theorem validity_spec (v w : Int) :
    validityMatches (some v) (some v) = true ∧ (v ≠ w → validityMatches (some v) (some w) = false) ∧
      validityMatches none (some w) = true := by
  refine ⟨by simp [validityMatches], ?_, rfl⟩
  intro h
  simp [validityMatches, h]

/-! ## 4. Closing the reservation -/

inductive Status where
  | pending
  | final (s : Nat)
deriving DecidableEq

inductive Finalized where
  | updated | alreadyFinal | missing
deriving DecidableEq

/-- `finalize_processed`: `UPDATE … WHERE id = $1 AND status = PENDING`, then the look-up. -/
def finalize (row : Option Status) (s : Nat) : Option Status × Finalized :=
  match row with
  | some .pending => (some (.final s), .updated)
  | some (.final t) => (some (.final t), .alreadyFinal)
  | none => (none, .missing)

/-- `record`: `Missing` → `create_processed`. -/
def record (row : Option Status) (s : Nat) : Option Status :=
  match (finalize row s).2 with
  | .missing => some (.final s)
  | _ => (finalize row s).1

/-- **M8 (the first result stands).** After the result of a mail is recorded, its row is final.
A second report for the same row (task delivered twice, error callback after success) changes
nothing, and a row that was already final keeps its status. -/
theorem record_spec (row : Option Status) (s s' : Nat) :
    (∃ t, record row s = some (.final t)) ∧
      record (record row s) s' = record row s ∧
      (finalize (record row s) s').2 = .alreadyFinal ∧
      (∀ t, row = some (.final t) → record row s = some (.final t)) := by
  cases row with
  | none => exact ⟨⟨s, rfl⟩, rfl, rfl, fun t h => by cases h⟩
  | some st =>
    cases st with
    | pending => exact ⟨⟨s, rfl⟩, rfl, rfl, fun t h => by cases h⟩
    | final t0 =>
      refine ⟨⟨t0, rfl⟩, rfl, rfl, ?_⟩
      intro t h
      cases h
      rfl

/-! ## 5. The mail action -/

/-- `ACTION_RETRY_DELAYS` (seconds). -/
def delays : List Nat := [120, 900, 3600]

/-- `retry_delay` (`ACTION_MAX_RETRIES = 3`). -/
def retryDelay (retries : Int) (transient : Bool) : Option Nat :=
  if ¬ (0 ≤ retries ∧ retries < 3) ∨ transient = false then none else delays[retries.toNat]?

/-- **M9 (bounded retries).** A failed mail action is retried only for a transient error and only
while the retry counter is 0, 1 or 2 – at most three times – with the delays 2 min, 15 min, 1 h.
Any other counter (negative, 3 or more) ends the task: no endless retry. -/
theorem retry_spec (retries : Int) (transient : Bool) :
    ((retryDelay retries transient).isSome = true ↔ (0 ≤ retries ∧ retries < 3 ∧ transient = true)) ∧
      retryDelay 0 true = some 120 ∧ retryDelay 1 true = some 900 ∧ retryDelay 2 true = some 3600 := by
  refine ⟨?_, by decide, by decide, by decide⟩
  by_cases hr : 0 ≤ retries ∧ retries < 3
  · have h3 : retries = 0 ∨ retries = 1 ∨ retries = 2 := by omega
    rcases h3 with h | h | h <;> subst h <;> cases transient <;> decide
  · have hc : ¬ (0 ≤ retries ∧ retries < 3) ∨ transient = false := Or.inl hr
    simp only [retryDelay, hc, ↓reduceIte]
    constructor
    · intro h; simp at h
    · intro ⟨a, b, _⟩; exact absurd ⟨a, b⟩ hr

/-- What a queued mail action remembers (`ActionTarget`); `none` = not recorded (older task). -/
structure Target where
  accountId : Option Nat
  folder : Option Nat
  /-- (action, parameter) the mail was queued with -/
  queued : Option (Nat × Nat)
  uidValidity : Option Int

/-- The rule as it is now. -/
structure RuleNow where
  accountId : Nat
  folder : Nat
  action : Nat
  param : Nat

/-- `moved_target(..).is_some()`. -/
def movedTarget (t : Target) (r : RuleNow) : Bool :=
  (match t.accountId with
   | some a => a != r.accountId
   | none => false) ||
  (match t.folder with
   | some f => f != r.folder
   | none => false)

/-- `changed_action(..).is_some()`; `paramMatters` = the action is MOVE or TAG. -/
def changedAction (paramMatters : Nat → Bool) (t : Target) (r : RuleNow) : Bool :=
  match t.queued with
  | none => false
  | some (a, p) => !(a == r.action && (!paramMatters a || p == r.param))

/-- `uidvalidity_mismatch(..).is_some()`; `current` = the value the server reports now. -/
def uidMismatch (t : Target) (current : Option Int) : Bool :=
  match t.uidValidity with
  | none => false
  | some s =>
    match current with
    | none => true
    | some c => s != c

/-- The mail action (delete, move, mark, flag, tag) is carried out. -/
def actionRuns (paramMatters : Nat → Bool) (t : Target) (r : RuleNow) (current : Option Int) : Bool :=
  !movedTarget t r && !changedAction paramMatters t r && !uidMismatch t current

/-- **M10 (the action hits the mail it was queued for, or nothing).** If the action is carried
out, then – for everything the task recorded at import – the rule still points at the same
account and folder, still has the same action (and the same move target / tag), and the folder
still has the UIDVALIDITY under which the UID was read. A user who edits the rule while imports
are running, or a server that renumbers the folder, cannot make the action delete or move a
different mail. -/
theorem action_guard (paramMatters : Nat → Bool) (t : Target) (r : RuleNow) (current : Option Int)
    (h : actionRuns paramMatters t r current = true) :
    (∀ a, t.accountId = some a → a = r.accountId) ∧
      (∀ f, t.folder = some f → f = r.folder) ∧
      (∀ a p, t.queued = some (a, p) → a = r.action ∧ (paramMatters a = true → p = r.param)) ∧
      (∀ s, t.uidValidity = some s → current = some s) := by
  unfold actionRuns at h
  simp only [Bool.and_eq_true, Bool.not_eq_true'] at h
  obtain ⟨⟨hm, hc⟩, hu⟩ := h
  unfold movedTarget at hm
  rw [Bool.or_eq_false_iff] at hm
  refine ⟨?_, ?_, ?_, ?_⟩
  · intro a ha
    have h1 := hm.1
    rw [ha] at h1
    simpa using h1
  · intro f hf
    have h1 := hm.2
    rw [hf] at h1
    simpa using h1
  · intro a p hq
    unfold changedAction at hc
    rw [hq] at hc
    simp only [Bool.not_eq_false', Bool.and_eq_true, beq_iff_eq, Bool.or_eq_true,
      Bool.not_eq_true'] at hc
    refine ⟨hc.1, fun hpm => ?_⟩
    rcases hc.2 with h1 | h1
    · rw [hpm] at h1; cases h1
    · exact h1
  · intro s hs
    unfold uidMismatch at hu
    rw [hs] at hu
    cases current with
    | none => simp at hu
    | some c =>
      have : s = c := by simpa using hu
      rw [this]

/-! ## 6. OAuth token refresh -/

inductive Decision where
  | refresh | useStored | changed
deriving DecidableEq

/-- `oauth::decide`, evaluated on the locked account row. -/
def decideOauth (callerType storedType : Nat) (callerRefresh storedRefresh : Option Nat)
    (isToken : Bool) (expiration : Option Int) (now : Int) : Decision :=
  if (isToken && (match expiration with
        | some e => decide (e > now)
        | none => false)) = true then .useStored
  else if (!isToken || storedType != callerType || storedRefresh != callerRefresh) = true then .changed
  else .refresh

/-- **M11 (when the provider is asked).** The stored token is used without a request exactly
when the account is a token account and the stored expiry lies in the future (so two workers
that find the token expired cause one refresh, the second uses the result). The provider is
asked only if the row still has the type and the refresh token the caller read, and its token is
expired or has no expiry: a refresh never runs with credentials that were replaced meanwhile,
and never overwrites a password account. -/
theorem oauth_decide_spec (callerType storedType : Nat) (callerRefresh storedRefresh : Option Nat)
    (isToken : Bool) (expiration : Option Int) (now : Int) :
    (decideOauth callerType storedType callerRefresh storedRefresh isToken expiration now = .useStored ↔
        (isToken = true ∧ ∃ e, expiration = some e ∧ e > now)) ∧
      (decideOauth callerType storedType callerRefresh storedRefresh isToken expiration now = .refresh →
        isToken = true ∧ storedType = callerType ∧ storedRefresh = callerRefresh ∧
          ∀ e, expiration = some e → e ≤ now) := by
  unfold decideOauth
  cases isToken with
  | false => simp
  | true =>
    cases expiration with
    | none =>
      by_cases ht : storedType = callerType <;> by_cases hr : storedRefresh = callerRefresh <;>
        simp [ht, hr]
    | some e =>
      by_cases he : e > now
      · simp [he]
      · by_cases ht : storedType = callerType <;> by_cases hr : storedRefresh = callerRefresh <;>
          simp [he, ht, hr] <;> omega

/-- Result of computing the expiry of a new token. -/
inductive Expiry where
  | ok (t : Int)
  /-- the request ends with an error answer -/
  | error
  /-- the worker thread / request handler panics -/
  | panic
deriving DecidableEq

/-- chrono's limits: seconds a `Duration` can hold, seconds a `DateTime<Utc>` can hold. -/
structure Limits where
  dMin : Int
  dMax : Int
  tMin : Int
  tMax : Int

namespace Finding

/-- Before the fix: `Utc::now() + Duration::seconds(grant.expires_in)`. Both `Duration::seconds`
and the addition panic when the value cannot be represented. -/
def expiryOld (l : Limits) (now expiresIn : Int) : Expiry :=
  if expiresIn < l.dMin ∨ expiresIn > l.dMax then .panic
  else if now + expiresIn < l.tMin ∨ now + expiresIn > l.tMax then .panic
  else .ok (now + expiresIn)

/-- **Finding M-1.** `expires_in` is taken from the OAuth provider's JSON answer as an `i64`
without a range check. chrono's `Duration` holds less than `i64::MAX` seconds, so an answer with
`"expires_in": 9223372036854775807` made the token refresh (mail fetch worker) and the OAuth
callback (request handler) panic. -/
theorem huge_expires_in_panics (l : Limits) (now : Int) (h : l.dMax < 9223372036854775807) :
    expiryOld l now 9223372036854775807 = .panic := by
  have hc : (9223372036854775807 : Int) < l.dMin ∨ (9223372036854775807 : Int) > l.dMax := Or.inr h
  simp only [expiryOld, hc, ↓reduceIte]

end Finding

/-- `expiration_after` and its callers after the fix: `Duration::try_seconds` and
`checked_add_signed`, `None` → error answer. -/
def expiryNew (l : Limits) (now expiresIn : Int) : Expiry :=
  if expiresIn < l.dMin ∨ expiresIn > l.dMax then .error
  else if now + expiresIn < l.tMin ∨ now + expiresIn > l.tMax then .error
  else .ok (now + expiresIn)

/-- **M12 (expiry of a new token).** For every `expires_in` the provider may send: no panic; a
stored expiry is exactly "now + expires_in" and representable; everything else is an error
answer and nothing is stored. -/
theorem expiry_total (l : Limits) (now expiresIn : Int) :
    expiryNew l now expiresIn ≠ .panic ∧
      (∀ t, expiryNew l now expiresIn = .ok t ↔
        (t = now + expiresIn ∧ l.dMin ≤ expiresIn ∧ expiresIn ≤ l.dMax ∧ l.tMin ≤ t ∧ t ≤ l.tMax)) := by
  unfold expiryNew
  by_cases h1 : expiresIn < l.dMin ∨ expiresIn > l.dMax
  · simp only [h1, ↓reduceIte]
    refine ⟨(by intro h; cases h), fun t => ⟨fun h => (by cases h), fun h => (by omega)⟩⟩
  · by_cases h2 : now + expiresIn < l.tMin ∨ now + expiresIn > l.tMax
    · simp only [h1, h2, ↓reduceIte]
      refine ⟨(by intro h; cases h), fun t => ⟨fun h => (by cases h), fun h => (by omega)⟩⟩
    · simp only [h1, h2, ↓reduceIte]
      refine ⟨(by intro h; cases h), fun t => ⟨fun h => ?_, fun h => ?_⟩⟩
      · have ht : now + expiresIn = t := Expiry.ok.inj h
        omega
      · rw [h.1]

/-! ## 7. Credentials -/

/-- A stored mail account: everything that is not secret as one value, and the two secrets. -/
structure Account where
  pub : Nat
  password : Nat
  refreshToken : Option Nat

/-- The value `obfuscate` returns for every password (`**********`). -/
def stars : Nat := 0

/-- `represent`: the public fields and the obfuscated password; the refresh token is no field. -/
def represent (a : Account) : Nat × Nat := (a.pub, stars)

/-- **M13 (no secret in an answer).** Two accounts that differ only in password and refresh
token have the same representation: what the API returns for an account carries no information
about either secret. -/
theorem represent_hides_secrets (a : Account) (pw : Nat) (rt : Option Nat) :
    represent { a with password := pw, refreshToken := rt } = represent a := rfl

/-- The password the connection test logs in with. `none` = answer 400 without connecting.
`existing` = the stored password of the account named by `id` (if any), `sameTarget` = server,
port, security and user of the request are the stored ones. -/
def testPassword (onlyStars : Bool) (existing : Option Nat) (sameTarget : Bool) (typed : Nat) : Option Nat :=
  if onlyStars then
    match existing with
    | some stored => if sameTarget then some stored else none
    | none => some typed
  else some typed

/-- `needs_refresh` of the connection test. -/
def testNeedsRefresh (sameTarget isToken : Bool) (expiration : Option Int) (now : Int) : Bool :=
  sameTarget && isToken &&
    (match expiration with
     | some e => decide (e < now)
     | none => false)

/-- **M14 (stored credentials only go to the stored server).** In the connection test the
stored password is used only when the request names the stored target, and the stored refresh
token is used only then too. A caller who sends `****` with a different server, port or user
gets a 400, not a login to that server with the stored password. -/
theorem stored_secret_only_same_target (existing : Option Nat) (sameTarget isToken : Bool)
    (typed stored : Nat) (expiration : Option Int) (now : Int) (he : existing = some stored) :
    (sameTarget = false → testPassword true existing sameTarget typed = none) ∧
      (∀ os, sameTarget = false → testPassword os existing sameTarget typed = some stored → typed = stored) ∧
      (testNeedsRefresh sameTarget isToken expiration now = true → sameTarget = true) := by
  subst he
  refine ⟨?_, ?_, ?_⟩
  · intro h; simp [testPassword, h]
  · intro os h hp
    cases os with
    | true => simp [testPassword, h] at hp
    | false =>
      have : typed = stored := by simpa [testPassword] using hp
      exact this
  · intro h
    cases sameTarget with
    | true => rfl
    | false => simp [testNeedsRefresh] at h

end PaperRustProof.Mail

#print axioms PaperRustProof.Mail.fnm_literal
#print axioms PaperRustProof.Mail.fnm_star_suffix
#print axioms PaperRustProof.Mail.attachment_filter_spec
#print axioms PaperRustProof.Mail.plan_batches_partition
#print axioms PaperRustProof.Mail.plan_batches_bounded
#print axioms PaperRustProof.Mail.consumed_once_per_run
#print axioms PaperRustProof.Mail.not_consumed_again
#print axioms PaperRustProof.Mail.validity_spec
#print axioms PaperRustProof.Mail.record_spec
#print axioms PaperRustProof.Mail.retry_spec
#print axioms PaperRustProof.Mail.action_guard
#print axioms PaperRustProof.Mail.oauth_decide_spec
#print axioms PaperRustProof.Mail.Finding.huge_expires_in_panics
#print axioms PaperRustProof.Mail.expiry_total
#print axioms PaperRustProof.Mail.represent_hides_secrets
#print axioms PaperRustProof.Mail.stored_secret_only_same_target
