//! Database side of audit fixes in pl-accounts (the rules themselves have unit tests in `src/`):
//!
//! * PR-382/PR-383/PR-407 `sync_social_groups`: overlapping syncs leave exactly one provider
//!   state, unmanaged flags keep their value, inactive users get nothing, `false` entries of an
//!   object claim grant nothing.
//! * PR-034 password reset: of two overlapping forms with the same key exactly one succeeds.
//! * PR-375: a mixed-case stored address is found by the uniqueness check.
//! * PR-405: with closed registration two simultaneous first signups create exactly one account.
//!
//! Own throwaway database `pl_audit_accounts_test` on the reference PostgreSQL (schema from
//! `reference/schema/postgres.sql`), never `paperless`; dropped at the end. Mails go to a closed
//! local port (sending fails and is only logged).
//!
//! ```text
//! cargo test -p pl-accounts -j 2 --test audit_fixes_db -- --ignored
//! ```

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::json;
use sqlx::PgPool;
use tower::ServiceExt as _;

const DB: &str = "pl_audit_accounts_test";
const ADMIN_URL: &str = "postgres://paperless:paperless@127.0.0.1:54329/postgres";

async fn admin() -> PgPool {
    sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(ADMIN_URL).await.expect("admin connect")
}

async fn fresh_db() -> PgPool {
    let a = admin().await;
    sqlx::query(sqlx::AssertSqlSafe(&*format!("DROP DATABASE IF EXISTS {DB} WITH (FORCE)"))).execute(&a).await.expect("drop");
    sqlx::query(sqlx::AssertSqlSafe(&*format!("CREATE DATABASE {DB} TEMPLATE template0"))).execute(&a).await.expect("create");
    let url = format!("postgres://paperless:paperless@127.0.0.1:54329/{DB}");
    // load the schema on a separate connection (the dump sets search_path to '').
    let schema: String =
        include_str!("../../../reference/schema/postgres.sql").lines().filter(|l| !l.starts_with('\\')).collect::<Vec<_>>().join("\n");
    {
        use sqlx::Connection as _;
        let mut c = sqlx::PgConnection::connect(&url).await.expect("connect");
        sqlx::raw_sql(sqlx::AssertSqlSafe(&*schema)).execute(&mut c).await.expect("schema");
        c.close().await.expect("close");
    }
    sqlx::postgres::PgPoolOptions::new().max_connections(6).connect(&url).await.expect("db")
}

async fn drop_db() {
    let a = admin().await;
    let _ = sqlx::query(sqlx::AssertSqlSafe(&*format!("DROP DATABASE IF EXISTS {DB} WITH (FORCE)"))).execute(&a).await;
}

fn state(db: &PgPool, extra: &[(&str, &str)]) -> pl_core::AppState {
    let mut pairs: Vec<(String, String)> = vec![
        ("PAPERLESS_SECRET_KEY".into(), "unit-test-only-secret-key-0123456789abcdef".into()),
        ("PAPERLESS_EMAIL_HOST".into(), "127.0.0.1".into()),
        ("PAPERLESS_EMAIL_PORT".into(), "1".into()),
    ];
    pairs.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    let cfg = pl_core::Config::from_env_map(pl_core::config::Env::from_pairs(pairs)).expect("config");
    pl_core::AppState::with_pool(cfg, db.clone()).expect("state")
}

fn router(st: &pl_core::AppState) -> axum::Router {
    let mut by_path: std::collections::BTreeMap<&str, axum::routing::MethodRouter<pl_core::AppState>> = Default::default();
    for r in pl_accounts::routes() {
        let h = r.handler;
        let merged = match by_path.remove(r.path) {
            Some(p) => p.merge(h),
            None => h,
        };
        by_path.insert(r.path, merged);
    }
    let mut router = axum::Router::new();
    for (p, h) in by_path {
        router = router.route(p, h);
    }
    router.with_state(st.clone())
}

async fn ctx(st: &pl_core::AppState) -> pl_accounts::web::Ctx {
    let req = Request::builder().uri("/").header("host", "localhost").body(Body::empty()).expect("request");
    pl_accounts::web::Ctx::new(st.clone(), req).await.expect("ctx")
}

#[derive(Default, Clone)]
struct Jar(Vec<(String, String)>);

impl Jar {
    fn header(&self) -> String {
        self.0.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
    }
    fn update(&mut self, cookies: &[String]) {
        for c in cookies {
            let first = c.split(';').next().unwrap_or("");
            if let Some((k, v)) = first.split_once('=') {
                self.0.retain(|(n, _)| n != k);
                if !v.is_empty() && v != "\"\"" {
                    self.0.push((k.to_string(), v.to_string()));
                }
            }
        }
    }
}

struct Resp {
    status: StatusCode,
    location: Option<String>,
    body: String,
}

