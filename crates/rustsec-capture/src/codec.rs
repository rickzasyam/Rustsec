use anyhow::{anyhow, Result};

/// Fast lossless 4:4:4 RGBA frame codec using LZ4 block compression.
/// Gives zero-blur crystal-sharp text in Work Mode and serves as an instant zero-dependency
/// end-to-end streaming codec alongside hardware NVENC HEVC/H.264.
pub fn encode_rgba_lz4(rgba: &[u8]) -> Vec<u8> {
    lz4_flex::compress_prepend_size(rgba)
}

pub fn decode_rgba_lz4(compressed: &[u8]) -> Result<Vec<u8>> {
    lz4_flex::decompress_size_prepended(compressed)
        .map_err(|e| anyhow!("LZ4 frame decompress failed: {e}"))
}

/// Fast content hash for Work Mode static-screen skip (0 bandwidth when screen hasn't changed).
pub fn frame_fingerprint(rgba: &[u8]) -> [u8; 32] {
    *blake3::hash(rgba).as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_lz4_444_frame() {
        let mut img = vec![0u8; 320 * 180 * 4];
        for (i, b) in img.iter_mut().enumerate() {
            *b = ((i / 4) % 255) as u8;
        }
        let enc = encode_rgba_lz4(&img);
        assert!(enc.len() < img.len());
        let dec = decode_rgba_lz4(&enc).unwrap();
        assert_eq!(dec, img);
    }
}
