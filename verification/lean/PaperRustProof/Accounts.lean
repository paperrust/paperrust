/-
PaperRust — machine-checked model of `crates/pl-accounts`.

Rust code modelled (same order of checks and branches as the source):

* `ratelimit.rs`  `apply_rate`, the write rule of `consume` (store only when allowed and not a
                  dry run), `client_ip` (proxy-count indexing)
* `flow.rs`       `perform_login`, `resume_login` (stage loop over `STAGES`), `peek_login`
                  (timeout), `Login::password_unchanged`, `int_to_base36`, `base36_to_int`
* `views.rs`      `mfa_view` (order of the checks), `clean_code`, `validate_recovery_code`
                  (seed branch), `recovery_state`
* `reset.rs`      `check_token`, `recovery_address_valid`

Assumptions of the model (not proved here):

* Cache and database are modelled as values: a rate-limit history is a list, the
  `mfa_authenticator` rows are a list, `used_mask` is a natural number.
* Time is counted in whole seconds (Rust: `f64` / `i64`) and request times do not go
  backwards.
* HMAC (reset token, session hash), TOTP and the comparison of a recovery code
  (`compare_user_code`) are black boxes; `constant_time_eq` is equality.
* `mask & (1 << i) != 0` is `Nat.testBit mask i`.
* `clean_client_ip` is the identity; addresses are numbers and `0` is the empty string.
-/

namespace PaperRustProof.Accounts

/-! ## 1. Rate limit (`ratelimit.rs: apply_rate`, `consume`) -/

/-- An entry is still inside the window at `now` (the loop drops `t <= now - duration`). -/
def fresh (d now x : Nat) : Bool := decide (now < x + d)

/-- The loop `while history.last().is_some_and(|t| t <= now - d) { pop }` on a history with the
newest entry first: after the tail is done, the head is the last entry exactly when nothing of
the tail is left. -/
def prune (d now : Nat) : List Nat → List Nat
  | [] => []
  | x :: xs =>
    match prune d now xs with
    | [] => if x + d ≤ now then [] else [x]
    | y :: ys => x :: y :: ys

/-- `apply_rate(history, now, rate, dry_run)` → `(allowed, history)`; `n = rate.amount`. -/
def applyRate (history : List Nat) (now n d : Nat) (dry : Bool) : Bool × List Nat :=
  let h := prune d now history
  let allowed := decide (h.length < n)
  (allowed, if allowed && !dry then now :: h else h)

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

/-- Stored history and (only for the proof) the list of all consumed request times. -/
structure St where
  hist : List Nat
  acc : List Nat

/-- One `consume` for one rate at time `ev.1` (`ev.2` = dry run): `update_history` writes the
new history only when the request is allowed and not a dry run. -/
def stepR (n d : Nat) (s : St) (ev : Nat × Bool) : St :=
  if (applyRate s.hist ev.1 n d ev.2).1 && !ev.2 then ⟨(applyRate s.hist ev.1 n d ev.2).2, ev.1 :: s.acc⟩
  else s

/-- Invariant: the history is ordered, not newer than `last`, and for every later time it
holds exactly the consumed requests that are still inside the window. -/
def J (d : Nat) (s : St) (last : Nat) : Prop :=
  Desc s.hist ∧ (∀ x ∈ s.hist, x ≤ last) ∧
  ∀ t, last ≤ t → s.hist.filter (fresh d t) = s.acc.filter (fresh d t)

theorem J_mono (d : Nat) (s : St) (a b : Nat) (h : J d s a) (hab : a ≤ b) : J d s b :=
  ⟨h.1, fun x hx => Nat.le_trans (h.2.1 x hx) hab, fun t ht => h.2.2 t (Nat.le_trans hab ht)⟩

