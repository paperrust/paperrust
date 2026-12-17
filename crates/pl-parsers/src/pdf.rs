//! PDF: embedded text ("does the PDF already have text?"), page count, tagged check and
//! XMP metadata like upstream. OCR is not part of this crate.
//!
//! upstream: src/paperless/parsers/utils.py@v3.4.2 (PDF_TEXT_MIN_LENGTH, is_tagged_pdf,
//! extract_pdf_text [pdftotext -layout], post_process_text, is_born_digital_text,
//! pdf_born_digital_text, get_page_count_for_pdf [pikepdf], extract_pdf_metadata [pikepdf
//! `open_metadata().items()`]), src/paperless/parsers/tesseract.py@v3.4.2
//! (RasterisedDocumentParser: MIME list, get_page_count, extract_metadata).
//! pikepdf 10.13 `models/metadata/_xmp.py` (XmpDocument._get_elements/_get_subelements,
//! DEFAULT_NAMESPACES).

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use lopdf::{Document, LoadOptions, Object};

use crate::limits::Truncation;
use crate::xmlutil::{Elem, parse_dom};
use crate::{DocumentParser, Limits, MetadataEntry, ParseContext, ParseError, ParsedDocument, Result, read_limited};

/// Minimum length for "born-digital" (upstream `PDF_TEXT_MIN_LENGTH`).
pub const PDF_TEXT_MIN_LENGTH: usize = 50;

/// pikepdf `DEFAULT_NAMESPACES` (URI → prefix).
pub const XMP_NAMESPACES: &[(&str, &str)] = &[
    ("adobe:ns:meta/", "x"),
    ("http://purl.org/dc/elements/1.1/", "dc"),
    ("http://ns.adobe.com/pdf/1.3/", "pdf"),
    ("http://www.aiim.org/pdfa/ns/id/", "pdfaid"),
    ("http://www.aiim.org/pdfa/ns/extension/", "pdfaExtension"),
    ("http://www.aiim.org/pdfa/ns/property#", "pdfaProperty"),
    ("http://www.aiim.org/pdfa/ns/schema#", "pdfaSchema"),
    ("http://www.aiim.org/pdfua/ns/id/", "pdfuaid"),
    ("http://www.npes.org/pdfx/ns/id/", "pdfxid"),
    ("http://ns.adobe.com/photoshop/1.0/", "photoshop"),
    ("http://prismstandard.org/namespaces/basic/1.0/", "prism"),
    ("http://prismstandard.org/namespaces/basic/2.0/", "prism2"),
    ("http://prismstandard.org/namespaces/basic/3.0/", "prism3"),
    ("http://www.w3.org/1999/02/22-rdf-syntax-ns#", "rdf"),
    ("http://ns.adobe.com/xap/1.0/", "xmp"),
    ("http://ns.adobe.com/xap/1.0/mm/", "xmpMM"),
    ("http://ns.adobe.com/xap/1.0/rights/", "xmpRights"),
    ("http://crossref.org/crossmark/1.0/", "crossmark"),
    ("http://www.niso.org/schemas/jav/1.0/", "jav"),
    ("http://ns.adobe.com/pdfx/1.3/", "pdfx"),
    ("http://www.niso.org/schemas/ali/1.0/", "ali"),
];

const NS_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

/// Loads a PDF (lenient, with repair; junk before `%PDF-` is skipped).
/// Panics of the library are caught. `None` if unreadable or password-protected.
pub fn load_document(data: &[u8], limits: &Limits) -> Option<Document> {
    let start = data.windows(5).take(1024).position(|w| w == b"%PDF-").unwrap_or(0);
    let body = &data[start..];
    let opts = LoadOptions { max_decompressed_size: Some(limits.max_entry_size.min(usize::MAX as u64) as usize), ..LoadOptions::default() };
    let res = catch_unwind(AssertUnwindSafe(|| Document::load_mem_with_options(body, opts)));
    match res {
        Ok(Ok(doc)) => {
            if doc.is_encrypted() && doc.encryption_state.is_none() {
                return None;
            }
            Some(doc)
        }
        _ => None,
    }
}

