//! Database access shared by the handlers (Django tables, schema owned by upstream).
//!
//! upstream: rest_framework/authtoken/models.py (Token.generate_key, get_or_create),
//! allauth 65.20.1 mfa/models.py (Authenticator), mfa/base/internal/flows.py
//! (delete_and_cleanup, delete_dangling_recovery_codes), mfa/totp/internal/auth.py
//! (TOTP.activate), mfa/recovery_codes/internal/auth.py (RecoveryCodes.activate).

use pl_core::sqlbind::SqlxBinder as _;
use rand::RngCore;
use sea_query::{Alias, Expr, Order, PostgresQueryBuilder, Query, UpdateStatement};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Row};

pub fn a(name: &str) -> Alias {
    Alias::new(name)
}

/// sea-query builder error (only on column/value arity mismatch) as a sqlx error.
pub fn qerr(e: sea_query::error::Error) -> sqlx::Error {
    sqlx::Error::Protocol(format!("query build: {e}"))
}

/// `Token.generate_key()`: `binascii.hexlify(os.urandom(20)).decode()`.
pub fn new_token_key() -> String {
    let mut b = [0u8; 20];
    rand::rngs::OsRng.fill_bytes(&mut b);
    crate::totp::hex(&b)
}

/// `user.auth_token.key` or `None`.
pub async fn token_for_user(db: &PgPool, user_id: i64) -> Result<Option<String>, sqlx::Error> {
    let (sql, values) = Query::select()
        .column(a("key"))
        .from(a("authtoken_token"))
        .and_where(Expr::col(a("user_id")).eq(user_id))
        .build_sqlx(PostgresQueryBuilder);
    let row = sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).fetch_optional(db).await?;
    row.map(|r| r.try_get::<String, _>("key")).transpose()
}

async fn insert_token(db: &PgPool, user_id: i64) -> Result<(), sqlx::Error> {
    // Token.save(): key = generate_key(), created = now(). OneToOne on user_id.
    let (sql, values) = Query::insert()
        .into_table(a("authtoken_token"))
        .columns([a("key"), a("created"), a("user_id")])
        .values([new_token_key().into(), Expr::current_timestamp().into(), user_id.into()])
        .map_err(qerr)?
        .on_conflict(sea_query::OnConflict::column(a("user_id")).do_nothing().to_owned())
        .build_sqlx(PostgresQueryBuilder);
    sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).execute(db).await?;
    Ok(())
}

/// `Token.objects.get_or_create(user=user)`.
pub async fn get_or_create_token(db: &PgPool, user_id: i64) -> Result<String, sqlx::Error> {
    if let Some(k) = token_for_user(db, user_id).await? {
        return Ok(k);
    }
    insert_token(db, user_id).await?;
    token_for_user(db, user_id).await?.ok_or(sqlx::Error::RowNotFound)
}

/// `GenerateAuthTokenView.post`: replace the user's token by a new one.
///
/// PR-060: one atomic statement (upstream: `delete()` then `create()` without a transaction). The
/// row is replaced in place (`ON CONFLICT (user_id) DO UPDATE`), so on any error the old key stays
/// valid, the returned key is exactly the one this call activated (`RETURNING`), and parallel calls
/// are ordered by the row lock: the last one to commit holds the valid key.
pub async fn regenerate_token(db: &PgPool, user_id: i64) -> Result<String, sqlx::Error> {
    let (sql, values) = regenerate_token_query(user_id, &new_token_key())?;
    sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).fetch_one(db).await?.try_get("key")
}

fn regenerate_token_query(user_id: i64, key: &str) -> Result<(String, sea_query_binder::SqlxValues), sqlx::Error> {
    Ok(Query::insert()
        .into_table(a("authtoken_token"))
        .columns([a("key"), a("created"), a("user_id")])
        .values([key.into(), Expr::current_timestamp().into(), user_id.into()])
        .map_err(qerr)?
        .on_conflict(sea_query::OnConflict::column(a("user_id")).update_columns([a("key"), a("created")]).to_owned())
        .returning_col(a("key"))
        .build_sqlx(PostgresQueryBuilder))
}

/// One `mfa_authenticator` row.
#[derive(Clone)]
pub struct Authenticator {
    pub id: i64,
    pub kind: String,
    pub data: Value,
}

