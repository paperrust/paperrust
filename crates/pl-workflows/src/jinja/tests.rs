//! Comparison against real Jinja2 3.1.6 (vectors from `tests/parity/pl-workflows/jinja_oracle.py`).

use super::*;

#[test]
fn oracle_vectors() {
    let data: serde_json::Value = serde_json::from_str(include_str!("oracle.json")).expect("oracle.json");
    let mut failures = Vec::new();
    let cases = data.as_array().expect("array");
    for case in cases {
        let tpl = case["template"].as_str().unwrap_or_default();
        let expected = case["result"].as_str().map(str::to_string);
        let got = match validate_template(tpl) {
            Ok(()) => None,
            Err(TemplateError::Invalid(m)) => Some(m),
            Err(TemplateError::Internal(_)) => Some("INTERNAL AssertionError".to_string()),
        };
        if got != expected {
            failures.push(format!("{tpl:?}\n   expected {expected:?}\n   got      {got:?}"));
        }
    }
    assert!(failures.is_empty(), "{} of {} differ:\n{}", failures.len(), cases.len(), failures.join("\n"));
}

/// Half of a tokio worker's default stack (2 MiB); debug frames are large.
const SMALL_STACK: usize = 1024 * 1024;

/// PR-179: deep nesting and long operator chains are refused, not parsed until the stack is gone.
/// Run on a small stack so that an unbounded recursion would show as a crash here.
#[test]
fn deep_templates_are_refused_without_exhausting_the_stack() {
    let cases: Vec<String> = vec![
        format!("{{{{ {}x{} }}}}", "(".repeat(4000), ")".repeat(4000)),
        format!("{{{{ {}x{} }}}}", "[".repeat(4000), "]".repeat(4000)),
        format!("{{{{ {} x }}}}", "not ".repeat(3000)),
        format!("{{{{ {}1 }}}}", "-".repeat(8000)),
        format!("{{{{ 1{} }}}}", " + 1".repeat(3000)),
        format!("{{{{ 1{} }}}}", " ** 1".repeat(3000)),
        format!("{{{{ doc_title{} }}}}", ".a".repeat(5000)),
        format!("{{{{ doc_title{} }}}}", "|trim".repeat(2500)),
        format!("{{{{ doc_title{} }}}}", " if 1 else 1".repeat(1300)),
        format!("{}x{}", "{% if 1 %}".repeat(700), "{% endif %}".repeat(700)),
        // deepest allowed block nesting with the deepest expression inside
        format!("{}{{{{ {}x{} }}}}{}", "{% if 1 %}".repeat(11), "(".repeat(4000), ")".repeat(4000), "{% endif %}".repeat(11)),
    ];
    let handle = std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || {
            for c in &cases {
                assert!(c.len() <= MAX_TEMPLATE_BYTES, "case fits the length limit: {}", c.len());
                match validate_template(c) {
                    Err(TemplateError::Invalid(m)) => assert!(m.contains(parser::TOO_DEEP), "{m}"),
                    other => panic!("expected a validation error, got {other:?} for {c:.40}"),
                }
            }
        })
        .expect("spawn");
    handle.join().expect("no stack overflow, no panic");
}

/// The limits are far above real templates, and what they let through is still walked (parser,
/// compiler, drop) on the small stack.
#[test]
fn budget_leaves_room_for_real_templates() {
    let handle = std::thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(|| {
            assert_eq!(validate_template("{{ ((((doc_title)))) | trim | upper }} {{ created_year + 1 - 1 }}"), Ok(()));
            let nested = format!("{{{{ {}doc_title{} }}}}", "(".repeat(12), ")".repeat(12));
            assert_eq!(validate_template(&nested), Ok(()));
            let chain = format!("{{{{ 1{} }}}}", " + 1".repeat(60));
            assert_eq!(validate_template(&chain), Ok(()));
            let filters = format!("{{{{ doc_title{} }}}}", "|trim".repeat(60));
            assert_eq!(validate_template(&filters), Ok(()));
            let blocks = format!("{}{{{{ doc_title }}}}{}", "{% if 1 %}".repeat(10), "{% endif %}".repeat(10));
            assert_eq!(validate_template(&blocks), Ok(()));
            let long = "x".repeat(MAX_TEMPLATE_BYTES + 1);
            assert!(matches!(validate_template(&long), Err(TemplateError::Invalid(m)) if m.starts_with("Template is too long")));
            assert_eq!(validate_template(&"x".repeat(MAX_TEMPLATE_BYTES)), Ok(()));
        })
        .expect("spawn");
    handle.join().expect("no stack overflow, no panic");
}
