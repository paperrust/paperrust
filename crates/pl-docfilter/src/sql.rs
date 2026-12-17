//! SQL building blocks (sea-query) for the document filters.
//!
//! The outer query must read `FROM "documents_document"` **without an alias**; all
//! correlated subqueries refer to `"documents_document"."<column>"` and
//! use their own aliases.

use sea_query::{Alias, Expr, ExprTrait, NullOrdering, Order, Query, SelectStatement, SimpleExpr};

/// Table name of the documents (outer query, without alias).
pub const DOC: &str = "documents_document";
pub const DOC_TAGS: &str = "documents_document_tags";
pub const TAG: &str = "documents_tag";
pub const CFI: &str = "documents_customfieldinstance";
pub const CF: &str = "documents_customfield";
pub const NOTE: &str = "documents_note";
pub const CORRESPONDENT: &str = "documents_correspondent";
pub const DOCTYPE: &str = "documents_documenttype";
pub const STORAGEPATH: &str = "documents_storagepath";

/// `"table"."column"`
pub fn col(table: &str, column: &str) -> SimpleExpr {
    Expr::col((Alias::new(table), Alias::new(column))).into()
}

/// `"documents_document"."column"`
pub fn doc_col(column: &str) -> SimpleExpr {
    col(DOC, column)
}

/// `SELECT 1 FROM <table> AS <alias>`
pub fn select_one_from(table: &str, alias: &str) -> SelectStatement {
    Query::select().expr(Expr::val(1)).from_as(Alias::new(table), Alias::new(alias)).to_owned()
}

pub fn exists(sel: SelectStatement) -> SimpleExpr {
    Expr::exists(sel)
}

/// Condition with Django's special cases `EmptyResultSet` (FALSE) and `FullResultSet` (TRUE).
#[derive(Debug, Clone)]
pub enum Cond {
    True,
    False,
    Expr(SimpleExpr),
}

impl Cond {
    pub fn and(self, other: Cond) -> Cond {
        match (self, other) {
            (Cond::False, _) | (_, Cond::False) => Cond::False,
            (Cond::True, o) | (o, Cond::True) => o,
            (Cond::Expr(a), Cond::Expr(b)) => Cond::Expr(a.and(b)),
        }
    }

    pub fn or(self, other: Cond) -> Cond {
        match (self, other) {
            (Cond::True, _) | (_, Cond::True) => Cond::True,
            (Cond::False, o) | (o, Cond::False) => o,
            (Cond::Expr(a), Cond::Expr(b)) => Cond::Expr(a.or(b)),
        }
    }

    pub fn negate(self) -> Cond {
        match self {
            Cond::True => Cond::False,
            Cond::False => Cond::True,
            Cond::Expr(e) => Cond::Expr(e.not()),
        }
    }

    /// Attach to the query as a `WHERE` condition.
    pub fn apply_to(self, q: &mut SelectStatement) {
        match self {
            Cond::True => {}
            Cond::False => {
                q.and_where(Expr::cust("FALSE"));
            }
            Cond::Expr(e) => {
                q.and_where(e);
            }
        }
    }

    pub fn into_expr(self) -> SimpleExpr {
        match self {
            Cond::True => Expr::cust("TRUE"),
            Cond::False => Expr::cust("FALSE"),
            Cond::Expr(e) => e,
        }
    }
}

impl From<SimpleExpr> for Cond {
    fn from(e: SimpleExpr) -> Self {
        Cond::Expr(e)
    }
}

/// Django's `prep_for_like_query`.
pub fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextLookup {
    IContains,
    IStartsWith,
    IEndsWith,
    IExact,
}

impl TextLookup {
    pub fn from_name(s: &str) -> Option<TextLookup> {
        Some(match s {
            "icontains" => TextLookup::IContains,
            "istartswith" => TextLookup::IStartsWith,
            "iendswith" => TextLookup::IEndsWith,
            "iexact" => TextLookup::IExact,
            _ => return None,
        })
    }
}

/// Django (PostgreSQL) `__icontains` etc.: `UPPER(col::text) LIKE UPPER(%s)`.
pub fn text_lookup(lhs: SimpleExpr, lookup: TextLookup, value: &str) -> SimpleExpr {
    let (op, pattern) = match lookup {
        TextLookup::IContains => ("LIKE", format!("%{}%", like_escape(value))),
        TextLookup::IStartsWith => ("LIKE", format!("{}%", like_escape(value))),
        TextLookup::IEndsWith => ("LIKE", format!("%{}", like_escape(value))),
        TextLookup::IExact => ("=", value.to_string()),
    };
    Expr::cust_with_exprs(format!("UPPER(($1)::text) {op} UPPER($2)"), [lhs, Expr::val(pattern).into()])
}

/// `effective_content` like `documents.versioning.annotate_effective_content`:
/// content of the newest (non-deleted) version, otherwise the document's own content.
pub fn effective_content() -> SimpleExpr {
    let sub = Query::select()
        .column((Alias::new("ec_v"), Alias::new("content")))
        .from_as(Alias::new(DOC), Alias::new("ec_v"))
        .and_where(col("ec_v", "root_document_id").eq(doc_col("id")))
        .and_where(col("ec_v", "deleted_at").is_null())
        .order_by_with_nulls((Alias::new("ec_v"), Alias::new("version_index")), Order::Desc, NullOrdering::Last)
        .order_by((Alias::new("ec_v"), Alias::new("id")), Order::Desc)
        .limit(1)
        .to_owned();
    Expr::cust_with_exprs("COALESCE(($1), $2)", [SimpleExpr::SubQuery(None, Box::new(sub.into_sub_query_statement())), doc_col("content")])
}

