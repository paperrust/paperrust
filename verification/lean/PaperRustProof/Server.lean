/-
  pl-server: route plan and switch-off, request body limit, access-log redaction, security
  headers, websocket admission, connection limit.

  Rust modelled (crates/pl-server/src):
  * routing.rs    `plan_with` (duplicate checks, unknown ids, `active`), the dispatch of
                  `build_router` as "the first active route that matches"
  * body.rs       `buffer_with` (the size decisions)
  * frontline.rs  `log_path`
  * django_mw.rs  `set_default`, `security_headers`, `finish_headers`
  * ws.rs         `status_socket` (who is admitted), `Live::still_valid`, `restrict_deleted`
  * serve.rs      `max_connections`

  Modelling assumptions:
  * Routes: ids, methods, normalised paths and spellings are abstract values with decidable
    equality; `wellFormed` stands for "id not empty and `validate_path` accepts the path".
    axum's matching is an arbitrary predicate on routes; the router only knows the active routes.
    Which of several overlapping patterns axum prefers is not modelled.
  * Body: the stream is the list of its frame sizes; time-outs and read errors are not modelled
    (they end the request without a body).
  * Log path: `strip i` is the first segment after secret prefix `i`, or `none` when the path does
    not start with that prefix or nothing follows it. At most one prefix matches a path (the
    three prefixes are not prefixes of one another).
  * Headers: a header map is a function from names to optional values. The middle part of
    `finish_headers` (version, language, `Vary`, CORS) is an arbitrary function `mid`.
  * Websocket: the session and device look-ups are inputs (`none` = no valid credential).
-/

namespace PaperRustProof.Server

/-! ## 1. Route plan: a route switched off is never served -/

structure Route (I M P S : Type) where
  id : I
  wellFormed : Bool
  method : M
  norm : P
  path : S

inductive Backend where
  | rust
  | django
  | off
deriving DecidableEq

def Route.key {I M P S : Type} (r : Route I M P S) : M × P := (r.method, r.norm)

def spLookup {P S : Type} [DecidableEq P] (sp : List (P × S)) (n : P) : Option S :=
  (sp.find? fun e => decide (e.1 = n)).map (·.2)

/-- The loop of `plan_with` (`true` = no error): ids unique, (method, normalised path) unique,
    one spelling per normalised path. -/
def check {I M P S : Type} [DecidableEq I] [DecidableEq M] [DecidableEq P] [DecidableEq S] :
    List (Route I M P S) → List I → List (M × P) → List (P × S) → Bool
  | [], _, _, _ => true
  | r :: rest, ids, mp, sp =>
    if r.wellFormed = false then false
    else if r.id ∈ ids then false
    else if r.key ∈ mp then false
    else
      match spLookup sp r.norm with
      | some p => if p ≠ r.path then false else check rest (r.id :: ids) (r.key :: mp) sp
      | none => check rest (r.id :: ids) (r.key :: mp) ((r.norm, r.path) :: sp)

/-- `plan_with`: `cfg` is `routes.toml` as a map, `keys` its keys, `absent k` says that `k` belongs
    to a module this build does not contain. `none` = start-up error. -/
def plan {I M P S : Type} [DecidableEq I] [DecidableEq M] [DecidableEq P] [DecidableEq S]
    (all : List (Route I M P S)) (cfg : I → Option Backend) (keys : List I) (absent : I → Bool) :
    Option (List (Route I M P S)) :=
  if check all [] [] [] = true ∧
      (keys.filter fun k => decide (k ∉ all.map (·.id)) && !absent k) = [] then
    some (all.filter fun r => decide (cfg r.id ≠ some .off))
  else none

