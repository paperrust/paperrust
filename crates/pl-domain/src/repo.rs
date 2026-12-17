//! Core interfaces. `pl-api-v2` only calls these traits; the implementation lives in `pl-store`
//! (Django tables + `paperrust_sync_object`) or – for the change feed – in `pl-sync`.
//! All methods check permissions themselves (no parameter widens visibility).

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::error::DomainResult;
use crate::model::*;
use crate::query::DocQuery;

/// Boxed future (dyn-capable traits).
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = DomainResult<T>> + Send + 'a>>;

/// The requesting user. `ext` carries the sign-in context of the implementation (currently
/// `Arc<pl_authz::AuthContext>`) so that the core decides permissions itself; the API sees
/// none of it.
#[derive(Clone)]
pub struct Principal {
    pub user_id: i64,
    pub username: String,
    pub is_superuser: bool,
    pub ext: Arc<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for Principal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Principal").field("user_id", &self.user_id).field("username", &self.username).finish()
    }
}

/// Repository of the v2 objects.
pub trait Repo: Send + Sync {
    /// `GET /me`.
    fn me<'a>(&'a self, p: &'a Principal) -> BoxFut<'a, Me>;

    /// List of a non-document kind (cursor pagination, sorted by name).
    fn list<'a>(&'a self, p: &'a Principal, kind: Kind, req: &'a ListRequest) -> BoxFut<'a, Page<Object>>;

    /// One object (also documents, then without `include`).
    fn get<'a>(&'a self, p: &'a Principal, kind: Kind, uuid: Uuid, sharing: bool) -> BoxFut<'a, Object>;

    /// Several objects of a kind (≤ 500). Returns: (found, missing-or-invisible).
    fn batch<'a>(&'a self, p: &'a Principal, kind: Kind, uuids: &'a [Uuid], include: DocInclude) -> BoxFut<'a, (Vec<Object>, Vec<Uuid>)>;

    /// Visible objects by `legacy_id` (for the feed: visibility + embedding).
    fn by_legacy_ids<'a>(&'a self, p: &'a Principal, kind: Kind, ids: &'a [i64], embed: bool) -> BoxFut<'a, Vec<(i64, Option<Object>)>>;

    /// Document list via the query AST.
    fn query_documents<'a>(&'a self, p: &'a Principal, q: &'a DocQuery) -> BoxFut<'a, Page<Document>>;

    fn get_document<'a>(&'a self, p: &'a Principal, uuid: Uuid, include: DocInclude) -> BoxFut<'a, Document>;

    fn notes<'a>(&'a self, p: &'a Principal, doc: Uuid) -> BoxFut<'a, Vec<Note>>;
    /// `format`: `plain` or `markdown` (validated by the v1 route, paperless-ngx 3.5 `NoteCreateSerializer`).
    fn add_note<'a>(&'a self, p: &'a Principal, doc: Uuid, text: &'a str, format: &'a str) -> BoxFut<'a, Vec<Note>>;
    fn delete_note<'a>(&'a self, p: &'a Principal, doc: Uuid, note: i64) -> BoxFut<'a, Vec<Note>>;

    /// Create tags, correspondents, document types.
    fn create<'a>(&'a self, p: &'a Principal, kind: Kind, w: &'a ObjectWrite) -> BoxFut<'a, Object>;
    /// Change with optimistic locking (`if_match` = expected `rev`).
    fn update<'a>(&'a self, p: &'a Principal, kind: Kind, uuid: Uuid, if_match: Option<i64>, w: &'a ObjectWrite) -> BoxFut<'a, Object>;
    fn delete<'a>(&'a self, p: &'a Principal, kind: Kind, uuid: Uuid, if_match: Option<i64>) -> BoxFut<'a, ()>;

    fn patch_document<'a>(&'a self, p: &'a Principal, uuid: Uuid, if_match: Option<i64>, patch: &'a DocumentPatch) -> BoxFut<'a, Document>;

    /// File of a document (permissions like v1 `download`).
    fn file<'a>(&'a self, p: &'a Principal, uuid: Uuid, variant: FileVariant) -> BoxFut<'a, FileRef>;

    /// All visible `(uuid, rev)` of a kind (docs/SYNC.md §3.3 `sync/ids`).
    fn ids<'a>(&'a self, p: &'a Principal, kind: Kind) -> BoxFut<'a, Vec<(Uuid, i64)>>;

    /// One page of [`Repo::ids`] in `uuid` order (byte order, the order of PostgreSQL's `uuid`
    /// type and of [`Uuid`]'s `Ord`): the entries with `uuid > after`, at most `limit`. Lets a
    /// caller stream the listing without holding all rows at once (audit PR-013).
    ///
    /// The default builds on [`Repo::ids`] and therefore still loads everything per call; an
    /// implementation overrides it with a keyset query (`WHERE uuid > $after ORDER BY uuid LIMIT $n`).
    fn ids_page<'a>(&'a self, p: &'a Principal, kind: Kind, after: Option<Uuid>, limit: usize) -> BoxFut<'a, Vec<(Uuid, i64)>> {
        Box::pin(async move {
            let mut all = self.ids(p, kind).await?;
            all.sort_unstable_by_key(|(u, _)| *u);
            Ok(all.into_iter().filter(|(u, _)| after.is_none_or(|a| *u > a)).take(limit).collect())
        })
    }

    /// Resolve selection (docs/SYNC.md §3.5). Saved views whose rules cannot be evaluated are
    /// skipped and reported in [`Resolution::skipped_saved_views`]; when the selection consists only
    /// of such views the implementation returns `NotImplemented` (501) instead.
    fn resolve<'a>(&'a self, p: &'a Principal, sel: &'a Selection) -> BoxFut<'a, Resolution>;

    fn ui_settings<'a>(&'a self, p: &'a Principal) -> BoxFut<'a, Value>;
    fn set_ui_settings<'a>(&'a self, p: &'a Principal, settings: &'a Value) -> BoxFut<'a, Value>;
}

