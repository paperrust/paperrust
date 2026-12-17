//! Single-object helpers: `get_object`, object permissions, children loading, deletion.
//!
//! upstream: rest_framework 3.18.3 generics.GenericAPIView.get_object,
//!           src/documents/permissions.py@v3.4.2 (PaperlessObjectPermissions),
//!           src/documents/serialisers.py@v3.4.2 (TagSerializer.get_children, OwnedObjectSerializer),
//!           upstream 8aa99a381 (#14612: adjacency-list tags), Django 5.2 deletion.Collector

use std::collections::{HashMap, HashSet};

use axum::http::StatusCode;
use pl_authz::owned::ObjectGrantees;
use pl_authz::perms::ObjRef;
use pl_authz::{AuthUser, User};
use pl_core::sqlbind::SqlxBinder;
use pl_core::{ApiError, RequestContext};
use sea_query::{Alias, Expr, PostgresQueryBuilder, Query};
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};

use crate::audit;
use crate::drf::{self, AuditMeta};
use crate::listing::{self, ALIAS};
use crate::model::{Kind, ObjectRow, Relation};
use crate::perms;
use crate::serialize::{self, ChangeSource, SerCtx};
use crate::tagtree::TagTree;

/// Django's 404 page (URL resolver does not match, e.g. pk with a dot).
const NOT_FOUND_PAGE: &str = "\n<!doctype html>\n<html lang=\"en\">\n<head>\n  <title>Not Found</title>\n</head>\n<body>\n  <h1>Not Found</h1><p>The requested resource was not found on this server.</p>\n</body>\n</html>\n";

/// `(IsAuthenticated, PaperlessObjectPermissions).has_permission`.
pub fn check_model_perm(auth: &AuthUser, kind: Kind) -> Result<&User, ApiError> {
    auth.require_model_perms(kind.model()).map_err(drf::auth)
}

/// Parse the `{pk}` URL segment like the router regex `[^/.]+` + `get_object_or_404`.
pub fn parse_pk(raw: &str) -> Result<Option<i64>, ApiError> {
    if raw.contains('.') || raw.contains('/') || raw.is_empty() {
        return Err(ApiError::django_text(StatusCode::NOT_FOUND, NOT_FOUND_PAGE));
    }
    match crate::text::py_int(raw) {
        None => Err(ApiError::not_found()),
        Some(i) => Ok(i32::try_from(i).ok().map(i64::from)),
    }
}

/// `self.get_object()` (filter_queryset incl. PermittedObjectsFilter on the annotated queryset).
pub async fn get_object(db: &PgPool, kind: Kind, user: &User, pk: Option<i64>, with_last_corr: bool) -> Result<ObjectRow, ApiError> {
    let Some(pk) = pk else { return Err(ApiError::not_found_model(kind.object_name())) };
    let counters = crate::counters::available(db).await;
    let mut q = listing::select_counted(kind, user, true, with_last_corr, Some(&[pk]), counters);
    q.and_where(Expr::col((Alias::new(ALIAS), Alias::new("id"))).eq(pk));
    listing::restrict_visible(&mut q, kind, user, kind.codename("view"));
    let rows = listing::fetch(db, kind, &q, true, with_last_corr).await?;
    rows.into_iter().next().ok_or_else(|| ApiError::not_found_model(kind.object_name()))
}

/// `PaperlessObjectPermissions.has_object_permission`.
pub async fn check_object_perm(db: &PgPool, auth: &AuthUser, kind: Kind, row: &ObjectRow) -> Result<(), ApiError> {
    auth.check_object_perms(db, kind.model(), ObjRef { id: row.id, owner_id: row.owner_id }).await.map_err(drf::auth)
}

/// Children map for retrieve/create/update (`TagSerializer.get_children` without `children_map`):
/// visible tags below `root`, ordered by the request ordering, grouped by parent.
pub async fn children_of(
    db: &PgPool,
    user: &User,
    root: &ObjectRow,
    ctx: &RequestContext,
) -> Result<HashMap<i64, Vec<ObjectRow>>, ApiError> {
    let out: HashMap<i64, Vec<ObjectRow>> = HashMap::new();
    if root.tag.is_none() {
        return Ok(out);
    }
    let tree = TagTree::load_pool(db).await?;
    let mut desc: Vec<i64> = tree.descendants([root.id]).into_iter().collect();
    if desc.is_empty() {
        return Ok(out);
    }
    desc.sort_unstable();
    let counters = crate::counters::available(db).await;
    let mut q = listing::select_counted(Kind::Tag, user, true, false, Some(&desc), counters);
    q.and_where(Expr::col((Alias::new(ALIAS), Alias::new("id"))).is_in(desc));
    q.cond_where(perms::restrict_visible_cond(user, Kind::Tag, "view_tag", ALIAS));
    let terms = listing::ordering_terms(Kind::Tag, drf::param(ctx, "ordering"), false);
    listing::apply_ordering(&mut q, &terms, false)?;
    let rows = listing::fetch(db, Kind::Tag, &q, true, false).await?;
    Ok(reachable_children(root.id, rows))
}

