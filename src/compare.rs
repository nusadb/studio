//! Schema compare and data compare: what differs between two databases (or two schemas, or
//! two tables), and the script that makes the target match the source.

use crate::backend::quote_ident;
use std::collections::{BTreeMap, BTreeSet};

// ── Schema ─────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapKey {
    pub name: String,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapFk {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    pub on_delete: String,
    pub on_update: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapIndex {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
    /// For an HNSW index on a vector column: its operator class (`vector_cosine_ops` …).
    pub hnsw: Option<String>,
    /// The server's own CREATE INDEX text, when it gives one (0.1.0-beta.22 on). It keeps
    /// what the column list loses: DESC, expressions and a partial index's WHERE.
    pub definition: Option<String>,
}

impl SnapIndex {
    /// The part of the definition after the table: `USING btree (total DESC) WHERE …`.
    fn tail(&self) -> Option<String> {
        let def = self.definition.as_deref()?;
        let at = def.find(" USING ")?;
        Some(
            def[at + 1..]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    /// How the list shows the index: its columns, or the definition's tail when there is one.
    fn said(&self) -> String {
        let unique = if self.unique { "unique " } else { "" };
        match self.tail() {
            Some(tail) => format!("{unique}{tail}"),
            None => format!("{unique}({})", self.columns.join(", ")),
        }
    }

    /// Whether two indexes of the same name are built the same way. Definitions are compared
    /// when both sides have one; an older server has only the columns.
    fn same_as(&self, other: &Self) -> bool {
        if self.unique != other.unique || self.hnsw != other.hnsw {
            return false;
        }
        match (self.tail(), other.tail()) {
            (Some(a), Some(b)) => a == b,
            _ => self.columns == other.columns,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapCheck {
    pub name: String,
    pub clause: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapSequence {
    pub schema: String,
    pub name: String,
    pub start: String,
    pub increment: String,
    pub min: String,
    pub max: String,
    pub cycle: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapTable {
    pub schema: String,
    pub name: String,
    pub columns: Vec<SnapColumn>,
    pub primary_key: Option<SnapKey>,
    pub uniques: Vec<SnapKey>,
    pub checks: Vec<SnapCheck>,
    pub foreign_keys: Vec<SnapFk>,
    /// Indexes made with CREATE INDEX; those behind a constraint are left out.
    pub indexes: Vec<SnapIndex>,
    /// How a partitioned table is split, e.g. `RANGE (d)`.
    pub partition_by: Option<String>,
    /// For a partition: its parent's schema and name, and its bound (`FOR VALUES …`, `DEFAULT`).
    pub partition_of: Option<(String, String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapView {
    pub schema: String,
    pub name: String,
    pub definition: String,
}

/// The structure of one database, as far as compare looks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub tables: Vec<SnapTable>,
    pub views: Vec<SnapView>,
    pub sequences: Vec<SnapSequence>,
    pub routines: Vec<SnapRoutine>,
    /// Every schema of the database, an empty one too: a new database is the usual target of a
    /// transfer and holds nothing yet.
    pub schemas: Vec<String>,
}

/// A function or procedure, as the catalog gives it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapRoutine {
    pub schema: String,
    pub name: String,
    pub procedure: bool,
    /// `x integer, OUT total numeric(10,2)`.
    pub params: String,
    /// The return type of a function; empty for a procedure.
    pub returns: String,
    pub language: String,
    /// Empty when the server does not show it (a routine of another owner).
    pub body: String,
}

impl SnapRoutine {
    const fn noun(&self) -> &'static str {
        if self.procedure {
            "procedure"
        } else {
            "function"
        }
    }

    fn signature(&self) -> String {
        if self.procedure {
            format!("({})", self.params)
        } else {
            format!("({}) → {}", self.params, self.returns)
        }
    }

    fn create(&self, to: &str) -> String {
        let name = qualified(to, &self.name);
        let body = self.body.trim();
        if self.procedure {
            format!(
                "CREATE OR REPLACE PROCEDURE {name}({})\nLANGUAGE {}\nAS $$\n{body}\n$$",
                self.params, self.language
            )
        } else {
            format!(
                "CREATE OR REPLACE FUNCTION {name}({})\nRETURNS {}\nLANGUAGE {}\nAS $$\n{body}\n$$",
                self.params, self.returns, self.language
            )
        }
    }

    fn drop(&self, to: &str) -> String {
        format!(
            "DROP {} {}",
            self.noun().to_uppercase(),
            qualified(to, &self.name)
        )
    }
}

impl Snapshot {
    /// The schemas it holds, sorted.
    #[must_use]
    pub fn schemas(&self) -> Vec<String> {
        let set: BTreeSet<&str> = self
            .tables
            .iter()
            .map(|t| t.schema.as_str())
            .chain(self.views.iter().map(|v| v.schema.as_str()))
            .chain(self.sequences.iter().map(|q| q.schema.as_str()))
            .chain(self.routines.iter().map(|r| r.schema.as_str()))
            .chain(self.schemas.iter().map(String::as_str))
            .collect();
        set.into_iter().map(str::to_owned).collect()
    }
}

/// How an object of the source stands in the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Only in the source: the script creates it.
    Missing,
    /// Only in the target: the script drops it.
    Extra,
    /// In both, not the same: the script changes it.
    Different,
}

/// One difference and the statements that remove it, each with its place in the script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub change: Change,
    /// "table", "column", "primary key", "unique", "foreign key", "index", "view".
    pub kind: &'static str,
    pub object: String,
    pub detail: String,
    pub sql: Vec<(u8, String)>,
}

// Where a statement goes in the script: what depends on a thing is dropped before it and
// created after it.
// Routines come before tables (column defaults and triggers call them) and go after them.
const DROP_FK: u8 = 0;
const DROP_VIEW: u8 = 1;
const DROP_INDEX: u8 = 2;
const DROP_KEY: u8 = 3;
const DROP_COLUMN: u8 = 4;
const DROP_TABLE: u8 = 5;
const DROP_ROUTINE: u8 = 6;
const DROP_SEQUENCE: u8 = 7;
const CREATE_SEQUENCE: u8 = 8;
const CREATE_ROUTINE: u8 = 9;
const CREATE_TABLE: u8 = 10;
const CREATE_PARTITION: u8 = 11;
const ADD_COLUMN: u8 = 12;
const ALTER_COLUMN: u8 = 13;
const ADD_KEY: u8 = 14;
const CREATE_INDEX: u8 = 15;
const ADD_FK: u8 = 16;
const CREATE_VIEW: u8 = 17;

/// The sequence a default draws from (`nextval('orders_id_seq')`), made first when missing.
fn sequence_for(column: &SnapColumn, to: &str) -> Option<(u8, String)> {
    let d = column.default.as_deref()?;
    let start = d.to_lowercase().find("nextval('")? + "nextval('".len();
    let rest = &d[start..];
    let name = &rest[..rest.find('\'')?];
    let name = match name.split_once('.') {
        Some((schema, seq)) => qualified(schema.trim_matches('"'), seq.trim_matches('"')),
        None => qualified(to, name.trim_matches('"')),
    };
    Some((
        CREATE_SEQUENCE,
        format!("CREATE SEQUENCE IF NOT EXISTS {name}"),
    ))
}

fn qualified(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ident(schema), quote_ident(name))
}

fn list(columns: &[String]) -> String {
    columns
        .iter()
        .map(|c| quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ")
}

fn column_clause(c: &SnapColumn) -> String {
    let mut out = format!("{} {}", quote_ident(&c.name), c.data_type);
    if !c.nullable {
        out.push_str(" NOT NULL");
    }
    if let Some(d) = &c.default {
        out.push_str(" DEFAULT ");
        out.push_str(d);
    }
    out
}

/// `CONSTRAINT … FOREIGN KEY … REFERENCES …`; a reference inside the compared schema `from`
/// points into the target schema `to`.
fn fk_clause(fk: &SnapFk, from: &str, to: &str) -> String {
    let target = match fk.ref_table.split_once('.') {
        Some((s, t)) if s != from => qualified(s, t),
        Some((_, t)) => qualified(to, t),
        None => qualified(to, &fk.ref_table),
    };
    let mut out = format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {target} ({})",
        quote_ident(&fk.name),
        list(&fk.columns),
        list(&fk.ref_columns)
    );
    for (what, rule) in [("DELETE", &fk.on_delete), ("UPDATE", &fk.on_update)] {
        let rule = rule.trim();
        if !rule.is_empty() && !rule.eq_ignore_ascii_case("NO ACTION") {
            out.push_str(&format!(" ON {what} {rule}"));
        }
    }
    out
}

/// The script's text for an index on `table`.
fn index_sql(table: &str, ix: &SnapIndex) -> String {
    if let (Some(opclass), [column]) = (&ix.hnsw, ix.columns.as_slice()) {
        return format!(
            "CREATE INDEX {} ON {table} USING hnsw ({} {opclass})",
            quote_ident(&ix.name),
            quote_ident(column)
        );
    }
    if let Some(tail) = ix.tail() {
        return format!(
            "CREATE {}INDEX {} ON {table} {tail}",
            if ix.unique { "UNIQUE " } else { "" },
            quote_ident(&ix.name)
        );
    }
    format!(
        "CREATE {}INDEX {} ON {table} ({})",
        if ix.unique { "UNIQUE " } else { "" },
        quote_ident(&ix.name),
        list(&ix.columns)
    )
}

fn create_table(t: &SnapTable, schema: &str) -> String {
    // A partition takes its columns from the parent, which lives in the same schema.
    if let Some((parent_schema, parent, bound)) = &t.partition_of {
        let parent = if *parent_schema == t.schema {
            qualified(schema, parent)
        } else {
            qualified(parent_schema, parent)
        };
        return format!(
            "CREATE TABLE {} PARTITION OF {parent} {bound}",
            qualified(schema, &t.name)
        );
    }
    let mut parts: Vec<String> = t.columns.iter().map(column_clause).collect();
    if let Some(pk) = &t.primary_key {
        parts.push(format!(
            "CONSTRAINT {} PRIMARY KEY ({})",
            quote_ident(&pk.name),
            list(&pk.columns)
        ));
    }
    for u in &t.uniques {
        parts.push(format!(
            "CONSTRAINT {} UNIQUE ({})",
            quote_ident(&u.name),
            list(&u.columns)
        ));
    }
    for c in &t.checks {
        parts.push(format!(
            "CONSTRAINT {} CHECK ({})",
            quote_ident(&c.name),
            c.clause
        ));
    }
    let split = t
        .partition_by
        .as_ref()
        .map(|key| format!(" PARTITION BY {key}"))
        .unwrap_or_default();
    format!(
        "CREATE TABLE {} (\n    {}\n){split}",
        qualified(schema, &t.name),
        parts.join(",\n    ")
    )
}

/// Every difference between `source` (schema `from`) and `target` (schema `to`), tables first,
/// in name order. The statements make the target match the source.
#[must_use]
pub fn diff(source: &Snapshot, from: &str, target: &Snapshot, to: &str) -> Vec<Difference> {
    let mut out = Vec::new();
    // Sequences first: a CREATE SEQUENCE here comes before the `IF NOT EXISTS` one a serial
    // column of a new table brings.
    sequence_diff(source, from, target, to, &mut out);
    let tables = |s: &Snapshot, schema: &str| -> BTreeMap<String, SnapTable> {
        s.tables
            .iter()
            .filter(|t| t.schema == schema)
            .map(|t| (t.name.clone(), t.clone()))
            .collect()
    };
    let (src, dst) = (tables(source, from), tables(target, to));
    for (name, s) in &src {
        match dst.get(name) {
            None => {
                let mut sql: Vec<(u8, String)> = s
                    .columns
                    .iter()
                    .filter_map(|c| sequence_for(c, to))
                    .collect();
                let phase = if s.partition_of.is_some() {
                    CREATE_PARTITION
                } else {
                    CREATE_TABLE
                };
                sql.push((phase, create_table(s, to)));
                let table = qualified(to, name);
                sql.extend(
                    s.indexes
                        .iter()
                        .map(|ix| (CREATE_INDEX, index_sql(&table, ix))),
                );
                sql.extend(s.foreign_keys.iter().map(|fk| {
                    (
                        ADD_FK,
                        format!("ALTER TABLE {table} ADD {}", fk_clause(fk, from, to)),
                    )
                }));
                out.push(Difference {
                    change: Change::Missing,
                    kind: "table",
                    object: name.clone(),
                    detail: columns_said(s.columns.len()),
                    sql,
                });
            },
            Some(d) => table_diff(s, d, from, to, &mut out),
        }
    }
    for (name, d) in &dst {
        if !src.contains_key(name) {
            let mut sql = vec![(DROP_TABLE, format!("DROP TABLE {}", qualified(to, name)))];
            // Its foreign keys go first, so the order of the drops never matters.
            sql.extend(d.foreign_keys.iter().map(|fk| {
                (
                    DROP_FK,
                    format!(
                        "ALTER TABLE {} DROP CONSTRAINT {}",
                        qualified(to, name),
                        quote_ident(&fk.name)
                    ),
                )
            }));
            out.push(Difference {
                change: Change::Extra,
                kind: "table",
                object: name.clone(),
                detail: columns_said(d.columns.len()),
                sql,
            });
        }
    }
    view_diff(source, from, target, to, &mut out);
    routine_diff(source, from, target, to, &mut out);
    out
}

fn table_diff(s: &SnapTable, d: &SnapTable, from: &str, to: &str, out: &mut Vec<Difference>) {
    let table = qualified(to, &s.name);
    let at = |what: &str| format!("{}.{what}", s.name);
    // A partition's columns follow its parent's; changing the parent changes them.
    let follows_parent = s.partition_of.is_some() && d.partition_of.is_some();
    let columns: &[SnapColumn] = if follows_parent { &[] } else { &s.columns };
    for c in columns {
        match d.columns.iter().find(|x| x.name == c.name) {
            None => out.push(Difference {
                change: Change::Missing,
                kind: "column",
                object: at(&c.name),
                detail: column_clause(c),
                sql: sequence_for(c, to)
                    .into_iter()
                    .chain([(
                        ADD_COLUMN,
                        format!("ALTER TABLE {table} ADD COLUMN {}", column_clause(c)),
                    )])
                    .collect(),
            }),
            Some(x) if x != c => {
                let name = quote_ident(&c.name);
                let mut sql = Vec::new();
                let mut said = Vec::new();
                if !x.data_type.eq_ignore_ascii_case(&c.data_type) {
                    said.push(format!("type {} → {}", x.data_type, c.data_type));
                    sql.push((
                        ALTER_COLUMN,
                        format!(
                            "ALTER TABLE {table} ALTER COLUMN {name} TYPE {}",
                            c.data_type
                        ),
                    ));
                }
                if x.nullable != c.nullable {
                    said.push(if c.nullable { "nullable" } else { "NOT NULL" }.to_owned());
                    sql.push((
                        ALTER_COLUMN,
                        format!(
                            "ALTER TABLE {table} ALTER COLUMN {name} {} NOT NULL",
                            if c.nullable { "DROP" } else { "SET" }
                        ),
                    ));
                }
                if x.default != c.default {
                    said.push(format!(
                        "default {} → {}",
                        x.default.as_deref().unwrap_or("none"),
                        c.default.as_deref().unwrap_or("none")
                    ));
                    sql.push((
                        ALTER_COLUMN,
                        match &c.default {
                            Some(v) => {
                                format!("ALTER TABLE {table} ALTER COLUMN {name} SET DEFAULT {v}")
                            },
                            None => format!("ALTER TABLE {table} ALTER COLUMN {name} DROP DEFAULT"),
                        },
                    ));
                }
                if !sql.is_empty() {
                    out.push(Difference {
                        change: Change::Different,
                        kind: "column",
                        object: at(&c.name),
                        detail: said.join(", "),
                        sql,
                    });
                }
            },
            Some(_) => {},
        }
    }
    for x in d.columns.iter().filter(|_| !follows_parent) {
        if !s.columns.iter().any(|c| c.name == x.name) {
            out.push(Difference {
                change: Change::Extra,
                kind: "column",
                object: at(&x.name),
                detail: column_clause(x),
                sql: vec![(
                    DROP_COLUMN,
                    format!("ALTER TABLE {table} DROP COLUMN {}", quote_ident(&x.name)),
                )],
            });
        }
    }

    // Keys are compared by their columns; a renamed but otherwise equal key is not a change.
    let key_cols = |k: &Option<SnapKey>| k.as_ref().map(|k| k.columns.clone());
    if key_cols(&s.primary_key) != key_cols(&d.primary_key) {
        let mut sql = Vec::new();
        if let Some(old) = &d.primary_key {
            sql.push((
                DROP_KEY,
                format!(
                    "ALTER TABLE {table} DROP CONSTRAINT {}",
                    quote_ident(&old.name)
                ),
            ));
        }
        if let Some(new) = &s.primary_key {
            sql.push((
                ADD_KEY,
                format!(
                    "ALTER TABLE {table} ADD CONSTRAINT {} PRIMARY KEY ({})",
                    quote_ident(&new.name),
                    list(&new.columns)
                ),
            ));
        }
        let shown = |k: &Option<SnapKey>| {
            k.as_ref().map_or_else(
                || "none".to_owned(),
                |k| format!("({})", k.columns.join(", ")),
            )
        };
        out.push(Difference {
            change: match (&s.primary_key, &d.primary_key) {
                (Some(_), None) => Change::Missing,
                (None, Some(_)) => Change::Extra,
                _ => Change::Different,
            },
            kind: "primary key",
            object: s.name.clone(),
            detail: format!("{} → {}", shown(&d.primary_key), shown(&s.primary_key)),
            sql,
        });
    }
    for u in &s.uniques {
        if !d.uniques.iter().any(|x| x.columns == u.columns) {
            out.push(Difference {
                change: Change::Missing,
                kind: "unique",
                object: at(&u.name),
                detail: format!("({})", u.columns.join(", ")),
                sql: vec![(
                    ADD_KEY,
                    format!(
                        "ALTER TABLE {table} ADD CONSTRAINT {} UNIQUE ({})",
                        quote_ident(&u.name),
                        list(&u.columns)
                    ),
                )],
            });
        }
    }
    for x in &d.uniques {
        if !s.uniques.iter().any(|u| u.columns == x.columns) {
            out.push(Difference {
                change: Change::Extra,
                kind: "unique",
                object: at(&x.name),
                detail: format!("({})", x.columns.join(", ")),
                sql: vec![(
                    DROP_KEY,
                    format!(
                        "ALTER TABLE {table} DROP CONSTRAINT {}",
                        quote_ident(&x.name)
                    ),
                )],
            });
        }
    }

    let add_check = |c: &SnapCheck| {
        (
            ADD_KEY,
            format!(
                "ALTER TABLE {table} ADD CONSTRAINT {} CHECK ({})",
                quote_ident(&c.name),
                c.clause
            ),
        )
    };
    let drop_check = |c: &SnapCheck| {
        (
            DROP_KEY,
            format!(
                "ALTER TABLE {table} DROP CONSTRAINT {}",
                quote_ident(&c.name)
            ),
        )
    };
    for c in &s.checks {
        match d.checks.iter().find(|x| x.name == c.name) {
            None => out.push(Difference {
                change: Change::Missing,
                kind: "check",
                object: at(&c.name),
                detail: c.clause.clone(),
                sql: vec![add_check(c)],
            }),
            Some(x) if !same_body(&x.clause, &c.clause) => out.push(Difference {
                change: Change::Different,
                kind: "check",
                object: at(&c.name),
                detail: format!("{} → {}", x.clause, c.clause),
                sql: vec![drop_check(x), add_check(c)],
            }),
            Some(_) => {},
        }
    }
    for x in &d.checks {
        if !s.checks.iter().any(|c| c.name == x.name) {
            out.push(Difference {
                change: Change::Extra,
                kind: "check",
                object: at(&x.name),
                detail: x.clause.clone(),
                sql: vec![drop_check(x)],
            });
        }
    }

    // Foreign keys and indexes by name.
    for fk in &s.foreign_keys {
        let add = (
            ADD_FK,
            format!("ALTER TABLE {table} ADD {}", fk_clause(fk, from, to)),
        );
        let same = |x: &SnapFk| {
            x.columns == fk.columns
                && strip_schema(&x.ref_table) == strip_schema(&fk.ref_table)
                && x.ref_columns == fk.ref_columns
                && x.on_delete == fk.on_delete
                && x.on_update == fk.on_update
        };
        match d.foreign_keys.iter().find(|x| x.name == fk.name) {
            None => out.push(Difference {
                change: Change::Missing,
                kind: "foreign key",
                object: at(&fk.name),
                detail: fk_said(fk),
                sql: vec![add],
            }),
            Some(x) if !same(x) => out.push(Difference {
                change: Change::Different,
                kind: "foreign key",
                object: at(&fk.name),
                detail: format!("{} → {}", fk_said(x), fk_said(fk)),
                sql: vec![
                    (
                        DROP_FK,
                        format!(
                            "ALTER TABLE {table} DROP CONSTRAINT {}",
                            quote_ident(&x.name)
                        ),
                    ),
                    add,
                ],
            }),
            Some(_) => {},
        }
    }
    for x in &d.foreign_keys {
        if !s.foreign_keys.iter().any(|f| f.name == x.name) {
            out.push(Difference {
                change: Change::Extra,
                kind: "foreign key",
                object: at(&x.name),
                detail: fk_said(x),
                sql: vec![(
                    DROP_FK,
                    format!(
                        "ALTER TABLE {table} DROP CONSTRAINT {}",
                        quote_ident(&x.name)
                    ),
                )],
            });
        }
    }
    for ix in &s.indexes {
        match d.indexes.iter().find(|x| x.name == ix.name) {
            None => out.push(Difference {
                change: Change::Missing,
                kind: "index",
                object: at(&ix.name),
                detail: ix.said(),
                sql: vec![(CREATE_INDEX, index_sql(&table, ix))],
            }),
            Some(x) if !x.same_as(ix) => out.push(Difference {
                change: Change::Different,
                kind: "index",
                object: at(&ix.name),
                detail: format!("{} → {}", x.said(), ix.said()),
                sql: vec![
                    (DROP_INDEX, format!("DROP INDEX {}", quote_ident(&x.name))),
                    (CREATE_INDEX, index_sql(&table, ix)),
                ],
            }),
            Some(_) => {},
        }
    }
    for x in &d.indexes {
        if !s.indexes.iter().any(|i| i.name == x.name) {
            out.push(Difference {
                change: Change::Extra,
                kind: "index",
                object: at(&x.name),
                detail: x.said(),
                sql: vec![(DROP_INDEX, format!("DROP INDEX {}", quote_ident(&x.name)))],
            });
        }
    }
}

fn columns_said(n: usize) -> String {
    if n == 1 {
        "1 column".to_owned()
    } else {
        format!("{n} columns")
    }
}

fn strip_schema(table: &str) -> &str {
    table.split_once('.').map_or(table, |(_, t)| t)
}

fn fk_said(fk: &SnapFk) -> String {
    let mut out = format!(
        "({}) → {}({})",
        fk.columns.join(", "),
        strip_schema(&fk.ref_table),
        fk.ref_columns.join(", ")
    );
    if !fk.on_delete.is_empty() && fk.on_delete != "NO ACTION" {
        out.push_str(&format!(" on delete {}", fk.on_delete.to_lowercase()));
    }
    if !fk.on_update.is_empty() && fk.on_update != "NO ACTION" {
        out.push_str(&format!(" on update {}", fk.on_update.to_lowercase()));
    }
    out
}

/// Whitespace and case do not make two view bodies different.
fn same_body(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches(';')
            .to_lowercase()
    };
    norm(a) == norm(b)
}

fn sequence_sql(q: &SnapSequence, to: &str) -> String {
    let mut out = format!("CREATE SEQUENCE {}", qualified(to, &q.name));
    for (word, v) in [
        ("START WITH", &q.start),
        ("INCREMENT BY", &q.increment),
        ("MINVALUE", &q.min),
        ("MAXVALUE", &q.max),
    ] {
        if !v.is_empty() {
            out.push_str(&format!(" {word} {v}"));
        }
    }
    if q.cycle {
        out.push_str(" CYCLE");
    }
    out
}

fn sequence_diff(
    source: &Snapshot,
    from: &str,
    target: &Snapshot,
    to: &str,
    out: &mut Vec<Difference>,
) {
    let of = |s: &Snapshot, schema: &str| -> BTreeMap<String, SnapSequence> {
        s.sequences
            .iter()
            .filter(|q| q.schema == schema)
            .map(|q| (q.name.clone(), q.clone()))
            .collect()
    };
    let (src, dst) = (of(source, from), of(target, to));
    let said = |q: &SnapSequence| {
        format!(
            "start {} · increment {}{}",
            q.start,
            q.increment,
            if q.cycle { " · cycle" } else { "" }
        )
    };
    for (name, q) in &src {
        match dst.get(name) {
            None => out.push(Difference {
                change: Change::Missing,
                kind: "sequence",
                object: name.clone(),
                detail: said(q),
                sql: vec![(CREATE_SEQUENCE, sequence_sql(q, to))],
            }),
            // Where a sequence stands now is data, not structure: only its rules count.
            Some(x)
                if x.increment != q.increment
                    || x.min != q.min
                    || x.max != q.max
                    || x.cycle != q.cycle =>
            {
                let mut alter = format!(
                    "ALTER SEQUENCE {} INCREMENT BY {}",
                    qualified(to, name),
                    q.increment
                );
                if !q.min.is_empty() {
                    alter.push_str(&format!(" MINVALUE {}", q.min));
                }
                if !q.max.is_empty() {
                    alter.push_str(&format!(" MAXVALUE {}", q.max));
                }
                alter.push_str(if q.cycle { " CYCLE" } else { " NO CYCLE" });
                out.push(Difference {
                    change: Change::Different,
                    kind: "sequence",
                    object: name.clone(),
                    detail: format!("{} → {}", said(x), said(q)),
                    sql: vec![(ALTER_COLUMN, alter)],
                });
            },
            Some(_) => {},
        }
    }
    for (name, x) in &dst {
        if !src.contains_key(name) {
            out.push(Difference {
                change: Change::Extra,
                kind: "sequence",
                object: name.clone(),
                detail: said(x),
                sql: vec![(
                    DROP_SEQUENCE,
                    format!("DROP SEQUENCE {}", qualified(to, name)),
                )],
            });
        }
    }
}

fn view_diff(
    source: &Snapshot,
    from: &str,
    target: &Snapshot,
    to: &str,
    out: &mut Vec<Difference>,
) {
    let views = |s: &Snapshot, schema: &str| -> BTreeMap<String, String> {
        s.views
            .iter()
            .filter(|v| v.schema == schema)
            .map(|v| (v.name.clone(), v.definition.clone()))
            .collect()
    };
    let (src, dst) = (views(source, from), views(target, to));
    let create = |name: &str, body: &str| {
        (
            CREATE_VIEW,
            format!(
                "CREATE VIEW {} AS {}",
                qualified(to, name),
                body.trim().trim_end_matches(';')
            ),
        )
    };
    let drop = |name: &str| (DROP_VIEW, format!("DROP VIEW {}", qualified(to, name)));
    for (name, body) in &src {
        match dst.get(name) {
            None => out.push(Difference {
                change: Change::Missing,
                kind: "view",
                object: name.clone(),
                detail: short(body),
                sql: vec![create(name, body)],
            }),
            Some(other) if !same_body(body, other) => out.push(Difference {
                change: Change::Different,
                kind: "view",
                object: name.clone(),
                detail: short(body),
                sql: vec![drop(name), create(name, body)],
            }),
            Some(_) => {},
        }
    }
    for (name, body) in &dst {
        if !src.contains_key(name) {
            out.push(Difference {
                change: Change::Extra,
                kind: "view",
                object: name.clone(),
                detail: short(body),
                sql: vec![drop(name)],
            });
        }
    }
}

/// Functions and procedures by name. A changed body is replaced in place; a changed
/// signature or kind needs the old one dropped first. A routine whose body the server hides
/// is compared by its signature alone, and cannot be created from here.
fn routine_diff(
    source: &Snapshot,
    from: &str,
    target: &Snapshot,
    to: &str,
    out: &mut Vec<Difference>,
) {
    let routines = |s: &Snapshot, schema: &str| -> BTreeMap<String, SnapRoutine> {
        s.routines
            .iter()
            .filter(|r| r.schema == schema)
            .map(|r| (r.name.clone(), r.clone()))
            .collect()
    };
    let (src, dst) = (routines(source, from), routines(target, to));
    let create = |r: &SnapRoutine| -> Vec<(u8, String)> {
        if r.body.trim().is_empty() {
            Vec::new()
        } else {
            vec![(CREATE_ROUTINE, r.create(to))]
        }
    };
    for (name, r) in &src {
        match dst.get(name) {
            None => out.push(Difference {
                change: Change::Missing,
                kind: r.noun(),
                object: name.clone(),
                detail: if r.body.trim().is_empty() {
                    format!("{} · its body is not visible to this role", r.signature())
                } else {
                    r.signature()
                },
                sql: create(r),
            }),
            Some(d) => {
                let same_shape = d.procedure == r.procedure
                    && same_body(&d.params, &r.params)
                    && same_body(&d.returns, &r.returns);
                let bodies_known = !r.body.trim().is_empty() && !d.body.trim().is_empty();
                let same_inside = !bodies_known
                    || (same_body(&d.body, &r.body) && same_body(&d.language, &r.language));
                if same_shape && same_inside {
                    continue;
                }
                let mut sql = Vec::new();
                if !same_shape {
                    sql.push((DROP_ROUTINE, d.drop(to)));
                }
                sql.extend(create(r));
                out.push(Difference {
                    change: Change::Different,
                    kind: r.noun(),
                    object: name.clone(),
                    detail: if same_shape {
                        format!("{} · body differs", r.signature())
                    } else {
                        format!("{} → {}", d.signature(), r.signature())
                    },
                    sql,
                });
            },
        }
    }
    for (name, d) in &dst {
        if !src.contains_key(name) {
            out.push(Difference {
                change: Change::Extra,
                kind: d.noun(),
                object: name.clone(),
                detail: d.signature(),
                sql: vec![(DROP_ROUTINE, d.drop(to))],
            });
        }
    }
}

fn short(text: &str) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 80 {
        format!("{}…", one.chars().take(79).collect::<String>())
    } else {
        one
    }
}

/// The statements of the chosen differences, in an order the server accepts.
#[must_use]
pub fn script<'a>(diffs: impl IntoIterator<Item = &'a Difference>) -> Vec<String> {
    let mut all: Vec<(u8, usize, &str)> = Vec::new();
    for (i, d) in diffs.into_iter().enumerate() {
        for (phase, sql) in &d.sql {
            all.push((*phase, i, sql));
        }
    }
    all.sort_by_key(|(phase, i, _)| (*phase, *i));
    let mut seen = BTreeSet::new();
    all.into_iter()
        .filter(|(_, _, sql)| seen.insert(*sql))
        .map(|(_, _, sql)| format!("{sql};"))
        .collect()
}

// ── Data ───────────────────────────────────────────────────────────────────────────────────

pub type Row = Vec<Option<String>>;

/// A row that differs between the two tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowDiff {
    pub change: Change,
    /// The key values, in key order.
    pub key: Vec<Option<String>>,
    /// Per compared column: (source value, target value); only differing ones for `Different`.
    pub cells: Vec<(String, Option<String>, Option<String>)>,
    /// The whole source row, for an insert.
    pub source: Option<Row>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DataDiff {
    /// Columns compared: in both tables.
    pub columns: Vec<String>,
    pub key: Vec<String>,
    pub same: usize,
    pub rows: Vec<RowDiff>,
    /// Columns of one side the other lacks.
    pub skipped: Vec<String>,
}

impl DataDiff {
    #[must_use]
    pub fn count(&self, change: Change) -> usize {
        self.rows.iter().filter(|r| r.change == change).count()
    }
}

/// Compare two result sets row by row on `key` (column names present in both).
///
/// # Errors
/// When a key column is missing from either side, or a key repeats.
pub fn compare_rows(
    src_cols: &[String],
    src: &[Row],
    dst_cols: &[String],
    dst: &[Row],
    key: &[String],
) -> Result<DataDiff, String> {
    if key.is_empty() {
        return Err("Pick the key columns that identify a row.".to_owned());
    }
    let pos = |cols: &[String], name: &str| cols.iter().position(|c| c == name);
    let mut key_at = Vec::new();
    for k in key {
        match (pos(src_cols, k), pos(dst_cols, k)) {
            (Some(a), Some(b)) => key_at.push((a, b)),
            _ => return Err(format!("Key column {k} is not in both tables.")),
        }
    }
    let columns: Vec<String> = src_cols
        .iter()
        .filter(|c| pos(dst_cols, c).is_some())
        .cloned()
        .collect();
    let skipped: Vec<String> = src_cols
        .iter()
        .chain(dst_cols)
        .filter(|c| !columns.contains(c))
        .cloned()
        .collect();
    let pairs: Vec<(usize, usize, String)> = columns
        .iter()
        .filter_map(|c| Some((pos(src_cols, c)?, pos(dst_cols, c)?, c.clone())))
        .collect();

    let index =
        |rows: &[Row], side: usize| -> Result<BTreeMap<Vec<Option<String>>, usize>, String> {
            let mut map = BTreeMap::new();
            for (i, r) in rows.iter().enumerate() {
                let k: Vec<Option<String>> = key_at
                    .iter()
                    .map(|(a, b)| r.get(if side == 0 { *a } else { *b }).cloned().flatten())
                    .collect();
                if map.insert(k.clone(), i).is_some() {
                    return Err(format!(
                        "The key ({}) repeats in the {} table, so it does not identify a row.",
                        key.join(", "),
                        if side == 0 { "source" } else { "target" }
                    ));
                }
            }
            Ok(map)
        };
    let (a, b) = (index(src, 0)?, index(dst, 1)?);
    let mut out = DataDiff {
        columns,
        key: key.to_vec(),
        skipped,
        ..DataDiff::default()
    };
    for (k, &i) in &a {
        let row = &src[i];
        match b.get(k) {
            None => out.rows.push(RowDiff {
                change: Change::Missing,
                key: k.clone(),
                cells: pairs
                    .iter()
                    .map(|(s, _, c)| (c.clone(), row.get(*s).cloned().flatten(), None))
                    .collect(),
                source: Some(row.clone()),
            }),
            Some(&j) => {
                let other = &dst[j];
                let cells: Vec<_> = pairs
                    .iter()
                    .filter_map(|(s, d, c)| {
                        let (x, y) = (
                            row.get(*s).cloned().flatten(),
                            other.get(*d).cloned().flatten(),
                        );
                        (x != y).then(|| (c.clone(), x, y))
                    })
                    .collect();
                if cells.is_empty() {
                    out.same += 1;
                } else {
                    out.rows.push(RowDiff {
                        change: Change::Different,
                        key: k.clone(),
                        cells,
                        source: Some(row.clone()),
                    });
                }
            },
        }
    }
    for (k, &j) in &b {
        if !a.contains_key(k) {
            let row = &dst[j];
            out.rows.push(RowDiff {
                change: Change::Extra,
                key: k.clone(),
                cells: pairs
                    .iter()
                    .map(|(_, d, c)| (c.clone(), None, row.get(*d).cloned().flatten()))
                    .collect(),
                source: None,
            });
        }
    }
    out.rows.sort_by(|x, y| key_order(&x.key, &y.key));
    Ok(out)
}

/// Key order for the list: numbers by value, text as text, NULL last.
fn key_order(a: &[Option<String>], b: &[Option<String>]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    for (x, y) in a.iter().zip(b) {
        let order = match (x, y) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => match (x.parse::<f64>(), y.parse::<f64>()) {
                (Ok(m), Ok(n)) => m.total_cmp(&n),
                _ => x.cmp(y),
            },
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

fn value(v: &Option<String>) -> String {
    match v {
        None => "NULL".to_owned(),
        Some(s) => format!("'{}'", s.replace('\'', "''")),
    }
}

/// The statements that make the target table (`table`, already quoted) hold the source rows.
#[must_use]
pub fn sync_script(table: &str, diff: &DataDiff) -> Vec<String> {
    let cols = &diff.columns;
    let where_key = |key: &[Option<String>]| {
        diff.key
            .iter()
            .zip(key)
            .map(|(k, v)| match v {
                None => format!("{} IS NULL", quote_ident(k)),
                v => format!("{} = {}", quote_ident(k), value(v)),
            })
            .collect::<Vec<_>>()
            .join(" AND ")
    };
    let mut deletes = Vec::new();
    let mut updates = Vec::new();
    let mut inserts = Vec::new();
    for r in &diff.rows {
        match r.change {
            Change::Extra => {
                deletes.push(format!("DELETE FROM {table} WHERE {};", where_key(&r.key)))
            },
            Change::Different => updates.push(format!(
                "UPDATE {table} SET {} WHERE {};",
                r.cells
                    .iter()
                    .map(|(c, s, _)| format!("{} = {}", quote_ident(c), value(s)))
                    .collect::<Vec<_>>()
                    .join(", "),
                where_key(&r.key)
            )),
            Change::Missing => inserts.push(format!(
                "INSERT INTO {table} ({}) VALUES ({});",
                list(cols),
                r.cells
                    .iter()
                    .map(|(_, s, _)| value(s))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
    deletes.into_iter().chain(updates).chain(inserts).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, ty: &str, nullable: bool) -> SnapColumn {
        SnapColumn {
            name: name.into(),
            data_type: ty.into(),
            nullable,
            default: None,
        }
    }

    fn table(name: &str, cols: Vec<SnapColumn>) -> SnapTable {
        SnapTable {
            schema: "public".into(),
            name: name.into(),
            primary_key: Some(SnapKey {
                name: format!("{name}_pkey"),
                columns: vec!["id".into()],
            }),
            columns: cols,
            ..SnapTable::default()
        }
    }

    #[test]
    fn an_empty_schema_is_offered_so_a_new_database_can_take_a_transfer() {
        let empty = Snapshot {
            schemas: vec!["public".into(), "staging".into()],
            ..Snapshot::default()
        };
        assert_eq!(empty.schemas(), ["public", "staging"]);
        let busy = Snapshot {
            tables: vec![table("a", vec![col("id", "integer", false)])],
            schemas: vec!["public".into()],
            ..Snapshot::default()
        };
        assert_eq!(busy.schemas(), ["public"]);
    }

    #[test]
    fn missing_extra_and_changed_objects_are_found() {
        let mut orders = table(
            "orders",
            vec![
                col("id", "integer", false),
                col("total", "numeric(12,2)", true),
            ],
        );
        orders.foreign_keys.push(SnapFk {
            name: "orders_customer_fk".into(),
            columns: vec!["customer_id".into()],
            ref_table: "public.customers".into(),
            ref_columns: vec!["id".into()],
            on_delete: "CASCADE".into(),
            on_update: "NO ACTION".into(),
        });
        orders.columns.push(col("customer_id", "integer", true));
        let source = Snapshot {
            tables: vec![
                orders,
                table("customers", vec![col("id", "integer", false)]),
            ],
            views: vec![SnapView {
                schema: "public".into(),
                name: "v".into(),
                definition: "SELECT 1".into(),
            }],
            sequences: vec![],
            routines: vec![],
            schemas: vec![],
        };
        let target = Snapshot {
            tables: vec![
                table(
                    "orders",
                    vec![
                        col("id", "integer", false),
                        col("total", "integer", false),
                        col("old", "text", true),
                    ],
                ),
                table("legacy", vec![col("id", "integer", false)]),
            ],
            views: vec![],
            sequences: vec![],
            routines: vec![],
            schemas: vec![],
        };
        let d = diff(&source, "public", &target, "public");
        let has = |c: Change, kind: &str, obj: &str| {
            d.iter()
                .any(|x| x.change == c && x.kind == kind && x.object == obj)
        };
        assert!(has(Change::Missing, "table", "customers"));
        assert!(has(Change::Extra, "table", "legacy"));
        assert!(has(Change::Different, "column", "orders.total"));
        assert!(has(Change::Extra, "column", "orders.old"));
        assert!(has(Change::Missing, "column", "orders.customer_id"));
        assert!(has(
            Change::Missing,
            "foreign key",
            "orders.orders_customer_fk"
        ));
        assert!(has(Change::Missing, "view", "v"));

        let sql = script(&d);
        let at = |needle: &str| sql.iter().position(|s| s.contains(needle)).expect(needle);
        // The table a key points at exists before the key; the column too.
        assert!(
            at("CREATE TABLE \"public\".\"customers\"")
                < at("ADD CONSTRAINT \"orders_customer_fk\"")
        );
        assert!(at("ADD COLUMN \"customer_id\"") < at("ADD CONSTRAINT \"orders_customer_fk\""));
        assert!(
            sql.iter()
                .any(|s| s.contains("ALTER COLUMN \"total\" TYPE numeric(12,2)"))
        );
        assert!(
            sql.iter()
                .any(|s| s.contains("ALTER COLUMN \"total\" DROP NOT NULL"))
        );
        assert!(sql.iter().any(|s| s.contains("ON DELETE CASCADE")));
        assert!(sql.last().is_some_and(|s| s.starts_with("CREATE VIEW")));
    }

    #[test]
    fn a_serial_brings_its_sequence() {
        let mut id = col("id", "integer", false);
        id.default = Some("nextval('a_id_seq')".into());
        let s = Snapshot {
            tables: vec![table("a", vec![id])],
            ..Snapshot::default()
        };
        let sql = script(&diff(&s, "public", &Snapshot::default(), "public"));
        assert_eq!(
            sql[0],
            "CREATE SEQUENCE IF NOT EXISTS \"public\".\"a_id_seq\";"
        );
        assert!(sql[1].starts_with("CREATE TABLE"));
    }

    #[test]
    fn sequences_and_checks_are_compared() {
        let mut t = table("a", vec![col("id", "integer", false)]);
        t.checks.push(SnapCheck {
            name: "a_pos".into(),
            clause: "id > 0".into(),
        });
        let seq = SnapSequence {
            schema: "public".into(),
            name: "no".into(),
            start: "1000".into(),
            increment: "1".into(),
            min: "1".into(),
            max: String::new(),
            cycle: false,
        };
        let s = Snapshot {
            tables: vec![t.clone()],
            views: vec![],
            sequences: vec![seq.clone()],
            routines: vec![],
            schemas: vec![],
        };
        let mut other = t;
        other.checks.clear();
        let mut seq2 = seq;
        seq2.increment = "5".into();
        let target = Snapshot {
            tables: vec![other],
            views: vec![],
            sequences: vec![seq2],
            routines: vec![],
            schemas: vec![],
        };
        let sql = script(&diff(&s, "public", &target, "public"));
        assert!(
            sql.iter()
                .any(|q| q.contains("ADD CONSTRAINT \"a_pos\" CHECK (id > 0)"))
        );
        assert!(
            sql.iter()
                .any(|q| q.contains("ALTER SEQUENCE \"public\".\"no\" INCREMENT BY 1"))
        );
        let created = script(&diff(&s, "public", &Snapshot::default(), "public"));
        assert!(created[0].starts_with("CREATE SEQUENCE \"public\".\"no\" START WITH 1000"));
        assert!(created[1].contains("CONSTRAINT \"a_pos\" CHECK (id > 0)"));
    }

    #[test]
    fn equal_schemas_have_no_difference() {
        let s = Snapshot {
            tables: vec![table("a", vec![col("id", "integer", false)])],
            views: vec![SnapView {
                schema: "public".into(),
                name: "v".into(),
                definition: "SELECT  id FROM a".into(),
            }],
            sequences: vec![],
            routines: vec![],
            schemas: vec![],
        };
        let mut t = s.clone();
        t.views[0].definition = "select id from a;".into();
        assert!(diff(&s, "public", &t, "public").is_empty());
    }

    #[test]
    fn another_schema_is_the_target() {
        let s = Snapshot {
            tables: vec![table("a", vec![col("id", "integer", false)])],
            ..Snapshot::default()
        };
        let d = diff(&s, "public", &Snapshot::default(), "staging");
        assert!(script(&d)[0].starts_with("CREATE TABLE \"staging\".\"a\""));
    }

    fn r(values: &[Option<&str>]) -> Row {
        values.iter().map(|v| v.map(str::to_owned)).collect()
    }

    #[test]
    fn rows_are_matched_on_the_key() {
        let cols = vec!["id".to_owned(), "name".to_owned()];
        let src = vec![
            r(&[Some("1"), Some("a")]),
            r(&[Some("2"), Some("b")]),
            r(&[Some("3"), None]),
        ];
        let dst = vec![
            r(&[Some("1"), Some("a")]),
            r(&[Some("2"), Some("B")]),
            r(&[Some("4"), Some("d")]),
        ];
        let d = compare_rows(&cols, &src, &cols, &dst, &["id".to_owned()]).expect("diff");
        assert_eq!(d.same, 1);
        assert_eq!(d.count(Change::Different), 1);
        assert_eq!(d.count(Change::Missing), 1);
        assert_eq!(d.count(Change::Extra), 1);
        let sql = sync_script("\"t\"", &d);
        assert_eq!(sql[0], "DELETE FROM \"t\" WHERE \"id\" = '4';");
        assert_eq!(
            sql[1],
            "UPDATE \"t\" SET \"name\" = 'b' WHERE \"id\" = '2';"
        );
        assert_eq!(
            sql[2],
            "INSERT INTO \"t\" (\"id\", \"name\") VALUES ('3', NULL);"
        );
    }

    #[test]
    fn a_repeated_key_is_refused() {
        let cols = vec!["id".to_owned()];
        let rows = vec![r(&[Some("1")]), r(&[Some("1")])];
        assert!(compare_rows(&cols, &rows, &cols, &[], &["id".to_owned()]).is_err());
        assert!(compare_rows(&cols, &[], &cols, &[], &["nope".to_owned()]).is_err());
    }

    #[test]
    fn an_hnsw_index_is_created_with_its_operator_class() {
        let ix = SnapIndex {
            name: "docs_emb".into(),
            unique: false,
            columns: vec!["emb".into()],
            hnsw: Some("vector_cosine_ops".into()),
            definition: None,
        };
        assert_eq!(
            index_sql("\"public\".\"docs\"", &ix),
            "CREATE INDEX \"docs_emb\" ON \"public\".\"docs\" USING hnsw (\"emb\" vector_cosine_ops)"
        );
    }

    #[test]
    fn an_index_keeps_its_order_expression_and_where() {
        let ix = |definition: &str| SnapIndex {
            name: "o_total".into(),
            columns: vec!["total".into()],
            definition: Some(definition.into()),
            ..SnapIndex::default()
        };
        let mut s = table(
            "o",
            vec![col("id", "integer", false), col("total", "numeric", true)],
        );
        s.indexes.push(ix(
            "CREATE INDEX o_total ON public.o USING btree (total DESC) WHERE (total > 10)",
        ));
        let mut d = s.clone();
        d.indexes[0] = ix("CREATE INDEX o_total ON public.o USING btree (total)");
        let diffs = diff(
            &Snapshot {
                tables: vec![s],
                ..Snapshot::default()
            },
            "public",
            &Snapshot {
                tables: vec![d],
                ..Snapshot::default()
            },
            "public",
        );
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].change, Change::Different);
        assert!(script(&diffs).contains(
            &"CREATE INDEX \"o_total\" ON \"public\".\"o\" USING btree (total DESC) WHERE (total > 10);"
                .to_string()
        ));
    }

    #[test]
    fn a_partition_is_created_under_its_parent() {
        let mut parent = table(
            "s",
            vec![col("id", "integer", false), col("d", "date", true)],
        );
        parent.primary_key = None;
        parent.partition_by = Some("RANGE (d)".into());
        let mut part = parent.clone();
        part.name = "s_2026".into();
        part.partition_by = None;
        part.partition_of = Some((
            "public".into(),
            "s".into(),
            "FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')".into(),
        ));
        let source = Snapshot {
            tables: vec![part, parent],
            ..Snapshot::default()
        };
        let sql = script(&diff(&source, "public", &Snapshot::default(), "public"));
        assert!(sql[0].ends_with(") PARTITION BY RANGE (d);"), "{sql:?}");
        assert_eq!(
            sql[1],
            "CREATE TABLE \"public\".\"s_2026\" PARTITION OF \"public\".\"s\" \
             FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');"
        );
    }

    #[test]
    fn rows_are_listed_in_key_order_with_numbers_as_numbers() {
        let cols = vec!["id".to_owned()];
        let src: Vec<Row> = ["2", "10", "1"].iter().map(|v| r(&[Some(*v)])).collect();
        let diff = compare_rows(&cols, &src, &cols, &[], &cols).unwrap();
        let keys: Vec<_> = diff
            .rows
            .iter()
            .map(|d| d.key[0].clone().unwrap())
            .collect();
        assert_eq!(keys, ["1", "2", "10"]);
    }

    #[test]
    fn functions_are_created_replaced_and_dropped() {
        let f = |name: &str, params: &str, body: &str| SnapRoutine {
            schema: "public".into(),
            name: name.into(),
            params: params.into(),
            returns: "integer".into(),
            language: "SQL".into(),
            body: body.into(),
            ..SnapRoutine::default()
        };
        let source = Snapshot {
            routines: vec![
                f("only_here", "x integer", "SELECT x"),
                f("new_body", "x integer", "SELECT x + 1"),
                f("new_args", "x integer, y integer", "SELECT x + y"),
            ],
            ..Snapshot::default()
        };
        let target = Snapshot {
            routines: vec![
                f("new_body", "x integer", "SELECT x"),
                f("new_args", "x integer", "SELECT x"),
                f("only_there", "", "SELECT 1"),
            ],
            ..Snapshot::default()
        };
        let diffs = diff(&source, "public", &target, "public");
        let sql = script(&diffs);
        assert_eq!(diffs.len(), 4, "{diffs:?}");
        // The changed signature is dropped first; a new body is replaced in place.
        assert!(sql.contains(&"DROP FUNCTION \"public\".\"new_args\";".to_owned()));
        assert!(!sql.contains(&"DROP FUNCTION \"public\".\"new_body\";".to_owned()));
        assert!(sql.contains(&"DROP FUNCTION \"public\".\"only_there\";".to_owned()));
        assert!(sql.iter().any(|s| s.starts_with(
            "CREATE OR REPLACE FUNCTION \"public\".\"only_here\"(x integer)\nRETURNS integer"
        )));
        // Whitespace alone is no difference.
        let same = Snapshot {
            routines: vec![f("only_here", "x integer", "  SELECT   x ")],
            ..Snapshot::default()
        };
        let back = Snapshot {
            routines: vec![f("only_here", "x integer", "SELECT x")],
            ..Snapshot::default()
        };
        assert!(diff(&same, "public", &back, "public").is_empty());
    }
}
