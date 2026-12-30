//! The two pictures of the icon styles of the on-screen prompt: the Skydive
//! icon and the default Dot character.
//!
//! Both are 256×256 PNG files with transparency, built into the program
//! (`assets/icons`). They are decoded once with the Windows Imaging Component
//! and then scaled down here, in premultiplied colour, by averaging the area
//! each new pixel covers, which keeps small pictures crisp without ringing.
//!
//! The pictures are this project's own original artwork, released under the MIT
//! licence with the rest of the source. Each PNG is rendered from the SVG of
//! the same name beside it (`skydive.svg`, `dot.svg`); only the PNG files are
//! built into the program.

use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

static SKYDIVE_PNG: &[u8] = include_bytes!("../assets/icons/skydive.png");
static DOT_PNG: &[u8] = include_bytes!("../assets/icons/dot.png");

/// Nothing larger is ever decoded or kept.
const MAX_SIDE: usize = 1_024;
/// Alpha (of 255) from which a pixel counts as part of the picture.
const VISIBLE: u8 = 8;
/// How many scaled pictures are kept: two pictures, lit and unlit, at the
/// resolution of the screen, and room for a change of resolution.
const KEPT: usize = 12;

/// Which picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Art {
    /// The Skydive icon.
    Skydive,
    /// The default Dot character.
    Dot,
}

/// A square picture: premultiplied blue, green, red and alpha, top row first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Picture {
    side: usize,
    pixels: Vec<[u8; 4]>,
}

impl Picture {
    /// Length of a side in pixels.
    pub(crate) fn side(&self) -> usize {
        self.side
    }

    /// The pixel at `x`, `y`: premultiplied blue, green, red, and alpha.
    pub(crate) fn at(&self, x: usize, y: usize) -> [u8; 4] {
        self.pixels[y * self.side + x]
    }

    /// The part that can be seen, as a square around its middle, so that a
    /// picture with an empty border is shown as large as one without.
    fn trimmed(&self) -> Self {
        let visible = |x: usize, y: usize| self.at(x, y)[3] >= VISIBLE;
        let columns: Vec<usize> = (0..self.side)
            .filter(|&x| (0..self.side).any(|y| visible(x, y)))
            .collect();
        let rows: Vec<usize> = (0..self.side)
            .filter(|&y| (0..self.side).any(|x| visible(x, y)))
            .collect();
        let (Some(&left), Some(&right), Some(&top), Some(&bottom)) =
            (columns.first(), columns.last(), rows.first(), rows.last())
        else {
            return self.clone();
        };
        let side = (right - left + 1).max(bottom - top + 1);
        // The square is centred on the visible part; what falls outside the
        // picture is empty.
        let origin = |low: usize, high: usize| (low + high + 1) as isize / 2 - (side / 2) as isize;
        let (x0, y0) = (origin(left, right), origin(top, bottom));
        let mut pixels = Vec::with_capacity(side * side);
        for y in 0..side as isize {
            for x in 0..side as isize {
                let (sx, sy) = (x0 + x, y0 + y);
                let inside =
                    (0..self.side as isize).contains(&sx) && (0..self.side as isize).contains(&sy);
                pixels.push(if inside {
                    self.at(sx as usize, sy as usize)
                } else {
                    [0; 4]
                });
            }
        }
        Self { side, pixels }
    }

    /// The picture at another size. Each new pixel is the average of the area
    /// it covers; where the picture is enlarged, of its four neighbours.
    pub(crate) fn scaled(&self, side: usize) -> Self {
        let side = side.clamp(1, MAX_SIDE);
        if side == self.side {
            return self.clone();
        }
        let taps = taps(self.side, side);
        // Across, then down, in floating point: rounding once at the end.
        let mut across = vec![[0f32; 4]; side * self.side];
        for y in 0..self.side {
            for (x, row) in taps.iter().enumerate() {
                let mut sum = [0f32; 4];
                for &(source, weight) in row {
                    let pixel = self.at(source, y);
                    for channel in 0..4 {
                        sum[channel] += f32::from(pixel[channel]) * weight;
                    }
                }
                across[y * side + x] = sum;
            }
        }
        let mut pixels = Vec::with_capacity(side * side);
        for column in &taps {
            // `column` is the set of source rows of one new row.
            let mut line = vec![[0f32; 4]; side];
            for &(source, weight) in column {
                for (x, sum) in line.iter_mut().enumerate() {
                    let pixel = across[source * side + x];
                    for channel in 0..4 {
                        sum[channel] += pixel[channel] * weight;
                    }
                }
            }
            pixels.extend(line.into_iter().map(|sum| {
                let alpha = sum[3].round().clamp(0.0, 255.0);
                // Premultiplied: no colour is ever more than its alpha.
                let channel = |value: f32| value.round().clamp(0.0, alpha) as u8;
                [
                    channel(sum[0]),
                    channel(sum[1]),
                    channel(sum[2]),
                    alpha as u8,
                ]
            }));
        }
        Self { side, pixels }
    }
}

