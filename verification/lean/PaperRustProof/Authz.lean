/-
PaperRust — machine-checked model of `crates/pl-authz`.

Rust code modelled (same order of checks and branches as the source):

* `user.rs`            `User::has_perm`
* `perms.rs`           `paperless_object_action`, `guardian_has_perm_on` (decision part),
                       `AuthContext::require_model_perms`, `AuthContext::check_object_perms_in`
* `authn.rs`           `AuthContext::deny`, the order of the authenticators in
                       `Authz::authenticate_with` (remote user, Basic, token, device token,
                       session + CSRF, debug)
* `objects.rs`         `owner_and_key`, `permitted_object_ids`
* `owned.rs`           `user_can_change`, `check_owner_update`
* `csrf.rs`            `enforce_csrf_with_form`, `check_token_format`, `unmask_cipher_token`,
                       `mask_with`, `does_token_match`
* `basic_throttle.rs`  `Counters::reserve`, `release`, `add` (counting part)
* `clientip.rs`        `throttle_client_ip`
* `hashers.rs`         `verify_password` (PBKDF2 branch: amount of work)
* `signing.rs`         `b62_encode` (before and after the fix), `b62_decode` (digit part)
* `session.rs`         `add_oauth_state` (before and after the fix)

Assumptions of the model (not proved here):

* SQL is modelled as functions and lists: a guardian grant lookup is a Boolean
  (`granted`), a table row is a record, the `WHERE` clause of `permitted_object_ids` is a
  Boolean predicate on one row, the `LEFT JOIN` to the root document is the function `ownerOf`.
* Ids are natural numbers; i64 arithmetic is modelled exactly only where the proof is about
  overflow (`wrap`), elsewhere numbers are unbounded.
* Characters of CSRF tokens are their index in `CSRF_ALLOWED_CHARS`; a value `≥ 62` stands
  for a character that is not alphanumeric. `constant_time_eq` is equality.
* `origin_verified`, `check_referer`, password hashing, HMAC and base64 are black boxes
  (their results are inputs of the model).
* The Basic throttle is modelled for one (address, user name) pair.
-/

namespace PaperRustProof.Authz

/-! ## 1. Users, model permissions (`user.rs`, `perms.rs`) -/

/-- `pl_authz::User` as far as the permission checks read it. `perms` are the effective
permissions (`app_label.codename`, direct and through groups) as loaded. -/
structure User where
  id : Nat
  active : Bool
  staff : Bool
  superuser : Bool
  perms : List String
  groups : List Nat

/-- `User::has_perm`: inactive → false; superuser → true; else the permission set. -/
def User.hasPerm (u : User) (p : String) : Bool :=
  if u.active = false then false else u.superuser || u.perms.contains p

inductive Method where
  | get | head | options | post | put | patch | delete | trace | other
  deriving DecidableEq, Repr

inductive Action where
  | view | add | change | delete
  deriving DecidableEq, Repr

/-- `paperless_object_action`. -/
def objectAction : Method → Option Action
  | .get | .options | .head => some .view
  | .post => some .add
  | .put | .patch => some .change
  | .delete => some .delete
  | _ => none

inductive Res where
  | ok | notAuthenticated | permissionDenied | notFound | methodNotAllowed
  deriving DecidableEq, Repr

/-- `AuthContext::deny`: no authenticator succeeded → NotAuthenticated, else PermissionDenied. -/
def deny (authenticated : Bool) : Res :=
  if authenticated then .permissionDenied else .notAuthenticated

/-- `AuthContext::require_model_perms`; `perm a` is `model.perm(action)`. -/
def requireModelPerms (user : Option User) (authenticated : Bool) (m : Method) (perm : Action → String) : Res :=
  match user with
  | none => deny authenticated
  | some u =>
    match objectAction m with
    | none => .methodNotAllowed
    | some a => if u.hasPerm (perm a) then .ok else deny authenticated

theorem deny_ne_ok (b : Bool) : deny b ≠ .ok := by
  cases b <;> simp [deny]

theorem hasPerm_iff (u : User) (p : String) :
    u.hasPerm p = true ↔ u.active = true ∧ (u.superuser = true ∨ p ∈ u.perms) := by
  unfold User.hasPerm
  cases u.active <;> simp

/-- **Main theorem 1 (no permission, no pass).** `require_model_perms` lets a request through
only for an authenticated, active user and a mapped method, and only if the user is superuser
or holds exactly the model permission of that method. -/
theorem model_perms_sound (user : Option User) (authenticated : Bool) (m : Method) (perm : Action → String)
    (h : requireModelPerms user authenticated m perm = .ok) :
    ∃ u a, user = some u ∧ objectAction m = some a ∧ u.active = true ∧
      (u.superuser = true ∨ perm a ∈ u.perms) := by
  cases user with
  | none => exact absurd h (by simpa [requireModelPerms] using deny_ne_ok authenticated)
  | some u =>
    cases ha : objectAction m with
    | none => simp [requireModelPerms, ha] at h
    | some a =>
      by_cases hp : u.hasPerm (perm a) = true
      · exact ⟨u, a, rfl, rfl, (hasPerm_iff u _).mp hp⟩
      · simp [requireModelPerms, ha, hp] at h
        exact absurd h (deny_ne_ok authenticated)

/-! ## 2. Object permissions (`perms.rs: check_object_perms_in`) -/

