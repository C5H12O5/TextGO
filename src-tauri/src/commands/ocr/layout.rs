//! Reading order of recognized text, shared by every OCR engine.
//!
//! Engines report lines, or fragments of lines split at wide gaps, with their boxes. Layout
//! groups them into rows, finds columns, and reads multi-column prose column by column and
//! anything else, such as tables and forms, row by row.

use super::{is_cjk, OcrLine, OcrResult};

// gap between fragments, relative to their median height, that separates columns
const GUTTER: f64 = 1.0;
// lines every column needs, and its median line width relative to the line height, to be read
// as prose, column by column; columns of labels, values or cells are read row by row
const PROSE_LINES: usize = 3;
const PROSE_WIDTH: f64 = 8.0;

type Row = Vec<OcrLine>;

impl OcrResult {
    /// Build a result from recognized lines or fragments in any order.
    ///
    /// Lines without text are left out. Fragments of a row are joined on one line of text, and
    /// rows are separated by newlines.
    pub(crate) fn arrange(lines: Vec<OcrLine>) -> Self {
        let lines: Vec<OcrLine> = lines
            .into_iter()
            .filter(|line| !line.text.is_empty())
            .collect();
        let rows: Vec<Row> = sections(reading_order(lines))
            .into_iter()
            .flat_map(read_section)
            .collect();
        let count = rows.len();
        let mut lines = Vec::new();
        for (index, mut row) in rows.into_iter().enumerate() {
            separate_row(&mut row);
            if index + 1 < count {
                if let Some(last) = row.last_mut() {
                    last.separator = "\n".into();
                }
            }
            lines.extend(row);
        }
        let text = lines
            .iter()
            .flat_map(|line| [line.text.as_str(), line.separator.as_str()])
            .collect();
        Self {
            text,
            lines,
            ..Self::default()
        }
    }
}

/// Rows of a run in reading order: columns of prose one after another, and other columns row
/// by row.
fn read_section(rows: Vec<Row>) -> Vec<Row> {
    let gutters = gutters(rows.iter().flatten());
    if gutters.is_empty() {
        return rows;
    }
    let columns = split_columns(&rows, &gutters);
    if columns.iter().all(|column| is_prose(column)) {
        columns.into_iter().flatten().collect()
    } else {
        rows
    }
}

/// Group text fragments into rows in reading order: rows from top to bottom, and the fragments
/// of a row from left to right.
///
/// The built-in engine reports boxes in the order its detector traced them, from the topmost
/// pixel down, so a fragment that starts slightly higher came before the one to its left, and
/// fragments split at wide gaps ended up on separate lines.
fn reading_order(mut lines: Vec<OcrLine>) -> Vec<Row> {
    let center = |line: &OcrLine| line.y + line.height / 2.0;
    lines.sort_by(|a, b| center(a).total_cmp(&center(b)));
    let mut rows: Vec<Row> = Vec::new();
    for line in lines {
        match rows.last_mut() {
            Some(row) if continues_row(row, &line) => row.push(line),
            _ => rows.push(vec![line]),
        }
    }
    for row in &mut rows {
        row.sort_by(|a, b| a.x.total_cmp(&b.x));
    }
    rows
}

/// Whether a level fragment belongs to a row: it shares at least half of its height with the
/// row's first fragment and lies beside, not above or below, every fragment already in the row.
fn continues_row(row: &[OcrLine], line: &OcrLine) -> bool {
    let Some(first) = row.first() else {
        return false;
    };
    if first.angle != 0.0 || line.angle != 0.0 {
        return false;
    }
    let shared_height = (first.y + first.height).min(line.y + line.height) - first.y.max(line.y);
    if shared_height < first.height.min(line.height) * 0.5 {
        return false;
    }
    // detection boxes are padded, so neighbors on a row may overlap a little
    row.iter().all(|other| {
        let shared_width = (other.x + other.width).min(line.x + line.width) - other.x.max(line.x);
        shared_width < other.height.min(line.height) * 0.5
    })
}