/// PR-061: `data` holds the TOTP secret / the recovery-code seed; `Debug` never prints it.
impl std::fmt::Debug for Authenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authenticator").field("id", &self.id).field("kind", &self.kind).field("data", &"***").finish()
    }
}

/// `Authenticator.objects.filter(user=user[, type=kind])` ordered by pk (`.first()`).
pub async fn authenticators(db: &PgPool, user_id: i64, kind: Option<&str>) -> Result<Vec<Authenticator>, sqlx::Error> {
    let mut q = Query::select();
    q.expr_as(Expr::col(a("id")).cast_as(a("int8")), a("id"))
        .column(a("type"))
        .column(a("data"))
        .from(a("mfa_authenticator"))
        .and_where(Expr::col(a("user_id")).eq(user_id))
        .order_by(a("id"), Order::Asc);
    if let Some(k) = kind {
        q.and_where(Expr::col(a("type")).eq(k));
    }
    let (sql, values) = q.build_sqlx(PostgresQueryBuilder);
    let rows = sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).fetch_all(db).await?;
    rows.iter()
        .map(|r| {
            Ok(Authenticator { id: r.try_get("id")?, kind: r.try_get("type")?, data: r.try_get::<sqlx::types::Json<Value>, _>("data")?.0 })
        })
        .collect()
}

/// `delete_and_cleanup(request, authenticator)`: delete it; if the user has no
/// non-recovery-code authenticator left, delete all remaining ones (dangling recovery codes).
pub async fn delete_and_cleanup(db: &PgPool, auth_id: i64, user_id: i64) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    let (sql, values) =
        Query::delete().from_table(a("mfa_authenticator")).and_where(Expr::col(a("id")).eq(auth_id)).build_sqlx(PostgresQueryBuilder);
    sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).execute(&mut *tx).await?;
    let (sql, values) = Query::select()
        .expr(Expr::col(a("id")).count())
        .from(a("mfa_authenticator"))
        .and_where(Expr::col(a("user_id")).eq(user_id))
        .and_where(Expr::col(a("type")).ne("recovery_codes"))
        .build_sqlx(PostgresQueryBuilder);
    let others: i64 = sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).fetch_one(&mut *tx).await?.try_get(0)?;
    if others == 0 {
        let (sql, values) = Query::delete()
            .from_table(a("mfa_authenticator"))
            .and_where(Expr::col(a("user_id")).eq(user_id))
            .build_sqlx(PostgresQueryBuilder);
        sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).execute(&mut *tx).await?;
    }
    tx.commit().await
}

/// `Authenticator(user, type, data).save()` (created_at = now, last_used_at = NULL).
pub async fn insert_authenticator(db: &mut PgConnection, user_id: i64, kind: &str, data: Value) -> Result<(), sqlx::Error> {
    let (sql, values) = Query::insert()
        .into_table(a("mfa_authenticator"))
        .columns([a("user_id"), a("type"), a("data"), a("created_at"), a("last_used_at")])
        .values([
            user_id.into(),
            kind.into(),
            Expr::val(data.to_string()).cast_as(a("jsonb")),
            Expr::current_timestamp().into(),
            Expr::val(Option::<String>::None).cast_as(a("timestamptz")),
        ])
        .map_err(qerr)?
        .build_sqlx(PostgresQueryBuilder);
    sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).execute(db).await?;
    Ok(())
}

/// `TOTP.activate(user, secret)` + `auto_generate_recovery_codes` (TOTPView.post) in **one**
/// transaction: either the TOTP authenticator and (if missing) the recovery codes are both
/// stored, or nothing is (a failure while storing the recovery codes must not leave TOTP active
/// without codes; upstream runs the two saves without a transaction). Returns the new recovery
/// codes' `data` when they were generated here.
pub async fn activate_totp(db: &PgPool, user_id: i64, secret: &str, rc_seed: &str) -> Result<Option<Value>, sqlx::Error> {
    let mut tx = db.begin().await?;
    insert_authenticator(&mut tx, user_id, "totp", serde_json::json!({ "secret": secret })).await?;
    let (sql, values) = Query::select()
        .expr(Expr::col(a("id")).count())
        .from(a("mfa_authenticator"))
        .and_where(Expr::col(a("user_id")).eq(user_id))
        .and_where(Expr::col(a("type")).eq("recovery_codes"))
        .build_sqlx(PostgresQueryBuilder);
    let existing: i64 = sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).fetch_one(&mut *tx).await?.try_get(0)?;
    let mut created = None;
    if existing == 0 {
        let rc_data = serde_json::json!({ "seed": rc_seed, "used_mask": 0 });
        insert_authenticator(&mut tx, user_id, "recovery_codes", rc_data.clone()).await?;
        created = Some(rc_data);
    }
    tx.commit().await?;
    Ok(created)
}

