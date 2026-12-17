/-
  pl-cli: exporter names, import path safety, ZIP reading/writing limits, user commands.

  Rust modelled (crates/pl-cli/src):
  * `export/exporter.rs`: the `generate_base_name` loop with `document_arcs` and `claim_names`
                          (finding CLI-2, before and after the fix)
  * `export/safepath.rs`: `is_safe_relative` (with `has_drive`), the join of `target_in` /
                          `source_in`, `arc_target`
  * `export/zip.rs`     : `sanitize_member`, `ZipReader::extract_filtered` (size budget, declared
                          size per entry), `ZipReader::open` (end record search, entry loop with
                          the cap `MAX_ENTRIES`, AUD-1e; ZIP64 extra field), `ZipWriter::finish`
                          (32-bit fields / ZIP64 extra), `ZipWriter::write_stream` (ZIP64 decision)
  * `users.rs`          : `createsuperuser` (`--no-input` before and after fix CLI-1, the
                          interactive password loop), `admin_password`, `manage_superuser`,
                          `changepassword`
  * `fuzzy.rs`          : the confirmation before `delete_documents`

  Modelling assumptions:
  * A path value is the list of its parts after splitting at `/` and `\` (both are separators in
    `is_safe_relative`); `Path::join` with a value that starts with a separator or a drive
    replaces the root (Unix and Windows rules). Resolution handles `..` (drop the last component),
    `.` and empty parts (skipped). Symbolic links are not modelled: `target_in` / `source_in`
    additionally canonicalize, which the lexical proof does not need.
  * Strings in the name and password sections are `String`s or lists of characters; `trim` is
    modelled by the predicate "only white space" (`p.trim().is_empty()`).
  * Exporter: a candidate (per counter) is given as its stem key (`with_suffix("")`) and its list
    of archive names (original, thumbnail, archive version as enabled). That the names of one
    document differ among themselves is taken as given (the original ends in its own suffix,
    which starts with `.`; the other two end in `-thumbnail.webp` / `-archive.pdf`, or lie in
    different folders with the prefix). The counter loop is modelled with a step budget; the Rust
    loop relies on new counters giving new names.
  * ZIP: the decoder of an entry is given by the sizes of the pieces it produces (any data, any
    compression ratio); CRC is not modelled.
-/

namespace PaperRustProof.Cli

/-! ## 1. Exported files: every archive name is handed out once (finding CLI-2) -/

/-- A name candidate of one document for one counter: stem key and archive names. -/
structure Cand where
  key : String
  arcs : List String

/-- `generate_document_targets` without the folder prefix for a base `stem ++ ext`. -/
def arcsOf (stem ext : String) (thumb archive : Bool) : List String :=
  [stem ++ ext] ++ (if thumb then [stem ++ "-thumbnail.webp"] else []) ++
    (if archive then [stem ++ "-archive.pdf"] else [])

namespace Finding

/-- The loop before the fix: a candidate is free when its stem is new (`exported.insert(unique)`). -/
def oldRun (fuel : Nat) : List (Nat → Cand) → List String → Option (List (List String))
  | [], _ => some []
  | g :: gs, exported =>
    let rec pick : Nat → Nat → Option Cand
      | 0, _ => none
      | f + 1, c => if (g c).key ∈ exported then pick f (c + 1) else some (g c)
    match pick fuel 0 with
    | none => none
    | some cd => (oldRun fuel gs (cd.key :: exported)).map (cd.arcs :: ·)

/-- **CLI-2 (before the fix).** Export without `--use-folder-prefix`: document A titled "x" (PDF
with archive version), then document B titled "x-archive" (PDF). The stems "x" and "x-archive"
differ, so both keep counter 0, and B's original and A's archive version get the same name
`x-archive.pdf`: one file overwrites the other (directory export: the staged copy replaces it;
ZIP: two entries, the importer keeps the last), and one document is restored with the wrong file.
upstream `document_exporter.py:513-570` has the same gap. -/
theorem old_names_collide :
    oldRun 3 [fun _ => ⟨"x", arcsOf "x" ".pdf" true true⟩, fun _ => ⟨"x-archive", arcsOf "x-archive" ".pdf" true true⟩] [] =
      some [["x.pdf", "x-thumbnail.webp", "x-archive.pdf"],
            ["x-archive.pdf", "x-archive-thumbnail.webp", "x-archive-archive.pdf"]] := by
  decide

end Finding

/-- `claim_names(exported, arc_names, unique, arcs)`. -/
def claimable (exported names : List String) (cd : Cand) : Bool :=
  !decide (cd.key ∈ exported) && cd.arcs.all (fun a => !decide (a ∈ names))

/-- The counter loop after the fix: first counter whose candidate is claimable. -/
def pick (g : Nat → Cand) (exported names : List String) : Nat → Nat → Option Cand
  | 0, _ => none
  | f + 1, c => if claimable exported names (g c) then some (g c) else pick g exported names f (c + 1)

/-- The document loop: `exported` and `arc_names` grow with every document. -/
def exportRun (fuel : Nat) : List (Nat → Cand) → List String → List String → Option (List (List String))
  | [], _, _ => some []
  | g :: gs, exported, names =>
    match pick g exported names fuel 0 with
    | none => none
    | some cd => (exportRun fuel gs (cd.key :: exported) (cd.arcs ++ names)).map (cd.arcs :: ·)

theorem pick_spec (g : Nat → Cand) (exported names : List String) :
    ∀ f c cd, pick g exported names f c = some cd → claimable exported names cd = true ∧ ∃ k, cd = g k := by
  intro f
  induction f with
  | zero => intro c cd h; simp [pick] at h
  | succ f ih =>
    intro c cd h
    simp only [pick] at h
    split at h
    · cases h; exact ⟨by assumption, c, rfl⟩
    · exact ih _ _ h

theorem exportRun_spec (fuel : Nat) (gs : List (Nat → Cand)) (hown : ∀ g ∈ gs, ∀ k, (g k).arcs.Nodup) :
    ∀ exported names out, exportRun fuel gs exported names = some out →
      out.flatten.Nodup ∧ ∀ a ∈ out.flatten, a ∉ names := by
  induction gs with
  | nil => intro e n out h; simp [exportRun] at h; subst h; simp
  | cons g gs ih =>
    intro exported names out h
    simp only [exportRun] at h
    split at h
    · cases h
    · rename_i cd hp
      obtain ⟨hcl, k, hk⟩ := pick_spec g exported names fuel 0 cd hp
      cases hrest : exportRun fuel gs (cd.key :: exported) (cd.arcs ++ names) with
      | none => rw [hrest] at h; cases h
      | some rest =>
        rw [hrest] at h
        simp only [Option.map_some] at h
        cases h
        have ⟨hnd, hout⟩ := ih (fun g' hg' => hown g' (List.mem_cons_of_mem _ hg')) _ _ rest hrest
        have hcd : cd.arcs.Nodup := by rw [hk]; exact hown g (by simp) k
        have hfree : ∀ a ∈ cd.arcs, a ∉ names := by
          intro a ha
          unfold claimable at hcl
          simp only [Bool.and_eq_true, Bool.not_eq_eq_eq_not, Bool.not_true, decide_eq_false_iff_not,
            List.all_eq_true] at hcl
          have := hcl.2 a ha
          simpa using this
        refine ⟨?_, ?_⟩
        · simp only [List.flatten_cons]
          rw [List.nodup_append]
          refine ⟨hcd, hnd, ?_⟩
          intro a ha b hb e
          subst e
          exact hout a hb (List.mem_append_left _ ha)
        · intro a ha
          simp only [List.flatten_cons, List.mem_append] at ha
          rcases ha with ha | ha
          · exact hfree a ha
          · intro hn; exact hout a ha (List.mem_append_right _ hn)

/-- **X1 (CLI-2 fixed).** Whatever the titles, templates and options: no two exported files get
the same archive name (originals, thumbnails, archive versions, across all documents), so no
file of the export overwrites another. -/
theorem export_names_distinct (fuel : Nat) (gs : List (Nat → Cand)) (hown : ∀ g ∈ gs, ∀ k, (g k).arcs.Nodup)
    (out : List (List String)) (h : exportRun fuel gs [] [] = some out) : out.flatten.Nodup :=
  (exportRun_spec fuel gs hown [] [] out h).1

/-- The finding's case after the fix: B moves to counter 1 (`x-archive_01.pdf`). -/
theorem fixed_case :
    exportRun 3 [fun _ => ⟨"x", arcsOf "x" ".pdf" true true⟩,
        fun c => if c = 0 then ⟨"x-archive", arcsOf "x-archive" ".pdf" true true⟩
          else ⟨"x-archive_01", arcsOf "x-archive_01" ".pdf" true true⟩] [] [] =
      some [["x.pdf", "x-thumbnail.webp", "x-archive.pdf"],
            ["x-archive_01.pdf", "x-archive_01-thumbnail.webp", "x-archive_01-archive.pdf"]] := by
  decide

/-- Without a collision the fix changes nothing: the first candidate whose stem is new is taken
exactly as before when none of its names is in use. -/
theorem no_collision_same_choice (g : Nat → Cand) (exported names : List String) (c : Nat)
    (hk : (g c).key ∉ exported) (hn : ∀ a ∈ (g c).arcs, a ∉ names) (f : Nat) :
    pick g exported names (f + 1) c = some (g c) := by
  have : claimable exported names (g c) = true := by
    simp only [claimable, hk, decide_false, Bool.not_false, Bool.true_and, List.all_eq_true]
    intro a ha; simpa using hn a ha
  simp only [pick, this, ↓reduceIte]

/-! ## 2. Paths of an import never leave the target directory -/

/-- `has_drive(part)`: second character `:`, first an ASCII letter. -/
def hasDrive (p : String) : Bool :=
  match p.toList with
  | c :: ':' :: _ => (c.isUpper || c.isLower)
  | _ => false

/-- `is_safe_relative(value)` on the parts of the value (split at `/` and `\`); `nul` = the value
contains NUL. The `Path` checks after the split refuse a subset of what the split already
refuses on both platforms. -/
def isSafe (parts : List String) (nul : Bool) : Bool :=
  match parts with
  | [] => false
  | first :: _ =>
    !(parts == [""]) && !nul && !(first == "") && !hasDrive first && !parts.contains ".."

/-- Lexical resolution of `root.join(value)` as the operating system opens it. -/
def resolve : List String → List String → List String
  | acc, [] => acc
  | acc, p :: ps =>
    if p = "" ∨ p = "." then resolve acc ps
    else if p = ".." then resolve acc.dropLast ps
    else resolve (acc ++ [p]) ps

/-- `root.join(value)`: a value that starts with a separator (first part empty) or a drive
replaces the root. -/
def joinPath (root parts : List String) : List String :=
  match parts with
  | first :: _ => if first = "" ∨ hasDrive first = true then resolve [] parts else resolve root parts
  | [] => root

theorem resolve_safe : ∀ (ps acc : List String), ".." ∉ ps →
    resolve acc ps = acc ++ ps.filter (fun p => !(p == "" || p == ".")) := by
  intro ps
  induction ps with
  | nil => intro acc _; simp [resolve]
  | cons p ps ih =>
    intro acc h
    simp only [List.mem_cons, not_or] at h
    simp only [resolve]
    by_cases h1 : p = "" ∨ p = "."
    · simp only [h1, ↓reduceIte]
      rw [ih acc h.2]
      rcases h1 with h1 | h1 <;> subst h1 <;> simp
    · have h2 : ¬ p = ".." := fun e => h.1 e.symm
      simp only [h1, h2, ↓reduceIte]
      rw [ih _ h.2]
      simp only [not_or] at h1
      simp [h1.1, h1.2]

/-- **X2.** A manifest path that passes `is_safe_relative` ends up inside the target root: the
root is kept and only plain names are added (no `..`, no `.`, no empty component). -/
theorem safe_path_stays_inside (root parts : List String) (nul : Bool) (h : isSafe parts nul = true) :
    ∃ added, joinPath root parts = root ++ added ∧ ∀ p ∈ added, p ≠ "" ∧ p ≠ "." ∧ p ≠ ".." := by
  cases parts with
  | nil => simp [isSafe] at h
  | cons first rest =>
    simp only [isSafe, Bool.and_eq_true, Bool.not_eq_eq_eq_not, Bool.not_true, beq_eq_false_iff_ne,
      ne_eq, List.contains_eq_mem, decide_eq_false_iff_not] at h
    obtain ⟨⟨⟨⟨_, _⟩, hf⟩, hd⟩, hdd⟩ := h
    have hd' : hasDrive first = false := by simpa using hd
    have hjoin : joinPath root (first :: rest) = resolve root (first :: rest) := by
      have hn : ¬ (first = "" ∨ hasDrive first = true) := by
        rintro (h | h)
        · exact hf h
        · rw [hd'] at h; cases h
      simp only [joinPath, hn, ↓reduceIte]
    rw [hjoin, resolve_safe _ _ hdd]
    refine ⟨_, rfl, ?_⟩
    intro p hp
    rw [List.mem_filter] at hp
    refine ⟨?_, ?_, ?_⟩
    · intro e; subst e; simp at hp
    · intro e; subst e; simp at hp
    · intro e; subst e; exact hdd hp.1

/-- Sharpness: the checks are needed. `../x` and `/etc/x` leave the root without them. -/
theorem unsafe_paths_escape :
    joinPath ["data", "originals"] ["..", "x"] = ["data", "x"] ∧
    joinPath ["data", "originals"] ["", "etc", "x"] = ["etc", "x"] ∧
    isSafe ["..", "x"] false = false ∧ isSafe ["", "etc", "x"] false = false := by
  decide

/-- Windows: a part with `:` as second character loses its first two characters. -/
def stripDrive (windows : Bool) (part : List Char) : List Char :=
  if windows = true ∧ part.length ≥ 2 ∧ part[1]? = some ':' then part.drop 2 else part

/-- Windows: `:<>|"?*` → `_`, then `trim_end_matches('.')`. -/
def winClean (windows : Bool) (part : List Char) : List Char :=
  if windows = true then
    ((part.map (fun c => if ":<>|\"?*".toList.contains c then '_' else c)).reverse.dropWhile (· == '.')).reverse
  else part