// ------------------------------------------------------------------------------ Feed

/// Header data of the change feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeedMeta {
    pub server_uuid: String,
    pub perm_epoch: i64,
    pub min_cursor: i64,
    /// highest assigned `seq` (for `as_of_seq`).
    pub last_seq: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedOp {
    Upsert,
    Delete,
}

/// An entry of the feed **before** the permission filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedEntry {
    pub seq: i64,
    pub kind: Kind,
    pub local_id: i64,
    pub uuid: Uuid,
    pub op: FeedOp,
    pub rev: i64,
    /// `seq` of the last permission change (docs/SYNC.md §2a no. 1).
    pub perm_seq: Option<i64>,
}

impl FeedEntry {
    /// Invisible and permission change after the cursor → report to the client as `delete`.
    pub fn perm_changed_after(&self, cursor: i64) -> bool {
        self.perm_seq.is_some_and(|p| p > cursor)
    }
}

/// One page of the feed (unfiltered).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedPage {
    pub entries: Vec<FeedEntry>,
    /// last **read** `seq`
    pub next_seq: i64,
    pub has_more: bool,
    pub meta: FeedMeta,
}

/// Change feed (implemented by `pl-sync`, P2). `pl-api-v2` filters by visibility.
pub trait ChangeFeed: Send + Sync {
    fn meta(&self) -> BoxFut<'_, FeedMeta>;
    /// Entries with `seq > after` (`None` = full state), at most `limit`.
    /// `DomainError::CursorExpired` if `after < min_cursor`, unless `floor` (the `min_cursor` a
    /// bootstrap continuation cursor was issued with, [`FeedCursor::floor`]) is still current, i.e.
    /// `min_cursor <= floor <= upper` (Lean finding Sync S-2, docs/contract/pl-sync.md).
    fn changes<'a>(&'a self, after: Option<i64>, floor: Option<i64>, limit: i64, kinds: Option<&'a [Kind]>) -> BoxFut<'a, FeedPage>;
    /// Long poll: waits at most `timeout` for entries `> after`.
    fn wait(&self, after: i64, timeout: Duration) -> BoxFut<'_, bool>;
}

/// Cursor format of the feed (`c1.<seq>`, docs/SYNC.md §3.2).
pub fn format_feed_cursor(seq: i64) -> String {
    format!("c1.{seq}")
}

pub fn parse_feed_cursor(s: &str) -> Option<i64> {
    s.strip_prefix("c1.").and_then(|n| n.parse::<i64>().ok()).filter(|n| *n >= 0)
}

