/-
PaperRust — machine-checked model of `crates/pl-auth-api`.

Rust code modelled (same order of checks and branches as the source):

* `token.rs`     `obtain_token_inner` (order of throttles, method, validation, password, MFA),
                 `mark_code_used` (replay lock of a TOTP code)
* `totp.rs`      `validate_totp_code_at`, `compare_user_code`
* `throttle.rs`  `decide` (DRF `SimpleRateThrottle.allow_request` on a loaded history)
* `http.rs`      `get_value` for a boolean field, `drf_bool` (as the kinds of raw input)
* `users.rs`     `requested_bool`, `update_guard`, `effective_flags`, the flag part of
                 `update_impl` (before and after the fix) and of `create`, `groups_delegable`,
                 `check_delegation`
* `groups.rs`    `create` / `update_impl` permission part (before and after the fix),
                 `permissions_delegable`, `check_permission_delegation`

Assumptions of the model (not proved here):

* SQL is modelled as lists: the groups / permissions of an account or group are lists, the
  "added permissions" query is a list filter, m2m `.set()` replaces the list. A permission is
  identified with its name `app_label.codename`.
* HMAC-SHA1 (`hotp_value`) and the formatting of the code are black boxes (`hotp`, `fmt`),
  as are `normalize_user_code` (`norm`) and the ASCII test.
* Time is counted in whole seconds (the Rust throttle uses `f64`), and request times do not
  go backwards.
* The cache `add` with a timeout is modelled as one optional entry with its creation time.
* `authenticate_credentials_from` (pl-authz) is a black box returning the account or nothing.
-/

namespace PaperRustProof.AuthApi

/-! ## 1. TOTP (`totp.rs`) and the replay lock (`token.rs`) -/

/-- A code as typed: a list of characters. -/
abbrev Code := List Nat

/-- `compare_user_code(actual, expected)`: both normalised; an empty expected value and
non-ASCII input never match; then (constant-time) equality. -/
def compareUserCode (norm : Code → Code) (ascii : Code → Bool) (actual expected : Code) : Bool :=
  let a := norm actual
  let e := norm expected
  if e.isEmpty then false
  else if !ascii a || !ascii e then false
  else a == e

/-- `validate_totp_code_at(secret, code, now)` with `TOTP_PERIOD = 30`, `TOTP_TOLERANCE = 0`:
one counter `now / 30`. `hotp c = none` is a bad secret (`Err(BadSecret)`, here `none`). -/
def validateTotpAt (hotp : Nat → Option Nat) (fmt : Nat → Code) (norm : Code → Code) (ascii : Code → Bool)
    (code : Code) (now : Nat) : Option Bool :=
  match hotp (now / 30) with
  | none => none
  | some v => some (compareUserCode norm ascii code (fmt v))

/-- **Main theorem 1 (TOTP window).** A code is accepted only if the secret is usable and the
normalised code equals the normalised code of exactly the current 30-second step; there is no
tolerance for neighbouring steps and an empty code never matches. -/
theorem totp_window (hotp : Nat → Option Nat) (fmt : Nat → Code) (norm : Code → Code) (ascii : Code → Bool)
    (code : Code) (now : Nat)
    (h : validateTotpAt hotp fmt norm ascii code now = some true) :
    ∃ v, hotp (now / 30) = some v ∧ norm code = norm (fmt v) ∧ norm code ≠ [] := by
  unfold validateTotpAt at h
  cases hv : hotp (now / 30) with
  | none => simp [hv] at h
  | some v =>
    refine ⟨v, rfl, ?_⟩
    simp only [hv, Option.some.injEq, compareUserCode] at h
    by_cases he : (norm (fmt v)).isEmpty = true
    · simp [he] at h
    · by_cases ha : (!ascii (norm code) || !ascii (norm (fmt v))) = true
      · simp [he, ha] at h
      · simp [he, ha] at h
        refine ⟨h, ?_⟩
        intro hc
        rw [h] at hc
        simp [hc] at he