/-- One part of `sanitize_member` (`ZipFile._extract_member`): empty, `.` and `..` are skipped
(`none`), then the Windows clean-up; an empty result is skipped too. -/
def cleanPart (windows : Bool) (part : List Char) : Option (List Char) :=
  if stripDrive windows part = [] ∨ stripDrive windows part = ['.'] ∨ stripDrive windows part = ['.', '.'] then none
  else if winClean windows (stripDrive windows part) = [] then none
  else some (winClean windows (stripDrive windows part))

/-- `sanitize_member(dir, name)`: the added components (`dir` is pushed onto). -/
def sanitize (windows : Bool) (parts : List (List Char)) : List (List Char) := parts.filterMap (cleanPart windows)

theorem dropWhile_head_ne {l : List Char} : ∀ h t, (l.dropWhile (· == '.')) = h :: t → h ≠ '.' := by
  induction l with
  | nil => intro _ _ e; simp at e
  | cons x xs ih =>
    intro h t e
    simp only [List.dropWhile_cons] at e
    split at e
    · exact ih h t e
    · cases e; rename_i hx; simpa using hx

theorem winClean_not_dot (l : List Char) :
    winClean true l ≠ ['.'] ∧ winClean true l ≠ ['.', '.'] := by
  simp only [winClean, ↓reduceIte]
  refine ⟨fun e => ?_, fun e => ?_⟩
  · have := congrArg List.reverse e
    rw [List.reverse_reverse] at this
    exact dropWhile_head_ne _ _ this rfl
  · have := congrArg List.reverse e
    rw [List.reverse_reverse] at this
    exact dropWhile_head_ne _ _ this rfl

