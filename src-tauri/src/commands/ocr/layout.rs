//! Reading order and structure of recognized text, shared by every OCR engine.
//!
//! Engines report lines, or fragments of lines split at wide gaps, with their boxes. Layout
//! groups them into rows, finds columns, reads multi-column prose column by column and anything
//! else row by row, with tabs between the cells of tables, and marks where paragraphs end, so the
//! recognized text can keep every line or merge the lines of each paragraph.

use super::{is_cjk, OcrLine, OcrResult};

// gap between fragments, relative to their median height, that separates columns
const GUTTER: f64 = 1.0;
// the same between cells once rows are known to have several; numbers aligned to the right end
// close to the next column
const CELL_GAP: f64 = 0.5;
// lines every column needs, and its median line width relative to the line height, to be read
// as prose, column by column; columns of labels, values or cells are read row by row
const PROSE_LINES: usize = 3;
const PROSE_WIDTH: f64 = 8.0;
// space between rows beyond the usual, relative to the line height, that separates paragraphs
const PARAGRAPH_GAP: f64 = 0.5;
// first-line indent, relative to the line height, that starts a paragraph
const INDENT: f64 = 1.0;
// space before a word, relative to the line height
const SPACE: f64 = 0.5;
// width of a space relative to other characters, and the margin a word is measured with, so
// that a line ending a little early is not taken for the end of a paragraph; with spaces counted
// as whole characters, words in recognized lines came out about a quarter too narrow
const SPACE_WIDTH: f64 = 0.4;
const WORD_MARGIN: f64 = 1.2;
// how far, relative to its height, a fragment may rise or fall from end to end and still be read
// as level text; engines tilt the boxes of short words by a degree or two
const TILT: f64 = 0.25;

/// How a recognized line ends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LineEnd {
    /// The last line.
    #[default]
    Last,
    /// Another fragment of the row follows after a space.
    Space,
    /// Another fragment of the row follows directly, as in CJK text split at a narrow gap.
    Join,
    /// Another cell of the table row follows after tabs.
    Cell,
    /// The next row continues the paragraph.
    Row,
    /// The next row starts a paragraph, a table row or another block of text.
    Paragraph,
}

type Row = Vec<OcrLine>;

impl OcrResult {
    /// Build a result from recognized lines or fragments in any order.
    ///
    /// Lines without text are left out. The text keeps every row on its own line; see
    /// [`OcrResult::merge_paragraphs`] for the other way to write it.
    pub(crate) fn arrange(lines: Vec<OcrLine>) -> Self {
        let lines: Vec<OcrLine> = lines
            .into_iter()
            .filter(|line| !line.text.is_empty())
            .collect();
        let mut layout = Layout::default();
        for section in sections(reading_order(lines)) {
            layout.add(&section);
        }
        let mut result = Self {
            lines: layout.lines,
            ..Self::default()
        };
        result.write_text(false);
        result
    }

    /// Write the lines of each paragraph on one line of text: CJK lines join directly, others
    /// with a space, and a word broken at a line-end hyphen becomes one word again.
    pub fn merge_paragraphs(&mut self) {
        self.write_text(true);
    }

    /// Set what follows each line and build the text from the lines.
    ///
    /// Only the text has the tabs of empty cells before the very first line, which no line
    /// comes before.
    fn write_text(&mut self, merge: bool) {
        for index in 0..self.lines.len() {
            let (current, rest) = self.lines.split_at_mut(index + 1);
            let line = &mut current[index];
            let separator = match (line.end, rest.first()) {
                (LineEnd::Row, Some(next)) if merge => join_rows(line, next),
                (LineEnd::Space, Some(_)) => " ",
                (LineEnd::Row | LineEnd::Paragraph, Some(_)) => "\n",
                _ => "",
            };
            line.separator = separator.to_string();
            line.separator
                .push_str(&tabs(rest.first().map_or(0, |next| next.tabs)));
        }
        self.text = tabs(self.lines.first().map_or(0, |line| line.tabs));
        for line in &self.lines {
            self.text.push_str(&line.text);
            self.text.push_str(&line.separator);
        }
    }
}

