//! Native GDI overlay (the on-screen prompt) shown while a press is being
//! interpreted or Dot is active.
//!
//! In ordinary use the window never takes focus or input: it is
//! `WS_EX_NOACTIVATE` and `WS_EX_TRANSPARENT`, and reports `HTTRANSPARENT` for
//! every point. Only while the user adjusts its place from the settings page
//! does it accept the mouse, so that it can be dragged; it still never takes
//! focus then.
//!
//! The styles without words show two pictures that are built into the
//! program (see [`crate::artwork`]): the Skydive icon and the default Dot
//! character, in their own colours. Should Windows fail to decode them, the
//! plain geometric marks drawn here take their place (streaks of wind for
//! Skydive, a lattice of dots for Dot). The marks of a status (live, waiting,
//! done, cancelled) are always drawn here.

use std::cell::Cell;
use std::time::{Duration, Instant};

use smb_core::config::{
    OverlaySettings, OverlayStyle, Rgb, OVERLAY_CENTER, OVERLAY_FAR, OVERLAY_SCALE_MAX,
    OVERLAY_SCALE_MIN,
};
use smb_core::tr;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint,
    FillRect, GetDC, GetTextExtentPoint32W, InvalidateRect, ReleaseDC, RoundRect, SelectObject,
    SetBkMode, SetDIBitsToDevice, SetTextColor, SetWindowRgn, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    HDC, HFONT, PAINTSTRUCT, PS_INSIDEFRAME, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetWindowLongPtrW,
    GetWindowRect, KillTimer, LoadCursorW, PostMessageW, RegisterClassW, SetCursor,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, GWLP_USERDATA, GWL_EXSTYLE, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST,
    IDC_SIZEALL, LWA_ALPHA, MA_NOACTIVATE, MA_NOACTIVATEANDEAT, SPI_GETWORKAREA, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, WINDOW_EX_STYLE, WM_CAPTURECHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP,
};

use crate::artwork::{self, Art, Picture};
use crate::model::SelectorView;
use crate::selector::{choices, Choice, Notice, SelectorPhase};

const CLASS: PCWSTR = w!("SkydiveDotMicBridgeBeatOverlay");
const TIMER: usize = 1;
/// Ends the adjustment of the place when the user leaves it alone.
const ADJUST_TIMER: usize = 2;
/// Saves the size once the wheel has come to rest.
const SCALE_TIMER: usize = 3;
/// How long the wheel has to rest before the size is saved.
const SCALE_REST_MS: u32 = 350;
/// One notch of the wheel changes the size by this much, in percent.
const SCALE_STEP: i32 = 5;
/// What the wheel reports for one notch (`WHEEL_DELTA`).
const WHEEL_NOTCH: i32 = 120;
/// The prompt is never drawn smaller than this, whatever has to fit.
const MIN_DRAW_DPI: u32 = 48;
/// Repaint interval while a bar is moving.
const FRAME_MS: u32 = 16;
/// How long the place can be adjusted without touching the prompt.
const ADJUST_IDLE: Duration = Duration::from_secs(60);

/// Posted to the owner when a drag ended: `wparam` and `lparam` are the new
/// horizontal and vertical place (see [`OverlaySettings`]).
pub(crate) const WM_OVERLAY_MOVED: u32 = 0x8000 + 5;
/// Posted to the owner when adjusting the place ended by itself (time ran
/// out, or a real prompt had to be shown).
pub(crate) const WM_OVERLAY_ADJUST_ENDED: u32 = 0x8000 + 6;
/// Posted to the owner when the wheel changed the size of the prompt and
/// came to rest: `wparam` is the new size in percent.
pub(crate) const WM_OVERLAY_SCALED: u32 = 0x8000 + 7;

// A dark card stays readable over light and dark windows alike.
const SURFACE: COLORREF = color(24, 30, 44);
const EDGE: COLORREF = color(62, 73, 97);
const TEXT: COLORREF = color(255, 255, 255);
const BLACK: COLORREF = color(0, 0, 0);
const SUBTLE: COLORREF = color(176, 187, 207);
const TRACK: COLORREF = color(48, 58, 80);
/// Preferred text on a pill filled with a side's main colour.
const ON_ACCENT: COLORREF = color(10, 16, 28);
// Fixed meanings, never a side's colour: red is the live microphone, amber a
// warning, grey a cancel.
const LIVE: COLORREF = color(255, 92, 102);
const GOOD: COLORREF = color(72, 214, 143);
const WARN: COLORREF = color(255, 190, 77);
const QUIET: COLORREF = color(140, 152, 173);

// Card metrics at 96 DPI.
const PAD: i32 = 18;
const TEXT_LEFT: i32 = 40;
const TEXT_RIGHT: i32 = 22;
const TITLE_PX: i32 = 17;
const DETAIL_PX: i32 = 13;
const MIN_CARD_WIDTH: i32 = 248;
const PICKER_WIDTH: i32 = 410;
const PICKER_HEIGHT: i32 = 108;
const RADIUS: i32 = 22;
/// The safe margin kept to every edge of the work area.
const MARGIN: i32 = 24;
/// How near (at 96 DPI) the prompt has to come to an edge margin or to the
/// centre of the screen to settle there while it is dragged.
const SNAP: i32 = 14;

// The symbol styles at 96 DPI.
const ICON_PAD: i32 = 14;
const ICON_GAP: i32 = 10;
/// A tile of the styles without words: a rounded square side by side, a
/// circle one above the other.
const ICON_TILE: i32 = 60;
const ICON_TILE_RADIUS: i32 = 20;
const ICON_BAR_GAP: i32 = 10;
const ICON_BAR: i32 = 4;
/// Corner radius of the slim vertical capsule.
const CAPSULE_RADIUS: i32 = 42;

const fn color(red: u32, green: u32, blue: u32) -> COLORREF {
    COLORREF(red | green << 8 | blue << 16)
}

const fn rgb(value: Rgb) -> COLORREF {
    color(value.0 as u32, value.1 as u32, value.2 as u32)
}

/// `ink` laid over `paper` at `percent` opacity.
const fn blend(ink: COLORREF, paper: COLORREF, percent: u32) -> COLORREF {
    let mut mixed = 0;
    let mut shift = 0;
    while shift < 24 {
        let ink = (ink.0 >> shift) & 0xff;
        let paper = (paper.0 >> shift) & 0xff;
        mixed |= ((ink * percent + paper * (100 - percent) + 50) / 100) << shift;
        shift += 8;
    }
    COLORREF(mixed)
}

/// WCAG relative luminance of a colour.
fn luminance(color: COLORREF) -> f64 {
    let channel = |shift: u32| {
        let value = f64::from((color.0 >> shift) & 0xff) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(0) + 0.7152 * channel(8) + 0.0722 * channel(16)
}

/// WCAG contrast ratio of two colours.
fn contrast(a: COLORREF, b: COLORREF) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// WCAG AA for text.
const TEXT_CONTRAST: f64 = 4.5;
/// WCAG AA for shapes that carry meaning (symbols, the lit pill, the bar).
const SHAPE_CONTRAST: f64 = 3.0;
/// The lit pill of one side against the unlit pill of the other, which is
/// what the picker shows side by side. They never touch (each stands on the
/// card, where the lit one has `SHAPE_CONTRAST`); this keeps the two from
/// differing in hue alone.
const LIT_CONTRAST: f64 = 2.0;
/// How much of its own colour the unlit pill takes on, in percent: what it
/// always did, then less. With none it is the plain track.
const DIM_TINTS: [u32; 5] = [12, 9, 6, 3, 0];

/// `color`, made lighter in small steps until `ok` accepts it. White is the
/// last step, so `ok` has to accept white.
fn lighten_until(color: COLORREF, ok: impl Fn(COLORREF) -> bool) -> COLORREF {
    (0..=25)
        .map(|step| blend(TEXT, color, step * 4))
        .find(|&candidate| ok(candidate))
        .unwrap_or(TEXT)
}

/// The chosen colour as it is shown: made lighter only as far as it takes to
/// stand out on the dark card as a filled shape. A deep colour stays deep.
fn main_color(chosen: Rgb) -> COLORREF {
    lighten_until(rgb(chosen), |main| {
        contrast(main, SURFACE) >= SHAPE_CONTRAST
    })
}

/// The faint fill of the pill of `main` while the pill of the other side is
/// `lit`. It takes on a little of its own colour, and less of it where that
/// would bring it too close in brightness to the lit pill (a pale colour
/// beside a deep one).
fn dim_fill(main: COLORREF, lit: COLORREF) -> COLORREF {
    DIM_TINTS
        .into_iter()
        .map(|tint| blend(main, TRACK, tint))
        .find(|&fill| contrast(lit, fill) >= LIT_CONTRAST)
        .unwrap_or(TRACK)
}

/// Every colour of one side of the prompt. All of it follows from the main
/// colour the user chose (and, for the unlit pill, from the colour of the
/// other side it is shown next to).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Side {
    /// The lit pill, the frame of the card and the time bar. It is the chosen
    /// colour, made lighter only as far as it takes to stand out on the dark
    /// card as a shape.
    main: COLORREF,
    /// The main colour where it is drawn thin on the dark card: words, the
    /// status dot and the Dot symbol of a status card. Lighter than `main`
    /// only for a deep colour.
    mark: COLORREF,
    /// The name or symbol on the lit pill: dark or light, whichever reads.
    ink: COLORREF,
    /// The pill while the other side is lit.
    dim_fill: COLORREF,
    dim_edge: COLORREF,
    /// The name on the unlit pill.
    dim_ink: COLORREF,
}

fn side(chosen: Rgb, other: Rgb) -> Side {
    let main = main_color(chosen);
    // Dark ink is the look of the card. Where it would not read (a deep
    // colour), white or black, whichever contrasts more: one of the two
    // always reaches 4.5.
    let ink = if contrast(ON_ACCENT, main) >= TEXT_CONTRAST {
        ON_ACCENT
    } else if contrast(TEXT, main) >= contrast(BLACK, main) {
        TEXT
    } else {
        BLACK
    };
    let dim_fill = dim_fill(main, main_color(other));
    let mark = lighten_until(main, |mark| {
        contrast(mark, SURFACE) >= TEXT_CONTRAST
            && contrast(mark, TRACK) >= SHAPE_CONTRAST
            && contrast(mark, dim_fill) >= SHAPE_CONTRAST
    });
    Side {
        main,
        mark,
        ink,
        dim_fill,
        dim_edge: blend(main, TRACK, 55),
        dim_ink: if contrast(SUBTLE, dim_fill) >= TEXT_CONTRAST {
            SUBTLE
        } else {
            TEXT
        },
    }
}

/// The colours of both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Palette {
    skydive: Side,
    dots: Side,
}

impl Palette {
    /// The colours the user chose apply to the style with names. The styles
    /// without words have colours of their own, made to go with the two
    /// pictures; what is stored is left as it is for the day the style is
    /// changed back.
    fn of(settings: OverlaySettings) -> Self {
        let (skydive, dots) = if settings.style == OverlayStyle::Labels {
            (settings.skydive_color, settings.dots_color)
        } else {
            (ICON_SKYDIVE, ICON_DOT)
        };
        Self {
            skydive: side(skydive, dots),
            dots: side(dots, skydive),
        }
    }

    fn side(&self, choice: Choice) -> Side {
        match choice {
            Choice::Skydive => self.skydive,
            Choice::Dots => self.dots,
        }
    }
}

/// Colours of one pill of the picker in the style with names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PillColors {
    fill: COLORREF,
    edge: COLORREF,
    /// The name.
    ink: COLORREF,
}

// The styles without words. Both pictures are light and softly coloured, so
// they stand on dark tiles; what tells the lit side from the other is carried
// by brightness, size and a ring, never by hue alone.

/// Ring, frame and time bar while Skydive is lit: a clear sky blue.
const ICON_SKYDIVE: Rgb = Rgb(0x4c, 0xc2, 0xff);
/// The same while Dot is lit: a pearl white.
const ICON_DOT: Rgb = Rgb(0xf4, 0xf7, 0xfb);
/// The spotlight under the lit picture, in the middle and at the rim. Deep
/// enough for the light pictures to stand out on it.
const SKYDIVE_SPOT: (COLORREF, COLORREF) = (color(36, 92, 146), color(24, 62, 104));
const DOT_SPOT: (COLORREF, COLORREF) = (color(84, 97, 128), color(58, 68, 94));
/// The tile of the side that is not lit: withdrawn into the card.
const UNLIT_TILE: COLORREF = color(30, 37, 54);
const UNLIT_RING: COLORREF = color(44, 53, 80);
/// Ring of the lit tile at 96 DPI.
const LIT_RING_WIDTH: f32 = 3.0;
/// The picture as a part of its tile: larger and at full strength when lit,
/// smaller and faint when not.
const LIT_REACH: f32 = 0.80;
const UNLIT_REACH: f32 = 0.62;
const UNLIT_OPACITY: f32 = 0.34;
/// A status mark as a part of its tile.
const STATUS_REACH: f32 = 0.60;
/// A picture in a round tile is drawn this much smaller. The pictures are
/// square, and the corners of a square reach the ring of a circle long
/// before its sides do.
const ROUND_FIT: f32 = 0.86;

/// How one tile of the styles without words looks.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Tile {
    /// Fill in the middle and at the rim: a soft spotlight where they differ.
    center: COLORREF,
    rim: COLORREF,
    /// The ring around the tile and its width at 96 DPI.
    ring: COLORREF,
    ring_width: f32,
    /// The picture in it, if it is one of the two choices.
    art: Option<Art>,
    /// The mark drawn when there is no picture.
    glyph: Glyph,
    /// Colour of that mark. A picture keeps its own colours.
    ink: COLORREF,
    /// Side of the picture or mark as a part of the shorter side of the tile.
    reach: f32,
    /// How strongly the picture or mark is drawn, up to 1.
    opacity: f32,
}

/// The tile of one of the two choices.
fn choice_tile(choice: Choice, lit: bool) -> Tile {
    let (art, glyph, ring, spot) = match choice {
        Choice::Skydive => (
            Art::Skydive,
            Glyph::Skydive,
            rgb(ICON_SKYDIVE),
            SKYDIVE_SPOT,
        ),
        Choice::Dots => (Art::Dot, Glyph::Dots, rgb(ICON_DOT), DOT_SPOT),
    };
    if lit {
        Tile {
            center: spot.0,
            rim: spot.1,
            ring,
            ring_width: LIT_RING_WIDTH,
            art: Some(art),
            glyph,
            ink: ring,
            reach: LIT_REACH,
            opacity: 1.0,
        }
    } else {
        Tile {
            center: UNLIT_TILE,
            rim: UNLIT_TILE,
            ring: UNLIT_RING,
            ring_width: 1.0,
            art: Some(art),
            glyph,
            ink: ring,
            reach: UNLIT_REACH,
            opacity: UNLIT_OPACITY,
        }
    }
}

/// The tile of a status mark.
fn status_tile(glyph: Glyph, ink: COLORREF) -> Tile {
    Tile {
        center: TRACK,
        rim: TRACK,
        ring: TRACK,
        ring_width: 1.0,
        art: None,
        glyph,
        ink,
        reach: STATUS_REACH,
        opacity: 1.0,
    }
}

/// Colours of the picker while one side is lit. Everything that moves or
/// frames the card takes the colour of the lit side; the other pill keeps a
/// faint outline in its own colour, so each side is always the same colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PickerColors {
    /// The side a press would start now.
    lit: Choice,
    /// Border of the card and the time bar.
    frame: COLORREF,
    /// The two pills, in display order.
    pills: [PillColors; 2],
}

fn picker_colors(
    palette: &Palette,
    order: smb_core::config::SelectorOrder,
    beat_ms: u16,
    elapsed_ms: u64,
) -> PickerColors {
    let sides = choices(order);
    let active = (elapsed_ms / u64::from(beat_ms).max(1)).min(1) as usize;
    let pill = |index: usize| {
        let own = palette.side(sides[index]);
        if index == active {
            PillColors {
                fill: own.main,
                edge: own.main,
                ink: own.ink,
            }
        } else {
            PillColors {
                fill: own.dim_fill,
                edge: own.dim_edge,
                ink: own.dim_ink,
            }
        }
    };
    PickerColors {
        lit: sides[active],
        frame: palette.side(sides[active]).main,
        pills: [pill(0), pill(1)],
    }
}

// ---------------------------------------------------------------------------
// Place on the screen
// ---------------------------------------------------------------------------

/// How far the prompt can travel along one axis between the two margins.
fn travel(length: i32, size: i32, margin: i32) -> i32 {
    (length - size - margin * 2).max(0)
}

/// The margin actually kept: the safe margin, or less where the prompt is
/// too large for it.
fn kept_margin(length: i32, size: i32, margin: i32) -> i32 {
    margin.min((length - size) / 2).max(0)
}

