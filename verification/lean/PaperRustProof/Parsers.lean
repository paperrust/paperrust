/-
  pl-parsers: file type detection, text extraction without Tika, metadata.

  Rust modelled (crates/pl-parsers/src):
  * `zipread.rs`  : `span`, `ZipArchive::open` (entry count check before the allocation, the
                    central directory loop), `ZipArchive::read_entry` (offset checks, the budget
                    `min(max_entry_size, max_total_uncompressed - used)`, `take(max + 1)` for
                    deflate, declared size, CRC, compression ratio, `used += n`)
  * `limits.rs`   : `TextSink::push_str` (text-size limit, cut at a character boundary, `full`)
  * `xmlutil.rs`  : `XmlStream::next` (depth counter, empty elements, unmatched ends, which
                    references produce text), `parse_dom` (element stack, node count)
  * `mail/message.rs` : `parsegen` (recursion only while `depth < max_depth`),
                    `mail/mod.rs` `parse_file_to_message` (`max_depth.min(64)`)
  * `mail/header.rs`  : `b64_decode_lenient` (output length), the numeric time zone of
                    `parsedate_tz` (finding P-1, before and after the fix)
  * `pdf.rs`      : `extract_text_report` (page limit, time limit, text-size limit, truncation)
  * `langdetect.rs`: `NgramTable::key` (packing of up to three characters), the iteration loop of
                    `detect_with_probability`
  * `mime.rs`     : the order of decisions in `detect_bytes`

  Modelling assumptions:
  * Sizes and offsets are natural numbers; `usize` is `Nat` below a bound `W` (`usize::MAX + 1`);
    `checked_add` fails exactly when the sum reaches `W`. Bytes of the file are not modelled, only
    what the code reads from them (local header lengths, signature check, CRC outcome, how many
    bytes the deflate stream would yield).
  * `ZipArchive::used` is a `Cell` of one archive; one archive is read by one thread.
  * `TextSink`: a string is a list of characters with a byte width each. The loop
    `while cut > 0 && !s.is_char_boundary(cut) { cut -= 1 }` started at
    `min(max - buf.len(), s.len())` stops at the largest character boundary not above the room;
    that is the longest prefix of whole characters that fits (`fit`). This step is taken as given.
  * XML: tokens of quick-xml are given (start tag, empty tag, end tag, text, reference, other).
    quick-xml never expands entities declared in a DTD; the code resolves only the five predefined
    entities and character references (`resolve_predefined_entity`, `resolve_char_ref`).
  * Mail: a message is given by its shape (what the content types claim: a leaf, `message/*`
    with one inner message, or `multipart/*` with parts). Header and boundary parsing are not
    modelled; only the recursion.
  * `b64_decode_lenient`: input bytes are classified as `=`, alphabet character or other.
  * Time zone (P-1): `i64` arithmetic on `Int`; release builds wrap (two's complement), debug
    builds panic on overflow; `saturating_*` clamps to `[-2^63, 2^63 - 1]`.
  * PDF text: per page the outcome is given (deadline expired before it; text of some byte length
    or a failed/panicked page). The page count fits into `u32`.
  * langdetect: characters are Unicode scalar values (`< 0x110000`); floating point is not
    modelled (the convergence test is an arbitrary predicate).
-/

namespace PaperRustProof.Parsers

/-! ## 1. ZIP reader (`zipread.rs`) -/

structure ZipLimits where
  maxEntries : Nat
  maxEntry : Nat
  maxTotal : Nat
  ratioMin : Nat
  maxRatio : Nat

/-- `Limits::default()` (only the ZIP part); the total is 256 MiB since audit AUD-1d (was 1 GiB). -/
def defaultZip : ZipLimits := ⟨20000, 256 * 1024 * 1024, 256 * 1024 * 1024, 16 * 1024 * 1024, 200⟩

/-! ### `open`: entry count -/

/-- The central directory loop of `open`: `while p + 46 <= cd_end && entries.len() < count`;
    `rest` = `count - entries.len()`, `step p` = `nlen + elen + clen` of the record at `p`.
    Returns the record positions read. `fuel` stands for the loop's own termination (every round
    advances `p` by at least 46). -/
def cdLoop (cdEnd : Nat) (step : Nat → Nat) : Nat → Nat → Nat → List Nat
  | 0, _, _ => []
  | fuel + 1, rest, p =>
    if p + 46 ≤ cdEnd ∧ 0 < rest then p :: cdLoop cdEnd step fuel (rest - 1) (p + 46 + step p) else []

/-- `open` after the EOCD / ZIP64 record was found: `count` (from EOCD or ZIP64, any value),
    the central directory range, the file length. `none` = error. -/
def zipOpen (L : ZipLimits) (W len count cdOff cdSize : Nat) (step : Nat → Nat) (fuel : Nat) :
    Option (List Nat) :=
  if count > L.maxEntries then none
  else if cdOff ≥ W then none
  else if cdSize ≥ W then none
  else if cdOff + cdSize ≥ W then none
  else if cdOff + cdSize > len then none
  else some (cdLoop (cdOff + cdSize) step fuel count cdOff)

theorem cdLoop_props (cdEnd : Nat) (step : Nat → Nat) :
    ∀ fuel rest p, (cdLoop cdEnd step fuel rest p).length ≤ rest ∧
      ∀ q ∈ cdLoop cdEnd step fuel rest p, q + 46 ≤ cdEnd := by
  intro fuel
  induction fuel with
  | zero => intro rest p; simp [cdLoop]
  | succ f ih =>
    intro rest p
    simp only [cdLoop]
    split
    · rename_i h
      obtain ⟨h1, h2⟩ := ih (rest - 1) (p + 46 + step p)
      refine ⟨?_, ?_⟩
      · simp; omega
      · intro q hq
        simp at hq
        rcases hq with hq | hq
        · omega
        · exact h2 q hq
    · simp

/-- **Z1.** Whatever count the end record (or a forged ZIP64 record) claims, an opened archive
    has at most `max_zip_entries` entries (also the size of the `Vec::with_capacity`), and every
    record header read lies inside the file. -/
theorem open_entry_bound (L : ZipLimits) (W len count cdOff cdSize : Nat) (step : Nat → Nat)
    (fuel : Nat) (es : List Nat) (h : zipOpen L W len count cdOff cdSize step fuel = some es) :
    count ≤ L.maxEntries ∧ es.length ≤ L.maxEntries ∧ ∀ p ∈ es, p + 46 ≤ len := by
  simp only [zipOpen] at h
  split at h; · simp at h
  split at h; · simp at h
  split at h; · simp at h
  split at h; · simp at h
  split at h; · simp at h
  simp at h
  subst h
  obtain ⟨h1, h2⟩ := cdLoop_props (cdOff + cdSize) step fuel count cdOff
  refine ⟨by omega, by omega, fun p hp => ?_⟩
  have := h2 p hp
  omega

/-! ### `read_entry`: offsets and the unpacking budget -/

