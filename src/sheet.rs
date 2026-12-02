//! Spreadsheets for import: every sheet of an .xlsx, .xlsm, .xlsb, .xls or .ods workbook as a
//! grid of text cells, the way a delimited file reads.

use calamine::{Data, Reader, open_workbook_auto};
use std::path::Path;

/// File extensions read as a workbook.
pub const EXTENSIONS: [&str; 5] = ["xlsx", "xlsm", "xlsb", "xls", "ods"];

/// One sheet: its name and its rows of cells (`None` for an empty cell).
pub type Sheet = (String, Vec<Vec<Option<String>>>);

/// Whether `path` names a workbook.
#[must_use]
pub fn is_workbook(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Every sheet of the workbook at `path`, in the workbook's order.
///
/// # Errors
/// When the file is not a workbook calamine can read.
pub fn read(path: &Path) -> Result<Vec<Sheet>, String> {
    let mut book =
        open_workbook_auto(path).map_err(|e| format!("Could not read the workbook: {e}"))?;
    let mut out = Vec::new();
    for name in book.sheet_names() {
        let range = book
            .worksheet_range(&name)
            .map_err(|e| format!("Could not read sheet {name}: {e}"))?;
        let rows: Vec<Vec<Option<String>>> = range
            .rows()
            .map(|row| row.iter().map(text).collect())
            .collect();
        out.push((name, trim(rows)));
    }
    Ok(out)
}

/// A cell as the text COPY loads: numbers without a stray `.0`, dates as ISO 8601.
#[must_use]
pub fn text(cell: &Data) -> Option<String> {
    match cell {
        Data::Empty | Data::Error(_) => None,
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => Some(s.clone()),
        Data::Int(n) => Some(n.to_string()),
        Data::Float(f) => Some(number(*f)),
        Data::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
        Data::DateTime(d) => {
            if d.is_duration() {
                return Some(number(d.as_f64()));
            }
            let (y, mo, da, h, mi, s, ms) = d.to_ymd_hms_milli();
            Some(if d.as_f64().fract() == 0.0 {
                format!("{y:04}-{mo:02}-{da:02}")
            } else if y <= 1900 && d.as_f64() < 1.0 {
                format!("{h:02}:{mi:02}:{s:02}")
            } else if ms > 0 {
                format!("{y:04}-{mo:02}-{da:02} {h:02}:{mi:02}:{s:02}.{ms:03}")
            } else {
                format!("{y:04}-{mo:02}-{da:02} {h:02}:{mi:02}:{s:02}")
            })
        },
    }
}

/// `3.0` → `3`, `0.1` stays `0.1`.
fn number(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{f:.0}")
    } else {
        f.to_string()
    }
}

/// Drop trailing rows that hold nothing, which formatted but empty cells leave behind.
fn trim(mut rows: Vec<Vec<Option<String>>>) -> Vec<Vec<Option<String>>> {
    while rows.last().is_some_and(|r| r.iter().all(Option::is_none)) {
        rows.pop();
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_read_as_copy_text() {
        assert_eq!(text(&Data::Float(3.0)).as_deref(), Some("3"));
        assert_eq!(text(&Data::Float(2.5)).as_deref(), Some("2.5"));
        assert_eq!(text(&Data::Int(-7)).as_deref(), Some("-7"));
        assert_eq!(text(&Data::Bool(true)).as_deref(), Some("true"));
        assert_eq!(text(&Data::Empty), None);
        assert_eq!(text(&Data::String("a".into())).as_deref(), Some("a"));
    }

    #[test]
    fn workbooks_are_known_by_extension() {
        assert!(is_workbook(Path::new("a/b.XLSX")));
        assert!(is_workbook(Path::new("b.ods")));
        assert!(!is_workbook(Path::new("b.csv")));
    }

    #[test]
    fn a_written_workbook_reads_back() {
        let path = std::env::temp_dir().join(format!("nusadb-sheet-{}.xlsx", std::process::id()));
        let mut book = rust_xlsxwriter::Workbook::new();
        let ws = book.add_worksheet();
        ws.set_name("People").expect("name");
        ws.write_string(0, 0, "id").expect("cell");
        ws.write_string(0, 1, "name").expect("cell");
        ws.write_number(1, 0, 1.0).expect("cell");
        ws.write_string(1, 1, "Ani").expect("cell");
        ws.write_number(2, 0, 2.0).expect("cell");
        book.save(&path).expect("save");
        let sheets = read(&path).expect("read");
        let _ = std::fs::remove_file(&path);
        assert_eq!(sheets[0].0, "People");
        assert_eq!(sheets[0].1[1], vec![Some("1".into()), Some("Ani".into())]);
        assert_eq!(sheets[0].1[2], vec![Some("2".into()), None]);
    }
}