/-- **X3.** Every component that `sanitize_member` adds below the unpack directory is a plain
name: never empty, `.` or `..`, on Unix and on Windows (where it also never ends in a dot). So no
archive member is written outside the fresh import directory (it never creates links). -/
theorem zip_member_stays_inside (windows : Bool) (parts : List (List Char)) :
    ∀ p ∈ sanitize windows parts, p ≠ [] ∧ p ≠ ['.'] ∧ p ≠ ['.', '.'] := by
  intro p hp
  unfold sanitize at hp
  rw [List.mem_filterMap] at hp
  obtain ⟨q, _, hq⟩ := hp
  unfold cleanPart at hq
  by_cases h1 : stripDrive windows q = [] ∨ stripDrive windows q = ['.'] ∨ stripDrive windows q = ['.', '.']
  · simp only [h1, ↓reduceIte] at hq; cases hq
  · by_cases h2 : winClean windows (stripDrive windows q) = []
    · simp only [h1, h2, ↓reduceIte] at hq; cases hq
    · simp only [h1, h2, ↓reduceIte, Option.some.injEq] at hq
      subst hq
      cases windows with
      | false =>
        simp only [winClean, Bool.false_eq_true, ↓reduceIte] at h2 ⊢
        simp only [not_or] at h1
        exact ⟨h1.1, h1.2.1, h1.2.2⟩
      | true => exact ⟨h2, winClean_not_dot _⟩

