//! Deciding which scripts must be confirmed before they run.
//!
//! Two rules. Statements that destroy data wholesale — `DROP` of a table, database, schema,
//! sequence or role, `TRUNCATE`, `ALTER … DROP COLUMN|CONSTRAINT`, and
//! `DELETE` / `UPDATE` with no `WHERE` — are confirmed everywhere, because one stray Ctrl+Enter
//! is all it takes. On a server tagged production, *every* statement that changes something is
//! confirmed, so the environment tag protects rather than merely decorates.
//!
//! The check reads keywords outside string literals, quoted identifiers and comments, so
//! `SELECT 'drop table'` is not mistaken for a drop.

/// Why a script needs a second look: one line per statement that triggered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Risk {
    pub reasons: Vec<String>,
}

/// Whether `sql` only reads: a query, a plan of one, a setting, or transaction control.
/// Anything else (and `SELECT … INTO`, `FOR UPDATE`, a data-changing CTE, `EXPLAIN ANALYZE`
/// of a write) counts as a write on a read-only connection.
#[must_use]
pub fn is_read(sql: &str) -> bool {
    let words: Vec<String> = bare_words(sql).iter().map(|w| w.to_uppercase()).collect();
    let Some(first) = words.first().map(String::as_str) else {
        return true;
    };
    let has = |w: &str| words.iter().any(|x| x == w);
    let writes = || {
        ["INSERT", "UPDATE", "DELETE", "MERGE", "TRUNCATE", "COPY"]
            .iter()
            .any(|w| has(w))
    };
    match first {
        "SELECT" | "VALUES" | "TABLE" => {
            !has("INTO") && !(has("FOR") && has("UPDATE")) && !writes()
        },
        "WITH" => !writes() && !has("INTO"),
        "EXPLAIN" => !has("ANALYZE") || !writes(),
        "SHOW" | "SET" | "RESET" | "BEGIN" | "START" | "COMMIT" | "END" | "ROLLBACK"
        | "SAVEPOINT" | "RELEASE" | "LISTEN" | "UNLISTEN" | "FETCH" | "CLOSE" | "DECLARE"
        | "DISCARD" => true,
        _ => false,
    }
}

/// `KIND name` of a CREATE or DROP, upper-cased and without schema or `IF [NOT] EXISTS`, so a
/// DROP can be matched to a CREATE of the same object.
fn created_name(words: &[String]) -> Option<String> {
    let mut rest = words.iter().skip(1).map(String::as_str).filter(|w| {
        !matches!(
            *w,
            "IF" | "NOT" | "EXISTS" | "OR" | "REPLACE" | "TEMP" | "TEMPORARY" | "UNLOGGED"
        )
    });
    let mut kind = rest.next()?.to_owned();
    if kind == "MATERIALIZED" {
        kind = format!("MATERIALIZED {}", rest.next()?);
    }
    let name = rest.next()?;
    let name = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
    let name = name.split('(').next().unwrap_or(name);
    Some(format!("{kind} {name}"))
}

/// The confirmation `statements` need, if any. `production` is the server's environment tag.
#[must_use]
pub fn assess(statements: &[String], production: bool) -> Option<Risk> {
    let mut reasons = Vec::new();
    // Objects the script itself creates: dropping one later (a scratch table) loses nothing
    // that existed before the script ran.
    let mut made: Vec<String> = Vec::new();
    for sql in statements {
        let raw = bare_words(sql);
        let words: Vec<String> = raw.iter().map(|w| w.to_uppercase()).collect();
        if words.first().is_some_and(|w| w == "CREATE") {
            if let Some(name) = created_name(&words) {
                made.push(name);
            }
            continue;
        }
        if words.first().is_some_and(|w| w == "DROP")
            && let Some(name) = created_name(&words)
            && made.contains(&name)
        {
            continue;
        }
        let headline = |words: &[String]| named(words, &raw);
        let first = words.first().map_or("", String::as_str);
        let has = |w: &str| words.iter().any(|x| x == w);
        let reason = match first {
            "DROP" => match words.get(1).map(String::as_str).unwrap_or("") {
                // These hold no rows: dropping one loses a definition that can be recreated
                // (Show DDL has it), so only a production server asks first.
                "INDEX" | "VIEW" | "TRIGGER" | "POLICY" | "FUNCTION" | "PROCEDURE" | "TYPE"
                | "DOMAIN" | "EXTENSION" => {
                    production.then(|| format!("{} on a production server", headline(&words)))
                },
                "SEQUENCE" => Some(format!(
                    "{}: removes it and its current value",
                    headline(&words)
                )),
                "ROLE" | "USER" => Some(format!(
                    "{}: removes the role, its memberships and everything granted to it",
                    headline(&words)
                )),
                _ => Some(format!(
                    "{}: removes it and every row in it",
                    headline(&words)
                )),
            },
            "TRUNCATE" => Some(format!("{}: deletes every row", headline(&words))),
            "DELETE" if !has("WHERE") => Some(format!(
                "{} with no WHERE: deletes every row",
                headline(&words)
            )),
            "UPDATE" if !has("WHERE") => Some(format!(
                "{} with no WHERE: changes every row",
                headline(&words)
            )),
            "ALTER" if has("DROP") => {
                // `DROP DEFAULT` and `DROP NOT NULL` lose nothing; dropping a column or a
                // constraint does.
                let what = words
                    .iter()
                    .zip(words.iter().skip(1))
                    .find(|(a, b)| *a == "DROP" && matches!(b.as_str(), "COLUMN" | "CONSTRAINT"))
                    .map(|(_, b)| b.clone());
                what.map(|what| {
                    format!(
                        "{} … DROP {what}: removes part of the table",
                        headline(&words)
                    )
                })
                .or_else(|| {
                    (production).then(|| format!("{} on a production server", headline(&words)))
                })
            },
            _ if production && writes(first, &words) => {
                Some(format!("{} on a production server", headline(&words)))
            },
            _ => None,
        };
        if let Some(reason) = reason {
            reasons.push(reason);
        }
    }
    (!reasons.is_empty()).then_some(Risk { reasons })
}