/-- The cache entry `allauth.mfa.totp.used?user=…&code=…`: time of the `add` that created it
(it lives 30 s). `cache.add` at time `t`: succeeds only when there is no live entry. -/
def cacheAdd (entry : Option Nat) (t : Nat) : Bool × Option Nat :=
  match entry with
  | some t0 => if t < t0 + 30 then (false, some t0) else (true, some t)
  | none => (true, some t)

/-- **Main theorem 2 (a TOTP code works once).** If a code was marked as used at `t₁`, a second
use of the same code at any time `t₂` of the same 30-second step (the only step in which it is
valid) finds the lock still set. -/
theorem totp_code_single_use (entry : Option Nat) (t₁ t₂ : Nat)
    (h1 : (cacheAdd entry t₁).1 = true) (hstep : t₁ / 30 = t₂ / 30) :
    (cacheAdd (cacheAdd entry t₁).2 t₂).1 = false := by
  have hlt2 : t₂ < t₁ + 30 := by omega
  cases entry with
  | none => simp [cacheAdd, hlt2]
  | some t0 =>
    by_cases hlt : t₁ < t0 + 30
    · simp [cacheAdd, hlt] at h1
    · simp [cacheAdd, hlt, hlt2]

/-! ## 2. Token endpoint (`token.rs: obtain_token_inner`) -/

inductive TokRes where
  | throttled | optionsMeta | methodNotAllowed | invalidInput | badCredentials
  | mfaRequired | serverError | invalidMfa
  | token (uid : Nat)
  deriving DecidableEq, Repr

inductive HttpMethod where
  | post | options | other
  deriving DecidableEq, Repr

/-- Everything `obtain_token_inner` reads, in the order it reads it. -/
structure TokReq where
  loginThrottleOk : Bool        -- `check_login_throttle`
  method : HttpMethod
  fieldsOk : Bool               -- field validation, username and password present
  userThrottleOk : Bool         -- `check_username_throttle`
  cred : Option Nat             -- `authenticate_credentials_from`: account id
  mfaEnabled : Bool
  codeGiven : Bool              -- `code` present and not empty
  hasTotp : Bool                -- a TOTP authenticator row exists
  totpValid : Option Bool       -- `validate_totp_code` (`none` = bad secret → 500)
  firstUse : Bool               -- `mark_code_used` (`cache.add` succeeded)

/-- `obtain_token_inner`. -/
def obtainToken (r : TokReq) : TokRes :=
  if r.loginThrottleOk = false then .throttled
  else
    match r.method with
    | .options => .optionsMeta
    | .other => .methodNotAllowed
    | .post =>
      if r.fieldsOk = false then .invalidInput
      else if r.userThrottleOk = false then .throttled
      else
        match r.cred with
        | none => .badCredentials
        | some uid =>
          if r.mfaEnabled then
            if r.codeGiven = false then .mfaRequired
            else if r.hasTotp = false then .serverError
            else
              match r.totpValid with
              | none => .serverError
              | some valid => if !(valid && r.firstUse) then .invalidMfa else .token uid
          else .token uid

/-- **Main theorem 3 (token issuance).** A token is handed out only for a POST that passed both
throttles, with correct credentials for exactly that account, and — when the account has MFA —
with a non-empty code that is valid now and was not used before. -/
theorem token_sound (r : TokReq) (uid : Nat) (h : obtainToken r = .token uid) :
    r.loginThrottleOk = true ∧ r.method = .post ∧ r.fieldsOk = true ∧ r.userThrottleOk = true ∧
    r.cred = some uid ∧
    (r.mfaEnabled = true → r.codeGiven = true ∧ r.hasTotp = true ∧ r.totpValid = some true ∧ r.firstUse = true) := by
  unfold obtainToken at h
  cases h1 : r.loginThrottleOk <;> simp [h1] at h
  cases h2 : r.method <;> simp [h2] at h
  cases h3 : r.fieldsOk <;> simp [h3] at h
  cases h4 : r.userThrottleOk <;> simp [h4] at h
  cases h5 : r.cred with
  | none => simp [h5] at h
  | some u =>
    cases h6 : r.mfaEnabled with
    | false =>
      simp [h5, h6] at h
      simp [h]
    | true =>
      cases h7 : r.codeGiven <;> simp [h5, h6, h7] at h
      cases h8 : r.hasTotp <;> simp [h8] at h
      cases h9 : r.totpValid with
      | none => simp [h9] at h
      | some v =>
        cases v <;> cases h10 : r.firstUse <;> simp [h9, h10] at h
        simp [h]

