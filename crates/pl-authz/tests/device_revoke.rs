//! Security review 2026-11-19 F13: `device::revoke_all_for_user` revokes all active
//! device tokens of exactly one user (called after password reset/change in pl-accounts and
//! pl-auth-api).
//!
//! Own throwaway database `pl_authz_device_revoke_test` on the reference PostgreSQL (only a
//! minimal table `auth_user` + migration `pl_authz.0001`), never `paperless`; deleted at the end.
//!
//! ```text
//! cargo test -p pl-authz -j 2 --test device_revoke -- --ignored
//! ```

use pl_authz::device;
use sqlx::PgPool;

const DB: &str = "pl_authz_device_revoke_test";
const DB_TX: &str = "pl_authz_device_revoke_tx_test";
const ADMIN_URL: &str = "postgres://paperless:paperless@127.0.0.1:54329/postgres";

async fn admin() -> PgPool {
    sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(ADMIN_URL).await.expect("admin connect")
}

async fn drop_db_named(name: &str) {
    let a = admin().await;
    let _ = sqlx::query(sqlx::AssertSqlSafe(&*format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).execute(&a).await;
}

async fn drop_db() {
    drop_db_named(DB).await;
}

async fn fresh_db() -> PgPool {
    fresh_db_named(DB).await
}

async fn fresh_db_named(name: &str) -> PgPool {
    drop_db_named(name).await;
    let a = admin().await;
    sqlx::query(sqlx::AssertSqlSafe(&*format!("CREATE DATABASE {name} TEMPLATE template0"))).execute(&a).await.expect("create");
    let url = format!("postgres://paperless:paperless@127.0.0.1:54329/{name}");
    sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.expect("db")
}

#[tokio::test]
#[ignore = "needs the reference PostgreSQL on 127.0.0.1:54329"]
async fn password_change_revokes_device_tokens_of_that_user_only() {
    let db = fresh_db().await;
    // without the table: nothing to revoke, no error
    assert_eq!(device::revoke_all_for_user(&db, 1).await.expect("no table"), 0);

    sqlx::raw_sql(
        "CREATE TABLE auth_user (id serial PRIMARY KEY); INSERT INTO auth_user DEFAULT VALUES; INSERT INTO auth_user DEFAULT VALUES;",
    )
    .execute(&db)
    .await
    .expect("auth_user");
    device::migrations::apply(&db).await.expect("migration");

    let (_, a1) = device::create(&db, 1, "phone").await.expect("a1");
    let (_, a2) = device::create(&db, 1, "laptop").await.expect("a2");
    let (_, b1) = device::create(&db, 2, "other").await.expect("b1");
    assert_eq!(device::lookup_user_id(&db, &a1).await.expect("lookup"), Some(1));

    assert_eq!(device::revoke_all_for_user(&db, 1).await.expect("revoke"), 2);
    assert_eq!(device::lookup_user_id(&db, &a1).await.expect("lookup"), None);
    assert_eq!(device::lookup_user_id(&db, &a2).await.expect("lookup"), None);
    assert!(device::list(&db, 1).await.expect("list").is_empty());
    assert_eq!(device::lookup_user_id(&db, &b1).await.expect("lookup"), Some(2), "other users keep their tokens");
    // second call: nothing active any more
    assert_eq!(device::revoke_all_for_user(&db, 1).await.expect("revoke"), 0);

    db.close().await;
    drop_db().await;
}

/// `revoke_all_for_user_tx` runs inside the caller's transaction: a rollback undoes the revocation,
/// and a missing table neither errors nor aborts the outer transaction (savepoint).
#[tokio::test]
#[ignore = "needs the reference PostgreSQL on 127.0.0.1:54329"]
async fn tx_variant_follows_the_callers_transaction() {
    let db = fresh_db_named(DB_TX).await;
    sqlx::raw_sql("CREATE TABLE auth_user (id serial PRIMARY KEY); INSERT INTO auth_user DEFAULT VALUES;")
        .execute(&db)
        .await
        .expect("auth_user");

    // missing table: Ok(0), the outer transaction stays usable
    let mut tx = db.begin().await.expect("begin");
    assert_eq!(device::revoke_all_for_user_tx(&mut tx, 1).await.expect("no table"), 0);
    let one: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&mut *tx).await.expect("tx still usable");
    assert_eq!(one, 1);
    tx.commit().await.expect("commit");

    device::migrations::apply(&db).await.expect("migration");
    let (_, a1) = device::create(&db, 1, "phone").await.expect("a1");

    // rollback: the token stays valid
    let mut tx = db.begin().await.expect("begin");
    assert_eq!(device::revoke_all_for_user_tx(&mut tx, 1).await.expect("revoke"), 1);
    tx.rollback().await.expect("rollback");
    assert_eq!(device::lookup_user_id(&db, &a1).await.expect("lookup"), Some(1));

    // commit: revoked
    let mut tx = db.begin().await.expect("begin");
    assert_eq!(device::revoke_all_for_user_tx(&mut tx, 1).await.expect("revoke"), 1);
    tx.commit().await.expect("commit");
    assert_eq!(device::lookup_user_id(&db, &a1).await.expect("lookup"), None);

    db.close().await;
    drop_db_named(DB_TX).await;
}