/// Whether a statement can change data or schema.
fn writes(first: &str, words: &[String]) -> bool {
    match first {
        "SELECT" | "EXPLAIN" | "SHOW" | "VALUES" | "TABLE" | "BEGIN" | "START" | "COMMIT"
        | "END" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "SET" | "LISTEN" | "UNLISTEN" | "" => {
            false
        },
        // A CTE is read-only unless one of its parts writes.
        "WITH" => words
            .iter()
            .any(|w| matches!(w.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")),
        _ => true,
    }
}

/// The first few keywords, as a short label: `DELETE FROM`, `DROP TABLE`.
fn headline(words: &[String]) -> String {
    let take = match words.first().map(String::as_str) {
        Some("DELETE" | "DROP" | "TRUNCATE" | "ALTER" | "INSERT" | "CREATE") => 2,
        _ => 1,
    };
    words
        .iter()
        .take(take)
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The short label with the object it touches, as written: `DROP TABLE demo_sales`,
/// `DELETE FROM orders`. Without a readable name (a quoted one), just the label.
fn named(words: &[String], raw: &[String]) -> String {
    let label = headline(words);
    let at = |w: &str| words.iter().position(|x| x == w);
    let mut index = match words.first().map(String::as_str) {
        Some("DROP" | "TRUNCATE") if words.get(1).is_some_and(|w| w != "IF") => Some(2),
        Some("ALTER") => Some(2),
        Some("DELETE") => at("FROM").map(|i| i + 1),
        Some("UPDATE") => Some(1),
        _ => None,
    };
    if matches!(words.first().map(String::as_str), Some("TRUNCATE"))
        && words.get(1).map(String::as_str) != Some("TABLE")
    {
        index = Some(1);
    }
    if let Some(i) = index
        && words.get(i).map(String::as_str) == Some("IF")
    {
        // IF EXISTS
        index = Some(i + 2);
    }
    let name = index.and_then(|i| raw.get(i)).filter(|w| {
        !matches!(
            w.to_uppercase().as_str(),
            "CASCADE" | "RESTRICT" | "WHERE" | "SET" | "ONLY" | "DROP" | "ADD" | "ALTER"
        )
    });
    match (name, index) {
        // The words before the name are the label: `DROP TABLE IF EXISTS`, `TRUNCATE`.
        (Some(name), Some(i)) => format!("{} {name}", words[..i].join(" ")),
        _ => label,
    }
}

/// Bare words of `sql` as written (a dotted name stays one word), skipping literals, quoted
/// identifiers and comments.
fn bare_words(sql: &str) -> Vec<String> {
    let chars: Vec<char> = sql.chars().collect();
    let mut words = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            i += 1;
            while i < chars.len() {
                if chars[i] == c {
                    if chars.get(i + 1) == Some(&c) {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i += 1;
        } else if c == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric()
                    || chars[i] == '_'
                    || (chars[i] == '.'
                        && chars
                            .get(i + 1)
                            .is_some_and(|n| n.is_alphabetic() || *n == '_')))
            {
                i += 1;
            }
            words.push(chars[start..i].iter().collect::<String>());
        } else {
            i += 1;
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_told_from_writes() {
        for sql in [
            "SELECT * FROM t",
            "with x as (select 1) select * from x",
            "EXPLAIN SELECT 1",
            "SHOW search_path",
            "BEGIN",
            "select 'insert into t' as s",
        ] {
            assert!(is_read(sql), "{sql}");
        }
        for sql in [
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET a = 1",
            "CREATE TABLE t (a INT)",
            "SELECT * INTO t2 FROM t",
            "SELECT * FROM t FOR UPDATE",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "EXPLAIN ANALYZE DELETE FROM t",
            "VACUUM",
            "GRANT SELECT ON t TO r",
        ] {
            assert!(!is_read(sql), "{sql}");
        }
    }

    #[test]
    fn a_scratch_table_of_the_script_is_not_a_loss() {
        let script = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert!(
            assess(
                &script(&[
                    "CREATE TABLE t (id INT)",
                    "INSERT INTO t VALUES (1)",
                    "DROP TABLE t"
                ]),
                false
            )
            .is_none()
        );
        assert!(
            assess(
                &script(&[
                    "CREATE TABLE IF NOT EXISTS public.t(id INT)",
                    "DROP TABLE IF EXISTS t"
                ]),
                false
            )
            .is_none()
        );
        assert!(assess(&script(&["CREATE TABLE a (id INT)", "DROP TABLE b"]), false).is_some());
    }

    fn check(sql: &str, production: bool) -> Option<Vec<String>> {
        assess(&[sql.to_owned()], production).map(|r| r.reasons)
    }

    #[test]
    fn destructive_statements_are_always_confirmed() {
        assert!(check("DROP TABLE orders", false).is_some());
        assert!(check("DROP INDEX ix_orders_ref", false).is_none());
        assert!(check("DROP INDEX ix_orders_ref", true).is_some());
        assert!(check("DROP ROLE analyst", false).is_some());
        assert!(check("truncate orders", false).is_some());
        assert!(check("DELETE FROM orders", false).is_some());
        assert!(check("update orders set note = null", false).is_some());
        assert!(check("ALTER TABLE orders DROP COLUMN note", false).is_some());
        assert!(check("ALTER TABLE orders DROP CONSTRAINT orders_pkey", false).is_some());
    }

    #[test]
    fn reasons_name_the_object() {
        let r = check("DROP TABLE IF EXISTS public.demo_sales", false).unwrap_or_default();
        assert_eq!(
            r[0],
            "DROP TABLE IF EXISTS public.demo_sales: removes it and every row in it"
        );
        let r = check("delete from orders", false).unwrap_or_default();
        assert_eq!(r[0], "DELETE FROM orders with no WHERE: deletes every row");
        let r = check("TRUNCATE logs", false).unwrap_or_default();
        assert_eq!(r[0], "TRUNCATE logs: deletes every row");
    }

    #[test]
    fn dropping_a_default_or_null_rule_loses_nothing() {
        assert!(check("ALTER TABLE t ALTER COLUMN c DROP DEFAULT", false).is_none());
        assert!(check("ALTER TABLE t ALTER COLUMN c DROP NOT NULL", false).is_none());
        assert!(
            check("ALTER TABLE t ALTER COLUMN c DROP DEFAULT", true).is_some(),
            "but production asks"
        );
    }

    #[test]
    fn scoped_changes_pass_on_a_dev_server() {
        assert!(check("DELETE FROM orders WHERE id = 3", false).is_none());
        assert!(check("UPDATE orders SET note = 'x' WHERE id = 3", false).is_none());
        assert!(check("INSERT INTO orders VALUES (1)", false).is_none());
        assert!(check("ALTER TABLE orders ADD COLUMN x int", false).is_none());
    }

    #[test]
    fn words_inside_literals_and_comments_do_not_count() {
        assert!(check("SELECT 'drop table x'", false).is_none());
        assert!(check("-- DROP TABLE x\nSELECT 1", false).is_none());
        assert!(
            check("DELETE FROM t /* WHERE */", false).is_some(),
            "a commented WHERE is no WHERE"
        );
        assert!(check("UPDATE t SET a = 'where' ", false).is_some());
    }

    #[test]
    fn production_confirms_every_write_but_not_reads() {
        assert!(check("INSERT INTO orders VALUES (1)", true).is_some());
        assert!(check("UPDATE t SET a = 1 WHERE id = 2", true).is_some());
        assert!(check("SELECT * FROM t", true).is_none());
        assert!(check("WITH x AS (SELECT 1) SELECT * FROM x", true).is_none());
        assert!(
            check(
                "WITH d AS (DELETE FROM t WHERE id = 1 RETURNING *) SELECT * FROM d",
                true
            )
            .is_some()
        );
        assert!(check("COMMIT", true).is_none());
    }

    #[test]
    fn reasons_name_the_statement() {
        let reasons = check("delete from orders", false).unwrap();
        assert_eq!(
            reasons,
            vec!["DELETE FROM orders with no WHERE: deletes every row"]
        );
    }
}