/-- **Main theorem 4 (throttle before password).** A request over one of the two limits is
answered without looking at the password result: the answer does not depend on `cred`. -/
theorem throttled_before_password (r : TokReq) (c : Option Nat)
    (h : r.loginThrottleOk = false ∨ (r.method = .post ∧ r.fieldsOk = true ∧ r.userThrottleOk = false)) :
    obtainToken { r with cred := c } = .throttled := by
  rcases h with h | ⟨h1, h2, h3⟩
  · simp [obtainToken, h]
  · simp [obtainToken, h1, h2, h3]

/-! ## 3. Sliding-window throttle (`throttle.rs: decide`) -/

/-- An entry is still inside the window at `now`. The Rust loop drops `last <= now - duration`,
i.e. keeps `now < last + duration`. -/
def fresh (d now x : Nat) : Bool := decide (now < x + d)

/-- The loop `while let Some(last) = history.last() { if last <= now - d { pop } else break }`
on a history with the newest entry first: after the tail is done, the head is the last entry
exactly when nothing of the tail is left. -/
def prune (d now : Nat) : List Nat → List Nat
  | [] => []
  | x :: xs =>
    match prune d now xs with
    | [] => if x + d ≤ now then [] else [x]
    | y :: ys => x :: y :: ys

/-- `decide(history, rate, now)`: `none` = throttled (nothing is written), `some h` = allowed
with the new history. `n = rate.num_requests`, `d = rate.duration`. -/
def allow (history : List Nat) (n d now : Nat) : Option (List Nat) :=
  if (prune d now history).length ≥ n then none else some (now :: prune d now history)

/-- Newest first. -/
def Desc (l : List Nat) : Prop := List.Pairwise (fun a b => b ≤ a) l

theorem prune_eq_filter (d now : Nat) : ∀ l, Desc l → prune d now l = l.filter (fresh d now)
  | [], _ => rfl
  | x :: xs, h => by
    have hx : ∀ y ∈ xs, y ≤ x := (List.pairwise_cons.mp h).1
    have ih := prune_eq_filter d now xs (List.pairwise_cons.mp h).2
    cases hp : prune d now xs with
    | nil =>
      rw [hp] at ih
      by_cases hold : x + d ≤ now
      · have hf : fresh d now x = false := by simp [fresh]; omega
        simp [prune, hp, hold, hf, ← ih]
      · have hf : fresh d now x = true := by simp [fresh]; omega
        simp [prune, hp, hold, hf, ← ih]
    | cons y ys =>
      have hy : y ∈ xs.filter (fresh d now) := by rw [← ih, hp]; simp
      have hy2 := List.mem_filter.mp hy
      have hxy := hx y hy2.1
      have hfy : now < y + d := by simpa [fresh] using hy2.2
      have hf : fresh d now x = true := by simp [fresh]; omega
      rw [hp] at ih
      simp [prune, hp, hf, ← ih]

/-- Stored history and (only for the proof) the list of all accepted request times. -/
structure St where
  hist : List Nat
  acc : List Nat

/-- One request at time `now`. -/
def stepT (n d : Nat) (s : St) (now : Nat) : St :=
  match allow s.hist n d now with
  | some h' => ⟨h', now :: s.acc⟩
  | none => s