const DB_PW: &str = "pl_authz_device_password_race_test";

/// PR-019 / PR-020: a hash upgrade replaces only the verified hash, and a device token for a
/// password login is issued only while that hash is still stored. A password change that is in
/// flight makes the issue wait and then refuse; one that comes later revokes the new token.
#[tokio::test]
#[ignore = "needs the reference PostgreSQL on 127.0.0.1:54329"]
async fn password_change_wins_over_hash_upgrade_and_device_issue() {
    let db = fresh_db_named(DB_PW).await;
    sqlx::raw_sql(
        "CREATE TABLE auth_user (id serial PRIMARY KEY, password varchar(128) NOT NULL); INSERT INTO auth_user (password) VALUES ('old');",
    )
    .execute(&db)
    .await
    .expect("auth_user");
    device::migrations::apply(&db).await.expect("migration");
    let stored =
        || async { sqlx::query_scalar::<_, String>("SELECT password FROM auth_user WHERE id = 1").fetch_one(&db).await.expect("pw") };

    // PR-019: upgrade of the verified hash works; after a password change it writes nothing.
    assert!(pl_authz::user::update_password_if_unchanged(&db, 1, "old", "old-upgraded").await.expect("upgrade"));
    assert_eq!(stored().await, "old-upgraded");
    sqlx::query("UPDATE auth_user SET password = 'changed' WHERE id = 1").execute(&db).await.expect("change");
    assert!(!pl_authz::user::update_password_if_unchanged(&db, 1, "old-upgraded", "old-upgraded-again").await.expect("stale upgrade"));
    assert_eq!(stored().await, "changed", "the password change stays in effect");

    // PR-020: stale credentials get no token; current ones do.
    assert!(device::create_for_password(&db, 1, "stale", "old-upgraded").await.expect("stale").is_none());
    let (_, t1) = device::create_for_password(&db, 1, "phone", "changed").await.expect("current").expect("issued");
    assert_eq!(device::lookup_user_id(&db, &t1).await.expect("lookup"), Some(1));

    // Overlap: the password change holds the row; the issue waits and is refused after the commit.
    let mut tx = db.begin().await.expect("begin");
    sqlx::query("UPDATE auth_user SET password = 'newest' WHERE id = 1").execute(&mut *tx).await.expect("update");
    let db2 = db.clone();
    let issue = tokio::spawn(async move { device::create_for_password(&db2, 1, "racer", "changed").await.expect("racer").is_some() });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!issue.is_finished(), "the issue waits for the password change");
    assert_eq!(device::revoke_all_for_user_tx(&mut tx, 1).await.expect("revoke"), 1);
    tx.commit().await.expect("commit");
    assert!(!issue.await.expect("join"), "no token for the previous password");
    assert_eq!(device::lookup_user_id(&db, &t1).await.expect("lookup"), None);
    assert!(device::list(&db, 1).await.expect("list").is_empty(), "no active token survives the change");

    db.close().await;
    drop_db_named(DB_PW).await;
}
