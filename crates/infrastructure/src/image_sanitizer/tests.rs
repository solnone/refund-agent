use super::*;

fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let len = u16::try_from(payload.len() + 2).unwrap();
    let mut seg = Vec::with_capacity(payload.len() + 4);
    seg.push(0xFF);
    seg.push(marker);
    seg.extend_from_slice(&len.to_be_bytes());
    seg.extend_from_slice(payload);
    seg
}

fn png_chunk(chunk_type: [u8; 4], data: &[u8]) -> Vec<u8> {
    let len = u32::try_from(data.len()).unwrap();
    let mut chunk = Vec::with_capacity(data.len() + 12);
    chunk.extend_from_slice(&len.to_be_bytes());
    chunk.extend_from_slice(&chunk_type);
    chunk.extend_from_slice(data);
    chunk.extend_from_slice(&[0u8; 4]); // placeholder CRC
    chunk
}

fn webp_chunk(tag: [u8; 4], data: &[u8]) -> Vec<u8> {
    let len = u32::try_from(data.len()).unwrap();
    let mut chunk = Vec::with_capacity(data.len() + 9);
    chunk.extend_from_slice(&tag);
    chunk.extend_from_slice(&len.to_le_bytes());
    chunk.extend_from_slice(data);
    if data.len() % 2 == 1 {
        chunk.push(0);
    }
    chunk
}

fn wrap_webp(chunks: &[u8]) -> Vec<u8> {
    let riff_size = u32::try_from(chunks.len() + 4).unwrap();
    let mut out = Vec::with_capacity(chunks.len() + 12);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(chunks);
    out
}

#[test]
fn jpeg_strips_exif_iptc_com_and_non_icc_app2_while_preserving_jfif_icc_and_scan() {
    let mut jpeg = vec![0xFF, 0xD8];
    jpeg.extend_from_slice(&jpeg_segment(0xE0, b"JFIF\0\x01\x01"));
    jpeg.extend_from_slice(&jpeg_segment(0xE1, b"Exif\0\0GPS:25.0330,121.5654"));
    jpeg.extend_from_slice(&jpeg_segment(0xE2, b"ICC_PROFILE\0\x01\x01iccdata"));
    jpeg.extend_from_slice(&jpeg_segment(0xE2, b"NON_ICC_SECRET"));
    jpeg.extend_from_slice(&jpeg_segment(0xED, b"Photoshop 3.0 IPTC"));
    jpeg.extend_from_slice(&jpeg_segment(0xFE, b"device comment"));
    jpeg.extend_from_slice(&[
        0xFF, 0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0xAA, 0xBB, 0xFF, 0xD9,
    ]);

    let sanitized = sanitize_image_metadata("image/jpeg", jpeg).unwrap();
    assert!(sanitized.metadata_stripped);
    let out = &sanitized.bytes;
    assert!(out.windows(4).any(|w| w == b"JFIF"));
    assert!(out.windows(7).any(|w| w == b"iccdata"));
    assert!(out.ends_with(&[0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, 0xAA, 0xBB, 0xFF, 0xD9]));
    assert!(!out.windows(3).any(|w| w == b"GPS"));
    assert!(!out.windows(14).any(|w| w == b"NON_ICC_SECRET"));
    assert!(!out.windows(4).any(|w| w == b"IPTC"));
    assert!(!out.windows(14).any(|w| w == b"device comment"));

    assert!(
        sanitize_image_metadata("image/jpeg", vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x20]).is_err()
    );
}