/// For each of `to` new pixels along one axis: the old pixels it is made of
/// and how much each counts. The weights of a pixel add up to one.
fn taps(from: usize, to: usize) -> Vec<Vec<(usize, f32)>> {
    let step = from as f32 / to as f32;
    (0..to)
        .map(|index| {
            if step <= 1.0 {
                // Enlarging: between the two nearest.
                let at = ((index as f32 + 0.5) * step - 0.5).clamp(0.0, (from - 1) as f32);
                let low = at.floor() as usize;
                let high = (low + 1).min(from - 1);
                let part = at - low as f32;
                return vec![(low, 1.0 - part), (high, part)];
            }
            let (start, end) = (index as f32 * step, (index as f32 + 1.0) * step);
            let first = start.floor() as usize;
            let last = (end.ceil() as usize).min(from);
            (first..last)
                .map(|source| {
                    let covered = end.min(source as f32 + 1.0) - start.max(source as f32);
                    (source, covered.max(0.0) / step)
                })
                .collect()
        })
        .collect()
}

/// Decode a PNG into premultiplied pixels. Needs COM on the calling thread.
unsafe fn decode(png: &'static [u8]) -> Option<Picture> {
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let stream = factory.CreateStream().ok()?;
    stream.InitializeFromMemory(png).ok()?;
    let decoder = factory
        .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
        .ok()?;
    let frame = decoder.GetFrame(0).ok()?;
    let converter = factory.CreateFormatConverter().ok()?;
    converter
        .Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
    let (mut width, mut height) = (0u32, 0u32);
    converter.GetSize(&mut width, &mut height).ok()?;
    let side = width as usize;
    if width != height || side == 0 || side > MAX_SIDE {
        return None;
    }
    let mut bytes = vec![0u8; side * side * 4];
    converter
        .CopyPixels(std::ptr::null(), width * 4, &mut bytes)
        .ok()?;
    let pixels = bytes.as_chunks::<4>().0.to_vec();
    Some(Picture { side, pixels })
}

/// Both pictures, decoded once. This runs on a thread of its own, so that it
/// neither depends on nor changes how the caller's thread uses COM.
fn originals() -> &'static [Option<Picture>; 2] {
    static ORIGINALS: OnceLock<[Option<Picture>; 2]> = OnceLock::new();
    ORIGINALS.get_or_init(|| {
        std::thread::spawn(|| {
            // SAFETY: COM is initialised and released on this thread only,
            // and every COM object is dropped before it is released.
            unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                    return [None, None];
                }
                let pictures =
                    [SKYDIVE_PNG, DOT_PNG].map(|png| decode(png).map(|picture| picture.trimmed()));
                CoUninitialize();
                pictures
            }
        })
        .join()
        .unwrap_or([None, None])
    })
}

/// The whole picture, without its empty border. `None` if Windows could not
/// decode it; the prompt then draws its own symbol instead.
pub(crate) fn original(art: Art) -> Option<&'static Picture> {
    originals()[match art {
        Art::Skydive => 0,
        Art::Dot => 1,
    }]
    .as_ref()
}