/-! ## 3. ZIP import: never more bytes on disk than the unzip limit -/

/-- Writing one entry: `buf` pieces from the decoder; a piece that would pass the declared size is
refused before it is written. Result: bytes on disk, success (declared size reached exactly). -/
def writeEntry (decl : Nat) : List Nat → Nat → Nat × Bool
  | [], w => (w, w == decl)
  | n :: ns, w => if w + n > decl then (w, false) else writeEntry decl ns (w + n)

theorem writeEntry_le (decl : Nat) : ∀ ns w, w ≤ decl → (writeEntry decl ns w).1 ≤ decl := by
  intro ns
  induction ns with
  | nil => intro w h; simpa [writeEntry]
  | cons n ns ih =>
    intro w h
    simp only [writeEntry]
    split
    · exact h
    · exact ih _ (by omega)

/-- An archive entry after the `keep` filter: directory flag, declared size, decoder output. -/
structure Ent where
  dir : Bool
  decl : Nat
  pieces : List Nat

def sumDecl : List Ent → Nat
  | [] => 0
  | e :: es => e.decl + sumDecl es

/-- The unpack loop (after the budget check): bytes on disk and success. Stops at the first error. -/
def unpack : List Ent → Nat × Bool
  | [] => (0, true)
  | e :: es =>
    if e.dir then unpack es
    else
      let r := writeEntry e.decl e.pieces 0
      if r.2 then ((unpack es).1 + r.1, (unpack es).2) else (r.1, false)

