/-
  pl-settings: layering of the setting sources, validation, the write plan, export masking.

  Rust modelled (crates/pl-settings/src):
  * layer.rs      `lookup_origin`, `Settings::build` (rule N, rule C/D/X, the effective `Env`)
  * value.rs      `parse_from_env`, the `Ty::Int { min, max }` arm
  * store.rs      `plan` (what `apply` may write), `mask`, `export_locked`, `import_changes`
                  (masked secrets)
  * appconfig.rs  `truthy`, `column_wins`, `resolve` (rule AC)
  and, because the effective environment is built with them, from crates/pl-core/src/config.rs:
  `Env::get`, `Env::apply_overlay` (the same definitions as in Core.lean, repeated here because
  proof files do not import each other).

  Modelling assumptions:
  * A setting is the list `cs` of its environment names in search order. `def.env_names()` and
    `pl_core::config::candidates(def.key)` are taken to be this same list, and no two settings
    share a name.
  * An `Env` is two partial maps: `proc` (names set in the process environment; desktop-managed
    names count as process, they only change the label of the source) and `file` (names that came
    from the configuration file).
  * The database row of a setting is `none`, a readable value or `Unreadable` (a secret that
    cannot be decrypted with the current key). SQL and the encryption itself are not modelled.
  * Validation: the integer parser is taken as given; its result is an integer or "not a number".
    Only the bounds check is modelled exactly. Other types (float, choice, cron, time zone, URL,
    JSON) are not modelled.
  * `plan`: each change is classified in the order of the code (unknown key, not writable, locked
    by the process environment, invalid, accepted); `apply` writes exactly the planned rows.
-/

namespace PaperRustProof.Settings

/-! ## 1. Rule N: process environment > database > configuration file > default -/

inductive Source where
  | default
  | env
  | file
  | db
deriving DecidableEq

inductive DbValue (V : Type) where
  | plain (v : V)
  | unreadable
deriving DecidableEq

structure Entry (V : Type) where
  value : Option V
  source : Source
  locked : Bool
deriving DecidableEq

/-- `db.and_then(|r| match &r.value { Plain(v) => Some(v), Unreadable => None })`. -/
def dbPlain {V : Type} : Option (DbValue V) → Option V
  | some (.plain v) => some v
  | _ => none

/-- The rule-N branch of `Settings::build`. `process` / `file` are the results of
    `lookup_origin(env, def, false / true)`. -/
def buildN {V : Type} (process file : Option V) (db : Option (DbValue V)) (dflt : Option V) : Entry V :=
  match process with
  | some v => ⟨some v, .env, true⟩
  | none =>
    match dbPlain db with
    | some v => ⟨some v, .db, false⟩
    | none =>
      match file with
      | some v => ⟨some v, .file, false⟩
      | none => ⟨dflt, .default, false⟩

/-- The rule C/D/X branch: environment only, never changeable in the interface. -/
def buildEnvOnly {V : Type} (process file dflt : Option V) : Entry V :=
  match process with
  | some v => ⟨some v, .env, true⟩
  | none =>
    match file with
    | some v => ⟨some v, .file, true⟩
    | none => ⟨dflt, .default, true⟩

/-- **Main theorem 1 (order of the sources).** The effective value is the first one present in
    the order process environment, database, file, default; the source label names exactly that
    layer; and the setting is locked exactly when the process environment sets it. -/
theorem buildN_precedence {V : Type} (process file : Option V) (db : Option (DbValue V)) (dflt : Option V) :
    (buildN process file db dflt).value = (process.or (dbPlain db)).or (file.or dflt) ∧
    ((buildN process file db dflt).locked = true ↔ process.isSome = true) ∧
    ((buildN process file db dflt).source = .env ↔ process.isSome = true) ∧
    ((buildN process file db dflt).source = .db ↔ process = none ∧ (dbPlain db).isSome = true) ∧
    ((buildN process file db dflt).source = .file ↔ process = none ∧ dbPlain db = none ∧ file.isSome = true) := by
  unfold buildN
  cases process <;> cases hdb : dbPlain db <;> cases file <;> simp