/// A feed cursor with the instance it was issued by (audit PR-007).
///
/// `c1.<seq>` (old format) carries no instance: [`FeedCursor::instance`] is `None` and the cursor is
/// accepted on any server, as before an upgrade. `c2.<tag>.<seq>` carries [`feed_instance_tag`] of
/// the issuing server; presented to another instance it must be answered like an expired cursor
/// (`DomainError::CursorExpired`, HTTP 410 → full resync), see [`FeedCursor::issued_by`].
///
/// `c3.<tag>.<seq>.<floor>` is a bootstrap continuation cursor (Lean finding Sync S-2): a page of a
/// request without cursor (or of its continuation) can end below `min_cursor`, because the log keeps
/// one entry per object and live entries older than the last removed tombstone stay below it. Such
/// a cursor carries the `min_cursor` of the page that issued it as `floor`; the server accepts it as
/// long as `min_cursor` has not risen above `floor` (no tombstone above the floor was removed since).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedCursor {
    pub seq: i64,
    /// [`feed_instance_tag`] of the issuing server; `None` for the old `c1.` format.
    pub instance: Option<String>,
    /// `min_cursor` at issue for a bootstrap continuation cursor (`c3.`); `None` otherwise.
    pub floor: Option<i64>,
}

impl FeedCursor {
    /// `true` if the cursor may be used on the server with this `server_uuid`: same instance, or
    /// an old cursor without instance.
    pub fn issued_by(&self, server_uuid: &str) -> bool {
        self.instance.as_deref().is_none_or(|t| t == feed_instance_tag(server_uuid))
    }
}

/// Short tag of a server identity inside a cursor: the first 12 letters and digits of
/// `server_uuid`, lower case (48 bit of a random UUID; not a secret, `server_uuid` is public).
pub fn feed_instance_tag(server_uuid: &str) -> String {
    server_uuid.chars().filter(char::is_ascii_alphanumeric).take(12).map(|c| c.to_ascii_lowercase()).collect()
}

/// Cursor bound to the issuing instance: `c2.<tag>.<seq>`. Without a usable `server_uuid` the old
/// format `c1.<seq>` is produced.
pub fn format_feed_cursor_for(server_uuid: &str, seq: i64) -> String {
    let tag = feed_instance_tag(server_uuid);
    if tag.is_empty() { format_feed_cursor(seq) } else { format!("c2.{tag}.{seq}") }
}

/// The `next_cursor` of a feed page: `c3.<tag>.<seq>.<floor>` when `seq` lies below the page's
/// `min_cursor` (only possible on a bootstrap page that announces more, Lean finding Sync S-2),
/// otherwise [`format_feed_cursor_for`]. `min_cursor` must come from the same snapshot as `seq`.
pub fn format_feed_page_cursor(server_uuid: &str, seq: i64, min_cursor: i64) -> String {
    if seq < min_cursor {
        format!("c3.{}.{seq}.{min_cursor}", feed_instance_tag(server_uuid))
    } else {
        format_feed_cursor_for(server_uuid, seq)
    }
}

