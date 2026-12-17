//! PR-385: every route and method the v2 router registers must be described in `docs/api/v2.yaml`.
//!
//! No database and no running server: the routes are read from the crate's sources (every
//! `.route("<path>", <method router>)` call plus the generated list routes of `LIST_KINDS`), the
//! documented operations from the `paths:` section of the OpenAPI file. Path parameters are compared
//! by position, not by name. The parser fails loudly on a `.route(` call it cannot read, so a new way
//! of registering routes cannot slip past this test.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

/// Registered in the router, not yet in `docs/api/v2.yaml` (reported as CROSS-REQUEST to the owner of
/// the spec, audit 2026-11-29). Remove an entry once the spec has it; never add one for a new route.
const KNOWN_MISSING: &[(&str, &str)] = &[];

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `/a/{uuid}/b` → `/a/{}/b`.
fn normalize(path: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in path.chars() {
        match c {
            '{' => {
                depth += 1;
                out.push('{');
            }
            '}' => {
                depth -= 1;
                out.push('}');
            }
            _ if depth > 0 => {}
            _ => out.push(c),
        }
    }
    out
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// HTTP methods of a method-router expression such as `get(list).post(create)` or
/// `axum::routing::patch(patch).delete(delete)`: every `<method>(` that is a whole identifier.
fn methods_of(expr: &str) -> BTreeSet<&'static str> {
    let mut out = BTreeSet::new();
    for m in METHODS {
        let mut from = 0;
        while let Some(i) = expr[from..].find(m) {
            let start = from + i;
            let end = start + m.len();
            let before = expr[..start].chars().next_back();
            let after = expr[end..].trim_start().chars().next();
            if !before.is_some_and(is_ident) && after == Some('(') {
                out.insert(m);
            }
            from = end;
        }
    }
    out
}