/-- Invariant: the history is ordered, not newer than `last`, and for every later time it
holds exactly the accepted requests that are still inside the window. -/
def J (d : Nat) (s : St) (last : Nat) : Prop :=
  Desc s.hist ∧ (∀ x ∈ s.hist, x ≤ last) ∧
  ∀ t, last ≤ t → s.hist.filter (fresh d t) = s.acc.filter (fresh d t)

theorem J_mono (d : Nat) (s : St) (a b : Nat) (h : J d s a) (hab : a ≤ b) : J d s b :=
  ⟨h.1, fun x hx => Nat.le_trans (h.2.1 x hx) hab, fun t ht => h.2.2 t (Nat.le_trans hab ht)⟩

theorem J_step (n d : Nat) (s : St) (last now : Nat) (h : J d s last) (hle : last ≤ now) :
    J d (stepT n d s now) now := by
  obtain ⟨hd, hb, hg⟩ := h
  unfold stepT allow
  by_cases hfull : (prune d now s.hist).length ≥ n
  · simp only [hfull, ↓reduceIte]
    exact J_mono d s last now ⟨hd, hb, hg⟩ hle
  · simp only [hfull, ↓reduceIte]
    rw [prune_eq_filter d now s.hist hd]
    refine ⟨?_, ?_, ?_⟩
    · apply List.pairwise_cons.mpr
      refine ⟨?_, List.Pairwise.filter _ hd⟩
      intro y hy
      exact Nat.le_trans (hb y (List.mem_filter.mp hy).1) hle
    · intro x hx
      rcases List.mem_cons.mp hx with hx | hx
      · omega
      · exact Nat.le_trans (hb x (List.mem_filter.mp hx).1) hle
    · intro t ht
      have e : (s.hist.filter (fresh d now)).filter (fresh d t) = s.hist.filter (fresh d t) := by
        rw [List.filter_filter]
        apply List.filter_congr
        intro x _
        simp only [fresh]
        by_cases hx : t < x + d
        · have : now < x + d := by omega
          simp [hx, this]
        · simp [hx]
      simp only [List.filter_cons, e, hg t (Nat.le_trans hle ht)]

theorem J_run (n d : Nat) : ∀ (ts : List Nat) (s : St) (last B : Nat), J d s last →
    List.Pairwise (fun a b => a ≤ b) (last :: ts) → (∀ t ∈ ts, t ≤ B) → last ≤ B →
    J d (ts.foldl (stepT n d) s) B
  | [], s, last, B, h, _, _, hB => J_mono d s last B h hB
  | t :: ts, s, last, B, h, hs, hb, _ => by
    have hs' := List.pairwise_cons.mp hs
    have hlt : last ≤ t := hs'.1 t (by simp)
    exact J_run n d ts (stepT n d s t) t B (J_step n d s last t h hlt) hs'.2
      (fun x hx => hb x (by simp [hx])) (hb t (by simp))

/-- **Main theorem 5 (sliding window).** Start with an empty history and let requests arrive
at the non-decreasing times `ts`. If a further request at `now` is allowed, then fewer than
`n` of all requests accepted so far lie inside the last `d` seconds. So never more than `n`
requests are accepted within any window of `d` seconds. -/
theorem sliding_window (n d : Nat) (ts : List Nat) (now : Nat)
    (hsorted : List.Pairwise (fun a b => a ≤ b) ts) (hnow : ∀ t ∈ ts, t ≤ now)
    (hallow : allow (ts.foldl (stepT n d) ⟨[], []⟩).hist n d now ≠ none) :
    ((ts.foldl (stepT n d) ⟨[], []⟩).acc.filter (fresh d now)).length < n := by
  have h0 : J d ⟨[], []⟩ 0 := ⟨List.Pairwise.nil, by simp, by simp⟩
  have hJ := J_run n d ts ⟨[], []⟩ 0 now h0
    (List.pairwise_cons.mpr ⟨fun _ _ => Nat.zero_le _, hsorted⟩) hnow (Nat.zero_le _)
  obtain ⟨hd, _, hg⟩ := hJ
  unfold allow at hallow
  by_cases hfull : (prune d now (ts.foldl (stepT n d) ⟨[], []⟩).hist).length ≥ n
  · simp [hfull] at hallow
  · rw [prune_eq_filter d now _ hd, hg now (Nat.le_refl _)] at hfull
    omega