/// Left (or top) edge of a prompt `size` long at `place`, in a work area that
/// starts at `start` and is `length` long.
fn place_axis(start: i32, length: i32, size: i32, margin: i32, place: u16) -> i32 {
    let place = i64::from(place.min(OVERLAY_FAR));
    let offset = i64::from(travel(length, size, margin)) * place / i64::from(OVERLAY_FAR);
    start + kept_margin(length, size, margin) + offset as i32
}

/// The place that puts the left (or top) edge nearest to `edge`, and whether
/// it settled on a margin or on the centre. Within `snap` pixels of one of
/// those three the place is exactly that one.
fn locate_axis(
    start: i32,
    length: i32,
    size: i32,
    margin: i32,
    edge: i32,
    snap: i32,
) -> (u16, bool) {
    let travel = travel(length, size, margin);
    if travel == 0 {
        return (OVERLAY_CENTER, false);
    }
    let offset = (edge - start - kept_margin(length, size, margin)).clamp(0, travel);
    let anchors = [(0, 0), (travel / 2, OVERLAY_CENTER), (travel, OVERLAY_FAR)];
    if let Some(&(_, place)) = anchors
        .iter()
        .filter(|(anchor, _)| (offset - anchor).abs() <= snap)
        .min_by_key(|(anchor, _)| (offset - anchor).abs())
    {
        return (place, true);
    }
    // Rounded up, so that `place_axis` (which rounds down) gives back this
    // very pixel on any screen the prompt can travel less than 10,000 px on.
    let travel = i64::from(travel);
    let place = (i64::from(offset) * i64::from(OVERLAY_FAR) + travel - 1) / travel;
    (place.min(i64::from(OVERLAY_FAR)) as u16, false)
}

/// Top-left corner of a prompt of `size` at `place` inside `work`.
fn place(work: RECT, size: (i32, i32), margin: i32, place: (u16, u16)) -> (i32, i32) {
    (
        place_axis(work.left, work.right - work.left, size.0, margin, place.0),
        place_axis(work.top, work.bottom - work.top, size.1, margin, place.1),
    )
}

/// The place for a prompt dragged so that its top-left corner is at `corner`,
/// and on which axes it settled.
fn locate(
    work: RECT,
    size: (i32, i32),
    margin: i32,
    corner: (i32, i32),
    snap: i32,
) -> ((u16, u16), (bool, bool)) {
    let (x, snapped_x) = locate_axis(
        work.left,
        work.right - work.left,
        size.0,
        margin,
        corner.0,
        snap,
    );
    let (y, snapped_y) = locate_axis(
        work.top,
        work.bottom - work.top,
        size.1,
        margin,
        corner.1,
        snap,
    );
    ((x, y), (snapped_x, snapped_y))
}

// ---------------------------------------------------------------------------
// Symbols
// ---------------------------------------------------------------------------

/// A symbol drawn by this application. Each is a handful of circles and
/// round-ended strokes in a square that reaches from -1 to 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Glyph {
    /// Skydive: three streaks of wind, rising to the right.
    Skydive,
    /// Dot: a lattice of nine dots, largest in the middle.
    Dots,
    /// The microphone is live: a dot inside a ring.
    Live,
    /// Something is under way: three dots in a row.
    Wait,
    /// Done: a tick.
    Done,
    /// Cancelled: a cross.
    Cancel,
}

/// Distance from `p` to the stroke from `a` to `b`, less its half width.
fn stroke(p: (f32, f32), a: (f32, f32), b: (f32, f32), half_width: f32) -> f32 {
    let (px, py) = (p.0 - a.0, p.1 - a.1);
    let (bx, by) = (b.0 - a.0, b.1 - a.1);
    let along = ((px * bx + py * by) / (bx * bx + by * by)).clamp(0.0, 1.0);
    (px - bx * along).hypot(py - by * along) - half_width
}

fn disc(p: (f32, f32), center: (f32, f32), radius: f32) -> f32 {
    (p.0 - center.0).hypot(p.1 - center.1) - radius
}

impl Glyph {
    /// Signed distance from `p` to the symbol: negative inside.
    fn distance(self, p: (f32, f32)) -> f32 {
        match self {
            Self::Skydive => {
                // One direction for all three, each shorter and lower.
                let along = (1.40, -0.60);
                [
                    ((-0.74, 0.02), 1.0),
                    ((-0.52, 0.40), 0.74),
                    ((-0.20, 0.72), 0.42),
                ]
                .into_iter()
                .map(|(from, length): ((f32, f32), f32)| {
                    let to = (from.0 + along.0 * length, from.1 + along.1 * length);
                    stroke(p, from, to, 0.125)
                })
                .fold(f32::MAX, f32::min)
            }
            Self::Dots => {
                let mut nearest = f32::MAX;
                for row in -1..=1 {
                    for column in -1..=1 {
                        let radius = match (row, column) {
                            (0, 0) => 0.215,
                            (0, _) | (_, 0) => 0.155,
                            _ => 0.105,
                        };
                        let center = (column as f32 * 0.56, row as f32 * 0.56);
                        nearest = nearest.min(disc(p, center, radius));
                    }
                }
                nearest
            }
            Self::Live => {
                let ring = (disc(p, (0.0, 0.0), 0.68)).abs() - 0.07;
                ring.min(disc(p, (0.0, 0.0), 0.36))
            }
            Self::Wait => [-0.56, 0.0, 0.56]
                .into_iter()
                .map(|x| disc(p, (x, 0.0), 0.17))
                .fold(f32::MAX, f32::min),
            Self::Done => stroke(p, (-0.52, 0.04), (-0.14, 0.42), 0.13).min(stroke(
                p,
                (-0.14, 0.42),
                (0.56, -0.38),
                0.13,
            )),
            Self::Cancel => stroke(p, (-0.46, -0.46), (0.46, 0.46), 0.13).min(stroke(
                p,
                (-0.46, 0.46),
                (0.46, -0.46),
                0.13,
            )),
        }
    }
}

/// How much of a pixel `distance` pixels from an edge is covered (the edge
/// runs through the middle of the pixel at 0).
fn coverage(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// Signed distance from `p` to a rounded rectangle centred on the origin.
fn rounded_distance(p: (f32, f32), half: (f32, f32), radius: f32) -> f32 {
    let qx = p.0.abs() - half.0 + radius;
    let qy = p.1.abs() - half.1 + radius;
    qx.max(qy).min(0.0) + qx.max(0.0).hypot(qy.max(0.0)) - radius
}

fn mix(over: COLORREF, under: COLORREF, amount: f32) -> COLORREF {
    let mut mixed = 0;
    for shift in [0u32, 8, 16] {
        let over = ((over.0 >> shift) & 0xff) as f32;
        let under = ((under.0 >> shift) & 0xff) as f32;
        mixed |= ((under + (over - under) * amount + 0.5) as u32).min(255) << shift;
    }
    COLORREF(mixed)
}

/// `over` laid on `under` at `amount`, for one pixel of a picture: `over` is
/// premultiplied blue, green, red and alpha.
fn composite(over: [u8; 4], under: COLORREF, amount: f32) -> COLORREF {
    let keep = 1.0 - f32::from(over[3]) / 255.0 * amount;
    let mut mixed = 0;
    // A COLORREF is 0x00BBGGRR.
    for (shift, channel) in [(0u32, 2usize), (8, 1), (16, 0)] {
        let under = ((under.0 >> shift) & 0xff) as f32;
        let value = f32::from(over[channel]) * amount + under * keep;
        mixed |= ((value + 0.5) as u32).min(255) << shift;
    }
    COLORREF(mixed)
}

/// Side in pixels of what is shown in a tile of `size` whose corners are
/// rounded by `radius`.
fn tile_reach(size: (i32, i32), radius: f32, tile: &Tile) -> usize {
    let shorter = size.0.min(size.1) as f32;
    let round = tile.art.is_some() && radius >= shorter / 2.0 - 0.5;
    let fit = if round { ROUND_FIT } else { 1.0 };
    (shorter * tile.reach * fit).round().max(1.0) as usize
}

/// A tile as pixels (top row first): its ring, its fill, and in the middle
/// `picture` (already at the size it is shown at) or else the tile's mark.
/// Edges are anti-aliased against `paper`, the colour the tile is drawn on.
fn tile_pixels(
    (width, height): (i32, i32),
    radius: f32,
    scale: f32,
    tile: &Tile,
    picture: Option<&Picture>,
    paper: COLORREF,
) -> Vec<COLORREF> {
    let half = (width as f32 / 2.0, height as f32 / 2.0);
    let shorter = width.min(height) as f32;
    let ring_width = tile.ring_width * scale;
    // A mark reaches from -1 to 1.
    let reach = shorter * tile.reach / 2.0;
    let corner = picture.map(|picture| {
        (
            (width - picture.side() as i32) / 2,
            (height - picture.side() as i32) / 2,
        )
    });
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let p = (x as f32 + 0.5 - half.0, y as f32 + 0.5 - half.1);
            let outline = rounded_distance(p, half, radius);
            let mut pixel = mix(tile.ring, paper, coverage(outline));
            let away = (p.0.hypot(p.1) / (shorter / 2.0)).min(1.0);
            let fill = mix(tile.rim, tile.center, away * away);
            pixel = mix(fill, pixel, coverage(outline + ring_width));
            match (picture, corner) {
                (Some(picture), Some(corner)) => {
                    let (px, py) = (x - corner.0, y - corner.1);
                    let side = picture.side() as i32;
                    if (0..side).contains(&px) && (0..side).contains(&py) {
                        pixel =
                            composite(picture.at(px as usize, py as usize), pixel, tile.opacity);
                    }
                }
                _ => {
                    let inside = tile.glyph.distance((p.0 / reach, p.1 / reach)) * reach;
                    pixel = mix(tile.ink, pixel, coverage(inside) * tile.opacity);
                }
            }
            pixels.push(pixel);
        }
    }
    pixels
}

/// The mood of a card, shown as the colour of its dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    /// Dot is about to start or is being sent.
    Dots,
    /// The microphone is live.
    Live,
    /// Finished as intended.
    Good,
    /// Nothing happened, and the user should know why.
    Warn,
    /// Nothing happened, as the user asked.
    Quiet,
}

impl Tone {
    fn color(self, palette: &Palette) -> COLORREF {
        match self {
            Self::Dots => palette.dots.mark,
            Self::Live => LIVE,
            Self::Good => GOOD,
            Self::Warn => WARN,
            Self::Quiet => QUIET,
        }
    }
}

/// Everything a status card says. Built without touching the screen so the
/// wording can be tested.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Card {
    tone: Tone,
    /// The card belongs to a Dot session in progress: it is framed in the
    /// Dot colour, like the Dot side of the picker.
    dots: bool,
    title: String,
    detail: Option<String>,
}

impl Card {
    fn height(&self) -> i32 {
        match &self.detail {
            None => 48,
            Some(_) => 66,
        }
    }
}

fn choice_name(choice: Choice) -> &'static str {
    match choice {
        Choice::Skydive => "Skydive",
        Choice::Dots => "Dot",
    }
}

/// The line above the two names. `None` while the user is moving the prompt.
fn picker_heading(preview: Option<bool>) -> &'static str {
    let Some(preview) = preview else {
        return tr!(
            "ドラッグで移動・ホイールで大きさ",
            "Drag to move · wheel to resize"
        );
    };
    if preview {
        tr!(
            "表示テスト（何も開始しません）",
            "Preview — nothing will start"
        )
    } else {
        tr!(
            "選びたい方が光ったら、もう1回押す",
            "Press again when your choice lights up"
        )
    }
}

/// The card for the current phase at `now_ms`, or `None` when the phase has
/// no card (idle, or the beat picker which has its own layout).
fn card(state: DisplayState, now_ms: u64) -> Option<Card> {
    let dots_title = |text: &'static str| {
        if state.dry_run {
            tr!("Dry-Run · Dot", "Dry run · Dot").to_string()
        } else {
            text.to_string()
        }
    };
    Some(match state.selector.phase {
        SelectorPhase::Idle | SelectorPhase::Selecting { .. } => return None,
        SelectorPhase::DotsOpening { undo, .. } => Card {
            tone: Tone::Dots,
            dots: true,
            title: dots_title(tr!("Dot を開いています…", "Opening Dot…")),
            detail: Some(
                if undo {
                    tr!("いま押すと取り消し", "Press now to cancel")
                } else {
                    tr!(
                        "開いたら音声入力を始めます",
                        "Dictation starts once it is open"
                    )
                }
                .to_string(),
            ),
        },
        SelectorPhase::DotsStarting { undo, .. } => Card {
            tone: Tone::Dots,
            dots: true,
            title: dots_title(tr!("Dot を開始しています…", "Starting Dot…")),
            detail: Some(
                if undo {
                    tr!(
                        "いま押すと取り消し（送信しません）",
                        "Press now to cancel — nothing is sent"
                    )
                } else {
                    tr!(
                        "音声入力の開始を確認しています",
                        "Waiting for dictation to start"
                    )
                }
                .to_string(),
            ),
        },
        SelectorPhase::DotsListening {
            started_ms,
            submit,
            undo_ms,
            ..
        } => {
            let undo = now_ms < started_ms.saturating_add(u64::from(undo_ms));
            Card {
                tone: Tone::Live,
                dots: true,
                title: dots_title(tr!("Dot 音声入力中", "Dot is listening")),
                detail: Some(
                    if undo {
                        tr!(
                            "いま押すと取り消し（送信しません）",
                            "Press now to cancel — nothing is sent"
                        )
                    } else if submit {
                        tr!(
                            "もう1回押すと終了して送信",
                            "Press again to finish and send"
                        )
                    } else {
                        tr!("もう1回押すと終了", "Press again to finish")
                    }
                    .to_string(),
                ),
            }
        }
        SelectorPhase::DotsCancelling { .. } => Card {
            tone: Tone::Quiet,
            dots: false,
            title: dots_title(tr!("Dot を取り消しています…", "Canceling Dot…")),
            detail: Some(tr!("送信しません", "Nothing will be sent").to_string()),
        },
        SelectorPhase::DotsPending { .. } => Card {
            tone: Tone::Dots,
            dots: true,
            title: dots_title(tr!("Dot を送信しています…", "Sending…")),
            detail: Some(
                tr!(
                    "送信できるようになるまで待っています",
                    "Waiting until it can be sent"
                )
                .to_string(),
            ),
        },
        SelectorPhase::DotsSubmitted { submitted, .. } => Card {
            tone: Tone::Good,
            dots: false,
            title: if state.dry_run {
                tr!("Dry-Run 完了", "Dry run complete")
            } else if submitted {
                tr!("送信しました", "Sent")
            } else {
                tr!("入力を終了しました", "Dictation ended")
            }
            .to_string(),
            detail: None,
        },
        SelectorPhase::Notice { notice, .. } => {
            let (tone, title, detail) = match notice {
                Notice::Cancelled => (
                    Tone::Quiet,
                    tr!("取り消しました", "Canceled"),
                    tr!("何も開始していません", "Nothing was started"),
                ),
                Notice::DotsDiscarded => (
                    Tone::Quiet,
                    tr!("Dot を取り消しました", "Dot canceled"),
                    tr!("送信していません", "Nothing was sent"),
                ),
                Notice::DotsStoppedTextKept => (
                    Tone::Warn,
                    tr!("Dot を止めました", "Dot stopped"),
                    tr!(
                        "未送信です。入力欄に文字が残っている場合があります",
                        "Not sent. Text may remain in the message box"
                    ),
                ),
                Notice::MicBusy => (
                    Tone::Warn,
                    tr!("開始しませんでした", "Nothing was started"),
                    tr!(
                        "Skydive がマイクを使用中です",
                        "Skydive is using the microphone"
                    ),
                ),
                Notice::DotsUnavailable => (
                    Tone::Warn,
                    tr!("Dot を開始できません", "Can't start Dot"),
                    tr!(
                        "ChatGPT アプリを開いてください",
                        "Open the ChatGPT app first"
                    ),
                ),
                Notice::DotsEnded => (
                    Tone::Quiet,
                    tr!("Dot は終了済みでした", "Dot had already ended"),
                    tr!("この押下では何も操作していません", "This press did nothing"),
                ),
                Notice::SkydiveBusy => (
                    Tone::Warn,
                    tr!("Skydive を読み取れません", "Couldn't read Skydive"),
                    tr!("もう一度押してください", "Press again"),
                ),
                Notice::DotNotOpened => (
                    Tone::Warn,
                    tr!("Dot を開けませんでした", "Couldn't open Dot"),
                    tr!("音声入力は開始していません", "Dictation wasn't started"),
                ),
                Notice::DotsNotSent => (
                    Tone::Warn,
                    tr!("送信しませんでした", "Nothing was sent"),
                    tr!(
                        "Dot の画面ではなくなっています",
                        "Dot is no longer on screen"
                    ),
                ),
            };
            Card {
                tone,
                dots: false,
                title: title.to_string(),
                detail: Some(detail.to_string()),
            }
        }
    })
}