theorem J_step (n d : Nat) (s : St) (last : Nat) (ev : Nat × Bool) (h : J d s last) (hle : last ≤ ev.1) :
    J d (stepR n d s ev) ev.1 := by
  obtain ⟨hd, hb, hg⟩ := h
  unfold stepR
  by_cases hc : ((applyRate s.hist ev.1 n d ev.2).1 && !ev.2) = true
  · have hc' : (decide ((prune d ev.1 s.hist).length < n) && !ev.2) = true := hc
    simp only [hc, ↓reduceIte]
    simp only [applyRate, hc', ↓reduceIte]
    rw [prune_eq_filter d ev.1 s.hist hd]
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
      have e : (s.hist.filter (fresh d ev.1)).filter (fresh d t) = s.hist.filter (fresh d t) := by
        rw [List.filter_filter]
        apply List.filter_congr
        intro x _
        simp only [fresh]
        by_cases hx : t < x + d
        · have : ev.1 < x + d := by omega
          simp [hx, this]
        · simp [hx]
      simp only [List.filter_cons, e, hg t (Nat.le_trans hle ht)]
  · simp only [hc]
    exact J_mono d s last ev.1 ⟨hd, hb, hg⟩ hle

theorem J_run (n d : Nat) : ∀ (evs : List (Nat × Bool)) (s : St) (last B : Nat), J d s last →
    List.Pairwise (fun a b : Nat × Bool => a.1 ≤ b.1) evs → (∀ e ∈ evs, last ≤ e.1 ∧ e.1 ≤ B) → last ≤ B →
    J d (evs.foldl (stepR n d) s) B
  | [], s, last, B, h, _, _, hB => J_mono d s last B h hB
  | e :: es, s, last, B, h, hs, hb, _ => by
    have hs' := List.pairwise_cons.mp hs
    have he := hb e (by simp)
    exact J_run n d es (stepR n d s e) e.1 B (J_step n d s last e h he.1) hs'.2
      (fun x hx => ⟨hs'.1 x hx, (hb x (by simp [hx])).2⟩) he.2

/-- **Main theorem 1 (rate limit).** Start with an empty history and let requests (real or dry
runs) arrive at non-decreasing times. If a further request at `now` is allowed, then fewer than
`n` of the units consumed so far lie inside the last `d` seconds. So one rate never lets more
than `n` units through within any window of `d` seconds, and dry runs consume nothing. -/
theorem rate_limit_window (n d : Nat) (evs : List (Nat × Bool)) (now : Nat) (dry : Bool)
    (hsorted : List.Pairwise (fun a b : Nat × Bool => a.1 ≤ b.1) evs) (hnow : ∀ e ∈ evs, e.1 ≤ now)
    (hallow : (applyRate (evs.foldl (stepR n d) ⟨[], []⟩).hist now n d dry).1 = true) :
    ((evs.foldl (stepR n d) ⟨[], []⟩).acc.filter (fresh d now)).length < n ∧
    ∀ (s : St) (t : Nat), stepR n d s (t, true) = s := by
  have h0 : J d ⟨[], []⟩ 0 := ⟨List.Pairwise.nil, by simp, by simp⟩
  have hJ := J_run n d evs ⟨[], []⟩ 0 now h0 hsorted (fun e he => ⟨Nat.zero_le _, hnow e he⟩) (Nat.zero_le _)
  obtain ⟨hd, _, hg⟩ := hJ
  refine ⟨?_, ?_⟩
  · have h1 : decide ((prune d now (evs.foldl (stepR n d) ⟨[], []⟩).hist).length < n) = true := hallow
    rw [prune_eq_filter d now _ hd, hg now (Nat.le_refl _)] at h1
    simpa using h1
  · intro s t
    simp [stepR]

/-! ## 2. Client address behind proxies (`ratelimit.rs: client_ip`) -/

/-- `client_ip` without a trusted header: `xff` are the comma-separated entries of
`X-Forwarded-For` (if the header is present), `count` the configured number of trusted
proxies. `none` = `Err(BadProxyCount)`; `some r` = the address used (`r = none`: unknown). -/
def clientIp (count : Nat) (xff : Option (List Nat)) (remote : Option Nat) : Option (Option Nat) :=
  match xff with
  | some ips =>
    if count > 0 then
      if ips.length < count then none
      else
        match ips[ips.length - count]? with
        | some ip => if ip != 0 then some (some ip) else some remote
        | none => some remote
    else some remote
  | none => some remote

/-- **Main theorem 2 (address behind proxies).** (a) Without configured proxies the header is
ignored: the address is the TCP peer. (b) With `count` proxies the entry `count` places from
the right is used — always inside the list — and entries a client puts in front of the header
do not change the result. (c) A header with fewer entries than proxies is an error, not a
fallback. -/
theorem client_ip_sound (count : Nat) (chain forged : List Nat) (remote : Option Nat) :
    (∀ xff, clientIp 0 xff remote = some remote) ∧
    (0 < count → count ≤ chain.length →
        clientIp count (some (forged ++ chain)) remote = clientIp count (some chain) remote ∧
        chain.length - count < chain.length) ∧
    (chain.length < count → clientIp count (some chain) remote = none) := by
  refine ⟨?_, ?_, ?_⟩
  · intro xff
    cases xff <;> simp [clientIp]
  · intro hc hl
    refine ⟨?_, by omega⟩
    have e1 : ¬ ((forged ++ chain).length < count) := by simp; omega
    have e2 : ¬ (chain.length < count) := by omega
    have e3 : (forged ++ chain)[(forged ++ chain).length - count]? = chain[chain.length - count]? := by
      rw [List.getElem?_append_right (by simp; omega)]
      congr 1
      simp
      omega
    simp only [clientIp, hc, ↓reduceIte, e1, e2, e3]
  · intro h
    have hc : count > 0 := by omega
    simp [clientIp, hc, h]

/-! ## 3. Login stages (`flow.rs`) and the second factor (`views.rs`) -/

inductive Stage where
  | loginByCode | verifyPhone | verifyEmail | mfaAuthenticate
  deriving DecidableEq, Repr

/-- `STAGES`, in the order of the loop. -/
def stages : List Stage := [.loginByCode, .verifyPhone, .verifyEmail, .mfaAuthenticate]

inductive Outcome where
  | loggedIn            -- `auth::login` was called
  | toMfa               -- login parked, redirect to the code page
  | toVerifyEmail       -- login parked, redirect to "confirm your address"
  | inactive            -- redirect to `account_inactive`
  | toLogin             -- back to the first factor (nothing pending / not applicable)
  | restart             -- parked login discarded (password changed)
  | notAllowed          -- 405
  | form                -- the code page (again), nobody is logged in
  deriving DecidableEq, Repr

/-- The loop of `resume_login` over the remaining stages. `handled k`: the stage is marked as
handled in the parked login; `mfaApplies`: `mfa_stage_applies`; `mustVerify`: verification is
mandatory and the account has no verified address. -/
def resumeLoop (handled : Stage → Bool) (mfaApplies mustVerify : Bool) : List Stage → Outcome
  | [] => .loggedIn
  | k :: ks =>
    if handled k then resumeLoop handled mfaApplies mustVerify ks
    else if k = .mfaAuthenticate ∧ mfaApplies = true then .toMfa
    else if k = .verifyEmail ∧ mustVerify = true then .toVerifyEmail
    else resumeLoop handled mfaApplies mustVerify ks

/-- `resume_login`. -/
def resumeLogin (handled : Stage → Bool) (mfaApplies mustVerify : Bool) : Outcome :=
  resumeLoop handled mfaApplies mustVerify stages

/-- `perform_login` after the first factor: nothing is handled yet. -/
def performLogin (active mfaApplies mustVerify : Bool) : Outcome :=
  if active = false then .inactive else resumeLogin (fun _ => false) mfaApplies mustVerify

theorem resume_sound (handled : Stage → Bool) (mfaApplies mustVerify : Bool)
    (h : resumeLogin handled mfaApplies mustVerify = .loggedIn) :
    (mfaApplies = true → handled .mfaAuthenticate = true) ∧
    (mustVerify = true → handled .verifyEmail = true) := by
  unfold resumeLogin stages at h
  cases h1 : handled .loginByCode <;> cases h2 : handled .verifyPhone <;>
    cases h3 : handled .verifyEmail <;> cases h4 : handled .mfaAuthenticate <;>
    cases mfaApplies <;> cases mustVerify <;>
    simp [resumeLoop, h1, h2, h3, h4] at h ⊢

/-- **Main theorem 3 (first factor is not enough).** After a correct password the session is
logged in only if the account is active, needs no second factor and does not wait for a
mandatory e-mail confirmation. -/
theorem perform_login_sound (active mfaApplies mustVerify : Bool)
    (h : performLogin active mfaApplies mustVerify = .loggedIn) :
    active = true ∧ mfaApplies = false ∧ mustVerify = false := by
  unfold performLogin at h
  cases active with
  | false => simp at h
  | true =>
    have hs := resume_sound (fun _ => false) mfaApplies mustVerify (by simpa using h)
    cases mfaApplies <;> cases mustVerify <;> simp at hs ⊢

/-- One row of `mfa_authenticator` as `clean_code` sees it: does the typed code pass this row
(TOTP: valid now and first use; recovery codes: an unused code)? -/
abbrev RowOk := Bool

/-- `clean_code`: the failed-login limit is consumed first; only then the rows are tried in
order. `true` = a row accepted the code. -/
def cleanCode (limitOk : Bool) (rows : List RowOk) : Bool :=
  if limitOk = false then false else rows.any (fun ok => ok)

/-- What `mfa_view` reads, in the order it reads it. -/
structure MfaReq where
  userLoggedIn : Bool          -- `ctx.user.is_some()`
  pending : Bool               -- `peek_login` found a parked login with a known account …
  age : Nat                    -- … its age in seconds (`now - initiated_at`)
  currentIsMfa : Bool          -- `login.current() == "mfa_authenticate"`
  mfaRequired : Bool           -- `mfa_required`
  passwordUnchanged : Bool     -- `Login::password_unchanged`
  methodOk : Bool              -- GET / HEAD / POST
  isPost : Bool
  codeGiven : Bool             -- POST field `code` present and not empty
  limitOk : Bool
  rows : List RowOk
  handled : Stage → Bool       -- stages handled in the parked login
  mustVerify : Bool

/-- `peek_login`: a parked login older than `LOGIN_TIMEOUT` (900 s) is discarded. -/
def peekLogin (pending : Bool) (age : Nat) : Bool := pending && !decide (age > 900)

/-- `mfa_view`. After a correct code the MFA stage is marked as handled and `resume_login`
runs with the remaining stages (`mfa_stage_applies` is not asked again for a handled stage). -/
def mfaView (r : MfaReq) : Outcome :=
  if r.userLoggedIn then .toLogin
  else if peekLogin r.pending r.age = false || r.currentIsMfa = false then .toLogin
  else if r.mfaRequired = false then .toLogin
  else if r.passwordUnchanged = false then .restart
  else if r.methodOk = false then .notAllowed
  else if r.isPost && r.codeGiven then
    if cleanCode r.limitOk r.rows then
      resumeLogin (fun k => if k = .mfaAuthenticate then true else r.handled k) true r.mustVerify
    else .form
  else .form

/-- **Main theorem 4 (second factor).** The code page logs a session in only if a login is
parked there, it is not older than 900 s, the account still requires MFA, the password is the
one the first factor checked, the failed-login limit let the attempt through, one of the
account's authenticators accepted the code, and no mandatory e-mail confirmation is open. -/
theorem mfa_view_sound (r : MfaReq) (h : mfaView r = .loggedIn) :
    r.userLoggedIn = false ∧ r.pending = true ∧ r.age ≤ 900 ∧ r.currentIsMfa = true ∧
    r.mfaRequired = true ∧ r.passwordUnchanged = true ∧ r.isPost = true ∧ r.codeGiven = true ∧
    r.limitOk = true ∧ (∃ ok ∈ r.rows, ok = true) ∧
    (r.mustVerify = true → r.handled .verifyEmail = true) := by
  unfold mfaView at h
  cases h1 : r.userLoggedIn <;> simp [h1] at h
  cases h2 : peekLogin r.pending r.age <;> simp [h2] at h
  cases h3 : r.currentIsMfa <;> simp [h3] at h
  cases h4 : r.mfaRequired <;> simp [h4] at h
  cases h5 : r.passwordUnchanged <;> simp [h5] at h
  cases h6 : r.methodOk <;> simp [h6] at h
  cases h7 : r.isPost <;> simp [h7] at h
  cases h8 : r.codeGiven <;> simp [h8] at h
  cases h9 : cleanCode r.limitOk r.rows <;> simp [h9] at h
  have hp : r.pending = true ∧ r.age ≤ 900 := by
    unfold peekLogin at h2
    cases hpd : r.pending <;> simp [hpd] at h2
    exact ⟨rfl, h2⟩
  have hc : r.limitOk = true ∧ ∃ ok ∈ r.rows, ok = true := by
    unfold cleanCode at h9
    cases hl : r.limitOk <;> simp [hl] at h9
    exact ⟨rfl, by simpa using h9⟩
  have hs := resume_sound _ true r.mustVerify h
  refine ⟨rfl, hp.1, hp.2, rfl, rfl, rfl, rfl, rfl, hc.1, hc.2, ?_⟩
  intro hm
  have := hs.2 hm
  simpa using this

/-- `Login::password_unchanged`: the binding stored in the parked login against the current
session hash of the account. `none`: no binding stored; `some (some h)`: a string;
`some none`: something that is not a string. -/
def passwordUnchanged (binding : Option (Option Nat)) (currentHash : Nat) : Bool :=
  match binding with
  | none => true
  | some (some h) => h == currentHash
  | some none => false

/-- **Main theorem 5 (password change voids a parked login).** A parked login that carries a
binding (every login parked by `perform_login` does) continues only while the account's
session hash — which changes with the password — is the one that was bound. -/
theorem password_binding (binding : Option Nat) (currentHash : Nat)
    (h : passwordUnchanged (some binding) currentHash = true) : binding = some currentHash := by
  cases binding with
  | none => simp [passwordUnchanged] at h
  | some b => simpa [passwordUnchanged] using h

/-! ## 4. Recovery codes (`views.rs: validate_recovery_code`, `recovery_state`) -/

/-- The loop over the generated codes: index of the first code whose bit is not set in
`mask` and that matches (`matches c` = `compare_user_code(code, c)`). -/
def findCode {α : Type} (matchCode : α → Bool) (mask : Nat) : Nat → List α → Option Nat
  | _, [] => none
  | i, c :: cs =>
    if mask.testBit i then findCode matchCode mask (i + 1) cs
    else if matchCode c then some i
    else findCode matchCode mask (i + 1) cs

/-- `validate_recovery_code` (seed branch) with `recovery_state`: a mask with bits beyond the
10 codes is a damaged record and validates nothing. Result: the index used and the new mask. -/
def validateRecovery {α : Type} (matchCode : α → Bool) (mask : Nat) (codes : List α) : Option (Nat × Nat) :=
  if mask >>> 10 ≠ 0 then none
  else
    match findCode matchCode mask 0 codes with
    | some i => some (i, mask ||| (1 <<< i))
    | none => none

theorem findCode_sound {α : Type} (matchCode : α → Bool) (mask : Nat) :
    ∀ (cs : List α) (i j : Nat), findCode matchCode mask i cs = some j →
      mask.testBit j = false ∧ i ≤ j ∧ j < i + cs.length ∧ ∃ c, cs[j - i]? = some c ∧ matchCode c = true
  | [], _, _, h => by simp [findCode] at h
  | c :: cs, i, j, h => by
    unfold findCode at h
    by_cases hb : mask.testBit i = true
    · simp only [hb, ↓reduceIte] at h
      obtain ⟨h1, h2, h3, c', h4, h5⟩ := findCode_sound matchCode mask cs (i + 1) j h
      refine ⟨h1, by omega, by simp; omega, c', ?_, h5⟩
      have e : j - i = (j - (i + 1)) + 1 := by omega
      rw [e, List.getElem?_cons_succ]
      exact h4
    · by_cases hm : matchCode c = true
      · simp only [hb, hm, ↓reduceIte, Option.some.injEq, Bool.false_eq_true] at h
        subst h
        exact ⟨by simpa using hb, Nat.le_refl _, by simp, c, by simp, hm⟩
      · simp only [hb, hm, ↓reduceIte, Bool.false_eq_true] at h
        obtain ⟨h1, h2, h3, c', h4, h5⟩ := findCode_sound matchCode mask cs (i + 1) j h
        refine ⟨h1, by omega, by simp; omega, c', ?_, h5⟩
        have e : j - i = (j - (i + 1)) + 1 := by omega
        rw [e, List.getElem?_cons_succ]
        exact h4

/-- **Main theorem 6 (a recovery code works once).** An accepted recovery code is one of the
stored codes, its bit was not set, and afterwards it is set: no later attempt — with this or
any other input — can be accepted through the same code again. A damaged mask accepts
nothing. -/
theorem recovery_code_single_use {α : Type} (matchCode : α → Bool) (mask : Nat) (codes : List α) (i mask' : Nat)
    (h : validateRecovery matchCode mask codes = some (i, mask')) :
    mask.testBit i = false ∧ (∃ c, codes[i]? = some c ∧ matchCode c = true) ∧ mask'.testBit i = true ∧
    ∀ (matchCode₂ : α → Bool) (j m : Nat),
      validateRecovery matchCode₂ mask' codes = some (j, m) → j ≠ i := by
  unfold validateRecovery at h
  by_cases hd : mask >>> 10 ≠ 0
  · simp [hd] at h
  · simp only [hd, ↓reduceIte] at h
    cases hf : findCode matchCode mask 0 codes with
    | none => simp [hf] at h
    | some k =>
      simp only [hf, Option.some.injEq, Prod.mk.injEq] at h
      obtain ⟨hk, hm⟩ := h
      subst hk
      obtain ⟨h1, _, _, c, h4, h5⟩ := findCode_sound matchCode mask codes 0 k hf
      have hbit : mask'.testBit k = true := by
        rw [← hm]
        simp [Nat.testBit_or, Nat.testBit_shiftLeft]
      refine ⟨h1, ⟨c, by simpa using h4, h5⟩, hbit, ?_⟩
      intro m2 j m hv
      unfold validateRecovery at hv
      by_cases hd2 : mask' >>> 10 ≠ 0
      · simp [hd2] at hv
      · simp only [hd2, ↓reduceIte] at hv
        cases hf2 : findCode m2 mask' 0 codes with
        | none => simp [hf2] at hv
        | some k2 =>
          simp only [hf2, Option.some.injEq, Prod.mk.injEq] at hv
          have hk2 := (findCode_sound m2 mask' codes 0 k2 hf2).1
          intro hji
          rw [hv.1, hji, hbit] at hk2
          exact Bool.noConfusion hk2

/-! ## 5. Password reset (`reset.rs`, `flow.rs`) -/

/-- `check_token`: exactly two parts around `-`; the first is a base-36 timestamp; the token
must equal the token recomputed for that timestamp (`macOk ts`, constant-time comparison);
then the age test with `PASSWORD_RESET_TIMEOUT = 259200`. -/
def checkToken (twoParts : Bool) (ts : Option Int) (macOk : Int → Bool) (now : Int) : Bool :=
  if twoParts = false then false
  else
    match ts with
    | none => false
    | some t => if macOk t = false then false else decide (now - t ≤ 259200)

/-- **Main theorem 7 (reset link).** A reset token is accepted only if it has the two-part
form, carries a readable timestamp, equals the server's token for exactly that timestamp, and
that timestamp is at most three days (259 200 s) old. -/
theorem check_token_sound (twoParts : Bool) (ts : Option Int) (macOk : Int → Bool) (now : Int)
    (h : checkToken twoParts ts macOk now = true) :
    twoParts = true ∧ ∃ t, ts = some t ∧ macOk t = true ∧ now ≤ t + 259200 := by
  unfold checkToken at h
  cases twoParts with
  | false => simp at h
  | true =>
    cases ts with
    | none => simp at h
    | some t =>
      cases hm : macOk t with
      | false => simp [hm] at h
      | true =>
        simp [hm] at h
        exact ⟨rfl, t, rfl, hm, by omega⟩

/-- The digit loop of `int_to_base36`, least significant digit first; `fuel` bounds the rounds. -/
def encFuel : Nat → Nat → List Nat
  | 0, _ => []
  | f + 1, n => if n = 0 then [] else n % 36 :: encFuel f (n / 36)

/-- `int_to_base36`: `n <= 0` gives the single digit 0; else the digits, most significant first. -/
def intToBase36 (n : Int) : List Nat :=
  if n ≤ 0 then [0] else (encFuel n.toNat n.toNat).reverse

def decLsb : List Nat → Nat
  | [] => 0
  | d :: ds => d + 36 * decLsb ds

/-- The value `from_str_radix(.., 36)` gives for a digit list (most significant first). -/
def base36ToInt (l : List Nat) : Nat := l.foldl (fun acc d => acc * 36 + d) 0

theorem decLsb_encFuel : ∀ (f n : Nat), n ≤ f → decLsb (encFuel f n) = n
  | 0, n, h => by
    have : n = 0 := by omega
    subst this; rfl
  | f + 1, n, h => by
    unfold encFuel
    split
    · next h0 => subst h0; rfl
    · next h0 =>
      have ih := decLsb_encFuel f (n / 36) (by omega)
      simp only [decLsb, ih]
      omega

theorem base36_reverse (l : List Nat) : base36ToInt l.reverse = decLsb l := by
  induction l with
  | nil => rfl
  | cons d ds ih =>
    unfold base36ToInt at ih ⊢
    simp only [List.reverse_cons, List.foldl_append, List.foldl_cons, List.foldl_nil, ih, decLsb]
    omega

/-- **Main theorem 8 (timestamp in the reset link).** The timestamp written into a token is
read back unchanged for every time `n ≥ 0`; a non-positive value is written as `0`. -/
theorem base36_round_trip (n : Int) (h : 0 ≤ n) : (base36ToInt (intToBase36 n) : Int) = n := by
  unfold intToBase36
  by_cases h0 : n ≤ 0
  · have : n = 0 := by omega
    subst this
    simp [base36ToInt]
  · simp only [h0, ↓reduceIte]
    rw [base36_reverse, decLsb_encFuel _ _ (Nat.le_refl _)]
    omega

/-- `recovery_address_valid(address, user_email, primary)`; `eq` is the case-insensitive
comparison, `emailEmpty` = the profile address is empty. -/
def recoveryAddressValid {α : Type} (eq : α → α → Bool) (emailEmpty : Bool) (address userEmail : α)
    (primary : Option α) : Bool :=
  if emailEmpty then false
  else eq address userEmail || (match primary with | some p => eq p userEmail | none => false)

/-- **Main theorem 9 (withdrawn addresses get no reset mail).** An address row counts for
password recovery only if the account has a profile address and the row is that address, or
the account's primary row still is. A row that differs from the profile address, on an account
whose primary row differs too (the address was replaced there), never counts. -/
theorem recovery_address_sound {α : Type} (eq : α → α → Bool) (emailEmpty : Bool) (address userEmail : α)
    (primary : Option α) :
    (recoveryAddressValid eq emailEmpty address userEmail primary = true →
        emailEmpty = false ∧ (eq address userEmail = true ∨ ∃ p, primary = some p ∧ eq p userEmail = true)) ∧
    (eq address userEmail = false → (∀ p, primary = some p → eq p userEmail = false) →
        recoveryAddressValid eq emailEmpty address userEmail primary = false) := by
  refine ⟨?_, ?_⟩
  · intro h
    unfold recoveryAddressValid at h
    cases emailEmpty with
    | true => simp at h
    | false =>
      refine ⟨rfl, ?_⟩
      cases primary with
      | none => left; simpa using h
      | some p =>
        cases ha : eq address userEmail with
        | true => exact Or.inl rfl
        | false => right; exact ⟨p, rfl, by simpa [ha] using h⟩
  · intro ha hp
    unfold recoveryAddressValid
    cases emailEmpty with
    | true => simp
    | false =>
      cases primary with
      | none => simp [ha]
      | some p => simp [ha, hp p rfl]

end PaperRustProof.Accounts

#print axioms PaperRustProof.Accounts.rate_limit_window
#print axioms PaperRustProof.Accounts.client_ip_sound
#print axioms PaperRustProof.Accounts.perform_login_sound
#print axioms PaperRustProof.Accounts.mfa_view_sound
#print axioms PaperRustProof.Accounts.password_binding
#print axioms PaperRustProof.Accounts.recovery_code_single_use
#print axioms PaperRustProof.Accounts.check_token_sound
#print axioms PaperRustProof.Accounts.base36_round_trip
#print axioms PaperRustProof.Accounts.recovery_address_sound
