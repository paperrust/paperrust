/-
  pl-core (and pl-envlive): pagination, number filters, environment names and layers, safe paths,
  the process-local cache, ordering.

  Rust modelled (crates/pl-core/src, crates/pl-envlive/src/lib.rs):
  * pagination.rs  `PageRequest::from_query` (page size), `num_pages`, `PageRequest::resolve`,
                   `PageRequest::offset_hint`, `PageInfo::{has_next, has_previous, offset}`,
                   `fetch_page` / `fetch_page_windowed` (the one-round-trip shortcut)
  * filters.rs     `parse_number` (digits, decimal point, exponent -> integer or overflow),
                   `parse_ordering`, `apply_order_terms`
  * config.rs      `candidates`, `Env::get`, `Env::merge_file`, `Env::apply_overlay`, `var`,
                   `plan_env_aliases`;  pl-envlive `var` is the "process, then overlay" layer of `var`
  * safepath.rs    `safe_join`
  * cache.rs       `GuardedInner::{purge, live, remove, set}`, `LocalCache::add` (guarded area),
                   `LocalInner::{cull, set}` (LRU area)

  Modelling assumptions:
  * Counts, page sizes and offsets are natural numbers; the Rust bounds (`u64`, `i64`) appear as
    explicit side conditions. A page number is an integer (`i128` in Rust, never out of range for
    the statements here).
  * SQL: the filtered, sorted result is a list `rows`; `LIMIT l OFFSET o` is `(rows.drop o).take l`;
    `COUNT(*)` is `rows.length`. Page and count are read from one consistent state.
  * `parse_number`: the syntax check is taken as done; the model starts from the mantissa digits
    (integer part followed by fraction), the length of the integer part, the sign and the exponent
    (an `i64`, as `str::parse::<i64>` gives it). Before the fix `i64` addition wraps (release
    build; a debug build panics instead).
  * Environment: names are an abstract type; a setting is the list of its names in search order
    (`candidates`). An `Env` is two partial maps: `proc` (process environment, and names inserted
    by the overlay) and `file` (names from the configuration file; `merge_file` only adds names
    that are not set in the process, so the two are disjoint by construction).
  * `safe_join`: the relative name is already split at the separators; a part is empty, `.`,
    `..` or a name. `ok` says whether a name is one normal component (the platform rules of
    `Path::components` and `is_windows_reserved_component` are not modelled, only used).
  * Cache: one call runs under the mutex; time is a natural number; the guarded area is an
    association list (`by_expiry` is taken to be consistent with it, so `purge` removes exactly the
    expired entries); the LRU area is the list of its keys, oldest first.
-/

namespace PaperRustProof.Core

/-! ## 1. Pagination -/

/-- `StandardPagination.page_size` / `max_page_size`. -/
def defaultPageSize : Nat := 25
def maxPageSize : Nat := 100000

/-- `PageRequest::from_query`, the page size: `python_int`, `filter(> 0)`, `min(MAX)`, else 25. -/
def pageSizeOf (v : Option Int) : Nat :=
  match v with
  | some n => if n > 0 then min n.toNat maxPageSize else defaultPageSize
  | none => defaultPageSize

/-- `num_pages`: `count.max(1).div_ceil(page_size.max(1))`. -/
def numPages (count pageSize : Nat) : Nat :=
  (max count 1 + max pageSize 1 - 1) / max pageSize 1

inductive PageParam where
  | number (n : Int)
  | last
  | invalid

structure PageInfo where
  count : Nat
  page : Nat
  pageSize : Nat
deriving DecidableEq

/-- `PageRequest::resolve` (`none` = 404 `Invalid page.`). -/
def resolve (p : PageParam) (pageSize count : Nat) : Option PageInfo :=
  match p with
  | .last => some ⟨count, numPages count pageSize, pageSize⟩
  | .invalid => none
  | .number n =>
    if n < 1 ∨ n > (numPages count pageSize : Int) then none else some ⟨count, n.toNat, pageSize⟩

def PageInfo.offset (i : PageInfo) : Nat := (i.page - 1) * i.pageSize
def PageInfo.hasNext (i : PageInfo) : Bool := i.page < numPages i.count i.pageSize
def PageInfo.hasPrevious (i : PageInfo) : Bool := i.page > 1

def u64Max : Nat := 18446744073709551615
def i64Max : Nat := 9223372036854775807

/-- `PageRequest::offset_hint`: `u64::try_from(n)`, `checked_sub(1)`, `checked_mul(page_size)`,
    `i64::try_from(offset)`. -/
def offsetHint (p : PageParam) (pageSize : Nat) : Option Nat :=
  match p with
  | .number n =>
    if 1 ≤ n ∧ n.toNat ≤ u64Max ∧ (n.toNat - 1) * pageSize ≤ u64Max ∧ (n.toNat - 1) * pageSize ≤ i64Max
    then some ((n.toNat - 1) * pageSize) else none
  | _ => none

theorem pageSize_bounds (v : Option Int) : 1 ≤ pageSizeOf v ∧ pageSizeOf v ≤ maxPageSize := by
  unfold pageSizeOf
  cases v with
  | none => simp [defaultPageSize, maxPageSize]
  | some n =>
    by_cases h : n > 0
    · simp only [h, ite_true, maxPageSize]
      have : 1 ≤ n.toNat := by omega
      omega
    · simp [h, defaultPageSize, maxPageSize]

theorem numPages_pos (count ps : Nat) : 1 ≤ numPages count ps := by
  unfold numPages
  have hk : 0 < max ps 1 := by omega
  exact (Nat.le_div_iff_mul_le hk).mpr (by omega)

/-- `page ≤ num_pages` says exactly: the first row of the page exists (or the list is empty and
    the page is 1). -/
theorem le_numPages_iff (count ps page : Nat) (hps : 1 ≤ ps) (hp : 1 ≤ page) :
    page ≤ numPages count ps ↔ (page - 1) * ps < max count 1 := by
  unfold numPages
  have hm : max ps 1 = ps := by omega
  rw [hm, Nat.le_div_iff_mul_le (by omega)]
  obtain ⟨q, rfl⟩ : ∃ q, page = q + 1 := ⟨page - 1, by omega⟩
  rw [Nat.succ_mul, Nat.add_sub_cancel]
  omega

theorem resolve_some {p : PageParam} {ps count : Nat} {i : PageInfo} (h : resolve p ps count = some i) :
    i.count = count ∧ i.pageSize = ps ∧ 1 ≤ i.page ∧ i.page ≤ numPages count ps := by
  unfold resolve at h
  cases p with
  | last =>
    simp only [Option.some.injEq] at h
    subst h
    exact ⟨rfl, rfl, numPages_pos _ _, Nat.le_refl _⟩
  | invalid => simp at h
  | number n =>
    simp only at h
    split at h
    · simp at h
    · rename_i hn
      simp only [Option.some.injEq] at h
      subst h
      refine ⟨rfl, rfl, ?_, ?_⟩ <;> simp only <;> omega

/-- **Main theorem 1 (page within bounds).** A request that is not answered with 404 has a page
    between 1 and the number of pages, and its offset points at an existing row (for an empty
    list: page 1, offset 0). -/
theorem resolve_in_bounds {p : PageParam} {ps count : Nat} {i : PageInfo} (hps : 1 ≤ ps)
    (h : resolve p ps count = some i) :
    1 ≤ i.page ∧ i.page ≤ numPages count ps ∧ i.offset < max count 1 := by
  obtain ⟨hc, hs, h1, h2⟩ := resolve_some h
  refine ⟨h1, h2, ?_⟩
  unfold PageInfo.offset
  rw [hs]
  exact (le_numPages_iff count ps i.page hps h1).mp h2

/-- **Main theorem 2 (no off-by-one in `next`).** `next` is present exactly when rows remain
    behind this page. -/