theorem unpack_le : ∀ es, (unpack es).1 ≤ sumDecl es := by
  intro es
  induction es with
  | nil => simp [unpack, sumDecl]
  | cons e es ih =>
    simp only [unpack, sumDecl]
    have hw := writeEntry_le e.decl e.pieces 0 (Nat.zero_le _)
    split
    · omega
    · split <;> simp only <;> omega

/-- `extract_filtered(dir, max_total, keep)`: the declared sizes must fit (`checked_add`, then
`total > max_total` refuses before anything is written). -/
def extract (maxTotal : Nat) (es : List Ent) : Nat × Bool :=
  if sumDecl es > maxTotal then (0, false) else unpack es

/-- **X4.** Whatever the archive declares and whatever its compressed data expand to (zip bombs,
lying size fields, any method): the bytes the import writes to disk never exceed the unzip
limit (`PAPERRUST_IMPORT_MAX_UNZIPPED_BYTES` or 1 GiB + 100 × archive size), also when it stops
with an error halfway; a successful unpack wrote every entry with exactly its declared size. -/
theorem unzip_within_limit (maxTotal : Nat) (es : List Ent) :
    (extract maxTotal es).1 ≤ maxTotal ∧
    ((extract maxTotal es).2 = true → ∀ e ∈ es, e.dir = false → (writeEntry e.decl e.pieces 0).2 = true) := by
  unfold extract
  split
  · simp
  · rename_i hle
    refine ⟨by have := unpack_le es; omega, ?_⟩
    intro hok
    clear hle
    induction es with
    | nil => simp
    | cons e es ih =>
      intro e' he' hd
      simp only [unpack] at hok
      split at hok
      · rename_i hdir
        rcases List.mem_cons.mp he' with h | h
        · subst h; rw [hdir] at hd; cases hd
        · exact ih hok e' h hd
      · split at hok
        · rename_i hw
          rcases List.mem_cons.mp he' with h | h
          · subst h; exact hw
          · exact ih hok e' h hd
        · cases hok

/-! ## 4. ZIP reader: bounded central directory, entry cap (AUD-1e), index bounds -/

def MAX_CENTRAL_DIR : Nat := 256 * 1024 * 1024
def MAX_ENTRIES : Nat := 1000000

/-- The entry loop of `ZipReader::open`: `rest` = the variable lengths `nl + el + kl` of the
entries found at `p`, `p + 46 ≤ cd.len()` (magic checked). `none` = refused. -/
def entryLoop (cdLen maxE : Nat) : List Nat → Nat → Nat → Option Nat
  | [], _, n => some n
  | v :: vs, p, n =>
    if p + 46 ≤ cdLen then
      if n ≥ maxE then none
      else if p + 46 + v ≤ cdLen then entryLoop cdLen maxE vs (p + 46 + v) (n + 1)
      else none   -- `cd.get(..)` out of range → bad()
    else some n

theorem entryLoop_spec (cdLen maxE : Nat) :
    ∀ vs p n r, entryLoop cdLen maxE vs p n = some r → n * 46 + 0 ≤ p + 0 → n ≤ maxE →
      r ≤ maxE ∧ r * 46 ≤ max (p + 0) cdLen ∧ n ≤ r := by
  intro vs
  induction vs with
  | nil => intro p n r h h1 h2; simp [entryLoop] at h; subst h; refine ⟨h2, ?_, Nat.le_refl _⟩; omega
  | cons v vs ih =>
    intro p n r h h1 h2
    simp only [entryLoop] at h
    split at h
    · rename_i hp
      split at h
      · cases h
      · rename_i hn
        split at h
        · rename_i hv
          have := ih _ _ r h (by omega) (by omega)
          refine ⟨this.1, ?_, by omega⟩
          omega
        · cases h
    · cases h; refine ⟨h2, by omega, Nat.le_refl _⟩