/-- **Main theorem 2 (an unreadable secret never becomes a value).** A row that cannot be
    decrypted behaves exactly like no row: the next layer applies. -/
theorem buildN_unreadable {V : Type} (process file dflt : Option V) :
    buildN process file (some .unreadable) dflt = buildN process file none dflt := rfl

/-- **Main theorem 3 (bootstrap and environment-only settings).** Outside rule N the entry is
    always locked and, having no database argument at all, cannot be influenced by stored rows;
    its value is the process value, else the file value, else the default. -/
theorem buildEnvOnly_spec {V : Type} (process file dflt : Option V) :
    (buildEnvOnly process file dflt).locked = true ∧
    (buildEnvOnly process file dflt).value = (process.or file).or dflt := by
  unfold buildEnvOnly
  cases process <;> cases file <;> simp

/-! ## 2. The effective environment handed to the rest of the server -/

structure Env (N V : Type) where
  proc : N → Option V
  file : N → Option V

/-- `Env::get` (after finding C3 in Core.lean): process names first, then any name. -/
def Env.get {N V : Type} (e : Env N V) (cs : List N) : Option V :=
  (cs.findSome? e.proc).or (cs.findSome? fun n => (e.proc n).or (e.file n))

/-- `Env::apply_overlay` for one stored value. -/
def Env.overlay {N V : Type} [DecidableEq N] (e : Env N V) (cs : List N) (k : N) (v : V) : Env N V :=
  if cs.any (fun n => (e.proc n).isSome) = true then e
  else { proc := fun n => if n = k then some v else if n ∈ cs then none else e.proc n,
         file := fun n => if n ∈ cs then none else e.file n }

/-- The effective environment after the fix, seen from one setting: `overlay.push((def, dv))`
    happens only in the "database" branch; `Env::with_overlay` then applies it. -/
def effective {N V : Type} [DecidableEq N] (e : Env N V) (cs : List N) (k : N) (db : Option (DbValue V)) : Env N V :=
  match cs.findSome? e.proc, dbPlain db with
  | none, some v => e.overlay cs k v
  | _, _ => e

/-- The code before the fix, as soon as any setting had a stored value: the environment was
    rebuilt from the bare variables (`Env::from_pairs`), so every name counted as "process". -/
def flatten {N V : Type} (e : Env N V) : Env N V :=
  ⟨fun n => (e.proc n).or (e.file n), fun _ => none⟩

theorem findSome_isSome {α β : Type} (l : List α) (f : α → Option β) (h : ∃ a ∈ l, (f a).isSome = true) :
    (l.findSome? f).isSome = true := by
  induction l with
  | nil =>
    obtain ⟨a, ha, _⟩ := h
    cases ha
  | cons x t ih =>
    cases hx : f x with
    | some b => simp [hx]
    | none =>
      simp only [List.findSome?_cons, hx]
      apply ih
      obtain ⟨a, ha, hfa⟩ := h
      rcases List.mem_cons.mp ha with rfl | ht
      · rw [hx] at hfa
        cases hfa
      · exact ⟨a, ht, hfa⟩

theorem findSome_congr {α β : Type} (l : List α) (f g : α → Option β) (h : ∀ a ∈ l, f a = g a) :
    l.findSome? f = l.findSome? g := by
  induction l with
  | nil => rfl
  | cons x t ih =>
    simp only [List.findSome?_cons]
    rw [h x (List.mem_cons_self ..), ih (fun a ha => h a (List.mem_cons_of_mem _ ha))]

theorem findSome_single {α β : Type} [DecidableEq α] (l : List α) (k : α) (v : β) (f : α → Option β)
    (hk : k ∈ l) (hf : ∀ a ∈ l, f a = if a = k then some v else none) : l.findSome? f = some v := by
  induction l with
  | nil => cases hk
  | cons x t ih =>
    simp only [List.findSome?_cons]
    rw [hf x (List.mem_cons_self ..)]
    by_cases hx : x = k
    · rw [ite_eq_left hx]
    · rw [ite_eq_right hx]
      rcases List.mem_cons.mp hk with rfl | ht
      · exact absurd rfl hx
      · exact ih ht (fun a ha => hf a (List.mem_cons_of_mem _ ha))