/-- What `read_entry` learns from the archive about one entry. -/
structure Entry where
  encrypted : Bool
  lho : Nat          -- local_header_offset (u64 from the central directory, forgeable)
  sigOk : Bool       -- `PK\x03\x04` at `lho`
  nlen : Nat         -- name length in the local header (u16)
  elen : Nat         -- extra length in the local header (u16)
  method : Nat
  csize : Nat        -- compressed size (central directory, forgeable)
  declared : Nat     -- uncompressed size (central directory, forgeable)
  inflated : Nat     -- bytes the deflate stream yields when read without limit
  inflateErr : Bool  -- the deflate stream is broken
  crcOk : Bool       -- CRC-32 of the produced bytes equals the declared CRC

inductive Read where
  /-- `Ok(out)` with `n` bytes, read from the file range `[start, stop)`. -/
  | ok (n start stop : Nat)
  /-- An error after `work` bytes were produced (unpacked or copied) by this attempt. -/
  | err (work : Nat)
deriving DecidableEq

/-- `remaining_total.min(max_entry_size)` -/
def cap (L : ZipLimits) (used : Nat) : Nat := min L.maxEntry (L.maxTotal - used)

/-- The checks after the bytes were produced: declared size, CRC, ratio. -/
def finish (L : ZipLimits) (e : Entry) (n start stop : Nat) : Read :=
  if n ≠ e.declared then .err n
  else if !e.crcOk then .err n
  else if n ≥ L.ratioMin ∧ n / max e.csize 1 > L.maxRatio then .err n
  else .ok n start stop

/-- Start of the entry data: `lho + 30 + nlen + elen`. -/
def startOf (e : Entry) : Nat := e.lho + (30 + e.nlen + e.elen)

/-- `read_entry`, check by check (`max` = `cap L used`). -/
def readEntry (L : ZipLimits) (W len used : Nat) (e : Entry) : Read :=
  if e.encrypted then .err 0
  else if e.lho ≥ W then .err 0                                   -- usize::try_from
  else if e.lho + 30 ≥ W ∨ e.lho + 30 > len then .err 0           -- span(lho, 30)
  else if !e.sigOk then .err 0
  else if startOf e ≥ W then .err 0                               -- checked_add
  else if e.csize ≥ W then .err 0                                 -- usize::try_from
  else if startOf e + e.csize ≥ W then .err 0                     -- checked_add
  else if startOf e > min (startOf e + e.csize) len then .err 0   -- data.get(start..end.min(len))
  else if startOf e + e.csize > len then .err 0                   -- truncated entry
  else match e.method with
    | 0 => if e.csize > cap L used then .err 0
           else finish L e e.csize (startOf e) (startOf e + e.csize)
    | 8 =>
      -- `take(max + 1)`: at most `max + 1` bytes leave the decoder
      if e.inflateErr then .err (min e.inflated (cap L used + 1))
      else if min e.inflated (cap L used + 1) > cap L used then .err (min e.inflated (cap L used + 1))
      else finish L e (min e.inflated (cap L used + 1)) (startOf e) (startOf e + e.csize)
    | _ => .err 0

/-- `self.used` after one call. -/
def usedAfter (used : Nat) : Read → Nat
  | .ok n _ _ => used + n
  | .err _ => used

/-- Bytes produced by one call (copied or unpacked), success or not. -/
def work : Read → Nat
  | .ok n _ _ => n
  | .err w => w

theorem readEntry_ok (L : ZipLimits) (W len used : Nat) (e : Entry) (n s t : Nat)
    (h : readEntry L W len used e = .ok n s t) :
    n ≤ cap L used ∧ n = e.declared ∧ e.crcOk = true ∧ e.encrypted = false ∧
      s = startOf e ∧ t = s + e.csize ∧ t ≤ len ∧ t < W ∧
      ¬ (n ≥ L.ratioMin ∧ n / max e.csize 1 > L.maxRatio) := by
  unfold readEntry at h
  by_cases c1 : e.encrypted = true <;> simp [c1] at h
  by_cases c2 : e.lho ≥ W <;> simp [c2] at h
  by_cases c3 : e.lho + 30 ≥ W ∨ e.lho + 30 > len <;> simp [c3] at h
  by_cases c4 : e.sigOk = true <;> simp [c4] at h
  by_cases c5 : startOf e ≥ W <;> simp [c5] at h
  by_cases c6 : e.csize ≥ W <;> simp [c6] at h
  by_cases c7 : startOf e + e.csize ≥ W <;> simp [c7] at h
  by_cases c8 : startOf e > min (startOf e + e.csize) len <;> simp [c8] at h
  by_cases c9 : startOf e + e.csize > len <;> simp [c9] at h
  split at h
  · by_cases d1 : e.csize > cap L used <;> simp [d1] at h
    unfold finish at h
    by_cases f1 : e.csize = e.declared <;> simp [f1] at h
    by_cases f2 : e.crcOk = true <;> simp [f2] at h
    split at h
    · simp at h
    rename_i f3
    simp only [Read.ok.injEq] at h
    obtain ⟨rfl, rfl, rfl⟩ := h
    simp only [Bool.not_eq_true] at c1
    refine ⟨by omega, by omega, f2, c1, by omega, by omega, by omega, by omega, by simpa [f1] using f3⟩
  · by_cases d1 : e.inflateErr = true <;> simp [d1] at h
    by_cases d2 : min e.inflated (cap L used + 1) > cap L used <;> simp [d2] at h
    unfold finish at h
    by_cases f1 : min e.inflated (cap L used + 1) = e.declared <;> simp [f1] at h
    by_cases f2 : e.crcOk = true <;> simp [f2] at h
    split at h
    · simp at h
    rename_i f3
    simp only [Read.ok.injEq] at h
    obtain ⟨rfl, rfl, rfl⟩ := h
    simp only [Bool.not_eq_true] at c1
    refine ⟨by omega, by omega, f2, c1, by omega, by omega, by omega, by omega, by simpa [f1] using f3⟩
  · simp at h

theorem readEntry_err (L : ZipLimits) (W len used : Nat) (e : Entry) (w : Nat)
    (h : readEntry L W len used e = .err w) : w ≤ cap L used + 1 := by
  unfold readEntry at h
  by_cases c1 : e.encrypted = true
  · simp [c1] at h; omega
  simp [c1] at h
  by_cases c2 : e.lho ≥ W
  · simp [c2] at h; omega
  simp [c2] at h
  by_cases c3 : e.lho + 30 ≥ W ∨ e.lho + 30 > len
  · simp [c3] at h; omega
  simp [c3] at h
  by_cases c4 : e.sigOk = false
  · simp [c4] at h; omega
  simp [c4] at h
  by_cases c5 : startOf e ≥ W
  · simp [c5] at h; omega
  simp [c5] at h
  by_cases c6 : e.csize ≥ W
  · simp [c6] at h; omega
  simp [c6] at h
  by_cases c7 : startOf e + e.csize ≥ W
  · simp [c7] at h; omega
  simp [c7] at h
  by_cases c8 : startOf e > min (startOf e + e.csize) len
  · simp [c8] at h; omega
  simp [c8] at h
  by_cases c9 : startOf e + e.csize > len
  · simp [c9] at h; omega
  simp [c9] at h
  split at h
  · unfold finish at h
    repeat' split at h
    all_goals (try simp only [Read.err.injEq, reduceCtorEq] at h)
    all_goals omega
  · unfold finish at h
    repeat' split at h
    all_goals (try simp only [Read.err.injEq, reduceCtorEq] at h)
    all_goals omega
  · simp only [Read.err.injEq] at h; omega