/// What a card shows in the styles with symbols: the Dot picture, then the
/// mark of what Dot is doing, and no words. The picture is always there, so
/// a mark never stands alone with nothing to say whose it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Symbols {
    /// A Dot session in progress: the card is framed in the Dot colour.
    in_progress: bool,
    /// What is going on.
    state: Glyph,
    tone: Tone,
}

/// The wordless form of the card for `state`, where there is one.
///
/// A card that tells the user why nothing happened keeps its words in every
/// style: a symbol could not say which of several reasons it was. So does a
/// dry run, which has to say that it is one.
fn symbols(state: DisplayState) -> Option<Symbols> {
    if state.dry_run || state.overlay.style == OverlayStyle::Labels {
        return None;
    }
    let (in_progress, glyph, tone) = match state.selector.phase {
        SelectorPhase::DotsOpening { .. }
        | SelectorPhase::DotsStarting { .. }
        | SelectorPhase::DotsPending { .. } => (true, Glyph::Wait, Tone::Dots),
        SelectorPhase::DotsListening { .. } => (true, Glyph::Live, Tone::Live),
        SelectorPhase::DotsCancelling { .. } => (false, Glyph::Cancel, Tone::Quiet),
        SelectorPhase::DotsSubmitted { .. } => (false, Glyph::Done, Tone::Good),
        SelectorPhase::Notice {
            notice: Notice::Cancelled | Notice::DotsDiscarded,
            ..
        } => (false, Glyph::Cancel, Tone::Quiet),
        _ => return None,
    };
    Some(Symbols {
        in_progress,
        state: glyph,
        tone,
    })
}

/// What the prompt shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scene {
    /// The two choices.
    Picker {
        /// How far the cycle has come, and the length of one beat.
        elapsed_ms: u64,
        beat_ms: u16,
        order: smb_core::config::SelectorOrder,
        /// `None` while the user is moving the prompt.
        preview: Option<bool>,
    },
    /// A status card with words.
    Card(Card),
    /// A status card with symbols only.
    Symbols(Symbols),
}

fn scene(state: DisplayState, now_ms: u64) -> Option<Scene> {
    if state.silent && state.selector.phase != SelectorPhase::Idle {
        return None;
    }
    match state.selector.phase {
        SelectorPhase::Idle => state.adjust.map(|_| Scene::Picker {
            // A still picture of the picker, to be dragged about.
            elapsed_ms: 0,
            beat_ms: 900,
            order: smb_core::config::SelectorOrder::SkydiveFirst,
            preview: None,
        }),
        SelectorPhase::Selecting {
            started_ms,
            beat_ms,
            order,
            preview,
        } => Some(Scene::Picker {
            elapsed_ms: now_ms
                .saturating_sub(started_ms)
                .min(u64::from(beat_ms.max(1)) * 2),
            beat_ms,
            order,
            preview: Some(preview),
        }),
        _ => match symbols(state) {
            Some(symbols) => Some(Scene::Symbols(symbols)),
            None => card(state, now_ms).map(Scene::Card),
        },
    }
}

/// Whether the user may move the prompt about now: not while a real prompt
/// is on screen (or would be, were it not kept off the screen).
fn can_adjust(state: DisplayState) -> bool {
    state.selector.phase == SelectorPhase::Idle
}

/// Corner radius of the prompt at 96 DPI: the slim vertical style is a
/// capsule, except where it has to show words.
fn corner_radius(state: DisplayState) -> i32 {
    let wordless = matches!(
        scene(state, 0),
        Some(Scene::Picker { .. } | Scene::Symbols(_))
    );
    if wordless && state.overlay.style == OverlayStyle::IconsVertical {
        CAPSULE_RADIUS
    } else {
        RADIUS
    }
}

/// Tiles of a status without words: the Dot picture and the mark.
const SYMBOL_TILES: i32 = 2;

/// Where the `count` symbol pills of a wordless prompt go, at 96 DPI, and
/// the size of the prompt without a time bar.
fn symbol_slots(style: OverlayStyle, count: i32) -> (Vec<RECT>, (i32, i32)) {
    let vertical = style == OverlayStyle::IconsVertical;
    let pad = if vertical { 12 } else { ICON_PAD };
    let (width, height) = (ICON_TILE, ICON_TILE);
    let slots = (0..count)
        .map(|index| {
            let (left, top) = if vertical {
                (pad, pad + index * (height + ICON_GAP))
            } else {
                (pad + index * (width + ICON_GAP), pad)
            };
            RECT {
                left,
                top,
                right: left + width,
                bottom: top + height,
            }
        })
        .collect();
    let along = count * if vertical { height } else { width } + (count - 1) * ICON_GAP;
    let size = if vertical {
        (pad * 2 + width, pad * 2 + along)
    } else {
        (pad * 2 + along, pad * 2 + height)
    };
    (slots, size)
}

/// Whether the phase changes on screen without a new state from the worker.
fn animated(phase: SelectorPhase, now_ms: u64) -> bool {
    match phase {
        SelectorPhase::Selecting { .. }
        | SelectorPhase::DotsSubmitted { .. }
        | SelectorPhase::Notice { .. } => true,
        SelectorPhase::DotsListening {
            started_ms,
            undo_ms,
            ..
        } => now_ms < started_ms.saturating_add(u64::from(undo_ms)),
        _ => false,
    }
}

/// Whether the overlay hides itself at the phase deadline. Dot phases wait
/// for the worker instead: their deadline is only the next poll.
fn hides_at_deadline(phase: SelectorPhase) -> bool {
    matches!(
        phase,
        SelectorPhase::Selecting { .. }
            | SelectorPhase::DotsSubmitted { .. }
            | SelectorPhase::Notice { .. }
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct DisplayState {
    selector: SelectorView,
    dry_run: bool,
    overlay: OverlaySettings,
    /// The user is moving the prompt. `Some(true)` while it rests on a
    /// margin or on the centre of the screen during a drag.
    adjust: Option<bool>,
    /// The lower button controls Skydive only. Skydive shows on screen what
    /// it is doing, so a press never brings this prompt up: no picker, no
    /// status, no notice. The one thing still shown is the prompt the user
    /// asked to move about from the settings.
    silent: bool,
}

/// The window as it was last placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shown {
    size: (i32, i32),
    corner: (i32, i32),
    radius: i32,
}

/// The user is moving the prompt.
#[derive(Debug, Clone, Copy)]
struct Adjust {
    /// Where the prompt is now. Saved when a drag ends.
    place: (u16, u16),
    /// During a drag: where on the prompt the mouse holds it.
    grab: Option<(i32, i32)>,
    /// Ends by itself at this time.
    deadline: Instant,
    /// The size the prompt has now, in percent. Saved when the wheel rests.
    scale: u16,
    /// What is left of a turn of the wheel that was less than one notch.
    wheel: i32,
    /// The size was changed here and is not saved yet.
    unsaved: bool,
}

impl Adjust {
    /// The adjustment after the stored settings went from `before` to
    /// `after`. A place that was changed elsewhere (the reset button) is
    /// taken over, except in the middle of a drag, which wins. Any change
    /// counts as the user still being at it.
    fn follow(mut self, before: OverlaySettings, after: OverlaySettings, now: Instant) -> Self {
        if before == after {
            return self;
        }
        self.deadline = now + ADJUST_IDLE;
        if self.grab.is_none() && (before.x, before.y) != (after.x, after.y) {
            self.place = (after.x, after.y);
        }
        // A size that is still to be saved wins over one that arrives: it is
        // newer than anything the settings can hold.
        if !self.unsaved && before.scale_pct != after.scale_pct {
            self.scale = after.scale_pct;
            self.wheel = 0;
        }
        self
    }

    /// The adjustment after the wheel turned by `delta` (120 for a notch
    /// away from the user, which enlarges). A turn during a drag changes
    /// nothing. Any turn counts as the user still being at it.
    fn turn(mut self, delta: i32, now: Instant) -> Self {
        self.deadline = now + ADJUST_IDLE;
        if self.grab.is_none() {
            let (scale, wheel) = wheel_scale(self.scale, self.wheel, delta);
            self.unsaved |= scale != self.scale;
            (self.scale, self.wheel) = (scale, wheel);
        }
        self
    }
}

/// The size in percent after the wheel turned by `delta`, and what is left
/// of the turn. `carried` is what was left of the turns before.
fn wheel_scale(scale: u16, carried: i32, delta: i32) -> (u16, i32) {
    let turned = carried.saturating_add(delta);
    let notches = turned / WHEEL_NOTCH;
    let next = i32::from(scale)
        .saturating_add(notches.saturating_mul(SCALE_STEP))
        .clamp(i32::from(OVERLAY_SCALE_MIN), i32::from(OVERLAY_SCALE_MAX));
    (next as u16, turned % WHEEL_NOTCH)
}

/// The DPI everything in the prompt is drawn at: the screen's, times the
/// size the user chose. Margins and snapping keep to the screen's DPI.
fn zoomed(dpi: u32, scale_pct: u16) -> u32 {
    let pct = u32::from(scale_pct.clamp(OVERLAY_SCALE_MIN, OVERLAY_SCALE_MAX));
    (dpi * pct + 50) / 100
}

/// A lower DPI to draw at when a prompt of `size`, drawn at `dpi`, does not
/// fit in `room`: a long warning at a large size is drawn smaller, never cut
/// off. `None` when it fits, or when it cannot be drawn any smaller.
fn shrunk(dpi: u32, size: (i32, i32), room: (i32, i32)) -> Option<u32> {
    if (size.0 <= room.0 && size.1 <= room.1) || dpi <= MIN_DRAW_DPI {
        return None;
    }
    let along = |size: i32, room: i32| {
        (i64::from(dpi) * i64::from(room.max(1)) / i64::from(size.max(1))) as u32
    };
    let lower = along(size.0, room.0).min(along(size.1, room.1));
    Some(lower.clamp(MIN_DRAW_DPI, dpi - 1))
}

struct PaintState {
    display: Cell<DisplayState>,
    /// The DPI the prompt is drawn at: the screen's times the chosen size.
    dpi: Cell<u32>,
    /// The DPI of the screen, for the margin and for snapping.
    screen_dpi: Cell<u32>,
    /// `None` while hidden.
    shown: Cell<Option<Shown>>,
    adjust: Cell<Option<Adjust>>,
    /// The window that is told where the prompt was dragged to.
    owner: Cell<HWND>,
}

/// The extended style of the window. Only while the user moves the prompt
/// does it take the mouse; it is never activated.
fn ex_style(interactive: bool) -> WINDOW_EX_STYLE {
    let fixed = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
    if interactive {
        fixed
    } else {
        fixed | WS_EX_TRANSPARENT
    }
}

/// Answer to `WM_NCHITTEST`.
fn hit_test(interactive: bool) -> u32 {
    if interactive {
        HTCLIENT
    } else {
        HTTRANSPARENT as u32
    }
}

/// Answer to `WM_MOUSEACTIVATE`: never activate; pass the click on only
/// while the prompt is being moved.
fn mouse_activate(interactive: bool) -> u32 {
    if interactive {
        MA_NOACTIVATE
    } else {
        MA_NOACTIVATEANDEAT
    }
}

unsafe fn set_interactive(hwnd: HWND, interactive: bool) {
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style(interactive).0 as isize);
    let _ = SetWindowPos(
        hwnd,
        HWND(0),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );
}

unsafe fn work_area() -> Option<RECT> {
    let mut work = RECT::default();
    SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some((&mut work as *mut RECT).cast()),
        Default::default(),
    )
    .ok()
    .map(|()| work)
}

/// Size the prompt may have in `work`: never wider than the space between
/// the margins.
fn fit(size: (i32, i32), work: RECT, margin: i32) -> (i32, i32) {
    (
        size.0.min(work.right - work.left - margin * 2).max(1),
        size.1.min(work.bottom - work.top).max(1),
    )
}

/// Show, move, repaint or hide the window for what is to be displayed now.
unsafe fn present(hwnd: HWND, state: &PaintState) {
    KillTimer(hwnd, TIMER).ok();
    let display = state.display.get();
    let screen_dpi = GetDpiForSystem().max(96);
    let adjust = state.adjust.get();
    // While it is adjusted the prompt has the size the wheel gave it, which
    // is saved a moment later.
    let scale_pct = adjust.map_or(display.overlay.scale_pct, |adjust| adjust.scale);
    let mut dpi = zoomed(screen_dpi, scale_pct);
    let Some(mut size) = measure(display, dpi) else {
        state.shown.set(None);
        let _ = ShowWindow(hwnd, SW_HIDE);
        return;
    };
    let Some(work) = work_area() else {
        return;
    };
    let margin = scale(MARGIN, screen_dpi);
    // Text does not scale exactly with the DPI, so this may take a few steps.
    let room = (work.right - work.left - margin * 2, work.bottom - work.top);
    for _ in 0..4 {
        let Some(lower) = shrunk(dpi, size, room) else {
            break;
        };
        let Some(smaller) = measure(display, lower) else {
            break;
        };
        (dpi, size) = (lower, smaller);
    }
    state.dpi.set(dpi);
    state.screen_dpi.set(screen_dpi);
    let px = |v| scale(v, dpi);
    let size = fit(size, work, margin);
    let at = adjust.map_or((display.overlay.x, display.overlay.y), |adjust| {
        adjust.place
    });
    let shown = Shown {
        size,
        corner: place(work, size, margin, at),
        radius: px(corner_radius(display)),
    };
    // Polling keeps the phase but moves its deadline: leave the window as it
    // is unless its size or place really changes.
    let before = state.shown.replace(Some(shown));
    if before != Some(shown) {
        if before.map(|before| (before.size, before.radius)) != Some((shown.size, shown.radius)) {
            let region =
                CreateRoundRectRgn(0, 0, size.0 + 1, size.1 + 1, shown.radius, shown.radius);
            if region.0 != 0 && SetWindowRgn(hwnd, region, true) == 0 {
                let _ = DeleteObject(region);
            }
        }
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            shown.corner.0,
            shown.corner.1,
            size.0,
            size.1,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        );
    }
    let _ = InvalidateRect(hwnd, None, false);
    if animated(display.selector.phase, elapsed(display.selector)) {
        SetTimer(hwnd, TIMER, FRAME_MS, None);
    }
}