/-- **X5.** `ZipReader::open` keeps at most `MAX_ENTRIES` entries, each at least 46 bytes of a
central directory of at most 256 MiB, and never reads past it; so an import never plans more
than a million files, whatever the end record claims (AUD-1e). -/
theorem entries_bounded (cdLen : Nat) (vs : List Nat) (r : Nat)
    (h : entryLoop cdLen MAX_ENTRIES vs 0 0 = some r) : r ≤ MAX_ENTRIES ∧ r * 46 ≤ cdLen := by
  have := entryLoop_spec cdLen MAX_ENTRIES vs 0 0 r h (by omega) (by simp [MAX_ENTRIES])
  exact ⟨this.1, by omega⟩

/-- The end record search: `(0..tail.len().saturating_sub(21)).rev()`, then reads up to
`eocd + 20`. -/
theorem eocd_reads_in_bounds (tailLen i : Nat) (hi : i < tailLen - 21) : i + 20 + 2 ≤ tailLen := by omega

/-- The ZIP64 extra field parser: values are taken in the order file size, compressed size,
offset, each only if its 32-bit field is `0xFFFFFFFF` and 8 bytes remain. -/
def MAX32 : Nat := 4294967295
def ZIP64_LIMIT : Nat := 2147483647

def takeIf (f : Nat) (extra : List Nat) : Nat × List Nat :=
  if f = MAX32 then (match extra with | v :: rest => (v, rest) | [] => (f, [])) else (f, extra)

def readSizes (f32 c32 o32 : Nat) (extra : List Nat) : Nat × Nat × Nat :=
  let (fs, e1) := takeIf f32 extra
  let (cs, e2) := takeIf c32 e1
  let (off, _) := takeIf o32 e2
  (fs, cs, off)

/-- `ZipWriter::finish`: a value above `ZIP64_LIMIT` is written as `0xFFFFFFFF` and appended to
the extra field. -/
def enc (v : Nat) : Nat × List Nat := if v > ZIP64_LIMIT then (MAX32, [v]) else (v, [])

theorem takeIf_enc (v : Nat) (rest : List Nat) : takeIf (enc v).1 ((enc v).2 ++ rest) = (v, rest) := by
  unfold enc takeIf
  by_cases h : v > ZIP64_LIMIT
  · simp [h]
  · have : v ≠ MAX32 := by simp [ZIP64_LIMIT, MAX32] at *; omega
    simp [h, this]

/-- **X6.** Writer and reader agree on every size and offset: whatever the file size, compressed
size and header offset (below 2^64), the reader recovers exactly the three values the writer
stored, with or without ZIP64. -/
theorem zip64_round_trip (fs cs off : Nat) :
    readSizes (enc fs).1 (enc cs).1 (enc off).1 ((enc fs).2 ++ (enc cs).2 ++ (enc off).2) = (fs, cs, off) := by
  have h3 : takeIf (enc off).1 (enc off).2 = (off, []) := by
    have := takeIf_enc off []; rwa [List.append_nil] at this
  unfold readSizes
  rw [List.append_assoc, takeIf_enc fs]
  dsimp only
  rw [takeIf_enc cs]
  dsimp only
  rw [h3]

/-- `write_stream`: ZIP64 is decided from the size hint; a file that turns out larger without
ZIP64 is an error, so a 32-bit local header never holds a truncated size. -/
def writeStreamOk (zip64 : Bool) (fileSize compSize : Nat) : Bool :=
  zip64 || !(decide (fileSize > ZIP64_LIMIT) || decide (compSize > ZIP64_LIMIT))

theorem local_header_exact (zip64 : Bool) (fs cs : Nat) (h : writeStreamOk zip64 fs cs = true) (hz : zip64 = false) :
    fs ≤ ZIP64_LIMIT ∧ cs ≤ ZIP64_LIMIT ∧ fs < 2 ^ 32 ∧ cs < 2 ^ 32 := by
  subst hz
  simp [writeStreamOk, ZIP64_LIMIT] at h ⊢
  omega

/-! ## 5. User commands -/

/-- `p.trim().is_empty()` (Rust `trim`: Unicode white space; modelled by `Char.isWhitespace`). -/
def blank (p : List Char) : Bool := p.all Char.isWhitespace

/-- `admin_password(raw)`. -/
def adminPassword (raw : Option (List Char)) : Option (List Char) :=
  match raw with
  | some p => if blank p then none else some p
  | none => none

/-- What `create_superuser` stores: `make_password(p)` (usable) or `make_unusable_password()`. -/
inductive Pw where
  | usable (p : List Char)
  | unusable
