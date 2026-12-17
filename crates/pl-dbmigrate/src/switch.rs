//! Switchover from paperless-ngx in one step (package Z1, docs/user/migration.md):
//!
//! `paperrust-migrate-db switch --from <export|folder|URL> [--media <MEDIA_ROOT>] --target <PG-URL>`
//!
//! 1. Detect the source ([`crate::detect`]): export (folder/ZIP) → import with
//!    `paperrust manage migrate` + `manage document_importer`; data folder with SQLite or
//!    database URL → check migration state (exactly v3.4.2, otherwise explanation of the export route) →
//!    database move ([`crate::migrate`]) → copy media folder without overwriting.
//! 2. Verification report ([`crate::verify`]): JSON + text + HTML in the report folder.
//!
//! `--dry-run` only checks (read source, conversion, files), `verify` compares a switchover that has already
//! happened (also with a sample via the API of the running server). The source is never
//! changed.

use crate::detect::{self, Detection};
use crate::export::{DocRow, ExportSource};
use crate::migrate::{self, Mode, Options};
use crate::report::Report as DbReport;
use crate::source::{Source, redact};
use crate::value::{NulPolicy, Policy, Utf8Policy};
use crate::verify::{self, Counts, Files, Level, Pending, Report};
use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    Switch,
    DryRun,
    Verify,
    Detect,
}

#[derive(Debug, Clone)]
pub struct SwitchOptions {
    pub cmd: Cmd,
    pub from: String,
    pub media: Option<PathBuf>,
    pub target: Option<String>,
    pub target_media: Option<PathBuf>,
    pub report_dir: PathBuf,
    pub api_url: Option<String>,
    pub api_token: Option<String>,
    pub api_temp_token: bool,
    pub sample: usize,
    pub download: bool,
    pub paperrust: Option<PathBuf>,
    pub threads: usize,
    pub quiet: bool,
    pub policy: Policy,
    pub skip_unknown_tables: bool,
    /// no backup before catching up in place (same database)
    pub no_backup: bool,
    /// Folder for the backup (default: report folder)
    pub backup_dir: Option<PathBuf>,
}

pub const USAGE: &str = "\
paperrust-migrate-db switch – von paperless-ngx umsteigen (ein Schritt, mit Prüfbericht)

Aufruf:
  paperrust-migrate-db switch  --from <QUELLE> [--media <ORDNER>] [--target <PG-URL>] [Optionen]
  paperrust-migrate-db switch  --dry-run --from <QUELLE> …   nur prüfen, nichts schreiben
  paperrust-migrate-db verify  --from <QUELLE> --target <PG-URL> --target-media <ORDNER> [--api-url …]
  paperrust-migrate-db detect  --from <QUELLE>                Quelle erkennen (JSON)

QUELLE (wird erkannt, nur gelesen):
  Export-Ordner mit manifest.json oder Export-ZIP (document_exporter, jede neuere Version)
  Datenordner mit db.sqlite3 (bzw. paperless-Ordner mit data/ und media/) oder die SQLite-Datei
  Datenbank-URL: sqlite:///…, postgres://…, mysql://…, mariadb://…  (paperless-ngx 3.0.0 bis 3.4.2;
                 ältere Stände ab 3.0 werden beim Umstieg selbst nachgeholt)

Optionen:
  --media <ORDNER>        Medienordner der Quelle (MEDIA_ROOT); bei SQLite-Ordnern automatisch
  --target <PG-URL>       Ziel-Datenbank (leer); sonst PAPERRUST_MIGRATE_TARGET oder PAPERRUST_DB*
  --target-media <ORDNER> Medienordner des Ziels; Standard: PAPERRUST_MEDIA_ROOT, beim Datenbank-
                          Umzug sonst derselbe Ordner wie die Quelle (Docker: gleiches Volume)
  --report-dir <ORDNER>   Bericht umstieg-bericht.{json,txt,html}; Standard: <DATA_DIR>/umstieg bzw. .
  --api-url <URL>         Stichprobe über API v1 des laufenden PaperRust (z. B. http://127.0.0.1:8000);
                          zu einem anderen Rechner nur über https:// (der Token wird mitgeschickt)
  --api-token <TOKEN>     API-Token (oder PAPERRUST_MIGRATE_API_TOKEN)
  --api-temp-token        für die Stichprobe kurz einen Token für einen Superuser ohne Token anlegen
                          und danach löschen (bestehende Tokens werden nicht verwendet)
  --sample <N>            Stichprobengröße (Standard 10, 0 = aus)
  --no-download           Stichprobe ohne Herunterladen der Originale
  --paperrust <PROGRAMM>  paperrust-Programm für den Export-Import (Standard: daneben bzw. PATH)
  --threads <N>           parallele Prüfsummen-Leser (Standard 4)
  --nul …, --invalid-utf8 …, --skip-unknown-tables   wie beim Datenbank-Umzug
  --backup-dir <ORDNER>   wohin die Sicherung (pg_dump) vor Änderungen an der bestehenden Datenbank
                          geht (nur wenn Quelle = Ziel und die Quelle älter ist); Standard: Berichtsordner
  --no-backup             diese Sicherung auslassen (nur, wenn schon selbst gesichert)
  --quiet

Exit-Code: 0 = OK, 3 = WARN (Hinweise), 1 = FAIL, 2 = falscher Aufruf.
";

fn env_var(get: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    get(&format!("PAPERRUST_{name}")).or_else(|| get(&format!("PAPERLESS_{name}"))).filter(|s| !s.is_empty())
}

pub fn parse(cmd: &str, args: &[String], get: &dyn Fn(&str) -> Option<String>) -> Result<SwitchOptions, String> {
    let mut o = SwitchOptions {
        cmd: match cmd {
            "switch" => Cmd::Switch,
            "verify" => Cmd::Verify,
            "detect" => Cmd::Detect,
            c => return Err(format!("unbekannter Befehl {c}")),
        },
        from: String::new(),
        media: None,
        target: None,
        target_media: None,
        report_dir: PathBuf::new(),
        api_url: None,
        api_token: env_var(get, "MIGRATE_API_TOKEN"),
        api_temp_token: false,
        sample: 10,
        download: true,
        paperrust: None,
        threads: 4,
        quiet: false,
        policy: Policy { nul: NulPolicy::Fail, utf8: Utf8Policy::Fail },
        skip_unknown_tables: false,
        no_backup: false,
        backup_dir: None,
    };
    let mut from = None;
    let mut report_dir = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |n: &str| it.next().cloned().ok_or_else(|| format!("{n} braucht einen Wert"));
        match a.as_str() {
            "--from" | "--source" => from = Some(val(a)?),
            "--media" => o.media = Some(PathBuf::from(val(a)?)),
            "--target" => o.target = Some(val(a)?),
            "--target-media" => o.target_media = Some(PathBuf::from(val(a)?)),
            "--report-dir" => report_dir = Some(PathBuf::from(val(a)?)),
            "--api-url" => o.api_url = Some(val(a)?),
            "--api-token" => o.api_token = Some(val(a)?),
            "--api-temp-token" => o.api_temp_token = true,
            "--sample" => o.sample = val(a)?.parse().map_err(|_| "--sample: Zahl erwartet")?,
            "--no-download" => o.download = false,
            "--paperrust" => o.paperrust = Some(PathBuf::from(val(a)?)),
            "--threads" => o.threads = val(a)?.parse::<usize>().map_err(|_| "--threads: Zahl erwartet")?.clamp(1, 64),
            "--dry-run" if o.cmd == Cmd::Switch => o.cmd = Cmd::DryRun,
            "--quiet" => o.quiet = true,
            "--skip-unknown-tables" => o.skip_unknown_tables = true,
            "--no-backup" => o.no_backup = true,
            "--backup-dir" => o.backup_dir = Some(PathBuf::from(val(a)?)),
            "--nul" => {
                o.policy.nul = match val(a)?.as_str() {
                    "fail" => NulPolicy::Fail,
                    "replace" => NulPolicy::Replace,
                    "strip" => NulPolicy::Strip,
                    v => return Err(format!("--nul: unbekannter Wert {v}")),
                }
            }
            "--invalid-utf8" => {
                o.policy.utf8 = match val(a)?.as_str() {
                    "fail" => Utf8Policy::Fail,
                    "replace" => Utf8Policy::Replace,
                    v => return Err(format!("--invalid-utf8: unbekannter Wert {v}")),
                }
            }
            "-h" | "--help" => return Err(String::new()),
            x => return Err(format!("unbekannte Option {x}")),
        }
    }
    o.from = from.or_else(|| env_var(get, "MIGRATE_SOURCE")).ok_or("--from fehlt (Export, Datenordner oder Datenbank-URL)")?;
    o.target = o.target.or_else(|| env_var(get, "MIGRATE_TARGET")).or_else(|| detect::target_from_env(|k| get(k)));
    if let Some(t) = &o.target
        && !(t.starts_with("postgres://") || t.starts_with("postgresql://"))
    {
        return Err("--target muss eine PostgreSQL-URL sein (postgres://…)".into());
    }
    if matches!(o.cmd, Cmd::Switch | Cmd::Verify) && o.target.is_none() {
        return Err("Ziel fehlt: --target postgres://… (oder PAPERRUST_DBHOST/… bzw. PAPERRUST_MIGRATE_TARGET)".into());
    }
    if o.api_url.is_some() && o.api_token.is_none() && !o.api_temp_token {
        return Err("--api-url braucht --api-token, PAPERRUST_MIGRATE_API_TOKEN oder --api-temp-token".into());
    }
    // the token is only sent over TLS or to this machine (audit PR-371)
    if let Some(u) = &o.api_url {
        crate::api::check_api_url(u)?;
    }
    if o.target_media.is_none() {
        o.target_media = env_var(get, "MEDIA_ROOT").map(PathBuf::from);
    }
    o.report_dir =
        report_dir.or_else(|| env_var(get, "DATA_DIR").map(|d| PathBuf::from(d).join("umstieg"))).unwrap_or_else(|| PathBuf::from("."));
    Ok(o)
}

