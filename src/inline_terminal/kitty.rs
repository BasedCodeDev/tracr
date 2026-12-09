//! The direct PNG commands used by Codex's Kitty previews.
use crossterm::{cursor, queue};
use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

const CHUNK: usize = 4096;
const MAX_SEQUENCE: usize = CHUNK + 256;
const MAX_IMAGE: usize = 2 * 1024 * 1024;
const MAX_TOTAL: usize = 8 * 1024 * 1024;
const MAX_IMAGES: usize = 32;

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Image {
    id: u32,
    generation: u64,
    data: String,
    placement: Option<Placement>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Placement {
    row: u64,
    col: u16,
    cols: u16,
    rows: u16,
}

impl Placement {
    fn at(screen: &vt100::Screen, cols: u16, rows: u16) -> Option<Self> {
        let (row, col) = screen.cursor_position();
        let (height, width) = screen.size();
        if cols == 0 || rows == 0 || col >= width || row >= height {
            return None;
        }
        Some(Self {
            row: screen.history_end() - u64::from(height) + u64::from(row),
            col,
            cols,
            rows,
        })
    }

    fn visible(self, pane: Rect, top: u64) -> Option<Rect> {
        let y = u16::try_from(self.row.checked_sub(top)?).ok()?;
        if self.col.checked_add(self.cols)? > pane.width || y.checked_add(self.rows)? > pane.height
        {
            return None;
        }
        Some(Rect::new(
            pane.x + self.col,
            pane.y + y,
            self.cols,
            self.rows,
        ))
    }
}

#[derive(Default)]
enum Sequence {
    #[default]
    Ground,
    Escape,
    Apc,
    Graphics,
    EndGraphics,
    Discard,
}

#[derive(Default)]
pub(super) struct Graphics {
    sequence: Sequence,
    command: Vec<u8>,
    pending: Option<Image>,
    images: Vec<Image>,
    alternate: bool,
    pub(super) revision: u64,
}

impl Graphics {
    pub(super) fn advance(&mut self, byte: u8, screen: &vt100::Screen) {
        if self.alternate != screen.alternate_screen() {
            self.alternate = screen.alternate_screen();
            self.clear();
        }
        self.sequence = match self.sequence {
            Sequence::Escape if byte == b'_' => Sequence::Apc,
            Sequence::Apc if byte == b'G' => {
                self.command.clear();
                Sequence::Graphics
            }
            Sequence::Graphics if byte == 0x1b => Sequence::EndGraphics,
            Sequence::Graphics if (0x20..=0x7e).contains(&byte) => {
                if self.command.len() < MAX_SEQUENCE {
                    self.command.push(byte);
                    Sequence::Graphics
                } else {
                    self.pending = None;
                    Sequence::Discard
                }
            }
            Sequence::EndGraphics if byte == b'\\' => {
                let command = std::mem::take(&mut self.command);
                self.apply_command(&command, screen);
                self.command = command;
                Sequence::Ground
            }
            Sequence::Graphics | Sequence::EndGraphics => {
                self.pending = None;
                Sequence::Ground
            }
            _ if byte == 0x1b => Sequence::Escape,
            Sequence::Apc | Sequence::Discard => Sequence::Discard,
            _ => Sequence::Ground,
        };
    }

    fn apply_command(&mut self, command: &[u8], screen: &vt100::Screen) {
        let pending = self.pending.take();
        let Some((fields, data)) = std::str::from_utf8(command)
            .ok()
            .and_then(|command| command.split_once(';'))
        else {
            return;
        };
        let Some(fields) = Fields::parse(fields) else {
            return;
        };
        match fields.action {
            Some("T")
                if fields.keep_cursor
                    && fields.medium.unwrap_or("d") == "d"
                    && fields.format == 100 =>
            {
                let Some(placement) = Placement::at(screen, fields.cols, fields.rows) else {
                    return;
                };
                if fields.id != 0 {
                    self.receive(
                        Image {
                            id: fields.id,
                            generation: 0,
                            data: String::new(),
                            placement: Some(placement),
                        },
                        data,
                        fields.more,
                    );
                }
            }
            None if fields.continuation => {
                if let Some(image) = pending {
                    self.receive(image, data, fields.more);
                }
            }
            Some("p") if fields.keep_cursor && data.is_empty() => {
                let Some(placement) = Placement::at(screen, fields.cols, fields.rows) else {
                    return;
                };
                if let Some(image) = self.images.iter_mut().find(|image| image.id == fields.id) {
                    image.placement = Some(placement);
                    self.revision += 1;
                }
            }
            Some("d") if data.is_empty() => match fields.delete {
                Some("i") => {
                    if let Some(image) = self.images.iter_mut().find(|image| image.id == fields.id)
                        && image.placement.take().is_some()
                    {
                        self.revision += 1;
                    }
                }
                Some("I") => {
                    let old = self.images.len();
                    self.images.retain(|image| image.id != fields.id);
                    if old != self.images.len() {
                        self.revision += 1;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn receive(&mut self, mut image: Image, chunk: &str, more: bool) {
        if chunk.len() > CHUNK || image.data.len() + chunk.len() > MAX_IMAGE {
            return;
        }
        image.data.push_str(chunk);
        if more {
            self.pending = Some(image);
            return;
        }
        if !valid_png(&image.data) {
            return;
        }
        self.images.retain(|previous| previous.id != image.id);
        let mut bytes = image.data.len()
            + self
                .images
                .iter()
                .map(|image| image.data.len())
                .sum::<usize>();
        while self.images.len() >= MAX_IMAGES || bytes > MAX_TOTAL {
            bytes -= self.images.remove(0).data.len();
        }
        self.revision += 1;
        image.generation = self.revision;
        self.images.push(image);
    }

    pub(super) fn clear(&mut self) {
        self.pending = None;
        if !self.images.is_empty() {
            self.images.clear();
            self.revision += 1;
        }
    }

    pub(super) fn clear_placements(&mut self) {
        let mut changed = false;
        for image in &mut self.images {
            changed |= image.placement.take().is_some();
        }
        if changed {
            self.revision += 1;
        }
    }

    pub(super) fn snapshot(&self) -> Vec<Image> {
        self.images
            .iter()
            .filter(|image| image.placement.is_some())
            .cloned()
            .collect()
    }

    pub(super) fn apply_snapshot(&mut self, images: Vec<Image>) {
        self.images = images;
    }
}

#[derive(Default)]
struct Fields<'a> {
    action: Option<&'a str>,
    medium: Option<&'a str>,
    delete: Option<&'a str>,
    id: u32,
    format: u16,
    cols: u16,
    rows: u16,
    more: bool,
    keep_cursor: bool,
    continuation: bool,
}

impl<'a> Fields<'a> {
    fn parse(fields: &'a str) -> Option<Self> {
        let mut result = Self::default();
        let mut continuation = true;
        for field in fields.split(',') {
            let (key, value) = field.split_once('=')?;
            continuation &= matches!(key, "m" | "q");
            match key {
                "a" => result.action = Some(value),
                "t" => result.medium = Some(value),
                "d" => result.delete = Some(value),
                "i" => result.id = value.parse().ok()?,
                "f" => result.format = value.parse().ok()?,
                "c" => result.cols = value.parse().ok()?,
                "r" => result.rows = value.parse().ok()?,
                "m" if matches!(value, "0" | "1") => result.more = value == "1",
                "C" if value == "1" => result.keep_cursor = true,
                "q" if value == "2" => {}
                _ => return None,
            }
        }
        result.continuation = continuation;
        Some(result)
    }
}

fn valid_png(data: &str) -> bool {
    let Ok(png) = data_encoding::BASE64.decode(data.as_bytes()) else {
        return false;
    };
    let Some(header) = png.get(..24) else {
        return false;
    };
    if &header[..16] != b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" {
        return false;
    }
    let width = u64::from(u32::from_be_bytes(header[16..20].try_into().unwrap()));
    let height = u64::from(u32::from_be_bytes(header[20..24].try_into().unwrap()));
    width > 0 && height > 0 && width * height <= 16 * 1024 * 1024
}

pub(crate) fn supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        for key in ["TMUX", "ZELLIJ", "STY"] {
            if std::env::var_os(key).is_some_and(|value| !value.is_empty()) {
                return false;
            }
        }
        let term = std::env::var("TERM").unwrap_or_default();
        if term.starts_with("screen") || term.starts_with("tmux") {
            return false;
        }
        matches!(term.as_str(), "xterm-ghostty" | "xterm-kitty")
            || std::env::var("TERM_PROGRAM").is_ok_and(|program| program == "ghostty")
            || std::env::var_os("KITTY_WINDOW_ID").is_some()
    })
}

pub(crate) struct View<'a> {
    pub(super) graphics: &'a Graphics,
    pub(super) session: u64,
    pub(super) pane: Rect,
    pub(super) top: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    session: u64,
    generation: u64,
    area: Rect,
}