fn load_path(path: &Path, ctx: &ParseContext) -> Option<Document> {
    let data = read_limited(path, &ctx.limits).ok()?;
    load_document(&data, &ctx.limits)
}

/// `get_page_count_for_pdf`.
pub fn get_page_count(path: &Path, ctx: &ParseContext) -> Option<u32> {
    match load_path(path, ctx) {
        Some(doc) => {
            let n = catch_unwind(AssertUnwindSafe(|| doc.get_pages().len())).ok()?;
            u32::try_from(n).ok()
        }
        None => {
            tracing::warn!(target: "paperless.parsers.utils", "Unable to determine PDF page count for {}", path.display());
            None
        }
    }
}

fn deref<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Object> {
    doc.dereference(o).ok().map(|(_, o)| o)
}

/// `is_tagged_pdf`: `/MarkInfo /Marked true` in the catalog.
pub fn is_tagged(doc: &Document) -> bool {
    let Ok(cat) = doc.catalog() else { return false };
    let Ok(mi) = cat.get(b"MarkInfo") else {
        return false;
    };
    let Some(Object::Dictionary(d)) = deref(doc, mi) else {
        return false;
    };
    match d.get(b"Marked").ok().and_then(|o| deref(doc, o)) {
        Some(Object::Boolean(b)) => *b,
        // bool(pikepdf object): number ≠ 0 / non-empty name counts as true
        Some(Object::Integer(i)) => *i != 0,
        Some(Object::Null) | None => false,
        Some(_) => true,
    }
}

pub fn is_tagged_pdf(path: &Path, ctx: &ParseContext) -> bool {
    load_path(path, ctx).is_some_and(|d| is_tagged(&d))
}

/// Extracted PDF text plus the limit that cut it short, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PdfText {
    pub text: Option<String>,
    /// `Some` when the page, time or text-size limit stopped extraction before the last page;
    /// `text` then holds only the pages read so far.
    pub truncated: Option<Truncation>,
}

/// Text of all pages (replacement for `pdftotext -layout`; pages separated by form feed).
/// Reading order via text positions ([`crate::pdftext`], gap E14); if a page is not
/// readable that way, lopdf's simple text is used.
///
/// Page limit, time limit and text-size limit keep the pages read so far and report the
/// truncation in [`PdfText::truncated`] (also logged at WARN), never silently.
pub fn extract_text_report(doc: &Document, limits: &Limits) -> PdfText {
    let all = doc.get_pages();
    let total = u32::try_from(all.len()).unwrap_or(u32::MAX);
    let pages: Vec<(u32, lopdf::ObjectId)> = all.into_iter().take(limits.max_pdf_pages as usize).collect();
    let deadline = crate::Deadline::from_limits(limits);
    let limit = limits.max_entry_size.min(usize::MAX as u64) as usize;
    let mut out = String::new();
    let mut read: u32 = 0;
    let mut truncated = None;
    for (p, id) in pages {
        if deadline.check().is_err() {
            truncated = Some(Truncation::PdfTime { read, total, limit: limits.timeout });
            break;
        }
        let r = catch_unwind(AssertUnwindSafe(|| match crate::pdftext::page_text(doc, id, limit) {
            Some(t) => Ok(t),
            None => doc.extract_text_with_limit(&[p], limit),
        }));
        if let Ok(Ok(t)) = r {
            if out.len() + t.len() > limits.max_text_chars {
                truncated = Some(Truncation::PdfText { read, total, limit: limits.max_text_chars });
                break;
            }
            out.push_str(&t);
        }
        out.push('\x0c');
        read += 1;
    }
    if truncated.is_none() && total > limits.max_pdf_pages {
        truncated = Some(Truncation::PdfPages { read, total, limit: limits.max_pdf_pages });
    }
    if let Some(t) = &truncated {
        tracing::warn!(target: "paperless.parsers.utils", "PDF text is incomplete: {t}");
    }
    let out = out.replace('\0', "");
    PdfText { text: if out.is_empty() { None } else { Some(out) }, truncated }
}

/// [`extract_text_report`] without the truncation info (a truncation is still logged).
pub fn extract_text_from(doc: &Document, limits: &Limits) -> Option<String> {
    extract_text_report(doc, limits).text
}

