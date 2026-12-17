//! `POST /api/bulk_edit_objects/`.
//!
//! upstream: src/documents/views.py@v3.4.2 (BulkEditObjectsView.post),
//!           src/documents/serialisers.py@v3.4.2 (BulkEditObjectsSerializer)

use std::collections::{BTreeSet, HashMap, HashSet};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use pl_authz::AuthUser;
use pl_authz::owned::{self, GranteesUpdate, ObjectGrantees, PermissionsSpec};
use pl_core::{ApiError, AppState, RequestContext};
use sea_query::{Alias, Cond, Expr};
use serde_json::{Map, Value, json};
use sqlx::Row;

use crate::audit;
use crate::drf::{self, AuditMeta, ClientAddr, HResult};
use crate::fields::{self, Input, Out, input};
use crate::listing::{self, ALIAS, FilterData};
use crate::model::Kind;
use crate::objects;
use crate::tagtree::TagTree;
use crate::text::{py_str, py_type_name};

fn choice(inp: Input, choices: &[&str]) -> Result<String, Value> {
    match inp {
        Input::Missing => Err(json!(["This field is required."])),
        Input::Null => Err(json!(["This field may not be null."])),
        Input::Val(v) => {
            let s = py_str(v);
            if choices.contains(&s.as_str()) { Ok(s) } else { Err(json!([format!("\"{s}\" is not a valid choice.")])) }
        }
    }
}

/// `ListField(child=IntegerField(), required=False)` – reuses pl-authz's id-list parser via a
/// wrapped `PermissionSetSerializer` payload (identical child semantics).
fn int_list(inp: Input) -> Result<Option<Vec<i64>>, Value> {
    match inp {
        Input::Missing => Ok(None),
        Input::Null => Err(json!(["This field may not be null."])),
        Input::Val(Value::Array(a)) => {
            let wrapped = json!({"view": {"users": a}});
            match owned::parse_set_permissions(&wrapped) {
                Ok(raw) => Ok(Some(
                    raw.view.and_then(|g| g.users).flatten().unwrap_or_default().into_iter().map(|x| x.unwrap_or(i64::MIN)).collect(),
                )),
                Err(e) => Err(e.0["view"]["users"].clone()),
            }
        }
        Input::Val(v) => Err(json!([format!("Expected a list of items but got type \"{}\".", py_type_name(v))])),
    }
}

/// Grantees of an object after `set_permissions_for_objects(spec, .., merge)` when they were
/// `before` (same rules: an absent key leaves the grants, `merge` adds instead of replacing, and
/// granting `change` also grants `view`). Ids sorted, for the audit entry (PR-190).
fn grantees_after(before: &ObjectGrantees, spec: &PermissionsSpec, merge: bool) -> ObjectGrantees {
    fn set(current: &[i64], new: &Option<Vec<i64>>, merge: bool) -> BTreeSet<i64> {
        match new {
            None => current.iter().copied().collect(),
            Some(ids) if merge => current.iter().chain(ids).copied().collect(),
            Some(ids) => ids.iter().copied().collect(),
        }
    }
    let none = GranteesUpdate::default();
    let view = spec.view.as_ref().unwrap_or(&none);
    let change = spec.change.as_ref().unwrap_or(&none);
    let mut view_users = set(&before.view.users, &view.users, merge);
    let mut view_groups = set(&before.view.groups, &view.groups, merge);
    let change_users = set(&before.change.users, &change.users, merge);
    let change_groups = set(&before.change.groups, &change.groups, merge);
    view_users.extend(change.users.iter().flatten());
    view_groups.extend(change.groups.iter().flatten());
    let mut out = ObjectGrantees::default();
    out.view.users = view_users.into_iter().collect();
    out.view.groups = view_groups.into_iter().collect();
    out.change.users = change_users.into_iter().collect();
    out.change.groups = change_groups.into_iter().collect();
    out
}

/// `before` with sorted ids (comparable with [`grantees_after`]).
fn sorted(before: &ObjectGrantees) -> ObjectGrantees {
    grantees_after(before, &PermissionsSpec::default(), true)
}