deriving DecidableEq

def storeSuper (password : Option (List Char)) : Pw :=
  match password with
  | some p => .usable p
  | none => .unusable

namespace Finding

/-- `createsuperuser --no-input` before the fix: `DJANGO_SUPERUSER_PASSWORD` taken as it is. -/
def noinputOld (env : Option (List Char)) : Pw := storeSuper env

/-- **CLI-1 (before the fix).** A template that ships `DJANGO_SUPERUSER_PASSWORD=` empty creates a
superuser whose password is the empty string; Django's `ModelBackend` path of PaperRust's
authentication (`authn.rs`, HTTP Basic auth `admin:`) accepts it. -/
theorem old_empty_password_usable : noinputOld (some []) = .usable [] := rfl

end Finding

/-- `createsuperuser --no-input` after the fix. -/
def noinput (env : Option (List Char)) : Pw := storeSuper (adminPassword env)

/-- The interactive password loop of `createsuperuser`: attempts `(p1, p2, bypass answer)`;
`valid` = no validator error. `none` = cancelled / no more input. -/
def interactive (valid : List Char → Bool) : List (List Char × List Char × Bool) → Option (List Char)
  | [] => none
  | (p1, p2, bypass) :: rest =>
    if p1 ≠ p2 then interactive valid rest
    else if blank p1 then interactive valid rest
    else if !valid p1 && !bypass then interactive valid rest
    else some p1

/-- `manage_superuser`: creates only if no user of that name and no superuser exists. -/
def manageSuper (nameTaken : Bool) (supers : Nat) (env : Option (List Char)) : Option Pw :=
  if nameTaken then none
  else if supers > 0 then none
  else match adminPassword env with
    | none => none
    | some p => some (storeSuper (some p))

/-- `changepassword`: at most three attempts. -/
def changePw (valid : List Char → Bool) : Nat → List (List Char × List Char) → Option (List Char)
  | 0, _ => none
  | _, [] => none
  | n + 1, (p1, p2) :: rest =>
    if p1 ≠ p2 then changePw valid n rest
    else if !valid p2 then changePw valid n rest
    else some p2

theorem interactive_spec (valid : List Char → Bool) :
    ∀ att p, interactive valid att = some p →
      ∃ b, (p, p, b) ∈ att ∧ blank p = false ∧ (valid p = true ∨ b = true) := by
  intro att
  induction att with
  | nil => intro p h; simp [interactive] at h
  | cons a rest ih =>
    intro p h
    obtain ⟨p1, p2, b⟩ := a
    simp only [interactive] at h
    split at h
    · obtain ⟨b', hm, h2⟩ := ih p h; exact ⟨b', List.mem_cons_of_mem _ hm, h2⟩
    · rename_i heq
      split at h
      · obtain ⟨b', hm, h2⟩ := ih p h; exact ⟨b', List.mem_cons_of_mem _ hm, h2⟩
      · rename_i hb
        split at h
        · obtain ⟨b', hm, h2⟩ := ih p h; exact ⟨b', List.mem_cons_of_mem _ hm, h2⟩
        · rename_i hv
          cases h
          have e : p = p2 := by simpa using heq
          subst e
          refine ⟨b, by simp, by simpa using hb, ?_⟩
          cases hvp : valid p <;> cases b <;> simp_all

theorem changePw_spec (valid : List Char → Bool) :
    ∀ n att p, changePw valid n att = some p → (p, p) ∈ att.take n ∧ valid p = true := by
  intro n
  induction n with
  | zero => intro att p h; simp [changePw] at h
  | succ n ih =>
    intro att p h
    cases att with
    | nil => simp [changePw] at h
    | cons a rest =>
      obtain ⟨p1, p2⟩ := a
      simp only [changePw] at h
      split at h
      · have := ih rest p h; exact ⟨by simp [List.take_succ_cons, this.1], this.2⟩
      · rename_i heq
        split at h
        · have := ih rest p h; exact ⟨by simp [List.take_succ_cons, this.1], this.2⟩
        · rename_i hv
          cases h
          have e : p1 = p := by simpa using heq
          subst e
          exact ⟨by simp, by simpa using hv⟩

