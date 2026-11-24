//! Terminal rendering for a completed review reply.

use crate::browser::safe_text;
use pulldown_cmark::{Alignment, Event, LinkType, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span, StyledGrapheme},
};
use unicode_width::UnicodeWidthStr;

const HEADING: Style = Style::new().add_modifier(Modifier::BOLD);
const CODE: Style = Style::new().fg(Color::Yellow);
const LINK: Style = Style::new()
    .fg(Color::Cyan)
    .add_modifier(Modifier::UNDERLINED);
const BORDER: Style = Style::new().fg(Color::Gray);

pub(super) struct Markdown(Vec<Block>);

enum Block {
    Line(Line<'static>),
    Table(Table, Vec<Span<'static>>),
}

impl Markdown {
    pub(super) fn parse(source: &str) -> Self {
        let mut document = Document::default();
        let mut events = Parser::new_ext(
            source,
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
        );
        while let Some(event) = events.next() {
            if let Event::Start(Tag::Table(alignments)) = event {
                document.finish_line();
                document.insert_gap();
                let table = Table::parse(alignments, &mut events);
                document.blocks.push(Block::Table(table, document.prefix()));
                document.gap = true;
            } else {
                document.event(event);
            }
        }
        document.finish_line();
        Self(document.blocks)
    }

    pub(super) fn append_lines(&self, lines: &mut Vec<Line<'static>>, width: u16) {
        for block in &self.0 {
            match block {
                Block::Line(line) => lines.push(line.clone()),
                Block::Table(table, prefix) => {
                    let prefix_width = prefix.iter().map(Span::width).sum::<usize>();
                    let table_width = usize::from(width).saturating_sub(prefix_width);
                    lines.extend(table.lines(table_width).into_iter().map(|mut line| {
                        line.spans.splice(..0, prefix.iter().cloned());
                        line
                    }));
                }
            }
        }
    }
}

#[derive(Default)]
struct Document {
    blocks: Vec<Block>,
    line: Vec<Span<'static>>,
    gap: bool,
    inline: Inline,
    quotes: usize,
    lists: Vec<Option<u64>>,
    indents: Vec<usize>,
    code_block: bool,
}

impl Document {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                self.finish_line();
                self.inline.push(HEADING);
            }
            Event::End(TagEnd::Heading(_)) => {
                self.inline.pop();
                self.end_block();
            }
            Event::End(TagEnd::Paragraph) => {
                self.finish_line();
                self.gap = self.indents.is_empty();
            }
            Event::Start(Tag::BlockQuote(_)) => {
                self.finish_line();
                self.quotes += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                self.quotes -= 1;
                self.end_block();
            }
            Event::Start(Tag::List(start)) => {
                self.finish_line();
                self.lists.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                self.lists.pop();
                self.gap = self.lists.is_empty();
            }
            Event::Start(Tag::Item) => {
                self.finish_line();
                let marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}. ");
                        *number += 1;
                        marker
                    }
                    _ => "• ".into(),
                };
                self.begin_line();
                self.indents.push(marker.width());
                self.line.push(Span::raw(marker));
            }
            Event::End(TagEnd::Item) => {
                self.finish_line();
                self.indents.pop();
            }
            Event::Start(Tag::CodeBlock(_)) => {
                self.finish_line();
                self.code_block = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                self.code_block = false;
                self.end_block();
            }
            Event::Text(text) if self.code_block => {
                for line in text.split_inclusive('\n') {
                    self.begin_line();
                    self.line.push(Span::styled(
                        safe_text(&line.trim_end_matches('\n').replace('\t', "    ")),
                        CODE,
                    ));
                    if line.ends_with('\n') {
                        self.finish_line();
                    }
                }
            }
            Event::Html(text) => {
                for line in text.lines() {
                    self.begin_line();
                    self.line.push(Span::raw(safe_text(line)));
                    self.finish_line();
                }
                self.gap = true;
            }
            Event::SoftBreak | Event::HardBreak => {
                self.begin_line();
                if self.line.is_empty() {
                    self.line.push(Span::raw(""));
                }
                self.finish_line();
            }
            Event::Rule => {
                self.begin_line();
                self.line.push(Span::styled("────", BORDER));
                self.end_block();
            }
            event => {
                if let Some(span) = self.inline.event(event) {
                    self.begin_line();
                    self.line.push(span);
                }
            }
        }
    }

    fn prefix(&self) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        if self.quotes > 0 {
            spans.push(Span::styled("│ ".repeat(self.quotes), BORDER));
        }
        if !self.indents.is_empty() {
            spans.push(Span::raw(" ".repeat(self.indents.iter().sum())));
        }
        spans
    }

    fn insert_gap(&mut self) {
        if std::mem::take(&mut self.gap) && !self.blocks.is_empty() {
            self.blocks.push(Block::Line(Line::default()));
        }
    }

    fn begin_line(&mut self) {
        if self.line.is_empty() {
            self.insert_gap();
            self.line = self.prefix();
        }
    }

    fn finish_line(&mut self) {
        if !self.line.is_empty() {
            self.blocks
                .push(Block::Line(Line::from(std::mem::take(&mut self.line))));
        }
    }

    fn end_block(&mut self) {
        self.finish_line();
        self.gap = true;
    }
}