/// `extract_pdf_text`.
pub fn extract_pdf_text(path: &Path, ctx: &ParseContext) -> Option<String> {
    extract_pdf_text_report(path, ctx).and_then(|r| r.text)
}

/// `extract_pdf_text` with truncation info; `None` if the PDF is unreadable.
pub fn extract_pdf_text_report(path: &Path, ctx: &ParseContext) -> Option<PdfText> {
    let doc = load_path(path, ctx)?;
    Some(extract_text_report(&doc, &ctx.limits))
}

fn is_ws_not_nl(c: char) -> bool {
    crate::pystr::py_isspace(c) && c != '\r' && c != '\n'
}

/// `post_process_text`.
pub fn post_process_text(text: Option<&str>) -> Option<String> {
    let text = text?;
    if text.is_empty() {
        return None;
    }
    // 1. ([^\S\r\n]+) -> " "
    let mut a = String::with_capacity(text.len());
    let mut in_ws = false;
    for c in text.chars() {
        if is_ws_not_nl(c) {
            if !in_ws {
                a.push(' ');
                in_ws = true;
            }
        } else {
            a.push(c);
            in_ws = false;
        }
    }
    // 2. ([\n\r]+)([^\S\n\r]+) -> \1
    let mut b = String::with_capacity(a.len());
    let mut prev_nl = false;
    let chars = a.chars().peekable();
    for c in chars {
        if c == ' ' && prev_nl {
            continue;
        }
        prev_nl = c == '\n' || c == '\r';
        b.push(c);
    }
    // 3. ([^\S\n\r]+)$ -> "" ($ = end or before trailing \n)
    let mut c = b;
    if c.ends_with(' ') {
        let t = c.trim_end_matches(' ').len();
        c.truncate(t);
    } else if c.ends_with('\n') {
        let body = &c[..c.len() - 1];
        if body.ends_with(' ') {
            let t = body.trim_end_matches(' ').len();
            c = format!("{}\n", &body[..t]);
        }
    }
    let result = crate::pystr::py_strip(&c).replace('\0', " ");
    if result.is_empty() { None } else { Some(result) }
}

/// `is_born_digital_text`.
pub fn is_born_digital_text(text: Option<&str>, tagged: bool) -> bool {
    match text {
        None | Some("") => false,
        Some(t) => tagged || t.chars().count() > PDF_TEXT_MIN_LENGTH,
    }
}

/// `pdf_born_digital_text`: (normalized text, born-digital?).
pub fn pdf_born_digital_text(path: &Path, ctx: &ParseContext) -> (Option<String>, bool) {
    let (text, bd, _) = pdf_born_digital_text_report(path, ctx);
    (text, bd)
}

/// [`pdf_born_digital_text`] plus the truncation, if a limit cut the text short
/// (see [`extract_text_report`]).
pub fn pdf_born_digital_text_report(path: &Path, ctx: &ParseContext) -> (Option<String>, bool, Option<Truncation>) {
    let Some(doc) = load_path(path, ctx) else {
        return (None, false, None);
    };
    let r = extract_text_report(&doc, &ctx.limits);
    let text = post_process_text(r.text.as_deref());
    let bd = text.is_some() && is_born_digital_text(text.as_deref(), is_tagged(&doc));
    (text, bd, r.truncated)
}

// ---------------------------------------------------------------------------
// XMP
// ---------------------------------------------------------------------------

fn xmp_bytes(doc: &Document, limits: &Limits) -> Option<Vec<u8>> {
    let cat = doc.catalog().ok()?;
    let m = cat.get(b"Metadata").ok()?;
    match deref(doc, m)? {
        Object::Stream(s) => {
            let lim = limits.max_entry_size.min(usize::MAX as u64) as usize;
            if s.dict.get(b"Filter").is_ok() {
                s.decompressed_content_with_limit(lim).ok().or_else(|| Some(s.content.clone()))
            } else {
                Some(s.content.clone())
            }
        }
        _ => None,
    }
}

/// Python `repr(str)`.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[derive(Debug, Clone)]
enum XmpVal {
    Text(String),
    List(Vec<Option<String>>),
    Set(Vec<Option<String>>),
}