/-! ## 4. Accounts: staff and superuser flags (`users.rs`, `http.rs`) -/

/-- What a request can carry for one boolean field. `blank`: the empty string of a form;
`invalid`: present but not a boolean (also JSON null); `valid b`: `drf_bool` gives `b`. -/
inductive Raw where
  | absent | blank | invalid
  | valid (b : Bool)
  deriving DecidableEq, Repr

/-- `requested_bool`: `None` = not provided or invalid. -/
def requestedBool : Raw → Option Bool
  | .valid b => some b
  | _ => none

/-- `get_value(.., bool_field)` followed by the loop in `validate_user`: outer `none` = 400;
`some none` = the column is not written; `some (some b)` = `b` is written. A form request that
is not partial turns a missing boolean into `false`. -/
def validatedBool (isForm isPartial : Bool) : Raw → Option (Option Bool)
  | .absent => if isForm && !isPartial then some (some false) else some none
  | .blank => if isForm then some none else none
  | .invalid => none
  | .valid b => some (some b)

/-- `update_guard`: `true` = 403. -/
def updateGuard (meSuperuser targetSuperuser targetStaff : Bool) (wantSuperuser wantStaff : Option Bool) : Bool :=
  if meSuperuser then false
  else if targetSuperuser then true
  else if (match wantSuperuser with | some b => b != targetSuperuser | none => false) then true
  else if (match wantStaff with | some b => b != targetStaff | none => false) then true
  else false

/-- `effective_flags` for one flag: the raw request value, else the validated value. -/
def effective (requested validated : Option Bool) : Option Bool := requested.or validated

/-- The flag part of the fixed `update_impl` from validation on. `locked*` is the row state
read under `FOR UPDATE`. Result: `none` = rejected (400/403), `some (superuser, staff)` = the
flags of the row after the write. -/
def updateFlags (meSuperuser lockedSuperuser lockedStaff isForm isPartial : Bool) (rawSuperuser rawStaff : Raw) :
    Option (Bool × Bool) :=
  match validatedBool isForm isPartial rawSuperuser, validatedBool isForm isPartial rawStaff with
  | some vs, some vst =>
    if updateGuard meSuperuser lockedSuperuser lockedStaff
        (effective (requestedBool rawSuperuser) vs) (effective (requestedBool rawStaff) vst) then none
    else some (vs.getD lockedSuperuser, vst.getD lockedStaff)
  | _, _ => none

/-- **Main theorem 6 (no change of rank by a non-superuser).** Whatever a non-superuser sends
to `PUT/PATCH /api/users/{id}/` — JSON or form, full or partial, fields present, missing or
malformed — an accepted update never touches a superuser account and leaves both the superuser
flag and the staff flag exactly as they were under the row lock. -/
theorem update_flags_sound (lockedSuperuser lockedStaff isForm isPartial : Bool) (rawSuperuser rawStaff : Raw)
    (s st : Bool)
    (h : updateFlags false lockedSuperuser lockedStaff isForm isPartial rawSuperuser rawStaff = some (s, st)) :
    lockedSuperuser = false ∧ s = lockedSuperuser ∧ st = lockedStaff := by
  cases rawSuperuser with
  | absent | blank | invalid =>
    cases rawStaff with
    | absent | blank | invalid =>
      cases lockedSuperuser <;> cases lockedStaff <;> cases isForm <;> cases isPartial <;>
        simp [updateFlags, validatedBool, updateGuard, effective, requestedBool] at h ⊢ <;>
        simp [h]
    | valid b =>
      cases b <;> cases lockedSuperuser <;> cases lockedStaff <;> cases isForm <;> cases isPartial <;>
        simp [updateFlags, validatedBool, updateGuard, effective, requestedBool] at h ⊢ <;>
        simp [h]
  | valid a =>
    cases rawStaff with
    | absent | blank | invalid =>
      cases a <;> cases lockedSuperuser <;> cases lockedStaff <;> cases isForm <;> cases isPartial <;>
        simp [updateFlags, validatedBool, updateGuard, effective, requestedBool] at h ⊢ <;>
        simp [h]
    | valid b =>
      cases a <;> cases b <;> cases lockedSuperuser <;> cases lockedStaff <;> cases isForm <;> cases isPartial <;>
        simp [updateFlags, validatedBool, updateGuard, effective, requestedBool] at h ⊢ <;>
        simp [h]