/-- **Z2.** A successful read returns at most `max_entry_size` bytes, exactly the declared size
    with a matching CRC, read from a range inside the file whose end did not overflow; an
    encrypted entry is never returned. -/
theorem read_ok_bounded (L : ZipLimits) (W len used : Nat) (e : Entry) (n s t : Nat)
    (h : readEntry L W len used e = .ok n s t) :
    n ≤ L.maxEntry ∧ used + n ≤ max L.maxTotal used ∧ n = e.declared ∧ e.crcOk = true ∧
      e.encrypted = false ∧ s ≤ t ∧ t ≤ len ∧ t < W := by
  obtain ⟨h1, h2, h3, h4, h5, h6, h7, h8, _⟩ := readEntry_ok L W len used e n s t h
  unfold cap at h1
  refine ⟨by omega, by omega, h2, h3, h4, by omega, h7, h8⟩

/-- **Z3.** Every attempt, also a failing one (broken stream, wrong size, wrong CRC, too high
    ratio), produces at most `max_entry_size + 1` bytes: memory per call is bounded no matter
    what the archive claims. -/
theorem read_work_bounded (L : ZipLimits) (W len used : Nat) (e : Entry) :
    work (readEntry L W len used e) ≤ L.maxEntry + 1 := by
  cases hr : readEntry L W len used e with
  | ok n s t =>
    have := (readEntry_ok L W len used e n s t hr).1
    unfold cap at this; simp [work]; omega
  | err w =>
    have := readEntry_err L W len used e w hr
    unfold cap at this; simp [work]; omega

/-- **Z4.** From `ratio_check_min` bytes on, a returned entry is less than
    `(max_compression_ratio + 1)` times its compressed size. -/
theorem read_ratio (L : ZipLimits) (W len used : Nat) (e : Entry) (n s t : Nat)
    (h : readEntry L W len used e = .ok n s t) (hmin : n ≥ L.ratioMin) :
    n < (L.maxRatio + 1) * max e.csize 1 := by
  obtain ⟨_, _, _, _, _, _, _, _, hr⟩ := readEntry_ok L W len used e n s t h
  have hle : n / max e.csize 1 < L.maxRatio + 1 := by omega
  have := (Nat.div_lt_iff_lt_mul (k := max e.csize 1) (by omega)).mp hle
  exact this

/-- `used` after a sequence of calls on one archive (in any order, errors ignored or not). -/
def usedAll (L : ZipLimits) (W len : Nat) : Nat → List Entry → Nat
  | used, [] => used
  | used, e :: es => usedAll L W len (usedAfter used (readEntry L W len used e)) es

/-- Sum of the sizes of all successful reads. -/
def returned (L : ZipLimits) (W len : Nat) : Nat → List Entry → Nat
  | _, [] => 0
  | used, e :: es =>
    let r := readEntry L W len used e
    (match r with | .ok n _ _ => n | .err _ => 0) + returned L W len (usedAfter used r) es

/-- **Z5.** For every archive and every sequence of reads (callers that ignore errors included),
    the bytes handed out in total never exceed `max_total_uncompressed`; `used` counts exactly
    these bytes. -/
theorem total_budget (L : ZipLimits) (W len : Nat) :
    ∀ (es : List Entry) (used : Nat), used ≤ L.maxTotal →
      usedAll L W len used es = used + returned L W len used es ∧
      usedAll L W len used es ≤ L.maxTotal := by
  intro es
  induction es with
  | nil => intro used h; simp [usedAll, returned]; omega
  | cons e es ih =>
    intro used h
    simp only [usedAll, returned]
    cases hr : readEntry L W len used e with
    | ok n s t =>
      have hb := read_ok_bounded L W len used e n s t hr
      have := ih (used + n) (by omega)
      simp only [usedAfter]
      omega
    | err w =>
      have := ih used h
      simp only [usedAfter]
      omega

/-- The callers (`odf.rs`, `ooxml.rs`) use `?` on every read: the first error ends the parse.
    Bytes produced in total by such a parse. -/
def sessionWork (L : ZipLimits) (W len : Nat) : Nat → List Entry → Nat
  | _, [] => 0
  | used, e :: es =>
    match readEntry L W len used e with
    | .ok n _ _ => n + sessionWork L W len (used + n) es
    | .err w => w

/-- **Z6.** The bound holds for every archive: one parse unpacks or copies at most
    `max_total_uncompressed + max_entry_size + 1` bytes in total (512 MiB + 1 with the defaults,
    see `session_work_default`), however many entries it names and whatever sizes they claim. -/
theorem session_work_bound (L : ZipLimits) (W len : Nat) :
    ∀ (es : List Entry) (used : Nat), used ≤ L.maxTotal →
      sessionWork L W len used es ≤ (L.maxTotal - used) + L.maxEntry + 1 := by
  intro es
  induction es with
  | nil => intro used _; simp [sessionWork]
  | cons e es ih =>
    intro used h
    simp only [sessionWork]
    cases hr : readEntry L W len used e with
    | ok n s t =>
      have hb := read_ok_bounded L W len used e n s t hr
      have := ih (used + n) (by omega)
      simp only
      omega
    | err w =>
      have := readEntry_err L W len used e w hr
      unfold cap at this
      simp only
      omega

/-- Z6 with the default limits: one office document unpacks at most 512 MiB + 1 bytes. -/
theorem session_work_default (W len : Nat) (es : List Entry) :
    sessionWork defaultZip W len 0 es ≤ 512 * 1024 * 1024 + 1 := by
  have := session_work_bound defaultZip W len es 0 (by decide)
  simp only [defaultZip] at this ⊢
  omega

/-- Sharpness: a ZIP bomb entry (a stream that would inflate to 10 GiB, declared as 10 GiB) is
    refused after 256 MiB + 1 bytes. -/
example : readEntry defaultZip (2 ^ 64) 1000 0
    ⟨false, 0, true, 5, 0, 8, 900, 10 * 2 ^ 30, 10 * 2 ^ 30, false, true⟩ = .err (256 * 1024 * 1024 + 1) := by
  decide

/-! ## 2. Text-size limit (`limits.rs`, `TextSink`) -/

section Sink
variable {α : Type} (w : α → Nat)

def bytes (s : List α) : Nat := (s.map w).sum

/-- Longest prefix of whole characters with at most `room` bytes (where the boundary loop
    stops, see the header). -/
def fit : List α → Nat → List α
  | [], _ => []
  | c :: t, room => if w c ≤ room then c :: fit t (room - w c) else []

structure Sink (α : Type) where
  buf : List α
  full : Bool