/// Children map of the nodes reachable from `root` through the parent edges of `rows` (so only
/// visible chains appear), children in the order of `rows`. One pass builds the parent index
/// (PR-194: no scan of all rows per node); every node is expanded once, so a cycle in faulty data
/// ends the walk instead of repeating it (PR-188).
fn reachable_children(root: i64, rows: Vec<ObjectRow>) -> HashMap<i64, Vec<ObjectRow>> {
    let mut by_parent: HashMap<i64, Vec<ObjectRow>> = HashMap::new();
    for r in rows {
        if let Some(p) = r.tag.as_ref().and_then(|t| t.tn_parent_id) {
            by_parent.entry(p).or_default().push(r);
        }
    }
    let mut out: HashMap<i64, Vec<ObjectRow>> = HashMap::new();
    let mut seen: HashSet<i64> = HashSet::from([root]);
    let mut frontier = vec![root];
    while let Some(node) = frontier.pop() {
        let Some(kids) = by_parent.remove(&node) else { continue };
        frontier.extend(kids.iter().map(|k| k.id).filter(|id| seen.insert(*id)));
        out.insert(node, kids);
    }
    out
}

/// Serialize one object outside the list action (retrieve/create/update responses).
pub async fn serialize_single(
    db: &PgPool,
    kind: Kind,
    user: &User,
    ctx: &RequestContext,
    row: &ObjectRow,
) -> Result<serde_json::Value, ApiError> {
    let children = if kind == Kind::Tag { Some(children_of(db, user, row, ctx).await?) } else { None };
    let full_perms = drf::full_perms(ctx);
    let grantees: HashMap<i64, ObjectGrantees> = if full_perms {
        let pks = serialize::all_pks(std::slice::from_ref(row), children.as_ref());
        pl_authz::owned::get_permission_grantees(db, kind.model(), &pks).await.map_err(drf::auth)?
    } else {
        HashMap::new()
    };
    let mut can_change = HashSet::new();
    if !full_perms && !(user.is_active && user.is_superuser) {
        // Only rows of other owners need a grant; one query for all of them (PR-194), same
        // decision as guardian's checker (direct or group grant of `change`).
        let foreign: Vec<&ObjectRow> =
            collect_rows(row, children.as_ref()).into_iter().filter(|r| r.owner_id.is_some() && r.owner_id != Some(user.id)).collect();
        if !foreign.is_empty() {
            let pks: Vec<i64> = foreign.iter().map(|r| r.id).collect();
            let batch = pl_authz::owned::get_permission_grantees(db, kind.model(), &pks).await.map_err(drf::auth)?;
            for r in foreign {
                if user.is_active && pl_authz::owned::user_can_change(Some(user), r.owner_id, batch.get(&r.id)) {
                    can_change.insert(r.id);
                }
            }
        }
    }
    let sctx = SerCtx { user, full_perms, change: ChangeSource::PerObject(&can_change), grantees: &grantees, children: children.as_ref() };
    Ok(serialize::serialize(kind, row, &sctx))
}

fn collect_rows<'a>(root: &'a ObjectRow, children: Option<&'a HashMap<i64, Vec<ObjectRow>>>) -> Vec<&'a ObjectRow> {
    let mut out = vec![root];
    let mut seen: HashSet<i64> = HashSet::from([root.id]);
    let mut i = 0;
    while i < out.len() {
        if let Some(k) = children.and_then(|c| c.get(&out[i].id)) {
            out.extend(k.iter().filter(|r| seen.insert(r.id)));
        }
        i += 1;
    }
    out
}

/// Serializes every change of the tag hierarchy (parent edges, tag deletes) for the rest of the
/// transaction: a transaction-scoped advisory lock, re-entrant. Checks made after it (cycle,
/// depth, who may delete which descendant) hold until the commit, because no other PaperRust
/// writer can move a tag in between (PR-187, PR-188). Writers outside this crate that change
/// `tn_parent_id` have to take it too.
pub async fn lock_tag_tree(conn: &mut PgConnection) -> Result<(), ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('paperrust_tag_tree'))").execute(&mut *conn).await?;
    Ok(())
}