#[derive(Default)]
pub(crate) struct Window {
    displayed: Vec<(Key, u32)>,
    next_id: u32,
    size: Rect,
}

impl Window {
    pub(crate) fn draw(
        &mut self,
        out: &mut impl Write,
        size: Rect,
        view: Option<View<'_>>,
    ) -> io::Result<()> {
        let pictures: Vec<_> = view
            .into_iter()
            .flat_map(|view| {
                view.graphics.images.iter().filter_map(move |image| {
                    let area = image.placement?.visible(view.pane, view.top)?;
                    Some((
                        Key {
                            session: view.session,
                            generation: image.generation,
                            area,
                        },
                        image,
                    ))
                })
            })
            .collect();

        let mut changed = false;
        for index in (0..self.displayed.len()).rev() {
            let (key, id) = self.displayed[index];
            if size != self.size || !pictures.iter().any(|(picture, _)| *picture == key) {
                write!(out, "\x1b_Ga=d,d=I,i={id},q=2;\x1b\\")?;
                self.displayed.remove(index);
                changed = true;
            }
        }
        self.size = size;
        let mut saved_cursor = false;
        for (key, image) in pictures {
            if self.displayed.iter().any(|(previous, _)| *previous == key) {
                continue;
            }
            if !saved_cursor {
                queue!(out, cursor::SavePosition)?;
                saved_cursor = true;
            }
            self.next_id = self.next_id.wrapping_add(1);
            let id = self.next_id | 0x8000_0000;
            queue!(out, cursor::MoveTo(key.area.x, key.area.y))?;
            let mut chunks = image.data.as_bytes().chunks(CHUNK).peekable();
            if let Some(first) = chunks.next() {
                let (cols, rows) = (key.area.width, key.area.height);
                write!(
                    out,
                    "\x1b_Ga=T,t=d,f=100,i={id},c={cols},r={rows},C=1,q=2,m={};",
                    u8::from(chunks.peek().is_some())
                )?;
                out.write_all(first)?;
                out.write_all(b"\x1b\\")?;
            }
            while let Some(chunk) = chunks.next() {
                write!(out, "\x1b_Gm={},q=2;", u8::from(chunks.peek().is_some()))?;
                out.write_all(chunk)?;
                out.write_all(b"\x1b\\")?;
            }
            self.displayed.push((key, id));
        }
        if saved_cursor {
            queue!(out, cursor::RestorePosition)?;
        }
        if changed || saved_cursor {
            out.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jxLkAAAAASUVORK5CYII=";

    fn process(graphics: &mut Graphics, parser: &mut vt100::Parser, input: &str) {
        for byte in input.bytes() {
            parser.process(&[byte]);
            graphics.advance(byte, parser.screen());
        }
    }

    #[test]
    fn chunked_image_follows_child_placement_and_is_cleared_on_screen_switch() {
        let mut parser = vt100::Parser::new(20, 80, 100);
        let mut graphics = Graphics::default();
        process(&mut graphics, &mut parser, "\x1b[?1049h\x1b[3;7H");
        let (first, last) = PNG.split_at(32);
        process(
            &mut graphics,
            &mut parser,
            &format!("\x1b_Ga=T,t=d,f=100,c=6,r=3,q=2,i=12,m=1,C=1;{first}\x1b"),
        );
        assert!(graphics.snapshot().is_empty());
        process(
            &mut graphics,
            &mut parser,
            &format!("\\\x1b_Gm=0,q=2;{last}\x1b\\"),
        );
        let pane = Rect::new(4, 5, 80, 20);
        let snapshot = graphics.snapshot();
        assert_eq!(snapshot[0].data, PNG);
        assert_eq!(
            snapshot[0].placement.unwrap().visible(pane, 0),
            Some(Rect::new(10, 7, 6, 3))
        );
        assert_eq!(
            snapshot[0]
                .placement
                .unwrap()
                .visible(Rect::new(0, 0, 11, 20), 0),
            None
        );
        process(&mut graphics, &mut parser, "\x1b_Ga=d,d=i,i=12,q=2;\x1b\\");
        assert!(graphics.snapshot().is_empty());
        process(
            &mut graphics,
            &mut parser,
            "\x1b[6;9H\x1b_Ga=p,i=12,c=4,r=2,C=1,q=2;\x1b\\",
        );
        assert_eq!(
            graphics.snapshot()[0].placement.unwrap().visible(pane, 0),
            Some(Rect::new(12, 10, 4, 2))
        );
        process(&mut graphics, &mut parser, "\x1b[?1049l");
        assert!(graphics.snapshot().is_empty());
    }

    #[test]
    fn output_uses_its_own_id_and_removes_images_when_the_view_is_covered() {
        let mut parser = vt100::Parser::new(20, 80, 100);
        let mut graphics = Graphics::default();
        process(
            &mut graphics,
            &mut parser,
            "\x1b_Ga=T,t=f,f=100,c=6,r=3,q=2,i=7,C=1;L3RtcC9pbWFnZS5wbmc=\x1b\\",
        );
        assert!(graphics.snapshot().is_empty());
        process(
            &mut graphics,
            &mut parser,
            &format!("\x1b[4;9H\x1b_Ga=T,t=d,f=100,c=6,r=3,q=2,i=7,C=1;{PNG}\x1b\\"),
        );
        let size = Rect::new(0, 0, 120, 25);
        let view = || {
            Some(View {
                graphics: &graphics,
                session: 3,
                pane: Rect::new(2, 1, 80, 20),
                top: 0,
            })
        };
        let mut window = Window::default();
        let mut bytes = Vec::new();
        window.draw(&mut bytes, size, view()).unwrap();
        assert!(
            String::from_utf8_lossy(&bytes).contains("\x1b[5;11H\x1b_Ga=T,t=d,f=100,i=2147483649,")
        );
        bytes.clear();
        window.draw(&mut bytes, size, view()).unwrap();
        assert!(bytes.is_empty());
        window.draw(&mut bytes, size, None).unwrap();
        assert_eq!(bytes, b"\x1b_Ga=d,d=I,i=2147483649,q=2;\x1b\\");
    }
}