/-- **X7 (CLI-1 fixed).** No user command stores a usable blank password: `--no-input` with a
missing, empty or blank `DJANGO_SUPERUSER_PASSWORD` stores an unusable password; the interactive
loop takes only a password typed twice the same, not blank, and either valid or explicitly
bypassed; `manage_superuser` creates only when the name is free, no superuser exists and the
password is set; `changepassword` stores only a password typed twice the same that passes the
validators, within the first three attempts. -/
theorem no_blank_superuser_password (env : Option (List Char)) (valid : List Char → Bool)
    (att : List (List Char × List Char × Bool)) (taken : Bool) (supers : Nat)
    (cp : List (List Char × List Char)) :
    (∀ p, noinput env = .usable p → blank p = false) ∧
    (∀ p, interactive valid att = some p → blank p = false ∧ ∃ b, (p, p, b) ∈ att ∧ (valid p = true ∨ b = true)) ∧
    (∀ r, manageSuper taken supers env = some r → taken = false ∧ supers = 0 ∧ ∃ p, r = .usable p ∧ blank p = false) ∧
    (∀ p, changePw valid 3 cp = some p → (p, p) ∈ cp.take 3 ∧ valid p = true) := by
  refine ⟨?_, ?_, ?_, changePw_spec valid 3 cp⟩
  · intro p h
    cases env with
    | none => simp [noinput, adminPassword, storeSuper] at h
    | some q =>
      by_cases hb : blank q = true
      · simp [noinput, adminPassword, storeSuper, hb] at h
      · simp [noinput, adminPassword, storeSuper, hb] at h
        subst h; simpa using hb
  · intro p h
    obtain ⟨b, hm, hb, hv⟩ := interactive_spec valid att p h
    exact ⟨hb, b, hm, hv⟩
  · intro r h
    by_cases ht : taken = true
    · simp [manageSuper, ht] at h
    · by_cases hs : supers > 0
      · simp [manageSuper, ht, hs] at h
      · cases env with
        | none => simp [manageSuper, ht, hs, adminPassword] at h
        | some q =>
          by_cases hb : blank q = true
          · simp [manageSuper, ht, hs, adminPassword, hb] at h
          · simp [manageSuper, ht, hs, adminPassword, hb, storeSuper] at h
            subst h
            exact ⟨by simpa using ht, by omega, q, rfl, by simpa using hb⟩

/-- `document_fuzzy_match --delete`: documents are deleted only with `--yes` or an explicit
`y`/`yes` (after trim and lowercase) at the prompt. -/
def fuzzyDeletes (doDelete : Bool) (ids : List Nat) (yes : Bool) (answer : String) : Bool :=
  doDelete && !ids.isEmpty && (yes || answer == "y" || answer == "yes")

/-- **X8.** Without `--delete` nothing is deleted; with it, only after `--yes` or a typed
yes; an empty answer (just Enter, the default `N`) deletes nothing. -/
theorem fuzzy_delete_needs_confirmation (doDelete yes : Bool) (ids : List Nat) (answer : String) :
    (fuzzyDeletes doDelete ids yes answer = true →
      doDelete = true ∧ ids ≠ [] ∧ (yes = true ∨ answer = "y" ∨ answer = "yes")) ∧
    fuzzyDeletes doDelete ids false "" = false := by
  refine ⟨?_, ?_⟩
  · intro h
    simp only [fuzzyDeletes, Bool.and_eq_true, Bool.not_eq_eq_eq_not, Bool.not_true, List.isEmpty_eq_false_iff,
      Bool.or_eq_true, beq_iff_eq] at h
    obtain ⟨⟨hd, hi⟩, hy⟩ := h
    refine ⟨hd, hi, ?_⟩
    rcases hy with (hy | hy) | hy
    · exact Or.inl hy
    · exact Or.inr (Or.inl hy)
    · exact Or.inr (Or.inr hy)
  · simp [fuzzyDeletes]

end PaperRustProof.Cli

#print axioms PaperRustProof.Cli.Finding.old_names_collide
#print axioms PaperRustProof.Cli.export_names_distinct
#print axioms PaperRustProof.Cli.fixed_case
#print axioms PaperRustProof.Cli.no_collision_same_choice
#print axioms PaperRustProof.Cli.safe_path_stays_inside
#print axioms PaperRustProof.Cli.unsafe_paths_escape
#print axioms PaperRustProof.Cli.zip_member_stays_inside
#print axioms PaperRustProof.Cli.unzip_within_limit
#print axioms PaperRustProof.Cli.entries_bounded
#print axioms PaperRustProof.Cli.eocd_reads_in_bounds
#print axioms PaperRustProof.Cli.zip64_round_trip
#print axioms PaperRustProof.Cli.local_header_exact
#print axioms PaperRustProof.Cli.Finding.old_empty_password_usable
#print axioms PaperRustProof.Cli.no_blank_superuser_password
#print axioms PaperRustProof.Cli.fuzzy_delete_needs_confirmation