fn step(rep: &mut Report, quiet: bool, level: Level, name: &str, msg: impl Into<String>) {
    let msg = msg.into();
    if !quiet {
        eprintln!("[{:<4}] {name}: {msg}", level.as_str());
    }
    rep.step(level, name, msg);
}

/// Copy a folder recursively, existing target files of the same size are kept (no
/// overwriting), symlinks are skipped. Returns: (copied or replaced, already present).
#[cfg(test)]
pub fn copy_tree(from: &Path, to: &Path) -> std::io::Result<(u64, u64)> {
    crate::assist::copy_tree_progress(from, to, 0, true).map(|s| (s.copied + s.replaced, s.kept))
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// Environment for `paperrust manage …` from the target URL. The child process must connect with
/// exactly the settings the direct check of the target used (audit PR-377): password and TLS
/// parameters (`sslmode`, `sslrootcert`, `sslcert`, `sslkey`) come from the URL and, where the URL
/// leaves them open, from the `PG*` variables the database driver falls back to (`get`).
pub fn manage_env(target: &str, media: Option<&Path>, get: &dyn Fn(&str) -> Option<String>) -> Result<Vec<(String, String)>> {
    let u = url::Url::parse(target).context("Ziel-URL ungültig")?;
    let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
    // like the driver: of repeated parameters the last one counts
    let q =
        |names: &[&str]| u.query_pairs().filter(|(k, v)| names.contains(&k.as_ref()) && !v.is_empty()).last().map(|(_, v)| v.into_owned());
    let pg = |name: &str| get(name).filter(|v| !v.is_empty());
    let pass = q(&["password"]).or_else(|| u.password().map(dec)).or_else(|| pg("PGPASSWORD")).unwrap_or_default();
    let mut env = vec![
        ("PAPERLESS_DBENGINE".to_string(), "postgresql".to_string()),
        ("PAPERLESS_DBHOST".into(), u.host_str().unwrap_or("localhost").trim_matches(['[', ']']).to_string()),
        ("PAPERLESS_DBPORT".into(), u.port().unwrap_or(5432).to_string()),
        ("PAPERLESS_DBNAME".into(), dec(u.path().trim_start_matches('/'))),
        ("PAPERLESS_DBUSER".into(), dec(u.username())),
        ("PAPERLESS_DBPASS".into(), pass),
        // always set: an inherited or default mode of the child must not differ from the check
        ("PAPERLESS_DBSSLMODE".into(), q(&["sslmode", "ssl-mode"]).or_else(|| pg("PGSSLMODE")).unwrap_or_else(|| "prefer".into())),
    ];
    let tls: [(&[&str], &str, &str); 3] = [
        (&["sslrootcert", "ssl-root-cert", "ssl-ca"], "PGSSLROOTCERT", "PAPERLESS_DBSSLROOTCERT"),
        (&["sslcert", "ssl-cert"], "PGSSLCERT", "PAPERLESS_DBSSLCERT"),
        (&["sslkey", "ssl-key"], "PGSSLKEY", "PAPERLESS_DBSSLKEY"),
    ];
    for (names, pgvar, var) in tls {
        if let Some(v) = q(names).or_else(|| pg(pgvar)) {
            env.push((var.into(), v));
        }
    }
    if let Some(m) = media {
        env.push(("PAPERLESS_MEDIA_ROOT".into(), m.display().to_string()));
    }
    Ok(env)
}

/// Inherited database settings (every prefix the server accepts, including `PAPERLESS_DB_OPTIONS`
/// and the TLS variables) are removed before the values from the target URL are set, so that
/// nothing foreign changes the connection of the child process (audit PR-377).
fn inherited_db_var(name: &str) -> bool {
    ["PAPERRUST_DB", "PAPERLESS_DB", "PAPERLESS_RS_DB"].iter().any(|p| name.starts_with(p))
        || matches!(name, "PAPERRUST_MEDIA_ROOT" | "PAPERLESS_RS_MEDIA_ROOT")
}

fn paperrust_bin(o: &SwitchOptions) -> PathBuf {
    if let Some(p) = &o.paperrust {
        return p.clone();
    }
    let name = format!("paperrust{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(&name)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

async fn run_manage(o: &SwitchOptions, target: &str, args: &[&str]) -> Result<()> {
    let bin = paperrust_bin(o);
    let mut c = tokio::process::Command::new(&bin);
    c.arg("manage").args(args);
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(inherited_db_var) {
            c.env_remove(k);
        }
    }
    for (k, v) in manage_env(target, o.target_media.as_deref(), &|k| std::env::var(k).ok())? {
        c.env(k, v);
    }
    c.stdin(std::process::Stdio::null());
    if o.quiet {
        c.stdout(std::process::Stdio::null());
    }
    let st = c.status().await.with_context(|| format!("{} lässt sich nicht starten (--paperrust angeben)", bin.display()))?;
    if !st.success() {
        bail!("paperrust manage {} fehlgeschlagen ({st})", args.join(" "));
    }
    Ok(())
}

/// What was read from the source.
struct SourceData {
    counts: Counts,
    docs: Vec<DocRow>,
}

async fn read_db(url: &str) -> Result<SourceData> {
    let mut src = Source::connect(url).await?;
    let r = async {
        let counts = verify::db_counts(&mut src).await?;
        let docs = verify::db_docs(&mut src).await?;
        Ok(SourceData { counts, docs })
    }
    .await;
    src.close().await;
    r
}

/// Migration state of the source.
enum SchemaState {
    /// exactly v3.4.2 (or newer with known migrations, see `schema::KNOWN_NEWER`)
    Current(Vec<(String, String)>),
    /// older, can be caught up (v2.20, v3.0.0 … v3.4.1)
    CatchUp(crate::catchup::Plan),
    /// cannot be adopted (with explanation)
    Fail(String),
}

async fn schema_check(url: &str) -> Result<SchemaState> {
    let mut src = Source::connect(url).await?;
    let r = async {
        if !src.tables().await?.contains("django_migrations") {
            return Ok(SchemaState::Fail("keine Tabelle django_migrations – ist das eine paperless-ngx-Datenbank?".to_string()));
        }
        let mc = crate::schema::check_migrations(&src.migrations().await?);
        if mc.ok() {
            return Ok(SchemaState::Current(mc.newer));
        }
        Ok(match crate::catchup::plan(&mc) {
            Ok(p) if p.is_v2() => match crate::catchup::precheck_v2(&mut src).await? {
                Some(msg) => SchemaState::Fail(msg),
                None => SchemaState::CatchUp(p),
            },
            Ok(p) => SchemaState::CatchUp(p),
            Err(msg) => SchemaState::Fail(msg),
        })
    }
    .await;
    src.close().await;
    r
}

/// Target reachable? Returns the PostgreSQL version.
async fn target_ping(url: &str) -> Result<String> {
    let mut c = migrate::connect_target(url).await?;
    let v: String = sqlx::query_scalar("SELECT current_setting('server_version')").fetch_one(&mut c).await?;
    let _ = sqlx::Connection::close(c).await;
    Ok(v)
}

/// Catch up missing migrations in place (source = target), backup first.
async fn catch_up_in_place(
    o: &SwitchOptions,
    rep: &mut Report,
    url: &str,
    plan: &crate::catchup::Plan,
    media: Option<&Path>,
) -> Result<bool> {
    let q = o.quiet;
    if o.no_backup {
        step(rep, q, Level::Warn, "Sicherung", "ausgelassen (--no-backup) – Sie haben selbst gesichert");
    } else {
        // 1. pg_dump file (if the program is there), 2. otherwise copy of the database on the server
        let get = |k: &str| std::env::var(k).ok();
        let mut why: Vec<String> = Vec::new();
        let mut done = false;
        if let Some(pg_dump) = crate::assist::find_pg_dump(&get) {
            let dir = o.backup_dir.clone().unwrap_or_else(|| o.report_dir.clone());
            if !q {
                eprintln!("[....] Sicherung der Datenbank mit pg_dump …");
            }
            match crate::assist::pg_dump_backup(&pg_dump, url, &dir).await {
                Ok(f) => {
                    rep.changed.push(format!("Sicherungsdatei geschrieben: {}", f.display()));
                    step(
                        rep,
                        q,
                        Level::Ok,
                        "Sicherung",
                        format!(
                            "{} ({}); zurückspielen mit pg_restore --clean",
                            f.display(),
                            crate::assist::human(std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0))
                        ),
                    );
                    done = true;
                }
                Err(e) => why.push(format!("{e:#}")),
            }
        } else {
            why.push("pg_dump nicht gefunden".into());
        }
        if !done {
            if !q {
                eprintln!("[....] Sicherung als Kopie der Datenbank auf dem Server …");
            }
            match crate::assist::template_copy(url).await {
                Ok(name) => {
                    rep.changed.push(format!("Sicherungskopie der Datenbank auf dem Server angelegt: {name}"));
                    step(
                        rep,
                        q,
                        Level::Ok,
                        "Sicherung",
                        format!(
                            "vollständige Kopie der Datenbank auf dem Server: {name} (zurück: diese Datenbank statt der alten verwenden)"
                        ),
                    );
                    done = true;
                }
                Err(e) => why.push(format!("{e:#}")),
            }
        }
        if !done {
            step(
                rep,
                q,
                Level::Fail,
                "Sicherung",
                format!(
                    "Die bestehende Datenbank würde verändert (nachholen), aber PaperRust konnte nicht selbst sichern ({}). \
                     Nichts verändert. Bitte selbst sichern (Docker: `docker compose exec db pg_dump -U paperless -Fc paperless \
                     > vorher.pgdump`) und dann mit --no-backup erneut starten.",
                    why.join("; ")
                ),
            );
            return Ok(false);
        }
    }
    let mut c = migrate::connect_target(url).await?;
    if !q && plan.is_v2() {
        eprintln!("[....] Umbau paperless-ngx 2.x → {} ({} Schritte, SHA-256 aller Dateien) …", crate::schema::VERSION, plan.steps.len());
    }
    let last = crate::catchup::last_recorded(plan);
    rep.pending = last.clone().map(|(app, name)| Pending::CatchUp { app, name });
    let r = crate::catchup::apply_in_place(&mut c, plan, media).await;
    let _ = sqlx::Connection::close(c).await;
    let changed = format!("bestehende Datenbank (Quelle = Ziel) auf den Stand von paperless-ngx {} umgebaut", crate::schema::VERSION);
    match r {
        Ok(applied) => {
            rep.pending = None;
            rep.changed.push(changed);
            step(
                rep,
                q,
                Level::Ok,
                "Nachholen",
                format!(
                    "{} Änderung(en) bis paperless-ngx {} übernommen: {}",
                    applied.done.len(),
                    crate::schema::VERSION,
                    applied.done.join(", ")
                ),
            );
            for n in applied.notes {
                step(rep, q, Level::Warn, "Nachholen", n);
            }
            Ok(true)
        }
        Err(e) => {
            // "rolled back" only when that was found; a COMMIT may have arrived although the
            // client saw an error (audit PR-376)
            let state = match &last {
                Some((app, name)) => catchup_committed(url, app, name).await,
                None => Some(false),
            };
            rep.pending = None;
            match state {
                Some(false) => {
                    step(rep, q, Level::Fail, "Nachholen", format!("{e:#} – geprüft: zurückgerollt, Datenbank unverändert"));
                    Ok(false)
                }
                Some(true) => {
                    rep.changed.push(changed);
                    step(
                        rep,
                        q,
                        Level::Warn,
                        "Nachholen",
                        format!(
                            "beim Abschluss meldete die Verbindung einen Fehler ({e:#}); geprüft: die Änderungen sind vollständig festgeschrieben"
                        ),
                    );
                    Ok(true)
                }
                None => {
                    step(
                        rep,
                        q,
                        Level::Fail,
                        "Nachholen",
                        format!(
                            "{e:#} – Ausgang unbekannt: die Datenbank ließ sich danach nicht prüfen, die Änderungen können \
                             festgeschrieben sein oder nicht. Vor einem neuen Versuch mit `switch --dry-run` den Stand feststellen"
                        ),
                    );
                    Ok(false)
                }
            }
        }
    }
}

/// Was the in-place catch-up committed? `None` = could not be looked up.
async fn catchup_committed(url: &str, app: &str, name: &str) -> Option<bool> {
    tokio::time::timeout(std::time::Duration::from_secs(20), crate::catchup::committed(url, app, name)).await.ok().and_then(Result::ok)
}

/// What a run that ended early has changed and what is unknown (audit PR-376): durable changes so
/// far, and for an operation that was under way its outcome as looked up now. `interrupted`:
/// ended by Ctrl+C (also names the last completed step). Empty if nothing was changed.
async fn abort_note(o: &SwitchOptions, rep: &Report, interrupted: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if interrupted {
        match rep.steps.iter().rev().find(|s| s.level != Level::Fail) {
            Some(s) => parts.push(format!("Zuletzt abgeschlossen: „{}“.", s.name)),
            None => parts.push("Noch kein Schritt abgeschlossen.".into()),
        }
    }
    if !rep.changed.is_empty() {
        parts.push(format!("Bereits dauerhaft geändert: {}.", rep.changed.join("; ")));
    } else if interrupted && rep.pending.is_none() {
        parts.push("Bis dahin wurde nichts geändert (nur gelesen).".into());
    }
    let target = o.target.as_deref();
    match &rep.pending {
        None => {}
        Some(Pending::Schema) => parts.push(
            "Beim Anlegen des Ziel-Schemas (paperrust manage migrate) beendet: die Ziel-Datenbank kann bereits Tabellen enthalten.".into(),
        ),
        Some(Pending::Import) => parts.push(
            "Während des Imports (document_importer) beendet: Ziel-Datenbank und Ziel-Medienordner können teilweise befüllt sein; \
             vor einem neuen Versuch die Ziel-Datenbank neu und leer anlegen."
                .into(),
        ),
        Some(Pending::DbMove) => parts.push(format!(
            "Während des Datenbank-Umzugs beendet. {}",
            match target {
                Some(t) => migrate::target_state_after_failure(t, migrate::WriteStart::Unknown).await,
                None => migrate::TargetState::Unknown,
            }
            .text()
        )),
        Some(Pending::CatchUp { app, name }) => parts.push(
            match match target {
                Some(t) => catchup_committed(t, app, name).await,
                None => None,
            } {
                Some(true) => "Nachholen: geprüft – die Änderungen an der bestehenden Datenbank sind vollständig festgeschrieben.",
                Some(false) => "Nachholen: geprüft – zum Zeitpunkt der Prüfung war nichts festgeschrieben, die Datenbank ist unverändert.",
                None => {
                    "Ausgang des Nachholens unbekannt (Datenbank nicht erreichbar): die bestehende Datenbank kann geändert sein oder nicht."
                }
            }
            .into(),
        ),
        Some(Pending::MediaCopy) => parts.push(
            "Während des Kopierens der Dateien beendet: ein Teil liegt schon im Ziel-Medienordner (unfertige Dateien heißen \
             .<Zufall>.paperrust-part und können gelöscht werden). Ein neuer Kopierlauf behält gleiche Dateien und ersetzt abweichende."
                .into(),
        ),
    }
    if rep.pending.is_some() || !rep.changed.is_empty() {
        parts.push(
            "Vor einem neuen Versuch den Stand feststellen: `paperrust-migrate-db switch --dry-run …` (Datenbank) bzw. `verify …` \
             (Datenbank und Dateien)."
                .into(),
        );
    }
    parts.join(" ")
}

fn new_report(o: &SwitchOptions) -> Report {
    Report {
        tool_version: env!("CARGO_PKG_VERSION").into(),
        mode: match o.cmd {
            Cmd::Switch => "switch",
            Cmd::DryRun => "dry-run",
            Cmd::Verify => "verify",
            Cmd::Detect => "detect",
        }
        .into(),
        started: chrono::Utc::now().to_rfc3339(),
        target: o.target.as_deref().map(redact),
        ..Default::default()
    }
}

fn close_report(rep: &mut Report, t0: Instant) {
    rep.finished = chrono::Utc::now().to_rfc3339();
    rep.duration_s = t0.elapsed().as_secs_f64();
    rep.finish();
}

#[cfg(test)]
pub async fn run(o: &SwitchOptions) -> Report {
    let mut rep = new_report(o);
    let mut token = None;
    run_into(o, &mut rep, &mut token, Instant::now()).await;
    rep
}

/// The whole run. Report and temporary API token live at the caller, so that an interruption
/// (Ctrl+C drops this future) still knows what was done and can remove the token.
async fn run_into(o: &SwitchOptions, rep: &mut Report, token: &mut Option<crate::api::TempToken>, t0: Instant) {
    if let Err(e) = run_inner(o, rep, token).await {
        let note = abort_note(o, rep, false).await;
        rep.pending = None;
        step(rep, o.quiet, Level::Fail, "Abbruch", if note.is_empty() { format!("{e:#}") } else { format!("{e:#} – {note}") });
    }
    close_report(rep, t0);
    if matches!(o.cmd, Cmd::Switch) && rep.verdict() != Level::Fail {
        let dir = search_index_dir(&|k| std::env::var(k).ok());
        let r = mark_search_index_for_rebuild(&dir.path);
        apply_index_marker_result(rep, o.quiet, &dir, r);
    }
}

/// Index folder of the PaperRust instance on this machine.
struct IndexDir {
    path: PathBuf,
    /// the data folder is set in the environment of this tool; `false` = only the built-in
    /// default relative to the working directory, the real folder of the server is not known
    explicit: bool,
}

/// The server keeps its search index in `<DATA_DIR>/index` (pl-core `Config::index_dir`; there is
/// no separate index setting, `PAPERLESS_INDEX_DIR` is not read by the server) with
/// `DATA_DIR` = `PAPERRUST_/PAPERLESS_DATA_DIR`, else `<PAPERRUST_BASE_DIR>/data`, else `./data`.
/// Audit PR-449: the marker must go where the server looks, not to a guessed folder.
fn search_index_dir(get: &dyn Fn(&str) -> Option<String>) -> IndexDir {
    let var = |n: &str| {
        ["PAPERRUST_", "PAPERLESS_", "PAPERLESS_RS_"].iter().find_map(|p| get(&format!("{p}{n}")).filter(|v| !v.trim().is_empty()))
    };
    match (var("DATA_DIR"), var("BASE_DIR")) {
        (Some(d), _) => IndexDir { path: PathBuf::from(d).join("index"), explicit: true },
        (None, Some(b)) => IndexDir { path: PathBuf::from(b).join("data").join("index"), explicit: true },
        (None, None) => IndexDir { path: PathBuf::from("data").join("index"), explicit: false },
    }
}

/// After a successful switch the search index must be rebuilt from the new database: leave the
/// rebuild marker (`pl_search::schema::REBUILD_MARKER`, ".rebuilding") in the index folder, the next
/// PaperRust start then rebuilds (`document_index reindex --if-needed`). Only if the folder exists
/// on this machine. Returns the marker path when written, `None` when there is no index folder.
fn mark_search_index_for_rebuild(dir: &Path) -> std::io::Result<Option<PathBuf>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let marker = dir.join(".rebuilding");
    std::fs::write(&marker, b"")?;
    Ok(Some(marker))
}