/// The text between the `(` at `open` and its matching `)` (string literals are skipped).
fn call_args(src: &str, open: usize) -> &str {
    let bytes = src.as_bytes();
    let (mut depth, mut in_str, mut i) = (0usize, false, open);
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_str => i += 1,
            b'"' => in_str = !in_str,
            b'(' if !in_str => depth += 1,
            b')' if !in_str => {
                depth -= 1;
                if depth == 0 {
                    return &src[open + 1..i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unbalanced parentheses after .route( at byte {open}");
}

/// `(method, normalized path)` of every `.route("<literal>", …)` call in `src`, and the number of
/// `.route(` calls whose path is not a string literal (the generated list routes).
fn routes_in(src: &str, file: &str) -> (BTreeSet<(String, String)>, usize) {
    let code: String = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let mut out = BTreeSet::new();
    let mut dynamic = 0;
    let mut from = 0;
    while let Some(i) = code[from..].find(".route(") {
        let open = from + i + ".route".len();
        let args = call_args(&code, open);
        from = open + 1;
        let args_trim = args.trim_start();
        if !args_trim.starts_with('"') {
            dynamic += 1;
            continue;
        }
        let rest = &args_trim[1..];
        let end = rest.find('"').unwrap_or_else(|| panic!("{file}: unterminated route path"));
        let path = &rest[..end];
        let methods = methods_of(&rest[end + 1..]);
        assert!(!methods.is_empty(), "{file}: no HTTP method found for route {path:?}");
        for m in methods {
            out.insert((m.to_string(), normalize(path)));
        }
    }
    (out, dynamic)
}

/// Every route the router registers.
fn registered() -> BTreeSet<(String, String)> {
    let src_dir = crate_dir().join("src");
    let mut out = BTreeSet::new();
    let mut dynamic = 0;
    let mut files = 0;
    for entry in std::fs::read_dir(&src_dir).expect("src directory") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        let src = std::fs::read_to_string(&path).expect("source file");
        let (routes, d) = routes_in(&src, &name);
        if name != "lib.rs" {
            assert_eq!(d, 0, "{name}: a .route( call without a literal path; teach this test about it");
        }
        dynamic += d;
        files += 1;
        out.extend(routes);
    }
    assert!(files > 5, "sources not found in {}", src_dir.display());
    // lib.rs: the two generated routes per kind (`/<plural>` and `/<plural>/{uuid}`)
    assert_eq!(dynamic, 2, "lib.rs: the generated list routes changed; adjust this test");
    for kind in pl_api_v2::LIST_KINDS {
        let (list, one) = (format!("/{}", kind.plural()), format!("/{}/{{}}", kind.plural()));
        out.insert(("get".into(), list.clone()));
        out.insert(("get".into(), one.clone()));
        if pl_api_v2::WRITE_KINDS.contains(&kind) {
            out.insert(("post".into(), list));
            out.insert(("patch".into(), one.clone()));
            out.insert(("delete".into(), one));
        }
    }
    out
}

/// Top-level keys of a YAML flow mapping `{a: …, b: {…}}` (nested maps, lists and quotes skipped).
fn flow_keys(flow: &str) -> Vec<String> {
    let inner = flow.trim().trim_start_matches('{');
    let mut keys = Vec::new();
    let (mut depth, mut quote, mut cur, mut expect_key) = (0i32, None::<char>, String::new(), true);
    for c in inner.chars() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            ':' if depth == 0 && expect_key => {
                keys.push(cur.trim().to_string());
                cur.clear();
                expect_key = false;
            }
            ',' if depth == 0 => {
                cur.clear();
                expect_key = true;
            }
            _ if depth == 0 && expect_key => cur.push(c),
            _ => {}
        }
    }
    keys
}

/// `(method, normalized path)` of every operation under `paths:` (block and flow style).
fn documented(yaml: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let mut in_paths = false;
    let mut current: Option<String> = None;
    for line in yaml.lines() {
        if !line.starts_with(' ') && !line.trim().is_empty() && !line.starts_with('#') {
            in_paths = line.trim_end() == "paths:";
            current = None;
            continue;
        }
        if !in_paths {
            continue;
        }
        if let Some(rest) = line.strip_prefix("  /") {
            let (path, tail) = rest.split_once(':').expect("path line with a colon");
            let path = normalize(&format!("/{path}"));
            for k in flow_keys(tail) {
                if METHODS.contains(&k.as_str()) {
                    out.insert((k, path.clone()));
                }
            }
            current = Some(path);
        } else if let (Some(path), Some(rest)) = (&current, line.strip_prefix("    "))
            && let Some((key, _)) = rest.split_once(':')
            && !rest.starts_with(' ')
            && METHODS.contains(&key)
        {
            out.insert((key.to_string(), path.clone()));
        }
    }
    out
}

fn spec_path() -> PathBuf {
    crate_dir().join(Path::new("../../docs/api/v2.yaml"))
}

#[test]
fn every_registered_route_is_in_the_openapi_spec() {
    let yaml = std::fs::read_to_string(spec_path()).expect("docs/api/v2.yaml");
    let spec = documented(&yaml);
    assert!(spec.len() > 50, "OpenAPI paths not parsed ({} operations)", spec.len());
    let routes = registered();
    assert!(routes.len() > 80, "router sources not parsed ({} routes)", routes.len());
    let known: BTreeSet<(String, String)> = KNOWN_MISSING.iter().map(|(m, p)| (m.to_string(), normalize(p))).collect();
    let missing: Vec<String> =
        routes.iter().filter(|r| !spec.contains(*r) && !known.contains(*r)).map(|(m, p)| format!("{} {p}", m.to_uppercase())).collect();
    assert!(missing.is_empty(), "registered in the v2 router but missing in docs/api/v2.yaml:\n  {}", missing.join("\n  "));
}

#[test]
fn parsers_read_both_styles() {
    assert_eq!(normalize("/a/{uuid}/b/{note}"), "/a/{}/b/{}");
    assert_eq!(methods_of("get(get_one).delete(reset)").into_iter().collect::<Vec<_>>(), ["delete", "get"]);
    assert_eq!(methods_of("axum::routing::patch(patch).delete(delete)").into_iter().collect::<Vec<_>>(), ["delete", "patch"]);
    assert_eq!(methods_of("post(move_documents)").into_iter().collect::<Vec<_>>(), ["post"]);
    let (r, dynamic) = routes_in(
        "r.route(\"/x\", get(a).post(b))\n    // .route(\"/commented\", get(c))\n    .route(\"/x/{id}\", put(put_x))\n    .route(&format!(\"/{}\", p), list)",
        "sample",
    );
    assert_eq!(dynamic, 1);
    let want: BTreeSet<(String, String)> =
        [("get", "/x"), ("post", "/x"), ("put", "/x/{}")].into_iter().map(|(m, p)| (m.to_string(), p.to_string())).collect();
    assert_eq!(r, want);
    let yaml = "info:\n  title: x\npaths:\n  /a:\n    get:\n      responses: {}\n    parameters: []\n  /b/{id}: {parameters: [{$ref: 'x: y'}], get: {responses: {\"200\": {description: \"a, b: c\"}}}, delete: {}}\ncomponents:\n  /c:\n    get: {}\n";
    let want: BTreeSet<(String, String)> =
        [("get", "/a"), ("get", "/b/{}"), ("delete", "/b/{}")].into_iter().map(|(m, p)| (m.to_string(), p.to_string())).collect();
    assert_eq!(documented(yaml), want);
}
