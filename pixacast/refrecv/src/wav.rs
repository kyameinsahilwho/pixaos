//! Streaming WAV (PCM s16le) writer; header sizes are refreshed on `update()` so a
//! killed process still leaves a playable file.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

pub struct WavWriter {
    f: File,
    data_bytes: u64,
}

fn header(rate: u32, ch: u16, data: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let block = ch as u32 * 2;
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36u32.wrapping_add(data)).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&ch.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * block).to_le_bytes());
    h[32..34].copy_from_slice(&(block as u16).to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

impl WavWriter {
    pub fn create(path: &Path, rate: u32, ch: u16) -> std::io::Result<Self> {
        let mut f = File::create(path)?;
        f.write_all(&header(rate, ch, 0))?;
        Ok(WavWriter { f, data_bytes: 0 })
    }
    pub fn write(&mut self, pcm: &[u8]) -> std::io::Result<()> {
        self.f.write_all(pcm)?;
        self.data_bytes += pcm.len() as u64;
        Ok(())
    }
    pub fn update(&mut self) -> std::io::Result<()> {
        let d = self.data_bytes.min(u32::MAX as u64 - 36) as u32;
        self.f.seek(SeekFrom::Start(4))?;
        self.f.write_all(&(36 + d).to_le_bytes())?;
        self.f.seek(SeekFrom::Start(40))?;
        self.f.write_all(&d.to_le_bytes())?;
        self.f.seek(SeekFrom::End(0))?;
        Ok(())
    }
    pub fn data_bytes(&self) -> u64 {
        self.data_bytes
    }
}

impl Drop for WavWriter {
    fn drop(&mut self) {
        let _ = self.update();
        let _ = self.f.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn header_layout() {
        let h = header(48000, 2, 1920);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes([h[4], h[5], h[6], h[7]]), 36 + 1920);
        assert_eq!(u32::from_le_bytes([h[28], h[29], h[30], h[31]]), 192000);
        assert_eq!(u16::from_le_bytes([h[32], h[33]]), 4);
        assert_eq!(u32::from_le_bytes([h[40], h[41], h[42], h[43]]), 1920);
    }
}