/// The outcome of the marker is always in the report. A marker that cannot be written (review
/// finding 9) and an index folder that cannot be determined (audit PR-449) are a WARN "rebuild
/// pending"; the verdict is recomputed.
fn apply_index_marker_result(rep: &mut Report, quiet: bool, dir: &IndexDir, r: std::io::Result<Option<PathBuf>>) {
    const HOW: &str = "nach dem Start bitte `paperrust manage document_index reindex` ausführen, sonst fehlen Suchergebnisse bzw. \
                       zeigt die Suche alte Treffer";
    match r {
        Ok(Some(marker)) => step(
            rep,
            quiet,
            Level::Info,
            "Suchindex",
            format!("zum Neuaufbau markiert ({}) – der nächste Start baut ihn aus der neuen Datenbank auf", marker.display()),
        ),
        Ok(None) if dir.explicit => step(
            rep,
            quiet,
            Level::Info,
            "Suchindex",
            format!(
                "unter {} gibt es noch keinen Suchindex – nichts zu markieren, er wird aus der neuen Datenbank aufgebaut",
                dir.path.display()
            ),
        ),
        Ok(None) => step(
            rep,
            quiet,
            Level::Warn,
            "Suchindex",
            format!(
                "Neuaufbau des Suchindex steht aus: der Indexordner von PaperRust ließ sich hier nicht feststellen (kein \
                 PAPERRUST_DATA_DIR in der Umgebung dieses Werkzeugs, {} gibt es nicht) – falls PaperRust schon einen Suchindex \
                 hat, {HOW}",
                dir.path.display()
            ),
        ),
        Err(e) => step(
            rep,
            quiet,
            Level::Warn,
            "Suchindex",
            format!("Neuaufbau des Suchindex steht aus: Markierung in {} nicht geschrieben ({e}) – {HOW}", dir.path.display()),
        ),
    }
    rep.finish();
}

