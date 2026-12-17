//! PR-187 / PR-188: decisions about the tag hierarchy are made on the tree as it is under
//! `objects::lock_tag_tree`, not on an older snapshot.
//!
//! Runs against **private copies** (`pl_tag_tree_lock_test_*`, TEMPLATE `paperless_snapshot`, one per
//! test because the tests run in parallel), never against `paperless`; the copies are dropped at the end.
//!
//! ```text
//! cargo test -p pl-objects -j 2 --test tag_tree_lock -- --ignored
//! ```

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use pl_authz::{AuthConfig, Authz, User};
use pl_core::AppState;
use pl_core::config::Env;
use pl_objects::objects;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

const ADMIN_URL: &str = "postgres://paperless:paperless@127.0.0.1:54329/postgres";

async fn recreate_db(name: &str) -> PgPool {
    let admin = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(ADMIN_URL).await.expect("admin connect");
    sqlx::query(sqlx::AssertSqlSafe(&*format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).execute(&admin).await.expect("drop");
    sqlx::query(sqlx::AssertSqlSafe(&*format!("CREATE DATABASE {name} TEMPLATE paperless_snapshot")))
        .execute(&admin)
        .await
        .expect("create");
    admin.close().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(6)
        .connect(&format!("postgres://paperless:paperless@127.0.0.1:54329/{name}"))
        .await
        .expect("db");
    sqlx::raw_sql(pl_objects::migrations::TAG_ADJACENCY.1).execute(&pool).await.expect("tag adjacency migration");
    pool
}

async fn drop_db(pool: PgPool, name: &str) {
    pool.close().await;
    let admin = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(ADMIN_URL).await.expect("admin connect");
    sqlx::query(sqlx::AssertSqlSafe(&*format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))).execute(&admin).await.expect("drop");
}

fn app(pool: &PgPool, name: &str) -> Router {
    let cfg = pl_core::Config::from_env_map(Env::from_pairs([
        ("PAPERLESS_SECRET_KEY", "paperless-rs-reference-secret-key-local-only-0123456789"),
        ("PAPERLESS_DBHOST", "127.0.0.1"),
        ("PAPERLESS_DBPORT", "54329"),
        ("PAPERLESS_DBNAME", name),
        ("PAPERLESS_DBUSER", "paperless"),
        ("PAPERLESS_DBPASS", "paperless"),
        ("PAPERLESS_CACHE_BACKEND", "django.core.cache.backends.locmem.LocMemCache"),
    ]))
    .expect("config");
    let state = AppState::with_pool(cfg, pool.clone()).expect("state");
    let authz = Authz::new(pool.clone(), AuthConfig::from_core(state.config()));
    let mut app: Router<AppState> = Router::new();
    for r in pl_objects::routes() {
        app = app.route(r.path, r.handler);
    }
    app.with_state(state).layer(axum::Extension(authz))
}

async fn patch(app: &Router, path: &str, token: &str, body: Value) -> u16 {
    let req = Request::builder()
        .method("PATCH")
        .uri(path)
        .header("Host", "localhost")
        .header("Authorization", format!("Token {token}"))
        .header("Accept", "application/json; version=9")
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status().as_u16()
}

async fn user(db: &PgPool, name: &str, superuser: bool) -> (i32, String) {
    let id: i32 = sqlx::query_scalar(
        "INSERT INTO auth_user (password, is_superuser, username, first_name, last_name, email, is_staff, is_active, date_joined) \
         VALUES ('!', $1, $2, '', '', '', false, true, now()) RETURNING id",
    )
    .bind(superuser)
    .bind(name)
    .fetch_one(db)
    .await
    .unwrap();
    let token = format!("{:0>40}", format!("{id:x}ee"));
    sqlx::query("INSERT INTO authtoken_token (key, created, user_id) VALUES ($1, now(), $2)")
        .bind(&token)
        .bind(id)
        .execute(db)
        .await
        .unwrap();
    (id, token)
}

async fn tag(db: &PgPool, name: &str, owner: Option<i32>, parent: Option<i32>) -> i32 {
    sqlx::query_scalar(
        "INSERT INTO documents_tag (name, match, matching_algorithm, is_insensitive, color, is_inbox_tag, owner_id, tn_parent_id) \
         VALUES ($1, '', 0, true, '#a6cee3', false, $2, $3) RETURNING id",
    )
    .bind(name)
    .bind(owner)
    .bind(parent)
    .fetch_one(db)
    .await
    .unwrap()
}