/// Run an `UPDATE auth_user ...` (if any) and, when `revoke_for` is set (the password changed),
/// revoke that user's device tokens in the **same** transaction. Used by `ProfileView.patch`
/// and the password reset: the new password never becomes visible without the revocation.
pub async fn update_user_and_revoke(db: &PgPool, update: Option<&UpdateStatement>, revoke_for: Option<i64>) -> Result<(), sqlx::Error> {
    update_user_revoke_and_withdraw(db, update, revoke_for, None).await
}

/// [`update_user_and_revoke`] that additionally withdraws the account address being replaced
/// (PR-365, [`withdraw_replaced_email_tx`]) when `new_email = Some((user id, new address))`, in the
/// same transaction and before the `UPDATE`.
pub async fn update_user_revoke_and_withdraw(
    db: &PgPool,
    update: Option<&UpdateStatement>,
    revoke_for: Option<i64>,
    new_email: Option<(i64, &str)>,
) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    if let Some((uid, email)) = new_email {
        withdraw_replaced_email_tx(&mut tx, uid, email).await?;
    }
    if let Some(q) = update {
        let (sql, values) = q.build_sqlx(PostgresQueryBuilder);
        sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).execute(&mut *tx).await?;
    }
    if let Some(uid) = revoke_for {
        pl_authz::device::revoke_all_for_user_tx(&mut tx, uid).await?;
    }
    tx.commit().await
}

/// Locks the user row and returns the address stored before the change.
pub const CURRENT_EMAIL_SQL: &str = "SELECT email FROM auth_user WHERE id = $1::int8 FOR UPDATE";

/// Which of the two allauth tables exist (installations without the account pages lack them).
pub const ACCOUNT_EMAIL_TABLES_SQL: &str =
    "SELECT to_regclass('account_emailaddress') IS NOT NULL, to_regclass('account_emailconfirmation') IS NOT NULL";

/// Pending confirmations of the withdrawn address (child rows, deleted first).
pub const WITHDRAW_CONFIRMATIONS_SQL: &str = "DELETE FROM account_emailconfirmation WHERE email_address_id IN \
     (SELECT id FROM account_emailaddress WHERE user_id = $1::int8 AND lower(email) = lower($2))";

/// The withdrawn address itself (compared without regard to case, as every lookup in pl-accounts).
pub const WITHDRAW_ADDRESS_SQL: &str = "DELETE FROM account_emailaddress WHERE user_id = $1::int8 AND lower(email) = lower($2)";

/// PR-365: when `auth_user.email` of `user_id` is about to be replaced by `new_email` (or cleared),
/// delete the user's `account_emailaddress` row of the **old** address (and its pending
/// confirmations), so the withdrawn address can no longer be used to recover the account or to
/// match a provider login. Call it inside the transaction that writes the new address, **before**
/// the `UPDATE`; the user row is locked here. Other addresses of the user stay untouched, as does
/// everything when the address only changes its spelling (upper/lower case). Returns the number
/// of address rows removed.
///
/// upstream changes only `auth_user.email` (the allauth rows stay) - Known difference.
pub async fn withdraw_replaced_email_tx(tx: &mut sqlx::PgConnection, user_id: i64, new_email: &str) -> Result<u64, sqlx::Error> {
    let old: Option<(String,)> = sqlx::query_as(CURRENT_EMAIL_SQL).bind(user_id).fetch_optional(&mut *tx).await?;
    let Some((old,)) = old else {
        return Ok(0);
    };
    if !email_is_withdrawn(&old, new_email) {
        return Ok(0);
    }
    let (addresses, confirmations): (bool, bool) = sqlx::query_as(ACCOUNT_EMAIL_TABLES_SQL).fetch_one(&mut *tx).await?;
    if !addresses {
        return Ok(0);
    }
    if confirmations {
        sqlx::query(WITHDRAW_CONFIRMATIONS_SQL).bind(user_id).bind(&old).execute(&mut *tx).await?;
    }
    let done = sqlx::query(WITHDRAW_ADDRESS_SQL).bind(user_id).bind(&old).execute(&mut *tx).await?;
    Ok(done.rows_affected())
}