async fn run_inner(o: &SwitchOptions, rep: &mut Report, live_token: &mut Option<crate::api::TempToken>) -> Result<()> {
    let q = o.quiet;
    // ---- 1. Detect the source ----------------------------------------------------------------
    let mut det: Detection = detect::detect(&o.from, o.media.as_deref())?;
    // Same database (Docker: only the image swapped): media folder of the source = that of the target
    if det.media.is_none()
        && let (Some(u), Some(t)) = (&det.url, &o.target)
        && detect::same_database(u, t)
    {
        det.media = o.target_media.clone();
    }
    rep.source_kind = det.kind.as_str().into();
    rep.source_label = det.kind.label().into();
    rep.source = match (&det.export, &det.url) {
        (Some(p), _) => p.display().to_string(),
        (_, Some(u)) => redact(u),
        _ => String::new(),
    };
    rep.source_media = det.media.as_ref().map(|p| p.display().to_string());
    step(rep, q, Level::Ok, "Quelle erkannt", format!("{} – {}", det.kind.label(), rep.source));
    for n in &det.notes {
        step(rep, q, Level::Info, "Hinweis", n.clone());
    }

    // ---- 2. Read the source (read-only) ------------------------------------------------------
    let export = match &det.export {
        Some(p) => Some(ExportSource::open(p)?),
        None => None,
    };
    let mut catchup: Option<crate::catchup::Plan> = None;
    let src = if let Some(exp) = &export {
        // bounded read; oversized metadata ends the run with a regular message (audit PR-025)
        rep.source_version = exp.metadata_version()?;
        if exp.is_v1_export() {
            step(
                rep,
                q,
                Level::Fail,
                "Version",
                format!(
                    "Export aus paperless-ngx 1.x ({}) lässt sich nicht übernehmen: er enthält Felder, die es seit                      paperless-ngx 2.0 nicht mehr gibt (auch paperless-ngx {} lehnt ihn ab). Nichts verändert. Weg:                      paperless-ngx zuerst auf 2.20 aktualisieren und einmal starten, dann direkt über die Datenbank                      umsteigen oder neu exportieren (docs/user/umstieg.md).",
                    rep.source_version.as_deref().unwrap_or("ohne Versionsangabe"),
                    crate::schema::VERSION
                ),
            );
            return Ok(());
        }
        match rep.source_version.as_deref() {
            Some(v) if v.trim_start_matches('v') == crate::schema::VERSION => {
                step(rep, q, Level::Ok, "Version", format!("Export aus paperless-ngx {v}"))
            }
            Some(v) if v.trim_start_matches('v').starts_with("3.") => step(
                rep,
                q,
                Level::Info,
                "Version",
                format!(
                    "Export aus paperless-ngx {v} (PaperRust entspricht {}); der Import liest ihn, der Bericht zeigt jede Abweichung",
                    crate::schema::VERSION
                ),
            ),
            Some(v) => step(
                rep,
                q,
                Level::Warn,
                "Version",
                format!(
                    "Export aus paperless-ngx {v} – nicht {}; der Import wird versucht, Ergebnis genau prüfen (empfohlen: paperless-ngx vorher aktualisieren)",
                    crate::schema::VERSION
                ),
            ),
            None => step(rep, q, Level::Warn, "Version", "Export ohne metadata.json – Version unbekannt (sehr alter Export?)"),
        }
        let sum = exp.summarize()?;
        step(rep, q, Level::Ok, "Manifest gelesen", format!("{} Manifest-Datei(en), {} Dokumente", sum.manifests.len(), sum.docs.len()));
        SourceData { counts: verify::export_counts(&sum), docs: sum.docs }
    } else {
        let url = det.url.as_deref().ok_or_else(|| anyhow!("Quelle ohne URL"))?;
        match schema_check(url).await? {
            SchemaState::Current(newer) if newer.is_empty() => {
                rep.source_version = Some(crate::schema::VERSION.into());
                step(rep, q, Level::Ok, "Schema", format!("Migrationsstand entspricht paperless-ngx {}", crate::schema::VERSION));
            }
            SchemaState::Current(newer) => {
                rep.source_version = Some(format!("neuer als {}", crate::schema::VERSION));
                step(
                    rep,
                    q,
                    Level::Info,
                    "Schema",
                    format!(
                        "neuere paperless-ngx-Version als {} mit bekannten Änderungen ({}) – wird so übernommen \
                         (Tags ohne die alten treenode-Spalten, Notizen mit Format plain/markdown – wie PaperRust selbst)",
                        crate::schema::VERSION,
                        newer.iter().map(|(a, n)| format!("{a}.{n}")).collect::<Vec<_>>().join(", ")
                    ),
                );
            }
            SchemaState::CatchUp(p) => {
                let v = crate::catchup::guess_version(&p);
                rep.source_version = Some(v.into());
                step(
                    rep,
                    q,
                    Level::Info,
                    "Schema",
                    format!(
                        "ältere Version (etwa paperless-ngx {v}) – {} Änderung(en) bis {} holt PaperRust selbst nach: {}",
                        p.steps.len(),
                        crate::schema::VERSION,
                        p.names().join(", ")
                    ),
                );
                catchup = Some(p);
            }
            SchemaState::Fail(msg) => {
                step(rep, q, Level::Fail, "Schema", msg);
                return Ok(());
            }
        }
        let d = read_db(url).await?;
        step(rep, q, Level::Ok, "Quelle gelesen", format!("{} Dokumente", d.docs.len()));
        d
    };

    // Files of the source
    let src_files = match (&export, &det.media) {
        (Some(exp), _) => Some(verify::check_files(&Files::Export(exp), &src.docs, o.threads)),
        (None, Some(m)) => Some(verify::check_files(&Files::Media(m), &src.docs, o.threads)),
        (None, None) => None,
    };
    if let Some(f) = &src_files {
        let level = if f.problems.is_empty() { Level::Ok } else { Level::Warn };
        step(
            rep,
            q,
            level,
            "Dateien der Quelle",
            format!("{} geprüft, {} Befund(e)", f.originals + f.archives + f.thumbnails, f.problems.len()),
        );
    }
    rep.source_files = src_files;

    let same_db = matches!((&det.url, &o.target), (Some(s), Some(t)) if detect::same_database(s, t));
    let target_media: Option<PathBuf> = o.target_media.clone().or_else(|| if export.is_none() { det.media.clone() } else { None });
    rep.target_media = target_media.as_ref().map(|p| p.display().to_string());

    // ---- Up front: target reachable, enough space, backup ------------------------------------
    if matches!(o.cmd, Cmd::Switch | Cmd::DryRun) {
        if let Some(t) = &o.target {
            match target_ping(t).await {
                Ok(v) => step(rep, q, Level::Ok, "Verbindung", format!("Ziel-Datenbank erreichbar (PostgreSQL {v})")),
                Err(e) => {
                    step(rep, q, Level::Fail, "Verbindung", format!("Ziel-Datenbank nicht erreichbar: {e:#}"));
                    return Ok(());
                }
            }
        }
        // Space for the document files: export → media folder of the target, media folder → copy
        let copy: Option<(PathBuf, PathBuf)> = match (&det.export, &det.media, &target_media) {
            (Some(p), _, Some(t)) => Some((p.clone(), t.clone())),
            (None, Some(m), Some(t)) if !same_dir(m, t) => Some((m.clone(), t.clone())),
            _ => None,
        };
        if let Some((from, to)) = copy {
            if crate::assist::target_inside_source(&from, &to) {
                step(
                    rep,
                    q,
                    Level::Fail,
                    "Platz",
                    format!(
                        "Ziel-Medienordner {} liegt innerhalb der Quelle {} – die Kopie würde sich selbst kopieren; bitte einen Ordner außerhalb wählen (--target-media)",
                        to.display(),
                        from.display()
                    ),
                );
                return Ok(());
            }
            let (need, files) = crate::assist::dir_size(&from);
            match crate::assist::free_space(&to) {
                Some(free) if free < need + need / 20 + (64 << 20) => {
                    step(
                        rep,
                        q,
                        Level::Fail,
                        "Platz",
                        format!(
                            "zu wenig Platz für die Dateien: nötig etwa {}, frei {} unter {} – bitte Platz schaffen oder einen anderen Ordner (--target-media) wählen",
                            crate::assist::human(need),
                            crate::assist::human(free),
                            to.display()
                        ),
                    );
                    return Ok(());
                }
                Some(free) => step(
                    rep,
                    q,
                    Level::Ok,
                    "Platz",
                    format!(
                        "{files} Dateien ({}) passen, frei {} unter {}",
                        crate::assist::human(need),
                        crate::assist::human(free),
                        to.display()
                    ),
                ),
                None => step(rep, q, Level::Info, "Platz", format!("freier Platz unter {} nicht ermittelbar", to.display())),
            }
        }
        if same_db && catchup.is_some() {
            let get = |k: &str| std::env::var(k).ok();
            let msg = match (o.no_backup, crate::assist::find_pg_dump(&get)) {
                (true, _) => "Ihre bestehende Datenbank wird beim Umstieg verändert (nachholen); Sicherung ausgelassen (--no-backup)".to_string(),
                (false, Some(p)) => format!(
                    "Ihre bestehende Datenbank wird beim Umstieg verändert (nachholen) – vorher wird automatisch gesichert ({})",
                    p.display()
                ),
                (false, None) => "Ihre bestehende Datenbank wird beim Umstieg verändert (nachholen) – vorher legt PaperRust eine Kopie der Datenbank auf dem Server an (pg_dump nicht gefunden)".to_string(),
            };
            step(rep, q, Level::Info, "Sicherung", msg);
        } else {
            step(
                rep,
                q,
                Level::Info,
                "Sicherung",
                "Die Quelle wird nur gelesen und nicht verändert. Eine eigene Sicherung vorher ist trotzdem empfehlenswert.",
            );
        }
    }

    // ---- 3. Dry run -------------------------------------------------------------------------
    if o.cmd == Cmd::DryRun {
        rep.set_counts(&src.counts, None);
        if let Some(url) = &det.url {
            if same_db {
                step(
                    rep,
                    q,
                    Level::Info,
                    "Datenbank",
                    if catchup.is_some() {
                        "Quelle und Ziel sind dieselbe Datenbank – beim Umstieg wird gesichert und nachgeholt, sonst nichts kopiert"
                    } else {
                        "Quelle und Ziel sind dieselbe Datenbank – nichts zu kopieren, nur prüfen"
                    },
                );
            } else {
                let mut db = DbReport::default();
                let opts = db_options(o, url, o.target.clone(), Mode::DryRun, det.media.clone());
                match migrate::run(&opts, &mut db).await {
                    Ok(()) if db.result == "dry-run-ok" => step(
                        rep,
                        q,
                        Level::Ok,
                        "Probelauf Datenbank",
                        format!("{} Tabellen vollständig gelesen und umgewandelt, Ziel bereit", db.tables.len()),
                    ),
                    Ok(()) => step(rep, q, Level::Fail, "Probelauf Datenbank", db_problems(&db)),
                    Err(e) => step(rep, q, Level::Fail, "Probelauf Datenbank", format!("{e:#}")),
                }
            }
        } else {
            if let Some(t) = &o.target {
                match target_documents(t).await {
                    Ok(Some(n)) if n > 0 => {
                        step(rep, q, Level::Fail, "Ziel", format!("Ziel-Datenbank enthält schon {n} Dokumente – Import würde abbrechen"))
                    }
                    Ok(_) => step(rep, q, Level::Ok, "Ziel", "Ziel-Datenbank erreichbar und ohne Dokumente"),
                    Err(e) => step(rep, q, Level::Fail, "Ziel", format!("{e:#}")),
                }
            }
            let bin = paperrust_bin(o);
            if o.paperrust.is_some() && !bin.is_file() {
                step(rep, q, Level::Fail, "paperrust", format!("{} nicht gefunden", bin.display()));
            }
        }
        rep.file_findings();
        rep.spot.status = "skipped".into();
        rep.spot.message = Some("Probelauf".into());
        return Ok(());
    }
    if o.cmd == Cmd::Detect {
        return Ok(());
    }
    let target = o.target.clone().ok_or_else(|| anyhow!("Ziel fehlt"))?;

    // ---- 4. Umstieg -------------------------------------------------------------------------
    if o.cmd == Cmd::Switch {
        if let Some(exp_path) = &det.export {
            let p = exp_path.display().to_string();
            // both child processes commit on their own: track what is already durable (audit PR-376)
            rep.pending = Some(Pending::Schema);
            run_manage(o, &target, &["migrate"]).await.context("Ziel-Schema anlegen")?;
            rep.changed.push("Ziel-Datenbank: Schema angelegt (paperrust manage migrate)".into());
            rep.pending = Some(Pending::Import);
            let r = run_manage(o, &target, &["document_importer", &p]).await;
            rep.pending = None;
            match r {
                Ok(()) => {
                    rep.changed.push("Export in das Ziel importiert (Datenbank und Dateien)".into());
                    step(rep, q, Level::Ok, "Import", "document_importer abgeschlossen")
                }
                Err(e) => {
                    rep.changed.push(
                        "Import begonnen und abgebrochen (Ziel-Datenbank und Ziel-Medienordner können teilweise befüllt sein)".into(),
                    );
                    step(
                        rep,
                        q,
                        Level::Fail,
                        "Import",
                        format!(
                            "{e:#} – das Ziel-Schema ist angelegt und der Import kann teilweise geschrieben haben; vor einem neuen \
                             Versuch die Ziel-Datenbank neu und leer anlegen"
                        ),
                    );
                    return Ok(());
                }
            }
        } else if same_db {
            match &catchup {
                Some(p) => {
                    let url = det.url.as_deref().unwrap_or_default();
                    if !catch_up_in_place(o, rep, url, p, det.media.as_deref()).await? {
                        return Ok(());
                    }
                }
                None => step(rep, q, Level::Info, "Datenbank", "Quelle und Ziel sind dieselbe Datenbank – nichts zu kopieren, nur prüfen"),
            }
        } else {
            let url = det.url.as_deref().unwrap_or_default();
            let mut db = DbReport {
                tool_version: env!("CARGO_PKG_VERSION").into(),
                mode: "migrate".into(),
                source: redact(url),
                target: Some(redact(&target)),
                started: chrono::Utc::now().to_rfc3339(),
                ..Default::default()
            };
            let opts = db_options(o, url, Some(target.clone()), Mode::Migrate, det.media.clone());
            rep.pending = Some(Pending::DbMove);
            let r = migrate::run(&opts, &mut db).await;
            if let Err(e) = &r {
                db.error = Some(format!("{e:#}"));
                db.result = "failed".into();
            }
            // "rolled back" is only reported when the target was found empty (audit PR-376)
            let state = if db.ok() {
                None
            } else {
                let start =
                    if db.target_empty_at_start == Some(true) { migrate::WriteStart::Started } else { migrate::WriteStart::NotStarted };
                Some(migrate::target_state_after_failure(&target, start).await)
            };
            db.target_state = state.map(|s| s.text());
            rep.pending = None;
            let _ = std::fs::create_dir_all(&o.report_dir);
            let _ = std::fs::write(
                o.report_dir.join("migrate-db-report.json"),
                serde_json::to_string_pretty(&db.to_json()).unwrap_or_default(),
            );
            if !db.ok() {
                step(
                    rep,
                    q,
                    Level::Fail,
                    "Datenbank-Umzug",
                    format!(
                        "{} – Quelle unverändert. {}",
                        db.error.clone().unwrap_or_else(|| db_problems(&db)),
                        db.target_state.clone().unwrap_or_default()
                    ),
                );
                if let Some(migrate::TargetState::Committed(_)) = state {
                    rep.changed.push("Ziel-Datenbank befüllt und festgeschrieben, obwohl der Umzug einen Fehler meldete".into());
                }
                return Ok(());
            }
            rep.changed.push(format!("Ziel-Datenbank befüllt und festgeschrieben ({} Tabellen)", db.tables.len()));
            let rows: i64 = db.tables.iter().map(|t| t.source_rows).sum();
            step(
                rep,
                q,
                Level::Ok,
                "Datenbank-Umzug",
                format!("{} Tabellen, {rows} Zeilen übernommen, Prüfsumme je Tabelle gleich", db.tables.len()),
            );
            if catchup.as_ref().is_some_and(|p| p.is_v2()) {
                step(
                    rep,
                    q,
                    Level::Ok,
                    "Nachholen",
                    format!(
                        "im Ziel auf paperless-ngx {} umgebaut ({} Änderungen), Schema geprüft",
                        crate::schema::VERSION,
                        db.catchup.len()
                    ),
                );
                for w in db.warnings.iter().filter(|w| w.starts_with("SHA-256")) {
                    step(rep, q, Level::Warn, "Nachholen", w.clone());
                }
            }
        }
        // Media folder (database route only; the import copies by itself)
        if export.is_none() {
            match (&det.media, &target_media) {
                (Some(from), Some(to)) if !same_dir(from, to) => {
                    let (from2, to2, quiet) = (from.clone(), to.clone(), q);
                    let total = crate::assist::dir_size(from).1;
                    rep.pending = Some(Pending::MediaCopy);
                    let s = tokio::task::spawn_blocking(move || crate::assist::copy_tree_progress(&from2, &to2, total, quiet))
                        .await
                        .map_err(|e| anyhow!("Kopieren: {e}"))?
                        .with_context(|| format!("{} → {} kopieren", from.display(), to.display()))?;
                    rep.pending = None;
                    rep.changed.push(format!("Dateien in den Ziel-Medienordner {} kopiert", to.display()));
                    let mut msg = format!("{} kopiert, {} schon vorhanden und inhaltsgleich (nicht angefasst)", s.copied, s.kept);
                    if s.replaced > 0 {
                        msg.push_str(&format!(", {} unvollständige oder abweichende vorhandene Dateien ersetzt", s.replaced));
                    }
                    step(rep, q, Level::Ok, "Dateien kopiert", msg);
                }
                (Some(_), Some(_)) => step(rep, q, Level::Info, "Dateien", "Ziel nutzt denselben Medienordner – nichts zu kopieren"),
                _ => step(
                    rep,
                    q,
                    Level::Warn,
                    "Dateien",
                    "Medienordner der Quelle unbekannt – Dokumentdateien nicht kopiert (--media angeben)",
                ),
            }
        }
    }

    // ---- 5. Verify ---------------------------------------------------------------------------
    let tgt = read_db(&target).await.context("Ziel lesen")?;
    rep.set_counts(&src.counts, Some(&tgt.counts));
    rep.compare_docs(&src.docs, &tgt.docs);
    let bad_counts = rep.counts.iter().filter(|c| c.level() == Level::Fail).count();
    step(
        rep,
        q,
        if bad_counts == 0 { Level::Ok } else { Level::Fail },
        "Vergleich",
        format!("{} Objektarten, {} Dokumentzeilen verglichen", rep.counts.len(), src.docs.len()),
    );
    match &target_media {
        Some(m) => {
            let f = verify::check_files(&Files::Media(m), &tgt.docs, o.threads);
            rep.extra_files = verify::extra_files(m, &tgt.docs);
            step(
                rep,
                q,
                if f.problems.is_empty() { Level::Ok } else { Level::Warn },
                "Dateien des Ziels",
                format!(
                    "{} geprüft, {} Befund(e), {} verwaist",
                    f.originals + f.archives + f.thumbnails,
                    f.problems.len(),
                    rep.extra_files.len()
                ),
            );
            rep.target_files = Some(f);
        }
        None => step(rep, q, Level::Warn, "Dateien des Ziels", "Ziel-Medienordner unbekannt – nicht geprüft (--target-media)"),
    }
    rep.file_findings();

    // ---- 6. Sample via API v1 ----------------------------------------------------------------
    match &o.api_url {
        Some(api) if o.sample > 0 => {
            let token = match &o.api_token {
                Some(t) => Ok(crate::api::TempToken { key: t.clone(), created: false, user: None }),
                None => crate::api::temp_token(&target).await,
            };
            match token {
                Ok(t) => {
                    // known to the caller from now on: an interruption removes it too
                    if t.created {
                        *live_token = Some(t.clone());
                    }
                    let sample = crate::api::pick_sample(&src.docs, o.sample);
                    rep.spot = crate::api::spot_check(api, &t.key, &src.docs, &sample, o.download).await;
                    if let Some(t) = live_token.take()
                        && let Err(e) = crate::api::drop_temp_token(&target, &t).await
                    {
                        step(rep, q, Level::Warn, "API-Token", token_left_message(&t, &format!("{e:#}")));
                    }
                }
                Err(e) => {
                    rep.spot.status = "error".into();
                    rep.spot.reason = Some(crate::api::token_error_reason(&e).into());
                    rep.spot.message = Some(format!("{e:#}"));
                }
            }
            rep.spot_findings();
            if !q {
                eprintln!("[....] Stichprobe API v1: {} ({} Dokumente)", rep.spot.status, rep.spot.rows.len());
            }
        }
        _ => {
            rep.spot.status = "skipped".into();
            rep.spot.message = Some("ohne --api-url; nach dem Start von PaperRust mit `verify --api-url …` nachholen".into());
        }
    }
    Ok(())
}