theorem check_unique {I M P S : Type} [DecidableEq I] [DecidableEq M] [DecidableEq P] [DecidableEq S]
    (all : List (Route I M P S)) (ids : List I) (mp : List (M × P)) (sp : List (P × S))
    (h : check all ids mp sp = true) :
    (∀ r ∈ all, r.id ∉ ids ∧ r.key ∉ mp) ∧ (all.map (·.id)).Nodup ∧ (all.map (·.key)).Nodup := by
  induction all generalizing ids mp sp with
  | nil => simp
  | cons r rest ih =>
    simp only [check] at h
    split at h
    · cases h
    · split at h
      · cases h
      · split at h
        · cases h
        · rename_i _ hid hkey
          have hrest : ∃ sp', check rest (r.id :: ids) (r.key :: mp) sp' = true := by
            split at h
            · split at h
              · cases h
              · exact ⟨_, h⟩
            · exact ⟨_, h⟩
          obtain ⟨sp', hsp'⟩ := hrest
          obtain ⟨h1, h2, h3⟩ := ih _ _ _ hsp'
          refine ⟨?_, ?_, ?_⟩
          · intro x hx
            rcases List.mem_cons.mp hx with rfl | hx'
            · exact ⟨hid, hkey⟩
            · have := h1 x hx'
              exact ⟨fun hc => this.1 (List.mem_cons_of_mem _ hc), fun hc => this.2 (List.mem_cons_of_mem _ hc)⟩
          · rw [List.map_cons, List.nodup_cons]
            refine ⟨?_, h2⟩
            intro hmem
            obtain ⟨x, hx, hxe⟩ := List.mem_map.mp hmem
            exact (h1 x hx).1 (hxe ▸ List.mem_cons_self ..)
          · rw [List.map_cons, List.nodup_cons]
            refine ⟨?_, h3⟩
            intro hmem
            obtain ⟨x, hx, hxe⟩ := List.mem_map.mp hmem
            exact (h1 x hx).2 (hxe ▸ List.mem_cons_self ..)