/// Load rows (unannotated) inside a transaction, ordered by id.
pub async fn load_rows_tx(tx: &mut Transaction<'_, Postgres>, kind: Kind, user: &User, ids: &[i64]) -> Result<Vec<ObjectRow>, ApiError> {
    let mut q = listing::select(kind, user, false, false, false);
    q.and_where(Expr::col((Alias::new(ALIAS), Alias::new("id"))).is_in(ids.to_vec()));
    q.order_by((Alias::new(ALIAS), Alias::new("id")), sea_query::Order::Asc);
    let (sql, values) = q.build_sqlx(PostgresQueryBuilder);
    let rows = sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).fetch_all(&mut **tx).await?;
    rows.iter().map(|r| listing::decode(kind, r, false, false).map_err(ApiError::from)).collect()
}

/// `_with_tag_descendants` (upstream fix fa83a4c5d / #14687, after v3.4.2): the given tags plus
/// every descendant (through `tn_parent`), i.e. every tag a delete of `ids` removes.
pub async fn tag_ids_with_descendants(db: &PgPool, ids: &[i64]) -> Result<Vec<i64>, ApiError> {
    let mut conn = db.acquire().await?;
    tag_ids_with_descendants_conn(&mut conn, ids).await
}

/// [`tag_ids_with_descendants`] on a connection (inside a transaction: the state the delete sees).
pub async fn tag_ids_with_descendants_conn(conn: &mut PgConnection, ids: &[i64]) -> Result<Vec<i64>, ApiError> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows = sqlx::query(
        "WITH RECURSIVE sub(id) AS (SELECT id FROM documents_tag WHERE id = ANY($1::bigint[]) \
         UNION SELECT t.id FROM documents_tag t JOIN sub ON t.tn_parent_id = sub.id) SELECT id FROM sub ORDER BY id",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.iter().map(|r| r.try_get::<i32, _>(0).map(i64::from)).collect::<Result<_, _>>()?)
}

/// `TagViewSet.perform_destroy` (upstream fix fa83a4c5d / #14687, after v3.4.2): deleting a tag
/// also deletes its descendants, so every one of them must be in
/// `permitted_object_ids(user, Tag, "delete_tag")`; otherwise `PermissionDenied("Insufficient permissions.")`.
pub async fn check_tag_descendants_deletable(db: &PgPool, user: &User, tag_id: i64) -> Result<(), ApiError> {
    let mut conn = db.acquire().await?;
    check_tag_descendants_deletable_conn(&mut conn, user, tag_id).await
}

/// [`check_tag_descendants_deletable`] on a connection. Called again inside the delete transaction
/// after [`lock_tag_tree`], so the checked set is the deleted set (PR-187).
pub async fn check_tag_descendants_deletable_conn(conn: &mut PgConnection, user: &User, tag_id: i64) -> Result<(), ApiError> {
    let ids = tag_ids_with_descendants_conn(conn, &[tag_id]).await?;
    let mut q = Query::select();
    q.expr(Expr::val(1))
        .from_as(Alias::new("documents_tag"), Alias::new(ALIAS))
        .and_where(Expr::col((Alias::new(ALIAS), Alias::new("id"))).is_in(ids))
        .cond_where(sea_query::Cond::all().not().add(perms::permitted_ids_cond(user, Kind::Tag, "delete_tag", ALIAS)))
        .limit(1);
    let (sql, values) = q.build_sqlx(PostgresQueryBuilder);
    if sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).fetch_optional(&mut *conn).await?.is_some() {
        return Err(ApiError::permission_denied_msg(pl_authz::error::INSUFFICIENT_PERMISSIONS));
    }
    Ok(())
}

/// Of the given tags: is one owned by somebody else than `user`? (`BulkEditObjectsView`: a
/// non-superuser may only edit own or unowned objects.)
pub async fn any_tag_owned_by_others(conn: &mut PgConnection, user: &User, ids: &[i64]) -> Result<bool, ApiError> {
    let row = sqlx::query(
        "SELECT EXISTS (SELECT 1 FROM documents_tag WHERE id = ANY($1::bigint[]) AND owner_id IS NOT NULL AND owner_id <> $2::integer)",
    )
    .bind(ids)
    .bind(i32::try_from(user.id).unwrap_or(-1))
    .fetch_one(&mut *conn)
    .await?;
    Ok(row.try_get::<bool, _>(0)?)
}

