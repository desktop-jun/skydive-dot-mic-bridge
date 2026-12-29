//! アプリのアイコン（マイク）を実行時に描く。画像ファイルやリソースは持たない。

use smb_core::status::BridgeVisualState;
use windows::Win32::UI::WindowsAndMessaging::{CreateIcon, DestroyIcon, HICON};

use crate::shell_state::{DIM_LISTENING_ICON, TRAY_ICON_COUNT};

/// アイコンの一辺（px）。OS が各表示サイズへ縮小する。
const SIZE: usize = 64;

/// 点から線分までの距離。
fn segment(x: f32, y: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((x - ax) * dx + (y - ay) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (x - ax - t * dx).hypot(y - ay - t * dy)
}

/// 64×64 の BGRA 画素（上の行から）。角丸の地にマイク。色は `0xRRGGBB`。
fn pixels(back: u32, front: u32) -> Vec<u8> {
    let bgr = |rgb: u32| {
        let [_, r, g, b] = rgb.to_be_bytes();
        [f32::from(b), f32::from(g), f32::from(r)]
    };
    let (back, front) = (bgr(back), bgr(front));
    let mut out = Vec::with_capacity(SIZE * SIZE * 4);
    for row in 0..SIZE {
        for column in 0..SIZE {
            let (x, y) = (column as f32 + 0.5, row as f32 + 0.5);
            // 角丸の地（半径 14）。
            let (qx, qy) = ((x - 32.0).abs() - 17.0, (y - 32.0).abs() - 17.0);
            let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - 14.0;
            let alpha = (0.5 - outside).clamp(0.0, 1.0);
            // マイク本体、下の U 字、支柱と台。
            let body = segment(x, y, 32.0, 18.0, 32.0, 30.0) - 8.0;
            let cradle = if y >= 30.0 {
                ((x - 32.0).hypot(y - 30.0) - 15.0).abs() - 2.5
            } else {
                f32::MAX
            };
            let stem = segment(x, y, 32.0, 45.0, 32.0, 53.0) - 2.5;
            let base = segment(x, y, 24.0, 53.0, 40.0, 53.0) - 2.5;
            let glyph = (0.5 - body.min(cradle).min(stem).min(base)).clamp(0.0, 1.0);
            for channel in 0..3 {
                out.push((back[channel] + (front[channel] - back[channel]) * glyph).round() as u8);
            }
            out.push((alpha * 255.0).round() as u8);
        }
    }
    out
}

fn create_icon(color: &[u8]) -> Option<HICON> {
    debug_assert_eq!(color.len(), SIZE * SIZE * 4);
    // 32bpp ではアルファを使うため、AND マスクは全 0。
    let mask = [0u8; SIZE * SIZE / 8];
    // SAFETY: 両バッファは指定した大きさを持ち、呼び出し中は有効。
    unsafe {
        CreateIcon(
            None,
            SIZE as i32,
            SIZE as i32,
            1,
            32,
            mask.as_ptr(),
            color.as_ptr(),
        )
    }
    .ok()
}

/// ウィンドウ用のアイコン（暗い地にシアンのマイク）。作れなければ `None`。
/// プロセス終了まで保持する。
pub fn app_icon() -> Option<HICON> {
    static ICON: std::sync::OnceLock<isize> = std::sync::OnceLock::new();
    let raw =
        *ICON.get_or_init(|| create_icon(&pixels(0x15_1820, 0x38_BDF8)).map_or(0, |icon| icon.0));
    (raw != 0).then_some(HICON(raw))
}

/// 点滅の暗い青。
const DIM_LISTENING_RGB: u32 = 0x1E_3A8A;

/// トレイアイコン番号ごとの地の色。
fn tray_rgb(index: usize) -> u32 {
    if index == DIM_LISTENING_ICON {
        DIM_LISTENING_RGB
    } else {
        BridgeVisualState::ALL[index].rgb()
    }
}

/// 地が明るい色ではマイクを暗く、それ以外では白く描く。
fn glyph_rgb(back: u32) -> u32 {
    let [_, r, g, b] = back.to_be_bytes();
    let luminance = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
    if luminance > 140 {
        0x10_1216
    } else {
        0xFF_FFFF
    }
}

/// 状態色のトレイアイコン一式。破棄時に `DestroyIcon` する。
pub struct TrayIcons([Option<HICON>; TRAY_ICON_COUNT]);

impl TrayIcons {
    /// 全色を作る。
    pub fn new() -> Self {
        Self(std::array::from_fn(|index| {
            let back = tray_rgb(index);
            create_icon(&pixels(back, glyph_rgb(back)))
        }))
    }

    /// 指定番号のアイコン（作れなかった場合は `None`）。
    pub fn get(&self, index: usize) -> Option<HICON> {
        self.0.get(index).copied().flatten()
    }
}

impl Drop for TrayIcons {
    fn drop(&mut self) {
        for icon in self.0.iter_mut().filter_map(Option::take) {
            // SAFETY: 自分で CreateIcon したハンドルを 1 回だけ破棄する。
            let _ = unsafe { DestroyIcon(icon) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(pixels: &[u8], x: usize, y: usize) -> &[u8] {
        &pixels[(y * SIZE + x) * 4..][..4]
    }

    #[test]
    fn icon_has_transparent_corners_and_a_cyan_microphone() {
        let pixels = pixels(0x15_1820, 0x38_BDF8);
        assert_eq!(pixels.len(), SIZE * SIZE * 4);
        assert_eq!(at(&pixels, 0, 0)[3], 0);
        assert_eq!(at(&pixels, 32, 24), [248, 189, 56, 255]);
        assert_eq!(at(&pixels, 10, 32), [32, 24, 21, 255]);
        assert!(app_icon().is_some());
    }

    #[test]
    fn tray_icons_use_the_state_colours_in_bgr_order() {
        for (index, state) in BridgeVisualState::ALL.iter().enumerate() {
            assert_eq!(tray_rgb(index), state.rgb());
        }
        let green = pixels(BridgeVisualState::Ready.rgb(), 0);
        assert_eq!(at(&green, 10, 32), [0x5E, 0xC5, 0x22, 255]);
        assert_ne!(
            tray_rgb(DIM_LISTENING_ICON),
            BridgeVisualState::Listening.rgb()
        );
    }

    #[test]
    fn every_tray_icon_can_be_created() {
        let icons = TrayIcons::new();
        assert!((0..TRAY_ICON_COUNT).all(|index| icons.get(index).is_some()));
        assert!(icons.get(TRAY_ICON_COUNT).is_none());
    }
}