impl XmpVal {
    fn to_py_string(&self) -> String {
        match self {
            XmpVal::Text(s) => s.clone(),
            XmpVal::List(v) => v.iter().map(|e| e.clone().unwrap_or_else(|| "None".into())).collect::<Vec<_>>().join(" "),
            XmpVal::Set(v) => {
                if v.is_empty() {
                    "set()".into()
                } else {
                    let items: Vec<String> = v.iter().map(|e| e.as_deref().map(py_repr).unwrap_or_else(|| "None".into())).collect();
                    format!("{{{}}}", items.join(", "))
                }
            }
        }
    }
}

fn subelements(node: &Elem) -> XmpVal {
    if let Some(alt) = node.find(NS_RDF, "Alt") {
        return XmpVal::Text(
            alt.children
                .first()
                .and_then(|c| c.text.clone())
                .unwrap_or_else(|| if alt.children.is_empty() { String::new() } else { "None".into() }),
        );
    }
    if let Some(bag) = node.find(NS_RDF, "Bag") {
        // first occurrence of each item, in order; membership through a hash set (PR-302)
        let mut seen: std::collections::HashSet<&Option<String>> = std::collections::HashSet::with_capacity(bag.children.len());
        let mut v: Vec<Option<String>> = Vec::new();
        for it in &bag.children {
            if seen.insert(&it.text) {
                v.push(it.text.clone());
            }
        }
        return XmpVal::Set(v);
    }
    if let Some(seq) = node.find(NS_RDF, "Seq") {
        return XmpVal::List(seq.children.iter().map(|c| c.text.clone()).collect());
    }
    XmpVal::Text(String::new())
}

fn elem_value(node: &Elem) -> XmpVal {
    if let Some(t) = &node.text
        && !crate::pystr::py_strip(t).is_empty()
    {
        return XmpVal::Text(t.clone());
    }
    subelements(node)
}

/// Most XMP entries [`xmp_entries`] returns (PR-302).
pub const MAX_XMP_ENTRIES: usize = 5_000;
/// Most bytes of XMP values (all entries together) [`xmp_entries`] returns (PR-302).
pub const MAX_XMP_VALUE_BYTES: usize = 8 * 1024 * 1024;