async fn send(app: &axum::Router, method: &str, path: &str, jar: &mut Jar, form: Option<&[(&str, &str)]>) -> Resp {
    let peer: std::net::SocketAddr = ([127, 0, 0, 1], 40000).into();
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost")
        .header("cookie", jar.header())
        .extension(axum::extract::ConnectInfo(peer));
    let body = match form {
        Some(f) => {
            b = b.header("content-type", "application/x-www-form-urlencoded");
            Body::from(url::form_urlencoded::Serializer::new(String::new()).extend_pairs(f.iter()).finish())
        }
        None => Body::empty(),
    };
    let r = app.clone().oneshot(b.body(body).expect("request")).await.expect("response");
    let status = r.status();
    let location = r.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
    let cookies: Vec<String> = r.headers().get_all("set-cookie").iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect();
    let bytes = axum::body::to_bytes(r.into_body(), 1 << 22).await.expect("body");
    jar.update(&cookies);
    Resp { status, location, body: String::from_utf8_lossy(&bytes).into_owned() }
}

fn csrf_from(body: &str) -> String {
    let re = regex::Regex::new(r#"name="csrfmiddlewaretoken" value="([^"]+)""#).expect("re");
    re.captures(body).map(|c| c[1].to_string()).expect("csrf token in page")
}

async fn add_user(db: &PgPool, name: &str, email: &str, pw: &str) -> i64 {
    let pw = pw.to_string();
    let enc = tokio::task::spawn_blocking(move || pl_authz::hashers::make_password(&pw)).await.expect("hash");
    let (id,): (i64,) = sqlx::query_as(
        "INSERT INTO auth_user (password, is_superuser, username, first_name, last_name, email, is_staff, is_active, date_joined) \
         VALUES ($1, false, $2, '', '', $3, false, true, now()) RETURNING id::int8",
    )
    .bind(enc)
    .bind(name)
    .bind(email)
    .fetch_one(db)
    .await
    .expect("user");
    id
}

async fn group_names(db: &PgPool, uid: i64) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT g.name::text FROM auth_user_groups ug JOIN auth_group g ON g.id = ug.group_id WHERE ug.user_id = $1 ORDER BY g.name",
    )
    .bind(uid)
    .fetch_all(db)
    .await
    .expect("groups")
}