/// Separate the fragments of a row by a space, unless CJK characters meet across a narrow gap,
/// where the engine split text that was written without one.
fn separate_row(row: &mut [OcrLine]) {
    for index in 1..row.len() {
        let (before, after) = row.split_at_mut(index);
        let (previous, line) = (&mut before[index - 1], &after[0]);
        let gap = line.x - (previous.x + previous.width);
        let narrow = gap < previous.height.min(line.height) * 0.5;
        let cjk = previous.text.chars().last().is_some_and(is_cjk)
            && line.text.chars().next().is_some_and(is_cjk);
        let separator = if narrow && cjk { "" } else { " " };
        previous.separator = separator.to_string();
    }
}

/// Split rows into runs that share their columns.
///
/// A run with columns goes on while a gap between columns crosses all of its rows. A run without
/// columns goes on until a row brings columns of its own; a heading above columns joins them.
/// Tilted rows stand alone.
fn sections(rows: Vec<Row>) -> Vec<Vec<Row>> {
    let tilted = |row: &Row| row.iter().any(|line| line.angle != 0.0);
    let mut sections = Vec::new();
    let mut current: Vec<Row> = Vec::new();
    for row in rows {
        let continues = !current.is_empty() && !tilted(&row) && !current.iter().any(tilted) && {
            let joined = gutters(current.iter().flatten().chain(&row));
            if gutters(current.iter().flatten()).is_empty() {
                !joined.is_empty() || gutters(&row).is_empty()
            } else {
                !joined.is_empty()
            }
        };
        if !continues && !current.is_empty() {
            sections.push(std::mem::take(&mut current));
        }
        current.push(row);
    }
    if !current.is_empty() {
        sections.push(current);
    }
    sections
}

/// Gaps between columns: ranges, from left to right, that none of the fragments crosses and that
/// are at least `GUTTER` times their median height wide.
fn gutters<'a>(lines: impl IntoIterator<Item = &'a OcrLine>) -> Vec<(f64, f64)> {
    let lines: Vec<&OcrLine> = lines.into_iter().collect();
    let min = GUTTER * median(lines.iter().map(|line| line.height));
    let mut spans: Vec<(f64, f64)> = lines
        .iter()
        .map(|line| (line.x, line.x + line.width))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut gutters = Vec::new();
    let mut reach: Option<f64> = None;
    for (start, end) in spans {
        if let Some(reach) = reach.filter(|reach| start - reach >= min) {
            gutters.push((reach, start));
        }
        reach = Some(reach.map_or(end, |reach| reach.max(end)));
    }
    gutters
}

/// Column of a fragment: the number of gaps between columns to its left.
fn column_of(line: &OcrLine, gutters: &[(f64, f64)]) -> usize {
    let center = line.x + line.width / 2.0;
    gutters.iter().filter(|(_, end)| *end <= center).count()
}

/// The rows of each column, leaving out rows with nothing in it.
fn split_columns(rows: &[Row], gutters: &[(f64, f64)]) -> Vec<Vec<Row>> {
    let mut columns = vec![Vec::new(); gutters.len() + 1];
    for row in rows {
        let mut parts: Vec<Row> = vec![Vec::new(); gutters.len() + 1];
        for line in row {
            parts[column_of(line, gutters)].push(line.clone());
        }
        for (column, part) in columns.iter_mut().zip(parts) {
            if !part.is_empty() {
                column.push(part);
            }
        }
    }
    columns
}

/// Whether a column holds prose: several lines, most of them long.
fn is_prose(column: &[Row]) -> bool {
    column.len() >= PROSE_LINES
        && median(column.iter().map(|row| right(row) - left(row)))
            >= PROSE_WIDTH * median(column.iter().map(height))
}

fn left(row: &Row) -> f64 {
    row.iter().map(|line| line.x).fold(f64::INFINITY, f64::min)
}

fn right(row: &Row) -> f64 {
    row.iter()
        .map(|line| line.x + line.width)
        .fold(f64::NEG_INFINITY, f64::max)
}