theorem hasNext_iff (i : PageInfo) (hps : 1 ≤ i.pageSize) (h1 : 1 ≤ i.page) :
    i.hasNext = true ↔ i.offset + i.pageSize < i.count := by
  unfold PageInfo.hasNext PageInfo.offset
  simp only [decide_eq_true_eq]
  have key := le_numPages_iff i.count i.pageSize (i.page + 1) hps (by omega)
  rw [Nat.add_sub_cancel] at key
  have hlt : i.page < numPages i.count i.pageSize ↔ i.page + 1 ≤ numPages i.count i.pageSize := by omega
  rw [hlt, key]
  obtain ⟨q, hq⟩ : ∃ q, i.page = q + 1 := ⟨i.page - 1, by omega⟩
  rw [hq, Nat.add_sub_cancel, Nat.succ_mul]
  have hpos : 0 < q * i.pageSize + i.pageSize := by omega
  omega

/-- **Main theorem 3 (`previous`).** `previous` is present exactly when the page does not start at
    the first row; the page it names is at least 1. -/
theorem hasPrevious_iff (i : PageInfo) (hps : 1 ≤ i.pageSize) :
    i.hasPrevious = true ↔ 0 < i.offset := by
  unfold PageInfo.hasPrevious PageInfo.offset
  simp only [decide_eq_true_eq]
  constructor
  · intro h
    exact Nat.mul_pos (by omega) (by omega)
  · intro h
    rcases Nat.lt_or_ge 1 i.page with h1 | h1
    · exact h1
    · have : i.page - 1 = 0 := by omega
      rw [this, Nat.zero_mul] at h
      omega

/-- **Main theorem 4 (every row is on exactly one valid page).** Row `r` lies on page
    `r / page_size + 1`; that page is accepted, and its window contains `r`. -/
theorem every_row_reachable (count ps r : Nat) (hps : 1 ≤ ps) (hr : r < count) :
    ∃ i, resolve (.number ((r / ps + 1 : Nat) : Int)) ps count = some i ∧
      i.offset ≤ r ∧ r < i.offset + ps := by
  have hdiv : r / ps * ps ≤ r := Nat.div_mul_le_self r ps
  have hlt : r < r / ps * ps + ps := Nat.lt_div_mul_add (by omega)
  generalize r / ps = q at hdiv hlt ⊢
  have hle : q + 1 ≤ numPages count ps := by
    rw [le_numPages_iff count ps (q + 1) hps (by omega), Nat.add_sub_cancel]
    omega
  refine ⟨⟨count, q + 1, ps⟩, ?_, ?_, ?_⟩
  · unfold resolve
    simp only
    rw [ite_eq_right (by omega)]
    congr 2
  · simpa only [PageInfo.offset, Nat.add_sub_cancel] using hdiv
  · simpa only [PageInfo.offset, Nat.add_sub_cancel] using hlt

/-- The offset computed without the count is the offset of the validated page. -/
theorem offsetHint_agrees {p : PageParam} {ps count o : Nat} {i : PageInfo}
    (hh : offsetHint p ps = some o) (hr : resolve p ps count = some i) : i.offset = o := by
  cases p with
  | last => simp [offsetHint] at hh
  | invalid => simp [offsetHint] at hh
  | number n =>
    unfold offsetHint at hh
    unfold resolve at hr
    simp only at hh hr
    split at hh
    · split at hr
      · simp at hr
      · simp only [Option.some.injEq] at hh hr
        subst hr
        simpa [PageInfo.offset] using hh
    · simp at hh

/-- PR-074 as a theorem: a hint is never a truncated number; it fits PostgreSQL's `bigint`. -/
theorem offsetHint_exact {n : Int} {ps o : Nat} (hh : offsetHint (.number n) ps = some o) :
    1 ≤ n ∧ o = (n.toNat - 1) * ps ∧ o ≤ i64Max := by
  unfold offsetHint at hh
  simp only at hh
  split at hh
  · rename_i hc
    simp only [Option.some.injEq] at hh
    exact ⟨hc.1, hh.symm, by omega⟩
  · simp at hh

/-- **Main theorem 5 (no overflow).** With an `i64` count the offset fits `i64` and `page + 1`
    (the `next` link) fits `u64`. -/
theorem resolve_no_overflow {p : PageParam} {ps count : Nat} {i : PageInfo} (hps : 1 ≤ ps)
    (hc : count ≤ i64Max) (h : resolve p ps count = some i) :
    i.offset ≤ i64Max ∧ i.page + 1 ≤ u64Max := by
  obtain ⟨h1, h2, h3⟩ := resolve_in_bounds hps h
  have hpage : i.page - 1 ≤ i.offset := by
    unfold PageInfo.offset
    rw [(resolve_some h).2.1]
    exact Nat.le_mul_of_pos_right _ (by omega)
  simp only [i64Max, u64Max] at *
  omega

/-- `LIMIT l OFFSET o`. -/
def window {α : Type} (rows : List α) (off lim : Nat) : List α := (rows.drop off).take lim

/-- `fetch_page` / `fetch_page_windowed`: with an offset hint the page and the total come back
    in one query (the total sits in every row); an empty first page means zero hits without a
    second query; an empty later page is followed by a separate `COUNT`. -/
def fetchPage {α : Type} (rows : List α) (p : PageParam) (ps : Nat) : Option (List α × PageInfo) :=
  match offsetHint p ps with
  | some off =>
    if (window rows off ps).isEmpty then
      (resolve p ps (if off = 0 ∧ 0 < ps then 0 else rows.length)).map fun i => ([], i)
    else (resolve p ps rows.length).map fun i => (window rows off ps, i)
  | none => (resolve p ps rows.length).map fun i => (window rows i.offset i.pageSize, i)

/-- **Main theorem 6 (the shortcut is the plain algorithm).** Whatever branch `fetch_page` takes,
    the answer is: count, validate the page against the count, return that page's window. In
    particular the count in the answer is the true count, also on the "empty first page" path. -/
theorem fetchPage_spec {α : Type} (rows : List α) (p : PageParam) (ps : Nat) (hps : 1 ≤ ps) :
    fetchPage rows p ps = (resolve p ps rows.length).map fun i => (window rows i.offset ps, i) := by
  unfold fetchPage
  cases hh : offsetHint p ps with
  | none =>
    simp only
    cases hr : resolve p ps rows.length with
    | none => rfl
    | some i => simp [(resolve_some hr).2.1]
  | some off =>
    simp only
    by_cases hempty : (window rows off ps).isEmpty = true
    · rw [ite_eq_left hempty]
      have hw : window rows off ps = [] := List.isEmpty_iff.mp hempty
      have htot : (if off = 0 ∧ 0 < ps then 0 else rows.length) = rows.length := by
        by_cases h0 : off = 0 ∧ 0 < ps
        · rw [ite_eq_left h0]
          obtain ⟨h0a, _⟩ := h0
          subst h0a
          cases rows with
          | nil => rfl
          | cons a t =>
            obtain ⟨q, rfl⟩ : ∃ q, ps = q + 1 := ⟨ps - 1, by omega⟩
            simp [window] at hw
        · rw [ite_eq_right h0]
      rw [htot]
      cases hr : resolve p ps rows.length with
      | none => rfl
      | some i => simp [offsetHint_agrees hh hr, hw]
    · rw [ite_eq_right hempty]
      cases hr : resolve p ps rows.length with
      | none => rfl
      | some i => simp [offsetHint_agrees hh hr]

/-! ## 2. `parse_number`: digits and exponent to an integer -/

/-- Decimal value of a digit string. -/
def val : List Nat → Nat
  | [] => 0
  | d :: ds => d * 10 ^ ds.length + val ds