/-- The flag part of `create`: a non-superuser asking for `true` gets 403; then validation
(never partial); a column without value is stored as `false`. -/
def createFlags (meSuperuser isForm : Bool) (rawSuperuser rawStaff : Raw) : Option (Bool × Bool) :=
  if !meSuperuser && (requestedBool rawSuperuser == some true) then none
  else if !meSuperuser && (requestedBool rawStaff == some true) then none
  else
    match validatedBool isForm false rawSuperuser, validatedBool isForm false rawStaff with
    | some vs, some vst => some (vs.getD false, vst.getD false)
    | _, _ => none

/-- **Main theorem 7.** An account created by a non-superuser is never superuser and never
staff. -/
theorem create_flags_sound (isForm : Bool) (rawSuperuser rawStaff : Raw) (s st : Bool)
    (h : createFlags false isForm rawSuperuser rawStaff = some (s, st)) : s = false ∧ st = false := by
  cases rawSuperuser with
  | absent | blank | invalid =>
    cases rawStaff with
    | absent | blank | invalid =>
      cases isForm <;> simp [createFlags, validatedBool, requestedBool] at h ⊢ <;> simp [h]
    | valid b =>
      cases b <;> cases isForm <;> simp [createFlags, validatedBool, requestedBool] at h ⊢ <;> simp [h]
  | valid a =>
    cases rawStaff with
    | absent | blank | invalid =>
      cases a <;> cases isForm <;> simp [createFlags, validatedBool, requestedBool] at h ⊢ <;> simp [h]
    | valid b =>
      cases a <;> cases b <;> cases isForm <;>
        simp [createFlags, validatedBool, requestedBool] at h ⊢ <;> simp [h]

/-! ## 5. Delegation of groups and permissions (`users.rs`, `groups.rs`) -/

/-- The acting account as the delegation checks read it; `perms` are its effective permissions
(direct and through groups). -/
structure Actor where
  active : Bool
  superuser : Bool
  groups : List Nat
  perms : List String

/-- `User::has_perm` (pl-authz). -/
def Actor.hasPerm (me : Actor) (p : String) : Bool :=
  if me.active = false then false else me.superuser || me.perms.contains p

/-- `groups_delegable(actor_groups, current, requested)`. -/
def groupsDelegable (actorGroups current requested : List Nat) : Bool :=
  requested.all (fun g => current.contains g || actorGroups.contains g)

/-- `permissions_delegable` / the loop in `check_delegation` on the result of the SQL query
"requested permissions the target does not have yet". -/
def permsDelegable (me : Actor) (current requested : List String) : Bool :=
  (requested.filter (fun p => !current.contains p)).all (fun p => me.hasPerm p)

/-- `check_delegation` for an account with the groups / direct permissions `curGroups` /
`curPerms`; `none` = the request does not set the list. -/
def checkDelegation (me : Actor) (curGroups : List Nat) (curPerms : List String)
    (groups : Option (List Nat)) (perms : Option (List String)) : Bool :=
  if me.superuser then true
  else
    (match groups with
      | some g => if g.isEmpty then true else groupsDelegable me.groups curGroups g
      | none => true) &&
    (match perms with
      | some p => if p.isEmpty then true else permsDelegable me curPerms p
      | none => true)