/// Django `QuerySet.delete()` for `ids` incl. Collector cascade (tags: all descendants) and audit entries.
/// Returns the deleted rows. Storage-path document renames are the caller's business.
/// Tags: takes [`lock_tag_tree`]; a caller that checks permissions on the descendants locks first.
pub async fn delete_objects(
    tx: &mut Transaction<'_, Postgres>,
    meta: &AuditMeta,
    audit_on: bool,
    user: &User,
    kind: Kind,
    ids: &[i64],
) -> Result<Vec<ObjectRow>, ApiError> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let mut all: Vec<i64> = ids.to_vec();
    if kind == Kind::Tag {
        lock_tag_tree(tx).await?;
        // tn_parent on_delete=CASCADE: collect all descendants through the FK
        let rows = sqlx::query(
            "WITH RECURSIVE sub(id) AS (SELECT id FROM documents_tag WHERE id = ANY($1::bigint[]) \
             UNION SELECT t.id FROM documents_tag t JOIN sub ON t.tn_parent_id = sub.id) SELECT id FROM sub",
        )
        .bind(ids)
        .fetch_all(&mut **tx)
        .await?;
        all = rows.iter().map(|r| r.try_get::<i32, _>(0).map(i64::from)).collect::<Result<_, _>>()?;
    }
    let deleted = load_rows_tx(tx, kind, user, &all).await?;
    // Raw SQL: table/column names are constants from `Kind::relations()`.
    for rel in kind.relations() {
        match rel {
            Relation::SetNull { table, column } => {
                sqlx::query(sqlx::AssertSqlSafe(&*format!("UPDATE {table} SET {column} = NULL WHERE {column} = ANY($1::bigint[])")))
                    .bind(&all)
                    .execute(&mut **tx)
                    .await?;
            }
            Relation::M2m { table, column } => {
                sqlx::query(sqlx::AssertSqlSafe(&*format!("DELETE FROM {table} WHERE {column} = ANY($1::bigint[])")))
                    .bind(&all)
                    .execute(&mut **tx)
                    .await?;
            }
        }
    }
    let (sql, values) = Query::delete()
        .from_table(Alias::new(kind.table()))
        .and_where(Expr::col(Alias::new("id")).is_in(all.clone()))
        .build_sqlx(PostgresQueryBuilder);
    sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).execute(&mut **tx).await?;
    if audit_on {
        for r in &deleted {
            audit::log(tx, meta, kind, audit::DELETE, r, audit::diff(kind, Some(r), None)).await?;
        }
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TagExtra;

    fn tag(id: i64, parent: Option<i64>) -> ObjectRow {
        ObjectRow {
            id,
            name: format!("t{id}"),
            r#match: String::new(),
            matching_algorithm: 0,
            is_insensitive: true,
            owner_id: None,
            document_count: None,
            last_correspondence: None,
            path: None,
            tag: Some(TagExtra { tn_parent_id: parent, ..Default::default() }),
        }
    }

    /// PR-194: children grouped by parent in row order, only chains that start at the root.
    #[test]
    fn children_are_indexed_by_parent() {
        // 1 -> 2 -> 4, 1 -> 3; 6 hangs below 5, which is not in the rows (not visible)
        let rows = vec![tag(3, Some(1)), tag(2, Some(1)), tag(4, Some(2)), tag(6, Some(5))];
        let m = reachable_children(1, rows);
        assert_eq!(m[&1].iter().map(|r| r.id).collect::<Vec<_>>(), vec![3, 2]);
        assert_eq!(m[&2].iter().map(|r| r.id).collect::<Vec<_>>(), vec![4]);
        assert_eq!(m.len(), 2);
    }

    /// PR-188: a cycle in stored data (1 -> 2 -> 1) ends the walk.
    #[test]
    fn cyclic_parents_do_not_loop() {
        let rows = vec![tag(2, Some(1)), tag(1, Some(2)), tag(3, Some(2))];
        let m = reachable_children(1, rows);
        assert_eq!(m[&1].iter().map(|r| r.id).collect::<Vec<_>>(), vec![2]);
        assert_eq!(m[&2].iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 3]);
        let root = tag(1, Some(2));
        let all = collect_rows(&root, Some(&m));
        assert_eq!(all.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 2, 3]);
    }
}
