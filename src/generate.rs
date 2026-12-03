//! "Generate SQL ›" from a table's menu: statement templates over its columns.

use crate::backend::{ColumnDef, quote_ident};

/// SELECT of every column, by name.
#[must_use]
pub fn select(table: &str, columns: &[ColumnDef], key: &[String]) -> String {
    let cols = list(columns, ",\n       ");
    let mut out = format!("SELECT {cols}\nFROM {table}");
    if !key.is_empty() {
        out.push_str(&format!("\nWHERE {}", key_where(key)));
    }
    out.push_str(";\n");
    out
}

/// INSERT of one row, a placeholder per column; columns with a default are left out.
#[must_use]
pub fn insert(table: &str, columns: &[ColumnDef]) -> String {
    let wanted: Vec<&ColumnDef> = columns.iter().filter(|c| c.default.is_none()).collect();
    let wanted: Vec<&ColumnDef> = if wanted.is_empty() {
        columns.iter().collect()
    } else {
        wanted
    };
    let names = wanted
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let values = wanted
        .iter()
        .map(|c| placeholder(c))
        .collect::<Vec<_>>()
        .join(", ");
    format!("INSERT INTO {table}\n    ({names})\nVALUES\n    ({values});\n")
}

/// UPDATE of every column but the key, matched on the key.
#[must_use]
pub fn update(table: &str, columns: &[ColumnDef], key: &[String]) -> String {
    let sets = columns
        .iter()
        .filter(|c| !key.contains(&c.name))
        .map(|c| format!("{} = {}", quote_ident(&c.name), placeholder(c)))
        .collect::<Vec<_>>()
        .join(",\n    ");
    format!(
        "UPDATE {table}\nSET {sets}\nWHERE {};\n",
        if key.is_empty() {
            "/* condition */".to_owned()
        } else {
            key_where(key)
        }
    )
}

/// DELETE of the row with a given key.
#[must_use]
pub fn delete(table: &str, key: &[String]) -> String {
    format!(
        "DELETE FROM {table}\nWHERE {};\n",
        if key.is_empty() {
            "/* condition */".to_owned()
        } else {
            key_where(key)
        }
    )
}

fn list(columns: &[ColumnDef], sep: &str) -> String {
    if columns.is_empty() {
        return "*".to_owned();
    }
    columns
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(sep)
}

fn key_where(key: &[String]) -> String {
    key.iter()
        .map(|k| format!("{} = :{k}", quote_ident(k)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// A `:name` parameter, so running the statement asks for each value (Studio's parameters).
fn placeholder(c: &ColumnDef) -> String {
    format!(":{}", c.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, default: Option<&str>) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: "integer".into(),
            type_spec: "integer".into(),
            nullable: true,
            default: default.map(str::to_owned),
            comment: None,
        }
    }

    #[test]
    fn templates_name_every_column() {
        let cols = [col("id", Some("nextval('s')")), col("name", None)];
        let key = vec!["id".to_owned()];
        assert_eq!(
            select("t", &cols, &[]),
            "SELECT \"id\",\n       \"name\"\nFROM t;\n"
        );
        assert_eq!(
            insert("t", &cols),
            "INSERT INTO t\n    (\"name\")\nVALUES\n    (:name);\n"
        );
        assert_eq!(
            update("t", &cols, &key),
            "UPDATE t\nSET \"name\" = :name\nWHERE \"id\" = :id;\n"
        );
        assert_eq!(delete("t", &key), "DELETE FROM t\nWHERE \"id\" = :id;\n");
    }
}
