//! Where a row goes in a seed, and how a cell is written there. The rest of the file stays the way it is.

use super::newline;

use serde::{Deserialize, Serialize};

/// A new row for a seed, with room for what only people know.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    /// Where it goes, in bytes.
    pub at: usize,
    /// What comes in front of it, and behind it.
    pub before: String,
    pub after: String,
    /// The names of the columns, the way the file has them.
    pub names: Vec<String>,
    pub delimiter: String,
    /// Whether the file puts everything between quotes.
    pub is_quoted: bool,
    /// What's in the last row, to show what belongs where.
    pub last: Vec<String>,
}

/// Finds the place for a row. Only in a file where every row has as many cells as there are names for them.
pub fn place(file: &str, delimiter: &str) -> Option<Row> {
    // Something that can also be a part of a cell, or of a quote, isn't one that this can count on.
    if delimiter.chars().count() != 1 || delimiter.contains(['"', '\n', '\r']) {
        return None;
    }
    let rows = rows(file, delimiter)?;
    let (names, others) = rows.split_first()?;
    let is_even = others.iter().all(|row| row.cells.len() == names.cells.len());
    let texts: Vec<String> = names.cells.iter().map(|cell| plain(cell)).collect();
    if !is_even || texts.iter().any(|name| name.trim().is_empty()) {
        return None;
    }
    let last = rows.last()?;
    let ends = newline(file);
    // Below the last row, also when there are empty lines below that. And without a line break at the end, there still isn't one.
    let is_open = !file[last.end..].starts_with(['\n', '\r']);
    let at = if is_open { last.end } else { last.end + file[last.end..].find('\n').map_or(file.len() - last.end, |at| at + 1) };
    let (before, after) = if is_open { (ends.into(), String::new()) } else { (String::new(), ends.into()) };
    // Numbers are often bare when everything else isn't.
    let is_quoted = rows.iter().rev().take(20).flat_map(|row| &row.cells).all(|cell| cell.starts_with('"') || is_number(cell));
    let is_quoted = is_quoted && names.cells.iter().all(|cell| cell.starts_with('"'));
    let last = if others.is_empty() { Vec::new() } else { last.cells.iter().map(|cell| plain(cell)).collect() };
    Some(Row { at, before, after, names: texts, delimiter: delimiter.into(), is_quoted, last })
}

struct Line<'a> {
    cells: Vec<&'a str>,
    /// Just behind the last cell.
    end: usize,
}

