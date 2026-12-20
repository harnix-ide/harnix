use super::*;
use std::num::NonZeroU16;

pub(super) const LINE: f32 = 22.;
const SCROLLBACK: usize = 1000;

#[derive(Default)]
pub(in crate::ui) struct Grid {
    parser: Option<vt100::Parser>,
    size: Option<(u16, u16)>,
    wheel: f32,
}

impl Grid {
    pub(in crate::ui) fn dimensions(&self) -> (u16, u16) {
        self.size.unwrap_or((100, 28))
    }

    pub(super) fn reset(&mut self) {
        self.parser = None;
        self.wheel = 0.;
    }

    pub(super) fn attach(&mut self, history: &[u8]) {
        let (cols, rows) = self.dimensions();
        let mut parser = vt100::Parser::new(
            NonZeroU16::new(rows).unwrap(),
            NonZeroU16::new(cols).unwrap(),
            SCROLLBACK,
        );
        parser.process(history);
        self.parser = Some(parser);
        self.wheel = 0.;
    }

    pub(in crate::ui) fn screen(&self) -> Option<&vt100::Screen> {
        self.parser.as_ref().map(vt100::Parser::screen)
    }

    pub(in crate::ui) fn process(&mut self, bytes: &[u8]) {
        if let Some(parser) = &mut self.parser {
            parser.process(bytes);
        }
    }

    pub(super) fn resize(&mut self, width: f32, height: f32, cell: f32) -> bool {
        if width <= 0. || height <= 0. {
            return false;
        }
        let cols = ((width / cell) as u16).clamp(10, 1000);
        let rows = ((height / LINE) as u16).clamp(4, 500);
        if self.size == Some((cols, rows)) {
            return false;
        }
        self.size = Some((cols, rows));
        if let Some(parser) = &mut self.parser {
            parser.set_size(
                NonZeroU16::new(rows).unwrap(),
                NonZeroU16::new(cols).unwrap(),
            );
        }
        true
    }

    pub(in crate::ui) fn scroll(&mut self, points: f32) {
        if let Some(parser) = &mut self.parser {
            self.wheel += points;
            let delta = (self.wheel / LINE) as isize;
            self.wheel -= delta as f32 * LINE;
            let screen = parser.screen_mut();
            screen.set_scrollback(screen.scrollback().saturating_add_signed(delta));
        }
    }

    pub(super) fn bottom(&mut self) {
        if let Some(parser) = &mut self.parser {
            parser.screen_mut().set_scrollback(0);
            self.wheel = 0.;
        }
    }
}

fn color(value: vt100::Color, default: Color, p: &Palette) -> Color {
    match value {
        vt100::Color::Default => default,
        vt100::Color::Rgb(r, g, b) => Color::srgb_u8(r, g, b),
        vt100::Color::Idx(i @ 0..=15) => [
            p.fg_muted,
            p.danger,
            p.safe,
            p.advisor,
            p.blue,
            p.accent,
            p.remote,
            p.fg_primary,
            p.fg_secondary,
            Color::srgb_u8(255, 110, 110),
            Color::srgb_u8(104, 210, 135),
            Color::srgb_u8(245, 200, 90),
            Color::srgb_u8(116, 166, 255),
            Color::srgb_u8(220, 140, 250),
            Color::srgb_u8(93, 210, 222),
            Color::WHITE,
        ][i as usize],
        vt100::Color::Idx(i @ 16..=231) => {
            let index = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color::srgb_u8(level(index / 36), level(index / 6 % 6), level(index % 6))
        }
        vt100::Color::Idx(i) => {
            let gray = 8 + (i - 232) * 10;
            Color::srgb_u8(gray, gray, gray)
        }
    }
}

#[derive(PartialEq)]
struct Paint {
    fg: Color,
    bg: Color,
    font: TextStyle,
    underline: bool,
}

impl Paint {
    fn new(cell: &vt100::Cell, cursor: bool, p: &Palette, mut font: TextStyle) -> Self {
        let mut fg = color(cell.fgcolor(), p.fg_primary, p);
        let mut bg = color(cell.bgcolor(), p.canvas, p);
        if cell.inverse() {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.dim() {
            fg = fg.alpha(0.65);
        }
        if cursor {
            fg = p.canvas;
            bg = p.remote;
        }
        if cell.bold() {
            font.weight = 700.;
        }
        font.italic = cell.italic();
        Self {
            fg,
            bg,
            font,
            underline: cell.underline(),
        }
    }
}

// 同样式的 ASCII 连成一段。宽字和组合字单独定位，避免替代字体把下一列挤偏。
pub(super) fn render(
    mut area: El,
    screen: &vt100::Screen,
    focused: bool,
    p: &Palette,
    font: TextStyle,
    cell_width: f32,
) -> El {
    let (rows, cols) = screen.size();
    let (cy, cx) = screen.cursor_position();
    let cursor = focused && !screen.hide_cursor() && screen.scrollback() == 0;
    for y in 0..rows.get() {
        let mut x = 0;
        while x < cols.get() {
            let start = x;
            let cell = screen.cell(y, x).unwrap();
            if cell.is_wide_continuation() {
                x += 1;
                continue;
            }
            let has_cursor = |x| cursor && cy == y && cx.min(cols.get() - 1) == x;
            let paint = Paint::new(cell, has_cursor(x), p, font);
            let mut value = String::new();
            loop {
                let cell = screen.cell(y, x).unwrap();
                let separate = cell.is_wide() || !cell.contents().is_ascii();
                if x != start && (separate || Paint::new(cell, has_cursor(x), p, font) != paint) {
                    break;
                }
                if cell.has_contents() {
                    value.push_str(cell.contents());
                } else {
                    value.push(' ');
                }
                x += if cell.is_wide() { 2 } else { 1 };
                if separate || x >= cols.get() {
                    break;
                }
            }
            if paint.bg == p.canvas && !paint.underline && value.trim().is_empty() {
                continue;
            }
            let width = (x - start) as f32 * cell_width;
            let mut run = el()
                .absolute(start as f32 * cell_width, y as f32 * LINE)
                .size(width, LINE)
                .fill(paint.bg)
                .clip_y();
            if !value.trim().is_empty() {
                run = run.child(
                    text(value)
                        .font(paint.font)
                        .color(paint.fg)
                        .h(LINE)
                        .w(width + 1.),
                );
            }
            if paint.underline {
                run = run.child(el().absolute(0., LINE - 3.).size(width, 1.).fill(paint.fg));
            }
            area = area.child(run);
        }
    }
    area
}