theorem proc_all_none {N V : Type} (e : Env N V) (cs : List N) (hp : cs.findSome? e.proc = none) :
    ∀ n ∈ cs, e.proc n = none := by
  intro n hn
  cases hpn : e.proc n with
  | none => rfl
  | some y =>
    have := findSome_isSome cs e.proc ⟨n, hn, by rw [hpn]; rfl⟩
    rw [hp] at this
    cases this

/-- **Main theorem 4 (what the page shows is what the server uses).** For every rule-N setting the
    value the rest of the server reads from the effective environment is the value of the entry
    built for the settings page (before the default is filled in): process environment, else the
    readable database value, else the file. -/
theorem effective_agrees {N V : Type} [DecidableEq N] (e : Env N V) (cs : List N) (k : N)
    (db : Option (DbValue V)) (hk : k ∈ cs) :
    (effective e cs k db).get cs = (buildN (cs.findSome? e.proc) (cs.findSome? e.file) db none).value := by
  have hnoproc : cs.findSome? e.proc = none → e.get cs = cs.findSome? e.file := by
    intro hp
    have hall := proc_all_none e cs hp
    unfold Env.get
    rw [hp, findSome_congr cs (fun n => (e.proc n).or (e.file n)) e.file (fun a ha => by simp [hall a ha])]
    rfl
  cases hp : cs.findSome? e.proc with
  | some x =>
    have : effective e cs k db = e := by simp [effective, hp]
    rw [this]
    unfold Env.get
    rw [hp]
    rfl
  | none =>
    have hall := proc_all_none e cs hp
    cases hdb : dbPlain db with
    | none =>
      have : effective e cs k db = e := by simp [effective, hp, hdb]
      rw [this, hnoproc hp]
      unfold buildN
      simp only [hdb]
      cases cs.findSome? e.file <;> rfl
    | some v =>
      have : effective e cs k db = e.overlay cs k v := by simp [effective, hp, hdb]
      rw [this]
      have hany : ¬ cs.any (fun n => (e.proc n).isSome) = true := by
        intro hc
        obtain ⟨n, hn, hsome⟩ := List.any_eq_true.mp hc
        rw [hall n hn] at hsome
        cases hsome
      unfold Env.overlay
      rw [ite_eq_right hany]
      unfold Env.get
      have h1 : cs.findSome? (fun n => if n = k then some v else if n ∈ cs then none else e.proc n) = some v := by
        apply findSome_single cs k v _ hk
        intro a ha
        by_cases hak : a = k
        · simp [hak]
        · simp [hak, ha]
      simp only [h1]
      unfold buildN
      simp only [hdb]
      rfl

/-- A stored value of one setting does not change what another setting reads. -/
theorem effective_frame {N V : Type} [DecidableEq N] (e : Env N V) (cs cs' : List N) (k : N)
    (db : Option (DbValue V)) (hk : k ∈ cs) (hdis : ∀ n ∈ cs', n ∉ cs) :
    (effective e cs k db).get cs' = e.get cs' := by
  unfold effective
  split
  · unfold Env.overlay
    split
    · rfl
    · have hne : ∀ n ∈ cs', n ≠ k := fun n hn hnk => hdis n hn (hnk ▸ hk)
      unfold Env.get
      simp only
      rw [findSome_congr cs' _ e.proc (fun a ha => by simp [hne a ha, hdis a ha]),
        findSome_congr cs' (fun n => ((if n = k then some _ else if n ∈ cs then none else e.proc n).or
          (if n ∈ cs then none else e.file n))) (fun n => (e.proc n).or (e.file n))
          (fun a ha => by simp [hne a ha, hdis a ha])]
  · rfl

/-! ## 3. Validation of integer settings -/

/-- The bounds check of the `Ty::Int { min, max }` arm of `parse_from_env`. -/
def checkInt (min max : Option Int) (v : Int) : Bool :=
  (match min with
    | some m => decide (m ≤ v)
    | none => true) &&
  (match max with
    | some m => decide (v ≤ m)
    | none => true)