pub async fn post(State(state): State<AppState>, ctx: RequestContext, auth: AuthUser, client: ClientAddr, body: Bytes) -> HResult {
    // permission_classes = (IsAuthenticated,)
    let user = auth.require_authenticated().map_err(drf::auth)?;
    let db = state.db();
    let meta = AuditMeta::for_state(&state, &ctx, &client, &auth);
    let body = drf::parse_json_body(&ctx, &body)?;
    let Value::Object(data) = &body else { return Err(drf::not_a_dict(&body)) };

    // --- to_internal_value (objects, all, filters, object_type, operation, owner, permissions, merge)
    let mut errors = Map::new();
    let objects_in = int_list(input(data, "objects")).unwrap_or_else(|e| {
        errors.insert("objects".into(), e);
        None
    });
    let all = match fields::bool_field(input(data, "all"), false) {
        Ok(Out::Set(b)) => b,
        Ok(Out::Skip) => false,
        Err(e) => {
            errors.insert("all".into(), e);
            false
        }
    };
    let filters: Option<Map<String, Value>> = match input(data, "filters") {
        Input::Missing => None,
        Input::Null => {
            errors.insert("filters".into(), json!(["This field may not be null."]));
            None
        }
        Input::Val(Value::Object(m)) => Some(m.clone()),
        Input::Val(v) => {
            errors.insert("filters".into(), json!([format!("Expected a dictionary of items but got type \"{}\".", py_type_name(v))]));
            None
        }
    };
    let kind = match choice(input(data, "object_type"), &["tags", "correspondents", "document_types", "storage_paths"]) {
        Ok(s) => Kind::from_object_type(&s),
        Err(e) => {
            errors.insert("object_type".into(), e);
            None
        }
    };
    let operation = match choice(input(data, "operation"), &["set_permissions", "delete"]) {
        Ok(s) => Some(s),
        Err(e) => {
            errors.insert("operation".into(), e);
            None
        }
    };
    // owner: PrimaryKeyRelatedField(required=False, allow_null=True), no default
    let owner: Option<Option<i64>> = match data.get("owner") {
        None => None,
        Some(v) => match owned::parse_owner(db, v).await.map_err(drf::auth)? {
            Ok(o) => Some(o),
            Err(e) => {
                errors.insert("owner".into(), e.0);
                None
            }
        },
    };
    let permissions_raw = match data.get("permissions") {
        None => None,
        Some(v) => match owned::parse_set_permissions(v) {
            Ok(r) => Some(r),
            Err(e) => {
                errors.insert("permissions".into(), e.0);
                None
            }
        },
    };
    let merge = match fields::bool_field(input(data, "merge"), false) {
        Ok(Out::Set(b)) => b,
        Ok(Out::Skip) => false,
        Err(e) => {
            errors.insert("merge".into(), e);
            false
        }
    };
    if !errors.is_empty() {
        return Err(drf::validation(Value::Object(errors)));
    }
    let (Some(kind), Some(operation)) = (kind, operation) else {
        return Err(ApiError::internal("validated choice missing"));
    };

    // --- validate()
    let mut object_ids: Vec<i64> = vec![];
    if !all {
        let Some(objs) = &objects_in else { return Err(ApiError::non_field_error("objects is required unless all is true.")) };
        if objs.is_empty() {
            return Err(ApiError::non_field_error("objects must not be empty"));
        }
        let found: i64 = sqlx::query(sqlx::AssertSqlSafe(&*format!("SELECT COUNT(*) FROM {} WHERE id = ANY($1::bigint[])", kind.table())))
            .bind(objs)
            .fetch_one(db)
            .await?
            .try_get(0)?;
        if found as usize != objs.len() {
            return Err(ApiError::non_field_error("Some ids in objects don't exist or were specified twice."));
        }
        object_ids = objs.clone();
    }
    let mut permissions: Option<PermissionsSpec> = None;
    if operation == "set_permissions"
        && let Some(raw) = &permissions_raw
    {
        if raw.view.is_none() && raw.change.is_none() {
            return Err(ApiError::non_field_error("permissions must not be empty"));
        }
        match owned::validate_set_permissions(db, raw).await.map_err(drf::auth)? {
            Ok(s) => permissions = Some(s),
            Err(e) => {
                let msg = e.0.get(0).and_then(|m| m.as_str()).unwrap_or_default().to_string();
                return Err(ApiError::non_field_error(msg));
            }
        }
    }

    // --- view
    let action = if operation == "set_permissions" { "change" } else { "delete" };
    let codename = kind.codename(action);
    if all {
        // object_class.objects.filter(id__in=permitted_object_ids(user, object_class, perm_codename))
        let mut q = listing::select(kind, user, false, false, false);
        q.cond_where(crate::perms::permitted_ids_cond(user, kind, codename, ALIAS));
        // Review 2 N23: the permitted rows are only needed for tag descendants
        let permitted: Vec<i64> =
            if kind == Kind::Tag { listing::fetch(db, kind, &q, false, false).await?.iter().map(|r| r.id).collect() } else { Vec::new() };
        let f = filters.clone().unwrap_or_default();
        let mut fq = q.clone();
        listing::apply_filters(&mut fq, kind, &FilterData::Json(&f))?;
        let objs = listing::fetch(db, kind, &fq, false, false).await?;
        let mut ids: Vec<i64> = objs.iter().map(|r| r.id).collect();
        if kind == Kind::Tag {
            let editable: HashSet<i64> = permitted.iter().copied().collect();
            let mut set: HashSet<i64> = ids.iter().copied().collect();
            // Tag.get_hierarchy().descendants(all_ids) & editable_ids (upstream #14612)
            let tree = TagTree::load_pool(db).await?;
            set.extend(tree.descendants(ids.iter().copied()).into_iter().filter(|d| editable.contains(d)));
            ids = set.into_iter().collect();
            ids.sort_unstable();
        }
        object_ids = ids;
    }

    if kind == Kind::Tag && operation == "delete" {
        // objs = _with_tag_descendants(objs) (upstream fix fa83a4c5d / #14687, after v3.4.2):
        // the ownership check below also covers every descendant the delete cascades to.
        object_ids = objects::tag_ids_with_descendants(db, &object_ids).await?;
    }

    if !user.is_superuser {
        // Limited to the owner (or unowned), same as documents
        let mut foreign = false;
        if !object_ids.is_empty() {
            let mut q = listing::select(kind, user, false, false, false);
            q.and_where(Expr::col((Alias::new(ALIAS), Alias::new("id"))).is_in(object_ids.clone()));
            q.cond_where(
                Cond::all().not().add(
                    Cond::any()
                        .add(Expr::col((Alias::new(ALIAS), Alias::new("owner_id"))).eq(user.id))
                        .add(Expr::col((Alias::new(ALIAS), Alias::new("owner_id"))).is_null()),
                ),
            );
            q.limit(1);
            foreign = !listing::fetch(db, kind, &q, false, false).await?.is_empty();
        }
        if !(user.has_perm(&kind.model().perm(action)) && !foreign) {
            return Err(ApiError::django_text(StatusCode::FORBIDDEN, "Insufficient permissions"));
        }
    }

    if operation == "set_permissions" {
        // PR-190: with the audit log on, every object whose owner or grants really change gets an
        // entry (actor, old and new value; the request's correlation id links the entries of one
        // bulk call). Written in the same transaction as the change.
        let audit_on = state.config().audit_log_enabled && kind.audited();
        let res: Result<(), ApiError> = async {
            let mut tx = db.begin().await?;
            let rows_before = if audit_on { objects::load_rows_tx(&mut tx, kind, user, &object_ids).await? } else { Vec::new() };
            // The "old" grants of the audit entry are read in the transaction that changes them.
            let grants_before: HashMap<i64, ObjectGrantees> = if audit_on && permissions.is_some() {
                owned::get_permission_grantees_on(&mut *tx, kind.model(), &object_ids).await.map_err(drf::auth)?
            } else {
                HashMap::new()
            };
            if let Some(o) = owner
                && (!merge || o.is_some())
            {
                let only_unowned = if merge { " AND owner_id IS NULL" } else { "" };
                sqlx::query(sqlx::AssertSqlSafe(&*format!(
                    "UPDATE {} SET owner_id = $1::integer WHERE id = ANY($2::bigint[]){only_unowned}",
                    kind.table()
                )))
                .bind(o.map(|x| x as i32))
                .bind(&object_ids)
                .execute(&mut *tx)
                .await?;
            }
            if let Some(spec) = &permissions {
                let existing: Vec<i64> =
                    sqlx::query(sqlx::AssertSqlSafe(&*format!("SELECT id FROM {} WHERE id = ANY($1::bigint[]) ORDER BY id", kind.table())))
                        .bind(&object_ids)
                        .fetch_all(&mut *tx)
                        .await?
                        .iter()
                        .map(|r| r.try_get::<i32, _>(0).map(i64::from))
                        .collect::<Result<_, _>>()?;
                owned::set_permissions_for_objects(&mut tx, spec, kind.model(), &existing, merge).await.map_err(drf::auth)?;
            }
            if audit_on {
                let rows_after = objects::load_rows_tx(&mut tx, kind, user, &object_ids).await?;
                for new in &rows_after {
                    let old = rows_before.iter().find(|r| r.id == new.id);
                    let mut changes = audit::diff(kind, old, Some(new)).filter(|_| old.is_some()).unwrap_or_default();
                    if let (Some(spec), Some(before)) = (&permissions, grants_before.get(&new.id)) {
                        let (was, now) = (sorted(before), grantees_after(before, spec, merge));
                        if was != now {
                            changes.insert("permissions".into(), json!([was.to_json().to_string(), now.to_json().to_string()]));
                        }
                    }
                    if !changes.is_empty() {
                        audit::log(&mut tx, &meta, kind, audit::UPDATE, new, Some(changes)).await?;
                    }
                }
            }
            tx.commit().await?;
            Ok(())
        }
        .await;
        if let Err(e) = res {
            tracing::warn!("An error occurred performing bulk permissions edit: {e}");
            return Err(ApiError::django_text(
                StatusCode::BAD_REQUEST,
                "Error performing bulk permissions edit, check logs for more detail.",
            ));
        }
    } else {
        let mut tx = db.begin().await?;
        if kind == Kind::Tag {
            // PR-187: the set checked above was read before this transaction. Under the tree lock
            // the descendants are final; a tag that was moved below in the meantime is checked
            // like the others, and the whole delete is refused before any change if it is foreign.
            objects::lock_tag_tree(&mut tx).await?;
            object_ids = objects::tag_ids_with_descendants_conn(&mut tx, &object_ids).await?;
            if !user.is_superuser && objects::any_tag_owned_by_others(&mut tx, user, &object_ids).await? {
                return Err(ApiError::django_text(StatusCode::FORBIDDEN, "Insufficient permissions"));
            }
        }
        // PR-191: documents of deleted storage paths have to be moved, like the single delete
        // (`StoragePathViewSet.destroy`); upstream's bulk delete forgets them.
        let doc_ids =
            if kind == Kind::StoragePath { crate::write::storage_path_documents(&mut tx, &object_ids).await? } else { Vec::new() };
        objects::delete_objects(&mut tx, &meta, state.config().audit_log_enabled, user, kind, &object_ids).await?;
        tx.commit().await?;
        if !doc_ids.is_empty() {
            crate::sidefx::send_bulk_update_documents(&state, &doc_ids).await?;
        }
    }
    Ok(drf::ok(json!({"result": "OK"})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grantees(vu: &[i64], vg: &[i64], cu: &[i64], cg: &[i64]) -> ObjectGrantees {
        let mut g = ObjectGrantees::default();
        g.view.users = vu.to_vec();
        g.view.groups = vg.to_vec();
        g.change.users = cu.to_vec();
        g.change.groups = cg.to_vec();
        g
    }

    /// PR-190: the audited "new" grants follow the rules of `set_permissions_for_objects`.
    #[test]
    fn audited_grants_follow_the_write_rules() {
        let before = grantees(&[3, 1], &[7], &[1], &[]);
        // replace view users only: groups and change stay
        let spec = PermissionsSpec { view: Some(GranteesUpdate { users: Some(vec![5]), groups: None }), change: None };
        assert_eq!(grantees_after(&before, &spec, false), grantees(&[5], &[7], &[1], &[]));
        // merge adds
        assert_eq!(grantees_after(&before, &spec, true), grantees(&[1, 3, 5], &[7], &[1], &[]));
        // granting change also grants view; an empty list clears (without merge)
        let spec = PermissionsSpec {
            view: Some(GranteesUpdate { users: Some(vec![]), groups: Some(vec![]) }),
            change: Some(GranteesUpdate { users: Some(vec![4]), groups: Some(vec![8]) }),
        };
        assert_eq!(grantees_after(&before, &spec, false), grantees(&[4], &[8], &[4], &[8]));
        // nothing requested: unchanged (apart from the order) → no audit entry
        assert_eq!(grantees_after(&before, &PermissionsSpec::default(), false), sorted(&before));
        assert_eq!(sorted(&before), grantees(&[1, 3], &[7], &[1], &[]));
    }
}