/// A temporary token that could not be deleted is a valid administrator credential: say where.
fn token_left_message(t: &crate::api::TempToken, why: &str) -> String {
    format!(
        "vorübergehender API-Token nicht gelöscht ({why}) – er ist weiter gültig; bitte den Token des Benutzers mit der ID {} \
         in PaperRust löschen (Einstellungen → Benutzer bzw. Tabelle authtoken_token)",
        t.user.map(|u| u.to_string()).unwrap_or_else(|| "?".into())
    )
}

fn db_options(o: &SwitchOptions, source: &str, target: Option<String>, mode: Mode, media: Option<PathBuf>) -> Options {
    Options {
        source: source.to_string(),
        target,
        mode,
        policy: o.policy,
        batch_bytes: 4 << 20,
        skip_unknown_tables: o.skip_unknown_tables,
        quiet: o.quiet,
        max_issues: 200,
        media,
    }
}

fn db_problems(db: &DbReport) -> String {
    let mut v: Vec<String> = db.problems.clone();
    for t in &db.tables {
        if t.errors > 0 {
            v.push(format!("{}: {} Umwandlungsfehler", t.name, t.errors));
        }
    }
    if let Some(e) = &db.error {
        v.push(e.clone());
    }
    if v.is_empty() { db.result.clone() } else { v.join("; ") }
}