/-- **Main theorem 5 (every out-of-range integer is rejected).** The check passes exactly for the
    values inside the declared bounds, both ends included. -/
theorem checkInt_iff (min max : Option Int) (v : Int) :
    checkInt min max v = true ↔ (∀ m, min = some m → m ≤ v) ∧ (∀ m, max = some m → v ≤ m) := by
  unfold checkInt
  cases min <;> cases max <;> simp

/-! ## 4. The write plan (`plan`, executed by `apply`) -/

/-- One requested change, reduced to what `plan` looks at. `input = none` is "reset to the lower
    layers"; `some none` is a text that is not an integer; `some (some v)` an integer. -/
structure Change where
  known : Bool
  writable : Bool
  processLocked : Bool
  min : Option Int
  max : Option Int
  input : Option (Option Int)

inductive Kind where
  | unknown
  | notWritable
  | locked
  | invalid
  | ok (row : Option Int)

/-- The checks of one loop iteration, in the order of the code. -/
def kind (c : Change) : Kind :=
  if c.known = false then .unknown
  else if c.writable = false then .notWritable
  else if c.processLocked = true then .locked
  else
    match c.input with
    | none => .ok none
    | some none => .invalid
    | some (some v) => if checkInt c.min c.max v = true then .ok (some v) else .invalid

inductive PlanError where
  | unknown
  | notWritable
  | lockedByEnvironment
  | invalid
deriving DecidableEq

/-- The loop of `plan`: unknown and non-writable keys end it at once; locked and invalid ones are
    collected and reported after the loop (locked first). -/
def planAux : List Kind → List (Option Int) → Nat → Nat → Except PlanError (List (Option Int))
  | [], out, inv, lck => if lck ≠ 0 then .error .lockedByEnvironment else if inv ≠ 0 then .error .invalid else .ok out
  | .unknown :: _, _, _, _ => .error .unknown
  | .notWritable :: _, _, _, _ => .error .notWritable
  | .locked :: r, out, inv, lck => planAux r out inv (lck + 1)
  | .invalid :: r, out, inv, lck => planAux r out (inv + 1) lck
  | .ok row :: r, out, inv, lck => planAux r (out ++ [row]) inv lck

def plan (cs : List Change) : Except PlanError (List (Option Int)) := planAux (cs.map kind) [] 0 0

theorem planAux_ok (ks : List Kind) (acc out : List (Option Int)) (inv lck : Nat)
    (h : planAux ks acc inv lck = .ok out) :
    inv = 0 ∧ lck = 0 ∧ ∃ rows, ks = rows.map Kind.ok ∧ out = acc ++ rows := by
  induction ks generalizing acc inv lck with
  | nil =>
    simp only [planAux] at h
    split at h
    · cases h
    · split at h
      · cases h
      · cases h
        exact ⟨by omega, by omega, [], rfl, by simp⟩
  | cons x r ih =>
    cases x with
    | unknown => cases h
    | notWritable => cases h
    | locked =>
      have := ih acc inv (lck + 1) h
      omega
    | invalid =>
      have := ih acc (inv + 1) lck h
      omega
    | ok row =>
      obtain ⟨h1, h2, rows, h3, h4⟩ := ih (acc ++ [row]) inv lck h
      exact ⟨h1, h2, row :: rows, by simp [h3], by simp [h4]⟩

theorem kind_ok {c : Change} {row : Option Int} (h : kind c = .ok row) :
    c.known = true ∧ c.writable = true ∧ c.processLocked = false ∧ c.input = some <$> row ∧
      ∀ v, row = some v → checkInt c.min c.max v = true := by
  unfold kind at h
  split at h
  · cases h
  · split at h
    · cases h
    · split at h
      · cases h
      · rename_i h1 h2 h3
        have hk : c.known = true := by cases hc : c.known <;> simp_all
        have hw : c.writable = true := by cases hc : c.writable <;> simp_all
        have hl : c.processLocked = false := by cases hc : c.processLocked <;> simp_all
        split at h
        · rename_i hin
          cases h
          exact ⟨hk, hw, hl, by simp [hin], by intro v hv; cases hv⟩
        · cases h
        · rename_i v hin
          split at h
          · rename_i hchk
            cases h
            exact ⟨hk, hw, hl, by simp [hin], by intro v' hv'; cases hv'; exact hchk⟩
          · cases h