fn plain_user(id: i32) -> User {
    User {
        id: i64::from(id),
        username: format!("u{id}"),
        password: String::new(),
        first_name: String::new(),
        last_name: String::new(),
        email: String::new(),
        is_active: true,
        is_staff: false,
        is_superuser: false,
        last_login: None,
        date_joined: chrono::Utc::now(),
        groups: vec![],
        permissions: Default::default(),
    }
}

/// PR-187: a foreign tag that was moved below the parent after the handler's check is seen by the
/// check inside the delete transaction, which then refuses before anything is deleted.
#[tokio::test]
#[ignore = "needs the reference PostgreSQL (127.0.0.1:54329) with the template paperless_snapshot"]
async fn delete_check_sees_a_tag_moved_below_in_the_meantime() {
    const DB: &str = "pl_tag_tree_lock_test_delete";
    let db = recreate_db(DB).await;
    let (requester, _) = user(&db, "lock-req", false).await;
    let (other, _) = user(&db, "lock-other", false).await;
    let parent = tag(&db, "lock-parent", Some(requester), None).await;
    let foreign = tag(&db, "lock-foreign", Some(other), None).await;
    let me = plain_user(requester);

    // the handler's early check: nothing foreign below yet
    objects::check_tag_descendants_deletable(&db, &me, i64::from(parent)).await.expect("deletable before the move");

    // the move lands before the delete transaction gets the tree lock
    sqlx::query("UPDATE documents_tag SET tn_parent_id = $1 WHERE id = $2").bind(parent).bind(foreign).execute(&db).await.unwrap();

    let mut tx = db.begin().await.unwrap();
    objects::lock_tag_tree(&mut tx).await.unwrap();
    let denied = objects::check_tag_descendants_deletable_conn(&mut tx, &me, i64::from(parent)).await;
    assert_eq!(denied.expect_err("foreign descendant").status().as_u16(), 403);
    assert!(objects::any_tag_owned_by_others(&mut tx, &me, &[i64::from(parent), i64::from(foreign)]).await.unwrap());
    tx.rollback().await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM documents_tag WHERE id = ANY($1)")
        .bind(vec![parent, foreign])
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 2, "nothing deleted");
    drop_db(db, DB).await;
}

/// PR-188: `a -> below b` commits while `b -> below a` waits for the tree lock; the waiting
/// request then checks the tree as it is now and is refused, so no cycle is stored.
#[tokio::test]
#[ignore = "needs the reference PostgreSQL (127.0.0.1:54329) with the template paperless_snapshot"]
async fn concurrent_reparenting_cannot_build_a_cycle() {
    const DB: &str = "pl_tag_tree_lock_test_cycle";
    let db = recreate_db(DB).await;
    let app = app(&db, DB);
    let (_, token) = user(&db, "lock-su", true).await;
    let a = tag(&db, "cycle-a", None, None).await;
    let b = tag(&db, "cycle-b", None, None).await;

    // writer 1 holds the tree lock and moves a below b (not committed yet)
    let mut tx = db.begin().await.unwrap();
    objects::lock_tag_tree(&mut tx).await.unwrap();
    sqlx::query("UPDATE documents_tag SET tn_parent_id = $1 WHERE id = $2").bind(b).bind(a).execute(&mut *tx).await.unwrap();

    // writer 2 (HTTP): b below a. Its early validation still sees the old tree, then it waits.
    let app2 = app.clone();
    let token2 = token.clone();
    let waiting = tokio::spawn(async move { patch(&app2, &format!("/api/tags/{b}/"), &token2, json!({"parent": a})).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!waiting.is_finished(), "the second writer waits for the tree lock");
    tx.commit().await.unwrap();

    assert_eq!(waiting.await.unwrap(), 400, "refused on the current tree");
    let parents: Vec<(i32, Option<i32>)> = sqlx::query_as("SELECT id, tn_parent_id FROM documents_tag WHERE id = ANY($1) ORDER BY id")
        .bind(vec![a, b])
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(parents, vec![(a, Some(b)), (b, None)]);
    drop_db(db, DB).await;
}