/-- m2m `.set()`: the list after the write. -/
def afterSet {α : Type} (cur : List α) (req : Option (List α)) : List α :=
  match req with
  | some l => l
  | none => cur

theorem groupsDelegable_iff (actorGroups current requested : List Nat) :
    groupsDelegable actorGroups current requested = true ↔
      ∀ g ∈ requested, g ∈ current ∨ g ∈ actorGroups := by
  simp [groupsDelegable]

theorem permsDelegable_iff (me : Actor) (current requested : List String) :
    permsDelegable me current requested = true ↔
      ∀ p ∈ requested, p ∈ current ∨ me.hasPerm p = true := by
  unfold permsDelegable
  rw [List.all_eq_true]
  constructor
  · intro h p hp
    by_cases hc : p ∈ current
    · exact Or.inl hc
    · exact Or.inr (h p (List.mem_filter.mpr ⟨hp, by simpa using hc⟩))
  · intro h p hp
    have hm := List.mem_filter.mp hp
    rcases h p hm.1 with hc | hh
    · have h2 := hm.2
      simp [hc] at h2
    · exact hh

/-- **Main theorem 8 (delegation for accounts).** After an update accepted for a non-superuser,
every group of the target account is one it already had or one the actor is a member of, and
every direct permission is one it already had or one the actor holds. -/
theorem delegation_sound (me : Actor) (curGroups : List Nat) (curPerms : List String)
    (groups : Option (List Nat)) (perms : Option (List String)) (hns : me.superuser = false)
    (h : checkDelegation me curGroups curPerms groups perms = true) :
    (∀ g ∈ afterSet curGroups groups, g ∈ curGroups ∨ g ∈ me.groups) ∧
    (∀ p ∈ afterSet curPerms perms, p ∈ curPerms ∨ me.hasPerm p = true) := by
  simp only [checkDelegation, hns, Bool.false_eq_true, ↓reduceIte, Bool.and_eq_true] at h
  obtain ⟨hg, hp⟩ := h
  refine ⟨?_, ?_⟩
  · intro g hmem
    cases groups with
    | none => exact Or.inl hmem
    | some l =>
      cases l with
      | nil => simp [afterSet] at hmem
      | cons a as =>
        have hg' : groupsDelegable me.groups curGroups (a :: as) = true := hg
        exact (groupsDelegable_iff _ _ _).mp hg' g hmem
  · intro p hmem
    cases perms with
    | none => exact Or.inl hmem
    | some l =>
      cases l with
      | nil => simp [afterSet] at hmem
      | cons a as =>
        have hp' : permsDelegable me curPerms (a :: as) = true := hp
        exact (permsDelegable_iff _ _ _).mp hp' p hmem

/-- The permission part of the fixed `groups.create` / `groups.update`:
`check_permission_delegation`, then `set_group_permissions`. `none` = 403. -/
def groupUpdate (me : Actor) (curPerms : List String) (perms : Option (List String)) : Option (List String) :=
  if me.superuser then some (afterSet curPerms perms)
  else
    match perms with
    | some p =>
      if p.isEmpty then some p
      else if permsDelegable me curPerms p then some p else none
    | none => some curPerms