/-- Number of leading zeros (`digits.len() - digits.trim_start_matches('0').len()`). -/
def lead : List Nat → Nat
  | [] => 0
  | d :: ds => if d = 0 then lead ds + 1 else 0

inductive IntValue where
  | value (v : Int)
  | overflow (negative : Bool)
deriving DecidableEq

/-- The end of `parse_number`: strip zeros, `parse::<i128>`, sign, `i64::try_from`. -/
def classify (neg : Bool) (m : Nat) : IntValue :=
  if m = 0 then .value 0
  else if neg then (if m ≤ 9223372036854775808 then .value (-(m : Int)) else .overflow true)
  else (if m ≤ 9223372036854775807 then .value (m : Int) else .overflow false)

/-- What Python computes: `int(Decimal)` truncates, so the magnitude is
    `floor(val ds * 10^p / 10^len)` where `p` is the number of digits before the decimal point
    after applying the exponent. -/
def trueMag (ds : List Nat) (p : Int) : Nat :=
  val ds * 10 ^ p.toNat / 10 ^ (ds.length + (-p).toNat)

/-- `i64` wrapping addition result as a signed number. -/
def wrapI64 (x : Int) : Int := (x + 9223372036854775808) % 18446744073709551616 - 9223372036854775808

/-- `i64::saturating_add`. -/
def satI64 (x : Int) : Int :=
  if x > 9223372036854775807 then 9223372036854775807
  else if x < -9223372036854775808 then -9223372036854775808 else x

/-- The code before the fix (release build): `point = ip.len() as i64 + exp` wraps; a value that
    reaches beyond the digits is "overflow" as soon as `point > 40`, leading zeros included. -/
def parseOld (neg : Bool) (ds : List Nat) (ipLen : Nat) (exp : Int) : IntValue :=
  let point := wrapI64 (ipLen + exp)
  if point ≤ 0 then .value 0
  else if ds.length ≤ point.toNat then
    if lead ds = ds.length then .value 0
    else if point > 40 then .overflow neg
    else classify neg (val ds * 10 ^ (point.toNat - ds.length))
  else classify neg (val (ds.take point.toNat))

/-- The fixed code: saturating position, and the overflow shortcut counts significant digits. -/
def parseFixed (neg : Bool) (ds : List Nat) (ipLen : Nat) (exp : Int) : IntValue :=
  let point := satI64 (ipLen + exp)
  if point ≤ 0 then .value 0
  else if ds.length ≤ point.toNat then
    if lead ds = ds.length then .value 0
    else if point - lead ds > 40 then .overflow neg
    else classify neg (val ds * 10 ^ (point.toNat - ds.length))
  else classify neg (val (ds.take point.toNat))

theorem val_append (a b : List Nat) : val (a ++ b) = val a * 10 ^ b.length + val b := by
  induction a with
  | nil => simp [val]
  | cons d a ih =>
    simp only [List.cons_append, val, ih, List.length_append, Nat.pow_add, Nat.add_mul, Nat.mul_assoc,
      Nat.add_assoc]

theorem val_lt (ds : List Nat) (h : ∀ d ∈ ds, d < 10) : val ds < 10 ^ ds.length := by
  induction ds with
  | nil => simp [val]
  | cons d ds ih =>
    have hd : d < 10 := h d (List.mem_cons_self ..)
    have ih' := ih (fun x hx => h x (List.mem_cons_of_mem _ hx))
    simp only [val, List.length_cons, Nat.pow_succ]
    have : d * 10 ^ ds.length ≤ 9 * 10 ^ ds.length := Nat.mul_le_mul_right _ (by omega)
    omega

theorem lead_le (ds : List Nat) : lead ds ≤ ds.length := by
  induction ds with
  | nil => simp [lead]
  | cons d ds ih =>
    simp only [lead, List.length_cons]
    split <;> omega

theorem val_zero_of_lead (ds : List Nat) (h : lead ds = ds.length) : val ds = 0 := by
  induction ds with
  | nil => rfl
  | cons d ds ih =>
    simp only [lead, List.length_cons] at h
    split at h
    · rename_i hd
      simp only [val, hd, Nat.zero_mul, Nat.zero_add]
      exact ih (by omega)
    · omega

/-- A digit string that is not all zeros is at least `10^(significant digits - 1)`. -/
theorem val_ge_of_lead (ds : List Nat) (h : lead ds < ds.length) :
    10 ^ (ds.length - lead ds - 1) ≤ val ds := by
  induction ds with
  | nil => simp [lead] at h
  | cons d ds ih =>
    simp only [lead, List.length_cons] at h ⊢
    split at h
    · rename_i hd
      rw [ite_eq_left hd]
      simp only [val, hd, Nat.zero_mul, Nat.zero_add]
      have := ih (by omega)
      have he : ds.length + 1 - (lead ds + 1) - 1 = ds.length - lead ds - 1 := by omega
      rw [he]
      exact this
    · rename_i hd
      rw [ite_eq_right hd]
      simp only [val, Nat.sub_zero, Nat.add_sub_cancel]
      have : 1 * 10 ^ ds.length ≤ d * 10 ^ ds.length := Nat.mul_le_mul_right _ (by omega)
      omega

theorem trueMag_nonpos (ds : List Nat) (p : Int) (hd : ∀ d ∈ ds, d < 10) (hp : p ≤ 0) :
    trueMag ds p = 0 := by
  unfold trueMag
  have h0 : p.toNat = 0 := by omega
  rw [h0, Nat.pow_zero, Nat.mul_one]
  apply Nat.div_eq_of_lt
  have h1 := val_lt ds hd
  have h2 : 10 ^ ds.length ≤ 10 ^ (ds.length + (-p).toNat) := Nat.pow_le_pow_right (by omega) (by omega)
  omega

theorem trueMag_beyond (ds : List Nat) (p : Int) (hp : (ds.length : Int) ≤ p) :
    trueMag ds p = val ds * 10 ^ (p.toNat - ds.length) := by
  unfold trueMag
  have h0 : (-p).toNat = 0 := by omega
  have h1 : p.toNat = (p.toNat - ds.length) + ds.length := by omega
  rw [h0, Nat.add_zero]
  conv => lhs; rw [h1, Nat.pow_add, ← Nat.mul_assoc]
  exact Nat.mul_div_cancel _ (Nat.pow_pos (by omega))

theorem trueMag_inside (ds : List Nat) (p : Int) (hd : ∀ d ∈ ds, d < 10) (hp0 : 0 < p)
    (hp : p < (ds.length : Int)) : trueMag ds p = val (ds.take p.toNat) := by
  unfold trueMag
  have h0 : (-p).toNat = 0 := by omega
  rw [h0, Nat.add_zero]
  have hk : p.toNat ≤ ds.length := by omega
  have hsplit : ds = ds.take p.toNat ++ ds.drop p.toNat := (List.take_append_drop _ _).symm
  have hlen : (ds.drop p.toNat).length = ds.length - p.toNat := List.length_drop ..
  have hva : val ds = val (ds.take p.toNat) * 10 ^ (ds.length - p.toNat) + val (ds.drop p.toNat) := by
    conv => lhs; rw [hsplit]
    rw [val_append, hlen]
  have hr : val (ds.drop p.toNat) < 10 ^ (ds.length - p.toNat) := by
    have := val_lt (ds.drop p.toNat) (fun x hx => hd x (List.mem_of_mem_drop hx))
    rwa [hlen] at this
  have hpow : 10 ^ ds.length = 10 ^ (ds.length - p.toNat) * 10 ^ p.toNat := by
    rw [← Nat.pow_add]
    congr 1
    omega
  rw [hpow, Nat.mul_div_mul_right _ _ (Nat.pow_pos (by omega)), hva]
  have hpos : 0 < 10 ^ (ds.length - p.toNat) := Nat.pow_pos (by omega)
  rw [Nat.add_comm, Nat.add_mul_div_right _ _ hpos, Nat.div_eq_of_lt hr, Nat.zero_add]