#[derive(Default)]
struct Inline {
    styles: Vec<Style>,
    destinations: Vec<Option<String>>,
}

impl Inline {
    fn push(&mut self, style: Style) {
        self.styles.push(self.style().patch(style));
    }

    fn pop(&mut self) {
        self.styles.pop();
    }

    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn event(&mut self, event: Event<'_>) -> Option<Span<'static>> {
        match event {
            Event::Start(Tag::Emphasis) => self.push(Style::new().add_modifier(Modifier::ITALIC)),
            Event::Start(Tag::Strong) => self.push(HEADING),
            Event::Start(Tag::Strikethrough) => {
                self.push(Style::new().add_modifier(Modifier::CROSSED_OUT));
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            }) => {
                self.push(LINK);
                let shown_as_label = matches!(link_type, LinkType::Autolink | LinkType::Email);
                self.destinations
                    .push((!shown_as_label && !dest_url.is_empty()).then(|| safe_text(&dest_url)));
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                self.push(LINK);
                self.destinations
                    .push((!dest_url.is_empty()).then(|| safe_text(&dest_url)));
            }
            Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => self.pop(),
            Event::End(TagEnd::Link | TagEnd::Image) => {
                self.pop();
                return self.destinations.pop().flatten().map(|destination| {
                    Span::styled(format!(" ({destination})"), self.style().patch(BORDER))
                });
            }
            Event::Text(text) | Event::InlineHtml(text) => {
                return Some(Span::styled(safe_text(&text), self.style()));
            }
            Event::Code(code) => {
                return Some(Span::styled(safe_text(&code), self.style().patch(CODE)));
            }
            Event::TaskListMarker(checked) => {
                return Some(Span::styled(
                    if checked { "[x] " } else { "[ ] " },
                    self.style(),
                ));
            }
            Event::SoftBreak | Event::HardBreak => return Some(Span::styled(" ", self.style())),
            _ => {}
        }
        None
    }
}

struct Table {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<Line<'static>>>,
}

impl Table {
    fn parse(alignments: Vec<Alignment>, events: &mut Parser<'_>) -> Self {
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut cell = Vec::new();
        let mut inline = Inline::default();
        inline.push(HEADING);
        for event in events {
            match event {
                Event::End(TagEnd::Table) => break,
                Event::End(TagEnd::TableHead) => {
                    rows.push(std::mem::take(&mut row));
                    inline.pop();
                }
                Event::End(TagEnd::TableRow) => rows.push(std::mem::take(&mut row)),
                Event::End(TagEnd::TableCell) => {
                    row.push(Line::from(std::mem::take(&mut cell)));
                }
                event => cell.extend(inline.event(event)),
            }
        }
        Self { alignments, rows }
    }

    fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let Some((header, records)) = self.rows.split_first() else {
            return Vec::new();
        };
        let columns = self.alignments.len();
        let separators = columns.saturating_sub(1) * 3;
        let mut widths: Vec<_> = (0..columns)
            .map(|column| {
                self.rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(Line::width)
                    .max()
                    .unwrap_or(0)
                    .max(2)
            })
            .collect();

        let minimums: Vec<_> = widths.iter().map(|&width| width.min(8)).collect();
        let available = width.saturating_sub(separators);
        if minimums.iter().sum::<usize>() > available {
            return stacked_rows(header, records);
        }
        let mut total = widths.iter().sum::<usize>();
        while total > available {
            let (column, _) = widths
                .iter()
                .enumerate()
                .filter(|&(column, width)| *width > minimums[column])
                .max_by_key(|&(_, width)| width)
                .expect("the minimum widths fit");
            widths[column] -= 1;
            total -= 1;
        }