fn tabs(count: usize) -> String {
    "\t".repeat(count)
}

/// What joins the last line of a row to the next one in its paragraph, removing the hyphen of
/// a word broken across them. Like other tools, this also joins a hyphenated compound broken at
/// its hyphen, such as `well-` and `known`, into one word.
fn join_rows(line: &mut OcrLine, next: &OcrLine) -> &'static str {
    let first = next.text.chars().next();
    if let Some(stem) = line.text.strip_suffix('-') {
        if stem
            .chars()
            .last()
            .is_some_and(|c| c.is_alphabetic() && !is_cjk(c))
        {
            // a lowercase continuation finishes the word; otherwise the hyphen belongs to it
            if first.is_some_and(char::is_lowercase) {
                line.text.truncate(stem.len());
            }
            return "";
        }
    }
    if line.text.chars().last().is_some_and(is_cjk) || first.is_some_and(is_cjk) {
        ""
    } else {
        " "
    }
}

/// Lines in reading order, with how each ends.
#[derive(Default)]
struct Layout {
    lines: Vec<OcrLine>,
}

impl Layout {
    /// Add a run of rows: rows without columns as paragraphs, columns of prose one after
    /// another, and other columns, such as tables and forms, row by row.
    fn add(&mut self, rows: &[Row]) {
        self.end_last(LineEnd::Paragraph);
        let gutters = gutters(rows.iter().flatten());
        if gutters.is_empty() {
            self.add_block(rows);
            return;
        }
        let columns = split_columns(rows, &gutters);
        if !columns.iter().all(|column| is_prose(column)) {
            self.add_rows(rows);
            return;
        }
        for (index, column) in columns.iter().enumerate() {
            if let Some(previous) = index.checked_sub(1).map(|index| &columns[index]) {
                // a paragraph may go on at the top of the next column; columns rarely break
                // between sentences, so one that ends a sentence is taken to end its paragraph
                let (Some(last), Some(first)) = (previous.last(), column.first()) else {
                    continue;
                };
                let starts = ends_sentence(last)
                    || starts_paragraph(last, first, bounds(previous), bounds(column), None);
                self.end_last(if starts {
                    LineEnd::Paragraph
                } else {
                    LineEnd::Row
                });
            }
            self.add_block(column);
        }
    }

    /// Set how the last line added so far ends.
    fn end_last(&mut self, end: LineEnd) {
        if let Some(line) = self.lines.last_mut() {
            line.end = end;
        }
    }

    /// Add rows of one column, finding where its paragraphs start.
    fn add_block(&mut self, rows: &[Row]) {
        let block = bounds(rows);
        let gaps: Vec<f64> = rows
            .windows(2)
            .map(|pair| top(&pair[1]) - bottom(&pair[0]))
            .collect();
        let usual_gap = median(gaps.iter().copied());
        for (index, row) in rows.iter().enumerate() {
            if let Some(previous) = index.checked_sub(1).map(|index| &rows[index]) {
                let starts = starts_paragraph(previous, row, block, block, Some(usual_gap));
                self.end_last(if starts {
                    LineEnd::Paragraph
                } else {
                    LineEnd::Row
                });
            }
            self.add_row(row);
        }
    }

    /// Add the fragments of a row.
    fn add_row(&mut self, row: &Row) {
        let mut row = row.clone();
        separate_row(&mut row);
        self.lines.extend(row);
    }