/-- `push_str`; the `Bool` is `Ok(())`. -/
def pushStr (max : Nat) (k : Sink α) (s : List α) : Sink α × Bool :=
  if k.full then (k, false)
  else if bytes w k.buf + bytes w s > max then
    (⟨k.buf ++ fit w s (max - bytes w k.buf), true⟩, false)
  else (⟨k.buf ++ s, false⟩, true)

/-- A sequence of pushes (errors ignored: the sink itself refuses everything after `full`). -/
def pushAll (max : Nat) : Sink α → List (List α) → Sink α
  | k, [] => k
  | k, s :: ss => pushAll max (pushStr w max k s).1 ss

theorem bytes_cons (c : α) (t : List α) : bytes w (c :: t) = w c + bytes w t := by
  simp [bytes]

theorem bytes_append (a b : List α) : bytes w (a ++ b) = bytes w a + bytes w b := by
  simp [bytes, List.sum_append]

theorem fit_le : ∀ (s : List α) (room : Nat), bytes w (fit w s room) ≤ room := by
  intro s
  induction s with
  | nil => intro room; simp [fit, bytes]
  | cons c t ih =>
    intro room
    simp only [fit]
    split
    · rw [bytes_cons]; have := ih (room - w c); omega
    · simp [bytes]

theorem fit_prefix : ∀ (s : List α) (room : Nat), fit w s room <+: s := by
  intro s
  induction s with
  | nil => intro room; simp [fit]
  | cons c t ih =>
    intro room
    simp only [fit]
    split
    · exact List.cons_prefix_cons.mpr ⟨rfl, ih _⟩
    · exact List.nil_prefix

/-- The cut is maximal: the first character left out would not have fitted. -/
theorem fit_maximal : ∀ (s : List α) (room : Nat) (c : α) (rest : List α),
    s = fit w s room ++ c :: rest → bytes w (fit w s room) + w c > room := by
  intro s
  induction s with
  | nil => intro room c rest h; simp [fit] at h
  | cons d t ih =>
    intro room c rest h
    simp only [fit] at h ⊢
    split at h
    · rename_i hd
      simp only [List.cons_append, List.cons.injEq] at h
      have := ih (room - w d) c rest h.2
      simp only [hd, ↓reduceIte, bytes_cons]
      omega
    · rename_i hd
      simp only [List.nil_append, List.cons.injEq] at h
      simp only [hd, ↓reduceIte, bytes]
      simp at hd
      rw [← h.1]; simp; omega

theorem pushAll_full (max : Nat) : ∀ (ss : List (List α)) (k : Sink α), k.full = true →
    pushAll w max k ss = k := by
  intro ss
  induction ss with
  | nil => intro k _; rfl
  | cons s ss ih => intro k h; simp only [pushAll, pushStr, h, ↓reduceIte]; exact ih k h

/-- **S1.** The sink never holds more than `max_text_chars` bytes, and what it holds is always a
    prefix of everything pushed into it (cut only at a character boundary, nothing reordered,
    nothing accepted after the first overflow). -/
theorem sink_bounded_prefix (max : Nat) :
    ∀ (ss : List (List α)) (k : Sink α), bytes w k.buf ≤ max →
      bytes w (pushAll w max k ss).buf ≤ max ∧
        ∃ rest, (pushAll w max k ss).buf ++ rest = k.buf ++ ss.flatten := by
  intro ss
  induction ss with
  | nil => intro k h; exact ⟨h, [], by simp [pushAll]⟩
  | cons s ss ih =>
    intro k h
    by_cases hf : k.full = true
    · rw [pushAll_full w max (s :: ss) k hf]
      exact ⟨h, (s :: ss).flatten, rfl⟩
    · simp only [Bool.not_eq_true] at hf
      simp only [pushAll, pushStr, hf, Bool.false_eq_true, ↓reduceIte]
      split
      · rw [pushAll_full w max ss _ rfl]
        obtain ⟨tl, htl⟩ := fit_prefix w s (max - bytes w k.buf)
        refine ⟨?_, tl ++ ss.flatten, ?_⟩
        · rw [bytes_append]; have := fit_le w s (max - bytes w k.buf); omega
        · simp only [List.flatten_cons, List.append_assoc]
          rw [← List.append_assoc (fit w s _) tl, htl]
      · rename_i hov
        have hb : bytes w (k.buf ++ s) ≤ max := by rw [bytes_append]; omega
        obtain ⟨h1, rest, h2⟩ := ih ⟨k.buf ++ s, false⟩ hb
        refine ⟨h1, rest, ?_⟩
        simpa using h2

/-- **S2.** As long as everything fits, nothing is cut: the sink holds exactly what was pushed
    and is not marked full. -/
theorem sink_exact_when_fits (max : Nat) :
    ∀ (ss : List (List α)) (buf : List α), bytes w (buf ++ ss.flatten) ≤ max →
      pushAll w max ⟨buf, false⟩ ss = ⟨buf ++ ss.flatten, false⟩ := by
  intro ss
  induction ss with
  | nil => intro buf _; simp [pushAll]
  | cons s ss ih =>
    intro buf h
    simp only [List.flatten_cons] at h
    rw [bytes_append, bytes_append] at h
    have hn : ¬ (bytes w buf + bytes w s > max) := by omega
    simp only [pushAll, pushStr, Bool.false_eq_true, ↓reduceIte, hn]
    rw [ih (buf ++ s) (by simp only [bytes_append]; omega)]
    simp

/-- **S3.** On overflow the kept part is the longest fitting prefix: the first character left out
    would not have fitted into the room that was left; the sink is then full. -/
theorem sink_cut_maximal (max : Nat) (k : Sink α) (s : List α) (c : α) (rest : List α)
    (hfull : k.full = false) (hov : bytes w k.buf + bytes w s > max)
    (hsplit : s = fit w s (max - bytes w k.buf) ++ c :: rest) :
    (pushStr w max k s).1.buf = k.buf ++ fit w s (max - bytes w k.buf) ∧
      (pushStr w max k s).1.full = true ∧
      bytes w (pushStr w max k s).1.buf + w c > max := by
  have hm := fit_maximal w s (max - bytes w k.buf) c rest hsplit
  have hle := fit_le w s (max - bytes w k.buf)
  simp only [pushStr, hfull, Bool.false_eq_true, ↓reduceIte, hov]
  refine ⟨?_, ?_, ?_⟩ <;> (try trivial)
  rw [bytes_append]
  omega

end Sink

/-! ## 3. XML limits (`xmlutil.rs`) -/

/-- What quick-xml hands to `XmlStream::next`. -/
inductive RefKind where
  | lt | gt | amp | apos | quot           -- the five predefined entities
  | charRef (code digits : Nat)          -- `&#N;` / `&#xN;` with `digits` digits
  | named (len : Nat)                    -- any other `&name;` (e.g. declared in a DTD)

inductive Tok where
  | start | empty | stop | text | ref (r : RefKind) | other

/-- Bytes of UTF-8 for a code point (`char::len_utf8`). -/
def utf8Len (c : Nat) : Nat := if c < 0x80 then 1 else if c < 0x800 then 2 else if c < 0x10000 then 3 else 4