/// Stop moving the prompt: it lets the mouse through again.
unsafe fn end_adjust(hwnd: HWND, state: &PaintState, notify: bool) {
    let Some(adjust) = state.adjust.take() else {
        return;
    };
    if adjust.grab.is_some() {
        let _ = ReleaseCapture();
    }
    KillTimer(hwnd, ADJUST_TIMER).ok();
    KillTimer(hwnd, SCALE_TIMER).ok();
    set_interactive(hwnd, false);
    let mut display = state.display.get();
    display.adjust = None;
    if adjust.unsaved {
        // The wheel had not come to rest yet: keep the size all the same.
        display.overlay.scale_pct = adjust.scale;
        post_scale(state, adjust.scale);
    }
    state.display.set(display);
    if notify {
        let _ = PostMessageW(
            state.owner.get(),
            WM_OVERLAY_ADJUST_ENDED,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Tell the owner, who saves it, the size the wheel gave the prompt.
unsafe fn post_scale(state: &PaintState, scale_pct: u16) {
    let _ = PostMessageW(
        state.owner.get(),
        WM_OVERLAY_SCALED,
        WPARAM(usize::from(scale_pct)),
        LPARAM(0),
    );
}

/// The wheel turned over the prompt while it is adjusted: resize it now,
/// and save the size once the wheel rests.
unsafe fn turn_wheel(hwnd: HWND, state: &PaintState, delta: i32) {
    let Some(before) = state.adjust.get() else {
        return;
    };
    let after = before.turn(delta, Instant::now());
    state.adjust.set(Some(after));
    if after.scale != before.scale {
        SetTimer(hwnd, SCALE_TIMER, SCALE_REST_MS, None);
        present(hwnd, state);
    }
}

/// The wheel has come to rest: have the size saved.
unsafe fn save_scale(hwnd: HWND, state: &PaintState) {
    KillTimer(hwnd, SCALE_TIMER).ok();
    let Some(mut adjust) = state.adjust.get() else {
        return;
    };
    if std::mem::take(&mut adjust.unsaved) {
        state.adjust.set(Some(adjust));
        post_scale(state, adjust.scale);
    }
}

unsafe fn cursor() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    GetCursorPos(&mut point).ok().map(|()| (point.x, point.y))
}

unsafe fn begin_drag(hwnd: HWND, state: &PaintState) {
    let (Some(mut adjust), Some(at)) = (state.adjust.get(), cursor()) else {
        return;
    };
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return;
    }
    adjust.grab = Some((at.0 - rect.left, at.1 - rect.top));
    state.adjust.set(Some(adjust));
    SetCapture(hwnd);
}

unsafe fn drag(hwnd: HWND, state: &PaintState) {
    let (Some(mut adjust), Some(at), Some(shown), Some(work)) =
        (state.adjust.get(), cursor(), state.shown.get(), work_area())
    else {
        return;
    };
    let Some(grab) = adjust.grab else {
        return;
    };
    let px = |v| scale(v, state.screen_dpi.get());
    let (at, snapped) = locate(
        work,
        shown.size,
        px(MARGIN),
        (at.0 - grab.0, at.1 - grab.1),
        px(SNAP),
    );
    adjust.place = at;
    state.adjust.set(Some(adjust));
    let mut display = state.display.get();
    display.adjust = Some(snapped.0 || snapped.1);
    state.display.set(display);
    present(hwnd, state);
}

/// The drag is over: keep the place and tell the owner, who saves it.
unsafe fn end_drag(hwnd: HWND, state: &PaintState) {
    let Some(mut adjust) = state.adjust.get() else {
        return;
    };
    if adjust.grab.take().is_none() {
        return;
    }
    adjust.deadline = Instant::now() + ADJUST_IDLE;
    // Cleared before the capture is released: releasing it comes back here.
    state.adjust.set(Some(adjust));
    let _ = ReleaseCapture();
    let mut display = state.display.get();
    display.adjust = Some(false);
    state.display.set(display);
    let _ = PostMessageW(
        state.owner.get(),
        WM_OVERLAY_MOVED,
        WPARAM(usize::from(adjust.place.0)),
        LPARAM(adjust.place.1 as isize),
    );
    present(hwnd, state);
}

pub(crate) struct OverlayWindow {
    hwnd: HWND,
    state: Box<PaintState>,
}

impl OverlayWindow {
    pub(crate) fn new(instance: HINSTANCE) -> windows::core::Result<Self> {
        let state = Box::new(PaintState {
            display: Cell::default(),
            dpi: Cell::new(96),
            screen_dpi: Cell::new(96),
            shown: Cell::new(None),
            adjust: Cell::new(None),
            owner: Cell::new(HWND(0)),
        });
        // SAFETY: called on the UI thread. The state allocation stays valid
        // until the window is destroyed in Drop.
        unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: CLASS,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                ex_style(false),
                CLASS,
                w!("Skydive + Dot Mic Bridge"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                instance,
                None,
            );
            if hwnd.0 == 0 {
                return Err(windows::core::Error::from_win32());
            }
            let overlay = Self { hwnd, state };
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&*overlay.state as *const PaintState) as isize,
            );
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 250, LWA_ALPHA)?;
            Ok(overlay)
        }
    }

    /// The window that is told where the prompt was dragged to
    /// ([`WM_OVERLAY_MOVED`]) and that adjusting ended by itself
    /// ([`WM_OVERLAY_ADJUST_ENDED`]).
    pub(crate) fn set_owner(&self, owner: HWND) {
        self.state.owner.set(owner);
    }

    /// Show what `selector` asks for. With `silent` (the lower button
    /// controls Skydive only) nothing the selector asks for is shown; only
    /// the prompt that the user is moving about is.
    pub(crate) fn sync(
        &self,
        selector: SelectorView,
        dry_run: bool,
        overlay: OverlaySettings,
        silent: bool,
    ) {
        let state = &*self.state;
        let mut current = DisplayState {
            selector,
            dry_run,
            overlay,
            adjust: state.display.get().adjust,
            silent,
        };
        // SAFETY: the overlay and its resources belong to the current UI thread.
        unsafe {
            if current.adjust.is_some() && !can_adjust(current) {
                // A real prompt comes first, at the place that is saved.
                end_adjust(self.hwnd, state, true);
                current.adjust = None;
            }
            if let Some(adjust) = state.adjust.get() {
                let before = state.display.get().overlay;
                state
                    .adjust
                    .set(Some(adjust.follow(before, overlay, Instant::now())));
            }
            if state.display.replace(current) == current {
                return;
            }
            present(self.hwnd, state);
        }
    }

    /// Let the user move the prompt with the mouse (`true`), or end that.
    /// Returns whether the prompt can be moved now: not while a real prompt
    /// is on screen.
    pub(crate) fn set_adjusting(&self, on: bool) -> bool {
        let state = &*self.state;
        // SAFETY: as in `sync`.
        unsafe {
            if !on {
                end_adjust(self.hwnd, state, false);
                present(self.hwnd, state);
                return false;
            }
            let mut display = state.display.get();
            if !can_adjust(display) {
                return false;
            }
            if state.adjust.get().is_none() {
                set_interactive(self.hwnd, true);
                SetTimer(self.hwnd, ADJUST_TIMER, 1_000, None);
            }
            // Asked for again while it is on (after a change of style): a
            // size that is still to be saved stays.
            let unsaved = state.adjust.get().filter(|adjust| adjust.unsaved);
            state.adjust.set(Some(Adjust {
                place: (display.overlay.x, display.overlay.y),
                grab: None,
                deadline: Instant::now() + ADJUST_IDLE,
                scale: unsaved.map_or(display.overlay.scale_pct, |adjust| adjust.scale),
                wheel: 0,
                unsaved: unsaved.is_some(),
            }));
            display.adjust = Some(false);
            state.display.set(display);
            present(self.hwnd, state);
            true
        }
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        // SAFETY: the last owner is on the window's UI thread.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn scale(value: i32, dpi: u32) -> i32 {
    (value * dpi as i32 + 48) / 96
}

fn elapsed(view: SelectorView) -> u64 {
    view.epoch
        .map_or(0, |epoch| epoch.elapsed().as_millis() as u64)
}

unsafe fn font(px_size: i32, weight: i32) -> HFONT {
    // Japanese text is set in the Japanese UI font throughout. With Segoe UI
    // the Japanese glyphs come from a linked font at another scale, and the
    // Latin words in between ("Skydive", "Dot") look too small beside them.
    let face = tr!(w!("Yu Gothic UI"), w!("Segoe UI"));
    CreateFontW(-px_size, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face)
}

unsafe fn text_width(dc: HDC, s: &str, px_size: i32, weight: i32) -> i32 {
    let font = font(px_size, weight);
    let previous = SelectObject(dc, font);
    let text: Vec<u16> = s.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &text, &mut size);
    SelectObject(dc, previous);
    let _ = DeleteObject(font);
    size.cx
}

/// Size of the picker without words, at 96 DPI: two symbol pills and the
/// time bar under them.
fn symbol_picker_size(style: OverlayStyle) -> (i32, i32) {
    let (_, (width, height)) = symbol_slots(style, 2);
    (width, height + ICON_BAR_GAP + ICON_BAR)
}