/// Every row that isn't empty. Nothing when a quote is somewhere it shouldn't be, or when a line ends in a way that not everyone takes for
/// an end, because then it isn't clear what's a row.
fn rows<'a>(file: &'a str, delimiter: &str) -> Option<Vec<Line<'a>>> {
    let start = file.len() - file.trim_start_matches('\u{feff}').len();
    let (mut rows, mut cells, mut from, mut at) = (Vec::new(), Vec::new(), start, start);
    while at < file.len() {
        let rest = &file[at..];
        if at == from && rest.starts_with('"') {
            at += quoted(rest)?;
            let next = &file[at..];
            if !(next.is_empty() || next.starts_with(delimiter) || next.starts_with(['\n', '\r'])) {
                return None;
            }
        } else if rest.starts_with(delimiter) {
            cells.push(&file[from..at]);
            at += delimiter.len();
            from = at;
        } else if rest.starts_with('\r') && !rest.starts_with("\r\n") {
            return None;
        } else if rest.starts_with(['\n', '\r']) {
            cells.push(&file[from..at]);
            let line = Line { cells: std::mem::take(&mut cells), end: at };
            rows.extend(Some(line).filter(|line| line.cells != [""]));
            at += if rest.starts_with("\r\n") { 2 } else { 1 };
            from = at;
        } else if rest.starts_with('"') {
            return None;
        } else {
            at += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    if from < file.len() || !cells.is_empty() {
        cells.push(&file[from..]);
        rows.push(Line { cells, end: file.len() });
    }
    Some(rows)
}

/// How long something in quotes is, with both of them. Nothing when the second one isn't there.
fn quoted(text: &str) -> Option<usize> {
    let mut at = 1;
    loop {
        at += text[at..].find('"')? + 1;
        if !text[at..].starts_with('"') {
            return Some(at);
        }
        at += 1;
    }
}

fn plain(cell: &str) -> String {
    match cell.strip_prefix('"').and_then(|cell| cell.strip_suffix('"')) {
        Some(inside) => inside.replace("\"\"", "\""),
        None => cell.into(),
    }
}

fn is_number(text: &str) -> bool {
    text.parse::<f64>().is_ok_and(f64::is_finite)
}

impl Row {
    /// A cell with this text in it. An empty one has nothing in it at all.
    pub fn cell(&self, text: &str) -> String {
        let needs = text.contains(['"', '\n', '\r']) || text.contains(&self.delimiter) || text.trim() != text;
        if needs || (self.is_quoted && !text.is_empty() && !is_number(text)) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file with a row of these cells.
    fn with(file: &str, delimiter: &str, cells: &[&str]) -> Option<String> {
        let row = place(file, delimiter)?;
        let cells: Vec<String> = cells.iter().map(|cell| row.cell(cell)).collect();
        Some(format!("{}{}{}{}{}", &file[..row.at], row.before, cells.join(&row.delimiter), row.after, &file[row.at..]))
    }

    #[test]
    fn a_row_goes_below_the_last_one() {
        for (file, delimiter, cells, expected) in [
            ("id,name\n1,Harbour\n", ",", ["2", "Zoo"], "id,name\n1,Harbour\n2,Zoo\n"),
            ("id,name\n1,Harbour", ",", ["2", "Zoo"], "id,name\n1,Harbour\n2,Zoo"),
            ("id,name\r\n1,Harbour\r\n", ",", ["2", "Zoo"], "id,name\r\n1,Harbour\r\n2,Zoo\r\n"),
            ("id,name\n1,Harbour\n\n\n", ",", ["2", "Zoo"], "id,name\n1,Harbour\n2,Zoo\n\n\n"),
            // No rows yet, and a mark that some programs put in front.
            ("\u{feff}id,name\n", ",", ["2", "Zoo"], "\u{feff}id,name\n2,Zoo\n"),
            ("id;name\n1;Harbour, north\n", ";", ["2", "a;b"], "id;name\n1;Harbour, north\n2;\"a;b\"\n"),
            // Something in a cell that looks like the end of it.
            ("id,name\n1,\"Har\"\"bour,\nnorth\"\n", ",", ["2", "a\"b"], "id,name\n1,\"Har\"\"bour,\nnorth\"\n2,\"a\"\"b\"\n"),
            ("\"id\",\"name\"\n1,\"Harbour\"\n", ",", ["2", "Zoo"], "\"id\",\"name\"\n1,\"Harbour\"\n2,\"Zoo\"\n"),
            ("\"id\",name\n1,\"Harbour\"\n", ",", ["2", "Zoo"], "\"id\",name\n1,\"Harbour\"\n2,Zoo\n"),
            // Spaces around it would be gone, and an empty cell stays empty.
            ("id,name\n1,\n", ",", ["2", " Zoo"], "id,name\n1,\n2,\" Zoo\"\n"),
            ("\"id\",\"name\"\n\"1\",\"\"\n", ",", ["2", ""], "\"id\",\"name\"\n\"1\",\"\"\n2,\n"),
        ] {
            assert_eq!(with(file, delimiter, &cells).as_deref(), Some(expected), "{file:?}");
        }
    }

    /// The page shows the new row while someone types in it, so it has to write cells in the same way. Its tests use the same list.
    #[test]
    fn the_page_writes_a_cell_in_the_same_way() {
        #[derive(Deserialize)]
        struct Case {
            delimiter: String,
            is_quoted: bool,
            text: String,
            cell: String,
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!("../../../world/tests/cells.json")).unwrap();
        for Case { delimiter, is_quoted, text, cell } in cases {
            let row = Row { at: 0, before: String::new(), after: String::new(), names: vec![], delimiter, is_quoted, last: vec![] };
            assert_eq!(row.cell(&text), cell, "{text:?}");
        }
    }

    #[test]
    fn a_file_that_is_not_clear_stays_the_way_it_is() {
        for (file, delimiter) in [
            ("", ","),
            ("\n\n", ","),
            // Not every row is as long as the first one.
            ("id,name\n1\n", ","),
            ("id,name\n1,a,b\n", ","),
            // A name that's missing, and a quote where there shouldn't be one.
            ("id,\n1,a\n", ","),
            ("id,name\n1,a\"b\n", ","),
            ("id,name\n1,\"a\"b\n", ","),
            ("id,name\n1,\"a\n", ","),
            ("id||name\n1||a\n", "||"),
            ("id,name\n", ""),
            // Not everyone takes this for the end of a line.
            ("id,name\r1,a\r", ","),
            ("id,name\n1,a\r2,b\n", ","),
        ] {
            assert_eq!(place(file, delimiter), None, "{file:?}");
        }
    }
}