/// The picture with sides of `side` pixels. Scaled once per size and kept.
pub(crate) fn sized(art: Art, side: usize) -> Option<Arc<Picture>> {
    type Kept = Vec<(Art, usize, Arc<Picture>)>;
    static SIZED: Mutex<Kept> = Mutex::new(Vec::new());
    let side = side.clamp(1, MAX_SIDE);
    let mut kept = SIZED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, _, picture)) = kept
        .iter()
        .find(|(kept_art, kept_side, _)| (*kept_art, *kept_side) == (art, side))
    {
        return Some(Arc::clone(picture));
    }
    let picture = Arc::new(original(art)?.scaled(side));
    if kept.len() >= KEPT {
        kept.remove(0);
    }
    kept.push((art, side, Arc::clone(&picture)));
    Some(picture)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(side: usize, pixel: [u8; 4]) -> Picture {
        Picture {
            side,
            pixels: vec![pixel; side * side],
        }
    }

    #[test]
    fn both_pictures_are_decoded_from_the_program_itself_on_any_thread() {
        // A test thread has no COM of its own: the decode must not need it.
        for (art, png) in [(Art::Skydive, SKYDIVE_PNG), (Art::Dot, DOT_PNG)] {
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "{art:?}");
            // 256×256, as the header of the file says.
            assert_eq!(png[16..24], [0, 0, 1, 0, 0, 0, 1, 0], "{art:?}");
            let picture = original(art).unwrap_or_else(|| panic!("{art:?} was not decoded"));
            // Trimmed to what can be seen: still most of the 256 pixels.
            assert!((160..=256).contains(&picture.side()), "{art:?}");
            let last = picture.side() - 1;
            // Round pictures: the corners are empty and the middle is solid.
            for (x, y) in [(0, 0), (last, 0), (0, last), (last, last)] {
                assert_eq!(picture.at(x, y), [0; 4], "{art:?} corner {x},{y}");
            }
            assert_eq!(picture.at(last / 2, last / 2)[3], 255, "{art:?}");
            // And it reaches all four sides of its square.
            let visible = |x: usize, y: usize| picture.at(x, y)[3] >= VISIBLE;
            assert!(
                (0..=last).any(|i| visible(i, 0) || visible(0, i)),
                "{art:?}"
            );
            assert!(
                (0..=last).any(|i| visible(i, last) || visible(last, i)),
                "{art:?}"
            );
            // Premultiplied throughout.
            for pixel in &picture.pixels {
                assert!(pixel[..3].iter().all(|&c| c <= pixel[3]), "{art:?}");
            }
        }
        // They are two different pictures.
        assert_ne!(original(Art::Skydive), original(Art::Dot));
    }

    #[test]
    fn the_same_size_is_scaled_once_and_shared() {
        let first = sized(Art::Dot, 40).unwrap();
        let again = sized(Art::Dot, 40).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(first.side(), 40);
        assert_eq!(sized(Art::Skydive, 50).unwrap().side(), 50);
        // A small picture keeps its shape: empty corners, a solid middle.
        assert_eq!(first.at(0, 0), [0; 4]);
        assert_eq!(first.at(20, 20)[3], 255);
    }

    #[test]
    fn scaling_averages_the_area_and_keeps_the_colour_premultiplied() {
        // A flat colour stays that colour at any size.
        let flat = solid(64, [40, 80, 120, 200]);
        for side in [1, 7, 16, 63, 64, 100] {
            let scaled = flat.scaled(side);
            assert_eq!(scaled.side(), side);
            assert!(
                scaled.pixels.iter().all(|&p| p == [40, 80, 120, 200]),
                "{side}"
            );
        }
        // Left half opaque white, right half empty, down to one pixel: half
        // covered, and the colour is not darkened by the empty half.
        let mut half = solid(8, [0; 4]);
        for y in 0..8 {
            for x in 0..4 {
                half.pixels[y * 8 + x] = [255; 4];
            }
        }
        let one = half.scaled(1).at(0, 0);
        assert!((127..=128).contains(&one[3]), "{one:?}");
        assert_eq!(one[0], one[3]);
        // To half size: the edge between the halves stays sharp.
        let small = half.scaled(4);
        assert_eq!(small.at(1, 0), [255; 4]);
        assert_eq!(small.at(2, 0), [0; 4]);
        // An odd ratio: every weight is used exactly once.
        let odd = solid(10, [10, 20, 30, 40]).scaled(3);
        assert!(odd.pixels.iter().all(|&p| p == [10, 20, 30, 40]));
        for (from, to) in [(256, 50), (210, 40), (10, 3), (4, 9), (1, 5)] {
            for row in taps(from, to) {
                let total: f32 = row.iter().map(|&(_, weight)| weight).sum();
                assert!((total - 1.0).abs() < 1e-4, "{from}->{to}: {total}");
                assert!(row.iter().all(|&(source, _)| source < from));
            }
        }
    }

    #[test]
    fn an_empty_border_is_trimmed_to_a_square_around_what_can_be_seen() {
        // A 4×2 block in a 16×16 picture.
        let mut picture = solid(16, [0; 4]);
        for y in 6..8 {
            for x in 5..9 {
                picture.pixels[y * 16 + x] = [9, 9, 9, 255];
            }
        }
        let trimmed = picture.trimmed();
        assert_eq!(trimmed.side(), 4);
        // The block is in the middle rows of the square.
        assert_eq!(trimmed.at(0, 0)[3], 0);
        assert_eq!(trimmed.at(0, 1)[3], 255);
        assert_eq!(trimmed.at(3, 2)[3], 255);
        assert_eq!(trimmed.at(3, 3)[3], 0);
        // Nothing to see: left as it is.
        let empty = solid(4, [0; 4]);
        assert_eq!(empty.trimmed(), empty);
        // Already filling its square: unchanged.
        let full = solid(4, [1, 2, 3, 255]);
        assert_eq!(full.trimmed(), full);
    }
}