async fn flags(db: &PgPool, uid: i64) -> (bool, bool) {
    sqlx::query_as("SELECT is_superuser, is_staff FROM auth_user WHERE id = $1").bind(uid).fetch_one(db).await.expect("flags")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the reference PostgreSQL on 127.0.0.1:54329"]
async fn audit_fixes_against_the_database() {
    let db = fresh_db().await;
    sqlx::query("INSERT INTO auth_group (name) VALUES ('a'), ('b'), ('staff'), ('admins')").execute(&db).await.expect("groups");

    // ---- PR-382: two overlapping complete syncs never end as the union of both
    let st = state(&db, &[("PAPERLESS_SOCIAL_ACCOUNT_SYNC_GROUPS", "true"), ("PAPERLESS_SOCIAL_ACCOUNT_SYNC_STAFF_GROUP", "staff")]);
    let c = ctx(&st).await;
    let uid = add_user(&db, "sso", "sso@example.invalid", "geheim-123").await;
    for round in 0..20 {
        sqlx::query("DELETE FROM auth_user_groups WHERE user_id = $1").bind(uid).execute(&db).await.expect("reset groups");
        let (ga, gb) = (json!({"groups": ["a"]}), json!({"groups": ["b"]}));
        let (r1, r2) = tokio::join!(
            pl_accounts::socialaccount::sync_social_groups(&c, uid, &ga),
            pl_accounts::socialaccount::sync_social_groups(&c, uid, &gb)
        );
        r1.expect("sync a");
        r2.expect("sync b");
        let names = group_names(&db, uid).await;
        assert!(names == ["a"] || names == ["b"], "round {round}: one complete provider state, got {names:?}");
    }

    // ---- PR-407 + PR-383: a `false` entry grants nothing and the managed staff flag follows the
    // claim; the superuser flag has no configured group and keeps the value it has in the row
    sqlx::query("UPDATE auth_user SET is_superuser = false, is_staff = true WHERE id = $1").bind(uid).execute(&db).await.expect("flags");
    pl_accounts::socialaccount::sync_social_groups(&c, uid, &json!({"groups": {"staff": false, "admins": false, "a": true}}))
        .await
        .expect("sync object claim");
    assert_eq!(group_names(&db, uid).await, ["a"]);
    assert_eq!(flags(&db, uid).await, (false, false), "superuser is not managed here, staff follows the claim");

    // ---- PR-383: a deactivated account gets neither groups nor flags
    sqlx::query("UPDATE auth_user SET is_active = false WHERE id = $1").bind(uid).execute(&db).await.expect("deactivate");
    pl_accounts::socialaccount::sync_social_groups(&c, uid, &json!({"groups": ["b", "staff"]})).await.expect("sync inactive");
    assert_eq!(group_names(&db, uid).await, ["a"]);
    assert_eq!(flags(&db, uid).await, (false, false));

    // ---- PR-375: stored mixed-case address is found by the lower-cased lookup
    let rita = add_user(&db, "rita", "Rita@Example.invalid", "alt-geheim-123").await;
    assert_eq!(pl_accounts::emailaddr::users_with_email(&c, "rita@example.invalid", None).await.expect("lookup"), 1);
    assert_eq!(pl_accounts::emailaddr::users_with_email(&c, "rita@example.invalid", Some(rita)).await.expect("lookup"), 0);

    // ---- PR-034: one reset key, two overlapping forms → exactly one success
    let app = router(&st);
    let user = pl_authz::user::load_user_by_id(&db, rita).await.expect("load").expect("user");
    let token = pl_accounts::reset::make_token(&c, &user).await.expect("token");
    let key = format!("{}-{token}", pl_accounts::flow::int_to_base36(rita));
    let mut jar = Jar::default();
    let r = send(&app, "GET", &format!("/accounts/password/reset/key/{key}/"), &mut jar, None).await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    let form_url = r.location.expect("redirect to the form");
    let page = send(&app, "GET", &form_url, &mut jar, None).await;
    assert_eq!(page.status, StatusCode::OK);
    let csrf = csrf_from(&page.body);
    let (mut j1, mut j2) = (jar.clone(), jar.clone());
    let f1 = [("csrfmiddlewaretoken", csrf.as_str()), ("password1", "Erstes-Kennwort-2031!"), ("password2", "Erstes-Kennwort-2031!")];
    let f2 = [("csrfmiddlewaretoken", csrf.as_str()), ("password1", "Zweites-Kennwort-2031!"), ("password2", "Zweites-Kennwort-2031!")];
    let (a, b) = tokio::join!(send(&app, "POST", &form_url, &mut j1, Some(&f1)), send(&app, "POST", &form_url, &mut j2, Some(&f2)));
    let wins = [&a, &b].iter().filter(|r| r.status == StatusCode::FOUND).count();
    assert_eq!(wins, 1, "exactly one reset may succeed ({} / {})", a.status, b.status);
    let stored: String =
        sqlx::query_scalar("SELECT password::text FROM auth_user WHERE id = $1").bind(rita).fetch_one(&db).await.expect("pw");
    let winner = if a.status == StatusCode::FOUND { "Erstes-Kennwort-2031!" } else { "Zweites-Kennwort-2031!" };
    assert!(pl_authz::hashers::verify_password(winner, &stored).is_correct, "the stored password is the winner's");
    // the key is used up
    let again = send(&app, "POST", &form_url, &mut jar, Some(&f1)).await;
    assert_eq!(again.status, StatusCode::OK, "a consumed key shows the bad-token page");

    // ---- PR-405: closed registration, empty installation, two simultaneous first signups
    sqlx::query("DELETE FROM account_emailaddress").execute(&db).await.expect("clear addresses");
    sqlx::query("DELETE FROM auth_user_groups").execute(&db).await.expect("clear memberships");
    sqlx::query("DELETE FROM auth_user").execute(&db).await.expect("clear users");
    // the row `first_install_locked` locks (the schema dump carries no data)
    sqlx::query("INSERT INTO django_content_type (app_label, model) SELECT 'auth', 'user' WHERE NOT EXISTS (SELECT 1 FROM django_content_type WHERE app_label = 'auth' AND model = 'user')")
        .execute(&db)
        .await
        .expect("content type");
    let (mut s1, mut s2) = (Jar::default(), Jar::default());
    let p1 = send(&app, "GET", "/accounts/signup/", &mut s1, None).await;
    let p2 = send(&app, "GET", "/accounts/signup/", &mut s2, None).await;
    let (c1, c2) = (csrf_from(&p1.body), csrf_from(&p2.body));
    let u1 = [
        ("csrfmiddlewaretoken", c1.as_str()),
        ("username", "erste"),
        ("password1", "Erstes-Kennwort-2031!"),
        ("password2", "Erstes-Kennwort-2031!"),
    ];
    let u2 = [
        ("csrfmiddlewaretoken", c2.as_str()),
        ("username", "zweite"),
        ("password1", "Zweites-Kennwort-2031!"),
        ("password2", "Zweites-Kennwort-2031!"),
    ];
    let (a, b) = tokio::join!(
        send(&app, "POST", "/accounts/signup/", &mut s1, Some(&u1)),
        send(&app, "POST", "/accounts/signup/", &mut s2, Some(&u2))
    );
    let created: Vec<(String, bool)> =
        sqlx::query_as("SELECT username::text, is_superuser FROM auth_user ORDER BY id").fetch_all(&db).await.expect("users");
    assert_eq!(created.len(), 1, "exactly one account ({} / {}): {created:?}", a.status, b.status);
    assert!(created[0].1, "the one account is the administrator");
    let (redirects, closed) =
        ([&a, &b].iter().filter(|r| r.status == StatusCode::FOUND).count(), [&a, &b].iter().filter(|r| r.status == StatusCode::OK).count());
    assert_eq!((redirects, closed), (1, 1), "one signup completes, the other gets the closed-registration page");

    db.close().await;
    drop_db().await;
}