async fn target_documents(target: &str) -> Result<Option<i64>> {
    let mut src = Source::connect(target).await?;
    let r = async {
        if !src.tables().await?.contains("documents_document") {
            return Ok(None);
        }
        Ok(Some(src.count_where("documents_document", None).await?))
    }
    .await;
    src.close().await;
    r
}

/// `detect`: detection as JSON, for databases with migration state.
pub async fn detect_json(o: &SwitchOptions) -> serde_json::Value {
    match detect::detect(&o.from, o.media.as_deref()) {
        Err(e) => serde_json::json!({ "ok": false, "error": format!("{e:#}") }),
        Ok(det) => {
            let mut v = det.to_json();
            v["ok"] = true.into();
            if let Some(p) = &det.export {
                match ExportSource::open(p).and_then(|e| e.metadata_version()) {
                    Ok(version) => v["paperless_version"] = version.into(),
                    Err(e) => {
                        v["ok"] = false.into();
                        v["error"] = format!("{e:#}").into();
                    }
                }
                v["path"] = "import".into();
            } else if let Some(u) = &det.url {
                v["path"] = "migrate-db".into();
                match schema_check(u).await {
                    Ok(SchemaState::Current(newer)) => {
                        v["schema"] = crate::schema::VERSION.into();
                        if !newer.is_empty() {
                            v["newer"] = newer.iter().map(|(a, n)| format!("{a}.{n}")).collect::<Vec<_>>().into();
                        }
                    }
                    Ok(SchemaState::CatchUp(p)) => {
                        v["schema"] = crate::catchup::guess_version(&p).into();
                        v["catchup"] = p.names().into();
                    }
                    Ok(SchemaState::Fail(m)) => {
                        v["ok"] = false.into();
                        v["error"] = m.into();
                    }
                    Err(e) => {
                        v["ok"] = false.into();
                        v["error"] = format!("{e:#}").into();
                    }
                }
            }
            v
        }
    }
}

