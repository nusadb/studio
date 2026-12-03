//! Line editing commands of the SQL editor: comment, duplicate, delete, move, indent, case,
//! and the indentation a new line takes. Each takes the text and the selection (anchor and
//! caret as byte offsets) and returns the new text with the new anchor and caret.

/// The result of a command: new text, new anchor, new caret.
pub type Edited = (String, usize, usize);

const INDENT: &str = "    ";

/// The byte range of the whole lines the selection touches, without the last line's newline.
/// A selection ending at the very start of a line does not take that line.
fn line_span(text: &str, a: usize, b: usize) -> (usize, usize) {
    let (lo, hi) = (a.min(b).min(text.len()), a.max(b).min(text.len()));
    let hi = if hi > lo && text[..hi].ends_with('\n') {
        hi - 1
    } else {
        hi
    };
    let start = text[..lo].rfind('\n').map_or(0, |i| i + 1);
    let end = text[hi..].find('\n').map_or(text.len(), |i| hi + i);
    (start, end)
}

fn clamp(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Ctrl+/ : comment the touched lines with `-- `, or uncomment them when all already are.
#[must_use]
pub fn toggle_comment(text: &str, a: usize, b: usize) -> Edited {
    let (start, end) = line_span(text, a, b);
    let block = &text[start..end];
    let lines: Vec<&str> = block.split('\n').collect();
    let filled: Vec<&&str> = lines.iter().filter(|l| !l.trim().is_empty()).collect();
    let commented = !filled.is_empty() && filled.iter().all(|l| l.trim_start().starts_with("--"));
    let indent = filled
        .iter()
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out = Vec::with_capacity(lines.len());
    // Per line: where bytes were added or removed, and how many (negative: removed).
    let mut changes: Vec<(usize, isize)> = Vec::with_capacity(lines.len());
    for line in &lines {
        if line.trim().is_empty() && lines.len() > 1 {
            out.push((*line).to_owned());
            changes.push((0, 0));
        } else if commented {
            let lead = line.len() - line.trim_start().len();
            let rest = &line[lead..];
            let cut = if rest.starts_with("-- ") { 3 } else { 2 };
            out.push(format!("{}{}", &line[..lead], &rest[cut..]));
            changes.push((lead, -(cut as isize)));
        } else {
            let at = indent.min(line.len());
            out.push(format!("{}-- {}", &line[..at], &line[at..]));
            changes.push((at, 3));
        }
    }
    let new_block = out.join("\n");
    let new = format!("{}{new_block}{}", &text[..start], &text[end..]);
    let shift = |at: usize| -> usize {
        if at < start {
            return at;
        }
        if at > end {
            return at + new_block.len() - block.len();
        }
        let mut old_line = start;
        let mut new_line = start;
        for (i, line) in lines.iter().enumerate() {
            let old_end = old_line + line.len();
            if at <= old_end {
                let col = at - old_line;
                let (pos, delta) = changes[i];
                let col = if delta >= 0 {
                    if col >= pos {
                        col + delta as usize
                    } else {
                        col
                    }
                } else {
                    let r = delta.unsigned_abs();
                    if col <= pos {
                        col
                    } else if col >= pos + r {
                        col - r
                    } else {
                        pos
                    }
                };
                return clamp(&new, new_line + col);
            }
            old_line = old_end + 1;
            new_line += out[i].len() + 1;
        }
        clamp(&new, at)
    };
    let (na, nb) = (shift(a), shift(b));
    (new, na, nb)
}

/// Ctrl+D: duplicate the touched lines below themselves and select the copy.
#[must_use]
pub fn duplicate_lines(text: &str, a: usize, b: usize) -> Edited {
    let (start, end) = line_span(text, a, b);
    let block = &text[start..end];
    let new = format!("{}\n{block}{}", &text[..end], &text[end..]);
    let offset = block.len() + 1;
    (new, a + offset, b + offset)
}

/// Ctrl+Shift+K: delete the touched lines.
#[must_use]
pub fn delete_lines(text: &str, a: usize, b: usize) -> Edited {
    let (start, end) = line_span(text, a, b);
    let (cut_start, cut_end) = if end < text.len() {
        (start, end + 1)
    } else if start > 0 {
        (start - 1, end)
    } else {
        (start, end)
    };
    let new = format!("{}{}", &text[..cut_start], &text[cut_end..]);
    let at = clamp(&new, cut_start.min(new.len()));
    // Land at the start of the line that took the deleted lines' place.
    let at = if cut_start < start {
        new[..at].rfind('\n').map_or(0, |i| i + 1)
    } else {
        at
    };
    (new, at, at)
}

/// Alt+↑ / Alt+↓: move the touched lines one line up or down; the selection follows.
#[must_use]
pub fn move_lines(text: &str, a: usize, b: usize, up: bool) -> Option<Edited> {
    let (start, end) = line_span(text, a, b);
    let block = &text[start..end];
    if up {
        if start == 0 {
            return None;
        }
        let prev_start = text[..start - 1].rfind('\n').map_or(0, |i| i + 1);
        let prev = &text[prev_start..start - 1];
        let new = format!("{}{block}\n{prev}{}", &text[..prev_start], &text[end..]);
        let back = prev.len() + 1;
        Some((new, a - back, b - back))
    } else {
        if end >= text.len() {
            return None;
        }
        let next_end = text[end + 1..]
            .find('\n')
            .map_or(text.len(), |i| end + 1 + i);
        let next = &text[end + 1..next_end];
        let new = format!("{}{next}\n{block}{}", &text[..start], &text[next_end..]);
        let fwd = next.len() + 1;
        Some((new, a + fwd, b + fwd))
    }
}

/// Tab with a selection over several lines: indent them. Without: four spaces at the caret.
#[must_use]
pub fn indent(text: &str, a: usize, b: usize) -> Edited {
    let multi = text[a.min(b)..a.max(b)].contains('\n');
    if !multi {
        let (lo, hi) = (a.min(b), a.max(b));
        let new = format!("{}{INDENT}{}", &text[..lo], &text[hi..]);
        let at = lo + INDENT.len();
        return (new, at, at);
    }
    let (start, end) = line_span(text, a, b);
    let lines: Vec<String> = text[start..end]
        .split('\n')
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("{INDENT}{l}")
            }
        })
        .collect();
    let block = lines.join("\n");
    let grown = block.len() - (end - start);
    let new = format!("{}{block}{}", &text[..start], &text[end..]);
    // The selection grows to cover the whole indented lines.
    if a <= b {
        (new, start, end + grown)
    } else {
        (new, end + grown, start)
    }
}