        let mut lines = self.column_rows(header, &widths);
        let rule = widths
            .iter()
            .map(|&width| "─".repeat(width))
            .collect::<Vec<_>>()
            .join("─┼─");
        lines.push(Line::from(Span::styled(rule, BORDER)));
        for row in records {
            lines.extend(self.column_rows(row, &widths));
        }
        lines
    }

    fn column_rows(&self, row: &[Line<'static>], widths: &[usize]) -> Vec<Line<'static>> {
        let columns: Vec<_> = widths
            .iter()
            .enumerate()
            .map(|(index, &width)| {
                row.get(index)
                    .map_or_else(Vec::new, |cell| wrap_cell(cell, width))
            })
            .collect();
        let height = columns.iter().map(Vec::len).max().unwrap_or(0).max(1);
        (0..height)
            .map(|row_index| {
                let mut line = Vec::new();
                for (index, cells) in columns.iter().enumerate() {
                    let cell = cells.get(row_index).cloned().unwrap_or_default();
                    let padding = widths[index].saturating_sub(cell.width());
                    let left = match self.alignments[index] {
                        Alignment::Right => padding,
                        Alignment::Center => padding / 2,
                        _ => 0,
                    };
                    if index > 0 {
                        line.push(Span::styled(" │ ", BORDER));
                    }
                    if left > 0 {
                        line.push(Span::raw(" ".repeat(left)));
                    }
                    line.extend(cell.spans);
                    if index + 1 < columns.len() && padding > left {
                        line.push(Span::raw(" ".repeat(padding - left)));
                    }
                }
                Line::from(line)
            })
            .collect()
    }
}

fn stacked_rows(header: &[Line<'static>], rows: &[Vec<Line<'static>>]) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return header.to_vec();
    }
    let mut lines = Vec::new();
    for row in rows {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        for (index, label) in header.iter().enumerate() {
            let mut spans = label.spans.clone();
            if label.width() == 0 {
                spans.push(Span::styled(format!("Column {}", index + 1), HEADING));
            }
            spans.push(Span::raw(": "));
            if let Some(cell) = row.get(index) {
                spans.extend(cell.spans.iter().cloned());
            }
            lines.push(Line::from(spans));
        }
    }
    lines
}

fn wrap_cell(cell: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    if cell.width() <= width {
        return vec![cell.clone()];
    }
    let graphemes: Vec<_> = cell.styled_graphemes(Style::default()).collect();
    let mut lines = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut column = 0;
    let mut spaces = None;
    for run in graphemes.chunk_by(|left, right| is_break(left) == is_break(right)) {
        let run_width = run
            .iter()
            .map(|grapheme| grapheme.symbol.width())
            .sum::<usize>();
        if is_break(&run[0]) {
            spaces = Some((run, run_width));
            continue;
        }
        if column > 0 && column + spaces.map_or(0, |(_, width)| width) + run_width > width {
            lines.push(Line::from(std::mem::take(&mut spans)));
            column = 0;
            spaces = None;
        }
        let separator = spaces.take().map_or(&[][..], |(run, _)| run);
        for grapheme in separator.iter().chain(run) {
            let size = grapheme.symbol.width();
            if column > 0 && column + size > width {
                lines.push(Line::from(std::mem::take(&mut spans)));
                column = 0;
            }
            if let Some(span) = spans.last_mut().filter(|span| span.style == grapheme.style) {
                span.content.to_mut().push_str(grapheme.symbol);
            } else {
                spans.push(Span::styled(grapheme.symbol.to_owned(), grapheme.style));
            }
            column += size;
        }
    }
    lines.push(Line::from(spans));
    lines
}

fn is_break(grapheme: &StyledGrapheme<'_>) -> bool {
    grapheme.symbol == "\u{200b}"
        || grapheme.symbol != "\u{00a0}" && grapheme.symbol.chars().all(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(source: &str, width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        Markdown::parse(source).append_lines(&mut lines, width);
        lines
    }

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn review_renders_nested_blocks_links_and_incomplete_code() {
        let lines = lines(
            "> 3. **Important**\n>    - [x] *done*\n\n[details](/repo/src/lib.rs:16)\n\n```sh\n  echo \u{1b}\u{202e}…",
            64,
        );
        let plain = text(&lines);
        assert!(
            plain.contains("│ 3. Important\n│    • [x] done"),
            "{plain:?}"
        );
        assert!(plain.contains("details (/repo/src/lib.rs:16)"));
        assert!(plain.ends_with(r"  echo \u{1b}\u{202e}…"), "{plain:?}");
        for (content, modifier) in [
            ("Important", Modifier::BOLD),
            ("done", Modifier::ITALIC),
            ("details", Modifier::UNDERLINED),
        ] {
            assert!(lines.iter().flat_map(|line| &line.spans).any(|span| {
                span.content == content && span.style.add_modifier.contains(modifier)
            }));
        }
        assert_eq!(lines.last().unwrap().spans[0].style, CODE);
    }

    #[test]
    fn table_wraps_styled_cells_by_terminal_width_and_stacks_when_narrow() {
        let source =
            "| Location | Result |\n| --- | ---: |\n| **界面** with a longer label | `OK` |";
        let wide = lines(source, 27);
        let plain = text(&wide);
        assert!(plain.contains("Location"));
        assert!(plain.contains("│     OK"), "{plain:?}");
        assert!(wide.len() > 3);
        assert!(wide.iter().all(|line| line.width() <= 27));
        assert!(wide[2].spans.iter().any(|span| {
            span.content.starts_with("界面") && span.style.add_modifier.contains(Modifier::BOLD)
        }));
        assert_eq!(
            text(&lines(source, 14)),
            "Location: 界面 with a longer label\nResult: OK"
        );
    }
}