/-- Decision of `guardian_has_perm_on`; `granted` is the result of the grant lookup
(direct or through one of the user's groups). -/
def guardianHasPerm (u : User) (granted : Bool) : Bool :=
  if u.active = false then false else if u.superuser then true else granted

def isSafe : Method → Bool
  | .get | .head | .options => true
  | _ => false

/-- `AuthContext::check_object_perms_in`; `grant a` is the grant lookup for the action. -/
def checkObjectPerms (user : Option User) (authenticated : Bool) (m : Method) (owner : Option Nat)
    (grant : Action → Bool) : Res :=
  match owner with
  | none => .ok
  | some o =>
    match user with
    | none => .notFound
    | some u =>
      if o = u.id then .ok
      else
        match objectAction m with
        | none => .methodNotAllowed
        | some a =>
          if guardianHasPerm u (grant a) then .ok
          else if isSafe m || !guardianHasPerm u (grant .view) then .notFound
          else deny authenticated

theorem guardian_iff (u : User) (g : Bool) :
    guardianHasPerm u g = true ↔ u.active = true ∧ (u.superuser = true ∨ g = true) := by
  unfold guardianHasPerm
  cases u.active <;> cases u.superuser <;> simp

/-- **Main theorem 2 (object gate).** An owned object passes the object check only for its
owner, an active superuser, or an active user with a grant for the action of the method. -/
theorem object_gate_sound (user : Option User) (authenticated : Bool) (m : Method) (owner : Option Nat)
    (grant : Action → Bool) (h : checkObjectPerms user authenticated m owner grant = .ok) :
    owner = none ∨ ∃ u, user = some u ∧
      (owner = some u.id ∨
        ∃ a, objectAction m = some a ∧ u.active = true ∧ (u.superuser = true ∨ grant a = true)) := by
  cases owner with
  | none => exact Or.inl rfl
  | some o =>
    right
    cases user with
    | none => simp [checkObjectPerms] at h
    | some u =>
      refine ⟨u, rfl, ?_⟩
      by_cases ho : o = u.id
      · exact Or.inl (by rw [ho])
      · right
        cases ha : objectAction m with
        | none => simp [checkObjectPerms, ho, ha] at h
        | some a =>
          by_cases hg : guardianHasPerm u (grant a) = true
          · exact ⟨a, rfl, (guardian_iff u _).mp hg⟩
          · simp [checkObjectPerms, ho, ha, hg] at h
            split at h
            · simp at h
            · exact absurd h (deny_ne_ok authenticated)

/-- **Main theorem 3 (no existence leak).** The object check answers 403 only if the user may
already view the object (view grant or superuser) and the method is not a safe one. Everybody
else gets the same 404 as for a missing object. -/
theorem forbidden_only_with_view (user : Option User) (authenticated : Bool) (m : Method)
    (owner : Option Nat) (grant : Action → Bool)
    (h : checkObjectPerms user authenticated m owner grant = .permissionDenied) :
    ∃ u, user = some u ∧ isSafe m = false ∧ u.active = true ∧
      (u.superuser = true ∨ grant .view = true) := by
  cases owner with
  | none => simp [checkObjectPerms] at h
  | some o =>
    cases user with
    | none => simp [checkObjectPerms] at h
    | some u =>
      refine ⟨u, rfl, ?_⟩
      by_cases ho : o = u.id
      · simp [checkObjectPerms, ho] at h
      · cases ha : objectAction m with
        | none => simp [checkObjectPerms, ho, ha] at h
        | some a =>
          by_cases hg : guardianHasPerm u (grant a) = true
          · simp [checkObjectPerms, ho, ha, hg] at h
          · by_cases hs : isSafe m = true
            · simp [checkObjectPerms, ho, ha, hg, hs] at h
            · by_cases hv : guardianHasPerm u (grant .view) = true
              · exact ⟨by simpa using hs, (guardian_iff u _).mp hv⟩
              · simp [checkObjectPerms, ho, ha, hg, hs, hv] at h

/-- The two DRF checks of a detail route in their order: `has_permission`, then (after
`get_object`) `has_object_permission`. -/
def detailGate (user : Option User) (authenticated : Bool) (m : Method) (perm : Action → String)
    (owner : Option Nat) (grant : Action → Bool) : Res :=
  match requireModelPerms user authenticated m perm with
  | .ok => checkObjectPerms user authenticated m owner grant
  | e => e

/-- **Main theorem 4 (detail route).** A detail request passes only with the model permission
of the method (or superuser) *and* — for an owned object — as owner, superuser or holder of a
grant for the same action. -/
theorem detail_gate_sound (user : Option User) (authenticated : Bool) (m : Method) (perm : Action → String)
    (owner : Option Nat) (grant : Action → Bool)
    (h : detailGate user authenticated m perm owner grant = .ok) :
    ∃ u a, user = some u ∧ objectAction m = some a ∧ u.active = true ∧
      (u.superuser = true ∨ perm a ∈ u.perms) ∧
      (owner = none ∨ owner = some u.id ∨ u.superuser = true ∨ grant a = true) := by
  unfold detailGate at h
  cases hm : requireModelPerms user authenticated m perm with
  | ok =>
    rw [hm] at h
    obtain ⟨u, a, hu, ha, hact, hp⟩ := model_perms_sound _ _ _ _ hm
    refine ⟨u, a, hu, ha, hact, hp, ?_⟩
    rcases object_gate_sound _ _ _ _ _ h with h0 | ⟨u', hu', h1⟩
    · exact Or.inl h0
    · have e : u' = u := by rw [hu] at hu'; exact (Option.some.inj hu').symm
      subst e
      rcases h1 with h1 | ⟨a', ha', _, h2⟩
      · exact Or.inr (Or.inl h1)
      · have e2 : a' = a := by rw [ha] at ha'; exact (Option.some.inj ha').symm
        subst e2
        rcases h2 with h2 | h2
        · exact Or.inr (Or.inr (Or.inl h2))
        · exact Or.inr (Or.inr (Or.inr h2))
  | notAuthenticated => rw [hm] at h; simp at h
  | permissionDenied => rw [hm] at h; simp at h
  | notFound => rw [hm] at h; simp at h
  | methodNotAllowed => rw [hm] at h; simp at h

/-! ## 3. List visibility (`objects.rs: permitted_object_ids`) -/

/-- One row of an owned table; `parent` is the `parent_field` column (`root_document`). -/
structure Row where
  id : Nat
  owner : Option Nat
  parent : Option Nat

/-- `owner_and_key`, owner part: with a parent field the owner of the joined parent row
(`ownerOf`, the LEFT JOIN) decides when the column is set. -/
def authOwner (useParent : Bool) (ownerOf : Nat → Option Nat) (r : Row) : Option Nat :=
  if useParent then
    match r.parent with
    | none => r.owner
    | some p => ownerOf p
  else r.owner

/-- `owner_and_key`, key part: `coalesce(parent, id)`. -/
def authKey (useParent : Bool) (r : Row) : Nat :=
  if useParent then r.parent.getD r.id else r.id

/-- The `WHERE` clause of `permitted_object_ids` for one row; `granted` is the grant lookup for
the key of the row. -/
def permitted (user : Option User) (owner : Option Nat) (granted : Bool) : Bool :=
  match user with
  | none => owner.isNone
  | some u =>
    if u.active = false then false
    else if u.superuser then true
    else owner == some u.id || owner.isNone || granted

/-- **Main theorem 5 (who sees a row).** A row is in the list only if it is unowned, owned by
the user, granted to the user, or the user is an active superuser; anonymous requests see
unowned rows only and inactive accounts nothing. -/
theorem permitted_sound (user : Option User) (owner : Option Nat) (granted : Bool)
    (h : permitted user owner granted = true) :
    (user = none ∧ owner = none) ∨
    ∃ u, user = some u ∧ u.active = true ∧
      (u.superuser = true ∨ owner = none ∨ owner = some u.id ∨ granted = true) := by
  cases user with
  | none =>
    left
    cases owner <;> simp [permitted] at h ⊢
  | some u =>
    right
    refine ⟨u, rfl, ?_⟩
    unfold permitted at h
    cases hact : u.active <;> cases hsu : u.superuser <;> cases owner <;>
      simp [hact, hsu] at h ⊢
    exact h

/-- **Main theorem 6 (list and detail agree).** For an authenticated active user a row is
listed exactly when a GET on it passes the object check (same owner, same grant). So the list
never shows what the detail route hides and the other way round. -/
theorem list_matches_detail (u : User) (hact : u.active = true) (authenticated : Bool)
    (owner : Option Nat) (g : Bool) :
    permitted (some u) owner g = true ↔
      checkObjectPerms (some u) authenticated .get owner (fun _ => g) = .ok := by
  cases owner with
  | none => simp [permitted, checkObjectPerms, hact]
  | some o =>
    by_cases ho : o = u.id
    · simp [permitted, checkObjectPerms, hact, ho]
    · cases hsu : u.superuser <;> cases g <;>
        simp [permitted, checkObjectPerms, hact, ho, hsu, objectAction, guardianHasPerm, isSafe]

/-- Anonymous requests: the list and the detail check agree as well (unowned only). -/
theorem anonymous_sees_only_unowned (authenticated : Bool) (m : Method) (owner : Option Nat)
    (g : Bool) (grant : Action → Bool) :
    (permitted none owner g = true ↔ owner = none) ∧
    (checkObjectPerms none authenticated m owner grant = .ok ↔ owner = none) := by
  cases owner <;> simp [permitted, checkObjectPerms]

/-- A version row of a document is decided by the owner of its root document, not by its own
owner column: two rows with the same root get the same answer. -/
theorem version_follows_root (user : Option User) (ownerOf : Nat → Option Nat) (r₁ r₂ : Row) (p : Nat)
    (h₁ : r₁.parent = some p) (h₂ : r₂.parent = some p) (grantOf : Nat → Bool) :
    permitted user (authOwner true ownerOf r₁) (grantOf (authKey true r₁)) =
    permitted user (authOwner true ownerOf r₂) (grantOf (authKey true r₂)) := by
  simp [authOwner, authKey, h₁, h₂]

/-! ## 4. Changing owner and permissions (`owned.rs`) -/

structure Grantees where
  users : List Nat
  groups : List Nat

/-- `user_can_change(user, owner_id, grantees)`; `g` are the change grantees of the object
(`None` = no entry). -/
def userCanChange (user : Option User) (owner : Option Nat) (g : Option Grantees) : Bool :=
  match owner with
  | none => true
  | some o =>
    match user with
    | none => false
    | some u =>
      if o = u.id then true
      else if u.active && u.superuser then true
      else
        match g with
        | none => false
        | some gr => if gr.users.contains u.id then true else u.groups.any (fun gid => gr.groups.contains gid)

/-- **Main theorem 7.** `user_can_change` is true only for unowned objects, the owner, an
active superuser, or a user with a change grant (direct or through one of their groups). -/
theorem user_can_change_sound (user : Option User) (owner : Option Nat) (g : Option Grantees)
    (h : userCanChange user owner g = true) :
    owner = none ∨ ∃ u, user = some u ∧
      (owner = some u.id ∨ (u.active = true ∧ u.superuser = true) ∨
        ∃ gr, g = some gr ∧ (u.id ∈ gr.users ∨ ∃ gid, gid ∈ u.groups ∧ gid ∈ gr.groups)) := by
  cases owner with
  | none => exact Or.inl rfl
  | some o =>
    right
    cases user with
    | none => simp [userCanChange] at h
    | some u =>
      refine ⟨u, rfl, ?_⟩
      by_cases ho : o = u.id
      · exact Or.inl (by rw [ho])
      · right
        by_cases hs : (u.active && u.superuser) = true
        · exact Or.inl (by simpa using hs)
        · right
          cases g with
          | none => simp [userCanChange, ho, hs] at h
          | some gr =>
            refine ⟨gr, rfl, ?_⟩
            simpa [userCanChange, ho, hs] using h

/-- `check_owner_update`: `true` = allowed, `false` = 403 "Insufficient permissions.".
`newOwner = none`: the request has no `owner` key; `some none`: explicit null. -/
def checkOwnerUpdate (requester : Option User) (instanceOwner : Option Nat)
    (newOwner : Option (Option Nat)) (hasSetPermissions : Bool) : Bool :=
  let isSuperuser := match requester with
    | some u => u.superuser
    | none => false
  let isOwner := match requester with
    | some u => instanceOwner == some u.id
    | none => false
  let isUnowned := instanceOwner.isNone
  let ownerChanged := match newOwner with
    | some o => o != instanceOwner
    | none => false
  !((ownerChanged || hasSetPermissions) && !(isSuperuser || isOwner || isUnowned))

/-- **Main theorem 8 (no take-over).** A requester who is neither superuser nor owner of an
owned object can neither change its owner nor send `set_permissions`: an accepted update keeps
the owner and carries no permission change. -/
theorem owner_update_sound (requester : Option User) (o : Nat) (newOwner : Option (Option Nat))
    (hasSet : Bool)
    (hsu : ∀ u, requester = some u → u.superuser = false)
    (hown : ∀ u, requester = some u → u.id ≠ o)
    (h : checkOwnerUpdate requester (some o) newOwner hasSet = true) :
    hasSet = false ∧ (newOwner = none ∨ newOwner = some (some o)) := by
  cases requester with
  | none =>
    cases newOwner with
    | none => simpa [checkOwnerUpdate] using h
    | some n =>
      cases n with
      | none => simp [checkOwnerUpdate] at h
      | some x =>
        by_cases hx : x = o
        · subst hx; simpa [checkOwnerUpdate] using h
        · simp [checkOwnerUpdate, hx] at h
  | some u =>
    have h1 := hsu u rfl
    have h2 : ¬ (o = u.id) := fun e => hown u rfl e.symm
    cases newOwner with
    | none => simpa [checkOwnerUpdate, h1, h2] using h
    | some n =>
      cases n with
      | none => simp [checkOwnerUpdate, h1, h2] at h
      | some x =>
        by_cases hx : x = o
        · subst hx; simpa [checkOwnerUpdate, h1, h2] using h
        · simp [checkOwnerUpdate, h1, h2, hx] at h

/-! ## 5. CSRF (`csrf.rs`) -/

/-- A token: the characters as indices in `CSRF_ALLOWED_CHARS` (`≥ 62` = not alphanumeric). -/
abbrev Tok := List Nat

/-- `check_token_format`: length 64 or 32, only alphanumeric characters. -/
def formatOk (t : Tok) : Bool :=
  (t.length == 64 || t.length == 32) && t.all (fun x => decide (x < 62))

/-- The loop of `unmask_cipher_token`: `chars[(x - y) mod 62]` for cipher `x` and mask `y`. -/
def unmaskChars (cipher mask : Tok) : Tok :=
  List.zipWith (fun x y => (x + 62 - y) % 62) cipher mask

/-- `unmask_cipher_token`: `None` unless 64 allowed characters; mask = first 32, cipher = rest. -/
def unmask (t : Tok) : Option Tok :=
  if t.length = 64 ∧ t.all (fun x => decide (x < 62)) = true then
    some (unmaskChars (t.drop 32) (t.take 32))
  else none

/-- `mask_with(secret, mask)`: `mask ++ chars[(x + y) % 62]`. -/
def maskWith (secret mask : Tok) : Tok :=
  mask ++ List.zipWith (fun x y => (x + y) % 62) secret mask

/-- `does_token_match(request_token, secret)`. -/
def doesTokenMatch (tok secret : Tok) : Bool :=
  if tok.length = 64 then
    match unmask tok with
    | some u => u == secret
    | none => false
  else tok == secret

/-- The secret taken from the cookie: unmasked when 64 long (`unwrap_or_default`). -/
def secretOf (c : Tok) : Tok :=
  if c.length = 64 then (unmask c).getD [] else c

inductive CsrfRes where
  | ok | badOrigin | badReferer | noCookie | cookieFormat
  | formFormat | formIncorrect | tokenMissing | tokenFormat | tokenIncorrect
  deriving DecidableEq, Repr

/-- What `enforce_csrf_with_form` reads. `origin = some v`: an Origin header is present and
`origin_verified` returned `v`. `refererOk`: result of `check_referer`. -/
structure CsrfReq where
  method : Method
  origin : Option Bool
  secure : Bool
  refererOk : Bool
  cookie : Option Tok
  form : Option Tok
  header : Option Tok

def csrfSafe : Method → Bool
  | .get | .head | .options | .trace => true
  | _ => false

/-- Origin / Referer part: `some e` = rejected with `e`. -/
def originStep (r : CsrfReq) : Option CsrfRes :=
  match r.origin with
  | some v => if v then none else some .badOrigin
  | none => if r.secure then (if r.refererOk then none else some .badReferer) else none

/-- `form_token.filter(|t| !t.is_empty() && req.method == "POST")`. -/
def formChosen (r : CsrfReq) : Option Tok :=
  match r.form with
  | some f => if !f.isEmpty && r.method == .post then some f else none
  | none => none

/-- `_check_token` part. -/
def tokenStep (r : CsrfReq) : CsrfRes :=
  match r.cookie with
  | none => .noCookie
  | some c =>
    if formatOk c = false then .cookieFormat
    else
      match formChosen r with
      | some f =>
        if formatOk f = false then .formFormat
        else if doesTokenMatch f (secretOf c) = false then .formIncorrect
        else .ok
      | none =>
        match r.header with
        | none => .tokenMissing
        | some t =>
          if formatOk t = false then .tokenFormat
          else if doesTokenMatch t (secretOf c) = false then .tokenIncorrect
          else .ok

/-- `enforce_csrf_with_form`. -/
def enforceCsrf (r : CsrfReq) : CsrfRes :=
  if csrfSafe r.method then .ok
  else
    match originStep r with
    | some e => e
    | none => tokenStep r

theorem originStep_ne_ok (r : CsrfReq) (e : CsrfRes) (h : originStep r = some e) : e ≠ .ok := by
  unfold originStep at h
  cases ho : r.origin with
  | some v => cases v <;> simp [ho] at h; subst h; simp
  | none =>
    cases hs : r.secure <;> cases hr : r.refererOk <;> simp [ho, hs, hr] at h
    subst h; simp

/-- **Main theorem 9 (CSRF soundness).** A request with a state-changing method passes only if the
Origin (if sent) was verified, a well-formed CSRF cookie is present and a well-formed token —
the form field for a POST with a non-empty field, else the header — matches the cookie's
secret. -/
theorem csrf_sound (r : CsrfReq) (h : enforceCsrf r = .ok) :
    csrfSafe r.method = true ∨
    (r.origin ≠ some false ∧
     ∃ c t, r.cookie = some c ∧ formatOk c = true ∧ formatOk t = true ∧
       doesTokenMatch t (secretOf c) = true ∧
       ((r.form = some t ∧ r.method = .post ∧ t ≠ []) ∨ (formChosen r = none ∧ r.header = some t))) := by
  by_cases hs : csrfSafe r.method = true
  · exact Or.inl hs
  · right
    cases ho : originStep r with
    | some e =>
      simp [enforceCsrf, hs, ho] at h
      exact absurd h (originStep_ne_ok r e ho)
    | none =>
      have hor : r.origin ≠ some false := by
        intro hf
        simp [originStep, hf] at ho
      refine ⟨hor, ?_⟩
      simp [enforceCsrf, hs, ho] at h
      unfold tokenStep at h
      cases hc : r.cookie with
      | none => simp [hc] at h
      | some c =>
        by_cases hfc : formatOk c = true
        · cases hch : formChosen r with
          | some f =>
            by_cases hff : formatOk f = true
            · by_cases hm : doesTokenMatch f (secretOf c) = true
              · refine ⟨c, f, rfl, hfc, hff, hm, Or.inl ?_⟩
                unfold formChosen at hch
                cases hform : r.form with
                | none => simp [hform] at hch
                | some f' =>
                  by_cases hcond : (!f'.isEmpty && r.method == .post) = true
                  · simp [hform, hcond] at hch
                    subst hch
                    simp at hcond
                    exact ⟨rfl, hcond.2, hcond.1⟩
                  · simp [hform, hcond] at hch
              · simp [hc, hfc, hch, hff, hm] at h
            · simp [hc, hfc, hch, hff] at h
          | none =>
            cases hh : r.header with
            | none => simp [hc, hfc, hch, hh] at h
            | some t =>
              by_cases hft : formatOk t = true
              · by_cases hm : doesTokenMatch t (secretOf c) = true
                · exact ⟨c, t, rfl, hfc, hft, hm, Or.inr ⟨rfl, rfl⟩⟩
                · simp [hc, hfc, hch, hh, hft, hm] at h
              · simp [hc, hfc, hch, hh, hft] at h
        · simp [hc, hfc] at h

/-- **Main theorem 10 (order of the CSRF checks).** A failed Origin check rejects the request
whatever cookie and token say; a missing cookie rejects whatever token is sent; and nothing of
this is looked at for a safe method. -/
theorem csrf_order (r : CsrfReq) :
    (csrfSafe r.method = true → enforceCsrf r = .ok) ∧
    (csrfSafe r.method = false → r.origin = some false → enforceCsrf r = .badOrigin) ∧
    (csrfSafe r.method = false → originStep r = none → r.cookie = none → enforceCsrf r = .noCookie) := by
  refine ⟨?_, ?_, ?_⟩
  · intro h; simp [enforceCsrf, h]
  · intro h ho; simp [enforceCsrf, h, originStep, ho]
  · intro h ho hc; simp [enforceCsrf, h, ho, tokenStep, hc]

theorem take_append_length {α : Type} (a b : List α) : (a ++ b).take a.length = a := by
  induction a with
  | nil => simp
  | cons x xs ih => simp [ih]

theorem drop_append_length {α : Type} (a b : List α) : (a ++ b).drop a.length = b := by
  induction a with
  | nil => simp
  | cons x xs ih => simp [ih]

theorem unmask_zip : ∀ (s m : List Nat), s.length = m.length → (∀ x ∈ s, x < 62) → (∀ y ∈ m, y < 62) →
    unmaskChars (List.zipWith (fun x y => (x + y) % 62) s m) m = s
  | [], [], _, _, _ => rfl
  | [], _ :: _, h, _, _ => by simp at h
  | _ :: _, [], h, _, _ => by simp at h
  | x :: s, y :: m, h, hs, hm => by
    have hx : x < 62 := hs x (by simp)
    have hy : y < 62 := hm y (by simp)
    have ih := unmask_zip s m (by simpa using h) (fun a ha => hs a (by simp [ha])) (fun a ha => hm a (by simp [ha]))
    have e : ((x + y) % 62 + 62 - y) % 62 = x := by omega
    unfold unmaskChars at ih ⊢
    simp [ih, e]

theorem zip_lt (s m : List Nat) : ∀ z ∈ List.zipWith (fun x y => (x + y) % 62) s m, z < 62 := by
  intro z hz
  rw [List.mem_iff_getElem] at hz
  obtain ⟨i, hi, rfl⟩ := hz
  simp only [List.getElem_zipWith]
  omega

/-- **Main theorem 11 (mask/unmask).** `unmask_cipher_token` undoes `mask_with` for every
32-character secret and mask; so a freshly masked token always matches its secret, and the
subtraction `(x - y) mod 62` never leaves the alphabet. -/
theorem unmask_mask (secret mask : Tok) (hs : secret.length = 32) (hm : mask.length = 32)
    (hsa : ∀ x ∈ secret, x < 62) (hma : ∀ y ∈ mask, y < 62) :
    unmask (maskWith secret mask) = some secret ∧ doesTokenMatch (maskWith secret mask) secret = true := by
  have hlen : (maskWith secret mask).length = 64 := by simp [maskWith, hs, hm]
  have hall : (maskWith secret mask).all (fun x => decide (x < 62)) = true := by
    simp only [maskWith, List.all_eq_true, List.mem_append, decide_eq_true_eq]
    intro x hx
    rcases hx with hx | hx
    · exact hma x hx
    · exact zip_lt secret mask x hx
  have htake : (maskWith secret mask).take 32 = mask := by
    have := take_append_length mask (List.zipWith (fun x y => (x + y) % 62) secret mask)
    rw [hm] at this; exact this
  have hdrop : (maskWith secret mask).drop 32 = List.zipWith (fun x y => (x + y) % 62) secret mask := by
    have := drop_append_length mask (List.zipWith (fun x y => (x + y) % 62) secret mask)
    rw [hm] at this; exact this
  have hu : unmask (maskWith secret mask) = some secret := by
    simp [unmask, hlen, hall, htake, hdrop, unmask_zip secret mask (by rw [hs, hm]) hsa hma]
  refine ⟨hu, ?_⟩
  simp [doesTokenMatch, hlen, hu]

/-! ## 6. Order of the authenticators (`authn.rs: authenticate_with`) -/

/-- Result of one authenticator: not applicable, hard error (request rejected), or a user. -/
inductive Step where
  | skip
  | fail
  | user (u : User)

inductive Kind where
  | remote | basic | token | device | session | debug
  deriving DecidableEq, Repr

inductive AuthRes where
  | anonymous
  | rejected
  | authed (u : User) (k : Kind)

/-- Session authenticator: only an active session user counts; then CSRF is enforced and a
failure is an error (`PermissionDenied "CSRF Failed: …"`), not a fall-through. -/
def sessionStep (sessionUser : Option User) (csrf : CsrfRes) : Step :=
  match sessionUser with
  | none => .skip
  | some u => if u.active = false then .skip else if csrf = .ok then .user u else .fail

theorem sessionStep_user (sessionUser : Option User) (csrf : CsrfRes) (v : User)
    (h : sessionStep sessionUser csrf = .user v) : csrf = .ok ∧ v.active = true := by
  cases sessionUser with
  | none => simp [sessionStep] at h
  | some w =>
    by_cases ha : w.active = false
    · simp [sessionStep, ha] at h
    · by_cases hc : csrf = .ok
      · simp [sessionStep, ha, hc] at h
        subst h
        exact ⟨hc, by simpa using ha⟩
      · simp [sessionStep, ha, hc] at h

inductive Reserve where
  | blocked | busy | reserved
  deriving DecidableEq, Repr

/-- Basic authenticator after a syntactically valid header: throttle first
(`begin_with` → "Too many failed login attempts."), then the password, then `is_active`,
then the MFA rule. `cred` is the result of the password check. -/
def basicStep (present : Bool) (res : Reserve) (cred : Option User) (mfa : Bool) : Step :=
  if present = false then .skip
  else if res ≠ .reserved then .fail
  else
    match cred with
    | none => .fail
    | some u => if u.active = false then .fail else if mfa then .fail else .user u

/-- The chain: the first authenticator that does not skip decides. -/
def authenticate (remote basic token device session debug : Step) : AuthRes :=
  match remote with
  | .fail => .rejected
  | .user u => .authed u .remote
  | .skip =>
    match basic with
    | .fail => .rejected
    | .user u => .authed u .basic
    | .skip =>
      match token with
      | .fail => .rejected
      | .user u => .authed u .token
      | .skip =>
        match device with
        | .fail => .rejected
        | .user u => .authed u .device
        | .skip =>
          match session with
          | .fail => .rejected
          | .user u => .authed u .session
          | .skip =>
            match debug with
            | .user u => .authed u .debug
            | _ => .anonymous

/-- **Main theorem 12 (session needs CSRF, Basic needs a free slot).**
(a) A request authenticated by its session passed the CSRF check, so for a state-changing method the
cookie and the token matched. (b) If the session of an active user fails CSRF and no earlier
authenticator applies, the request is rejected: it is neither treated as anonymous nor handed
to a later authenticator. (c) A Basic login succeeds only with a reserved throttle slot, an
active account and no MFA. -/
theorem authentication_order (remote basic token device debug : Step) (sessionUser : Option User)
    (csrf : CsrfRes) (present : Bool) (res : Reserve) (cred : Option User) (mfa : Bool) :
    (∀ u, authenticate remote basic token device (sessionStep sessionUser csrf) debug = .authed u .session →
        csrf = .ok ∧ u.active = true) ∧
    (∀ u, sessionUser = some u → u.active = true → csrf ≠ .ok →
        remote = .skip → basic = .skip → token = .skip → device = .skip →
        authenticate remote basic token device (sessionStep sessionUser csrf) debug = .rejected) ∧
    (∀ u, basicStep present res cred mfa = .user u →
        res = .reserved ∧ cred = some u ∧ u.active = true ∧ mfa = false) := by
  refine ⟨?_, ?_, ?_⟩
  · intro u h
    cases hs : sessionStep sessionUser csrf with
    | skip =>
      cases remote <;> cases basic <;> cases token <;> cases device <;> cases debug <;>
        simp [authenticate, hs] at h
    | fail =>
      cases remote <;> cases basic <;> cases token <;> cases device <;>
        simp [authenticate, hs] at h
    | user v =>
      have e : v = u := by
        cases remote <;> cases basic <;> cases token <;> cases device <;>
          simp [authenticate, hs] at h
        exact h
      subst e
      exact sessionStep_user sessionUser csrf v hs
  · intro u hu hact hc h1 h2 h3 h4
    subst hu h1 h2 h3 h4
    simp [authenticate, sessionStep, hact, hc]
  · intro u h
    cases present with
    | false => simp [basicStep] at h
    | true =>
      cases res <;> simp [basicStep] at h
      cases cred with
      | none => simp at h
      | some v =>
        cases hv : v.active <;> cases mfa <;> simp [hv] at h
        subst h
        exact ⟨rfl, rfl, hv, rfl⟩

/-! ## 7. Basic login throttle (`basic_throttle.rs`) -/

/-- Counted failures inside the window and password checks that are running, for one address
and one user name. `IP_MAX = 10`, `USER_MAX = 5`. -/
structure Counters where
  ipFailed : Nat
  userFailed : Nat
  ipRunning : Nat
  userRunning : Nat

/-- Decision of `Counters::reserve` (`hasIp`: the client address is known). -/
def reserveKind (hasIp : Bool) (c : Counters) : Reserve :=
  if (hasIp = true ∧ c.ipFailed ≥ 10) ∨ c.userFailed ≥ 5 then .blocked
  else if (hasIp = true ∧ c.ipFailed + c.ipRunning ≥ 10) ∨ c.userFailed + c.userRunning ≥ 5 then .busy
  else .reserved

/-- `Counters::reserve`: decision and the counters afterwards (a slot is taken only when
reserved). -/
def reserve (hasIp : Bool) (c : Counters) : Reserve × Counters :=
  match reserveKind hasIp c with
  | .reserved =>
    (.reserved, { c with ipRunning := if hasIp then c.ipRunning + 1 else c.ipRunning,
                         userRunning := c.userRunning + 1 })
  | k => (k, c)

/-- What can happen to the counters. -/
inductive Ev where
  | tryLogin        -- `reserve`
  | finishWrong     -- `release` + `add` for address and user (history truncated to the maximum)
  | finishRight     -- `release`
  | expireIp        -- an address failure leaves the window
  | expireUser      -- a user failure leaves the window

def stepEv (hasIp : Bool) (c : Counters) : Ev → Counters
  | .tryLogin => (reserve hasIp c).2
  | .finishWrong =>
    { ipFailed := if hasIp then min (c.ipFailed + 1) 10 else c.ipFailed,
      userFailed := min (c.userFailed + 1) 5,
      ipRunning := if hasIp then c.ipRunning - 1 else c.ipRunning,
      userRunning := c.userRunning - 1 }
  | .finishRight =>
    { c with ipRunning := if hasIp then c.ipRunning - 1 else c.ipRunning, userRunning := c.userRunning - 1 }
  | .expireIp => { c with ipFailed := c.ipFailed - 1 }
  | .expireUser => { c with userFailed := c.userFailed - 1 }

def Inv (hasIp : Bool) (c : Counters) : Prop :=
  c.userFailed + c.userRunning ≤ 5 ∧ (hasIp = true → c.ipFailed + c.ipRunning ≤ 10)

theorem reserveKind_reserved (hasIp : Bool) (c : Counters) (h : reserveKind hasIp c = .reserved) :
    c.userFailed + c.userRunning < 5 ∧ (hasIp = true → c.ipFailed + c.ipRunning < 10) := by
  unfold reserveKind at h
  split at h
  · simp at h
  · split at h
    · simp at h
    · next h1 h2 => cases hasIp <;> simp at h1 h2 ⊢ <;> omega

theorem inv_step (hasIp : Bool) (c : Counters) (e : Ev) (h : Inv hasIp c) : Inv hasIp (stepEv hasIp c e) := by
  obtain ⟨h1, h2⟩ := h
  cases e with
  | tryLogin =>
    simp only [stepEv, reserve]
    cases hk : reserveKind hasIp c with
    | reserved =>
      obtain ⟨a, b⟩ := reserveKind_reserved hasIp c hk
      cases hasIp <;> simp [Inv] at b h2 ⊢ <;> omega
    | blocked => exact ⟨h1, h2⟩
    | busy => exact ⟨h1, h2⟩
  | finishWrong => cases hasIp <;> simp [stepEv, Inv] at h2 ⊢ <;> omega
  | finishRight => cases hasIp <;> simp [stepEv, Inv] at h2 ⊢ <;> omega
  | expireIp => cases hasIp <;> simp [stepEv, Inv] at h2 ⊢ <;> omega
  | expireUser => cases hasIp <;> simp [stepEv, Inv] at h2 ⊢ <;> omega

/-- **Main theorem 13 (guesses are bounded even in parallel).** Starting with empty counters,
after any sequence of logins, results and expiries the counted failures plus the running
password checks never exceed the limit (5 per user name, 10 per address). So parallel requests
cannot test more passwords than the limit allows. -/
theorem throttle_bound (hasIp : Bool) (evs : List Ev) :
    Inv hasIp (evs.foldl (stepEv hasIp) ⟨0, 0, 0, 0⟩) := by
  have gen : ∀ (l : List Ev) (c : Counters), Inv hasIp c → Inv hasIp (l.foldl (stepEv hasIp) c) := by
    intro l
    induction l with
    | nil => intro c h; exact h
    | cons e es ih => intro c h; exact ih _ (inv_step hasIp c e h)
  exact gen evs _ ⟨by simp, by intro _; simp⟩

/-- A slot is reserved only strictly below both limits, and nothing is reserved otherwise. -/
theorem reserve_sound (hasIp : Bool) (c : Counters) :
    ((reserve hasIp c).1 = .reserved →
        c.userFailed + c.userRunning < 5 ∧ (hasIp = true → c.ipFailed + c.ipRunning < 10)) ∧
    ((reserve hasIp c).1 ≠ .reserved → (reserve hasIp c).2 = c) := by
  unfold reserve
  cases hk : reserveKind hasIp c with
  | reserved => exact ⟨fun _ => reserveKind_reserved hasIp c hk, fun h => absurd rfl h⟩
  | blocked => simp
  | busy => simp

/-! ## 8. Client address for the throttle (`clientip.rs: throttle_client_ip`) -/

/-- `throttle_client_ip`: `chain` are the parsed `X-Forwarded-For` addresses, left to right. -/
def throttleClientIp (peer : Option Nat) (noProxies : Bool) (trusted : Nat → Bool) (chain : List Nat) : Option Nat :=
  match peer with
  | none => none
  | some p =>
    if noProxies || !trusted p then some p
    else
      match chain.reverse.find? (fun ip => !trusted ip) with
      | some ip => some ip
      | none =>
        match chain.head? with
        | some ip => some ip
        | none => some p

/-- **Main theorem 14 (the address cannot be forged).**
(a) If the peer is not a trusted proxy, the throttle address is the peer, whatever the header
says. (b) Behind a trusted proxy, header entries put in front by the client do not change the
address as long as the proxy-written part contains an address that is not a proxy. -/
theorem client_ip_not_forgeable (p : Nat) (noProxies : Bool) (trusted : Nat → Bool) (chain forged : List Nat) :
    (trusted p = false → throttleClientIp (some p) noProxies trusted forged = some p) ∧
    ((∃ ip, ip ∈ chain ∧ trusted ip = false) →
        throttleClientIp (some p) noProxies trusted (forged ++ chain) =
        throttleClientIp (some p) noProxies trusted chain) := by
  refine ⟨?_, ?_⟩
  · intro h; simp [throttleClientIp, h]
  · intro ⟨ip, hin, hip⟩
    cases hf : chain.reverse.find? (fun ip => !trusted ip) with
    | none =>
      have := List.find?_eq_none.mp hf ip (by simp [hin])
      simp [hip] at this
    | some r =>
      simp [throttleClientIp, List.reverse_append, List.find?_append, hf]

/-! ## 9. Password check: amount of work (`hashers.rs: verify_password`, PBKDF2) -/

/-- PBKDF2 iterations run by one `verify_password` on a decoded PBKDF2 hash: 0 when rejected
before hashing; else the stored iterations plus `harden_runtime`. -/
def pbkdf2Work (iterations : Nat) (sha256 saltShort correct : Bool) : Nat :=
  if iterations = 0 then 0
  else if iterations > 10000000 then 0
  else
    iterations +
      (if (!correct && !(!sha256) && (!sha256 || iterations != 1000000 || saltShort)) = true then
        (if 1000000 > iterations then 1000000 - iterations else 0)
      else 0)

/-- **Main theorem 15 (bounded work).** Whatever iteration count a stored hash names, one
password check runs at most 10 000 000 PBKDF2 iterations, and for hashes at or below the
standard count at most the standard 1 000 000. -/
theorem pbkdf2_work_bounded (iterations : Nat) (sha256 saltShort correct : Bool) :
    pbkdf2Work iterations sha256 saltShort correct ≤ 10000000 ∧
    (iterations ≤ 1000000 → pbkdf2Work iterations sha256 saltShort correct ≤ 1000000) := by
  unfold pbkdf2Work
  split
  · omega
  · split
    · omega
    · split
      · split <;> omega
      · omega

/-! ## 10. Base 62 numbers of the signer (`signing.rs`) -/

/-- The digit loop of `b62_encode` (`while n > 0 { push(n % 62); n /= 62 }`), least significant
digit first; `fuel` bounds the number of rounds. -/
def encFuel : Nat → Nat → List Nat
  | 0, _ => []
  | f + 1, n => if n = 0 then [] else n % 62 :: encFuel f (n / 62)

/-- Digits of `n`, most significant first (the loop result reversed). -/
def encDigits (n : Nat) : List Nat := (encFuel n n).reverse

/-- Value of a digit list, least significant first. -/
def decLsb : List Nat → Nat
  | [] => 0
  | d :: ds => d + 62 * decLsb ds

/-- The digit loop of `b62_decode`: `acc * 62 + digit`, most significant first. -/
def decMsb (l : List Nat) : Nat := l.foldl (fun acc d => acc * 62 + d) 0

theorem decLsb_encFuel : ∀ (f n : Nat), n ≤ f → decLsb (encFuel f n) = n
  | 0, n, h => by
    have : n = 0 := by omega
    subst this; rfl
  | f + 1, n, h => by
    unfold encFuel
    split
    · next h0 => subst h0; rfl
    · next h0 =>
      have ih := decLsb_encFuel f (n / 62) (by omega)
      simp only [decLsb, ih]
      omega

theorem decMsb_reverse (l : List Nat) : decMsb l.reverse = decLsb l := by
  induction l with
  | nil => rfl
  | cons d ds ih =>
    unfold decMsb at ih ⊢
    simp only [List.reverse_cons, List.foldl_append, List.foldl_cons, List.foldl_nil, ih, decLsb]
    omega

theorem decMsb_encDigits (n : Nat) : decMsb (encDigits n) = n := by
  unfold encDigits
  rw [decMsb_reverse, decLsb_encFuel n n (Nat.le_refl n)]

/-- i64 wrap-around of an exact result. -/
def wrap (x : Int) : Int := (x + 9223372036854775808) % 18446744073709551616 - 9223372036854775808

/-- `b62_encode` after the fix: sign and the digits of `n.unsigned_abs()`. -/
def b62Encode (n : Int) : Bool × List Nat :=
  if n = 0 then (false, [0]) else (decide (n < 0), encDigits n.natAbs)

/-- **Main theorem 16 (base 62 round trip).** For every integer — also the smallest i64 — the
digits written by the fixed `b62_encode` decode to its magnitude, and with the sign to the
number itself. -/
theorem b62_round_trip (n : Int) :
    decMsb (b62Encode n).2 = n.natAbs ∧
    (if (b62Encode n).1 then -((decMsb (b62Encode n).2 : Nat) : Int) else ((decMsb (b62Encode n).2 : Nat) : Int)) = n := by
  unfold b62Encode
  by_cases h0 : n = 0
  · subst h0; simp [decMsb]
  · have hd := decMsb_encDigits n.natAbs
    by_cases hn : n < 0
    · simp [h0, hn, hd] <;> omega
    · simp [h0, hn, hd] <;> omega

/-! ## 11. OAuth states in the session (`session.rs: add_oauth_state`) -/

/-- `checked_sub` on i64. -/
def checkedSub (a b : Int) : Option Int :=
  if -9223372036854775808 ≤ a - b ∧ a - b < 9223372036854775808 then some (a - b) else none

/-- The filter of the fixed `add_oauth_state` for one stored entry `(key, created)`; key 0
stands for the empty key. -/
def keepState (state : Nat) (now : Int) (e : Nat × Int) : Bool :=
  e.1 != 0 && e.1 != state &&
    (match checkedSub now e.2 with
     | some age => decide (0 ≤ age ∧ age ≤ 600)
     | none => false)

/-- Fixed `add_oauth_state` without the (stable) sort by time, which only reorders: keep the
fresh entries, append the new one, keep the last 5. -/
def addOauthState (l : List (Nat × Int)) (state : Nat) (now : Int) : List (Nat × Int) :=
  let kept := l.filter (keepState state now) ++ [(state, now)]
  kept.drop (kept.length - 5)

/-- **Main theorem 17 (OAuth states).** After `add_oauth_state` the session holds at most 5
states, and every one of them is the new state or was created at most 600 s ago and not in the
future — computed without overflow for every stored time. -/
theorem oauth_states_bounded (l : List (Nat × Int)) (state : Nat) (now : Int) :
    (addOauthState l state now).length ≤ 5 ∧
    ∀ e ∈ addOauthState l state now, e = (state, now) ∨ (0 ≤ now - e.2 ∧ now - e.2 ≤ 600 ∧ e.1 ≠ state) := by
  refine ⟨?_, ?_⟩
  · simp only [addOauthState, List.length_drop]
    omega
  · intro e he
    have hmem := List.mem_of_mem_drop he
    simp only [List.mem_append, List.mem_filter, List.mem_singleton] at hmem
    rcases hmem with ⟨_, hk⟩ | hnew
    · right
      simp only [keepState, checkedSub] at hk
      by_cases hr : -9223372036854775808 ≤ now - e.2 ∧ now - e.2 < 9223372036854775808
      · simp [hr] at hk
        exact ⟨by omega, by omega, by simpa using hk.1.2⟩
      · simp [hr] at hk
    · exact Or.inl hnew

/-! ## Findings: the code before the fixes -/

namespace Finding

/-- A1. `b62_encode` before the fix used `n.abs()`. Without overflow checks `i64::MIN.abs()`
wraps to `i64::MIN`, the loop `while n > 0` does not run and no digit is written (with
overflow checks the call panics). -/
def b62EncodeOld (n : Int) : Bool × List Nat :=
  if n = 0 then (false, [0])
  else
    let a := wrap (if n < 0 then -n else n)
    (decide (n < 0), if a > 0 then encDigits a.toNat else [])

/-- A1: the smallest i64 was written as a bare sign, which stands for 0, not for the number. -/
theorem b62_encode_old_loses_min :
    b62EncodeOld (-9223372036854775808) = (true, []) ∧
    decMsb (b62EncodeOld (-9223372036854775808)).2 ≠ (-9223372036854775808 : Int).natAbs := by
  decide

/-- A2. The filter of `add_oauth_state` before the fix: `c <= now && now - c <= 600` with a
wrapping subtraction (with overflow checks: panic). -/
def keepStateOld (state : Nat) (now : Int) (e : Nat × Int) : Bool :=
  e.1 != 0 && e.1 != state && decide (e.2 ≤ now) && decide (wrap (now - e.2) ≤ 600)

/-- A2: a state stored with a time far in the past was kept as fresh, although its true age is
far above 600 s. The fixed filter drops it. -/
theorem oauth_state_old_keeps_ancient :
    keepStateOld 2 1800000000 (1, -9223372036854775808) = true ∧
    ¬ ((1800000000 : Int) - (-9223372036854775808) ≤ 600) ∧
    keepState 2 1800000000 (1, -9223372036854775808) = false := by
  decide

end Finding

end PaperRustProof.Authz

#print axioms PaperRustProof.Authz.model_perms_sound
#print axioms PaperRustProof.Authz.object_gate_sound
#print axioms PaperRustProof.Authz.forbidden_only_with_view
#print axioms PaperRustProof.Authz.detail_gate_sound
#print axioms PaperRustProof.Authz.permitted_sound
#print axioms PaperRustProof.Authz.list_matches_detail
#print axioms PaperRustProof.Authz.user_can_change_sound
#print axioms PaperRustProof.Authz.owner_update_sound
#print axioms PaperRustProof.Authz.csrf_sound
#print axioms PaperRustProof.Authz.csrf_order
#print axioms PaperRustProof.Authz.unmask_mask
#print axioms PaperRustProof.Authz.authentication_order
#print axioms PaperRustProof.Authz.throttle_bound
#print axioms PaperRustProof.Authz.client_ip_not_forgeable
#print axioms PaperRustProof.Authz.pbkdf2_work_bounded
#print axioms PaperRustProof.Authz.b62_round_trip
#print axioms PaperRustProof.Authz.oauth_states_bounded
#print axioms PaperRustProof.Authz.Finding.b62_encode_old_loses_min
#print axioms PaperRustProof.Authz.Finding.oauth_state_old_keeps_ancient