fn height(row: &Row) -> f64 {
    row.iter().map(|line| line.height).fold(0.0, f64::max)
}

/// Middle value, the upper one of an even count; zero without values.
fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut values: Vec<f64> = values.collect();
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied().unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fragment(text: &str, x: f64, y: f64, width: f64, height: f64) -> OcrLine {
        OcrLine::from_rect(text.into(), x, y, width, height)
    }

    // width of a justified column of text in `column`
    const COLUMN_WIDTH: f64 = 300.0;

    /// Lines of a justified column at `x`, each `height` tall and `step` below the one before.
    /// Characters are half as wide as the line is tall, CJK ones as wide, and lines too long for
    /// the column fill it.
    fn column(x: f64, y: f64, height: f64, step: f64, lines: &[&str]) -> Vec<OcrLine> {
        lines
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let width: f64 = text
                    .chars()
                    .map(|c| if is_cjk(c) { height } else { height / 2.0 })
                    .sum();
                let width = width.min(COLUMN_WIDTH);
                fragment(text, x, y + index as f64 * step, width, height)
            })
            .collect()
    }

    fn texts(result: &OcrResult) -> Vec<&str> {
        result.lines.iter().map(|line| line.text.as_str()).collect()
    }

    fn separators(result: &OcrResult) -> Vec<&str> {
        result
            .lines
            .iter()
            .map(|line| line.separator.as_str())
            .collect()
    }

    #[test]
    fn text_is_each_line_followed_by_its_separator() {
        let lines = OcrResult::arrange(vec![
            fragment("second", 0.0, 30.0, 100.0, 20.0),
            fragment("first", 0.0, 0.0, 100.0, 20.0),
        ]);
        assert_eq!(texts(&lines), ["first", "second"]);
        assert_eq!(separators(&lines), ["\n", ""]);
        assert_eq!(lines.text, "first\nsecond");
        assert_eq!(OcrResult::arrange(Vec::new()).text, "");

        // fragments without text are left out
        let rows = OcrResult::arrange(vec![
            fragment("left", 0.0, 0.0, 80.0, 40.0),
            fragment("", 100.0, 0.0, 10.0, 40.0),
            fragment("right", 120.0, 0.0, 80.0, 40.0),
            fragment("", 300.0, 0.0, 10.0, 40.0),
            fragment("next", 0.0, 60.0, 80.0, 40.0),
        ]);
        assert_eq!(texts(&rows), ["left", "right", "next"]);
        assert_eq!(separators(&rows), [" ", "\n", ""]);
        let joined: String = rows
            .lines
            .iter()
            .map(|line| format!("{}{}", line.text, line.separator))
            .collect();
        assert_eq!(joined, rows.text);
    }

    #[test]
    fn fragments_of_a_row_read_left_to_right_on_one_line() {
        // the right fragment starts a few pixels higher, so the detector traced it first
        let result = OcrResult::arrange(vec![
            fragment("Status: Active", 760.0, 28.0, 170.0, 40.0),
            fragment("用户名：张三", 30.0, 34.0, 170.0, 40.0),
            fragment("Next row", 30.0, 90.0, 120.0, 40.0),
        ]);
        assert_eq!(
            texts(&result),
            ["用户名：张三", "Status: Active", "Next row"]
        );
        assert_eq!(separators(&result), [" ", "\n", ""]);
        assert_eq!(result.text, "用户名：张三 Status: Active\nNext row");
    }

    #[test]
    fn table_cells_are_read_row_by_row() {
        let result = OcrResult::arrange(vec![
            fragment("名称", 40.0, 24.0, 60.0, 36.0),
            fragment("大小", 460.0, 23.0, 60.0, 36.0),
            fragment("2.4 MB", 460.0, 81.0, 90.0, 36.0),
            fragment("修改日期", 880.0, 25.0, 110.0, 36.0),
            fragment("report.pdf", 40.0, 80.0, 140.0, 36.0),
            fragment("2026-11-30", 880.0, 79.0, 150.0, 36.0),
            fragment("notes.txt", 40.0, 138.0, 130.0, 36.0),
            fragment("12", 460.0, 137.0, 30.0, 36.0),
            fragment("KB", 496.0, 137.0, 30.0, 36.0),
        ]);
        assert_eq!(
            result.text,
            "名称 大小 修改日期\nreport.pdf 2.4 MB 2026-11-30\nnotes.txt 12 KB"
        );
    }

    #[test]
    fn labels_and_their_values_are_read_row_by_row() {
        let mut lines = column(20.0, 0.0, 20.0, 32.0, &["Name", "Email", "Language"]);
        lines.extend(column(
            200.0,
            0.0,
            20.0,
            32.0,
            &["Jane Doe", "jane@example.com", "English"],
        ));
        assert_eq!(
            OcrResult::arrange(lines).text,
            "Name Jane Doe\nEmail jane@example.com\nLanguage English"
        );
    }

    #[test]
    fn columns_of_prose_are_read_one_after_another() {
        // a heading over the left column, then two columns whose lines share their rows
        let mut lines = vec![fragment("Release notes", 20.0, 0.0, 182.0, 28.0)];
        lines.extend(column(
            20.0,
            50.0,
            20.0,
            30.0,
            &[
                "Screenshot OCR now finds columns",
                "of text and reads each of them from",
                "top to bottom.",
            ],
        ));
        lines.extend(column(
            480.0,
            50.0,
            20.0,
            30.0,
            &[
                "Tables are still read row by row,",
                "so every row of cells stays on one",
                "line.",
            ],
        ));
        assert_eq!(
            OcrResult::arrange(lines).text,
            "Release notes\nScreenshot OCR now finds columns\nof text and reads each of them from\n\
             top to bottom.\nTables are still read row by row,\nso every row of cells stays on one\nline."
        );
    }

    #[test]
    fn stacked_lines_stay_on_separate_rows() {
        // padded boxes of tightly spaced lines overlap by less than half their height
        let tight = reading_order(vec![
            fragment("second", 0.0, 30.0, 300.0, 40.0),
            fragment("first", 0.0, 0.0, 300.0, 40.0),
        ]);
        assert_eq!(tight.len(), 2);
        assert_eq!(tight[0][0].text, "first");

        // boxes sharing most of their height are still different rows when one is above the other
        let overlapping = reading_order(vec![
            fragment("first", 0.0, 0.0, 300.0, 40.0),
            fragment("second", 10.0, 15.0, 300.0, 40.0),
        ]);
        assert_eq!(overlapping.len(), 2);

        // tilted text is never merged into a row, and stands apart from the rows around it
        let mut tilted = fragment("tilted", 400.0, 0.0, 200.0, 40.0);
        tilted.angle = 12.0;
        let lines = vec![fragment("level", 0.0, 0.0, 300.0, 40.0), tilted];
        assert_eq!(reading_order(lines.clone()).len(), 2);
        assert_eq!(OcrResult::arrange(lines).text, "level\ntilted");
    }

    #[test]
    fn cjk_fragments_split_at_a_narrow_gap_join_without_a_space() {
        let narrow = OcrResult::arrange(vec![
            fragment("截图", 0.0, 0.0, 80.0, 40.0),
            fragment("识字", 85.0, 0.0, 80.0, 40.0),
        ]);
        assert_eq!(narrow.text, "截图识字");
        assert_eq!(separators(&narrow), ["", ""]);

        // menu items and other CJK words set apart keep a space
        let wide = OcrResult::arrange(vec![
            fragment("文件", 0.0, 0.0, 52.0, 36.0),
            fragment("编辑", 120.0, 0.0, 52.0, 36.0),
        ]);
        assert_eq!(wide.text, "文件 编辑");

        // Latin words split at any gap keep their space
        let latin = OcrResult::arrange(vec![
            fragment("Screenshot", 0.0, 0.0, 160.0, 40.0),
            fragment("OCR", 162.0, 0.0, 60.0, 40.0),
        ]);
        assert_eq!(latin.text, "Screenshot OCR");
    }
}