/// pikepdf `PdfMetadata.items()` → upstream `extract_pdf_metadata`.
///
/// Bounded: the XMP tree has at most 200 000 nodes, the work is linear in that, and the result
/// holds at most [`MAX_XMP_ENTRIES`] entries / [`MAX_XMP_VALUE_BYTES`] bytes of values (the rest
/// is dropped with a warning).
pub fn xmp_entries(xmp: &[u8], limits: &Limits) -> Vec<MetadataEntry> {
    if crate::pystr::py_strip(&String::from_utf8_lossy(xmp)).is_empty() {
        return Vec::new();
    }
    let root = match parse_dom(xmp, limits.max_depth, 200_000) {
        Ok(r) => r,
        Err(_) => {
            // pikepdf: second attempt without illegal bytes, otherwise empty XMP
            let cleaned: Vec<u8> = xmp.iter().copied().filter(|&b| matches!(b, 0x09 | 0x0a | 0x0d | 0x20..=0xff)).collect();
            match parse_dom(&cleaned, limits.max_depth, 200_000) {
                Ok(r) => r,
                Err(_) => return Vec::new(),
            }
        }
    };
    let Some(rdf) = root.find_descendant(NS_RDF, "RDF") else {
        return Vec::new();
    };
    let descs: Vec<&Elem> = rdf
        .children
        .iter()
        .filter(|d| {
            d.is(NS_RDF, "Description")
                && d.attrs.iter().any(|a| a.ns.as_deref() == Some(NS_RDF) && a.local == "about" && a.value.is_empty())
        })
        .collect();
    // PR-302: one pass builds "key -> first definition" (earlier Description first; inside one
    // Description attributes before child elements, as pikepdf's lookup does). Every value is
    // formatted once, however often its key occurs.
    enum Src<'a> {
        Attr(&'a str),
        Elem(&'a Elem),
    }
    type Key<'a> = (Option<&'a str>, &'a str);
    let mut first: HashMap<Key<'_>, Src<'_>> = HashMap::new();
    for d in &descs {
        for a in &d.attrs {
            first.entry((a.ns.as_deref(), a.local.as_str())).or_insert(Src::Attr(&a.value));
        }
        for c in &d.children {
            first.entry((c.ns.as_deref(), c.local.as_str())).or_insert(Src::Elem(c));
        }
    }
    let mut formatted: HashMap<Key<'_>, String> = HashMap::new();
    let mut out = Vec::new();
    let mut bytes = 0usize;
    // Keys in iteration order (attributes, then child elements per Description). A key that occurs
    // several times is listed several times with its first value, like pikepdf `items()`.
    'descs: for d in &descs {
        let attr_keys = d.attrs.iter().filter(|a| a.ns.as_deref() != Some(NS_RDF)).map(|a| (a.ns.as_deref(), a.local.as_str()));
        let child_keys = d.children.iter().map(|c| (c.ns.as_deref(), c.local.as_str()));
        for key in attr_keys.chain(child_keys) {
            let (Some(ns_uri), local) = key else { continue };
            let Some(src) = first.get(&key) else { continue };
            let Some((_, prefix)) = XMP_NAMESPACES.iter().find(|(u, _)| *u == ns_uri) else {
                tracing::warn!(target: "paperless.parsers.utils", "Error reading metadata key {{{ns_uri}}}{local}: unknown namespace");
                continue;
            };
            let val = formatted.entry(key).or_insert_with(|| match src {
                Src::Attr(v) => (*v).to_owned(),
                Src::Elem(c) => elem_value(c).to_py_string(),
            });
            if out.len() >= MAX_XMP_ENTRIES || bytes.saturating_add(val.len()) > MAX_XMP_VALUE_BYTES {
                tracing::warn!(
                    target: "paperless.parsers.utils",
                    "XMP metadata cut after {} entries ({} bytes): limit of {MAX_XMP_ENTRIES} entries / {MAX_XMP_VALUE_BYTES} bytes reached",
                    out.len(),
                    bytes
                );
                break 'descs;
            }
            bytes += val.len();
            out.push(MetadataEntry::new(ns_uri, *prefix, local, val.clone()));
        }
    }
    out
}

/// `extract_pdf_metadata`.
pub fn extract_pdf_metadata(path: &Path, ctx: &ParseContext) -> Vec<MetadataEntry> {
    let Some(doc) = load_path(path, ctx) else {
        tracing::warn!(target: "paperless.parsers.utils", "Could not open PDF metadata for {}", path.display());
        return Vec::new();
    };
    match xmp_bytes(&doc, &ctx.limits) {
        Some(x) => xmp_entries(&x, &ctx.limits),
        None => Vec::new(),
    }
}

pub const RASTER_MIME_TYPES: &[(&str, &str)] = &[
    ("application/pdf", ".pdf"),
    ("image/jpeg", ".jpg"),
    ("image/png", ".png"),
    ("image/tiff", ".tif"),
    ("image/gif", ".gif"),
    ("image/bmp", ".bmp"),
    ("image/webp", ".webp"),
    ("image/heic", ".heic"),
];

/// upstream `RasterisedDocumentParser` without OCR: PDF with its own text (born-digital) yields
/// that text; everything else needs OCR → [`ParseError::OcrRequired`].
#[derive(Debug, Default)]
pub struct RasterisedDocumentParser;