/-- **Main theorem 6 (all or nothing, and nothing forbidden is written).** If `plan` succeeds,
    then every single requested change was for a known, writable key that the process environment
    does not lock, every written integer lies inside its bounds, and the rows written are exactly
    the requested ones, in order. Hence one unknown, bootstrap, locked or out-of-range entry in a
    request means that nothing of the request is written. -/
theorem plan_sound (cs : List Change) (out : List (Option Int)) (h : plan cs = .ok out) :
    out.length = cs.length ∧
    ∀ c ∈ cs, c.known = true ∧ c.writable = true ∧ c.processLocked = false ∧
      ∀ v, c.input = some (some v) → (∀ m, c.min = some m → m ≤ v) ∧ (∀ m, c.max = some m → v ≤ m) := by
  obtain ⟨_, _, rows, hrows, hout⟩ := planAux_ok _ _ _ _ _ h
  simp only [List.nil_append] at hout
  subst hout
  constructor
  · have := congrArg List.length hrows
    simpa using this.symm
  · intro c hc
    have hmem : kind c ∈ out.map Kind.ok := hrows ▸ List.mem_map_of_mem hc
    obtain ⟨row, _, hrow⟩ := List.mem_map.mp hmem
    obtain ⟨hk, hw, hl, hin, hchk⟩ := kind_ok hrow.symm
    refine ⟨hk, hw, hl, ?_⟩
    intro v hv
    rw [hv] at hin
    cases row with
    | none => cases hin
    | some v' =>
      simp only [Option.map_eq_map, Option.map_some, Option.some.injEq] at hin
      subst hin
      exact (checkInt_iff c.min c.max v).mp (hchk v rfl)

/-- The other direction: a request of acceptable changes is planned completely. -/
theorem plan_complete (cs : List Change) (h : ∀ c ∈ cs, ∃ row, kind c = .ok row) :
    ∃ out, plan cs = .ok out := by
  unfold plan
  suffices ∀ acc, ∃ out, planAux (cs.map kind) acc 0 0 = .ok out from this []
  induction cs with
  | nil => intro acc; exact ⟨acc, rfl⟩
  | cons c r ih =>
    intro acc
    obtain ⟨row, hrow⟩ := h c (List.mem_cons_self ..)
    simp only [List.map_cons, hrow, planAux]
    exact ih (fun c' hc' => h c' (List.mem_cons_of_mem _ hc')) _

/-! ## 5. Secrets in history and export -/

inductive Out (V : Type) where
  | str (v : V)
  | maskedSet
  | maskedUnreadable
deriving DecidableEq

/-- `export_locked`, one row of `paperrust_setting`. -/
def exportValue {V : Type} (dv : DbValue V) (secret includeSecrets : Bool) : Out V :=
  match dv, secret, includeSecrets with
  | .plain v, false, _ => .str v
  | .plain v, true, true => .str v
  | .plain _, true, false => .maskedSet
  | .unreadable, _, _ => .maskedUnreadable

/-- `mask` (history rows and audit): a secret is replaced by the constant `mask`. -/
def maskValue {V : Type} (mask : V) (secret : Bool) (v : Option V) : Option V :=
  v.map fun x => if secret = true then mask else x

/-- `import_changes`, one entry: a masked secret is skipped, anything else becomes a change. -/
def importValue {V : Type} : Out V → Option V
  | .str v => some v
  | _ => none

/-- **Main theorem 7 (no secret in an export without `include_secrets`, none in the history).**
    The exported form of a secret row is the same whatever the secret is; likewise the history
    text. Importing such an export does not touch the stored secret. -/