/-- **Main theorem 9 (delegation for groups).** After a group change accepted for a
non-superuser, every permission of the group is one it already had or one the actor holds. In
particular an actor who is a member of the group (and so already has what the group had) holds
no permission afterwards that it did not hold before: changing a group is not a way to gain
rights. -/
theorem group_update_sound (me : Actor) (curPerms : List String) (perms : Option (List String))
    (newPerms : List String) (hns : me.superuser = false)
    (h : groupUpdate me curPerms perms = some newPerms) :
    (∀ p ∈ newPerms, p ∈ curPerms ∨ me.hasPerm p = true) ∧
    ((∀ p ∈ curPerms, me.hasPerm p = true) → ∀ p ∈ newPerms, me.hasPerm p = true) := by
  have key : ∀ p ∈ newPerms, p ∈ curPerms ∨ me.hasPerm p = true := by
    intro p hmem
    simp only [groupUpdate, hns, Bool.false_eq_true, ↓reduceIte] at h
    cases perms with
    | none =>
      have e : curPerms = newPerms := Option.some.inj h
      subst e
      exact Or.inl hmem
    | some l =>
      cases l with
      | nil =>
        have e : [] = newPerms := Option.some.inj h
        subst e
        simp at hmem
      | cons a as =>
        by_cases hd : permsDelegable me curPerms (a :: as) = true
        · have h' : (if permsDelegable me curPerms (a :: as) = true then some (a :: as) else none) = some newPerms := h
          rw [hd] at h'
          have e : a :: as = newPerms := Option.some.inj h'
          subst e
          exact (permsDelegable_iff _ _ _).mp hd p hmem
        · have h' : (if permsDelegable me curPerms (a :: as) = true then some (a :: as) else none) = some newPerms := h
          simp [hd] at h'
  refine ⟨key, ?_⟩
  intro hall p hmem
  rcases key p hmem with hc | hp
  · exact hall p hc
  · exact hp

/-! ## Findings: the code before the fixes -/

namespace Finding

/-- B1. `update_impl` before the fix: the guard under the row lock saw only the raw request
values (`requested_bool`), not the values that were written. -/
def updateFlagsOld (meSuperuser lockedSuperuser lockedStaff isForm isPartial : Bool) (rawSuperuser rawStaff : Raw) :
    Option (Bool × Bool) :=
  match validatedBool isForm isPartial rawSuperuser, validatedBool isForm isPartial rawStaff with
  | some vs, some vst =>
    if updateGuard meSuperuser lockedSuperuser lockedStaff (requestedBool rawSuperuser) (requestedBool rawStaff) then none
    else some (vs.getD lockedSuperuser, vst.getD lockedStaff)
  | _, _ => none

/-- B1: a non-superuser sends a form-encoded PUT without `is_staff` to a staff account. The
old code accepted it and cleared the staff flag ("Staff status can only be changed by a
superuser" was not enforced); the fixed code rejects the request. -/
theorem staff_flag_removed_by_form_put :
    updateFlagsOld false false true true false .absent .absent = some (false, false) ∧
    updateFlags false false true true false .absent .absent = none := by
  decide

/-- B2. `groups.create` / `groups.update` before the fix: no delegation check, the requested
permissions are simply set. -/
def groupUpdateOld (_me : Actor) (curPerms : List String) (perms : Option (List String)) : Option (List String) :=
  some (afterSet curPerms perms)

/-- B2: an account that is no superuser and holds only `auth.change_group` gave a group (its
own, for example) a permission it does not hold itself. The fixed code answers 403. -/
theorem group_permission_escalation :
    let me : Actor := ⟨true, false, [1], ["auth.change_group"]⟩
    groupUpdateOld me [] (some ["documents.delete_document"]) = some ["documents.delete_document"] ∧
    me.hasPerm "documents.delete_document" = false ∧
    groupUpdate me [] (some ["documents.delete_document"]) = none := by
  decide

end Finding

end PaperRustProof.AuthApi

#print axioms PaperRustProof.AuthApi.totp_window
#print axioms PaperRustProof.AuthApi.totp_code_single_use
#print axioms PaperRustProof.AuthApi.token_sound
#print axioms PaperRustProof.AuthApi.throttled_before_password
#print axioms PaperRustProof.AuthApi.sliding_window
#print axioms PaperRustProof.AuthApi.update_flags_sound
#print axioms PaperRustProof.AuthApi.create_flags_sound
#print axioms PaperRustProof.AuthApi.delegation_sound
#print axioms PaperRustProof.AuthApi.group_update_sound
#print axioms PaperRustProof.AuthApi.Finding.staff_flag_removed_by_form_put
#print axioms PaperRustProof.AuthApi.Finding.group_permission_escalation