fn valid_tag(tag: &str) -> bool {
    tag.len() <= 12 && tag.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn parse_seq(s: &str) -> Option<i64> {
    s.parse::<i64>().ok().filter(|n| *n >= 0)
}

/// Parses all cursor formats (`c1.<seq>`, `c2.<tag>.<seq>`, `c3.<tag>.<seq>.<floor>`); `None` =
/// invalid. In `c3.` the tag may be empty (server without usable `server_uuid`: no instance).
pub fn parse_feed_cursor_any(s: &str) -> Option<FeedCursor> {
    if let Some(seq) = parse_feed_cursor(s) {
        return Some(FeedCursor { seq, instance: None, floor: None });
    }
    if let Some(rest) = s.strip_prefix("c3.") {
        let mut it = rest.split('.');
        let (tag, seq, floor) = (it.next()?, parse_seq(it.next()?)?, parse_seq(it.next()?)?);
        if it.next().is_some() || !valid_tag(tag) {
            return None;
        }
        let instance = (!tag.is_empty()).then(|| tag.to_string());
        return Some(FeedCursor { seq, instance, floor: Some(floor) });
    }
    let (tag, seq) = s.strip_prefix("c2.")?.split_once('.')?;
    if tag.is_empty() || !valid_tag(tag) {
        return None;
    }
    let seq = parse_seq(seq)?;
    Some(FeedCursor { seq, instance: Some(tag.to_string()), floor: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_cursor() {
        assert_eq!(format_feed_cursor(1043), "c1.1043");
        assert_eq!(parse_feed_cursor("c1.1043"), Some(1043));
        assert_eq!(parse_feed_cursor("c1.-1"), None);
        assert_eq!(parse_feed_cursor("1043"), None);
    }

    /// PR-007: a cursor of another instance is recognisable; local and old cursors stay valid.
    #[test]
    fn feed_cursor_bound_to_instance() {
        let a = "3f2b8c1e-9d4a-4c55-8a10-000000000001";
        let b = "77aa01bc-1111-4222-9333-000000000002";
        let c = format_feed_cursor_for(a, 1043);
        assert_eq!(c, "c2.3f2b8c1e9d4a.1043");
        let parsed = parse_feed_cursor_any(&c).unwrap();
        assert_eq!(parsed.seq, 1043);
        assert!(parsed.issued_by(a));
        assert!(!parsed.issued_by(b));
        // upgrade: cursors issued before the change carry no instance and keep working everywhere
        let old = parse_feed_cursor_any("c1.7").unwrap();
        assert_eq!(old, FeedCursor { seq: 7, instance: None, floor: None });
        assert!(old.issued_by(a) && old.issued_by(b));
        // the old parser does not accept the new format (callers must switch to `_any`)
        assert_eq!(parse_feed_cursor(&c), None);
        for bad in ["c2..5", "c2.abc", "c2.abc.-1", "c2.ABC.5", "c2.abc.x", "c3.abc.5", "c2.aaaaaaaaaaaaa.5"] {
            assert_eq!(parse_feed_cursor_any(bad), None, "{bad}");
        }
        assert_eq!(format_feed_cursor_for("", 5), "c1.5");
    }

    /// Lean finding Sync S-2: a page cursor below `min_cursor` carries the floor (`c3.`); at or
    /// above `min_cursor` the plain `c2.` cursor is issued as before.
    #[test]
    fn feed_page_cursor_carries_floor_below_min_cursor() {
        let a = "3f2b8c1e-9d4a-4c55-8a10-000000000001";
        assert_eq!(format_feed_page_cursor(a, 1000, 4711), "c3.3f2b8c1e9d4a.1000.4711");
        assert_eq!(format_feed_page_cursor(a, 4711, 4711), "c2.3f2b8c1e9d4a.4711");
        assert_eq!(format_feed_page_cursor(a, 5000, 4711), "c2.3f2b8c1e9d4a.5000");
        let c = parse_feed_cursor_any("c3.3f2b8c1e9d4a.1000.4711").unwrap();
        assert_eq!(c, FeedCursor { seq: 1000, instance: Some("3f2b8c1e9d4a".into()), floor: Some(4711) });
        assert!(c.issued_by(a));
        assert!(!c.issued_by("77aa01bc-1111-4222-9333-000000000002"));
        // server without usable server_uuid: no instance, still a floor
        assert_eq!(format_feed_page_cursor("", 3, 9), "c3..3.9");
        assert_eq!(parse_feed_cursor_any("c3..3.9"), Some(FeedCursor { seq: 3, instance: None, floor: Some(9) }));
        for bad in ["c3.abc.5", "c3.abc.5.", "c3.abc.5.-1", "c3.abc.-5.9", "c3.ABC.5.9", "c3.abc.5.9.1", "c3.aaaaaaaaaaaaa.5.9"] {
            assert_eq!(parse_feed_cursor_any(bad), None, "{bad}");
        }
        // old cursors keep their meaning: no floor
        assert_eq!(parse_feed_cursor_any("c2.abc.5").unwrap().floor, None);
        assert_eq!(parse_feed_cursor_any("c1.5").unwrap().floor, None);
    }

    #[test]
    fn folder_scope_wraps_once() {
        use crate::filter::FolderCond;
        let s = FolderCond::In(vec![1]).scoped(7, vec![7, -3]);
        assert_eq!(s, FolderCond::Scoped { cond: Box::new(FolderCond::In(vec![1])), user_id: 7, subjects: vec![7, -3] });
        assert_eq!(s.clone().scoped(8, vec![8]), s);
    }
}
