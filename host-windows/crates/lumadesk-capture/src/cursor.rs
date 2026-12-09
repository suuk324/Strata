//! DXGI Hardware Cursor Separation (`MONOCHROME`, `COLOR`, `MASKED_COLOR` -> RGBA32).
//! Runs alongside DXGI Desktop Duplication so the iOS/iPadOS client can render the
//! Windows cursor independently at native 120Hz ProMotion smoothness.

use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};

#[derive(Debug, Clone)]
pub struct CursorShapeData {
    pub shape_id: u32,
    pub width: u16,
    pub height: u16,
    pub hotspot_x: i16,
    pub hotspot_y: i16,
    pub rgba32: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct CursorStateUpdate {
    pub visible: bool,
    pub x_norm: u16,
    pub y_norm: u16,
    pub shape_id: u32,
    pub shape_changed: Option<CursorShapeData>,
}

/// Deterministic non-zero 32-bit FNV-1a hash of cursor dimensions + hotspot + RGBA bytes.
pub fn compute_shape_id(w: u16, h: u16, hx: i16, hy: i16, rgba: &[u8]) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for b in w
        .to_le_bytes()
        .into_iter()
        .chain(h.to_le_bytes())
        .chain(hx.to_le_bytes())
        .chain(hy.to_le_bytes())
    {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    for &b in rgba {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// Converts any of the 3 DXGI cursor shape formats into a uniform premultiplied-safe RGBA32 bitmap.
pub fn convert_dxgi_pointer_shape(
    raw: &[u8],
    info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
) -> Option<CursorShapeData> {
    let w = info.Width as usize;
    let pitch = info.Pitch as usize;
    if w == 0 || w > 512 || info.Height == 0 || info.Height > 1024 {
        return None;
    }

    let (actual_h, rgba) = if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        // Monochrome cursors pack AND mask in top half and XOR mask in bottom half.
        let h = (info.Height as usize) / 2;
        if h == 0 || pitch < w.div_ceil(8) || raw.len() < pitch.saturating_mul(h).saturating_mul(2) {
            return None;
        }
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            let and_row = y * pitch;
            let xor_row = (y + h) * pitch;
            for x in 0..w {
                let byte_idx = x / 8;
                let bit_mask = 0x80u8 >> (x % 8);
                let and_bit = (raw[and_row + byte_idx] & bit_mask) != 0;
                let xor_bit = (raw[xor_row + byte_idx] & bit_mask) != 0;
                let dst = (y * w + x) * 4;
                match (and_bit, xor_bit) {
                    (true, false) => {
                        // Transparent
                        out[dst..dst + 4].copy_from_slice(&[0, 0, 0, 0]);
                    }
                    (false, false) => {
                        // Opaque black
                        out[dst..dst + 4].copy_from_slice(&[0, 0, 0, 255]);
                    }
                    (false, true) => {
                        // Opaque white
                        out[dst..dst + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                    (true, true) => {
                        // Inverted pixel (e.g. text I-beam): render crisp high-contrast white
                        out[dst..dst + 4].copy_from_slice(&[245, 245, 255, 235]);
                    }
                }
            }
        }
        (h, out)
    } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
        let h = info.Height as usize;
        if pitch < w.saturating_mul(4) || raw.len() < pitch.saturating_mul(h) {
            return None;
        }
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            let row = y * pitch;
            for x in 0..w {
                let s = row + x * 4;
                let d = (y * w + x) * 4;
                if s + 3 < raw.len() {
                    out[d] = raw[s + 2]; // R
                    out[d + 1] = raw[s + 1]; // G
                    out[d + 2] = raw[s]; // B
                    out[d + 3] = raw[s + 3]; // A
                }
            }
        }
        (h, out)
    } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
        let h = info.Height as usize;
        if pitch < w.saturating_mul(4) || raw.len() < pitch.saturating_mul(h) {
            return None;
        }
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            let row = y * pitch;
            for x in 0..w {
                let s = row + x * 4;
                let d = (y * w + x) * 4;
                if s + 3 < raw.len() {
                    let b = raw[s];
                    let g = raw[s + 1];
                    let r = raw[s + 2];
                    let mask = raw[s + 3];
                    if mask == 0 {
                        // Direct color overwrite pixel
                        out[d] = r;
                        out[d + 1] = g;
                        out[d + 2] = b;
                        out[d + 3] = 255;
                    } else if r == 0 && g == 0 && b == 0 {
                        // Transparent XOR-0
                        out[d..d + 4].copy_from_slice(&[0, 0, 0, 0]);
                    } else {
                        // XOR-inverted color pixel -> render visible crisp tone
                        out[d] = r;
                        out[d + 1] = g;
                        out[d + 2] = b;
                        out[d + 3] = 230;
                    }
                }
            }
        }
        (h, out)
    } else {
        return None;
    };

    let width = w as u16;
    let height = actual_h as u16;
    let hotspot_x = info.HotSpot.x.clamp(-512, 512) as i16;
    let hotspot_y = info.HotSpot.y.clamp(-512, 512) as i16;
    let shape_id = compute_shape_id(width, height, hotspot_x, hotspot_y, &rgba);

    Some(CursorShapeData {
        shape_id,
        width,
        height,
        hotspot_x,
        hotspot_y,
        rgba32: rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::POINT;

    #[test]
    fn converts_monochrome_and_color_dxgi_cursors() {
        // 8x2 monochrome cursor (4 rows total: 2 AND rows + 2 XOR rows)
        let raw_mono = vec![
            0b1000_0000, // AND row 0: px0=transparent/inv, px1..7=opaque
            0b1111_1111, // AND row 1: all transparent/inv
            0b1000_0000, // XOR row 0: px0=inv, px1..7=black
            0b0000_0000, // XOR row 1: all transparent
        ];
        let info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            Width: 8,
            Height: 4,
            Pitch: 1,
            HotSpot: POINT { x: 1, y: 0 },
        };
        let shape = convert_dxgi_pointer_shape(&raw_mono, &info).unwrap();
        assert_eq!(shape.width, 8);
        assert_eq!(shape.height, 2);
        assert_ne!(shape.shape_id, 0);
        // px(0,0): AND=1, XOR=1 -> high-contrast white
        assert_eq!(shape.rgba32[3], 235);
        // px(1,0): AND=0, XOR=0 -> opaque black
        assert_eq!(&shape.rgba32[4..8], &[0, 0, 0, 255]);
        // px(0,1): AND=1, XOR=0 -> transparent
        assert_eq!(&shape.rgba32[8 * 4..8 * 4 + 4], &[0, 0, 0, 0]);
    }
}