/// Window size in pixels for `state`, wide enough for its text in the
/// current language. `None` when nothing is shown.
unsafe fn measure(state: DisplayState, dpi: u32) -> Option<(i32, i32)> {
    let px = |v| scale(v, dpi);
    let style = state.overlay.style;
    match scene(state, 0)? {
        Scene::Picker { preview, .. } if style == OverlayStyle::Labels => {
            let dc = GetDC(HWND(0));
            let heading = text_width(dc, picker_heading(preview), px(12), 600);
            ReleaseDC(HWND(0), dc);
            Some((
                px(PICKER_WIDTH).max(heading + px(PAD) * 2),
                px(PICKER_HEIGHT),
            ))
        }
        Scene::Picker { .. } => {
            let (width, height) = symbol_picker_size(style);
            Some((px(width), px(height)))
        }
        Scene::Symbols(_) => {
            let (_, (width, height)) = symbol_slots(style, SYMBOL_TILES);
            Some((px(width), px(height)))
        }
        Scene::Card(_) => {
            // The wording can change while a phase lasts (the cancel window
            // of Dot): size for both ends so the card never jumps.
            let dc = GetDC(HWND(0));
            let mut width = px(MIN_CARD_WIDTH);
            let mut height = 0;
            for now_ms in [0, u64::MAX] {
                if let Some(card) = card(state, now_ms) {
                    let mut text = text_width(dc, &card.title, px(TITLE_PX), 600);
                    if let Some(detail) = &card.detail {
                        text = text.max(text_width(dc, detail, px(DETAIL_PX), 400));
                    }
                    width = width.max(px(TEXT_LEFT) + text + px(TEXT_RIGHT));
                    height = height.max(px(card.height()));
                }
            }
            ReleaseDC(HWND(0), dc);
            (height > 0).then_some((width, height))
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PaintState;
    let Some(state) = state.as_ref() else {
        return match message {
            WM_MOUSEACTIVATE => LRESULT(mouse_activate(false) as isize),
            WM_NCHITTEST => LRESULT(hit_test(false) as isize),
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        };
    };
    let adjust = state.adjust.get();
    let dragging = adjust.is_some_and(|adjust| adjust.grab.is_some());
    match message {
        WM_MOUSEACTIVATE => LRESULT(mouse_activate(adjust.is_some()) as isize),
        WM_NCHITTEST => LRESULT(hit_test(adjust.is_some()) as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR if adjust.is_some() => {
            SetCursor(LoadCursorW(None, IDC_SIZEALL).unwrap_or_default());
            LRESULT(1)
        }
        WM_LBUTTONDOWN if adjust.is_some() => {
            begin_drag(hwnd, state);
            LRESULT(0)
        }
        WM_MOUSEMOVE if dragging => {
            drag(hwnd, state);
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED if dragging => {
            end_drag(hwnd, state);
            LRESULT(0)
        }
        WM_MOUSEWHEEL if adjust.is_some() => {
            // The high word of `wparam` is the turn, signed.
            turn_wheel(hwnd, state, i32::from((wparam.0 >> 16) as u16 as i16));
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == SCALE_TIMER => {
            save_scale(hwnd, state);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == ADJUST_TIMER => {
            if adjust
                .is_some_and(|adjust| adjust.grab.is_none() && Instant::now() >= adjust.deadline)
            {
                end_adjust(hwnd, state, true);
                present(hwnd, state);
            } else if adjust.is_none() {
                KillTimer(hwnd, ADJUST_TIMER).ok();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER => {
            let view = state.display.get().selector;
            let now_ms = elapsed(view);
            if hides_at_deadline(view.phase)
                && view.phase.deadline().is_some_and(|due| now_ms >= due)
            {
                KillTimer(hwnd, TIMER).ok();
                state.shown.set(None);
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                if !animated(view.phase, now_ms) {
                    KillTimer(hwnd, TIMER).ok();
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            if dc.0 != 0 && GetClientRect(hwnd, &mut rect).is_ok() {
                let display = state.display.get();
                paint_buffered(
                    dc,
                    rect,
                    display,
                    state.dpi.get(),
                    elapsed(display.selector),
                );
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

unsafe fn paint_buffered(dc: HDC, rect: RECT, state: DisplayState, dpi: u32, now_ms: u64) {
    let mem = CreateCompatibleDC(dc);
    if mem.0 == 0 {
        draw(dc, rect, state, dpi, now_ms);
        return;
    }
    let bitmap = CreateCompatibleBitmap(dc, rect.right, rect.bottom);
    if bitmap.0 != 0 {
        let previous = SelectObject(mem, bitmap);
        draw(mem, rect, state, dpi, now_ms);
        let _ = BitBlt(dc, 0, 0, rect.right, rect.bottom, mem, 0, 0, SRCCOPY);
        SelectObject(mem, previous);
        let _ = DeleteObject(bitmap);
    } else {
        draw(dc, rect, state, dpi, now_ms);
    }
    let _ = DeleteDC(mem);
}

unsafe fn rounded(dc: HDC, rect: RECT, radius: i32, fill: COLORREF, edge: COLORREF) {
    framed(dc, rect, radius, fill, edge, 1);
}

/// A rounded shape whose outline is `width` pixels, drawn inside `rect`.
unsafe fn framed(dc: HDC, rect: RECT, radius: i32, fill: COLORREF, edge: COLORREF, width: i32) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(
        if width > 1 { PS_INSIDEFRAME } else { PS_SOLID },
        width,
        edge,
    );
    let old_brush = SelectObject(dc, brush);
    let old_pen = SelectObject(dc, pen);
    let _ = RoundRect(
        dc,
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
        radius,
        radius,
    );
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    let _ = DeleteObject(brush);
    let _ = DeleteObject(pen);
}

unsafe fn label(
    dc: HDC,
    s: &str,
    mut rect: RECT,
    px_size: i32,
    weight: i32,
    ink: COLORREF,
    center: bool,
) {
    let font = font(px_size, weight);
    let previous = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, ink);
    let mut text: Vec<u16> = s.encode_utf16().collect();
    DrawTextW(
        dc,
        &mut text,
        &mut rect,
        DT_SINGLELINE
            | DT_VCENTER
            | DT_NOPREFIX
            | DT_END_ELLIPSIS
            | if center { DT_CENTER } else { DT_LEFT },
    );
    SelectObject(dc, previous);
    let _ = DeleteObject(font);
}

/// A track with the part that is left, draining towards the left edge.
unsafe fn bar(dc: HDC, track: RECT, radius: i32, left_of: u64, total: u64, ink: COLORREF) {
    rounded(dc, track, radius, TRACK, TRACK);
    let fill = ((track.right - track.left) as u64 * left_of.min(total) / total.max(1)) as i32;
    if fill > 0 {
        rounded(
            dc,
            RECT {
                right: track.left + fill,
                ..track
            },
            radius,
            ink,
            ink,
        );
    }
}

/// Corner radius in pixels of a tile of `size`: a circle in the vertical
/// style, a rounded square otherwise.
fn tile_radius(style: OverlayStyle, size: (i32, i32), dpi: u32) -> f32 {
    let circle = size.0.min(size.1) as f32 / 2.0;
    if style == OverlayStyle::IconsVertical {
        circle
    } else {
        (scale(ICON_TILE_RADIUS, dpi) as f32).min(circle)
    }
}

/// A tile, anti-aliased, drawn onto the card.
unsafe fn draw_tile(dc: HDC, slot: RECT, dpi: u32, style: OverlayStyle, tile: &Tile) {
    let size = (slot.right - slot.left, slot.bottom - slot.top);
    if size.0 <= 0 || size.1 <= 0 {
        return;
    }
    let radius = tile_radius(style, size, dpi);
    let picture = tile
        .art
        .and_then(|art| artwork::sized(art, tile_reach(size, radius, tile)));
    let pixels = tile_pixels(
        size,
        radius,
        (dpi as f32 / 96.0).max(1.0),
        tile,
        picture.as_deref(),
        SURFACE,
    );
    // A COLORREF is 0x00BBGGRR; a 32-bit DIB pixel is 0x00RRGGBB.
    let data: Vec<u32> = pixels
        .iter()
        .map(|c| (c.0 & 0xff) << 16 | (c.0 & 0xff00) | (c.0 >> 16) & 0xff)
        .collect();
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.0,
            biHeight: -size.1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    SetDIBitsToDevice(
        dc,
        slot.left,
        slot.top,
        size.0 as u32,
        size.1 as u32,
        0,
        0,
        0,
        size.1 as u32,
        data.as_ptr().cast(),
        &info,
        DIB_RGB_COLORS,
    );
}

unsafe fn draw(dc: HDC, rect: RECT, state: DisplayState, dpi: u32, now_ms: u64) {
    let px = |v| scale(v, dpi);
    let r = |left, top, right, bottom| RECT {
        left,
        top: px(top),
        right,
        bottom: px(bottom),
    };
    let scaled = |slot: RECT| RECT {
        left: px(slot.left),
        top: px(slot.top),
        right: px(slot.right),
        bottom: px(slot.bottom),
    };
    let right = rect.right;
    let palette = Palette::of(state.overlay);
    let style = state.overlay.style;
    let bg = CreateSolidBrush(SURFACE);
    FillRect(dc, &rect, bg);
    let _ = DeleteObject(bg);
    let radius = px(corner_radius(state));
    let frame = |edge: COLORREF, width: i32| framed(dc, rect, radius, SURFACE, edge, width);
    let card = match scene(state, now_ms) {
        None => {
            frame(EDGE, 1);
            return;
        }
        Some(Scene::Picker {
            elapsed_ms,
            beat_ms,
            order,
            preview,
        }) => {
            let beat = u64::from(beat_ms).max(1);
            let colors = picker_colors(&palette, order, beat_ms, elapsed_ms);
            // While it is dragged, the frame turns white where it settles.
            frame(
                if state.adjust == Some(true) {
                    TEXT
                } else {
                    colors.frame
                },
                px(2),
            );
            let left_of = beat * 2 - elapsed_ms.min(beat * 2);
            if style == OverlayStyle::Labels {
                label(
                    dc,
                    picker_heading(preview),
                    r(px(PAD), 8, right - px(PAD), 34),
                    px(12),
                    600,
                    SUBTLE,
                    false,
                );
                let width = (right - px(PAD) * 2 - px(8)) / 2;
                for (index, choice) in choices(order).into_iter().enumerate() {
                    let left = px(PAD) + index as i32 * (width + px(8));
                    let pill = r(left, 38, left + width, 78);
                    let PillColors {
                        fill, edge, ink, ..
                    } = colors.pills[index];
                    rounded(dc, pill, px(19), fill, edge);
                    label(dc, choice_name(choice), pill, px(16), 600, ink, true);
                }
                bar(
                    dc,
                    r(px(PAD), 90, right - px(PAD), 94),
                    px(4),
                    left_of,
                    beat * 2,
                    colors.frame,
                );
            } else {
                let (slots, (_, height)) = symbol_slots(style, 2);
                for (index, choice) in choices(order).into_iter().enumerate() {
                    let tile = choice_tile(choice, choice == colors.lit);
                    draw_tile(dc, scaled(slots[index]), dpi, style, &tile);
                }
                // The bar runs under the pills, as wide as they are.
                let (first, last) = (slots[0], slots[1]);
                let top = height - (first.top) + ICON_BAR_GAP;
                bar(
                    dc,
                    scaled(RECT {
                        left: first.left + 2,
                        top,
                        right: last.right - 2,
                        bottom: top + ICON_BAR,
                    }),
                    px(ICON_BAR),
                    left_of,
                    beat * 2,
                    colors.frame,
                );
            }
            return;
        }
        Some(Scene::Symbols(symbols)) => {
            if symbols.in_progress {
                frame(palette.dots.main, px(2));
            } else {
                frame(EDGE, 1);
            }
            let (slots, _) = symbol_slots(style, SYMBOL_TILES);
            let mut slots = slots.into_iter();
            // Whose mark it is: the Dot picture, lit.
            if let Some(slot) = slots.next() {
                let tile = choice_tile(Choice::Dots, true);
                draw_tile(dc, scaled(slot), dpi, style, &tile);
            }
            if let Some(slot) = slots.next() {
                let tile = status_tile(symbols.state, symbols.tone.color(&palette));
                draw_tile(dc, scaled(slot), dpi, style, &tile);
            }
            return;
        }
        Some(Scene::Card(card)) => card,
    };
    if card.dots {
        frame(palette.dots.main, px(2));
    } else {
        frame(EDGE, 1);
    }
    let tone = card.tone.color(&palette);
    let Some(detail) = &card.detail else {
        // One line: a centred confirmation.
        let text = format!("✓  {}", card.title);
        label(
            dc,
            &text,
            r(px(PAD), 0, right - px(PAD), 48),
            px(16),
            600,
            tone,
            true,
        );
        return;
    };
    let dot = CreateSolidBrush(tone);
    let pen = CreatePen(PS_SOLID, 1, tone);
    let old_brush = SelectObject(dc, dot);
    let old_pen = SelectObject(dc, pen);
    let _ = Ellipse(dc, px(PAD), px(19), px(PAD + 10), px(29));
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    let _ = DeleteObject(dot);
    let _ = DeleteObject(pen);
    label(
        dc,
        &card.title,
        r(px(TEXT_LEFT), 10, right - px(TEXT_RIGHT - 6), 38),
        px(TITLE_PX),
        600,
        TEXT,
        false,
    );
    label(
        dc,
        detail,
        r(px(TEXT_LEFT), 36, right - px(TEXT_RIGHT - 6), 56),
        px(DETAIL_PX),
        400,
        SUBTLE,
        false,
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    use smb_core::config::{SelectorOrder, DEFAULT_DOTS_COLOR, DEFAULT_SKYDIVE_COLOR};
    use smb_core::i18n::{with_language, Language};

    const STYLES: [OverlayStyle; 3] = [
        OverlayStyle::Labels,
        OverlayStyle::Icons,
        OverlayStyle::IconsVertical,
    ];

    fn state(phase: SelectorPhase) -> DisplayState {
        styled(phase, OverlayStyle::Labels)
    }

    fn styled(phase: SelectorPhase, style: OverlayStyle) -> DisplayState {
        DisplayState {
            selector: SelectorView { phase, epoch: None },
            dry_run: false,
            overlay: OverlaySettings {
                style,
                ..OverlaySettings::default()
            },
            adjust: None,
            silent: false,
        }
    }

    /// The prompt while the user moves it about.
    fn adjusting(style: OverlayStyle, settled: bool) -> DisplayState {
        DisplayState {
            adjust: Some(settled),
            ..styled(SelectorPhase::Idle, style)
        }
    }

    /// The settings of the style with names, with the shipped colours. The
    /// colours can only be chosen in that style, so the tests about colours
    /// start from here and not from the default style.
    fn named() -> OverlaySettings {
        OverlaySettings {
            style: OverlayStyle::Labels,
            ..OverlaySettings::default()
        }
    }

    fn default_palette() -> Palette {
        Palette::of(named())
    }

    /// Every phase that shows something, with the time at which it is drawn.
    fn samples() -> Vec<(&'static str, SelectorPhase, u64)> {
        let picker = |order, preview| SelectorPhase::Selecting {
            started_ms: 0,
            beat_ms: 900,
            order,
            preview,
        };
        let listening = |submit| SelectorPhase::DotsListening {
            started_ms: 0,
            expires_ms: 300_000,
            delay_ms: 400,
            submit,
            undo_ms: 1_500,
        };
        let notice = |notice| SelectorPhase::Notice {
            until_ms: 3_000,
            notice,
        };
        vec![
            (
                "picker-1-skydive-lit",
                picker(SelectorOrder::SkydiveFirst, false),
                300,
            ),
            (
                "picker-2-dots-lit",
                picker(SelectorOrder::SkydiveFirst, false),
                1_200,
            ),
            (
                "picker-dots-first-1-dots-lit",
                picker(SelectorOrder::DotsFirst, false),
                300,
            ),
            (
                "picker-dots-first-2-skydive-lit",
                picker(SelectorOrder::DotsFirst, false),
                1_200,
            ),
            (
                "picker-preview",
                picker(SelectorOrder::SkydiveFirst, true),
                450,
            ),
            (
                "dots-opening",
                SelectorPhase::DotsOpening {
                    started_ms: 0,
                    due_ms: 80,
                    timeout_ms: 2_500,
                    undo: true,
                },
                40,
            ),
            (
                "dots-starting",
                SelectorPhase::DotsStarting {
                    started_ms: 0,
                    due_ms: 80,
                    timeout_ms: 1_500,
                    undo: true,
                },
                40,
            ),
            ("dots-listening-undo", listening(true), 500),
            ("dots-listening-send", listening(true), 5_000),
            ("dots-listening-keep", listening(false), 5_000),
            (
                "dots-cancelling",
                SelectorPhase::DotsCancelling {
                    due_ms: 80,
                    timeout_ms: 2_500,
                },
                0,
            ),
            (
                "dots-pending",
                SelectorPhase::DotsPending {
                    due_ms: 80,
                    timeout_ms: 4_000,
                },
                0,
            ),
            (
                "dots-sent",
                SelectorPhase::DotsSubmitted {
                    until_ms: 700,
                    submitted: true,
                },
                0,
            ),
            ("notice-cancelled", notice(Notice::Cancelled), 0),
            ("notice-discarded", notice(Notice::DotsDiscarded), 0),
            ("notice-text-kept", notice(Notice::DotsStoppedTextKept), 0),
            ("notice-mic-busy", notice(Notice::MicBusy), 0),
            ("notice-no-chatgpt", notice(Notice::DotsUnavailable), 0),
            ("notice-dots-ended", notice(Notice::DotsEnded), 0),
            ("notice-skydive-busy", notice(Notice::SkydiveBusy), 0),
            ("notice-dot-not-opened", notice(Notice::DotNotOpened), 0),
            ("notice-dots-not-sent", notice(Notice::DotsNotSent), 0),
        ]
    }

    fn is_japanese(c: char) -> bool {
        matches!(c, '\u{3000}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}')
    }

    #[test]
    fn every_card_is_worded_in_both_languages() {
        for (name, phase, now_ms) in samples() {
            let Some(ja) = card(state(phase), now_ms) else {
                assert!(matches!(phase, SelectorPhase::Selecting { .. }), "{name}");
                continue;
            };
            let en = with_language(Language::En, || card(state(phase), now_ms)).unwrap();
            assert_eq!(ja.tone, en.tone, "{name}");
            assert!(ja.title.chars().any(is_japanese), "{name}: {}", ja.title);
            for text in [Some(&en.title), en.detail.as_ref()].into_iter().flatten() {
                assert!(!text.chars().any(is_japanese), "{name}: {text}");
                assert!(!text.contains("Codex"), "{name}: {text}");
            }
        }
        for heading in [Some(false), Some(true), None] {
            let ja = picker_heading(heading);
            let en = with_language(Language::En, || picker_heading(heading));
            assert!(ja.chars().any(is_japanese), "{ja}");
            assert!(!en.chars().any(is_japanese), "{en}");
        }
    }

    #[test]
    fn the_shipped_colours_look_exactly_as_they_did_before_they_could_be_chosen() {
        let palette = default_palette();
        let (skydive, dots) = (palette.skydive, palette.dots);
        assert_eq!(skydive.main, color(64, 156, 255));
        assert_eq!(dots.main, color(62, 224, 160));
        assert_eq!(skydive.main, rgb(DEFAULT_SKYDIVE_COLOR));
        assert_eq!(dots.main, rgb(DEFAULT_DOTS_COLOR));
        // Told apart by brightness too, not by hue alone.
        assert!(contrast(skydive.main, dots.main) >= 1.5);
        for own in [skydive, dots] {
            assert_eq!(own.mark, own.main);
            assert_eq!(own.ink, ON_ACCENT);
            assert_eq!(own.dim_fill, blend(own.main, TRACK, 12));
            assert_eq!(own.dim_edge, blend(own.main, TRACK, 55));
            assert_eq!(own.dim_ink, SUBTLE);
            // Neither stands for anything else on these cards.
            for other in [LIVE, WARN, QUIET] {
                assert_ne!(own.main, other);
            }
        }
    }

    /// One side beside the Dot colour the application ships with.
    fn alone(chosen: Rgb) -> Side {
        side(chosen, DEFAULT_DOTS_COLOR)
    }

    /// What every derived colour has to hold, whatever the main colour and
    /// the colour of the other side are.
    fn assert_readable(chosen: Rgb, other: Rgb) {
        let own = side(chosen, other);
        let partner = side(other, chosen);
        let at = |what: &str, ratio: f64| format!("{chosen:?} beside {other:?} {what}: {ratio:.2}");
        // The name or symbol on the lit pill (WCAG AA for text).
        let ratio = contrast(own.ink, own.main);
        assert!(ratio >= TEXT_CONTRAST, "{}", at("ink on lit pill", ratio));
        assert!([ON_ACCENT, TEXT, BLACK].contains(&own.ink), "{chosen:?}");
        // The frame, the bar and the lit pill against the dark card (WCAG
        // 1.4.11 for shapes).
        let ratio = contrast(own.main, SURFACE);
        assert!(ratio >= SHAPE_CONTRAST, "{}", at("main on card", ratio));
        // The lit pill against the unlit pill beside it, both ways round:
        // which side is lit is never a matter of hue alone.
        let ratio = contrast(own.main, partner.dim_fill);
        assert!(ratio >= LIT_CONTRAST, "{}", at("lit against unlit", ratio));
        let ratio = contrast(partner.main, own.dim_fill);
        assert!(ratio >= LIT_CONTRAST, "{}", at("unlit against lit", ratio));
        // The unlit pill takes on its own colour as far as that allows.
        assert!(
            DIM_TINTS
                .iter()
                .any(|&tint| own.dim_fill == blend(own.main, TRACK, tint)),
            "{chosen:?}"
        );
        // The name on the unlit pill.
        let ratio = contrast(own.dim_ink, own.dim_fill);
        assert!(
            ratio >= TEXT_CONTRAST,
            "{}",
            at("name on unlit pill", ratio)
        );
        // Words and the status dot on the card, the status symbol on its
        // track, and the Dot symbol of a status card on the unlit fill.
        let ratio = contrast(own.mark, SURFACE);
        assert!(ratio >= TEXT_CONTRAST, "{}", at("mark on card", ratio));
        let ratio = contrast(own.mark, TRACK);
        assert!(ratio >= SHAPE_CONTRAST, "{}", at("mark on track", ratio));
        let ratio = contrast(own.mark, own.dim_fill);
        assert!(ratio >= SHAPE_CONTRAST, "{}", at("mark on unlit", ratio));
        assert!(luminance(own.mark) >= luminance(own.main), "{chosen:?}");
        // The unlit pill stays a quiet, dark shape.
        assert!(contrast(own.dim_fill, SURFACE) < 2.5, "{chosen:?}");
        assert!(luminance(own.dim_edge) <= luminance(own.main), "{chosen:?}");
        // A colour that already stands out on the dark card is used as
        // chosen, whatever the other side is.
        let asked = rgb(chosen);
        assert_eq!(own.main, alone(chosen).main, "{chosen:?}");
        if contrast(asked, SURFACE) >= SHAPE_CONTRAST {
            assert_eq!(own.main, asked, "{chosen:?}");
        } else {
            // Otherwise it is only ever made lighter, never another hue,
            // and no lighter than it takes.
            assert!(luminance(own.main) > luminance(asked), "{chosen:?}");
            assert!(contrast(own.main, SURFACE) < 6.0, "{chosen:?}");
        }
    }

    #[test]
    fn every_main_colour_gives_readable_names_symbols_frames_and_bars() {
        // 18 levels per channel: 5,832 colours, black and white included.
        let levels: Vec<u8> = (0..=255).step_by(15).collect();
        assert_eq!((levels[0], levels[levels.len() - 1]), (0, 255));
        // Beside: the brightest and the darkest, a pale and a deep colour,
        // the two that ship, and itself.
        let partners = [
            Rgb(255, 255, 255),
            Rgb(0, 0, 0),
            Rgb(255, 255, 0),
            Rgb(0, 0, 255),
            DEFAULT_SKYDIVE_COLOR,
            DEFAULT_DOTS_COLOR,
        ];
        for &red in &levels {
            for &green in &levels {
                for &blue in &levels {
                    let chosen = Rgb(red, green, blue);
                    assert_readable(chosen, chosen);
                    for other in partners {
                        assert_readable(chosen, other);
                    }
                }
            }
        }
        // And the awkward ones by name: the card's own colours, pure
        // primaries, mid greys around the point where dark and light ink
        // are equally good, and the fixed status colours.
        for chosen in [
            Rgb(24, 30, 44),
            Rgb(48, 58, 80),
            Rgb(10, 16, 28),
            Rgb(255, 0, 0),
            Rgb(0, 255, 0),
            Rgb(0, 0, 255),
            Rgb(255, 255, 0),
            Rgb(118, 118, 118),
            Rgb(119, 119, 119),
            Rgb(127, 127, 127),
            Rgb(255, 92, 102),
            Rgb(255, 190, 77),
            DEFAULT_SKYDIVE_COLOR,
            DEFAULT_DOTS_COLOR,
        ] {
            for other in partners {
                assert_readable(chosen, other);
            }
        }
        // What is really drawn: the two pills of the picker, on either beat
        // and in either order, for the pairs that are hardest to tell apart.
        for (skydive_color, dots_color) in [
            (Rgb(0, 0, 255), Rgb(255, 255, 255)),
            (Rgb(255, 255, 255), Rgb(0, 0, 255)),
            (Rgb(140, 0, 200), Rgb(255, 255, 0)),
            (Rgb(0, 0, 0), Rgb(255, 255, 255)),
            (Rgb(0, 0, 0), Rgb(0, 0, 0)),
            (Rgb(255, 255, 255), Rgb(255, 255, 255)),
            (DEFAULT_SKYDIVE_COLOR, DEFAULT_DOTS_COLOR),
        ] {
            let palette = Palette::of(OverlaySettings {
                skydive_color,
                dots_color,
                ..named()
            });
            for order in [SelectorOrder::SkydiveFirst, SelectorOrder::DotsFirst] {
                for (beat, lit) in [(0, 0), (900, 1)] {
                    let colors = picker_colors(&palette, order, 900, beat);
                    let ratio = contrast(colors.pills[lit].fill, colors.pills[1 - lit].fill);
                    assert!(
                        ratio >= LIT_CONTRAST,
                        "{skydive_color:?} {dots_color:?} {order:?} beat {lit}: {ratio:.2}"
                    );
                    let ratio = contrast(colors.pills[lit].fill, SURFACE);
                    assert!(ratio >= SHAPE_CONTRAST, "{skydive_color:?} {dots_color:?}");
                }
            }
        }
        // A pale side beside a deep one: the pale side's unlit pill gives up
        // its tint, so the deep one can stay as deep as it was chosen.
        let pale = side(Rgb(255, 255, 255), Rgb(0, 0, 255));
        assert_ne!(pale.dim_fill, blend(pale.main, TRACK, 12));
        assert_eq!(side(Rgb(0, 0, 255), Rgb(255, 255, 255)).ink, TEXT);
        // Dark ink where it reads, light ink on a deep colour.
        assert_eq!(alone(Rgb(255, 220, 0)).ink, ON_ACCENT);
        assert_eq!(alone(Rgb(0, 0, 255)).ink, TEXT);
        assert_eq!(alone(Rgb(140, 0, 200)).ink, TEXT);
        assert_eq!(alone(Rgb(200, 30, 45)).ink, TEXT);
        // A deep colour that already stands out is kept as chosen; only
        // what is drawn thin on the card is lighter.
        let deep = alone(Rgb(220, 40, 60));
        assert_eq!(deep.main, rgb(Rgb(220, 40, 60)));
        assert_eq!(deep.ink, TEXT);
        assert!(luminance(deep.mark) > luminance(deep.main));
        // Too dark to see on the card: shown lighter.
        assert_ne!(alone(Rgb(0, 0, 0)).main, BLACK);
        assert_eq!(alone(Rgb(255, 255, 255)).main, TEXT);
    }

    #[test]
    fn the_frame_the_bar_and_the_lit_pill_follow_the_side_that_is_lit() {
        let custom = Palette::of(OverlaySettings {
            skydive_color: Rgb(255, 136, 0),
            dots_color: Rgb(170, 90, 255),
            ..named()
        });
        for palette in [default_palette(), custom] {
            for (order, first, second) in [
                (SelectorOrder::SkydiveFirst, Choice::Skydive, Choice::Dots),
                (SelectorOrder::DotsFirst, Choice::Dots, Choice::Skydive),
            ] {
                for (elapsed, lit, lit_index) in [
                    (0, first, 0),
                    (899, first, 0),
                    (900, second, 1),
                    (1_799, second, 1),
                    // The last frame before the picker closes.
                    (1_800, second, 1),
                ] {
                    let colors = picker_colors(&palette, order, 900, elapsed);
                    assert_eq!(colors.lit, lit, "{order:?} at {elapsed}");
                    let (own, other) = (
                        palette.side(lit),
                        palette.side(if lit == Choice::Skydive {
                            Choice::Dots
                        } else {
                            Choice::Skydive
                        }),
                    );
                    assert_eq!(colors.frame, own.main);
                    let (on, off) = (colors.pills[lit_index], colors.pills[1 - lit_index]);
                    assert_eq!((on.fill, on.edge), (own.main, own.main));
                    assert_eq!(on.ink, own.ink);
                    // The other side keeps a hint of its own colour, never
                    // the colour of the lit side.
                    assert_eq!((off.fill, off.edge), (other.dim_fill, other.dim_edge));
                    assert_eq!(off.ink, other.dim_ink);
                    assert!(contrast(off.ink, off.fill) >= TEXT_CONTRAST);
                    assert_ne!(off.fill, own.main);
                    assert_ne!(off.edge, own.main);
                }
            }
        }
        assert_eq!(blend(LIVE, TRACK, 100), LIVE);
        assert_eq!(blend(LIVE, TRACK, 0), TRACK);
    }

    #[test]
    fn a_dots_session_is_framed_in_the_dots_colour_and_notices_are_not() {
        let palette = Palette::of(OverlaySettings {
            dots_color: Rgb(170, 90, 255),
            ..named()
        });
        for (name, phase, now_ms) in samples() {
            let Some(card) = card(state(phase), now_ms) else {
                continue;
            };
            let in_progress = matches!(
                phase,
                SelectorPhase::DotsOpening { .. }
                    | SelectorPhase::DotsStarting { .. }
                    | SelectorPhase::DotsListening { .. }
                    | SelectorPhase::DotsPending { .. }
            );
            assert_eq!(card.dots, in_progress, "{name}");
            // The live microphone keeps its red dot inside the Dot frame.
            if matches!(phase, SelectorPhase::DotsListening { .. }) {
                assert_eq!(card.tone, Tone::Live, "{name}");
                assert_eq!(card.tone.color(&palette), LIVE);
            }
            if matches!(
                phase,
                SelectorPhase::DotsOpening { .. }
                    | SelectorPhase::DotsStarting { .. }
                    | SelectorPhase::DotsPending { .. }
            ) {
                // The dot follows the Dot colour the user chose.
                assert_eq!(card.tone.color(&palette), palette.dots.mark, "{name}");
                assert_ne!(palette.dots.main, default_palette().dots.main);
            }
            // The wordless form frames the same phases.
            for style in [OverlayStyle::Icons, OverlayStyle::IconsVertical] {
                if let Some(symbols) = symbols(styled(phase, style)) {
                    assert_eq!(symbols.in_progress, in_progress, "{name}");
                    assert_eq!(symbols.tone, card.tone, "{name}");
                }
            }
        }
    }

    #[test]
    fn the_notices_say_what_did_not_start_and_why() {
        let notice = |notice| {
            card(
                state(SelectorPhase::Notice {
                    until_ms: 3_000,
                    notice,
                }),
                0,
            )
            .unwrap()
        };
        let busy = notice(Notice::MicBusy);
        assert_eq!(busy.title, "開始しませんでした");
        assert_eq!(busy.detail.as_deref(), Some("Skydive がマイクを使用中です"));
        let closed = with_language(Language::En, || notice(Notice::DotsUnavailable));
        assert_eq!(closed.title, "Can't start Dot");
        assert_eq!(closed.detail.as_deref(), Some("Open the ChatGPT app first"));
        assert_eq!((busy.tone, closed.tone), (Tone::Warn, Tone::Warn));
        let unopened = notice(Notice::DotNotOpened);
        assert_eq!(unopened.title, "Dot を開けませんでした");
        assert_eq!(unopened.tone, Tone::Warn);
        let unsent = with_language(Language::En, || notice(Notice::DotsNotSent));
        assert_eq!(unsent.title, "Nothing was sent");
    }

    #[test]
    fn the_cancel_window_of_dots_changes_what_the_next_press_is_said_to_do() {
        let phase = SelectorPhase::DotsListening {
            started_ms: 1_000,
            expires_ms: 300_000,
            delay_ms: 400,
            submit: true,
            undo_ms: 1_500,
        };
        let detail = |now_ms| card(state(phase), now_ms).unwrap().detail.unwrap();
        assert_eq!(detail(2_499), "いま押すと取り消し（送信しません）");
        assert_eq!(detail(2_500), "もう1回押すと終了して送信");
        assert!(animated(phase, 2_499));
        assert!(!animated(phase, 2_500));
        assert!(!hides_at_deadline(phase));
    }

    #[test]
    fn the_symbol_styles_drop_the_words_except_where_the_user_has_to_read_why() {
        let warnings = [
            Notice::DotsStoppedTextKept,
            Notice::MicBusy,
            Notice::DotsUnavailable,
            Notice::DotsEnded,
            Notice::SkydiveBusy,
            Notice::DotNotOpened,
            Notice::DotsNotSent,
        ];
        for style in STYLES {
            for (name, phase, now_ms) in samples() {
                let shown = scene(styled(phase, style), now_ms).unwrap_or_else(|| panic!("{name}"));
                let explains = matches!(
                    phase,
                    SelectorPhase::Notice { notice, .. } if warnings.contains(&notice)
                );
                match shown {
                    Scene::Picker { .. } => {
                        assert!(matches!(phase, SelectorPhase::Selecting { .. }), "{name}")
                    }
                    // With names: every status is a card with words.
                    Scene::Card(_) => assert!(style == OverlayStyle::Labels || explains, "{name}"),
                    Scene::Symbols(symbols) => {
                        assert_ne!(style, OverlayStyle::Labels, "{name}");
                        assert!(!explains, "{name}");
                        // Never a mark on its own: the Dot picture stands
                        // beside it, also once Dot is done or cancelled.
                        let (_, two_tiles) = symbol_slots(style, 2);
                        // SAFETY: a status without words measures no text.
                        let size = unsafe { measure(styled(phase, style), 96) };
                        assert_eq!(size, Some(two_tiles), "{name}");
                        // The live microphone is always the red "live" mark.
                        assert_eq!(
                            symbols.state == Glyph::Live,
                            matches!(phase, SelectorPhase::DotsListening { .. }),
                            "{name}"
                        );
                    }
                }
            }
            // A dry run says that it is one, in words, in every style.
            let mut dry = styled(
                SelectorPhase::DotsListening {
                    started_ms: 0,
                    expires_ms: 300_000,
                    delay_ms: 400,
                    submit: true,
                    undo_ms: 0,
                },
                style,
            );
            dry.dry_run = true;
            assert!(matches!(scene(dry, 0), Some(Scene::Card(_))), "{style:?}");
            // Nothing is shown while idle, and the picker while it is moved.
            assert_eq!(scene(styled(SelectorPhase::Idle, style), 0), None);
            assert!(matches!(
                scene(adjusting(style, false), 0),
                Some(Scene::Picker { preview: None, .. })
            ));
        }
    }

    #[test]
    fn cards_are_sized_for_their_text_and_stay_within_a_small_screen() {
        for language in [Language::Ja, Language::En] {
            for style in STYLES {
                for (name, phase, _) in samples() {
                    for dpi in [96, 144] {
                        // SAFETY: measures text on the screen DC; no window is created.
                        let (width, height) = with_language(language, || unsafe {
                            measure(styled(phase, style), dpi)
                        })
                        .unwrap_or_else(|| panic!("{name}"));
                        // 1280 px wide screens at 100%, 1920 px at 150%.
                        assert!(width <= scale(560, dpi), "{name} {language:?}: {width}");
                        let words = matches!(scene(styled(phase, style), 0), Some(Scene::Card(_)))
                            || style == OverlayStyle::Labels;
                        let tall = !words && style == OverlayStyle::IconsVertical;
                        let limit = if tall { 170 } else { 140 };
                        assert!(height <= scale(limit, dpi), "{name} {style:?}: {height}");
                        if words {
                            assert!(width >= scale(MIN_CARD_WIDTH, dpi), "{name}: {width}");
                            assert!(height >= scale(48, dpi), "{name}: {height}");
                        } else if style == OverlayStyle::IconsVertical {
                            // A slim capsule for the edge of the screen.
                            assert_eq!(width, scale(84, dpi), "{name}");
                            assert!(height >= width, "{name}");
                        } else {
                            assert!(width <= scale(158, dpi), "{name}: {width}");
                            assert!(height <= scale(102, dpi), "{name}: {height}");
                        }
                    }
                }
            }
        }
        // SAFETY: as above.
        unsafe {
            assert_eq!(measure(state(SelectorPhase::Idle), 96), None);
            assert_eq!(
                measure(adjusting(OverlayStyle::Icons, false), 96),
                Some((158, 102))
            );
            assert_eq!(
                measure(adjusting(OverlayStyle::IconsVertical, false), 96),
                Some((84, 168))
            );
            assert_eq!(
                measure(adjusting(OverlayStyle::Labels, false), 96),
                Some((PICKER_WIDTH, PICKER_HEIGHT))
            );
        }
    }

    /// Pixels between the ink of `art`, lit in a round tile of `side`, and
    /// the inside of the tile's ring.
    fn round_tile_clearance(art: Art, side: i32, scale: f32) -> f32 {
        let choice = if art == Art::Dot {
            Choice::Dots
        } else {
            Choice::Skydive
        };
        let tile = choice_tile(choice, true);
        let radius = side as f32 / 2.0;
        let picture =
            artwork::sized(art, tile_reach((side, side), radius, &tile)).expect("built in");
        let from = (side - picture.side() as i32) / 2;
        let mut farthest = 0.0f32;
        for y in 0..picture.side() {
            for x in 0..picture.side() {
                if picture.at(x, y)[3] >= 128 {
                    let p = (
                        (from + x as i32) as f32 + 0.5 - radius,
                        (from + y as i32) as f32 + 0.5 - radius,
                    );
                    farthest = farthest.max(p.0.hypot(p.1));
                }
            }
        }
        radius - tile.ring_width * scale - farthest
    }

    #[test]
    fn a_picture_in_a_round_tile_keeps_clear_of_the_ring_at_every_size() {
        // The tile at the smallest size the wheel reaches, as shipped, and
        // at the largest.
        for (side, scale) in [(42, 1.0), (60, 1.0), (120, 2.0)] {
            for art in [Art::Skydive, Art::Dot] {
                let clear = round_tile_clearance(art, side, scale);
                // A visible band of the spotlight all the way round.
                assert!(clear >= side as f32 * 0.05, "{art:?} at {side}: {clear:.2}");
            }
        }
    }

    #[test]
    fn symbol_pills_never_overlap_and_stay_inside_the_prompt() {
        for style in [OverlayStyle::Icons, OverlayStyle::IconsVertical] {
            for count in [1, 2] {
                let (slots, (width, height)) = symbol_slots(style, count);
                assert_eq!(slots.len(), count as usize);
                for slot in &slots {
                    assert!(slot.left >= 12 && slot.top >= 12, "{style:?}");
                    assert!(slot.right <= width - 12 && slot.bottom <= height - 12);
                }
                if let [first, second] = slots[..] {
                    assert!(first.right <= second.left || first.bottom <= second.top);
                }
            }
            let (width, height) = symbol_picker_size(style);
            assert_eq!(
                width > height,
                style == OverlayStyle::Icons,
                "{style:?}: {width}x{height}"
            );
        }
        assert_eq!(
            corner_radius(adjusting(OverlayStyle::IconsVertical, false)),
            CAPSULE_RADIUS
        );
        // The capsule runs round the circles in it at an even distance.
        assert_eq!(CAPSULE_RADIUS, ICON_TILE / 2 + 12);
        assert_eq!(corner_radius(adjusting(OverlayStyle::Icons, false)), RADIUS);
        // A card with words is never squeezed into the capsule's corners.
        let warning = styled(
            SelectorPhase::Notice {
                until_ms: 3_000,
                notice: Notice::MicBusy,
            },
            OverlayStyle::IconsVertical,
        );
        assert_eq!(corner_radius(warning), RADIUS);
    }

    /// Share of the symbol's square that is inked, and the box the ink keeps
    /// to, sampled on a fine grid.
    fn footprint(glyph: Glyph) -> (f32, f32) {
        let (mut inked, mut reach) = (0u32, 0.0f32);
        let steps = 200;
        for row in 0..steps {
            for column in 0..steps {
                let p = (
                    (column as f32 + 0.5) / steps as f32 * 2.4 - 1.2,
                    (row as f32 + 0.5) / steps as f32 * 2.4 - 1.2,
                );
                if glyph.distance(p) < 0.0 {
                    inked += 1;
                    reach = reach.max(p.0.abs()).max(p.1.abs());
                }
            }
        }
        (inked as f32 / (steps * steps) as f32 * 1.44, reach)
    }

    #[test]
    fn every_symbol_is_a_solid_mark_inside_its_square() {
        let all = [
            Glyph::Skydive,
            Glyph::Dots,
            Glyph::Live,
            Glyph::Wait,
            Glyph::Done,
            Glyph::Cancel,
        ];
        for glyph in all {
            let (share, reach) = footprint(glyph);
            // Enough ink to read at a glance, and never a filled block.
            assert!((0.06..0.45).contains(&share), "{glyph:?}: {share}");
            assert!(reach <= 1.0, "{glyph:?} reaches {reach}");
            assert!(reach >= 0.55, "{glyph:?} only reaches {reach}");
        }
        // The two sides are different shapes, not one shape in two colours:
        // they disagree over a good part of the square.
        let mut differ = 0;
        let steps = 60;
        for row in 0..steps {
            for column in 0..steps {
                let p = (
                    (column as f32 + 0.5) / steps as f32 * 2.0 - 1.0,
                    (row as f32 + 0.5) / steps as f32 * 2.0 - 1.0,
                );
                differ += u32::from(
                    (Glyph::Skydive.distance(p) < 0.0) != (Glyph::Dots.distance(p) < 0.0),
                );
            }
        }
        assert!(differ > steps * steps / 6, "{differ}");
        // The lattice of Dot is nine separate dots.
        assert!(Glyph::Dots.distance((0.0, 0.0)) < 0.0);
        assert!(Glyph::Dots.distance((0.56, 0.56)) < 0.0);
        assert!(Glyph::Dots.distance((0.28, 0.0)) > 0.0);
        assert!(Glyph::Dots.distance((0.28, 0.28)) > 0.0);
    }

    #[test]
    fn a_status_tile_is_drawn_with_soft_edges_in_its_own_colours_only() {
        let fill = color(64, 156, 255);
        let tile = Tile {
            center: fill,
            rim: fill,
            ring: fill,
            ring_width: 1.0,
            art: None,
            glyph: Glyph::Dots,
            ink: ON_ACCENT,
            reach: STATUS_REACH,
            opacity: 1.0,
        };
        for (size, radius) in [((58, 46), 23.0), ((60, 60), 30.0), ((90, 90), 30.0)] {
            let pixels = tile_pixels(size, radius, 1.0, &tile, None, SURFACE);
            assert_eq!(pixels.len(), (size.0 * size.1) as usize);
            let at = |x: i32, y: i32| pixels[(y * size.0 + x) as usize];
            // The corners are the card, the middle of the top edge the tile,
            // the very centre the mark (the middle dot of the lattice).
            assert_eq!(at(0, 0), SURFACE);
            assert_eq!(at(size.0 - 1, size.1 - 1), SURFACE);
            assert_eq!(at(size.0 / 2, 2), fill);
            assert_eq!(at(size.0 / 2, size.1 / 2), tile.ink);
            // Anti-aliased: some pixels lie between the colours.
            let pure = [SURFACE, fill, tile.ink];
            let soft = pixels.iter().filter(|pixel| !pure.contains(pixel)).count();
            assert!(soft > 20, "{size:?}: {soft}");
            assert!(soft < pixels.len() / 3, "{size:?}: {soft}");
            // Mirror images left and right: the lattice is symmetric.
            for y in 0..size.1 {
                for x in 0..size.0 / 2 {
                    assert_eq!(at(x, y), at(size.0 - 1 - x, y), "{size:?} at {x},{y}");
                }
            }
        }
        // The status marks keep the tile and the size they are read at.
        let status = status_tile(Glyph::Live, LIVE);
        assert_eq!((status.center, status.ink, status.art), (TRACK, LIVE, None));
        assert!(contrast(LIVE, TRACK) >= SHAPE_CONTRAST);
    }

    /// Average colour of the solid part of a picture.
    fn average(picture: &Picture) -> COLORREF {
        let (mut sum, mut count) = ([0u64; 3], 0u64);
        for y in 0..picture.side() {
            for x in 0..picture.side() {
                let pixel = picture.at(x, y);
                if pixel[3] == 255 {
                    count += 1;
                    for channel in 0..3 {
                        sum[channel] += u64::from(pixel[channel]);
                    }
                }
            }
        }
        let mean = |channel: usize| (sum[channel] / count.max(1)) as u32;
        color(mean(2), mean(1), mean(0))
    }

    fn mean_luminance(pixels: &[COLORREF]) -> f64 {
        pixels.iter().map(|&pixel| luminance(pixel)).sum::<f64>() / pixels.len() as f64
    }

    #[test]
    fn the_lit_side_is_told_from_the_other_by_brightness_size_and_a_ring() {
        for (choice, art) in [(Choice::Skydive, Art::Skydive), (Choice::Dots, Art::Dot)] {
            let (lit, unlit) = (choice_tile(choice, true), choice_tile(choice, false));
            assert_eq!((lit.art, unlit.art), (Some(art), Some(art)));
            // A thick bright ring round the lit tile; barely an outline
            // round the other.
            assert!(lit.ring_width >= 3.0 && unlit.ring_width <= 1.0);
            for (under, least) in [
                (SURFACE, 7.0),
                (UNLIT_TILE, 7.0),
                (lit.rim, TEXT_CONTRAST),
                (lit.center, SHAPE_CONTRAST),
            ] {
                let ratio = contrast(lit.ring, under);
                assert!(ratio >= least, "{choice:?} ring: {ratio:.2}");
            }
            assert!(contrast(unlit.ring, SURFACE) < 1.6, "{choice:?}");
            // A spotlight under the lit picture, brighter in the middle, and
            // brighter throughout than the tile that is not lit.
            assert!(luminance(lit.center) > luminance(lit.rim));
            assert!(luminance(lit.rim) > luminance(unlit.center));
            let ratio = contrast(lit.center, unlit.center);
            assert!(ratio >= LIT_CONTRAST, "{choice:?} spot: {ratio:.2}");
            assert!(contrast(unlit.center, SURFACE) < 1.3, "{choice:?}");
            // Larger and at full strength; smaller and faint.
            assert!(lit.reach >= unlit.reach * 1.25, "{choice:?}");
            assert_eq!(lit.opacity, 1.0);
            assert!((0.30..=0.38).contains(&unlit.opacity), "{choice:?}");
            // The picture keeps its own colours and stands out on its
            // spotlight, in the middle and at the rim.
            let picture = artwork::original(art).expect("built in");
            let own = average(picture);
            for under in [lit.center, lit.rim] {
                let ratio = contrast(own, under);
                assert!(ratio >= SHAPE_CONTRAST, "{choice:?} picture: {ratio:.2}");
            }

            // As drawn, at 100 % and at 150 %, as a rounded square and as a
            // circle.
            for (side, scale, radius) in [(60, 1.0, 20.0), (90, 1.5, 30.0), (60, 1.0, 30.0)] {
                let size = (side, side);
                let draw = |tile: &Tile| {
                    let picture =
                        artwork::sized(art, tile_reach(size, radius, tile)).expect("built in");
                    let pixels = tile_pixels(size, radius, scale, tile, Some(&picture), SURFACE);
                    (pixels, picture)
                };
                let (bright, large) = draw(&lit);
                let (faint, small) = draw(&unlit);
                assert!(large.side() > small.side());
                let at = |pixels: &[COLORREF], x: i32, y: i32| pixels[(y * side + x) as usize];
                let middle = |picture: &Picture| {
                    let from = (side - picture.side() as i32) / 2;
                    picture.at((side / 2 - from) as usize, (side / 2 - from) as usize)
                };
                // The corners are the card; the top of the lit tile is ring.
                assert_eq!(at(&bright, 0, 0), SURFACE);
                assert_eq!(at(&faint, side - 1, side - 1), SURFACE);
                assert_eq!(at(&bright, side / 2, 1), lit.ring);
                assert_ne!(at(&faint, side / 2, 3), lit.ring);
                // The middle of the picture: as it is when lit, a third of
                // it over the dark tile when not.
                assert_eq!(middle(&large)[3], 255, "{choice:?}");
                assert_eq!(
                    at(&bright, side / 2, side / 2),
                    composite(middle(&large), SURFACE, 1.0)
                );
                assert_eq!(
                    at(&faint, side / 2, side / 2),
                    composite(middle(&small), UNLIT_TILE, UNLIT_OPACITY)
                );
                // At a glance: the lit tile is several times as bright.
                let ratio = mean_luminance(&bright) / mean_luminance(&faint);
                assert!(ratio >= 3.0, "{choice:?} at {side}: {ratio:.2}");
            }

            // Without the picture (Windows could not decode it) the tile
            // shows this application's own mark in the colour of the ring.
            let pixels = tile_pixels((60, 60), 20.0, 1.0, &lit, None, SURFACE);
            assert!(pixels.contains(&lit.ring));
            let marked = pixels.iter().filter(|&&pixel| pixel == lit.ink).count();
            assert!(marked > 60 * 4 * 2, "{choice:?}: {marked}");
        }
        // The two rings differ in brightness too, not in hue alone.
        assert!(contrast(rgb(ICON_DOT), rgb(ICON_SKYDIVE)) >= 1.5);
        assert_ne!(SKYDIVE_SPOT, DOT_SPOT);
    }

    #[test]
    fn the_styles_without_words_have_their_own_colours_and_leave_the_chosen_ones_alone() {
        let chosen = OverlaySettings {
            skydive_color: Rgb(255, 136, 0),
            dots_color: Rgb(170, 90, 255),
            ..named()
        };
        for style in [OverlayStyle::Icons, OverlayStyle::IconsVertical] {
            let palette = Palette::of(OverlaySettings { style, ..chosen });
            assert_eq!(
                palette,
                Palette::of(OverlaySettings {
                    style,
                    ..OverlaySettings::default()
                })
            );
            assert_eq!(palette.skydive.main, rgb(ICON_SKYDIVE));
            assert_eq!(palette.dots.main, rgb(ICON_DOT));
            // The frame and the time bar are the ring of the lit tile.
            for (elapsed, lit) in [(0, Choice::Skydive), (900, Choice::Dots)] {
                let colors = picker_colors(&palette, SelectorOrder::SkydiveFirst, 900, elapsed);
                assert_eq!(colors.lit, lit);
                assert_eq!(colors.frame, choice_tile(lit, true).ring);
            }
            // So are the frame and the waiting mark while Dot is at work.
            assert_eq!(Tone::Dots.color(&palette), rgb(ICON_DOT));
        }
        // With names, the chosen colours are used as before.
        let palette = Palette::of(chosen);
        assert_eq!(palette.skydive.main, rgb(Rgb(255, 136, 0)));
        assert_eq!(palette.dots.main, rgb(Rgb(170, 90, 255)));
    }

    const FULL_HD: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1032,
    };

    #[test]
    fn the_default_place_is_the_bottom_centre_it_always_was() {
        for work in [
            FULL_HD,
            RECT {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 672,
            },
            // A taskbar on the left, and one at the top.
            RECT {
                left: 62,
                top: 0,
                right: 2560,
                bottom: 1440,
            },
            RECT {
                left: 0,
                top: 48,
                right: 3840,
                bottom: 2160,
            },
        ] {
            for size in [
                (410, 108),
                (248, 66),
                (301, 66),
                (152, 88),
                (68, 134),
                (615, 162),
            ] {
                for margin in [24, 36, 48] {
                    let before = (
                        work.left + (work.right - work.left - size.0) / 2,
                        (work.bottom - size.1 - margin).max(work.top),
                    );
                    assert_eq!(
                        place(work, size, margin, (OVERLAY_CENTER, OVERLAY_FAR)),
                        before,
                        "{work:?} {size:?}"
                    );
                }
            }
        }
        let default = OverlaySettings::default();
        assert_eq!((default.x, default.y), (OVERLAY_CENTER, OVERLAY_FAR));
    }

    #[test]
    fn every_place_keeps_the_prompt_inside_the_margins_on_every_screen() {
        let works = [
            FULL_HD,
            RECT {
                left: 0,
                top: 0,
                right: 800,
                bottom: 552,
            },
            RECT {
                left: -1920,
                top: 40,
                right: 0,
                bottom: 1080,
            },
            // Smaller than the prompt and its margins: still on screen.
            RECT {
                left: 0,
                top: 0,
                right: 300,
                bottom: 120,
            },
        ];
        for work in works {
            for size in [(410, 108), (248, 66), (152, 88), (68, 134)] {
                let size = fit(size, work, 24);
                for x in (0..=OVERLAY_FAR).step_by(625).chain([u16::MAX]) {
                    for y in (0..=OVERLAY_FAR).step_by(625).chain([u16::MAX]) {
                        let (left, top) = place(work, size, 24, (x, y));
                        assert!(left >= work.left && top >= work.top, "{work:?} {size:?}");
                        assert!(left + size.0 <= work.right, "{work:?} {size:?} {x}");
                        assert!(top + size.1 <= work.bottom, "{work:?} {size:?} {y}");
                        let roomy = work.right - work.left >= size.0 + 48
                            && work.bottom - work.top >= size.1 + 48;
                        if roomy {
                            assert!(left >= work.left + 24 && top >= work.top + 24);
                            assert!(left + size.0 <= work.right - 24);
                            assert!(top + size.1 <= work.bottom - 24);
                        }
                    }
                }
            }
        }
        // The same place on a screen of another size is the same spot in
        // proportion: a prompt put at the right edge stays at the right edge.
        let small = RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 672,
        };
        for size in [(410, 108), (68, 134)] {
            let (left, top) = place(small, size, 24, (OVERLAY_FAR, 0));
            assert_eq!((left + size.0, top), (1280 - 24, 24));
            let (left, top) = place(FULL_HD, size, 24, (0, OVERLAY_CENTER));
            assert_eq!(left, 24);
            assert_eq!(top, 24 + (1032 - 48 - size.1) / 2);
        }
    }

    #[test]
    fn a_dragged_prompt_settles_on_the_margins_and_the_centre_and_follows_the_mouse_elsewhere() {
        let size = (410, 108);
        let (margin, snap) = (24, 14);
        let centre = (FULL_HD.right - size.0) / 2;
        let bottom = FULL_HD.bottom - margin - size.1;
        let middle = (FULL_HD.bottom - size.1) / 2;
        let right = FULL_HD.right - margin - size.0;
        for (corner, expected, settled) in [
            // Dropped exactly on, and a little off, each of the six lines.
            (
                (centre, bottom),
                (OVERLAY_CENTER, OVERLAY_FAR),
                (true, true),
            ),
            (
                (centre + 14, bottom - 14),
                (OVERLAY_CENTER, OVERLAY_FAR),
                (true, true),
            ),
            (
                (centre - 14, middle + 9),
                (OVERLAY_CENTER, OVERLAY_CENTER),
                (true, true),
            ),
            ((margin + 5, margin + 14), (0, 0), (true, true)),
            ((right - 3, margin), (OVERLAY_FAR, 0), (true, true)),
            // Dragged past the edge of the screen: held at the margin.
            ((-500, 5_000), (0, OVERLAY_FAR), (true, true)),
            ((5_000, -500), (OVERLAY_FAR, 0), (true, true)),
        ] {
            assert_eq!(
                locate(FULL_HD, size, margin, corner, snap),
                (expected, settled),
                "{corner:?}"
            );
        }
        // One pixel beyond the catch it is free again, on that axis only.
        let ((x, y), settled) = locate(FULL_HD, size, margin, (centre + 15, bottom), snap);
        assert!(x > OVERLAY_CENTER && y == OVERLAY_FAR);
        assert_eq!(settled, (false, true));
        // Anywhere else the prompt lands where the mouse put it, to the
        // pixel, on screens up to 4K.
        for work in [
            FULL_HD,
            RECT {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2112,
            },
        ] {
            for corner in [(100, 200), (333, 77), (1_234, 567), (1_400, 800)] {
                let (at, settled) = locate(work, size, margin, corner, snap);
                assert_eq!(settled, (false, false), "{corner:?}");
                assert_eq!(place(work, size, margin, at), corner, "{work:?}");
            }
        }
        // A settled place is exactly the line, whatever the size of the
        // prompt that is shown later.
        for other in [(248, 66), (68, 134), (301, 66)] {
            let (left, top) = place(FULL_HD, other, margin, (OVERLAY_CENTER, OVERLAY_FAR));
            assert_eq!(left, (FULL_HD.right - other.0) / 2);
            assert_eq!(top + other.1, FULL_HD.bottom - margin);
        }
        // No room to move at all: the centre, and nothing to settle on.
        let tiny = RECT {
            left: 0,
            top: 0,
            right: 440,
            bottom: 150,
        };
        assert_eq!(
            locate(tiny, size, margin, (3, 3), snap),
            ((OVERLAY_CENTER, OVERLAY_CENTER), (false, false))
        );
    }

    #[test]
    fn the_window_takes_the_mouse_only_while_it_is_being_moved_and_never_the_focus() {
        // In ordinary use: clicks fall through, nothing is activated.
        let resting = ex_style(false);
        assert!(resting.contains(WS_EX_TRANSPARENT));
        assert_eq!(hit_test(false), HTTRANSPARENT as u32);
        assert_eq!(mouse_activate(false), MA_NOACTIVATEANDEAT);
        // While it is moved: it can be grabbed, and still is not activated.
        let moving = ex_style(true);
        assert!(!moving.contains(WS_EX_TRANSPARENT));
        assert_eq!(hit_test(true), HTCLIENT);
        assert_eq!(mouse_activate(true), MA_NOACTIVATE);
        for style in [resting, moving] {
            assert!(style.contains(WS_EX_NOACTIVATE));
            assert!(style.contains(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED));
        }
    }

    #[test]
    fn while_it_is_moved_the_prompt_follows_a_reset_but_never_jumps_out_of_a_drag() {
        let now = Instant::now();
        let dragged = OverlaySettings {
            x: 0,
            y: 2_500,
            ..OverlaySettings::default()
        };
        let resting = Adjust {
            place: (dragged.x, dragged.y),
            grab: None,
            deadline: now,
            scale: dragged.scale_pct,
            wheel: 0,
            unsaved: false,
        };
        // Nothing changed (the worker only polled): nothing moves, and the
        // adjustment still ends by itself at the same time.
        let same = resting.follow(dragged, dragged, now + Duration::from_secs(5));
        assert_eq!((same.place, same.deadline), (resting.place, now));
        // "Reset to bottom centre": it goes there at once.
        let reset = resting.follow(dragged, OverlaySettings::default(), now);
        assert_eq!(reset.place, (OVERLAY_CENTER, OVERLAY_FAR));
        assert_eq!(reset.deadline, now + ADJUST_IDLE);
        // A style or a colour: it stays where it is and stays open longer.
        let restyled = OverlaySettings {
            style: OverlayStyle::IconsVertical,
            dots_color: Rgb(170, 90, 255),
            ..dragged
        };
        let after = resting.follow(dragged, restyled, now);
        assert_eq!(after.place, resting.place);
        assert_eq!(after.deadline, now + ADJUST_IDLE);
        // In the middle of a drag the mouse decides.
        let held = Adjust {
            grab: Some((10, 10)),
            ..resting
        };
        let after = held.follow(dragged, OverlaySettings::default(), now);
        assert_eq!(after.place, held.place);
        assert_eq!(after.grab, Some((10, 10)));
    }

    #[test]
    fn the_wheel_resizes_the_prompt_in_steps_within_its_limits() {
        // One notch is 5 %, away from the user enlarges.
        assert_eq!(wheel_scale(100, 0, 120), (105, 0));
        assert_eq!(wheel_scale(100, 0, -120), (95, 0));
        assert_eq!(wheel_scale(100, 0, 360), (115, 0));
        // A wheel that reports finer turns adds up to the same steps.
        assert_eq!(wheel_scale(100, 0, 40), (100, 40));
        assert_eq!(wheel_scale(100, 40, 40), (100, 80));
        assert_eq!(wheel_scale(100, 80, 40), (105, 0));
        assert_eq!(wheel_scale(100, -90, -40), (95, -10));
        // It stops at 70 % and at 200 %, however far the wheel is turned.
        assert_eq!(wheel_scale(195, 0, 240).0, 200);
        assert_eq!(wheel_scale(200, 0, 120).0, 200);
        assert_eq!(wheel_scale(75, 0, -1_200).0, 70);
        assert_eq!(wheel_scale(70, 0, -120).0, 70);
        assert_eq!(wheel_scale(100, i32::MAX, i32::MAX).0, 200);
        assert_eq!(wheel_scale(100, i32::MIN, i32::MIN + 1).0, 70);
        // From end to end in whole steps.
        let mut scale = OVERLAY_SCALE_MIN;
        let mut steps = 0;
        while scale < OVERLAY_SCALE_MAX {
            scale = wheel_scale(scale, 0, 120).0;
            steps += 1;
        }
        assert_eq!(steps, 26);
        // Everything is drawn at the DPI of the screen times the size.
        assert_eq!(zoomed(96, 100), 96);
        assert_eq!(zoomed(96, 200), 192);
        assert_eq!(zoomed(96, 70), 67);
        assert_eq!(zoomed(144, 150), 216);
        // A stored size outside the range can never blow the prompt up.
        assert_eq!(zoomed(96, 5_000), 192);
        assert_eq!(zoomed(96, 0), 67);
    }

    #[test]
    fn while_it_is_moved_the_wheel_wins_over_an_older_size_and_a_drag_over_the_wheel() {
        let now = Instant::now();
        let stored = OverlaySettings::default();
        let resting = Adjust {
            place: (stored.x, stored.y),
            grab: None,
            deadline: now,
            scale: stored.scale_pct,
            wheel: 0,
            unsaved: false,
        };
        // Two notches: larger at once, to be saved, and it stays open longer.
        let later = now + Duration::from_secs(3);
        let turned = resting.turn(240, later);
        assert_eq!((turned.scale, turned.unsaved), (110, true));
        assert_eq!(turned.deadline, later + ADJUST_IDLE);
        assert_eq!(turned.place, resting.place);
        // Less than a notch changes nothing yet, but is not forgotten.
        let nudged = resting.turn(60, later);
        assert_eq!(
            (nudged.scale, nudged.wheel, nudged.unsaved),
            (100, 60, false)
        );
        assert_eq!(nudged.turn(60, later).scale, 105);
        // At a limit nothing is left to save.
        let largest = Adjust {
            scale: OVERLAY_SCALE_MAX,
            ..resting
        };
        assert!(!largest.turn(120, later).unsaved);
        // In the middle of a drag the wheel does nothing.
        let held = Adjust {
            grab: Some((4, 4)),
            ..resting
        };
        let after = held.turn(240, later);
        assert_eq!((after.scale, after.unsaved), (100, false));
        // The settings catch up with an older size (105) while the wheel has
        // gone on to 110: the prompt keeps the newer one.
        let older = OverlaySettings {
            scale_pct: 105,
            ..stored
        };
        assert_eq!(turned.follow(stored, older, later).scale, 110);
        // Once it is saved, a size from elsewhere (the reset) is taken over,
        // and a turn of the wheel that was under way starts afresh.
        let saved = Adjust {
            unsaved: false,
            wheel: 60,
            ..turned
        };
        let reset = saved.follow(
            OverlaySettings {
                scale_pct: 110,
                ..stored
            },
            stored,
            later,
        );
        assert_eq!((reset.scale, reset.wheel), (100, 0));
        // A change of style or place leaves the size alone.
        let moved = OverlaySettings { x: 0, ..stored };
        assert_eq!(saved.follow(stored, moved, later).scale, 110);
    }

    #[test]
    fn a_prompt_too_large_for_the_screen_is_drawn_smaller_and_never_cut_off() {
        // It fits: drawn as asked.
        assert_eq!(shrunk(192, (800, 200), (1_872, 1_040)), None);
        assert_eq!(shrunk(192, (1_872, 1_040), (1_872, 1_040)), None);
        // Too wide by a quarter: a DPI lower by as much.
        assert_eq!(shrunk(192, (2_496, 200), (1_872, 1_040)), Some(144));
        // Too tall wins when it is the tighter of the two.
        assert_eq!(shrunk(192, (2_000, 2_080), (1_872, 1_040)), Some(96));
        // It always gets smaller, but never below the smallest it is drawn at.
        assert_eq!(shrunk(192, (1_873, 10), (1_872, 1_040)), Some(191));
        assert_eq!(shrunk(60, (4_000, 10), (100, 1_040)), Some(MIN_DRAW_DPI));
        assert_eq!(shrunk(MIN_DRAW_DPI, (4_000, 10), (100, 1_040)), None);
        // A screen with no room at all does not divide by nothing.
        assert_eq!(shrunk(96, (300, 100), (0, 0)), Some(MIN_DRAW_DPI));
        assert_eq!(shrunk(96, (0, 0), (0, 0)), None);
        // Every prompt of this application fits a small screen (1280×720 at
        // 96 DPI) at the largest size, in both languages, once shrunk.
        let room = (1_280 - 48, 680);
        for language in [Language::Ja, Language::En] {
            with_language(language, || {
                for style in STYLES {
                    for (name, phase, _) in samples() {
                        let state = styled(phase, style);
                        let mut dpi = zoomed(96, OVERLAY_SCALE_MAX);
                        // SAFETY: measures text with a screen DC; shows nothing.
                        let mut size = unsafe { measure(state, dpi) }.unwrap();
                        for _ in 0..4 {
                            let Some(lower) = shrunk(dpi, size, room) else {
                                break;
                            };
                            (dpi, size) = (lower, unsafe { measure(state, lower) }.unwrap());
                        }
                        assert!(
                            size.0 <= room.0 && size.1 <= room.1,
                            "{name} {style:?} {language:?}: {size:?} at {dpi}"
                        );
                    }
                }
            });
        }
    }

    #[test]
    fn a_real_prompt_ends_the_adjustment_and_the_window_is_click_through_again() {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        // SAFETY: a window of this test, created hidden and never shown: the
        // adjustment is entered and left through the parts that do not
        // place or show it.
        unsafe {
            let module = GetModuleHandleW(None).unwrap();
            let overlay = OverlayWindow::new(HINSTANCE(module.0)).unwrap();
            let style = || WINDOW_EX_STYLE(GetWindowLongPtrW(overlay.hwnd, GWL_EXSTYLE) as u32);
            let hit = |message| window_proc(overlay.hwnd, message, WPARAM(0), LPARAM(0)).0 as u32;
            assert!(style().contains(WS_EX_TRANSPARENT | WS_EX_NOACTIVATE));
            assert_eq!(hit(WM_NCHITTEST), HTTRANSPARENT as u32);
            assert_eq!(hit(WM_MOUSEACTIVATE), MA_NOACTIVATEANDEAT);

            let state = &*overlay.state;
            set_interactive(overlay.hwnd, true);
            state.adjust.set(Some(Adjust {
                place: (OVERLAY_CENTER, OVERLAY_FAR),
                grab: None,
                deadline: Instant::now() + ADJUST_IDLE,
                scale: 100,
                wheel: 0,
                unsaved: false,
            }));
            let mut display = state.display.get();
            display.adjust = Some(false);
            state.display.set(display);
            assert!(!style().contains(WS_EX_TRANSPARENT));
            assert!(style().contains(WS_EX_NOACTIVATE));
            assert_eq!(hit(WM_NCHITTEST), HTCLIENT);
            assert_eq!(hit(WM_MOUSEACTIVATE), MA_NOACTIVATE);

            // The wheel turned and has not come to rest: nothing is saved
            // yet, and outside the adjustment the wheel is not for the prompt.
            let turned = state.adjust.get().unwrap().turn(360, Instant::now());
            assert_eq!((turned.scale, turned.unsaved), (115, true));
            state.adjust.set(Some(turned));
            assert_eq!(state.display.get().overlay.scale_pct, 100);

            end_adjust(overlay.hwnd, state, false);
            assert!(state.adjust.get().is_none());
            assert_eq!(state.display.get().adjust, None);
            // Ending the adjustment keeps the size the wheel gave it.
            assert_eq!(state.display.get().overlay.scale_pct, 115);
            assert!(style().contains(WS_EX_TRANSPARENT | WS_EX_NOACTIVATE));
            assert_eq!(hit(WM_NCHITTEST), HTTRANSPARENT as u32);
            assert_eq!(hit(WM_MOUSEACTIVATE), MA_NOACTIVATEANDEAT);
            // Ending it twice is harmless.
            end_adjust(overlay.hwnd, state, false);
            assert!(style().contains(WS_EX_TRANSPARENT));
        }
    }

    #[test]
    fn with_the_button_on_skydive_only_a_press_never_brings_anything_up() {
        for style in STYLES {
            for (name, phase, now_ms) in samples() {
                for dry_run in [false, true] {
                    let mut state = styled(phase, style);
                    state.silent = true;
                    state.dry_run = dry_run;
                    // No picker, no status, no notice: in words or in
                    // pictures, there is nothing to draw and no window.
                    assert_eq!(scene(state, now_ms), None, "{name}");
                    // SAFETY: nothing is measured where nothing is shown.
                    assert_eq!(unsafe { measure(state, 96) }, None, "{name}");
                }
            }
            // Nothing while idle either: with any setting of the button.
            // That is also where the picker is the moment Skydive is chosen
            // in it, so the choice takes the prompt off the screen at once.
            let mut idle = styled(SelectorPhase::Idle, style);
            assert_eq!(scene(idle, 0), None);
            idle.silent = true;
            assert_eq!(scene(idle, 0), None);
            // The one thing that is shown is what the user asked for in the
            // settings: the prompt to move about and to resize, exactly as
            // with any other setting of the button.
            for settled in [false, true] {
                let mut moving = adjusting(style, settled);
                assert!(can_adjust(moving));
                let shown = scene(moving, 0);
                assert!(matches!(shown, Some(Scene::Picker { preview: None, .. })));
                moving.silent = true;
                assert!(can_adjust(moving));
                assert_eq!(scene(moving, 0), shown);
            }
        }
    }

    #[test]
    fn with_the_button_on_skydive_only_the_window_stays_hidden_for_every_phase() {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        // SAFETY: a window of this test, created hidden. With the button on
        // Skydive only no phase shows it, so nothing is ever put on screen.
        unsafe {
            let module = GetModuleHandleW(None).unwrap();
            let overlay = OverlayWindow::new(HINSTANCE(module.0)).unwrap();
            let state = &*overlay.state;
            for style in STYLES {
                for (name, phase, _) in samples() {
                    let settings = OverlaySettings {
                        style,
                        ..OverlaySettings::default()
                    };
                    let view = SelectorView { phase, epoch: None };
                    overlay.sync(view, false, settings, true);
                    assert!(state.display.get().silent, "{name}");
                    assert_eq!(state.shown.get(), None, "{name}");
                    assert!(!IsWindowVisible(overlay.hwnd).as_bool(), "{name}");
                    // And it never takes the mouse.
                    let style =
                        WINDOW_EX_STYLE(GetWindowLongPtrW(overlay.hwnd, GWL_EXSTYLE) as u32);
                    assert!(style.contains(WS_EX_TRANSPARENT | WS_EX_NOACTIVATE));
                }
            }
        }
    }

    /// Draws `state` into a memory bitmap and writes it as a BMP.
    unsafe fn render(
        out: &std::path::Path,
        file: &str,
        state: DisplayState,
        dpi: u32,
        now_ms: u64,
    ) {
        use windows::Win32::Graphics::Gdi::GetDIBits;
        let (width, height) = measure(state, dpi).unwrap();
        let screen = GetDC(HWND(0));
        let mem = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let previous = SelectObject(mem, bitmap);
        let rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        draw(mem, rect, state, dpi, now_ms);
        SelectObject(mem, previous);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        GetDIBits(
            mem,
            bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(mem);
        ReleaseDC(HWND(0), screen);
        let mut data = Vec::with_capacity(54 + pixels.len());
        data.extend_from_slice(b"BM");
        data.extend_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&54u32.to_le_bytes());
        data.extend_from_slice(&40u32.to_le_bytes());
        data.extend_from_slice(&width.to_le_bytes());
        data.extend_from_slice(&(-height).to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&32u16.to_le_bytes());
        data.extend_from_slice(&[0; 24]);
        data.extend_from_slice(&pixels);
        std::fs::write(out.join(file), data).unwrap();
    }

    /// Writes every sample, in every style, as a BMP into the directory named
    /// by `SMB_OVERLAY_OUT`, so the drawing can be looked at without showing
    /// a window: `cargo test -p smb-app overlay -- --ignored`.
    #[test]
    #[ignore = "writes image files; run by hand"]
    fn render_samples() {
        let Some(out) = std::env::var_os("SMB_OVERLAY_OUT") else {
            return;
        };
        let out = std::path::PathBuf::from(out);
        let key = |style| match style {
            OverlayStyle::Labels => "labels",
            OverlayStyle::Icons => "icons",
            OverlayStyle::IconsVertical => "vertical",
        };
        // Colours a user might choose: a warm pair, a deep pair that needs
        // light ink, and one too dark to be shown as it is.
        let customs = [
            ("warm", Rgb(255, 136, 0), Rgb(255, 214, 10)),
            ("deep", Rgb(98, 60, 234), Rgb(214, 51, 132)),
            ("dark", Rgb(20, 40, 90), Rgb(0, 70, 40)),
        ];
        for (language, tag, dpi) in [(Language::Ja, "ja", 96), (Language::En, "en", 144)] {
            with_language(language, || {
                for style in STYLES {
                    for (name, phase, now_ms) in samples() {
                        let file = format!("{}-{name}-{tag}.bmp", key(style));
                        // SAFETY: draws into a memory bitmap owned by this test.
                        unsafe { render(&out, &file, styled(phase, style), dpi, now_ms) };
                    }
                    for settled in [false, true] {
                        let file = format!(
                            "{}-adjust-{}-{tag}.bmp",
                            key(style),
                            if settled { "settled" } else { "free" }
                        );
                        // SAFETY: as above.
                        unsafe { render(&out, &file, adjusting(style, settled), dpi, 0) };
                    }
                    // The sizes the wheel reaches: smallest, normal, largest.
                    for pct in [OVERLAY_SCALE_MIN, 100, OVERLAY_SCALE_MAX] {
                        for (name, phase, now_ms) in samples() {
                            if ![
                                "picker-1-skydive-lit",
                                "dots-listening-send",
                                "dots-sent",
                                "notice-discarded",
                                "notice-dot-not-opened",
                            ]
                            .contains(&name)
                            {
                                continue;
                            }
                            let file = format!("size-{pct}-{}-{name}-{tag}.bmp", key(style));
                            let state = styled(phase, style);
                            // SAFETY: as above.
                            unsafe { render(&out, &file, state, zoomed(dpi, pct), now_ms) };
                        }
                    }
                    for (custom, skydive_color, dots_color) in customs {
                        for (name, phase, now_ms) in samples() {
                            if ![
                                "picker-1-skydive-lit",
                                "picker-2-dots-lit",
                                "dots-listening-send",
                            ]
                            .contains(&name)
                            {
                                continue;
                            }
                            let mut state = styled(phase, style);
                            state.overlay.skydive_color = skydive_color;
                            state.overlay.dots_color = dots_color;
                            let file = format!("{}-custom-{custom}-{name}-{tag}.bmp", key(style));
                            // SAFETY: as above.
                            unsafe { render(&out, &file, state, dpi, now_ms) };
                        }
                    }
                }
            });
        }
    }
}