theorem secrets_masked {V : Type} (mask : V) (v v' : V) :
    exportValue (.plain v) true false = exportValue (.plain v') true false ∧
    maskValue mask true (some v) = maskValue mask true (some v') ∧
    importValue (exportValue (.plain v) true false) = none ∧
    (∀ s i, importValue (exportValue (DbValue.unreadable : DbValue V) s i) = none) := by
  refine ⟨rfl, rfl, rfl, ?_⟩
  intro s i
  cases s <;> cases i <;> rfl

/-- Non-secret values and explicitly requested secrets survive export and import unchanged. -/
theorem export_import_round_trip {V : Type} (v : V) (secret includeSecrets : Bool)
    (h : secret = false ∨ includeSecrets = true) :
    importValue (exportValue (.plain v) secret includeSecrets) = some v := by
  cases secret <;> cases includeSecrets <;> simp_all [exportValue, importValue]

/-! ## 6. Rule AC (`paperless_applicationconfiguration` column or environment) -/

/-- A column value, reduced to what `truthy` looks at. -/
inductive Col where
  | null
  | bool (b : Bool)
  | other (truthy : Bool)

def truthy : Col → Bool
  | .null => false
  | .bool b => b
  | .other t => t

/-- `column_wins`: boolean settings use `is not None`, all others Python truthiness. -/
def columnWins (isBool : Bool) (c : Col) : Bool :=
  if isBool = true then
    match c with
    | .null => false
    | _ => true
  else truthy c

/-- `resolve`: value and `from_column`. -/
def resolveAc {V : Type} (isBool : Bool) (c : Col) (colValue env dflt : Option V) : Option V × Bool :=
  if columnWins isBool c = true then (colValue, true) else (env.or dflt, false)

/-- **Main theorem 8 (rule AC).** A NULL column never applies; an explicit `false` in a boolean
    column does apply (it is not overridden by the environment); an empty value in a non-boolean
    column falls back to environment, then default. -/
theorem resolveAc_spec {V : Type} (isBool : Bool) (colValue env dflt : Option V) :
    resolveAc isBool .null colValue env dflt = (env.or dflt, false) ∧
    resolveAc true (.bool false) colValue env dflt = (colValue, true) ∧
    resolveAc false (.other false) colValue env dflt = (env.or dflt, false) ∧
    resolveAc false (.other true) colValue env dflt = (colValue, true) := by
  cases isBool <;> simp [resolveAc, columnWins, truthy]

namespace Finding

def s1Env : Env Bool Nat :=
  ⟨fun n => if n = false then some 1 else none, fun n => if n = true then some 2 else none⟩

/-- **Finding S1.** Names in search order: `true` = `PAPERRUST_X`, `false` = `PAPERLESS_X`. The
    process environment sets `PAPERLESS_X = 1`, the configuration file `PAPERRUST_X = 2`, and some
    other setting has a stored value (so the environment was rebuilt). The settings page showed 1
    (locked by the environment), but the server read 2 from the rebuilt environment. After the
    fix both are 1. -/
theorem s1_page_and_server_disagreed :
    (buildN ([true, false].findSome? s1Env.proc) ([true, false].findSome? s1Env.file) none none).value = some 1 ∧
    (flatten s1Env).get [true, false] = some 2 ∧
    (effective s1Env [true, false] true none).get [true, false] = some 1 := by
  decide

end Finding

end PaperRustProof.Settings

#print axioms PaperRustProof.Settings.buildN_precedence
#print axioms PaperRustProof.Settings.buildN_unreadable
#print axioms PaperRustProof.Settings.buildEnvOnly_spec
#print axioms PaperRustProof.Settings.effective_agrees
#print axioms PaperRustProof.Settings.effective_frame
#print axioms PaperRustProof.Settings.checkInt_iff
#print axioms PaperRustProof.Settings.plan_sound
#print axioms PaperRustProof.Settings.plan_complete
#print axioms PaperRustProof.Settings.secrets_masked
#print axioms PaperRustProof.Settings.export_import_round_trip
#print axioms PaperRustProof.Settings.resolveAc_spec
#print axioms PaperRustProof.Settings.Finding.s1_page_and_server_disagreed