/-- More than 40 significant digits before the decimal point never fit an `i64`. -/
theorem trueMag_huge (ds : List Nat) (p : Int) (hl : lead ds < ds.length) (hp : (ds.length : Int) ≤ p)
    (hbig : p - lead ds > 40) : 10 ^ 40 ≤ trueMag ds p := by
  rw [trueMag_beyond ds p hp]
  have h1 := val_ge_of_lead ds hl
  have h2 : 10 ^ (ds.length - lead ds - 1) * 10 ^ (p.toNat - ds.length) ≤ val ds * 10 ^ (p.toNat - ds.length) :=
    Nat.mul_le_mul_right _ h1
  rw [← Nat.pow_add] at h2
  have h3 : 10 ^ 40 ≤ 10 ^ (ds.length - lead ds - 1 + (p.toNat - ds.length)) :=
    Nat.pow_le_pow_right (by omega) (by omega)
  omega

theorem classify_huge (neg : Bool) (m : Nat) (h : 10 ^ 40 ≤ m) : classify neg m = .overflow neg := by
  have h40 : (10 : Nat) ^ 40 = 10000000000000000000000000000000000000000 := by decide
  rw [h40] at h
  unfold classify
  rw [ite_eq_right (by omega)]
  cases neg
  · simp only [Bool.false_eq_true, ite_false]
    rw [ite_eq_right (by omega)]
  · simp only [ite_true]
    rw [ite_eq_right (by omega)]

/-- **Main theorem 7 (`parse_number` after the fix is exact).** For every digit string, every
    position of the decimal point and every `i64` exponent, the result is the truncated value of
    the decimal number if it fits an `i64`, and "overflow" with the right sign otherwise. -/
theorem parseFixed_correct (neg : Bool) (ds : List Nat) (ipLen : Nat) (exp : Int)
    (hd : ∀ d ∈ ds, d < 10) (hlen : ds.length < 4611686018427387904)
    (hexp : -9223372036854775808 ≤ exp ∧ exp ≤ 9223372036854775807) :
    parseFixed neg ds ipLen exp = classify neg (trueMag ds (ipLen + exp)) := by
  have hip : (0 : Int) ≤ ipLen := Int.natCast_nonneg _
  unfold parseFixed
  simp only
  by_cases hsat : (ipLen : Int) + exp > 9223372036854775807
  · -- saturated: the true position is even larger
    have hs : satI64 (ipLen + exp) = 9223372036854775807 := by simp [satI64, hsat]
    rw [hs]
    rw [ite_eq_right (by omega), ite_eq_left (by omega)]
    by_cases hz : lead ds = ds.length
    · rw [ite_eq_left hz]
      have : trueMag ds (ipLen + exp) = 0 := by
        unfold trueMag
        rw [val_zero_of_lead ds hz, Nat.zero_mul, Nat.zero_div]
      rw [this]
      rfl
    · have hl : lead ds < ds.length := Nat.lt_of_le_of_ne (lead_le ds) hz
      rw [ite_eq_right hz, ite_eq_left (by omega)]
      exact (classify_huge neg _ (trueMag_huge ds _ hl (by omega) (by omega))).symm
  · have hs : satI64 (ipLen + exp) = ipLen + exp := by
      unfold satI64
      rw [ite_eq_right hsat, ite_eq_right (by omega)]
    rw [hs]
    by_cases hp : (ipLen : Int) + exp ≤ 0
    · rw [ite_eq_left hp, trueMag_nonpos ds _ hd hp]
      rfl
    · rw [ite_eq_right hp]
      by_cases hb : ds.length ≤ ((ipLen : Int) + exp).toNat
      · rw [ite_eq_left hb]
        by_cases hz : lead ds = ds.length
        · rw [ite_eq_left hz]
          have : trueMag ds (ipLen + exp) = 0 := by
            unfold trueMag
            rw [val_zero_of_lead ds hz, Nat.zero_mul, Nat.zero_div]
          rw [this]
          rfl
        · have hl : lead ds < ds.length := Nat.lt_of_le_of_ne (lead_le ds) hz
          rw [ite_eq_right hz]
          by_cases hbig : (ipLen : Int) + exp - lead ds > 40
          · rw [ite_eq_left hbig]
            exact (classify_huge neg _ (trueMag_huge ds _ hl (by omega) hbig)).symm
          · rw [ite_eq_right hbig, trueMag_beyond ds _ (by omega)]
      · rw [ite_eq_right hb, trueMag_inside ds _ hd (by omega) (by omega)]

namespace Finding

/-- **Finding C1.** Before the fix `1e9223372036854775807` (one digit, exponent `i64::MAX`) was
    read as 0: the position wrapped to a negative number. -/
theorem c1_exponent_wraps : parseOld false [1] 1 9223372036854775807 = .value 0 := by decide

/-- ... although the number is far outside `i64`; the fixed code says so. -/
theorem c1_fixed : parseFixed false [1] 1 9223372036854775807 = .overflow false := by decide

/-- **Finding C2.** Before the fix a small number written with many leading zeros
    (41 positions: forty zeros and a 7) was reported as out of range. -/
theorem c2_leading_zeros : parseOld false (List.replicate 40 0 ++ [7]) 41 0 = .overflow false := by decide

/-- The fixed code returns 7. -/
theorem c2_fixed : parseFixed false (List.replicate 40 0 ++ [7]) 41 0 = .value 7 := by decide

end Finding

/-! ## 3. Environment: names of a setting, process / database / file -/

/-- Process environment (`proc`, also holds names the overlay inserted) and configuration file
    (`file`, the names in `file_keys`). -/
structure Env (N V : Type) where
  proc : N → Option V
  file : N → Option V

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

theorem findSome_none {α β : Type} (l : List α) (f : α → Option β) (h : ∀ a ∈ l, f a = none) :
    l.findSome? f = none := by
  induction l with
  | nil => rfl
  | cons x t ih =>
    simp only [List.findSome?_cons]
    rw [h x (List.mem_cons_self ..)]
    exact ih (fun a ha => h a (List.mem_cons_of_mem _ ha))

/-- A function that is `some v` at `k` and `none` at every other name of the list. -/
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

/-- `Env::get` before the fix: the first name of the setting that is set, whatever its origin. -/
def Env.getOld {N V : Type} (e : Env N V) (cs : List N) : Option V :=
  cs.findSome? fun n => (e.proc n).or (e.file n)

/-- `Env::get` after the fix: first the names set in the process environment, then the rest. -/
def Env.get {N V : Type} (e : Env N V) (cs : List N) : Option V :=
  (cs.findSome? e.proc).or (e.getOld cs)

/-- `Env::apply_overlay` for one stored value `k = v` (`cs` = `candidates(k)`): skipped if a name of
    the setting is set in the process environment; otherwise every name is removed and `k` set. -/
def Env.overlay {N V : Type} [DecidableEq N] (e : Env N V) (cs : List N) (k : N) (v : V) : Env N V :=
  if cs.any (fun n => (e.proc n).isSome) = true then e
  else { proc := fun n => if n = k then some v else if n ∈ cs then none else e.proc n,
         file := fun n => if n ∈ cs then none else e.file n }

/-- **Main theorem 8 (process environment wins, deterministically).** If any name of the setting is
    set in the process environment, `get` returns the value of the first such name in search
    order, and nothing in the configuration file can change the answer. -/
