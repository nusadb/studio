//! Query parameters: `:name` in the SQL is asked for before the script runs and
//! replaced by a literal. Text inside strings, quoted names, comments,
//! dollar quotes and `::type` casts is left alone.

/// The parameter names in `sql`, each once, in order of appearance.
#[must_use]
pub fn find(sql: &str) -> Vec<String> {
    let mut names = Vec::new();
    scan(sql, |name| {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
        None
    });
    names
}

/// `sql` with every `:name` replaced by the literal for its value in `values`.
#[must_use]
pub fn bind(sql: &str, values: &[(String, String)]) -> String {
    scan(sql, |name| {
        values
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| literal(v))
    })
}

/// The SQL for a typed value: numbers, NULL, true and false as they are; text already in
/// quotes as typed; anything else quoted.
#[must_use]
pub fn literal(value: &str) -> String {
    let v = value.trim();
    let bare = v.parse::<f64>().is_ok()
        || ["null", "true", "false"].contains(&v.to_lowercase().as_str())
        || (v.len() >= 2 && v.starts_with('\'') && v.ends_with('\''));
    if bare {
        v.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "''"))
    }
}

/// Walk `sql`; at each parameter, `found(name)` may return what to put in its place. Returns
/// the text with those replacements.
fn scan(sql: &str, mut found: impl FnMut(&str) -> Option<String>) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        // Copy a span verbatim up to and including the closing `end`.
        let copy_until = |out: &mut String, i: &mut usize, end: &str| {
            let end: Vec<char> = end.chars().collect();
            out.push(chars[*i]);
            *i += 1;
            while *i < chars.len() {
                if chars[*i..].starts_with(&end) {
                    for ch in &end {
                        out.push(*ch);
                    }
                    *i += end.len();
                    return;
                }
                out.push(chars[*i]);
                *i += 1;
            }
        };
        match c {
            '\'' => copy_until(&mut out, &mut i, "'"),
            '"' => copy_until(&mut out, &mut i, "\""),
            '-' if next == Some('-') => copy_until(&mut out, &mut i, "\n"),
            '/' if next == Some('*') => {
                out.push('/');
                i += 1;
                copy_until(&mut out, &mut i, "*/");
            },
            '$' if next == Some('$') => {
                out.push('$');
                i += 1;
                copy_until(&mut out, &mut i, "$$");
            },
            ':' if next == Some(':') => {
                out.push_str("::");
                i += 2;
            },
            ':' if next.is_some_and(|n| n.is_alphabetic() || n == '_')
                && !(i > 0 && ident(chars[i - 1])) =>
            {
                let start = i + 1;
                let mut end = start;
                while end < chars.len() && ident(chars[end]) {
                    end += 1;
                }
                let name: String = chars[start..end].iter().collect();
                match found(&name) {
                    Some(text) => out.push_str(&text),
                    None => {
                        out.push(':');
                        out.push_str(&name);
                    },
                }
                i = end;
            },
            _ => {
                out.push(c);
                i += 1;
            },
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_are_found_outside_strings_comments_and_casts() {
        let sql = "SELECT ':no', x::int, \"a:b\" FROM t -- :nor\nWHERE id = :id AND p = :prov AND q = :id";
        assert_eq!(find(sql), ["id", "prov"]);
    }

    #[test]
    fn values_become_literals() {
        let sql = "SELECT * FROM t WHERE id = :id AND p = :p AND d = :d";
        let values = vec![
            ("id".to_owned(), "42".to_owned()),
            ("p".to_owned(), "Jawa Barat".to_owned()),
            ("d".to_owned(), "null".to_owned()),
        ];
        assert_eq!(
            bind(sql, &values),
            "SELECT * FROM t WHERE id = 42 AND p = 'Jawa Barat' AND d = null"
        );
        assert_eq!(literal("O'Brien"), "'O''Brien'");
        assert_eq!(literal("'as typed'"), "'as typed'");
    }
}