    /// Add rows that line up in columns, such as a table or a form, each row as its own
    /// paragraph. The cells of a table are separated by tabs, as spreadsheets expect.
    fn add_rows(&mut self, rows: &[Row]) {
        let columns = table_columns(rows);
        for (index, row) in rows.iter().enumerate() {
            if index > 0 {
                self.end_last(LineEnd::Paragraph);
            }
            self.add_row(row);
            if let Some(columns) = &columns {
                let start = self.lines.len() - row.len();
                separate_cells(&mut self.lines[start..], &columns[index]);
            }
        }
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
    if is_tilted(first) || is_tilted(line) {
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

/// Whether a fragment is set at an angle, rather than level text whose box the engine tilted
/// slightly: its ends lie more than `TILT` times its height apart vertically.
fn is_tilted(line: &OcrLine) -> bool {
    line.width * line.angle.to_radians().sin().abs() > TILT * line.height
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
        previous.end = if narrow && cjk {
            LineEnd::Join
        } else {
            LineEnd::Space
        };
    }
}

/// Put tabs between the fragments of a row that lie in different columns of a table, one for
/// each column further, and before the first one if the cells to its left are empty.
fn separate_cells(row: &mut [OcrLine], columns: &[usize]) {
    let mut previous = 0;
    for (index, column) in columns.iter().copied().enumerate() {
        row[index].tabs = column.saturating_sub(previous);
        if index > 0 && column > previous {
            row[index - 1].end = LineEnd::Cell;
        }
        previous = column;
    }
}

/// The table column of every fragment in each row, or `None` if fewer than two rows have cells
/// in several columns.
///
/// Columns are told apart by the rows that have several cells, so a title reaching over some of
/// them does not hide the gaps below it. Neighboring columns that never appear in one row are the
/// same column aligned differently, such as a heading on the left and its numbers on the right.
fn table_columns(rows: &[Row]) -> Option<Vec<Vec<usize>>> {
    let several = rows.iter().filter(|row| !gutters(*row).is_empty());
    let gaps = gaps(several.flatten(), CELL_GAP);
    // a title belongs to the column it starts in, whatever it reaches over
    let mut columns: Vec<Vec<usize>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|line| {
                    let passed = |(start, end): &&(f64, f64)| (start + end) / 2.0 <= line.x;
                    gaps.iter().filter(passed).count()
                })
                .collect()
        })
        .collect();
    let mut column = 0;
    for _ in 0..gaps.len() {
        let next = column + 1;
        if columns
            .iter()
            .any(|row| row.contains(&column) && row.contains(&next))
        {
            column = next;
            continue;
        }
        for cell in columns.iter_mut().flatten() {
            if *cell > column {
                *cell -= 1;
            }
        }
    }
    let has_cells = |row: &Vec<usize>| row.first() != row.last();
    let first = columns.iter().position(has_cells)?;
    if !columns[first + 1..].iter().any(has_cells) {
        return None;
    }
    // titles above the table start their line, even centered ones
    for row in &mut columns[..first] {
        row.fill(0);
    }
    Some(columns)
}

/// Split rows into runs that share their columns.
///
/// A run with columns goes on while a gap between columns crosses all of its rows. A run without
/// columns goes on until a row brings columns of its own; a heading above columns joins them.
/// Tilted rows stand alone.
fn sections(rows: Vec<Row>) -> Vec<Vec<Row>> {
    let tilted = |row: &Row| row.iter().any(is_tilted);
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
    gaps(lines, GUTTER)
}