/-- Text bytes produced for a reference (`resolve_char_ref` / `resolve_predefined_entity`;
    anything else produces nothing). An invalid code point (`resolve_char_ref` → `None`)
    produces nothing either; it is modelled as a valid one (upper bound). -/
def refOut : RefKind → Nat
  | .lt | .gt | .amp | .apos | .quot => 1
  | .charRef c _ => utf8Len c
  | .named _ => 0

/-- Source length of the reference in the document. -/
def refSrc : RefKind → Nat
  | .lt => 4 | .gt => 4 | .amp => 5 | .apos => 6 | .quot => 6
  | .charRef _ d => 3 + d
  | .named len => 2 + len

/-- **X1.** No entity expansion: a reference never produces more text than its own length in the
    document (a character reference has at least one digit); a named entity that is not one of
    the five predefined ones (for example one declared in a DTD, the "billion laughs" building
    block) produces nothing. -/
theorem ref_no_amplification (r : RefKind) (hd : ∀ c d, r = .charRef c d → d ≥ 1) :
    refOut r ≤ refSrc r ∧ (∀ len, r = .named len → refOut r = 0) := by
  cases r with
  | charRef c d =>
    have := hd c d rfl
    refine ⟨?_, by intro _ h; cases h⟩
    simp only [refOut, refSrc, utf8Len]
    split <;> (try split) <;> (try split) <;> omega
  | named len => exact ⟨by simp [refOut], fun _ _ => rfl⟩
  | lt | gt | amp | apos | quot => exact ⟨by decide, by intro _ h; cases h⟩

/-- `XmlStream` + `parse_dom` together: the depth counter, the element stack, the node count.
    `none` = `LimitExceeded`. An empty element is a `Start` immediately followed by its `End`
    (`pending_end`): it is pushed and popped, the depth stays. -/
def domRun (maxDepth maxNodes : Nat) : List Tok → Nat → Nat → Nat → Option (Nat × Nat × Nat)
  | [], depth, stack, nodes => some (depth, stack, nodes)
  | .start :: ts, depth, stack, nodes =>
    if depth + 1 > maxDepth then none
    else if nodes + 1 > maxNodes then none
    else domRun maxDepth maxNodes ts (depth + 1) (stack + 1) (nodes + 1)
  | .empty :: ts, depth, stack, nodes =>
    if nodes + 1 > maxNodes then none
    else domRun maxDepth maxNodes ts depth stack (nodes + 1)
  | .stop :: ts, depth, stack, nodes =>
    -- `self.depth.saturating_sub(1)`; `stack.pop()` on an empty stack does nothing
    domRun maxDepth maxNodes ts (depth - 1) (stack - 1) nodes
  | _ :: ts, depth, stack, nodes => domRun maxDepth maxNodes ts depth stack nodes

/-- Largest stack size during a run. -/
def domPeak (maxDepth maxNodes : Nat) : List Tok → Nat → Nat → Nat → Nat
  | [], _, stack, _ => stack
  | .start :: ts, depth, stack, nodes =>
    if depth + 1 > maxDepth then stack
    else if nodes + 1 > maxNodes then stack
    else max stack (domPeak maxDepth maxNodes ts (depth + 1) (stack + 1) (nodes + 1))
  | .empty :: ts, depth, stack, nodes =>
    if nodes + 1 > maxNodes then stack
    else max (stack + 1) (domPeak maxDepth maxNodes ts depth stack (nodes + 1))
  | .stop :: ts, depth, stack, nodes => max stack (domPeak maxDepth maxNodes ts (depth - 1) (stack - 1) nodes)
  | _ :: ts, depth, stack, nodes => max stack (domPeak maxDepth maxNodes ts depth stack nodes)

/-- **X2.** For every document (malformed ones with unmatched end tags included): the open
    element stack of `parse_dom` never holds more than `max_depth + 1` elements (the `+ 1` is
    an empty element on top of a full path), the depth never exceeds `max_depth`, and a DOM is
    built from at most `max_nodes` elements. -/
theorem dom_bounds (maxDepth maxNodes : Nat) :
    ∀ (ts : List Tok) (depth stack nodes : Nat), stack = depth → depth ≤ maxDepth → nodes ≤ maxNodes →
      domPeak maxDepth maxNodes ts depth stack nodes ≤ maxDepth + 1 ∧
      ∀ r, domRun maxDepth maxNodes ts depth stack nodes = some r →
        r.1 ≤ maxDepth ∧ r.2.1 = r.1 ∧ r.2.2 ≤ maxNodes := by
  intro ts
  induction ts with
  | nil =>
    intro depth stack nodes hs hd hn
    refine ⟨by simp [domPeak]; omega, ?_⟩
    intro r h; simp [domRun] at h; subst h; simp; omega
  | cons t ts ih =>
    intro depth stack nodes hs hd hn
    cases t with
    | start =>
      simp only [domPeak, domRun]
      split
      · refine ⟨by omega, by intro r h; simp at h⟩
      · split
        · refine ⟨by omega, by intro r h; simp at h⟩
        · have := ih (depth + 1) (stack + 1) (nodes + 1) (by omega) (by omega) (by omega)
          exact ⟨by omega, this.2⟩
    | empty =>
      simp only [domPeak, domRun]
      split
      · refine ⟨by omega, by intro r h; simp at h⟩
      · have := ih depth stack (nodes + 1) hs hd (by omega)
        exact ⟨by omega, this.2⟩
    | stop =>
      simp only [domPeak, domRun]
      have := ih (depth - 1) (stack - 1) nodes (by omega) (by omega) hn
      exact ⟨by omega, this.2⟩
    | text =>
      simp only [domPeak, domRun]
      have := ih depth stack nodes hs hd hn
      exact ⟨by omega, this.2⟩
    | ref r =>
      simp only [domPeak, domRun]
      have := ih depth stack nodes hs hd hn
      exact ⟨by omega, this.2⟩
    | other =>
      simp only [domPeak, domRun]
      have := ih depth stack nodes hs hd hn
      exact ⟨by omega, this.2⟩

/-! ## 4. Mail nesting (`mail/message.rs`, `parsegen`) -/

/-- What the content types of a message claim. -/
inductive Shape where
  | leaf
  | message (inner : Shape)
  | multipart (parts : List Shape)

/-- The parsed tree (`Payload::Bytes` / `Payload::Parts`). -/
inductive Msg where
  | bytes
  | parts (l : List Msg)

def maxList : List Nat → Nat
  | [] => 0
  | x :: xs => max x (maxList xs)

/-- Nesting of `Parts` (a leaf has height 0). -/
def Msg.height : Msg → Nat
  | .bytes => 0
  | .parts l => 1 + maxList (l.attach.map (fun ⟨m, _⟩ => m.height))

/-- `parsegen`: recursion into an embedded message or into parts only while
    `depth < max_depth`; otherwise the rest is kept as bytes. -/
