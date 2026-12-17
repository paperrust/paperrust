--------------------------- MODULE TagGetOrCreate ---------------------------
(***************************************************************************)
(* Concurrent db::get_or_create_tag_for calls (barcode tags, sub-          *)
(* directories as tags) for names that differ only in case.                *)
(*                                                                         *)
(* Code: crates/pl-consumer/src/db.rs                                      *)
(*   get_or_create_tag_for    BEGIN; SELECT pg_advisory_xact_lock(          *)
(*   (get_or_create_tag =     hashtextextended('paperrust:tag:'||upper($1)));*)
(*    scope Everyone)         get_or_create_tag_locked; COMMIT              *)
(*   get_or_create_tag_locked tag_lookup_query(name, scope): SELECT id ...  *)
(*                            WHERE upper(name)=upper($1) [AND owner in     *)
(*                            scope] ORDER BY [owner rank,] id LIMIT 1;     *)
(*                            else INSERT (no owner) ... RETURNING id       *)
(*   TagScope (PR-279)        Everyone: any tag, one without owner first;   *)
(*                            Unowned: only tags without owner;             *)
(*                            Owner(o): o's own tag first, then one without *)
(*                            owner; never another user's tag.              *)
(* Callers: consumer.rs Consumer::barcode (tag barcodes; scope Owner(o) for *)
(*          a document with owner, else Unowned with the setting            *)
(*          consumer_unowned_public_only, else Everyone),                   *)
(*          watcher.rs tags_from_path (CONSUMER_SUBDIRS_AS_TAGS; Unowned    *)
(*          with the setting, else Everyone) - each on its own pool         *)
(*          connection, i.e. a top-level transaction (no savepoint).       *)
(*                                                                         *)
(* Schema (upstream documents/models.py MatchingModel.Meta): UNIQUE(name,  *)
(* owner) and UNIQUE(name) WHERE owner IS NULL - case-SENSITIVE. New tags  *)
(* here have owner NULL, so the exact same name clashes (23505), a name    *)
(* differing in case does not.                                             *)
(*                                                                         *)
(* A name is modelled as <<word, spelling>>: upper(name) = word, and two   *)
(* names are equal (case-sensitive) iff both parts are equal.              *)
(*                                                                         *)
(* Owners and scopes are strings: owner "none" = owner_id NULL; a scope is *)
(* "everyone", "unowned" or a user name (= TagScope::Owner of that user).  *)
(* Tags existing at the start (created in the UI): at most one per owner   *)
(* in PreOwners, any name; they are older (smaller id) than new tags.      *)
(***************************************************************************)
EXTENDS Integers, FiniteSets

CONSTANTS
    N,               \* concurrent callers
    Words,           \* upper(name) values
    Spellings,       \* case variants of a word, e.g. {"lower", "UPPER"}
    UseTagLock,      \* the advisory lock on upper(name)   (code: TRUE)
    RepeatableRead,  \* broken variant: REPEATABLE READ    (code: FALSE)
    Scopes,          \* TagScope values a caller may use: "everyone", "unowned", user names
    PreOwners,       \* owners ("none" or user names) that may have a tag at the start
    UseScope         \* tag_lookup_query's owner filter and owner order (code: TRUE);
                     \* FALSE = lookup before PR-279 (any tag, ORDER BY id)

Callers == 1..N
Names   == Words \X Spellings
Up(n)   == n[1]
None    == [none |-> TRUE]
NoSnap  == [taken |-> FALSE, rows |-> {}]
NoOne   == 0
NoOwner == "none"
Running == 0                \* result while the call has not returned
RawErr  == -1               \* result = the call failed with 23505

VARIABLES pc, name, scope, result, committed, pending, locks, snap
vars == <<pc, name, scope, result, committed, pending, locks, snap>>

\* A documents_tag row: id = the caller that inserted it (ids are unique); tags existing at the
\* start have ids below -10 (older than every new tag, distinct from Running/RawErr).
TagRow(id, n, o) == [id |-> id, name |-> n, owner |-> o]
PreIds == {-(10 + i) : i \in 1..Cardinality(PreOwners)}
PreIdOf == CHOOSE f \in [PreOwners -> PreIds] : \A x, y \in PreOwners : x # y => f[x] # f[y]
PreRows == {TagRow(PreIdOf[o], n, o) : o \in PreOwners, n \in Names}

\* tag_lookup_query: which rows the scope allows, and the ORDER BY before `id`
InScope(c, r) == ~UseScope \/ scope[c] = "everyone" \/ r.owner = NoOwner \/ r.owner = scope[c]
Rank(c, r) == IF ~UseScope \/ scope[c] = "unowned" THEN 0
              ELSE IF scope[c] = "everyone" THEN (IF r.owner = NoOwner THEN 0 ELSE 1)   \* owner_id IS NULL DESC
              ELSE (IF r.owner = NoOwner THEN 1 ELSE 0)                                 \* owner_id IS NULL ASC
Pick(c, S) == CHOOSE r \in S : \A r2 \in S : Rank(c, r) < Rank(c, r2) \/ (Rank(c, r) = Rank(c, r2) /\ r.id <= r2.id)

Own(c) == IF pending[c] # None THEN {pending[c]} ELSE {}
VisibleNow(c) == (IF RepeatableRead /\ snap[c].taken THEN snap[c].rows ELSE committed) \cup Own(c)
TakeSnap(c) == snap' = [snap EXCEPT ![c] = IF RepeatableRead /\ ~snap[c].taken
                                            THEN [taken |-> TRUE, rows |-> committed] ELSE snap[c]]
ReleaseLocks(c) == [w \in Words |-> IF locks[w] = c THEN NoOne ELSE locks[w]]
Goto(c, l) == pc' = [pc EXCEPT ![c] = l]

Init ==
    /\ name \in [Callers -> Names]
    /\ scope \in [Callers -> Scopes]
    /\ pc = [c \in Callers |-> "begin"]
    /\ result = [c \in Callers |-> Running]
    /\ committed \in {S \in SUBSET PreRows : \A r1, r2 \in S : r1.owner = r2.owner => r1 = r2}
    /\ pending = [c \in Callers |-> None]
    /\ locks = [w \in Words |-> NoOne]
    /\ snap = [c \in Callers |-> NoSnap]

\* sqlx::Connection::begin - BEGIN.
Begin(c) ==
    /\ pc[c] = "begin"
    /\ Goto(c, IF UseTagLock THEN "lockStmt" ELSE "select")
    /\ UNCHANGED <<name, scope, result, committed, pending, locks, snap>>

\* SELECT pg_advisory_xact_lock(...) starts (RR would take its snapshot here) ...
LockStmt(c) ==
    /\ pc[c] = "lockStmt"
    /\ TakeSnap(c)
    /\ Goto(c, "lockWait")
    /\ UNCHANGED <<name, scope, result, committed, pending, locks>>

\* ... and is granted when no other transaction holds upper(name).
LockWait(c) ==
    /\ pc[c] = "lockWait"
    /\ locks[Up(name[c])] = NoOne
    /\ locks' = [locks EXCEPT ![Up(name[c])] = c]
    /\ Goto(c, "select")
    /\ UNCHANGED <<name, scope, result, committed, pending, snap>>

\* get_or_create_tag_locked: tag_lookup_query = SELECT ... upper(name) = upper($1) [AND owner in scope]
\* ORDER BY [owner rank,] id LIMIT 1. Found -> return it (COMMIT releases the lock).
Select(c) ==
    /\ pc[c] = "select"
    /\ TakeSnap(c)
    /\ LET hits == {r \in VisibleNow(c) : Up(r.name) = Up(name[c]) /\ InScope(c, r)}
       IN IF hits # {}
          THEN /\ result' = [result EXCEPT ![c] = Pick(c, hits).id]
               /\ locks' = ReleaseLocks(c)
               /\ Goto(c, "done")
          ELSE /\ Goto(c, "insert")
               /\ UNCHANGED <<result, locks>>
    /\ UNCHANGED <<name, scope, committed, pending>>

\* INSERT INTO documents_tag ... RETURNING id (no owner_id: the new tag has no owner, for every scope).
\* The partial unique index on name (WHERE owner IS NULL) waits for an uncommitted insert of the same
\* exact name and raises 23505 against a committed tag without owner; a user's tag of that name does
\* not clash.
Insert(c) ==
    /\ pc[c] = "insert"
    /\ ~\E d \in Callers \ {c} : pending[d] # None /\ pending[d].name = name[c]   \* blocks
    /\ IF \E r \in committed : r.name = name[c] /\ r.owner = NoOwner
          THEN /\ result' = [result EXCEPT ![c] = RawErr]   \* Err -> tx dropped
               /\ locks' = ReleaseLocks(c)
               /\ Goto(c, "done")
               /\ UNCHANGED pending
          ELSE /\ pending' = [pending EXCEPT ![c] = TagRow(c, name[c], NoOwner)]
               /\ Goto(c, "commit")
               /\ UNCHANGED <<result, locks>>
    /\ UNCHANGED <<name, scope, committed, snap>>

\* tx.commit()
Commit(c) ==
    /\ pc[c] = "commit"
    /\ committed' = committed \cup {pending[c]}
    /\ pending' = [pending EXCEPT ![c] = None]
    /\ locks' = ReleaseLocks(c)
    /\ result' = [result EXCEPT ![c] = c]
    /\ Goto(c, "done")
    /\ UNCHANGED <<name, scope, snap>>

Finished == (\A c \in Callers : pc[c] = "done") /\ UNCHANGED vars

Next == (\E c \in Callers : Begin(c) \/ LockStmt(c) \/ LockWait(c) \/ Select(c)
                             \/ Insert(c) \/ Commit(c))
        \/ Finished

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
\* P4: at most one tag without owner per case-insensitive name (what `name__iexact` get_or_create
\* promises among the tags every lookup may use). Since PR-279 a user's private tag of the same name
\* may exist next to it - on purpose, see OneTagPerNameStrict.
OneTagPerName == \A r1, r2 \in committed :
    (r1 # r2 /\ r1.owner = NoOwner /\ r2.owner = NoOwner) => Up(r1.name) # Up(r2.name)

\* The promise before PR-279: at most one tag per case-insensitive name at all. Still holds while every
\* caller uses scope "everyone"; with owner scopes it is given up on purpose (config Tag_scope_private_names).
OneTagPerNameStrict == \A r1, r2 \in committed : r1 # r2 => Up(r1.name) # Up(r2.name)

\* P4b: no caller gets a raw unique-constraint error ("Failed to find or create TAG").
NoRawUniqueError == \A c \in Callers : result[c] # RawErr

Got(c) == pc[c] = "done" /\ result[c] \notin {Running, RawErr}
OwnerOf(id) == (CHOOSE r \in committed : r.id = id).owner

\* P4c: callers asking for the same case-insensitive name with the same scope get the same, existing
\* tag id. One exception that is not a race (it happens one after the other too): with scope "everyone"
\* a tag without owner is preferred, so a caller before such a tag exists gets a user's tag and a
\* caller after it gets the one without owner.
SameTagForSameName ==
    \A c, d \in Callers :
        (Got(c) /\ Got(d) /\ Up(name[c]) = Up(name[d]) /\ scope[c] = scope[d])
        => /\ \E r \in committed : r.id = result[c]
           /\ \E r \in committed : r.id = result[d]
           /\ \/ result[c] = result[d]
              \/ /\ scope[c] = "everyone"
                 /\ (OwnerOf(result[c]) = NoOwner) # (OwnerOf(result[d]) = NoOwner)

\* P4d (PR-279): a caller never gets a tag outside its scope - with scope Owner(o) or Unowned never
\* another user's private tag - and always one with the name it asked for.
ResultInScope ==
    \A c \in Callers : Got(c) =>
        \E r \in committed : /\ r.id = result[c] /\ Up(r.name) = Up(name[c])
                              /\ (scope[c] = "everyone" \/ r.owner = NoOwner \/ r.owner = scope[c])

=============================================================================