/// Gaps like [`gutters`] that are at least `width` times the median height of the fragments wide.
fn gaps<'a>(lines: impl IntoIterator<Item = &'a OcrLine>, width: f64) -> Vec<(f64, f64)> {
    let lines: Vec<&OcrLine> = lines.into_iter().collect();
    let min = width * median(lines.iter().map(|line| line.height));
    let mut spans: Vec<(f64, f64)> = lines
        .iter()
        .map(|line| (line.x, line.x + line.width))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut gaps = Vec::new();
    let mut reach: Option<f64> = None;
    for (start, end) in spans {
        if let Some(reach) = reach.filter(|reach| start - reach >= min) {
            gaps.push((reach, start));
        }
        reach = Some(reach.map_or(end, |reach| reach.max(end)));
    }
    gaps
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

/// Left and right edges of a block of rows, and the median height of its lines.
///
/// Line heights are compared through the median because engines draw boxes of the same text
/// size up to half again as tall as each other; the height of a heading is no reliable sign.
#[derive(Debug, Clone, Copy)]
struct Bounds {
    left: f64,
    right: f64,
    line_height: f64,
}

fn bounds(rows: &[Row]) -> Bounds {
    Bounds {
        left: rows.iter().map(left).fold(f64::INFINITY, f64::min),
        right: rows.iter().map(right).fold(f64::NEG_INFINITY, f64::max),
        line_height: median(rows.iter().map(height)),
    }
}

/// Whether `next` starts a paragraph after `previous`: the space between them is wider than
/// `usual_gap`, `next` is a list item or indented, or `previous` ended early, leaving room for
/// the first word of `next`.
fn starts_paragraph(
    previous: &Row,
    next: &Row,
    before: Bounds,
    after: Bounds,
    usual_gap: Option<f64>,
) -> bool {
    let Some(first) = next.first() else {
        return true;
    };
    let line_height = before.line_height.min(after.line_height);
    if let Some(usual_gap) = usual_gap {
        if top(next) - bottom(previous) - usual_gap > PARAGRAPH_GAP * line_height {
            return true;
        }
    }
    if starts_item(&first.text) {
        return true;
    }
    let indented = |row: &Row, block: Bounds| left(row) - block.left > INDENT * line_height;
    if indented(next, after) && !indented(previous, before) {
        return true;
    }
    before.right - right(previous) > first_word_width(first) + SPACE * line_height
}

/// Whether a row ends with the punctuation that ends a sentence.
fn ends_sentence(row: &Row) -> bool {
    row.last()
        .and_then(|line| {
            line.text
                .trim_end_matches(['"', '\'', '”', '’', ')', '）', '」', '』'])
                .chars()
                .last()
        })
        .is_some_and(|c| matches!(c, '.' | '!' | '?' | '。' | '！' | '？' | '…'))
}

/// Width the first word of a line takes, generously estimated from its average character
/// width; a CJK character is a word of its own.
fn first_word_width(line: &OcrLine) -> f64 {
    let spaces = line.text.chars().filter(|c| c.is_whitespace()).count();
    let others = line.text.chars().count() - spaces;
    let units = others as f64 + spaces as f64 * SPACE_WIDTH;
    if units == 0.0 {
        return 0.0;
    }
    let word = if line.text.chars().next().is_some_and(is_cjk) {
        1
    } else {
        line.text
            .split_whitespace()
            .next()
            .map_or(1, |word| word.chars().count())
    };
    line.width / units * word as f64 * WORD_MARGIN
}

/// Whether text starts with a list marker: a bullet, or a number or letter such as `1.`, `b)`,
/// `(3)`, `一、` or `（四）` followed by a space or CJK text.
fn starts_item(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    let Some(first) = chars.next() else {
        return false;
    };
    if matches!(
        first,
        '•' | '·'
            | '◦'
            | '▪'
            | '‣'
            | '●'
            | '○'
            | '■'
            | '□'
            | '◆'
            | '◇'
            | '★'
            | '☆'
            | '✓'
            | '✔'
            | '☐'
            | '☑'
            | '①'..='⑳'
            | '❶'..='❿'
    ) {
        return true;
    }
    let spaced = |c: Option<&char>| c.is_none_or(|c| c.is_whitespace() || is_cjk(*c));
    if matches!(first, '-' | '*' | '+' | '–' | '—') {
        return chars.peek().is_some_and(|c| c.is_whitespace());
    }
    let opened = matches!(first, '(' | '（');
    let mut label = if opened { chars.next() } else { Some(first) };
    let numeral = |c: char| "一二三四五六七八九十".contains(c);
    match label {
        Some(c) if c.is_ascii_digit() => {
            while chars.peek().is_some_and(char::is_ascii_digit) {
                chars.next();
            }
        }
        Some(c) if numeral(c) => {
            while chars.peek().is_some_and(|c| numeral(*c)) {
                chars.next();
            }
        }
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    label = chars.next();
    match label {
        Some(')' | '）') => spaced(chars.peek()),
        Some('.' | '．') if !opened => spaced(chars.peek()),
        Some('、') if !opened => true,
        _ => false,
    }
}

fn left(row: &Row) -> f64 {
    row.iter().map(|line| line.x).fold(f64::INFINITY, f64::min)
}

fn right(row: &Row) -> f64 {
    row.iter()
        .map(|line| line.x + line.width)
        .fold(f64::NEG_INFINITY, f64::max)
}

fn top(row: &Row) -> f64 {
    row.iter().map(|line| line.y).fold(f64::INFINITY, f64::min)
}

fn bottom(row: &Row) -> f64 {
    row.iter()
        .map(|line| line.y + line.height)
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

    /// Lines of a justified column at `x`, each `height` tall and `step` below the one before;
    /// `None` leaves a blank line. Characters are half as wide as the line is tall, CJK ones as
    /// wide, and lines too long for the column fill it.
    fn column(x: f64, y: f64, height: f64, step: f64, lines: &[Option<&str>]) -> Vec<OcrLine> {
        lines
            .iter()
            .enumerate()
            .filter_map(|(index, text)| {
                let text = (*text)?;
                let width: f64 = text
                    .chars()
                    .map(|c| if is_cjk(c) { height } else { height / 2.0 })
                    .sum();
                let width = width.min(COLUMN_WIDTH);
                Some(fragment(text, x, y + index as f64 * step, width, height))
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

    fn merged(lines: Vec<OcrLine>) -> String {
        let mut result = OcrResult::arrange(lines);
        result.merge_paragraphs();
        result.text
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
            "名称\t大小\t修改日期\nreport.pdf\t2.4 MB\t2026-11-30\nnotes.txt\t12 KB"
        );
        // table rows keep their line breaks when paragraphs are merged
        let mut merged = result.clone();
        merged.merge_paragraphs();
        assert_eq!(merged.text, result.text);
    }

    #[test]
    fn labels_and_their_values_are_read_row_by_row() {
        let mut lines = column(
            20.0,
            0.0,
            20.0,
            32.0,
            &[Some("Name"), Some("Email"), Some("Language")],
        );
        lines.extend(column(
            200.0,
            0.0,
            20.0,
            32.0,
            &[Some("Jane Doe"), Some("jane@example.com"), Some("English")],
        ));
        let result = OcrResult::arrange(lines);
        assert_eq!(
            result.text,
            "Name\tJane Doe\nEmail\tjane@example.com\nLanguage\tEnglish"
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
                Some("Screenshot OCR now finds columns"),
                Some("of text and reads each of them from"),
                Some("top to bottom."),
            ],
        ));
        lines.extend(column(
            480.0,
            50.0,
            20.0,
            30.0,
            &[
                Some("Tables are still read row by row,"),
                Some("so every row of cells stays on one"),
                Some("line."),
            ],
        ));
        let result = OcrResult::arrange(lines.clone());
        assert_eq!(
            result.text,
            "Release notes\nScreenshot OCR now finds columns\nof text and reads each of them from\n\
             top to bottom.\nTables are still read row by row,\nso every row of cells stays on one\nline."
        );
        assert_eq!(
            merged(lines),
            "Release notes\nScreenshot OCR now finds columns of text and reads each of them from top \
             to bottom.\nTables are still read row by row, so every row of cells stays on one line."
        );
    }

    #[test]
    fn a_paragraph_goes_on_at_the_top_of_the_next_column() {
        let mut lines = column(
            0.0,
            0.0,
            20.0,
            30.0,
            &[
                Some("The left column ends in the middle"),
                Some("of a sentence that the right column"),
                Some("carries on with and then finishes"),
            ],
        );
        lines.extend(column(
            450.0,
            0.0,
            20.0,
            30.0,
            &[
                Some("with a few more words to read in"),
                Some("both columns."),
                Some("A new paragraph starts here."),
            ],
        ));
        assert_eq!(
            merged(lines),
            "The left column ends in the middle of a sentence that the right column carries on with \
             and then finishes with a few more words to read in both columns.\nA new paragraph \
             starts here."
        );
    }

    #[test]
    fn merged_paragraphs_end_where_lines_stop_short_or_space_grows() {
        let lines = column(
            0.0,
            0.0,
            20.0,
            30.0,
            &[
                Some("Text recognized in a screenshot is"),
                Some("written with a line break after each"),
                Some("line."),
                Some("Merging joins the lines of every"),
                Some("paragraph, which suits translation."),
                None,
                Some("A wider space between two lines"),
                Some("also starts a new paragraph"),
                Some("even when the line above is full."),
            ],
        );
        let result = OcrResult::arrange(lines.clone());
        assert_eq!(result.text.lines().count(), 8);
        assert_eq!(
            merged(lines),
            "Text recognized in a screenshot is written with a line break after each line.\n\
             Merging joins the lines of every paragraph, which suits translation.\n\
             A wider space between two lines also starts a new paragraph even when the line above \
             is full."
        );
    }

    #[test]
    fn list_items_indents_and_headings_start_paragraphs() {
        let mut lines = vec![fragment("Shortcuts", 0.0, 0.0, 126.0, 28.0)];
        lines.extend(column(
            0.0,
            40.0,
            20.0,
            30.0,
            &[
                Some("• Press the screenshot shortcut and"),
                Some("drag over the text to recognize."),
                Some("2. Choose an action from the toolbar"),
                Some("that appears below the screenshot."),
            ],
        ));
        lines.extend(column(
            40.0,
            160.0,
            20.0,
            30.0,
            &[Some("An indented first line opens a new")],
        ));
        lines.extend(column(
            0.0,
            190.0,
            20.0,
            30.0,
            &[Some("paragraph of the text that follows it.")],
        ));
        assert_eq!(
            merged(lines),
            "Shortcuts\n• Press the screenshot shortcut and drag over the text to recognize.\n\
             2. Choose an action from the toolbar that appears below the screenshot.\n\
             An indented first line opens a new paragraph of the text that follows it."
        );
    }

    #[test]
    fn merged_lines_join_cjk_directly_and_mend_broken_words() {
        let cjk = column(
            0.0,
            0.0,
            20.0,
            30.0,
            &[
                Some("截图识字会把同一段落的多行"),
                Some("文字合并为一行，便于翻译。"),
            ],
        );
        assert_eq!(
            merged(cjk),
            "截图识字会把同一段落的多行文字合并为一行，便于翻译。"
        );
        let latin = column(
            0.0,
            0.0,
            20.0,
            30.0,
            &[
                Some("Words broken at the end of a li-"),
                Some("ne are mended, while a hyphen in self-"),
                Some("Contained words stays as it was here."),
            ],
        );
        assert_eq!(
            merged(latin),
            "Words broken at the end of a line are mended, while a hyphen in self-Contained words \
             stays as it was here."
        );
    }

    #[test]
    fn list_markers_are_recognized() {
        for item in [
            "• item",
            "- item",
            "* item",
            "1. item",
            "12) item",
            "(3) item",
            "a. item",
            "b) item",
            "一、项目",
            "（四）项目",
            "（4）项目",
            "① 项目",
            "☑ done",
        ] {
            assert!(starts_item(item), "{item}");
        }
        for text in [
            "-5 degrees",
            "1.5 GB",
            "e.g. this",
            "U.S. dollars",
            "(see below)",
            "2026-11-30",
            "A great day",
            "十分重要",
            "一个例子",
            "",
        ] {
            assert!(!starts_item(text), "{text}");
        }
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
    fn cells_whose_boxes_tilt_slightly_stay_in_their_rows() {
        // boxes Apple Vision gave a small table; two short words came back tilted by about a degree
        let tilted = |mut line: OcrLine, angle: f64| {
            line.angle = angle;
            line
        };
        let result = OcrResult::arrange(vec![
            fragment("名称", 48.0, 52.0, 54.0, 32.0),
            fragment("大小", 362.0, 52.0, 54.0, 32.0),
            fragment("修改日期", 604.0, 52.0, 104.0, 32.0),
            fragment("report.pdf", 46.0, 134.0, 120.0, 32.0),
            fragment("2026-11-30", 604.0, 132.0, 146.0, 34.0),
            tilted(fragment("2.4 MB", 360.0, 134.0, 88.0, 32.0), -1.2),
            tilted(fragment("notes.txt", 50.0, 216.0, 102.0, 26.0), 1.09),
            fragment("12 KB", 358.0, 214.0, 74.0, 32.0),
            fragment("2026-12-02", 604.0, 214.0, 150.0, 32.0),
        ]);
        assert_eq!(
            result.text,
            "名称\t大小\t修改日期\nreport.pdf\t2.4 MB\t2026-11-30\nnotes.txt\t12 KB\t2026-12-02"
        );
    }

    /// Rows of cells 30 below each other, each given by its text and left edge, 20 tall and with
    /// characters half as wide.
    fn cells(rows: &[&[(&str, f64)]]) -> Vec<OcrLine> {
        rows.iter()
            .enumerate()
            .flat_map(|(index, row)| {
                row.iter().map(move |(text, x)| {
                    let width = text.chars().count() as f64 * 10.0;
                    fragment(text, *x, index as f64 * 30.0, width, 20.0)
                })
            })
            .collect()
    }

    #[test]
    fn empty_cells_keep_the_others_in_their_columns() {
        let result = OcrResult::arrange(cells(&[
            &[("Mon", 200.0), ("Tue", 400.0), ("Wed", 600.0)],
            &[("Morning", 0.0), ("Math", 200.0), ("Art", 600.0)],
            &[("Noon", 0.0), ("PE", 400.0)],
            &[("Music", 600.0)],
            &[("Night", 0.0), ("Chess", 200.0), ("Yoga", 400.0)],
        ]));
        assert_eq!(
            result.text,
            "\tMon\tTue\tWed\nMorning\tMath\t\tArt\nNoon\t\tPE\n\t\t\tMusic\nNight\tChess\tYoga"
        );
        // the lines carry every tab but those before the first of them
        let joined: String = result
            .lines
            .iter()
            .flat_map(|line| [line.text.as_str(), line.separator.as_str()])
            .collect();
        assert_eq!(joined, result.text[1..]);
    }

    #[test]
    fn titles_and_differently_aligned_headings_do_not_shift_columns() {
        // the centered title reaches over the first two gaps between columns, and the numbers are
        // aligned to the right of a column whose heading is on its left, close to the next column
        let result = OcrResult::arrange(cells(&[
            &[("Sales in the third quarter", 100.0)],
            &[("Region", 0.0), ("Units", 200.0), ("Price", 365.0)],
            &[("North", 0.0), ("12", 330.0), ("8", 365.0)],
            &[("South", 0.0), ("7", 340.0), ("95", 365.0)],
        ]));
        assert_eq!(
            result.text,
            "Sales in the third quarter\nRegion\tUnits\tPrice\nNorth\t12\t8\nSouth\t7\t95"
        );
    }

    #[test]
    fn only_rows_sharing_their_columns_make_a_table() {
        // a single row with a wide gap, such as a menu or a status bar
        let menu = OcrResult::arrange(cells(&[
            &[("File", 0.0), ("Edit", 100.0), ("View", 200.0)],
            &[("Untitled", 0.0)],
        ]));
        assert_eq!(menu.text, "File Edit View\nUntitled");

        // messages on either side of a chat never share a row
        let chat = OcrResult::arrange(cells(&[
            &[("Are you there?", 0.0)],
            &[("Yes", 500.0)],
            &[("Great", 0.0)],
            &[("What is it?", 420.0)],
        ]));
        assert_eq!(chat.text, "Are you there?\nYes\nGreat\nWhat is it?");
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