def parsegen (maxD : Nat) (d : Nat) : Shape → Msg
  | .leaf => .bytes
  | .message s => if d < maxD then .parts [parsegen maxD (d + 1) s] else .bytes
  | .multipart ps => if d < maxD then .parts (ps.attach.map (fun ⟨p, _⟩ => parsegen maxD (d + 1) p)) else .bytes

theorem maxList_le (l : List Nat) (h : Nat) (hl : ∀ x ∈ l, x ≤ h) : maxList l ≤ h := by
  induction l with
  | nil => simp [maxList]
  | cons x xs ih =>
    simp only [maxList]
    have h1 := hl x (by simp)
    have h2 := ih (fun y hy => hl y (by simp [hy]))
    omega

theorem height_parts_le (l : List Msg) (h : Nat) (hl : ∀ m ∈ l, m.height ≤ h) :
    (Msg.parts l).height ≤ h + 1 := by
  simp only [Msg.height]
  have : maxList (l.attach.map (fun x => x.val.height)) ≤ h := by
    apply maxList_le
    intro x hx
    simp only [List.mem_map, List.mem_attach, true_and, Subtype.exists] at hx
    obtain ⟨m, hm, rfl⟩ := hx
    exact hl m hm
  simpa using (by omega : 1 + maxList (l.attach.map (fun x => x.val.height)) ≤ h + 1)

theorem parsegen_height (maxD : Nat) : ∀ k d (s : Shape), maxD - d ≤ k →
    (parsegen maxD d s).height ≤ maxD - d := by
  intro k
  induction k with
  | zero =>
    intro d s hk
    cases s with
    | leaf => simp [parsegen, Msg.height]
    | message s => simp only [parsegen]; split <;> (try omega); simp [Msg.height]
    | multipart ps => simp only [parsegen]; split <;> (try omega); simp [Msg.height]
  | succ k ih =>
    intro d s hk
    cases s with
    | leaf => simp [parsegen, Msg.height]
    | message s =>
      simp only [parsegen]
      split
      · have h := height_parts_le [parsegen maxD (d + 1) s] (maxD - (d + 1)) (by
          intro m hm
          simp only [List.mem_cons, List.mem_nil_iff, or_false] at hm
          subst hm
          exact ih (d + 1) s (by omega))
        omega
      · simp [Msg.height]
    | multipart ps =>
      simp only [parsegen]
      split
      · refine Nat.le_trans (height_parts_le _ (maxD - (d + 1)) ?_) ?_
        · intro m hm
          simp only [List.mem_map, List.mem_attach, true_and, Subtype.exists] at hm
          obtain ⟨p, _, rfl⟩ := hm
          exact ih (d + 1) p (by omega)
        · omega
      · simp [Msg.height]

/-- **N1.** Whatever a mail claims (messages in messages, multiparts in multiparts), the parsed
    tree is at most `max_depth` levels deep, and `parse_file_to_message` passes
    `max_depth.min(64)`: at most 64 levels of recursion for every mail. -/
theorem mail_nesting_bound (maxDepth : Nat) (s : Shape) :
    (parsegen (min maxDepth 64) 0 s).height ≤ 64 := by
  have := parsegen_height (min maxDepth 64) (min maxDepth 64) 0 s (by omega)
  omega

/-! ## 5. Base64 in mail parts (`mail/header.rs`, `b64_decode_lenient`) -/

inductive B64 where
  | pad          -- `=`
  | val          -- an alphabet character
  | skip         -- any other byte (skipped)

def b64Tail (n : Nat) : Nat := if n = 2 then 1 else if n = 3 then 2 else 0

/-- Output length of `b64_decode_lenient` (`n` alphabet characters pending, `out` bytes written). -/
def b64Len : List B64 → Nat → Nat → Nat
  | [], n, out => out + b64Tail n
  | .pad :: t, n, out => if n ≥ 2 then out + b64Tail n else b64Len t n out
  | .val :: t, n, out => if n + 1 = 4 then b64Len t 0 (out + 3) else b64Len t (n + 1) out
  | .skip :: t, n, out => b64Len t n out

theorem b64Len_bound : ∀ (l : List B64) (n out : Nat), n < 4 →
    4 * b64Len l n out ≤ 4 * out + 3 * (l.length + n) := by
  intro l
  induction l with
  | nil => intro n out hn; simp only [b64Len, b64Tail, List.length_nil]; split <;> (try split) <;> omega
  | cons c t ih =>
    intro n out hn
    cases c with
    | pad =>
      simp only [b64Len, List.length_cons]
      split
      · simp only [b64Tail]; split <;> (try split) <;> omega
      · have := ih n out hn; omega
    | val =>
      simp only [b64Len, List.length_cons]
      split
      · have := ih 0 (out + 3) (by omega); omega
      · have := ih (n + 1) out (by omega); omega
    | skip =>
      simp only [b64Len, List.length_cons]
      have := ih n out hn; omega

/-- **B1.** The decoded payload of a base64 mail part is never longer than three quarters of
    its encoded form: the `Vec::with_capacity(input.len() * 3 / 4)` is always enough (no
    reallocation on the hot path) and decoding cannot amplify. -/
theorem b64_decode_bound (l : List B64) : 4 * b64Len l 0 0 ≤ 3 * l.length := by
  have := b64Len_bound l 0 0 (by omega)
  omega

/-! ## 6. Numeric time zone of a mail date (`mail/header.rs`, `parsedate_tz`) — finding P-1 -/

def i64Max : Int := 2 ^ 63 - 1
def i64Min : Int := -2 ^ 63

/-- Two's complement wrap (release builds). -/
def wrap (x : Int) : Int := (x + 2 ^ 63) % 2 ^ 64 - 2 ^ 63

/-- `saturating_*` result. -/
def sat (x : Int) : Int := max i64Min (min x i64Max)

/-- The exact value Python computes for `a = abs(tzoffset)`. -/
def trueOff (a : Int) : Int := a / 100 * 3600 + a % 100 * 60

/-- Before the fix, release build: `(a / 100) * 3600 + (a % 100) * 60` with wrapping. -/
def offOld (a : Int) : Int := wrap (wrap (a / 100 * 3600) + a % 100 * 60)

/-- Debug build: the multiplication panics when it leaves the `i64` range. -/
def oldPanics (a : Int) : Prop := a / 100 * 3600 > i64Max

/-- After the fix: `(a / 100).saturating_mul(3600).saturating_add((a % 100) * 60)`. -/
def offNew (a : Int) : Int := sat (sat (a / 100 * 3600) + a % 100 * 60)

namespace Finding

/-- **P-1 (before the fix).** The zone `+8710962479251732800` (a valid `i64`, so `py_int`
    accepts it) panics in a debug build and wraps in a release build to an offset of 3328 s,
    which passes the `abs() < 86_400` test of `parsedate_to_datetime`; Python computes the exact
    offset, which is far beyond 24 h and refused. -/
theorem huge_zone_wraps_to_small_offset :
    (8710962479251732800 : Int) ≤ i64Max ∧ oldPanics 8710962479251732800 ∧
      offOld 8710962479251732800 = 3328 ∧ trueOff 8710962479251732800 ≥ 86400 := by
  unfold oldPanics i64Max offOld wrap trueOff
  refine ⟨by decide, by decide, by decide, by decide⟩