/// Entry point for `switch`/`verify`/`detect` from main.
pub async fn main(cmd: &str, args: &[String]) -> i32 {
    let o = match parse(cmd, args, &|k| std::env::var(k).ok()) {
        Ok(o) => o,
        Err(e) if e.is_empty() => {
            print!("{USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("Fehler: {e}\n\n{USAGE}");
            return 2;
        }
    };
    if o.cmd == Cmd::Detect {
        let v = detect_json(&o).await;
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return if v["ok"] == true { 0 } else { 1 };
    }
    // Report and token live here, outside the run: after Ctrl+C the report still says what was
    // completed, what is durable and what is unknown, instead of a blanket "rolled back, source
    // unchanged" (audit PR-376), and the temporary API token is removed (audit PR-026).
    let mut rep = new_report(&o);
    let mut token: Option<crate::api::TempToken> = None;
    let t0 = Instant::now();
    let interrupted = tokio::select! {
        _ = run_into(&o, &mut rep, &mut token, t0) => false,
        _ = tokio::signal::ctrl_c() => true,
    };
    if interrupted {
        rep.interrupted = true;
        eprintln!("abgebrochen (Strg+C) – der Stand wird festgestellt …");
        if let (Some(t), Some(target)) = (token.take(), &o.target) {
            let r = tokio::time::timeout(std::time::Duration::from_secs(20), crate::api::drop_temp_token(target, &t)).await;
            let why = match r {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("{e:#}")),
                Err(_) => Some("Zeitüberschreitung".to_string()),
            };
            if let Some(why) = why {
                step(&mut rep, false, Level::Warn, "API-Token", token_left_message(&t, &why));
            }
        }
        let note = abort_note(&o, &rep, true).await;
        rep.pending = None;
        step(&mut rep, false, Level::Fail, "Abbruch", format!("durch Benutzer abgebrochen (Strg+C). {note}"));
        close_report(&mut rep, t0);
    }
    let text = rep.to_text();
    if !o.quiet {
        print!("{text}");
    }
    match rep.write(&o.report_dir) {
        Ok(files) => {
            if !o.quiet {
                for f in files {
                    println!("Bericht: {}", f.display());
                }
            }
        }
        Err(e) => eprintln!("Bericht in {} nicht schreibbar: {e}", o.report_dir.display()),
    }
    if interrupted {
        return 130;
    }
    match rep.verdict() {
        Level::Ok | Level::Info => 0,
        Level::Warn => 3,
        Level::Fail => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_options_and_env() {
        let none = |_: &str| None;
        let o = parse("switch", &a(&["--from", "x", "--target", "postgres://h/db", "--dry-run"]), &none).unwrap();
        assert_eq!(o.cmd, Cmd::DryRun);
        assert_eq!(o.report_dir, PathBuf::from("."));
        assert!(parse("switch", &a(&["--from", "x"]), &none).unwrap_err().contains("Ziel fehlt"));
        // Dry run without a target allowed
        assert!(parse("switch", &a(&["--from", "x", "--dry-run"]), &none).is_ok());
        assert!(parse("verify", &a(&["--from", "x", "--target", "mysql://h"]), &none).is_err());
        assert!(parse("verify", &a(&["--from", "x", "--target", "postgres://h/d", "--api-url", "http://a"]), &none).is_err());
        assert!(
            parse("verify", &a(&["--from", "x", "--target", "postgres://h/d", "--dry-run"]), &none).is_err(),
            "--dry-run nur bei switch"
        );
        let env = |k: &str| match k {
            "PAPERLESS_DBHOST" => Some("db".into()),
            "PAPERLESS_MEDIA_ROOT" => Some("/usr/src/paperless/media".into()),
            "PAPERLESS_DATA_DIR" => Some("/usr/src/paperless/data".into()),
            "PAPERRUST_MIGRATE_SOURCE" => Some("/export".into()),
            _ => None,
        };
        let o = parse("switch", &[], &env).unwrap();
        assert_eq!(o.from, "/export");
        assert_eq!(o.target.as_deref(), Some("postgres://paperless:paperless@db:5432/paperless"));
        assert_eq!(o.target_media, Some(PathBuf::from("/usr/src/paperless/media")));
        assert_eq!(o.report_dir, PathBuf::from("/usr/src/paperless/data").join("umstieg"));
        let api =
            |url: &str| parse("verify", &a(&["--from", "x", "--target", "postgres://h/d", "--api-url", url, "--api-temp-token"]), &none);
        assert!(api("http://127.0.0.1:8000").unwrap().api_temp_token);
        assert!(api("https://paperrust.example").is_ok());
        // audit PR-371: no token over plain HTTP to another host
        assert!(api("http://a").unwrap_err().contains("https"));
    }

    #[test]
    fn manage_env_from_url() {
        let e = manage_env("postgres://us%40r:p%3Aw@127.0.0.1:54329/db1?sslmode=disable", Some(Path::new("/m")), &|_| None).unwrap();
        let get = |k: &str| e.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PAPERLESS_DBUSER"), Some("us@r"));
        assert_eq!(get("PAPERLESS_DBPASS"), Some("p:w"));
        assert_eq!(get("PAPERLESS_DBPORT"), Some("54329"));
        assert_eq!(get("PAPERLESS_DBNAME"), Some("db1"));
        assert_eq!(get("PAPERLESS_DBSSLMODE"), Some("disable"));
        assert_eq!(get("PAPERLESS_MEDIA_ROOT"), Some("/m"));
        assert_eq!(get("PAPERLESS_DBSSLROOTCERT"), None);
    }

    /// Audit PR-377: the child processes get the same TLS settings and password as the direct
    /// check – from the URL, else from the driver's `PG*` fallbacks – and nothing inherited.
    #[test]
    fn manage_env_carries_tls_parameters() {
        let url = "postgres://u@db.example/p?sslmode=verify-full&sslrootcert=/tls/ca.pem&sslcert=/tls/client.crt&sslkey=/tls/client.key&password=q%26w";
        let e = manage_env(url, None, &|_| None).unwrap();
        let get = |k: &str| e.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PAPERLESS_DBSSLMODE"), Some("verify-full"));
        assert_eq!(get("PAPERLESS_DBSSLROOTCERT"), Some("/tls/ca.pem"));
        assert_eq!(get("PAPERLESS_DBSSLCERT"), Some("/tls/client.crt"));
        assert_eq!(get("PAPERLESS_DBSSLKEY"), Some("/tls/client.key"));
        assert_eq!(get("PAPERLESS_DBPASS"), Some("q&w"), "password given as URL parameter");
        // what the URL leaves open comes from the PG* variables the driver itself falls back to
        let pg = |k: &str| match k {
            "PGSSLMODE" => Some("require".to_string()),
            "PGSSLROOTCERT" => Some("/env/ca.pem".to_string()),
            "PGPASSWORD" => Some("envpw".to_string()),
            _ => None,
        };
        let e = manage_env("postgres://u@h/p", None, &pg).unwrap();
        let get = |k: &str| e.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PAPERLESS_DBSSLMODE"), Some("require"));
        assert_eq!(get("PAPERLESS_DBSSLROOTCERT"), Some("/env/ca.pem"));
        assert_eq!(get("PAPERLESS_DBPASS"), Some("envpw"));
        assert_eq!(get("PAPERLESS_DBSSLCERT"), None);
        // without anything: the driver's default mode, set explicitly
        let e = manage_env("postgres://u:pw@h/p", None, &|_| None).unwrap();
        assert!(e.contains(&("PAPERLESS_DBSSLMODE".to_string(), "prefer".to_string())));
        // inherited settings that would override or differ are removed first
        for k in ["PAPERLESS_DBSSLROOTCERT", "PAPERLESS_DB_OPTIONS", "PAPERRUST_DBSSLMODE", "PAPERLESS_RS_DBHOST", "PAPERRUST_MEDIA_ROOT"] {
            assert!(inherited_db_var(k), "{k}");
        }
        for k in ["PAPERLESS_DEBUG", "PAPERLESS_DATA_DIR", "PATH", "PGSSLMODE"] {
            assert!(!inherited_db_var(k), "{k}");
        }
    }

    /// Audit PR-376: what an early end reports depends on what was done, never a blanket
    /// "rolled back, source unchanged".
    #[tokio::test]
    async fn abort_note_names_durable_changes_and_open_operations() {
        let o = parse("switch", &a(&["--from", "x", "--dry-run"]), &|_| None).unwrap();
        let mut rep = Report::default();
        assert_eq!(abort_note(&o, &rep, false).await, "", "error before any change: nothing to add");
        rep.step(Level::Ok, "Quelle gelesen", "ok");
        let n = abort_note(&o, &rep, true).await;
        assert!(n.contains("Zuletzt abgeschlossen: „Quelle gelesen“") && n.contains("nichts geändert"), "{n}");
        rep.changed.push("Ziel-Datenbank: Schema angelegt".into());
        rep.pending = Some(Pending::Import);
        let n = abort_note(&o, &rep, true).await;
        assert!(n.contains("Bereits dauerhaft geändert: Ziel-Datenbank: Schema angelegt"), "{n}");
        assert!(n.contains("teilweise befüllt") && n.contains("--dry-run") && !n.contains("nichts geändert"), "{n}");
        // an open database move without a reachable target: outcome unknown, not "rolled back"
        let mut rep = Report { pending: Some(Pending::DbMove), ..Default::default() };
        let n = abort_note(&o, &rep, true).await;
        assert!(n.contains("unbekannt") && !n.contains("zurückgerollt"), "{n}");
        rep.pending = Some(Pending::CatchUp { app: "documents".into(), name: "0030_x".into() });
        let n = abort_note(&o, &rep, false).await;
        assert!(n.contains("Ausgang des Nachholens unbekannt"), "{n}");
        rep.pending = Some(Pending::MediaCopy);
        assert!(abort_note(&o, &rep, false).await.contains("Kopierens"));
    }

    #[test]
    fn copy_without_overwrite() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("s"), d.path().join("t"));
        std::fs::create_dir_all(src.join("documents/originals")).unwrap();
        std::fs::write(src.join("documents/originals/a"), "neu").unwrap();
        std::fs::write(src.join("documents/originals/b"), "b").unwrap();
        std::fs::create_dir_all(dst.join("documents/originals")).unwrap();
        std::fs::write(dst.join("documents/originals/a"), "alt").unwrap();
        // "a" exists with the same size but other content: replaced (audit PR-434); "b" is new
        assert_eq!(copy_tree(&src, &dst).unwrap(), (2, 0));
        assert_eq!(std::fs::read_to_string(dst.join("documents/originals/a")).unwrap(), "neu");
        // second run: both identical, nothing touched
        assert_eq!(copy_tree(&src, &dst).unwrap(), (0, 2));
        assert!(same_dir(&src, &src.join(".")));
    }

    /// Review finding 9: a rebuild marker that cannot be written is not lost – WARN in the report.
    #[test]
    fn index_marker_failure_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let idx = d.path().join("index");
        // `.rebuilding` occupied by a non-empty folder: writing the marker fails
        std::fs::create_dir_all(idx.join(".rebuilding").join("x")).unwrap();
        let r = mark_search_index_for_rebuild(&idx);
        assert!(r.is_err());
        let mut rep = Report::default();
        rep.step(Level::Ok, "Umstieg", "ok");
        assert_eq!(rep.finish(), Level::Ok);
        apply_index_marker_result(&mut rep, true, &IndexDir { path: idx.clone(), explicit: true }, r);
        assert_eq!(rep.verdict(), Level::Warn);
        assert!(rep.steps.iter().any(|s| s.name == "Suchindex" && s.message.contains("reindex")));
        // normal case and no index folder
        let ok = d.path().join("index2");
        std::fs::create_dir_all(&ok).unwrap();
        assert_eq!(mark_search_index_for_rebuild(&ok).unwrap(), Some(ok.join(".rebuilding")));
        assert_eq!(mark_search_index_for_rebuild(&d.path().join("none")).unwrap(), None);
    }

    /// Audit PR-449: the marker goes to `<DATA_DIR>/index` like the server reads it; a folder that
    /// cannot be determined is reported as "rebuild pending".
    #[test]
    fn index_marker_follows_the_server_and_reports_unknown_folder() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        std::fs::create_dir_all(data.join("index")).unwrap();
        let data_s = data.to_string_lossy().into_owned();
        // standard installation: DATA_DIR set; a foreign PAPERLESS_INDEX_DIR is not what the server uses
        let other = d.path().join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        let other_s = other.to_string_lossy().into_owned();
        let env = |k: &str| match k {
            "PAPERLESS_DATA_DIR" => Some(data_s.clone()),
            "PAPERLESS_INDEX_DIR" => Some(other_s.clone()),
            _ => None,
        };
        let dir = search_index_dir(&env);
        assert_eq!(dir.path, data.join("index"));
        assert!(dir.explicit);
        let mut rep = Report::default();
        rep.step(Level::Ok, "Umstieg", "ok");
        let r = mark_search_index_for_rebuild(&dir.path);
        apply_index_marker_result(&mut rep, true, &dir, r);
        assert!(data.join("index").join(".rebuilding").is_file());
        assert!(!other.join(".rebuilding").exists());
        assert_eq!(rep.verdict(), Level::Ok);
        assert!(rep.steps.iter().any(|s| s.name == "Suchindex" && s.level == Level::Info && s.message.contains("markiert")));
        // PAPERRUST_ name wins, BASE_DIR gives <base>/data/index
        let env = |k: &str| match k {
            "PAPERRUST_DATA_DIR" => Some("/rust/data".to_string()),
            "PAPERLESS_DATA_DIR" => Some("/ngx/data".to_string()),
            _ => None,
        };
        assert_eq!(search_index_dir(&env).path, PathBuf::from("/rust/data").join("index"));
        let env = |k: &str| (k == "PAPERRUST_BASE_DIR").then(|| "/opt/pr".to_string());
        assert_eq!(search_index_dir(&env).path, PathBuf::from("/opt/pr").join("data").join("index"));

        // different, not existing path given explicitly: no stale index there, said in the report
        let gone = d.path().join("gone");
        let gone_s = gone.to_string_lossy().into_owned();
        let dir = search_index_dir(&|k| (k == "PAPERRUST_DATA_DIR").then(|| gone_s.clone()));
        let mut rep = Report::default();
        let r = mark_search_index_for_rebuild(&dir.path);
        assert_eq!(r.as_ref().unwrap(), &None);
        apply_index_marker_result(&mut rep, true, &dir, r);
        assert_eq!(rep.verdict(), Level::Ok);
        assert!(rep.steps.iter().any(|s| s.name == "Suchindex" && s.message.contains("noch keinen Suchindex")));

        // nothing known about the data folder and no index at the default place: rebuild pending
        let dir = IndexDir { path: d.path().join("nowhere").join("data").join("index"), explicit: false };
        assert!(!search_index_dir(&|_| None).explicit);
        let mut rep = Report::default();
        rep.step(Level::Ok, "Umstieg", "ok");
        let r = mark_search_index_for_rebuild(&dir.path);
        apply_index_marker_result(&mut rep, true, &dir, r);
        assert_eq!(rep.verdict(), Level::Warn);
        assert!(rep.steps.iter().any(|s| s.name == "Suchindex" && s.message.contains("steht aus") && s.message.contains("reindex")));
    }

    /// End-to-end without a database: export folder in dry run, one original damaged.
    #[tokio::test]
    async fn dry_run_export_reports_corruption() {
        let d = tempfile::tempdir().unwrap();
        let exp = d.path().join("export");
        std::fs::create_dir_all(exp.join("originals")).unwrap();
        std::fs::write(exp.join("originals/1.pdf"), b"original").unwrap();
        std::fs::write(exp.join("originals/2.pdf"), b"beschaedigt").unwrap();
        let sum1 = crate::export::sha256_hex(b"original");
        let sum2 = crate::export::sha256_hex(b"echt");
        std::fs::write(
            exp.join("manifest.json"),
            format!(
                r#"[{{"model":"documents.document","pk":1,"fields":{{"title":"a","content":"","checksum":"{sum1}","tags":[]}},"__exported_file_name__":"originals/1.pdf"}},
                   {{"model":"documents.document","pk":2,"fields":{{"title":"b","content":"","checksum":"{sum2}","tags":[]}},"__exported_file_name__":"originals/2.pdf"}}]"#
            ),
        )
        .unwrap();
        std::fs::write(exp.join("metadata.json"), r#"{"version":"3.4.2"}"#).unwrap();
        let mut o = parse("switch", &a(&["--from", exp.to_str().unwrap(), "--dry-run", "--quiet"]), &|_| None).unwrap();
        o.report_dir = d.path().join("bericht");
        let rep = run(&o).await;
        assert_eq!(rep.verdict(), Level::Warn, "{}", rep.to_text());
        let j = rep.to_json();
        assert_eq!(j["files"]["source"]["problems"], 1);
        assert_eq!(j["files"]["source"]["problem_list"][0]["issue"], "checksum-mismatch");
        assert_eq!(j["files"]["source"]["problem_list"][0]["document"], 2);
        assert_eq!(j["counts"][0]["source"], 2);
        // Source unchanged
        assert_eq!(std::fs::read(exp.join("originals/2.pdf")).unwrap(), b"beschaedigt");

        // Database URL with the wrong schema: SQLite without django_migrations → FAIL with explanation
        let db = d.path().join("db.sqlite3");
        {
            use sqlx::Connection;
            let mut c =
                sqlx::SqliteConnection::connect_with(&sqlx::sqlite::SqliteConnectOptions::new().filename(&db).create_if_missing(true))
                    .await
                    .unwrap();
            sqlx::raw_sql(
                "CREATE TABLE django_migrations (id integer primary key, app text, name text, applied text); \
                           INSERT INTO django_migrations (app, name, applied) VALUES ('documents', '0001_initial', '2020-01-01')",
            )
            .execute(&mut c)
            .await
            .unwrap();
            c.close().await.unwrap();
        }
        let o = parse("switch", &a(&["--from", db.to_str().unwrap(), "--dry-run", "--quiet"]), &|_| None).unwrap();
        let rep = run(&o).await;
        assert_eq!(rep.verdict(), Level::Fail);
        let t = rep.to_text();
        assert!(t.contains("document_exporter") && t.contains("älter als"), "{t}");
        let v = detect_json(&o).await;
        assert_eq!(v["ok"], false);
        assert_eq!(v["kind"], "sqlite-folder");
    }
}
