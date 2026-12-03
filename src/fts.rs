//! Full-text search over a table's text columns, as NusaDB runs it: `to_tsvector` over the
//! chosen columns, one of the `*_tsquery` parsers, ranked with `ts_rank`.
//!
//! NusaDB has no full-text index, so every search reads the rows it is narrowed to; there is no
//! prefix matching (`:*`) and no `websearch_to_tsquery`. The text search configurations are
//! `simple`, `english` and `indonesian`.

use crate::backend::quote_ident;

/// The text search configurations NusaDB ships, in the order the Search tab lists them.
pub const CONFIGS: [&str; 3] = ["simple", "english", "indonesian"];

/// How the words typed are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Every word must appear, anywhere (`plainto_tsquery`).
    Words,
    /// The words, next to each other and in order (`phraseto_tsquery`).
    Phrase,
    /// `&`, `|`, `!` and parentheses, as written (`to_tsquery`).
    Operators,
}

impl Mode {
    /// The mode at `i` in the tab's list.
    #[must_use]
    pub fn at(i: usize) -> Self {
        match i {
            1 => Self::Phrase,
            2 => Self::Operators,
            _ => Self::Words,
        }
    }

    fn parser(self) -> &'static str {
        match self {
            Self::Words => "plainto_tsquery",
            Self::Phrase => "phraseto_tsquery",
            Self::Operators => "to_tsquery",
        }
    }
}

/// What one search asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search<'a> {
    pub schema: &'a str,
    pub table: &'a str,
    /// The text columns searched, joined into one document.
    pub columns: &'a [String],
    /// The columns shown with each match.
    pub shown: &'a [String],
    pub config: &'a str,
    pub mode: Mode,
    pub query: &'a str,
    /// An extra WHERE condition, or empty.
    pub filter: &'a str,
    pub limit: usize,
}

/// A SQL string literal.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

impl Search<'_> {
    fn checked(&self) -> Result<(), String> {
        if self.columns.is_empty() {
            return Err("Pick at least one column to search.".to_owned());
        }
        if self.query.trim().is_empty() {
            return Err("Type what to look for.".to_owned());
        }
        if !CONFIGS.contains(&self.config) {
            return Err(format!(
                "NusaDB has no text search configuration {}.",
                self.config
            ));
        }
        if self.mode == Mode::Operators && self.query.contains(':') {
            return Err("NusaDB does not take prefix (:*) or weight (:A) suffixes yet.".to_owned());
        }
        Ok(())
    }

    /// `to_tsvector(config, a || ' ' || b)` over the searched columns.
    fn document(&self) -> String {
        let joined = self
            .columns
            .iter()
            .map(|c| format!("coalesce({}::text, '')", quote_ident(c)))
            .collect::<Vec<_>>()
            .join(" || ' ' || ");
        format!("to_tsvector({}, {joined})", literal(self.config))
    }

    fn tsquery(&self) -> String {
        format!(
            "{}({}, {})",
            self.mode.parser(),
            literal(self.config),
            literal(self.query.trim())
        )
    }

    fn table_name(&self) -> String {
        format!("{}.{}", quote_ident(self.schema), quote_ident(self.table))
    }

    fn condition(&self) -> String {
        let filter = self.filter.trim();
        let matched = format!("{} @@ {}", self.document(), self.tsquery());
        if filter.is_empty() {
            matched
        } else {
            format!("{matched}\n  AND ({filter})")
        }
    }

    /// How many rows match, whatever the limit.
    ///
    /// # Errors
    ///
    /// What is missing from the search, in a sentence.
    pub fn count_sql(&self) -> Result<String, String> {
        self.checked()?;
        Ok(format!(
            "SELECT count(*) FROM {}\nWHERE {}",
            self.table_name(),
            self.condition()
        ))
    }

    /// The best `limit` matches, best first, with their rank as the first column.
    ///
    /// # Errors
    ///
    /// What is missing from the search, in a sentence.
    pub fn select_sql(&self) -> Result<String, String> {
        self.checked()?;
        let shown = if self.shown.is_empty() {
            "*".to_owned()
        } else {
            self.shown
                .iter()
                .map(|c| quote_ident(c))
                .collect::<Vec<_>>()
                .join(", ")
        };
        Ok(format!(
            "SELECT ts_rank({}, {}) AS rank, {shown}\nFROM {}\nWHERE {}\nORDER BY rank DESC\nLIMIT {}",
            self.document(),
            self.tsquery(),
            self.table_name(),
            self.condition(),
            self.limit.clamp(1, 10_000)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search<'a>(columns: &'a [String], shown: &'a [String], query: &'a str) -> Search<'a> {
        Search {
            schema: "public",
            table: "docs",
            columns,
            shown,
            config: "indonesian",
            mode: Mode::Words,
            query,
            filter: "",
            limit: 50,
        }
    }

    #[test]
    fn a_search_ranks_the_matches_of_every_chosen_column() {
        let cols = vec!["title".to_owned(), "body".to_owned()];
        let shown = vec!["id".to_owned(), "title".to_owned()];
        let sql = search(&cols, &shown, "kopi sangrai").select_sql().unwrap();
        let doc = "to_tsvector('indonesian', coalesce(\"title\"::text, '') || ' ' || coalesce(\"body\"::text, ''))";
        assert!(sql.starts_with(&format!(
            "SELECT ts_rank({doc}, plainto_tsquery('indonesian', 'kopi sangrai')) AS rank, \"id\", \"title\"\nFROM \"public\".\"docs\""
        )));
        assert!(sql.contains(&format!(
            "WHERE {doc} @@ plainto_tsquery('indonesian', 'kopi sangrai')"
        )));
        assert!(sql.ends_with("ORDER BY rank DESC\nLIMIT 50"));
    }

    #[test]
    fn quotes_in_the_query_and_a_filter_stay_inside_their_places() {
        let cols = vec!["body".to_owned()];
        let mut s = search(&cols, &[], "it's");
        s.mode = Mode::Phrase;
        s.filter = "id < 10";
        let sql = s.count_sql().unwrap();
        assert!(sql.contains("phraseto_tsquery('indonesian', 'it''s')"));
        assert!(sql.ends_with("\n  AND (id < 10)"));
        assert!(s.select_sql().unwrap().contains("AS rank, *\nFROM"));
    }

    #[test]
    fn what_nusadb_cannot_run_is_refused_with_a_reason() {
        let cols = vec!["body".to_owned()];
        assert!(search(&[], &[], "x").select_sql().is_err());
        assert!(search(&cols, &[], "  ").select_sql().is_err());
        let mut s = search(&cols, &[], "kop:*");
        s.mode = Mode::Operators;
        assert!(s.select_sql().unwrap_err().contains("prefix"));
        s.config = "german";
        s.query = "kopi";
        assert!(s.select_sql().is_err());
        assert_eq!(Mode::at(2), Mode::Operators);
    }
}