end Finding

/-- **D1.** After the fix, for every zone value `py_int` can return (`|o| ≤ i64::MAX`): the
    offset passed on is exact whenever it fits into `i64`, the 24 h test of
    `parsedate_to_datetime` accepts exactly the offsets Python accepts, and neither
    `sign * off` nor `off.abs()` can overflow. -/
theorem zone_offset_fixed (a : Int) (h0 : 0 ≤ a) (h1 : a ≤ i64Max) :
    (trueOff a ≤ i64Max → offNew a = trueOff a) ∧
      (offNew a < 86400 ↔ trueOff a < 86400) ∧
      0 ≤ offNew a ∧ offNew a ≤ i64Max := by
  unfold offNew trueOff sat i64Max i64Min at *
  refine ⟨?_, ?_, ?_, ?_⟩ <;> omega

/-! ## 7. PDF text extraction (`pdf.rs`, `extract_text_report`) -/

structure PageR where
  /-- `deadline.check()` fails before this page. -/
  expired : Bool
  /-- `Some(len)`: the page's text; `None`: the page failed or panicked (no text, but a form
      feed). -/
  text : Option Nat

inductive Trunc where
  | none | time | text | pages
deriving DecidableEq

/-- The page loop: (bytes in `out`, pages read, truncation). -/
def textLoop (maxText : Nat) : List PageR → Nat → Nat → Nat × Nat × Trunc
  | [], out, read => (out, read, .none)
  | p :: ps, out, read =>
    if p.expired then (out, read, .time)
    else match p.text with
      | some t => if out + t > maxText then (out, read, .text) else textLoop maxText ps (out + t + 1) (read + 1)
      | none => textLoop maxText ps (out + 1) (read + 1)

def extractText (maxText maxPages : Nat) (all : List PageR) : Nat × Nat × Trunc :=
  let r := textLoop maxText (all.take maxPages) 0 0
  if r.2.2 = .none ∧ all.length > maxPages then (r.1, r.2.1, .pages) else r

theorem textLoop_props (maxText : Nat) : ∀ (ps : List PageR) (out read : Nat), out ≤ maxText + read →
    (textLoop maxText ps out read).1 ≤ maxText + (textLoop maxText ps out read).2.1 ∧
      read ≤ (textLoop maxText ps out read).2.1 ∧
      (textLoop maxText ps out read).2.1 ≤ read + ps.length ∧
      ((textLoop maxText ps out read).2.2 = .none → (textLoop maxText ps out read).2.1 = read + ps.length) := by
  intro ps
  induction ps with
  | nil => intro out read h; simp [textLoop]; omega
  | cons p ps ih =>
    intro out read h
    simp only [textLoop]
    split
    · simp; omega
    · split
      · split
        · simp; omega
        · rename_i t _ hle
          have := ih (out + t + 1) (read + 1) (by omega)
          simp only [List.length_cons]
          exact ⟨by omega, by omega, by omega, fun hn => by have := this.2.2.2 hn; omega⟩
      · have := ih (out + 1) (read + 1) (by omega)
        simp only [List.length_cons]
        exact ⟨by omega, by omega, by omega, fun hn => by have := this.2.2.2 hn; omega⟩

theorem textLoop_not_pages (maxText : Nat) : ∀ (ps : List PageR) (out read : Nat),
    (textLoop maxText ps out read).2.2 ≠ .pages := by
  intro ps
  induction ps with
  | nil => intro out read; simp [textLoop]
  | cons p ps ih =>
    intro out read
    simp only [textLoop]
    split
    · simp
    · split
      · split
        · simp
        · exact ih _ _
      · exact ih _ _

/-- **T1.** PDF text never exceeds `max_text_chars` by more than one form feed per page read,
    at most `max_pdf_pages` pages are read, and "no truncation" really means every page was
    visited (a page limit is always reported as `PdfPages`, never silently). -/
theorem pdf_text_bounds (maxText maxPages : Nat) (all : List PageR) (out read : Nat) (tr : Trunc)
    (hr : extractText maxText maxPages all = (out, read, tr)) :
    out ≤ maxText + read ∧ read ≤ maxPages ∧ read ≤ all.length ∧
      (tr = .none → read = all.length) ∧
      (tr = .pages → read = maxPages ∧ maxPages < all.length) := by
  have h := textLoop_props maxText (all.take maxPages) 0 0 (by omega)
  have hnp := textLoop_not_pages maxText (all.take maxPages) 0 0
  simp only [List.length_take] at h
  revert hr
  simp only [extractText]
  generalize textLoop maxText (all.take maxPages) 0 0 = r at h hnp
  obtain ⟨o, rd, t⟩ := r
  simp only at h hnp
  obtain ⟨h1, h2, h3, h4⟩ := h
  split
  · rename_i hc
    intro hr
    simp only [Prod.mk.injEq] at hr
    obtain ⟨rfl, rfl, rfl⟩ := hr
    have := h4 hc.1
    refine ⟨h1, by omega, by omega, by simp, fun _ => ⟨by omega, hc.2⟩⟩
  · rename_i hc
    intro hr
    simp only [Prod.mk.injEq] at hr
    obtain ⟨rfl, rfl, rfl⟩ := hr
    refine ⟨h1, by omega, by omega, ?_, fun hp => absurd hp hnp⟩
    intro hn
    have := h4 hn
    have : ¬ all.length > maxPages := fun hl => hc ⟨hn, hl⟩
    omega

/-! ## 8. Language detection (`langdetect.rs`) -/

/-- `NgramTable::key`: `k = (k << 21) | (c as u64 + 1)`, at most `N_GRAM = 3` characters. -/
def keyGo : List Nat → Nat → Nat → Option Nat
  | [], n, k => if n > 0 then some k else none
  | c :: t, n, k => if n = 3 then none else keyGo t (n + 1) ((k <<< 21) ||| (c + 1))

def ngramKey (l : List Nat) : Option Nat := keyGo l 0 0

theorem shl_or (k c : Nat) (hc : c < 0x110000) : (k <<< 21) ||| (c + 1) = k * 2097152 + (c + 1) := by
  rw [← Nat.shiftLeft_add_eq_or_of_lt (by omega : c + 1 < 2 ^ 21), Nat.shiftLeft_eq]

/-- **L1.** The n-gram key is collision free: two different n-grams of one to three Unicode
    characters never share a key (the `+ 1` keeps "a" apart from "\0a"), every key fits into
    63 bits (no `u64` overflow), and four or more characters give no key. -/