#[test]
fn png_strips_metadata_chunks_preserves_visual_chunks_and_rejects_truncated() {
    let mut clean = PNG_SIGNATURE.to_vec();
    clean.extend_from_slice(&png_chunk(*b"IHDR", &[0; 13]));
    clean.extend_from_slice(&png_chunk(*b"sRGB", &[0]));
    clean.extend_from_slice(&png_chunk(*b"IDAT", &[1, 2, 3, 4]));
    clean.extend_from_slice(&png_chunk(*b"IEND", &[]));

    let clean_out = sanitize_image_metadata("image/png", clean.clone()).unwrap();
    assert!(!clean_out.metadata_stripped);
    assert_eq!(clean_out.bytes, clean);

    let mut dirty = PNG_SIGNATURE.to_vec();
    dirty.extend_from_slice(&png_chunk(*b"IHDR", &[0; 13]));
    dirty.extend_from_slice(&png_chunk(*b"eXIf", b"GPS:25.033"));
    dirty.extend_from_slice(&png_chunk(*b"tEXt", b"Author\0Alice"));
    dirty.extend_from_slice(&png_chunk(*b"iTXt", b"XML:com.adobe.xmp"));
    dirty.extend_from_slice(&png_chunk(*b"tIME", &[0x07, 0xEA, 12, 25, 0, 0, 0]));
    dirty.extend_from_slice(&png_chunk(*b"sRGB", &[0]));
    dirty.extend_from_slice(&png_chunk(*b"IDAT", &[1, 2, 3, 4]));
    dirty.extend_from_slice(&png_chunk(*b"IEND", &[]));

    let dirty_out = sanitize_image_metadata("image/png", dirty).unwrap();
    assert!(dirty_out.metadata_stripped);
    assert_eq!(dirty_out.bytes, clean);

    let truncated = b"\x89PNG\r\n\x1A\n\x00\x00\x00\rIHDR\x00\x00\x00\x01".to_vec();
    assert!(sanitize_image_metadata("image/png", truncated).is_err());
}

#[test]
fn webp_strips_exif_and_xmp_clears_vp8x_flags_and_updates_riff_size() {
    let mut simple_chunks = webp_chunk(*b"VP8 ", b"pixel");
    let simple = wrap_webp(&simple_chunks);
    let simple_out = sanitize_image_metadata("image/webp", simple.clone()).unwrap();
    assert!(!simple_out.metadata_stripped);
    assert_eq!(simple_out.bytes, simple);

    let mut vp8x = [0u8; 10];
    vp8x[0] = 0x0C; // EXIF + XMP bits set
    let mut extended_chunks = webp_chunk(*b"VP8X", &vp8x);
    simple_chunks.clear();
    simple_chunks.extend_from_slice(&webp_chunk(*b"VP8 ", b"pixeldata"));
    extended_chunks.extend_from_slice(&simple_chunks);
    extended_chunks.extend_from_slice(&webp_chunk(*b"EXIF", b"GPS:25.033"));
    extended_chunks.extend_from_slice(&webp_chunk(*b"XMP ", b"<xmp>secret</xmp>"));
    let extended = wrap_webp(&extended_chunks);

    let out = sanitize_image_metadata("image/webp", extended).unwrap();
    assert!(out.metadata_stripped);
    assert!(!out.bytes.windows(4).any(|w| w == b"EXIF"));
    assert!(!out.bytes.windows(4).any(|w| w == b"XMP "));
    assert!(!out.bytes.windows(3).any(|w| w == b"GPS"));
    assert_eq!(out.bytes[20], 0x00); // VP8X flags cleared
    let declared_size =
        u32::from_le_bytes([out.bytes[4], out.bytes[5], out.bytes[6], out.bytes[7]]);
    assert_eq!(usize::try_from(declared_size).unwrap(), out.bytes.len() - 8);

    assert!(
        sanitize_image_metadata("image/webp", b"RIFF\x99\x00\x00\x00WEBPVP8 ".to_vec()).is_err()
    );
}

#[test]
fn gif_passes_through_unchanged() {
    let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec();
    let out = sanitize_image_metadata("image/gif", gif.clone()).unwrap();
    assert!(!out.metadata_stripped);
    assert_eq!(out.bytes, gif);
}

#[test]
fn truncated_jpeg_without_sos_or_eoi_is_rejected() {
    let mut jpeg = vec![0xFF, 0xD8];
    jpeg.extend_from_slice(&jpeg_segment(0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"));
    assert!(sanitize_image_metadata("image/jpeg", jpeg).is_err());
}