/// Scalar subquery as expression.
pub fn scalar(sel: SelectStatement) -> SimpleExpr {
    SimpleExpr::SubQuery(None, Box::new(sel.into_sub_query_statement()))
}

/// PaperRust folder view: document → folder (side table, no row = "Unsorted").
pub const DOC_FOLDER: &str = "paperrust_document_folder";
/// PaperRust folder tree (adjacency list).
pub const FOLDER: &str = "paperrust_folder";

/// `EXISTS (SELECT 1 FROM paperrust_document_folder pdf WHERE pdf.document_id = doc.id [AND folder in …])`
/// for a [`pl_domain::filter::FolderCond`]. `Tree` resolves the subfolders with a recursive CTE (one
/// uncorrelated subquery, hashed once).
///
/// [`FolderCond::Scoped`](pl_domain::filter::FolderCond::Scoped) (audit PR-342) counts only folders
/// the caller may see ([`folder_visible_sql`]): for `In`/`Any` the folder of the document, for `Tree`
/// every folder of the walk (start folders and each step), so a hidden folder neither confirms its
/// members nor reveals what hangs below it.
pub fn folder_exists(c: &pl_domain::filter::FolderCond) -> SimpleExpr {
    use pl_domain::filter::FolderCond;
    let mut c = c;
    let mut scope: Option<(i64, &[i64])> = None;
    while let FolderCond::Scoped { cond, user_id, subjects } = c {
        scope = Some((*user_id, subjects.as_slice()));
        c = cond.as_ref();
    }
    // `$1` = user id, `$2` = subjects as CSV (bound, one parameter for any number of groups)
    let binds = |uid: i64, subjects: &[i64]| -> [SimpleExpr; 2] {
        [Expr::val(uid).into(), Expr::val(subjects.iter().map(i64::to_string).collect::<Vec<_>>().join(",")).into()]
    };
    let mut sel = select_one_from(DOC_FOLDER, "pdf");
    sel.and_where(col("pdf", "document_id").eq(doc_col("id")));
    let member_visible = |sel: &mut SelectStatement| {
        if let Some((uid, subjects)) = scope {
            sel.and_where(Expr::cust_with_exprs(
                format!(
                    r#"EXISTS (SELECT 1 FROM "{FOLDER}" AS "pfv" WHERE "pfv"."id" = "pdf"."folder_id" AND {})"#,
                    folder_visible_sql("pfv")
                ),
                binds(uid, subjects),
            ));
        }
    };
    match c {
        FolderCond::Any => member_visible(&mut sel),
        FolderCond::In(ids) => {
            sel.and_where(col("pdf", "folder_id").is_in(ids.iter().copied()));
            member_visible(&mut sel);
        }
        FolderCond::Tree(ids) => {
            let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
            let list = if list.is_empty() { "NULL".to_string() } else { list };
            match scope {
                None => {
                    sel.and_where(Expr::cust(format!(
                        r#""pdf"."folder_id" IN (WITH RECURSIVE "pft"("id") AS (SELECT "pfr"."id" FROM "{FOLDER}" AS "pfr" WHERE "pfr"."id" IN ({list}) UNION SELECT "pfc"."id" FROM "{FOLDER}" AS "pfc" INNER JOIN "pft" ON "pfc"."parent_id" = "pft"."id") SELECT "pft"."id" FROM "pft")"#
                    )));
                }
                Some((uid, subjects)) => {
                    let (root_vis, child_vis) = (folder_visible_sql("pfr"), folder_visible_sql("pfc"));
                    sel.and_where(Expr::cust_with_exprs(
                        format!(
                            r#""pdf"."folder_id" IN (WITH RECURSIVE "pft"("id") AS (SELECT "pfr"."id" FROM "{FOLDER}" AS "pfr" WHERE "pfr"."id" IN ({list}) AND {root_vis} UNION SELECT "pfc"."id" FROM "{FOLDER}" AS "pfc" INNER JOIN "pft" ON "pfc"."parent_id" = "pft"."id" WHERE {child_vis}) SELECT "pft"."id" FROM "pft")"#
                        ),
                        binds(uid, subjects),
                    ));
                }
            }
        }
        // unwrapped above
        FolderCond::Scoped { .. } => {
            sel.and_where(Expr::cust("FALSE"));
        }
    }
    exists(sel)
}

/// Shares of a folder (same encoding as `paperrust_object_grant`: subject > 0 user, < 0 -group).
pub const FOLDER_GRANT: &str = "paperrust_folder_grant";

/// "Folder `alias` is visible to the caller" as SQL text with the placeholders `$1` (user id) and
/// `$2` (subjects `user_id,-group_id,…` as CSV): owner, folder without owner, or a share with the
/// view bit. Same rule as `pl_api_v2::folders::Access::cond(alias, BIT_VIEW)`; keep both in step.
pub fn folder_visible_sql(alias: &str) -> String {
    format!(
        r#"("{alias}"."owner_id" = $1 OR "{alias}"."owner_id" IS NULL OR EXISTS (SELECT 1 FROM "{FOLDER_GRANT}" AS "pfg" WHERE "pfg"."folder_id" = "{alias}"."id" AND "pfg"."subject" = ANY(string_to_array($2, ',')::bigint[]) AND "pfg"."perms" & 1 <> 0))"#
    )
}