theorem ngram_key_injective (l1 l2 : List Nat) (k : Nat)
    (h1 : ∀ c ∈ l1, c < 0x110000) (h2 : ∀ c ∈ l2, c < 0x110000)
    (k1 : ngramKey l1 = some k) (k2 : ngramKey l2 = some k) : l1 = l2 ∧ k < 2 ^ 63 := by
  have key : ∀ l, (∀ c ∈ l, c < 0x110000) → ∀ k, ngramKey l = some k →
      (∃ a, l = [a] ∧ k = a + 1) ∨ (∃ a b, l = [a, b] ∧ k = (a + 1) * 2097152 + (b + 1)) ∨
      (∃ a b c, l = [a, b, c] ∧ k = ((a + 1) * 2097152 + (b + 1)) * 2097152 + (c + 1)) := by
    intro l hl k hk
    match l with
    | [] => simp [ngramKey, keyGo] at hk
    | [a] =>
      left; refine ⟨a, rfl, ?_⟩
      simp only [ngramKey, keyGo] at hk
      rw [shl_or 0 a (hl a (by simp))] at hk
      simp at hk; omega
    | [a, b] =>
      right; left; refine ⟨a, b, rfl, ?_⟩
      simp only [ngramKey, keyGo] at hk
      rw [shl_or 0 a (hl a (by simp))] at hk
      rw [shl_or _ b (hl b (by simp))] at hk
      simp at hk; omega
    | [a, b, c] =>
      right; right; refine ⟨a, b, c, rfl, ?_⟩
      simp only [ngramKey, keyGo] at hk
      rw [shl_or 0 a (hl a (by simp))] at hk
      rw [shl_or _ b (hl b (by simp))] at hk
      rw [shl_or _ c (hl c (by simp))] at hk
      simp at hk; omega
    | _ :: _ :: _ :: _ :: _ => simp [ngramKey, keyGo] at hk
  have b1 : ∀ c ∈ l1, c < 1114112 := h1
  have b2 : ∀ c ∈ l2, c < 1114112 := h2
  rcases key l1 h1 k k1 with ⟨a, rfl, rfl⟩ | ⟨a, b, rfl, rfl⟩ | ⟨a, b, c, rfl, rfl⟩ <;>
  rcases key l2 h2 _ k2 with ⟨a', rfl, h⟩ | ⟨a', b', rfl, h⟩ | ⟨a', b', c', rfl, h⟩ <;>
  simp only [List.mem_cons, List.mem_nil_iff, or_false, forall_eq_or_imp, forall_eq] at b1 b2 <;>
  simp only [List.cons.injEq, and_true] <;> omega

/-- The iteration loop of one trial: `i` from 0, body first, then
    `if i % 5 == 0 && (normalize_prob(..) > CONV_THRESHOLD || i >= ITERATION_LIMIT) { break }`.
    Returns the number of body runs (`fuel` only stands for the loop itself). -/
def trialRuns (conv : Nat → Bool) : Nat → Nat → Nat
  | 0, _ => 0
  | f + 1, i => if i % 5 = 0 ∧ (conv i = true ∨ i ≥ 1000) then 1 else 1 + trialRuns conv f (i + 1)

/-- Whether the loop ends by its `break` within the fuel. -/
def trialEnds (conv : Nat → Bool) : Nat → Nat → Bool
  | 0, _ => false
  | f + 1, i => if i % 5 = 0 ∧ (conv i = true ∨ i ≥ 1000) then true else trialEnds conv f (i + 1)

theorem trial_bound (conv : Nat → Bool) : ∀ f i, i ≤ 1000 →
    trialRuns conv f i ≤ 1001 - i ∧ (f ≥ 1001 - i → trialEnds conv f i = true) := by
  intro f
  induction f with
  | zero => intro i hi; simp [trialRuns, trialEnds]; omega
  | succ f ih =>
    intro i hi
    simp only [trialRuns, trialEnds]
    split
    · simp; omega
    · rename_i hc
      have hi' : i < 1000 := by
        by_cases h : i = 1000
        · subst h; simp at hc
        · omega
      have := ih (i + 1) (by omega)
      exact ⟨by omega, fun hf => this.2 (by omega)⟩

/-- **L2.** Every one of the 7 trials of `detect_with_probability` ends by its own `break` after
    at most 1001 rounds, for any text and any floating point outcome of the convergence test. -/
theorem langdetect_trial_terminates (conv : Nat → Bool) :
    trialEnds conv 1001 0 = true ∧ ∀ f, trialRuns conv f 0 ≤ 1001 := by
  refine ⟨(trial_bound conv 1001 0 (by omega)).2 (by omega), fun f => ?_⟩
  have := (trial_bound conv f 0 (by omega)).1
  omega

/-! ## 9. MIME detection order (`mime.rs`, `detect_bytes`) -/

/-- `detect_bytes`: only the first `BYTES_MAX` bytes count; empty, one byte, then the binary
    signatures (`%PDF-` first), then PDF after junk, then the text heuristics. The later stages
    are free parameters. -/
def detect (bytesMax : Nat) (binary : List Nat → Option String) (pdfJunk : List Nat → Bool)
    (textual : List Nat → String) (data : List Nat) : String :=
  let d := data.take bytesMax
  if d.isEmpty then "inode/x-empty"
  else if d.length = 1 then "application/octet-stream"
  else match (if d.take 5 = [37, 80, 68, 70, 45] then some "application/pdf" else binary d) with
    | some m => m
    | none => if pdfJunk d then "application/pdf" else textual d

/-- **M1.** The decision depends only on the first `BYTES_MAX` bytes (a large file is never read
    beyond them), and a file that starts with `%PDF-` is a PDF whatever the later heuristics say. -/
theorem detect_prefix_and_pdf (bytesMax : Nat) (binary : List Nat → Option String)
    (pdfJunk : List Nat → Bool) (textual : List Nat → String) (data rest : List Nat) (h5 : bytesMax ≥ 5) :
    detect bytesMax binary pdfJunk textual data =
        detect bytesMax binary pdfJunk textual (data.take bytesMax) ∧
      detect bytesMax binary pdfJunk textual ([37, 80, 68, 70, 45] ++ rest) = "application/pdf" := by
  refine ⟨by simp [detect, List.take_take], ?_⟩
  have ht : (([37, 80, 68, 70, 45] ++ rest).take bytesMax).take 5 = [37, 80, 68, 70, 45] := by
    rw [List.take_take, Nat.min_eq_left h5]; simp
  have hl : (([37, 80, 68, 70, 45] ++ rest).take bytesMax).length ≥ 5 := by
    simp; omega
  simp only [detect]
  rw [ht]
  split
  · rename_i he; simp only [List.isEmpty_iff] at he; rw [he] at hl; simp at hl
  · split
    · omega
    · simp

/-! ## Axioms -/

#print axioms open_entry_bound
#print axioms read_ok_bounded
#print axioms read_work_bounded
#print axioms read_ratio
#print axioms total_budget
#print axioms session_work_bound
#print axioms session_work_default
#print axioms sink_bounded_prefix
#print axioms sink_exact_when_fits
#print axioms sink_cut_maximal
#print axioms ref_no_amplification
#print axioms dom_bounds
#print axioms mail_nesting_bound
#print axioms b64_decode_bound
#print axioms Finding.huge_zone_wraps_to_small_offset
#print axioms zone_offset_fixed
#print axioms pdf_text_bounds
#print axioms ngram_key_injective
#print axioms langdetect_trial_terminates
#print axioms detect_prefix_and_pdf

end PaperRustProof.Parsers
