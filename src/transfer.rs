//! Data transfer between two databases: the chosen tables of one schema are copied into a
//! schema of another database, creating the tables the target lacks and adding the rows it
//! does not have yet.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::backend::quote_ident;
use crate::compare::{self, Change, SnapTable, Snapshot};

/// Rows per INSERT statement.
pub const BATCH: usize = 200;

/// One source table in the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub name: String,
    /// The target schema already has a table of that name.
    pub exists: bool,
    /// The primary key's columns in the source; empty when it has none.
    pub key: Vec<String>,
    /// Tables of the same schema it refers to with a foreign key, and a partition's parent.
    pub refers_to: Vec<String>,
    /// For a partition of a table in the same schema: that parent. Its rows are the parent's
    /// too, so copying both would add them twice.
    pub parent: Option<String>,
}

/// The tables of `from` in `source`, as they stand against `to` in `target`.
#[must_use]
pub fn plan(source: &Snapshot, from: &str, target: &Snapshot, to: &str) -> Vec<Planned> {
    let there: BTreeSet<&str> = target
        .tables
        .iter()
        .filter(|t| t.schema == to)
        .map(|t| t.name.as_str())
        .collect();
    let mut out: Vec<Planned> = source
        .tables
        .iter()
        .filter(|t| t.schema == from)
        .map(|t| {
            let parent = t
                .partition_of
                .as_ref()
                .filter(|(schema, _, _)| schema == from)
                .map(|(_, parent, _)| parent.clone());
            let mut refers_to = refs(t, from);
            if let Some(parent) = &parent
                && !refers_to.contains(parent)
            {
                refers_to.push(parent.clone());
            }
            Planned {
                name: t.name.clone(),
                exists: there.contains(t.name.as_str()),
                key: t
                    .primary_key
                    .as_ref()
                    .map(|k| k.columns.clone())
                    .unwrap_or_default(),
                refers_to,
                parent,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The tables of schema `from` that `t` points at with a foreign key (itself excluded).
fn refs(t: &SnapTable, from: &str) -> Vec<String> {
    let mut out: Vec<String> = t
        .foreign_keys
        .iter()
        .filter_map(|fk| {
            let (schema, name) = fk
                .ref_table
                .split_once('.')
                .map_or((from, fk.ref_table.as_str()), |(s, n)| (s, n));
            let name = name.trim_matches('"');
            (schema.trim_matches('"') == from && name != t.name).then(|| name.to_owned())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `chosen` in an order that copies a referenced table before the tables pointing at it, so
/// foreign keys hold while rows go in. A cycle keeps the remaining tables in name order.
#[must_use]
pub fn order(chosen: &[Planned]) -> Vec<Planned> {
    let names: HashSet<&str> = chosen.iter().map(|p| p.name.as_str()).collect();
    let mut left: BTreeMap<&str, &Planned> = chosen.iter().map(|p| (p.name.as_str(), p)).collect();
    let mut done: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    while !left.is_empty() {
        let ready: Vec<&str> = left
            .iter()
            .filter(|(_, p)| {
                p.refers_to
                    .iter()
                    .all(|r| !names.contains(r.as_str()) || done.contains(r))
            })
            .map(|(n, _)| *n)
            .collect();
        let next = if ready.is_empty() {
            left.keys().copied().take(1).collect()
        } else {
            ready
        };
        for n in next {
            if let Some(p) = left.remove(n) {
                done.insert(p.name.clone());
                out.push(p.clone());
            }
        }
    }
    out
}

/// The statements that create the chosen tables the target lacks, with their keys, indexes,
/// sequences and foreign keys. Tables the target already has are left as they are.
#[must_use]
pub fn create_script(
    source: &Snapshot,
    from: &str,
    target: &Snapshot,
    to: &str,
    tables: &[String],
) -> Vec<String> {
    let diffs = compare::diff(source, from, target, to);
    compare::script(
        diffs.iter().filter(|d| {
            d.change == Change::Missing && d.kind == "table" && tables.contains(&d.object)
        }),
    )
}

/// INSERT statements of `BATCH` rows each, for the source rows whose key the target does not
/// hold yet. With no key, every row goes in (the caller only does that for an empty table).
///
/// `target_keys` are the key values already in the target, in key order.
#[must_use]
pub fn inserts(
    table: &str,
    columns: &[String],
    rows: &[Vec<Option<String>>],
    key: &[String],
    target_keys: &HashSet<Vec<Option<String>>>,
) -> (Vec<String>, usize) {
    let at: Vec<usize> = key
        .iter()
        .filter_map(|k| columns.iter().position(|c| c == k))
        .collect();
    let keep: Vec<&Vec<Option<String>>> = rows
        .iter()
        .filter(|r| {
            at.len() != key.len()
                || key.is_empty()
                || !target_keys.contains(
                    &at.iter()
                        .map(|i| r.get(*i).cloned().flatten())
                        .collect::<Vec<_>>(),
                )
        })
        .collect();
    let list = columns
        .iter()
        .map(|c| quote_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let statements = keep
        .chunks(BATCH)
        .map(|chunk| {
            let values = chunk
                .iter()
                .map(|r| {
                    let cells = (0..columns.len())
                        .map(|i| match r.get(i).cloned().flatten() {
                            None => "NULL".to_owned(),
                            Some(s) => format!("'{}'", s.replace('\'', "''")),
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("({cells})")
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("INSERT INTO {table} ({list}) VALUES {values}")
        })
        .collect();
    (statements, keep.len())
}

/// The key values of each row, for `inserts`.
#[must_use]
pub fn keys_of(
    columns: &[String],
    rows: &[Vec<Option<String>>],
    key: &[String],
) -> HashSet<Vec<Option<String>>> {
    let at: Vec<usize> = key
        .iter()
        .filter_map(|k| columns.iter().position(|c| c == k))
        .collect();
    if at.len() != key.len() {
        return HashSet::new();
    }
    rows.iter()
        .map(|r| at.iter().map(|i| r.get(*i).cloned().flatten()).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::{SnapColumn, SnapFk, SnapKey};

    fn table(name: &str, fk_to: Option<&str>) -> SnapTable {
        SnapTable {
            schema: "public".into(),
            name: name.into(),
            columns: vec![SnapColumn {
                name: "id".into(),
                data_type: "integer".into(),
                nullable: false,
                default: None,
            }],
            primary_key: Some(SnapKey {
                name: format!("{name}_pkey"),
                columns: vec!["id".into()],
            }),
            foreign_keys: fk_to
                .map(|t| SnapFk {
                    name: format!("{name}_fk"),
                    columns: vec!["id".into()],
                    ref_table: format!("public.{t}"),
                    ref_columns: vec!["id".into()],
                    on_delete: "NO ACTION".into(),
                    on_update: "NO ACTION".into(),
                })
                .into_iter()
                .collect(),
            ..SnapTable::default()
        }
    }

    #[test]
    fn parents_are_copied_before_the_tables_that_point_at_them() {
        let source = Snapshot {
            tables: vec![
                table("items", Some("orders")),
                table("orders", Some("customers")),
                table("customers", None),
            ],
            ..Snapshot::default()
        };
        let target = Snapshot {
            tables: vec![table("customers", None)],
            ..Snapshot::default()
        };
        let planned = plan(&source, "public", &target, "public");
        assert!(
            planned
                .iter()
                .find(|p| p.name == "customers")
                .is_some_and(|p| p.exists)
        );
        let names: Vec<String> = order(&planned).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["customers", "orders", "items"]);
        let script = create_script(&source, "public", &target, "public", &["orders".into()]);
        assert!(
            script
                .iter()
                .any(|s| s.contains("CREATE TABLE") && s.contains("orders"))
        );
        assert!(
            !script
                .iter()
                .any(|s| s.starts_with("CREATE TABLE") && s.contains("\"customers\""))
        );
    }

    #[test]
    fn only_rows_with_a_new_key_are_inserted_in_batches() {
        let columns = vec!["id".to_owned(), "name".to_owned()];
        let rows: Vec<Vec<Option<String>>> = (1..=450)
            .map(|i| vec![Some(i.to_string()), Some(format!("it's {i}"))])
            .collect();
        let have = keys_of(&columns, &rows[..10], &["id".into()]);
        let (sql, n) = inserts("\"t\"", &columns, &rows, &["id".into()], &have);
        assert_eq!(n, 440);
        assert_eq!(sql.len(), 3);
        assert!(
            sql[0].starts_with("INSERT INTO \"t\" (\"id\", \"name\") VALUES ('11', 'it''s 11')")
        );
    }

    #[test]
    fn a_partition_goes_after_its_parent() {
        let mut parent = table("z_sales", None);
        parent.partition_by = Some("RANGE (d)".into());
        let mut part = table("a_2026", None);
        part.partition_of = Some(("public".into(), "z_sales".into(), "DEFAULT".into()));
        let source = Snapshot {
            tables: vec![part, parent],
            ..Snapshot::default()
        };
        let planned = plan(&source, "public", &Snapshot::default(), "public");
        assert_eq!(planned[0].parent.as_deref(), Some("z_sales"));
        let names: Vec<String> = order(&planned).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["z_sales", "a_2026"]);
    }
}