theorem inj_of_nodup_map {α β : Type} (f : α → β) (l : List α) (h : (l.map f).Nodup) (a b : α)
    (ha : a ∈ l) (hb : b ∈ l) (hf : f a = f b) : a = b := by
  induction l with
  | nil => cases ha
  | cons x t ih =>
    rw [List.map_cons, List.nodup_cons] at h
    rcases List.mem_cons.mp ha with rfl | ha'
    · rcases List.mem_cons.mp hb with rfl | hb'
      · rfl
      · exact absurd (hf ▸ List.mem_map_of_mem hb') h.1
    · rcases List.mem_cons.mp hb with rfl | hb'
      · exact absurd (hf ▸ List.mem_map_of_mem ha') h.1
      · exact ih h.2 ha' hb'

/-- **Main theorem 1 (the plan mounts exactly the routes that are not switched off).** If the
    server starts, then: a route is mounted exactly when `routes.toml` does not say `off` for its
    id; no mounted route shares the id or the method-and-path of a route that is switched off
    (so nothing else stands in for it under the same pattern); route ids and method-and-path
    pairs are unique; and every key of `routes.toml` names an existing route (a misspelt id is a
    start-up error, it cannot silently leave a route on), except keys of modules that are not
    part of the build. -/
theorem plan_spec {I M P S : Type} [DecidableEq I] [DecidableEq M] [DecidableEq P] [DecidableEq S]
    (all active : List (Route I M P S)) (cfg : I → Option Backend) (keys : List I) (absent : I → Bool)
    (h : plan all cfg keys absent = some active) :
    (∀ r ∈ all, r ∈ active ↔ cfg r.id ≠ some .off) ∧
    (∀ a ∈ active, a ∈ all ∧ cfg a.id ≠ some .off) ∧
    (∀ r ∈ all, cfg r.id = some .off → ∀ a ∈ active, a.id ≠ r.id ∧ a.key ≠ r.key) ∧
    ((all.map (·.id)).Nodup ∧ (all.map (·.key)).Nodup) ∧
    (∀ k ∈ keys, (∃ r ∈ all, r.id = k) ∨ absent k = true) := by
  unfold plan at h
  split at h
  · rename_i hc
    obtain ⟨hcheck, hunknown⟩ := hc
    simp only [Option.some.injEq] at h
    subst h
    obtain ⟨_, hids, hkeys⟩ := check_unique all [] [] [] hcheck
    have hact : ∀ a, a ∈ all.filter (fun r => decide (cfg r.id ≠ some .off)) ↔ a ∈ all ∧ cfg a.id ≠ some .off := by
      intro a
      simp [List.mem_filter]
    refine ⟨?_, ?_, ?_, ⟨hids, hkeys⟩, ?_⟩
    · intro r hr
      rw [hact]
      exact ⟨fun h => h.2, fun h => ⟨hr, h⟩⟩
    · intro a ha
      exact (hact a).mp ha
    · intro r hr hoff a ha
      obtain ⟨ha1, ha2⟩ := (hact a).mp ha
      constructor
      · intro heq
        rw [heq] at ha2
        exact ha2 hoff
      · intro heq
        have := inj_of_nodup_map (·.key) all hkeys a r ha1 hr heq
        subst this
        exact ha2 hoff
    · intro k hk
      cases hab : absent k with
      | true => exact Or.inr rfl
      | false =>
        left
        have hnot : k ∉ keys.filter (fun k => decide (k ∉ all.map (·.id)) && !absent k) := by
          rw [hunknown]
          exact List.not_mem_nil
        have hin : k ∈ all.map (·.id) := by
          refine Classical.byContradiction fun hn => hnot ?_
          rw [List.mem_filter]
          exact ⟨hk, by simp [hn, hab]⟩
        obtain ⟨r, hr, hrid⟩ := List.mem_map.mp hin
        exact ⟨r, hr, hrid⟩
  · cases h

/-- **Main theorem 2 (a route that is switched off is never served).** Whatever the request and
    however the router matches: the handler it runs belongs to a route whose id is not `off`. -/
theorem off_route_never_served {I M P S : Type} [DecidableEq I] [DecidableEq M] [DecidableEq P] [DecidableEq S]
    (all active : List (Route I M P S)) (cfg : I → Option Backend) (keys : List I) (absent : I → Bool)
    (h : plan all cfg keys absent = some active) (sel : Route I M P S → Bool) (r : Route I M P S)
    (hserve : active.find? sel = some r) : cfg r.id ≠ some .off :=
  ((plan_spec all active cfg keys absent h).2.1 r (List.mem_of_find?_eq_some hserve)).2

/-! ## 2. Request body limit -/

inductive Buffered where
  | full (n : Nat)
  | tooLarge
deriving DecidableEq

/-- The loop of `buffer_with`: empty frames are skipped; `total += len; if total > limit`. -/
def bufLoop (limit : Nat) : List Nat → Nat → Buffered
  | [], t => .full t
  | f :: r, t => if f = 0 then bufLoop limit r t else if t + f > limit then .tooLarge else bufLoop limit r (t + f)

/-- `buffer_with`: `lower` is the lower bound of the size hint (`Content-Length`). -/
def buffer (limit lower : Nat) (frames : List Nat) : Buffered :=
  if lower > limit then .tooLarge else bufLoop limit frames 0

theorem bufLoop_spec (limit : Nat) (fs : List Nat) (t : Nat) (ht : t ≤ limit) :
    bufLoop limit fs t = if t + fs.sum ≤ limit then .full (t + fs.sum) else .tooLarge := by
  induction fs generalizing t with
  | nil => simp [bufLoop, ht]
  | cons f r ih =>
    have hs : (f :: r).sum = f + r.sum := List.sum_cons
    rw [hs]
    simp only [bufLoop]
    by_cases hf : f = 0
    · rw [ite_eq_left hf, ih t ht]
      subst hf
      simp
    · rw [ite_eq_right hf]
      by_cases hbig : t + f > limit
      · rw [ite_eq_left hbig, ite_eq_right (by omega)]
      · rw [ite_eq_right hbig, ih (t + f) (by omega)]
        simp only [Nat.add_assoc]

/-- **Main theorem 3 (the buffered body never exceeds the limit).** A body is handed on as a
    buffer exactly when its total size is within the limit, and then the buffer is the whole
    body; otherwise the request is refused, and at no point were more bytes kept than the limit
    (the frame that crosses it is not appended). -/
theorem body_bounded (limit lower : Nat) (frames : List Nat) :
    (∀ n, buffer limit lower frames = .full n → n = frames.sum ∧ n ≤ limit) ∧
    (lower ≤ limit → frames.sum ≤ limit → buffer limit lower frames = .full frames.sum) ∧
    (limit < frames.sum → buffer limit lower frames = .tooLarge) := by
  have hl := bufLoop_spec limit frames 0 (Nat.zero_le _)
  simp only [Nat.zero_add] at hl
  refine ⟨?_, ?_, ?_⟩
  · intro n hn
    unfold buffer at hn
    split at hn
    · cases hn
    · rw [hl] at hn
      split at hn
      · cases hn
        exact ⟨rfl, by assumption⟩
      · cases hn
  · intro h1 h2
    unfold buffer
    rw [ite_eq_right (by omega), hl, ite_eq_left h2]
  · intro h
    unfold buffer
    split
    · rfl
    · rw [hl, ite_eq_right (by omega)]

/-! ## 3. Access log: capability URLs -/

/-- `log_path`. Result `some i`: the line shows "prefix `i` + `<redacted>`"; `none`: the path as
    it is. `lits i` are the fixed sub-pages after prefix `i` that are not secrets. -/
def logPath {S : Type} [DecidableEq S] (strip : Nat → Option S) (lits : Nat → List S) : List Nat → Option Nat
  | [] => none
  | i :: r =>
    match strip i with
    | some seg => if seg ∈ lits i then none else some i
    | none => logPath strip lits r

/-- **Main theorem 4 (no capability key in the access log).** If a path continues after one of
    the secret prefixes with a segment that is not a fixed sub-page, the logged text is that
    prefix followed by `<redacted>`: it contains neither the segment nor anything after it. -/
theorem logPath_redacts {S : Type} [DecidableEq S] (strip : Nat → Option S) (lits : Nat → List S) (ps : List Nat)
    (i : Nat) (seg : S) (hi : i ∈ ps) (hs : strip i = some seg) (hlit : seg ∉ lits i)
    (honly : ∀ j ∈ ps, j ≠ i → strip j = none) : logPath strip lits ps = some i := by
  induction ps with
  | nil => cases hi
  | cons j r ih =>
    by_cases hj : j = i
    · subst hj
      simp [logPath, hs, hlit]
    · have hnone := honly j (List.mem_cons_self ..) hj
      simp only [logPath, hnone]
      rcases List.mem_cons.mp hi with rfl | hi'
      · exact absurd rfl hj
      · exact ih hi' (fun k hk => honly k (List.mem_cons_of_mem _ hk))

/-- The redacted line is the same for any two secrets behind the same prefix. -/
theorem logPath_independent {S : Type} [DecidableEq S] (strip strip' : Nat → Option S) (lits : Nat → List S)
    (ps : List Nat) (i : Nat) (seg seg' : S) (hi : i ∈ ps) (hs : strip i = some seg) (hs' : strip' i = some seg')
    (hlit : seg ∉ lits i) (hlit' : seg' ∉ lits i) (honly : ∀ j ∈ ps, j ≠ i → strip j = none)
    (honly' : ∀ j ∈ ps, j ≠ i → strip' j = none) : logPath strip lits ps = logPath strip' lits ps := by
  rw [logPath_redacts strip lits ps i seg hi hs hlit honly, logPath_redacts strip' lits ps i seg' hi hs' hlit' honly']

/-! ## 4. Security headers -/

inductive Header where
  | nosniff
  | referrerPolicy
  | coop
  | xFrameOptions
  | other (n : Nat)
deriving DecidableEq

abbrev Headers (V : Type) := Header → Option V

/-- `set_default`: insert only if the name is not present. -/
def setDefault {V : Type} (h : Headers V) (n : Header) (v : V) : Headers V :=
  fun x => if x = n then (match h n with | some old => some old | none => some v) else h x

/-- `security_headers`. -/
def securityHeaders {V : Type} (h : Headers V) (vNosniff vSameOrigin : V) : Headers V :=
  setDefault (setDefault (setDefault h .nosniff vNosniff) .referrerPolicy vSameOrigin) .coop vSameOrigin

inductive Mode where
  | securityOnly
  | preflightOnly
  | normal (xframeExempt : Bool)

/-- `finish_headers`. `mid` stands for everything between the `X-Frame-Options` step and
    `security_headers` (API version, language, `Vary`, CORS). -/
def finishHeaders {V : Type} (mode : Mode) (mid : Headers V → Headers V) (h : Headers V)
    (vNosniff vSameOrigin vFrame : V) : Headers V :=
  match mode with
  | .securityOnly => securityHeaders h vNosniff vSameOrigin
  | .preflightOnly => securityHeaders (mid h) vNosniff vSameOrigin
  | .normal exempt =>
    securityHeaders (mid (if exempt = true then h else setDefault h .xFrameOptions vFrame)) vNosniff vSameOrigin

theorem setDefault_self {V : Type} (h : Headers V) (n : Header) (v : V) :
    (setDefault h n v n).isSome = true ∧ (h n = none → setDefault h n v n = some v) ∧
    (∀ old, h n = some old → setDefault h n v n = some old) := by
  unfold setDefault
  cases hn : h n <;> simp

theorem setDefault_other {V : Type} (h : Headers V) (n x : Header) (v : V) (hx : x ≠ n) :
    setDefault h n v x = h x := by
  unfold setDefault
  rw [ite_eq_right hx]

/-- **Main theorem 5 (every response carries the three security headers).** In all three branches
    of `finish_headers`, whatever the handler and the other middleware steps put into the
    response, `X-Content-Type-Options`, `Referrer-Policy` and `Cross-Origin-Opener-Policy` are
    present afterwards; a response without them gets the defaults (`nosniff`, `same-origin`,
    `same-origin`). An ordinary response that is not exempt also carries `X-Frame-Options`,
    provided the steps in between do not remove it. -/
theorem security_headers_always {V : Type} (mode : Mode) (mid : Headers V → Headers V) (h : Headers V)
    (vNosniff vSameOrigin vFrame : V) :
    ((finishHeaders mode mid h vNosniff vSameOrigin vFrame .nosniff).isSome = true ∧
     (finishHeaders mode mid h vNosniff vSameOrigin vFrame .referrerPolicy).isSome = true ∧
     (finishHeaders mode mid h vNosniff vSameOrigin vFrame .coop).isSome = true) ∧
    (h .nosniff = none → finishHeaders .securityOnly mid h vNosniff vSameOrigin vFrame .nosniff = some vNosniff) ∧
    ((∀ g : Headers V, (g .xFrameOptions).isSome = true → (mid g .xFrameOptions).isSome = true) →
      (finishHeaders (.normal false) mid h vNosniff vSameOrigin vFrame .xFrameOptions).isSome = true) := by
  have hsec : ∀ g : Headers V,
      (securityHeaders g vNosniff vSameOrigin .nosniff).isSome = true ∧
      (securityHeaders g vNosniff vSameOrigin .referrerPolicy).isSome = true ∧
      (securityHeaders g vNosniff vSameOrigin .coop).isSome = true := by
    intro g
    unfold securityHeaders
    refine ⟨?_, ?_, ?_⟩
    · rw [setDefault_other _ _ _ _ (by decide), setDefault_other _ _ _ _ (by decide)]
      exact (setDefault_self _ _ _).1
    · rw [setDefault_other _ _ _ _ (by decide)]
      exact (setDefault_self _ _ _).1
    · exact (setDefault_self _ _ _).1
  refine ⟨?_, ?_, ?_⟩
  · cases mode <;> exact hsec _
  · intro hn
    simp only [finishHeaders, securityHeaders]
    rw [setDefault_other _ _ _ _ (by decide), setDefault_other _ _ _ _ (by decide)]
    exact (setDefault_self _ _ _).2.1 hn
  · intro hmid
    simp only [finishHeaders, securityHeaders, Bool.false_eq_true, ite_false]
    rw [setDefault_other _ _ _ _ (by decide), setDefault_other _ _ _ _ (by decide),
      setDefault_other _ _ _ _ (by decide)]
    exact hmid _ (setDefault_self _ _ _).1

/-! ## 5. Websocket `/ws/status/` -/

inductive Credential where
  | session
  | device
deriving DecidableEq

/-- `status_socket`: who is admitted (`none` = 403). -/
def admit {A : Type} (session : Option A) (originAllowed : Bool) (device : Option A) : Option (A × Credential) :=
  match session with
  | some u => if originAllowed = false then none else some (u, .session)
  | none =>
    match device with
    | some u => some (u, .device)
    | none => none

/-- `Live::still_valid`: `lookup` is the account the stored credential resolves to now. -/
def stillValid {Id : Type} [DecidableEq Id] (elapsed revalidateAfter : Nat) (lookup : Option Id) (account : Id) : Bool :=
  if elapsed < revalidateAfter then true else decide (lookup = some account)

/-- `restrict_deleted`. -/
def restrictDeleted (documents seen : List Int) : Option (List Int) :=
  if (documents.filter fun d => seen.contains d).isEmpty then none
  else some (documents.filter fun d => seen.contains d)

/-- **Main theorem 6 (websocket admission and revocation).** A socket is opened only for a valid
    session whose `Origin` is allowed, or - when there is no session - for a valid device token;
    a session cookie with a foreign `Origin` is refused even if a device token is sent along. Once
    the rights are older than the re-check period, the socket stays open only if the same
    credential still resolves to the same account. A non-superuser is told about a deleted
    document only if that document was shown to this socket before. -/
theorem websocket_rules {A Id : Type} [DecidableEq Id] (session device : Option A) (originAllowed : Bool) :
    (∀ a c, admit session originAllowed device = some (a, c) →
      (c = .session ∧ session = some a ∧ originAllowed = true) ∨
      (c = .device ∧ session = none ∧ device = some a)) ∧
    (session.isSome = true → originAllowed = false → admit session originAllowed device = none) ∧
    (session = none → device = none → admit session originAllowed device = none) ∧
    (∀ (elapsed after : Nat) (lookup : Option Id) (account : Id), after ≤ elapsed →
      (stillValid elapsed after lookup account = true ↔ lookup = some account)) ∧
    (∀ documents seen out, restrictDeleted documents seen = some out →
      out ≠ [] ∧ ∀ d ∈ out, d ∈ seen ∧ d ∈ documents) := by
  refine ⟨?_, ?_, ?_, ?_, ?_⟩
  · intro a c h
    unfold admit at h
    cases session with
    | some u =>
      cases originAllowed <;> simp_all
    | none =>
      cases device with
      | some u => simp_all
      | none => cases h
  · intro hs ho
    cases session with
    | some u => simp [admit, ho]
    | none => cases hs
  · intro hs hd
    simp [admit, hs, hd]
  · intro elapsed after lookup account hle
    unfold stillValid
    rw [ite_eq_right (by omega)]
    simp
  · intro documents seen out h
    unfold restrictDeleted at h
    split at h
    · cases h
    · rename_i hne
      simp only [Option.some.injEq] at h
      subst h
      constructor
      · intro hnil
        rw [hnil] at hne
        exact hne rfl
      · intro d hd
        rw [List.mem_filter] at hd
        exact ⟨by simpa using hd.2, hd.1⟩

/-! ## 6. Connection limit -/

def defaultMaxConnections : Nat := 2048

/-- `max_connections`: `v` is the parsed setting (`none` = unset or not a number);
    `n.clamp(16, MAX_PERMITS)`. -/
def maxConnections (v : Option Nat) (maxPermits : Nat) : Nat :=
  match v with
  | none => defaultMaxConnections
  | some n => if n < 16 then 16 else if n > maxPermits then maxPermits else n

/-- **Main theorem 7 (there is always a connection limit, and never a useless one).** Whatever is
    configured, the limit is at least 16 and at most the semaphore's maximum; "0" or "unlimited"
    cannot be configured. -/
theorem maxConnections_bounds (v : Option Nat) (maxPermits : Nat) (hmax : 2048 ≤ maxPermits) :
    16 ≤ maxConnections v maxPermits ∧ maxConnections v maxPermits ≤ maxPermits := by
  unfold maxConnections defaultMaxConnections
  cases v with
  | none => simp only; omega
  | some n =>
    simp only
    split
    · omega
    · split <;> omega

end PaperRustProof.Server

#print axioms PaperRustProof.Server.plan_spec
#print axioms PaperRustProof.Server.off_route_never_served
#print axioms PaperRustProof.Server.body_bounded
#print axioms PaperRustProof.Server.logPath_redacts
#print axioms PaperRustProof.Server.logPath_independent
#print axioms PaperRustProof.Server.security_headers_always
#print axioms PaperRustProof.Server.websocket_rules
#print axioms PaperRustProof.Server.maxConnections_bounds
