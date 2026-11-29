//! Accelerometer register maps (pure decode) and the READ whitelist (review S4).
//! There is deliberately no register-write facility anywhere in this crate.
//!
//! LIS2DOC == LIS2DW12-class (WHO_AM_I 0x44). SC7A20 / LIS2DH-class answer 0x11 / 0x33.

/// Exactly the vendor's 8-bit addresses (LIS2DOC_Is_Me); 0x30/0x32 are never probed.
pub const VENDOR_ADDRS: [u8; 2] = [0x31, 0x33];
pub const I2C_BUS: u32 = 4;

pub const REG_WHO_AM_I: u8 = 0x0F;
pub const REG_CTRL1: u8 = 0x20;
pub const REG_CTRL2: u8 = 0x21;
pub const REG_CTRL4: u8 = 0x23;
pub const REG_CTRL6: u8 = 0x25;
pub const REG_OUT_T: u8 = 0x26;
pub const REG_STATUS: u8 = 0x27;
pub const REG_OUT_X_L: u8 = 0x28;
pub const AUTO_INC: u8 = 0x80;

/// Read whitelist: WHO_AM_I (1 byte), and 0x20..=0x2D. The LIS2DH sub-address auto-increment
/// flag (0x80) is allowed only for the 6-byte data burst at 0x28 (still registers 0x28..0x2D).
/// 0x26 is OUT_T only on the LIS2DW12; on LIS2DH/SC7A20 it is REFERENCE, and reading it resets
/// the high-pass filter, so it is allowed only once the chip is known to be a LIS2DW12.
pub fn read_allowed(chip: Option<Chip>, addr: u8, reg: u8, len: usize) -> bool {
    if !VENDOR_ADDRS.contains(&addr) || len == 0 || len > 6 {
        return false;
    }
    if reg & AUTO_INC != 0 {
        return reg == (REG_OUT_X_L | AUTO_INC) && len == 6 && chip == Some(Chip::Lis2dh);
    }
    let end = reg as usize + len - 1;
    let touches_26 = (reg as usize) <= 0x26 && end >= 0x26;
    if touches_26 && chip != Some(Chip::Lis2dw12) {
        return false;
    }
    (reg == REG_WHO_AM_I && len == 1) || (reg >= 0x20 && end <= 0x2D)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Chip {
    Lis2dw12,
    Lis2dh,
}

pub fn chip_from_whoami(v: u8) -> Option<Chip> {
    match v {
        0x44 => Some(Chip::Lis2dw12),
        0x33 | 0x11 => Some(Chip::Lis2dh),
        _ => None,
    }
}

impl Chip {
    pub fn name(&self) -> &'static str {
        match self {
            Chip::Lis2dw12 => "LIS2DW12-class (LIS2DOC)",
            Chip::Lis2dh => "LIS2DH/SC7A20-class",
        }
    }
    /// Data burst register (LIS2DW12 auto-increments by default via IF_ADD_INC).
    pub fn burst_reg(&self) -> u8 {
        match self {
            Chip::Lis2dw12 => REG_OUT_X_L,
            Chip::Lis2dh => REG_OUT_X_L | AUTO_INC,
        }
    }
    /// Register holding the full-scale bits.
    pub fn fs_reg(&self) -> u8 {
        match self {
            Chip::Lis2dw12 => REG_CTRL6,
            Chip::Lis2dh => REG_CTRL4,
        }
    }
    pub fn drdy_mask(&self) -> u8 {
        match self {
            Chip::Lis2dw12 => 0x01,
            Chip::Lis2dh => 0x08,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModeInfo {
    pub powered: bool,
    pub odr_hz: f64,
    pub mode: String,
    pub bits: u32,
    pub fs_g: u32,
    /// milli-g per LSB of the left-justified 16-bit output word
    pub mg_per_lsb16: f64,
    pub low_noise: bool,
}

/// Decode CTRL1 + full-scale register into mode, resolution and scale (review #5).
pub fn decode(chip: Chip, ctrl1: u8, fs_reg: u8) -> ModeInfo {
    let odr_bits = ctrl1 >> 4;
    let fs_bits = (fs_reg >> 4) & 3;
    match chip {
        Chip::Lis2dw12 => {
            let mode_bits = (ctrl1 >> 2) & 3;
            let lp = ctrl1 & 3;
            let hp = mode_bits == 1;
            let odr = match (odr_bits, hp) {
                (0, _) => 0.0,
                (1, true) => 12.5,
                (1, false) => 1.6,
                (2, _) => 12.5,
                (3, _) => 25.0,
                (4, _) => 50.0,
                (5, _) => 100.0,
                (6, _) => 200.0,
                (7, true) => 400.0,
                (8, true) => 800.0,
                (9, true) => 1600.0,
                (_, false) => 200.0,
                _ => 0.0,
            };
            let mode = match mode_bits {
                0 => format!("low-power LP{}", lp + 1),
                1 => "high-performance".to_string(),
                2 => "single-shot".to_string(),
                _ => "reserved".to_string(),
            };
            let bits = if mode_bits != 1 && lp == 0 { 12 } else { 14 };
            let fs = [2u32, 4, 8, 16][fs_bits as usize];
            ModeInfo {
                powered: odr_bits != 0,
                odr_hz: odr,
                mode,
                bits,
                fs_g: fs,
                mg_per_lsb16: 0.061 * fs as f64 / 2.0,
                low_noise: fs_reg & 0x04 != 0,
            }
        }
        Chip::Lis2dh => {
            let lpen = ctrl1 & 0x08 != 0;
            let hr = fs_reg & 0x08 != 0;
            let odr = match odr_bits {
                0 => 0.0,
                1 => 1.0,
                2 => 10.0,
                3 => 25.0,
                4 => 50.0,
                5 => 100.0,
                6 => 200.0,
                7 => 400.0,
                8 => 1620.0,
                9 => {
                    if lpen {
                        5376.0
                    } else {
                        1344.0
                    }
                }
                _ => 0.0,
            };
            let (bits, mode) = if lpen {
                (8, "low-power")
            } else if hr {
                (12, "high-resolution")
            } else {
                (10, "normal")
            };
            let fs = [2u32, 4, 8, 16][fs_bits as usize];
            let per16 = [1.0, 2.0, 4.0, 12.0][fs_bits as usize] / 16.0;
            ModeInfo {
                powered: odr_bits != 0,
                odr_hz: odr,
                mode: mode.to_string(),
                bits,
                fs_g: fs,
                mg_per_lsb16: per16,
                low_noise: false,
            }
        }
    }
}

/// Little-endian X,Y,Z words from a 6-byte burst.
pub fn raw_xyz(b: &[u8; 6]) -> [i16; 3] {
    [i16::from_le_bytes([b[0], b[1]]), i16::from_le_bytes([b[2], b[3]]), i16::from_le_bytes([b[4], b[5]])]
}

/// Acceleration in g.
pub fn to_g(raw: [i16; 3], mg_per_lsb16: f64) -> [f64; 3] {
    [
        raw[0] as f64 * mg_per_lsb16 / 1000.0,
        raw[1] as f64 * mg_per_lsb16 / 1000.0,
        raw[2] as f64 * mg_per_lsb16 / 1000.0,
    ]
}

/// Plausibility gates (design §3.4/§6 with the absolute scale now known, review #5).
pub fn magnitude_ok(g: f64) -> bool {
    (0.8..=1.2).contains(&g)
}
pub fn shake(g: f64) -> bool {
    (g - 1.0).abs() > 0.08
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitelist() {
        let dw = Some(Chip::Lis2dw12);
        let dh = Some(Chip::Lis2dh);
        assert!(read_allowed(None, 0x31, REG_WHO_AM_I, 1));
        assert!(read_allowed(None, 0x31, REG_CTRL1, 1));
        assert!(read_allowed(dw, 0x33, REG_OUT_X_L, 6));
        assert!(read_allowed(dh, 0x31, REG_OUT_X_L | AUTO_INC, 6));
        assert!(!read_allowed(dw, 0x31, REG_OUT_X_L | AUTO_INC, 6));
        assert!(!read_allowed(dh, 0x31, REG_OUT_X_L | AUTO_INC, 2));
        assert!(read_allowed(dw, 0x31, REG_CTRL1, 1));
        assert!(read_allowed(dw, 0x31, REG_OUT_T, 1));
        // 0x26 = REFERENCE on LIS2DH/SC7A20 (read resets the HP filter): never
        assert!(!read_allowed(dh, 0x31, REG_OUT_T, 1));
        assert!(!read_allowed(None, 0x31, REG_OUT_T, 1));
        assert!(!read_allowed(dh, 0x31, 0x25, 2));
        assert!(read_allowed(dh, 0x31, REG_STATUS, 1));
        assert!(read_allowed(dw, 0x31, 0x2D, 1));
        assert!(!read_allowed(dw, 0x31, 0x2E, 1));
        assert!(!read_allowed(dw, 0x31, 0x2A, 6)); // runs past 0x2D
        assert!(!read_allowed(dw, 0x30, REG_WHO_AM_I, 1)); // not a vendor address
        assert!(!read_allowed(dw, 0x32, REG_OUT_X_L, 6));
        assert!(!read_allowed(dw, 0x31, 0x0E, 1));
        assert!(!read_allowed(dw, 0x31, REG_WHO_AM_I, 2));
        assert!(!read_allowed(dw, 0x31, 0xA0, 1));
        assert!(!read_allowed(dw, 0x31, REG_OUT_X_L, 0));
        assert!(!read_allowed(dw, 0x31, REG_OUT_X_L, 7));
    }

    #[test]
    fn decode_lis2dw12() {
        // 50 Hz, low-power LP1 (12 bit), FS 2 g
        let m = decode(Chip::Lis2dw12, 0x40, 0x00);
        assert!(m.powered);
        assert_eq!(m.odr_hz, 50.0);
        assert_eq!(m.bits, 12);
        assert_eq!(m.fs_g, 2);
        assert!((m.mg_per_lsb16 - 0.061).abs() < 1e-12);
        // 12.5 Hz high-performance, FS 4 g, low noise
        let m = decode(Chip::Lis2dw12, 0x24, 0x14);
        assert_eq!(m.odr_hz, 12.5);
        assert_eq!(m.mode, "high-performance");
        assert_eq!(m.bits, 14);
        assert_eq!(m.fs_g, 4);
        assert!(m.low_noise);
        assert!((m.mg_per_lsb16 - 0.122).abs() < 1e-12);
        assert!(!decode(Chip::Lis2dw12, 0x00, 0).powered);
    }

    #[test]
    fn decode_lis2dh() {
        // 50 Hz normal, HR, FS 2 g -> 1 mg/digit at 12 bit = 1/16 mg per 16-bit LSB
        let m = decode(Chip::Lis2dh, 0x47, 0x08);
        assert_eq!(m.odr_hz, 50.0);
        assert_eq!(m.bits, 12);
        assert!((m.mg_per_lsb16 - 0.0625).abs() < 1e-12);
        assert_eq!(chip_from_whoami(0x11), Some(Chip::Lis2dh));
        assert_eq!(chip_from_whoami(0x44), Some(Chip::Lis2dw12));
        assert_eq!(chip_from_whoami(0x00), None);
    }

    #[test]
    fn raw_conversion() {
        // +1 g on Z at FS2: 16393 * 0.061 mg = 1000 mg
        let b = [0x00, 0x00, 0x00, 0x00, 0x09, 0x40];
        let r = raw_xyz(&b);
        assert_eq!(r, [0, 0, 0x4009]);
        let g = to_g(r, 0.061);
        assert!((g[2] - 1.0).abs() < 0.001);
        assert!(magnitude_ok(1.0) && !magnitude_ok(1.3));
        assert!(shake(1.1) && !shake(1.05));
    }
}