/// Shift+Tab: take up to four spaces (or a tab) off the start of each touched line.
#[must_use]
pub fn outdent(text: &str, a: usize, b: usize) -> Edited {
    let (start, end) = line_span(text, a, b);
    let mut removed_first = 0;
    let lines: Vec<&str> = text[start..end]
        .split('\n')
        .enumerate()
        .map(|(i, l)| {
            let cut = if l.starts_with('\t') {
                1
            } else {
                l.len() - l.trim_start_matches(' ').len()
            }
            .min(INDENT.len());
            if i == 0 {
                removed_first = cut;
            }
            &l[cut..]
        })
        .collect();
    let block = lines.join("\n");
    let shrunk = (end - start) - block.len();
    let new = format!("{}{block}{}", &text[..start], &text[end..]);
    if a == b {
        let at = clamp(&new, a.saturating_sub(removed_first).max(start));
        return (new, at, at);
    }
    let (lo, hi) = (start, end - shrunk);
    if a <= b { (new, lo, hi) } else { (new, hi, lo) }
}

/// Ctrl+Shift+U / Ctrl+Shift+L: the selection in upper or lower case; without a selection,
/// the word at the caret.
#[must_use]
pub fn change_case(text: &str, a: usize, b: usize, upper: bool) -> Edited {
    let (mut lo, mut hi) = (a.min(b), a.max(b));
    if lo == hi {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        lo = text[..lo]
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map_or(lo, |(i, _)| i);
        hi = text[hi..]
            .char_indices()
            .find(|(_, c)| !is_word(*c))
            .map_or(text.len(), |(i, _)| hi + i);
    }
    let part = &text[lo..hi];
    let changed = if upper {
        part.to_uppercase()
    } else {
        part.to_lowercase()
    };
    let new = format!("{}{changed}{}", &text[..lo], &text[hi..]);
    let hi = lo + changed.len();
    if a <= b { (new, lo, hi) } else { (new, hi, lo) }
}