impl DocumentParser for RasterisedDocumentParser {
    fn class_name(&self) -> &'static str {
        "RasterisedDocumentParser"
    }
    fn name(&self) -> &'static str {
        "PaperRust Tesseract OCR Parser"
    }
    fn supported_mime_types(&self) -> &'static [(&'static str, &'static str)] {
        RASTER_MIME_TYPES
    }
    fn score(&self, mime_type: &str, _f: &str, _p: Option<&Path>) -> Option<i32> {
        RASTER_MIME_TYPES.iter().any(|(m, _)| *m == mime_type).then_some(10)
    }
    fn can_produce_archive(&self) -> bool {
        true
    }
    fn requires_pdf_rendition(&self) -> bool {
        false
    }
    fn parse(&self, path: &Path, mime_type: &str, ctx: &ParseContext) -> Result<ParsedDocument> {
        if mime_type != "application/pdf" {
            return Err(ParseError::OcrRequired);
        }
        let (text, born_digital, truncated) = pdf_born_digital_text_report(path, ctx);
        if !born_digital {
            return Err(ParseError::OcrRequired);
        }
        Ok(ParsedDocument { text: text.unwrap_or_default(), truncated: truncated.into_iter().collect(), ..Default::default() })
    }
    fn page_count(&self, path: &Path, mime_type: &str, ctx: &ParseContext) -> Option<u32> {
        if mime_type == "application/pdf" { get_page_count(path, ctx) } else { None }
    }
    fn extract_metadata(&self, path: &Path, mime_type: &str, ctx: &ParseContext) -> Vec<MetadataEntry> {
        if mime_type != "application/pdf" {
            return Vec::new();
        }
        extract_pdf_metadata(path, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_process() {
        // Python: `$` without MULTILINE matches only the end or before the last "\n"
        assert_eq!(post_process_text(Some("  a   b \n   c  \n")).as_deref(), Some("a b \nc"));
        assert_eq!(post_process_text(Some(" \x0c \n ")), None);
        // Values from upstream post_process_text (reference/venv)
        assert_eq!(post_process_text(Some("a \n")).as_deref(), Some("a"));
        assert_eq!(post_process_text(Some("x\r\n  y \r\n")).as_deref(), Some("x\r\ny"));
        assert_eq!(post_process_text(Some("\x0c a\x0cb ")).as_deref(), Some("a b"));
        assert_eq!(post_process_text(Some("a\u{a0}\u{a0}b\n\u{2028} c")).as_deref(), Some("a b\nc"));
        assert_eq!(post_process_text(None), None);
        assert_eq!(post_process_text(Some("a\0b")).as_deref(), Some("a b"));
    }

    #[test]
    fn born_digital() {
        assert!(!is_born_digital_text(None, true));
        assert!(is_born_digital_text(Some("kurz"), true));
        assert!(!is_born_digital_text(Some("kurz"), false));
        assert!(is_born_digital_text(Some(&"x".repeat(51)), false));
        assert!(!is_born_digital_text(Some(&"x".repeat(50)), false));
    }

    #[test]
    fn xmp_values() {
        let x = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:pdf="http://ns.adobe.com/pdf/1.3/" pdf:Producer="P" xmlns:foo="urn:foo" foo:x="1">
<dc:title><rdf:Alt><rdf:li xml:lang="x-default">T</rdf:li></rdf:Alt></dc:title>
<dc:creator><rdf:Seq><rdf:li>A</rdf:li><rdf:li>B</rdf:li></rdf:Seq></dc:creator>
<dc:subject><rdf:Bag><rdf:li>k1</rdf:li></rdf:Bag></dc:subject>
<dc:format>application/pdf</dc:format>
</rdf:Description><rdf:Description rdf:about="uuid:x" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:rights>R</dc:rights></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let e = xmp_entries(x, &Limits::default());
        let kv: Vec<(String, String)> = e.iter().map(|m| (format!("{}:{}", m.prefix, m.key), m.value.clone())).collect();
        assert_eq!(
            kv,
            vec![
                ("pdf:Producer".into(), "P".into()),
                ("dc:title".into(), "T".into()),
                ("dc:creator".into(), "A B".into()),
                ("dc:subject".into(), "{'k1'}".into()),
                ("dc:format".into(), "application/pdf".into()),
            ]
        );
    }

    /// PR-302: repeated keys keep pikepdf's listing (first value each time) but the value is
    /// formatted once; bag items are deduplicated in order; the result is capped.
    #[test]
    fn xmp_repeated_keys_and_caps() {
        let head = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#;
        let tail = "</rdf:RDF></x:xmpmeta>";
        let desc =
            |inner: &str| format!(r#"<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">{inner}</rdf:Description>"#);
        let x = format!(
            "{head}{}{}{tail}",
            desc(
                "<dc:format>first</dc:format><dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>"
            ),
            desc("<dc:format>second</dc:format><dc:rights>R</dc:rights>"),
        );
        let e = xmp_entries(x.as_bytes(), &Limits::default());
        let kv: Vec<(&str, &str)> = e.iter().map(|m| (m.key.as_str(), m.value.as_str())).collect();
        assert_eq!(kv, [("format", "first"), ("subject", "{'b', 'a'}"), ("format", "first"), ("rights", "R")]);

        // many repeated keys with a large value: entry cap and byte cap hold
        let many = format!("{head}{}{tail}", desc(&"<dc:format>v</dc:format>".repeat(MAX_XMP_ENTRIES + 50)));
        assert_eq!(xmp_entries(many.as_bytes(), &Limits::default()).len(), MAX_XMP_ENTRIES);
        let big = "x".repeat(1024 * 1024);
        let fat = format!("{head}{}{tail}", desc(&format!("<dc:format>{big}</dc:format>{}", "<dc:format>y</dc:format>".repeat(20))));
        let e = xmp_entries(fat.as_bytes(), &Limits::default());
        assert_eq!(e.len(), MAX_XMP_VALUE_BYTES / big.len());
        assert!(e.iter().map(|m| m.value.len()).sum::<usize>() <= MAX_XMP_VALUE_BYTES);
    }

    /// PDF with one Helvetica text line per page.
    fn multipage(texts: &[&str]) -> Document {
        use lopdf::{Stream, dictionary};
        let mut d = Document::with_version("1.5");
        let pages_id = d.new_object_id();
        let font = d.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
        });
        let mut kids = Vec::new();
        for t in texts {
            let c = d.add_object(Stream::new(dictionary! {}, format!("BT /F1 10 Tf 100 700 Td ({t}) Tj ET").into_bytes()));
            let page = d.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } }, "Contents" => c,
            });
            kids.push(Object::Reference(page));
        }
        let n = kids.len() as i64;
        d.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => n }));
        let cat = d.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        d.trailer.set("Root", cat);
        d
    }

    #[test]
    fn complete_extraction_reports_no_truncation() {
        let d = multipage(&["one", "two", "three"]);
        let r = extract_text_report(&d, &Limits::default());
        assert_eq!(r.truncated, None);
        let t = r.text.unwrap();
        assert!(t.contains("one") && t.contains("three"), "{t:?}");
    }

    #[test]
    fn page_limit_keeps_text_but_reports_truncation() {
        // Regression: the page limit used to return the first pages as if they were the whole document.
        let d = multipage(&["one", "two", "three"]);
        let limits = Limits { max_pdf_pages: 2, ..Limits::default() };
        let r = extract_text_report(&d, &limits);
        let t = r.text.unwrap();
        assert!(t.contains("two") && !t.contains("three"), "{t:?}");
        assert_eq!(r.truncated, Some(Truncation::PdfPages { read: 2, total: 3, limit: 2 }));
        assert!(r.truncated.unwrap().message().contains("only 2 of 3 pages"));
    }

    #[test]
    fn text_limit_keeps_text_but_reports_truncation() {
        let d = multipage(&["aaaaaaaaaa", "bbbbbbbbbb", "cccccccccc"]);
        let first = extract_text_report(&multipage(&["aaaaaaaaaa"]), &Limits::default()).text.unwrap();
        // room for the first page (+ form feed) but not for the second
        let limits = Limits { max_text_chars: first.len() + 2, ..Limits::default() };
        let r = extract_text_report(&d, &limits);
        assert!(r.text.unwrap().contains("aaaaaaaaaa"));
        assert_eq!(r.truncated, Some(Truncation::PdfText { read: 1, total: 3, limit: first.len() + 2 }));
    }

    #[test]
    fn time_limit_reports_truncation() {
        let d = multipage(&["one", "two"]);
        let limits = Limits { timeout: std::time::Duration::ZERO, ..Limits::default() };
        let r = extract_text_report(&d, &limits);
        // the very first check may still see "no time elapsed" on a coarse clock; the second cannot
        assert!(matches!(r.truncated, Some(Truncation::PdfTime { read: 0 | 1, total: 2, .. })), "{:?}", r.truncated);
        assert!(!r.text.unwrap_or_default().contains("two"));
    }
}