theorem get_process_wins {N V : Type} (e : Env N V) (cs : List N) (h : ∃ n ∈ cs, (e.proc n).isSome = true) :
    e.get cs = cs.findSome? e.proc ∧ (e.get cs).isSome = true ∧
      ∀ file', (Env.mk e.proc file').get cs = e.get cs := by
  have hs := findSome_isSome cs e.proc h
  have key : ∀ e' : Env N V, e'.proc = e.proc → e'.get cs = cs.findSome? e.proc := by
    intro e' he
    unfold Env.get
    rw [he]
    cases hf : cs.findSome? e.proc with
    | none => rw [hf] at hs; cases hs
    | some x => rfl
  refine ⟨key e rfl, ?_, ?_⟩
  · rw [key e rfl]; exact hs
  · intro file'
    rw [key ⟨e.proc, file'⟩ rfl, key e rfl]

/-- **Main theorem 9 (database value: below the process environment, above the file).** -/
theorem overlay_precedence {N V : Type} [DecidableEq N] (e : Env N V) (cs : List N) (k : N) (v : V) (hk : k ∈ cs) :
    ((∃ n ∈ cs, (e.proc n).isSome = true) → (e.overlay cs k v).get cs = e.get cs) ∧
    ((∀ n ∈ cs, e.proc n = none) → (e.overlay cs k v).get cs = some v) := by
  constructor
  · intro h
    have : cs.any (fun n => (e.proc n).isSome) = true := List.any_eq_true.mpr h
    unfold Env.overlay
    rw [ite_eq_left this]
  · intro h
    have hany : ¬ cs.any (fun n => (e.proc n).isSome) = true := by
      intro hc
      obtain ⟨n, hn, hsome⟩ := List.any_eq_true.mp hc
      rw [h n hn] at hsome
      cases hsome
    unfold Env.overlay
    rw [ite_eq_right hany]
    unfold Env.get
    have : cs.findSome? (fun n => if n = k then some v else if n ∈ cs then none else e.proc n) = some v := by
      apply findSome_single cs k v _ hk
      intro a ha
      by_cases hak : a = k
      · simp [hak]
      · simp [hak, ha]
    simp only [this]
    rfl

/-- A stored value of one setting does not change what another setting reads. -/
theorem overlay_frame {N V : Type} [DecidableEq N] (e : Env N V) (cs cs' : List N) (k : N) (v : V) (hk : k ∈ cs)
    (hdis : ∀ n ∈ cs', n ∉ cs) : (e.overlay cs k v).get cs' = e.get cs' := by
  unfold Env.overlay
  split
  · rfl
  · have hne : ∀ n ∈ cs', n ≠ k := fun n hn hnk => hdis n hn (hnk ▸ hk)
    unfold Env.get Env.getOld
    simp only
    rw [findSome_congr cs' _ e.proc (fun a ha => by simp [hne a ha, hdis a ha]),
      findSome_congr cs' (fun n => ((if n = k then some v else if n ∈ cs then none else e.proc n).or
        (if n ∈ cs then none else e.file n))) (fun n => (e.proc n).or (e.file n))
        (fun a ha => by simp [hne a ha, hdis a ha])]

/-- `var` before the fix (and pl-envlive `var` per name): process environment, then the overlay. -/
def varOld {N V : Type} (proc ov : N → Option V) (cs : List N) : Option V :=
  (cs.findSome? proc).or (cs.findSome? ov)

/-- `var_from` (after the fix): process environment, overlay, configuration file. -/
def varFrom {N V : Type} (proc ov file : N → Option V) (cs : List N) : Option V :=
  (cs.findSome? proc).or ((cs.findSome? ov).or (cs.findSome? file))

/-- `Env::from_process` seen from one setting: the raw environment with the stored value of the
    setting (if there is one) applied as overlay. -/
def fromProcess {N V : Type} [DecidableEq N] (proc file : N → Option V) (cs : List N) (k : N) (db : Option V) :
    Env N V :=
  match db with
  | some v => (Env.mk proc file).overlay cs k v
  | none => ⟨proc, file⟩

/-- **Main theorem 10 (`var` and `Env::from_process().get` agree).** Both readers of a setting see
    the same value: process environment > database > file. -/
theorem var_agrees {N V : Type} [DecidableEq N] (proc file : N → Option V) (cs : List N) (k : N) (db : Option V)
    (hk : k ∈ cs) :
    (fromProcess proc file cs k db).get cs = varFrom proc (fun n => if n = k then db else none) file cs := by
  unfold varFrom
  cases hp : cs.findSome? proc with
  | some x =>
    have hex : ∃ n ∈ cs, (proc n).isSome = true := by
      refine Classical.byContradiction fun hno => ?_
      have : cs.findSome? proc = none := findSome_none cs proc (fun a ha => by
        cases hpa : proc a with
        | none => rfl
        | some y => exact absurd ⟨a, ha, by rw [hpa]; rfl⟩ hno)
      rw [this] at hp
      cases hp
    have hg : ∀ e : Env N V, e.proc = proc → e.get cs = some x := by
      intro e he
      have := (get_process_wins e cs (by rw [he]; exact hex)).1
      rw [this, he, hp]
    cases db with
    | none => exact hg _ rfl
    | some v =>
      unfold fromProcess
      simp only
      rw [((overlay_precedence ⟨proc, file⟩ cs k v hk).1 hex)]
      exact hg _ rfl
  | none =>
    have hall : ∀ n ∈ cs, proc n = none := by
      intro n hn
      cases hpn : proc n with
      | none => rfl
      | some y =>
        have := findSome_isSome cs proc ⟨n, hn, by rw [hpn]; rfl⟩
        rw [hp] at this
        cases this
    cases db with
    | none =>
      unfold fromProcess Env.get Env.getOld
      simp only
      rw [hp, findSome_none cs (fun n => if n = k then (none : Option V) else none) (fun a _ => by simp),
        findSome_congr cs (fun n => (proc n).or (file n)) file (fun a ha => by simp [hall a ha])]
      rfl
    | some v =>
      unfold fromProcess
      simp only
      rw [((overlay_precedence ⟨proc, file⟩ cs k v hk).2 hall),
        findSome_single cs k v (fun n => if n = k then some v else none) hk (fun a _ => rfl)]
      rfl

/-- One setting in the process environment at start: transitional, primary and upstream name. -/
structure Names (V : Type) where
  legacy : Option V
  primary : Option V
  upstream : Option V

/-- `plan_env_aliases` for one setting: `PAPERLESS_RS_X` fills a missing `PAPERRUST_X`; a set
    `PAPERRUST_X` of a setting that also exists upstream is copied to `PAPERLESS_X`. -/
def planAliases {V : Type} (own : Bool) (x : Names V) : Names V :=
  { legacy := x.legacy,
    primary := x.primary.or x.legacy,
    upstream := if own = true then x.upstream else (x.primary.or x.legacy).or x.upstream }

/-- **Main theorem 11 (name mirroring at start).** After the mirroring, a reader that only knows
    `PAPERLESS_X` gets what `candidates` would give (`PAPERRUST_X` first); a reader of the primary
    name gets what it got before; and doing it twice changes nothing. -/
theorem planAliases_consistent {V : Type} (own : Bool) (x : Names V) :
    (own = false → (planAliases own x).upstream = (planAliases own x).primary.or (planAliases own x).upstream) ∧
    ((planAliases own x).primary.or (planAliases own x).legacy = x.primary.or x.legacy) ∧
    planAliases own (planAliases own x) = planAliases own x := by
  obtain ⟨l, p, u⟩ := x
  cases own <;> cases l <;> cases p <;> cases u <;> simp [planAliases]

/-! ## 4. `safe_join` -/

inductive Seg (S : Type) where
  | empty
  | dot
  | dotdot
  | name (s : S)

/-- The loop of `safe_join`; the stack `st` holds the kept parts, newest first. -/
def joinAux {S : Type} (ok : S → Bool) : List (Seg S) → List S → Option (List S)
  | [], st => some st
  | .empty :: r, st => joinAux ok r st
  | .dot :: r, st => joinAux ok r st
  | .dotdot :: r, st =>
    match st with
    | [] => none
    | _ :: st' => joinAux ok r st'
  | .name s :: r, st => if ok s = true then joinAux ok r (s :: st) else none

/-- `safe_join`: `bad` = contains NUL or starts with a separator; result = parts below the root. -/
def safeJoin {S : Type} (ok : S → Bool) (bad : Bool) (segs : List (Seg S)) : Option (List S) :=
  if bad = true then none else (joinAux ok segs []).map List.reverse

theorem joinAux_ok {S : Type} (ok : S → Bool) (segs : List (Seg S)) (st r : List S)
    (h : joinAux ok segs st = some r) (hst : ∀ s ∈ st, ok s = true) : ∀ s ∈ r, ok s = true := by
  induction segs generalizing st with
  | nil =>
    simp only [joinAux, Option.some.injEq] at h
    subst h
    exact hst
  | cons x t ih =>
    cases x with
    | empty => exact ih st h hst
    | dot => exact ih st h hst
    | dotdot =>
      cases st with
      | nil => simp [joinAux] at h
      | cons a st' => exact ih st' h (fun s hs => hst s (List.mem_cons_of_mem _ hs))
    | name s =>
      simp only [joinAux] at h
      split at h
      · rename_i hok
        refine ih (s :: st) h ?_
        intro y hy
        rcases List.mem_cons.mp hy with rfl | hy'
        · exact hok
        · exact hst y hy'
      · cases h

theorem joinAux_append {S : Type} (ok : S → Bool) (pre suf : List (Seg S)) (st r : List S)
    (h : joinAux ok (pre ++ suf) st = some r) :
    ∃ mid, joinAux ok pre st = some mid ∧ joinAux ok suf mid = some r := by
  induction pre generalizing st with
  | nil => exact ⟨st, rfl, h⟩
  | cons x t ih =>
    cases x with
    | empty => exact ih st h
    | dot => exact ih st h
    | dotdot =>
      cases st with
      | nil => simp [joinAux] at h
      | cons a st' => exact ih st' h
    | name s =>
      simp only [List.cons_append, joinAux] at h ⊢
      split at h
      · rename_i hok
        rw [ite_eq_left hok]
        exact ih (s :: st) h
      · cases h

/-- **Main theorem 12 (`safe_join` stays below the root).** An accepted name consists only of
    normal components (no `..`, no `.`, nothing absolute), and at no point of the walk did it stand
    above the root: every prefix of the name is itself accepted, and a `..` met at the root
    refuses the whole name, whatever follows. -/
theorem safeJoin_contained {S : Type} (ok : S → Bool) (bad : Bool) (segs : List (Seg S)) (r : List S)
    (h : safeJoin ok bad segs = some r) :
    bad = false ∧ (∀ s ∈ r, ok s = true) ∧
    (∀ pre suf, segs = pre ++ suf → (safeJoin ok bad pre).isSome = true) ∧
    (∀ pre suf, segs = pre ++ Seg.dotdot :: suf → safeJoin ok bad pre ≠ some []) := by
  unfold safeJoin at h
  cases bad with
  | true => simp at h
  | false =>
    simp only [Bool.false_eq_true, ite_false] at h
    cases hj : joinAux ok segs [] with
    | none => rw [hj] at h; cases h
    | some st =>
      rw [hj] at h
      simp only [Option.map_some, Option.some.injEq] at h
      subst h
      refine ⟨rfl, ?_, ?_, ?_⟩
      · intro s hs
        exact joinAux_ok ok segs [] st hj (fun _ hx => by cases hx) s (List.mem_reverse.mp hs)
      · intro pre suf hsplit
        subst hsplit
        obtain ⟨mid, hmid, _⟩ := joinAux_append ok pre suf [] st hj
        simp [safeJoin, hmid]
      · intro pre suf hsplit hpre
        subst hsplit
        obtain ⟨mid, hmid, hrest⟩ := joinAux_append ok pre (Seg.dotdot :: suf) [] st hj
        simp only [safeJoin, Bool.false_eq_true, ite_false, hmid, Option.map_some, Option.some.injEq,
          List.reverse_eq_nil_iff] at hpre
        subst hpre
        simp [joinAux] at hrest

/-! ## 5. Local cache: the guarded area (locks, throttles, replay markers) and the LRU area -/

/-- Entry of the guarded area: key, value, expiry (`none` = never). -/
abbrev GEntry (K V : Type) := K × V × Option Nat

/-- `!e.expires.is_some_and(|x| x <= now)`. -/
def glive {K V : Type} (now : Nat) (it : GEntry K V) : Bool :=
  match it.2.2 with
  | some t => decide (now < t)
  | none => true

/-- `GuardedInner::purge`. -/
def gpurge {K V : Type} (now : Nat) (l : List (GEntry K V)) : List (GEntry K V) := l.filter (glive now)

def gfind {K V : Type} [DecidableEq K] (l : List (GEntry K V)) (k : K) : Option (GEntry K V) :=
  l.find? fun it => decide (it.1 = k)

/-- `GuardedInner::live(key, now).is_some()`. -/
def gliveKey {K V : Type} [DecidableEq K] (now : Nat) (l : List (GEntry K V)) (k : K) : Bool :=
  match gfind l k with
  | some it => glive now it
  | none => false

/-- `GuardedInner::set`: replace an existing key; a new key only below the limit. -/
def gset {K V : Type} [DecidableEq K] (max : Nat) (l : List (GEntry K V)) (k : K) (v : V) (exp : Option Nat) :
    Bool × List (GEntry K V) :=
  if l.any (fun it => decide (it.1 = k)) = true then (true, (k, v, exp) :: l.filter (fun it => decide (it.1 ≠ k)))
  else if max ≤ l.length then (false, l)
  else (true, (k, v, exp) :: l)

/-- `LocalCache::add` for a guarded key: purge, refuse if live, else `set`. -/
def gadd {K V : Type} [DecidableEq K] (max now : Nat) (l : List (GEntry K V)) (k : K) (v : V) (exp : Option Nat) :
    Bool × List (GEntry K V) :=
  if gliveKey now (gpurge now l) k = true then (false, gpurge now l) else gset max (gpurge now l) k v exp

/-- What other callers may do to the guarded area. -/
inductive GOp (K V : Type) where
  | set (k : K) (v : V) (exp : Option Nat)
  | add (k : K) (v : V) (exp : Option Nat)
  | del (k : K)

def GOp.key {K V : Type} : GOp K V → K
  | .set k _ _ => k
  | .add k _ _ => k
  | .del k => k

def gstep {K V : Type} [DecidableEq K] (max : Nat) (l : List (GEntry K V)) (now : Nat) : GOp K V → List (GEntry K V)
  | .set k v e => (gset max (gpurge now l) k v e).2
  | .add k v e => (gadd max now l k v e).2
  | .del k => l.filter fun it => decide (it.1 ≠ k)

def grun {K V : Type} [DecidableEq K] (max : Nat) : List (Nat × GOp K V) → List (GEntry K V) → List (GEntry K V)
  | [], l => l
  | (now, op) :: r, l => grun max r (gstep max l now op)

theorem filter_length_lt {α : Type} (l : List α) (p q : α → Bool) (h : ∃ a ∈ l, q a = true ∧ p a = false) :
    (l.filter p).length < l.length := by
  induction l with
  | nil =>
    obtain ⟨a, ha, _⟩ := h
    cases ha
  | cons x t ih =>
    obtain ⟨a, ha, hq, hp⟩ := h
    rcases List.mem_cons.mp ha with rfl | ht
    · simp only [List.filter_cons, hp, Bool.false_eq_true, ite_false, List.length_cons]
      have := List.length_filter_le p t
      omega
    · have := ih ⟨a, ht, hq, hp⟩
      simp only [List.filter_cons, List.length_cons]
      split
      · simp only [List.length_cons]; omega
      · omega

/-- **Main theorem 13 (the guarded area keeps its bound and fails closed).** `set` never lets the
    area grow beyond `max`; it answers `false` exactly for a new key in a full area, and then
    changes nothing. -/
theorem gset_bound {K V : Type} [DecidableEq K] (max : Nat) (l : List (GEntry K V)) (k : K) (v : V) (exp : Option Nat)
    (h : l.length ≤ max) :
    (gset max l k v exp).2.length ≤ max ∧
    ((gset max l k v exp).1 = false ↔ (l.any (fun it => decide (it.1 = k)) = false ∧ max ≤ l.length)) ∧
    ((gset max l k v exp).1 = false → (gset max l k v exp).2 = l) := by
  unfold gset
  by_cases hany : l.any (fun it => decide (it.1 = k)) = true
  · rw [ite_eq_left hany]
    refine ⟨?_, ?_, ?_⟩
    · obtain ⟨a, ha, hak⟩ := List.any_eq_true.mp hany
      have := filter_length_lt l (fun it => decide (it.1 ≠ k)) (fun it => decide (it.1 = k))
        ⟨a, ha, hak, by simpa using hak⟩
      simp only [List.length_cons]
      omega
    · simp [hany]
    · intro hf; cases hf
  · rw [ite_eq_right hany]
    have hany' : l.any (fun it => decide (it.1 = k)) = false := by
      cases hb : l.any (fun it => decide (it.1 = k)) with
      | true => exact absurd hb hany
      | false => rfl
    by_cases hfull : max ≤ l.length
    · rw [ite_eq_left hfull]
      exact ⟨h, by simp [hany', hfull], fun _ => rfl⟩
    · rw [ite_eq_right hfull]
      refine ⟨?_, ?_, ?_⟩
      · simp only [List.length_cons]; omega
      · simp [hfull]
      · intro hf; cases hf

theorem gfind_filter {K V : Type} [DecidableEq K] (l : List (GEntry K V)) (k : K) (it : GEntry K V) (p : GEntry K V → Bool)
    (hf : gfind l k = some it) (hp : p it = true) : gfind (l.filter p) k = some it := by
  unfold gfind at hf ⊢
  induction l with
  | nil => cases hf
  | cons x t ih =>
    simp only [List.find?_cons] at hf
    by_cases hx : x.1 = k
    · simp only [hx, decide_true] at hf
      cases hf
      simp [hp, hx]
    · simp only [hx, decide_false] at hf
      simp only [List.filter_cons]
      split
      · simp only [List.find?_cons, hx, decide_false]
        exact ih hf
      · exact ih hf

theorem gfind_key {K V : Type} [DecidableEq K] (l : List (GEntry K V)) (k : K) (it : GEntry K V)
    (hf : gfind l k = some it) : it.1 = k := by
  have := List.find?_some hf
  simpa using this

theorem gset_keeps {K V : Type} [DecidableEq K] (max : Nat) (l : List (GEntry K V)) (k k' : K) (v : V) (exp : Option Nat)
    (it : GEntry K V) (hne : k' ≠ k) (hf : gfind l k = some it) : gfind (gset max l k' v exp).2 k = some it := by
  have hk := gfind_key l k it hf
  unfold gset
  split
  · show gfind ((k', v, exp) :: l.filter (fun it => decide (it.1 ≠ k'))) k = some it
    have := gfind_filter l k it (fun it => decide (it.1 ≠ k')) hf (by simp [hk, Ne.symm hne])
    unfold gfind at this ⊢
    simp only [List.find?_cons, hne, decide_false]
    exact this
  · split
    · exact hf
    · show gfind ((k', v, exp) :: l) k = some it
      unfold gfind at hf ⊢
      simp only [List.find?_cons, hne, decide_false]
      exact hf

/-- **Main theorem 14 (no eviction).** Whatever another caller does with another key (`set`, `add`,
    `delete`, each with the expiry clean-up that goes with it), a live entry stays exactly as it
    is. Flooding the cache with new keys cannot remove somebody else's lock or counter. -/
theorem gstep_keeps {K V : Type} [DecidableEq K] (max now : Nat) (l : List (GEntry K V)) (op : GOp K V) (k : K)
    (it : GEntry K V) (hne : op.key ≠ k) (hf : gfind l k = some it) (hl : glive now it = true) :
    gfind (gstep max l now op) k = some it := by
  have hk := gfind_key l k it hf
  have hp := gfind_filter l k it (glive now) hf hl
  cases op with
  | set k' v e => exact gset_keeps max _ k k' v e it hne hp
  | add k' v e =>
    simp only [gstep, gadd]
    split
    · exact hp
    · exact gset_keeps max _ k k' v e it hne hp
  | del k' =>
    exact gfind_filter l k it _ hf (by simp only [GOp.key] at hne; simp [hk, Ne.symm hne])

theorem grun_keeps {K V : Type} [DecidableEq K] (max : Nat) (ops : List (Nat × GOp K V)) (l : List (GEntry K V)) (k : K)
    (it : GEntry K V) (hf : gfind l k = some it)
    (hops : ∀ o ∈ ops, o.2.key ≠ k ∧ glive o.1 it = true) : gfind (grun max ops l) k = some it := by
  induction ops generalizing l with
  | nil => exact hf
  | cons o r ih =>
    obtain ⟨now, op⟩ := o
    have h1 := hops (now, op) (List.mem_cons_self ..)
    exact ih _ (gstep_keeps max now l op k it h1.1 hf h1.2) (fun o ho => hops o (List.mem_cons_of_mem _ ho))

theorem gadd_live {K V : Type} [DecidableEq K] (max now : Nat) (l : List (GEntry K V)) (k : K) (v : V)
    (e : Option Nat) (h : gliveKey now (gpurge now l) k = true) : (gadd max now l k v e).1 = false := by
  unfold gadd
  rw [ite_eq_left h]

/-- **Main theorem 15 (a replay lock holds until it expires).** After a successful `add` of a key
    with expiry `t`, every later `add` of the same key before `t` answers `false`, no matter how
    many other keys were set, added or deleted in between (and no matter how full the area is). -/
theorem replay_lock {K V : Type} [DecidableEq K] (max now t : Nat) (l : List (GEntry K V)) (k : K) (v v' : V)
    (e' : Option Nat) (ops : List (Nat × GOp K V)) (now' : Nat)
    (hadd : (gadd max now l k v (some t)).1 = true)
    (hops : ∀ o ∈ ops, o.2.key ≠ k ∧ o.1 < t) (hnow : now' < t) :
    (gadd max now' (grun max ops (gadd max now l k v (some t)).2) k v' e').1 = false := by
  have hfind : gfind (gadd max now l k v (some t)).2 k = some (k, v, some t) := by
    unfold gadd at hadd ⊢
    split at hadd
    · cases hadd
    · rename_i hnl
      rw [ite_eq_right hnl]
      unfold gset at hadd ⊢
      split
      · simp [gfind]
      · rename_i hany
        rw [ite_eq_right hany] at hadd
        split
        · rename_i hfull
          rw [ite_eq_left hfull] at hadd
          cases hadd
        · simp [gfind]
  have hlive : ∀ n, n < t → glive n ((k, v, some t) : GEntry K V) = true := by
    intro n hn
    simp [glive, hn]
  have hkeep := grun_keeps max ops _ k _ hfind (fun o ho => ⟨(hops o ho).1, hlive _ (hops o ho).2⟩)
  have hpurged := gfind_filter _ k _ (glive now') hkeep (hlive now' hnow)
  apply gadd_live
  unfold gliveKey gpurge
  rw [hpurged]
  exact hlive now' hnow

/-- `LocalInner::set` on the list of keys (oldest first): when full and the key is new, drop the
    oldest `len / cull_frequency` (`cull_frequency == 0`: everything), then (re)insert at the end. -/
def lruSet {K : Type} [DecidableEq K] (max cf : Nat) (l : List K) (k : K) : List K :=
  (if max ≤ l.length ∧ k ∉ l then (if cf = 0 then [] else l.drop (l.length / cf)) else l).filter
    (fun x => decide (x ≠ k)) ++ [k]

/-- **Main theorem 16 (LRU area bounded).** With `1 ≤ cull_frequency ≤ max_entries` (the defaults
    are 3 and 300) the LRU area never holds more than `max_entries` keys. -/
theorem lruSet_bound {K : Type} [DecidableEq K] (max cf : Nat) (l : List K) (k : K) (hcf : 1 ≤ cf) (hle : cf ≤ max)
    (h : l.length ≤ max) : (lruSet max cf l k).length ≤ max := by
  unfold lruSet
  rw [List.length_append, List.length_singleton]
  by_cases hc : max ≤ l.length ∧ k ∉ l
  · rw [ite_eq_left hc, ite_eq_right (by omega)]
    have h1 := List.length_filter_le (fun x => decide (x ≠ k)) (l.drop (l.length / cf))
    have h2 : (l.drop (l.length / cf)).length = l.length - l.length / cf := List.length_drop ..
    have h3 : 0 < l.length / cf := Nat.div_pos (by omega) (by omega)
    omega
  · rw [ite_eq_right hc]
    by_cases hfull : max ≤ l.length
    · have hmem : k ∈ l := Classical.byContradiction fun hn => hc ⟨hfull, hn⟩
      have := filter_length_lt l (fun x => decide (x ≠ k)) (fun x => decide (x = k)) ⟨k, hmem, by simp, by simp⟩
      omega
    · have := List.length_filter_le (fun x => decide (x ≠ k)) l
      omega

/-- The side condition is needed: with `cull_frequency > max_entries` nothing is culled and the
    area grows (Django's `LocMemCache` behaves the same). -/
theorem lruSet_bound_sharp : (lruSet 2 3 [1, 2] 3).length = 3 := by decide

/-! ## 6. Ordering (`?ordering=`) -/

/-- `parse_ordering`: terms whose field is not in the allow list are dropped. -/
def parseOrdering {F : Type} [DecidableEq F] (valid : List F) (terms : List (Bool × F)) : List (Bool × F) :=
  terms.filter fun t => decide (t.2 ∈ valid)

/-- `apply_order_terms`: a field that was already used is skipped. -/
def applyTerms {F : Type} [DecidableEq F] : List (Bool × F) → List F → List (Bool × F)
  | [], _ => []
  | t :: r, seen => if t.2 ∈ seen then applyTerms r seen else t :: applyTerms r (t.2 :: seen)

theorem applyTerms_spec {F : Type} [DecidableEq F] (ts : List (Bool × F)) (seen : List F) :
    (∀ t ∈ applyTerms ts seen, t ∈ ts ∧ t.2 ∉ seen) ∧ ((applyTerms ts seen).map (·.2)).Nodup := by
  induction ts generalizing seen with
  | nil => simp [applyTerms]
  | cons x r ih =>
    simp only [applyTerms]
    split
    · obtain ⟨h1, h2⟩ := ih seen
      exact ⟨fun t ht => ⟨List.mem_cons_of_mem _ (h1 t ht).1, (h1 t ht).2⟩, h2⟩
    · rename_i hx
      obtain ⟨h1, h2⟩ := ih (x.2 :: seen)
      refine ⟨?_, ?_⟩
      · intro t ht
        rcases List.mem_cons.mp ht with rfl | ht'
        · exact ⟨List.mem_cons_self .., hx⟩
        · exact ⟨List.mem_cons_of_mem _ (h1 t ht').1, fun hs => (h1 t ht').2 (List.mem_cons_of_mem _ hs)⟩
      · rw [List.map_cons, List.nodup_cons]
        refine ⟨?_, h2⟩
        intro hmem
        obtain ⟨t, ht, hteq⟩ := List.mem_map.mp hmem
        exact (h1 t ht).2 (hteq ▸ List.mem_cons_self ..)

/-- **Main theorem 17 (only allow-listed columns reach `ORDER BY`, each once).** -/
theorem ordering_allow_listed {F : Type} [DecidableEq F] (valid : List F) (terms : List (Bool × F)) :
    (∀ t ∈ applyTerms (parseOrdering valid terms) [], t.2 ∈ valid ∧ t ∈ terms) ∧
    ((applyTerms (parseOrdering valid terms) []).map (·.2)).Nodup := by
  obtain ⟨h1, h2⟩ := applyTerms_spec (parseOrdering valid terms) []
  refine ⟨?_, h2⟩
  intro t ht
  have := (h1 t ht).1
  unfold parseOrdering at this
  rw [List.mem_filter] at this
  exact ⟨by simpa using this.2, this.1⟩

namespace Finding

def c3Env : Env Bool Nat :=
  ⟨fun n => if n = false then some 1 else none, fun n => if n = true then some 2 else none⟩

/-- **Finding C3.** Names in search order: `true` = `PAPERRUST_X`, `false` = `PAPERLESS_X`. The
    process environment sets `PAPERLESS_X = 1`, the configuration file `PAPERRUST_X = 2`. Before
    the fix `Env::get` returned the file's 2; now it returns the process value 1. -/
theorem c3_file_beat_process : c3Env.getOld [true, false] = some 2 ∧ c3Env.get [true, false] = some 1 := by
  decide

/-- **Finding C4.** `var` before the fix did not see the configuration file at all, while
    `Env::from_process().get` did. -/
theorem c4_var_ignored_file :
    varOld (fun _ : Unit => (none : Option Nat)) (fun _ => none) [()] = none ∧
    (Env.mk (fun _ : Unit => (none : Option Nat)) (fun _ => some 5)).get [()] = some 5 ∧
    varFrom (fun _ : Unit => (none : Option Nat)) (fun _ => none) (fun _ => some 5) [()] = some 5 := by
  decide

end Finding

end PaperRustProof.Core

#print axioms PaperRustProof.Core.pageSize_bounds
#print axioms PaperRustProof.Core.resolve_in_bounds
#print axioms PaperRustProof.Core.hasNext_iff
#print axioms PaperRustProof.Core.hasPrevious_iff
#print axioms PaperRustProof.Core.every_row_reachable
#print axioms PaperRustProof.Core.resolve_no_overflow
#print axioms PaperRustProof.Core.offsetHint_exact
#print axioms PaperRustProof.Core.fetchPage_spec
#print axioms PaperRustProof.Core.parseFixed_correct
#print axioms PaperRustProof.Core.get_process_wins
#print axioms PaperRustProof.Core.overlay_precedence
#print axioms PaperRustProof.Core.overlay_frame
#print axioms PaperRustProof.Core.var_agrees
#print axioms PaperRustProof.Core.planAliases_consistent
#print axioms PaperRustProof.Core.safeJoin_contained
#print axioms PaperRustProof.Core.gset_bound
#print axioms PaperRustProof.Core.gstep_keeps
#print axioms PaperRustProof.Core.replay_lock
#print axioms PaperRustProof.Core.lruSet_bound
#print axioms PaperRustProof.Core.lruSet_bound_sharp
#print axioms PaperRustProof.Core.ordering_allow_listed
#print axioms PaperRustProof.Core.Finding.c1_exponent_wraps
#print axioms PaperRustProof.Core.Finding.c1_fixed
#print axioms PaperRustProof.Core.Finding.c2_leading_zeros
#print axioms PaperRustProof.Core.Finding.c2_fixed
#print axioms PaperRustProof.Core.Finding.c3_file_beat_process
#print axioms PaperRustProof.Core.Finding.c4_var_ignored_file