/// Enter: a new line indented like the current one, one step deeper after an open bracket.
#[must_use]
pub fn newline(text: &str, a: usize, b: usize) -> Edited {
    let (lo, hi) = (a.min(b), a.max(b));
    let line_start = text[..lo].rfind('\n').map_or(0, |i| i + 1);
    let line = &text[line_start..lo];
    let mut lead: String = line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    if line.trim_end().ends_with('(') {
        lead.push_str(INDENT);
    }
    let insert = format!("\n{lead}");
    let new = format!("{}{insert}{}", &text[..lo], &text[hi..]);
    let at = lo + insert.len();
    (new, at, at)
}

/// The byte offset where line `line` (1-based) starts, clamped to the text.
#[must_use]
pub fn line_offset(text: &str, line: usize) -> usize {
    if line <= 1 {
        return 0;
    }
    text.match_indices('\n')
        .nth(line - 2)
        .map_or(text.len(), |(i, _)| i + 1)
}

/// Line and column (both 1-based, column in characters) of byte `at`.
#[must_use]
pub fn line_col(text: &str, at: usize) -> (usize, usize) {
    let at = clamp(text, at);
    let before = &text[..at];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comment_toggles_both_ways() {
        let text = "SELECT 1;\n  SELECT 2;\nSELECT 3;";
        let (c, _, _) = toggle_comment(text, 0, 15);
        assert_eq!(c, "-- SELECT 1;\n--   SELECT 2;\nSELECT 3;");
        let (u, _, _) = toggle_comment(&c, 0, 20);
        assert_eq!(u, text);
        // The caret stays on its character.
        let (c, a, _) = toggle_comment("abc", 2, 2);
        assert_eq!((c.as_str(), a), ("-- abc", 5));
    }

    #[test]
    fn lines_duplicate_delete_and_move() {
        let text = "a\nbb\nc";
        assert_eq!(
            duplicate_lines(text, 3, 3),
            ("a\nbb\nbb\nc".to_owned(), 6, 6)
        );
        assert_eq!(delete_lines(text, 3, 3).0, "a\nc");
        assert_eq!(delete_lines(text, 6, 6).0, "a\nbb");
        assert_eq!(
            move_lines(text, 3, 3, true),
            Some(("bb\na\nc".to_owned(), 1, 1))
        );
        assert_eq!(
            move_lines(text, 3, 3, false),
            Some(("a\nc\nbb".to_owned(), 5, 5))
        );
        assert_eq!(move_lines(text, 0, 0, true), None);
        assert_eq!(move_lines(text, 6, 6, false), None);
    }

    #[test]
    fn indent_and_outdent() {
        assert_eq!(indent("ab", 1, 1), ("a    b".to_owned(), 5, 5));
        let (i, a, b) = indent("a\nb", 0, 3);
        assert_eq!((i.as_str(), a, b), ("    a\n    b", 0, 11));
        assert_eq!(outdent(&i, 0, 11).0, "a\nb");
        assert_eq!(outdent("      x", 7, 7), ("  x".to_owned(), 3, 3));
    }

    #[test]
    fn case_of_word_or_selection() {
        assert_eq!(change_case("select x", 2, 2, true).0, "SELECT x");
        assert_eq!(change_case("SELECT X", 0, 8, false).0, "select x");
    }

    #[test]
    fn newline_keeps_indent() {
        assert_eq!(newline("  a", 3, 3), ("  a\n  ".to_owned(), 6, 6));
        assert_eq!(newline("f(", 2, 2).0, "f(\n    ");
    }

    #[test]
    fn positions() {
        assert_eq!(line_offset("a\nbb\nc", 3), 5);
        assert_eq!(line_offset("a", 9), 1);
        assert_eq!(line_col("a\nbé", 5), (2, 3));
    }
}