/// Does replacing `old` by `new` withdraw an address? Not when there was none, and not when only
/// the spelling changes (addresses are compared without regard to case).
pub fn email_is_withdrawn(old: &str, new: &str) -> bool {
    !old.is_empty() && old.to_lowercase() != new.to_lowercase()
}

/// `user.set_password(raw); user.save()` with an already encoded password plus the
/// device-token revocation in one transaction (password reset).
pub async fn set_password_and_revoke(db: &PgPool, user_id: i64, encoded: &str) -> Result<(), sqlx::Error> {
    let mut q = Query::update();
    q.table(a("auth_user")).value(a("password"), encoded).and_where(Expr::col(a("id")).eq(user_id));
    update_user_and_revoke(db, Some(&q), Some(user_id)).await
}

/// `is_mfa_enabled` for many users at once.
pub async fn mfa_enabled_users(db: &PgPool, ids: &[i64]) -> Result<std::collections::HashSet<i64>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Default::default());
    }
    let (sql, values) = Query::select()
        .distinct()
        .expr_as(Expr::col(a("user_id")).cast_as(a("int8")), a("user_id"))
        .from(a("mfa_authenticator"))
        .and_where(Expr::col(a("user_id")).is_in(ids.iter().copied()))
        .build_sqlx(PostgresQueryBuilder);
    let rows = sqlx::query_with(sqlx::AssertSqlSafe(&*sql), values).fetch_all(db).await?;
    rows.iter().map(|r| r.try_get::<i64, _>("user_id")).collect()
}

/// Is this a unique-violation (`IntegrityError`) from PostgreSQL?
pub fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PR-060: the rotation is a single statement that replaces the row and returns the new key
    /// (no separate DELETE that could leave the user without a token when the INSERT fails).
    #[test]
    fn token_rotation_is_one_atomic_statement() {
        let (sql, values) = regenerate_token_query(7, "newkey").unwrap();
        assert!(sql.starts_with("INSERT INTO \"authtoken_token\""), "{sql}");
        assert!(sql.contains("ON CONFLICT (\"user_id\") DO UPDATE SET \"key\" = \"excluded\".\"key\""), "{sql}");
        assert!(sql.contains("\"created\" = \"excluded\".\"created\" RETURNING \"key\""), "{sql}");
        assert!(!sql.contains("DELETE") && !sql.contains(';'), "{sql}");
        assert_eq!(values.0.0.len(), 2);
    }

    /// PR-365: only a replaced or cleared address is withdrawn, compared without regard to case,
    /// and only rows of that user and that address are deleted.
    #[test]
    fn replaced_address_is_withdrawn() {
        assert!(email_is_withdrawn("old@example.com", "new@example.com"));
        assert!(email_is_withdrawn("old@example.com", ""));
        assert!(!email_is_withdrawn("Old@Example.com", "old@example.COM"), "spelling only");
        assert!(!email_is_withdrawn("old@example.com", "old@example.com"));
        assert!(!email_is_withdrawn("", "new@example.com"), "no address before");
        assert!(CURRENT_EMAIL_SQL.ends_with("FOR UPDATE"));
        for sql in [WITHDRAW_ADDRESS_SQL, WITHDRAW_CONFIRMATIONS_SQL] {
            assert!(sql.starts_with("DELETE FROM account_email"), "{sql}");
            assert!(sql.contains("user_id = $1::int8 AND lower(email) = lower($2)"), "{sql}");
        }
    }

    /// PR-061: TOTP secret and recovery seed never appear in the `Debug` output.
    #[test]
    fn authenticator_debug_masks_secrets() {
        let t = Authenticator { id: 1, kind: "totp".into(), data: serde_json::json!({"secret": "MARKERSECRET234567"}) };
        let r = Authenticator { id: 2, kind: "recovery_codes".into(), data: serde_json::json!({"seed": "markerseed00ff", "used_mask": 0}) };
        let out = format!("{t:?} {r:?} {:?}", vec![t.clone()]);
        assert!(!out.contains("MARKERSECRET") && !out.contains("markerseed"), "{out}");
        assert!(out.contains("kind: \"totp\""), "{out}");
    }
}
