//! Pure-Rust lossless metadata sanitizer stripping PII-bearing EXIF/GPS, XMP, IPTC,
//! comment, and text/time chunks from validated JPEG, PNG, and WebP images.

use domain::DomainError;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1A\n";
const SAFE_PNG_ANCILLARY: [[u8; 4]; 11] = [
    *b"tRNS", *b"gAMA", *b"cHRM", *b"sRGB", *b"iCCP", *b"pHYs", *b"bKGD", *b"sBIT", *b"acTL",
    *b"fcTL", *b"fdAT",
];
const ICC_PROFILE_PREFIX: &[u8] = b"ICC_PROFILE\0";
const WEBP_VP8X_METADATA_FLAGS: u8 = 0x0C; // bit 3 = EXIF (0x08), bit 2 = XMP (0x04)

/// Result of lossless image metadata sanitization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SanitizedImage {
    pub(crate) bytes: Vec<u8>,
    pub(crate) metadata_stripped: bool,
}

/// Losslessly strips PII-bearing metadata (EXIF/GPS, XMP, IPTC, comments, text/time chunks)
/// from validated JPEG, PNG, and WebP containers; passes validated GIFs through intact.
pub(crate) fn sanitize_image_metadata(
    canonical_mime: &str,
    bytes: Vec<u8>,
) -> Result<SanitizedImage, DomainError> {
    let result = match canonical_mime {
        "image/jpeg" => sanitize_jpeg(&bytes)?,
        "image/png" => sanitize_png(&bytes)?,
        "image/webp" => sanitize_webp(&bytes)?,
        "image/gif" => {
            return Ok(SanitizedImage {
                bytes,
                metadata_stripped: false,
            });
        }
        other => {
            return Err(DomainError::Validation(format!(
                "unsupported image MIME type for metadata sanitization: '{other}'"
            )));
        }
    };
    if result.metadata_stripped {
        Ok(result)
    } else {
        Ok(SanitizedImage {
            bytes,
            metadata_stripped: false,
        })
    }
}

fn should_strip_jpeg_marker(marker: u8, payload: &[u8]) -> bool {
    match marker {
        0xE1 | 0xE3..=0xED | 0xEF | 0xFE => true,
        0xE2 => !payload.starts_with(ICC_PROFILE_PREFIX),
        _ => false,
    }
}

fn is_standalone_jpeg_marker(marker: u8) -> bool {
    marker == 0x01 || (0xD0..=0xD9).contains(&marker)
}

fn sanitize_jpeg(bytes: &[u8]) -> Result<SanitizedImage, DomainError> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(DomainError::Validation("malformed JPEG header".to_owned()));
    }

    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..2]);
    let mut pos = 2usize;
    let mut metadata_stripped = false;

    while pos < bytes.len() {
        if bytes[pos] != 0xFF {
            return Err(DomainError::Validation(
                "malformed JPEG marker alignment".to_owned(),
            ));
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            return Err(DomainError::Validation("truncated JPEG marker".to_owned()));
        }
        let marker = bytes[pos];
        pos += 1;

        if is_standalone_jpeg_marker(marker) {
            out.push(0xFF);
            out.push(marker);
            if marker == 0xD9 {
                return Ok(SanitizedImage {
                    bytes: out,
                    metadata_stripped,
                });
            }
            continue;
        }

        if pos + 2 > bytes.len() {
            return Err(DomainError::Validation(
                "truncated JPEG segment length".to_owned(),
            ));
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 {
            return Err(DomainError::Validation(
                "malformed JPEG segment length".to_owned(),
            ));
        }
        let seg_end = pos
            .checked_add(seg_len)
            .ok_or_else(|| DomainError::Validation("JPEG segment length overflow".to_owned()))?;
        if seg_end > bytes.len() {
            return Err(DomainError::Validation("malformed JPEG segment".to_owned()));
        }

        if marker == 0xDA {
            // Start of Scan: copy SOS header and compressed scan data verbatim through end.
            out.push(0xFF);
            out.push(marker);
            out.extend_from_slice(&bytes[pos..]);
            return Ok(SanitizedImage {
                bytes: out,
                metadata_stripped,
            });
        }

        let payload = &bytes[pos + 2..seg_end];
        if should_strip_jpeg_marker(marker, payload) {
            metadata_stripped = true;
        } else {
            out.push(0xFF);
            out.push(marker);
            out.extend_from_slice(&bytes[pos..seg_end]);
        }
        pos = seg_end;
    }

    Err(DomainError::Validation(
        "truncated JPEG: missing scan or EOI marker".to_owned(),
    ))
}

fn is_kept_png_chunk(chunk_type: [u8; 4]) -> bool {
    // Critical chunks always start with an uppercase ASCII letter (IHDR, PLTE, IDAT, IEND).
    chunk_type[0].is_ascii_uppercase() || SAFE_PNG_ANCILLARY.contains(&chunk_type)
}

fn sanitize_png(bytes: &[u8]) -> Result<SanitizedImage, DomainError> {
    if bytes.len() < PNG_SIGNATURE.len() || &bytes[..8] != PNG_SIGNATURE {
        return Err(DomainError::Validation("malformed PNG header".to_owned()));
    }

    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(PNG_SIGNATURE);
    let mut pos = PNG_SIGNATURE.len();
    let mut chunk_index = 0usize;
    let mut saw_iend = false;
    let mut metadata_stripped = false;

    while pos < bytes.len() {
        let header_end = pos
            .checked_add(8)
            .ok_or_else(|| DomainError::Validation("PNG offset overflow".to_owned()))?;
        if header_end > bytes.len() {
            return Err(DomainError::Validation(
                "malformed PNG chunk structure".to_owned(),
            ));
        }

        let data_len = usize::try_from(u32::from_be_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
        ]))
        .map_err(|_| DomainError::Validation("PNG chunk length overflow".to_owned()))?;
        let chunk_type: [u8; 4] = [
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ];
        let chunk_end = header_end
            .checked_add(data_len)
            .and_then(|v| v.checked_add(4))
            .ok_or_else(|| DomainError::Validation("PNG chunk length overflow".to_owned()))?;
        if chunk_end > bytes.len() {
            return Err(DomainError::Validation(
                "malformed PNG chunk structure".to_owned(),
            ));
        }

        if chunk_index == 0 && &chunk_type != b"IHDR" {
            return Err(DomainError::Validation(
                "malformed PNG chunk structure".to_owned(),
            ));
        }
        chunk_index += 1;

        if is_kept_png_chunk(chunk_type) {
            out.extend_from_slice(&bytes[pos..chunk_end]);
        } else {
            metadata_stripped = true;
        }
        pos = chunk_end;

        if &chunk_type == b"IEND" {
            saw_iend = true;
            break;
        }
    }

    if !saw_iend {
        return Err(DomainError::Validation(
            "malformed PNG chunk structure".to_owned(),
        ));
    }

    Ok(SanitizedImage {
        bytes: out,
        metadata_stripped,
    })
}

fn sanitize_webp(bytes: &[u8]) -> Result<SanitizedImage, DomainError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(DomainError::Validation("malformed WebP header".to_owned()));
    }
    let riff_size = usize::try_from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
        .map_err(|_| DomainError::Validation("WebP RIFF size overflow".to_owned()))?;
    let riff_end = riff_size
        .checked_add(8)
        .ok_or_else(|| DomainError::Validation("WebP RIFF size overflow".to_owned()))?;
    if riff_size < 4 || riff_end > bytes.len() {
        return Err(DomainError::Validation(
            "malformed WebP RIFF size".to_owned(),
        ));
    }

    let mut out = Vec::with_capacity(riff_end);
    out.extend_from_slice(&bytes[..12]);
    let mut pos = 12usize;
    let mut vp8x_payload_offset: Option<usize> = None;
    let mut metadata_stripped = false;

    while pos < riff_end {
        let header_end = pos
            .checked_add(8)
            .ok_or_else(|| DomainError::Validation("WebP chunk offset overflow".to_owned()))?;
        if header_end > riff_end {
            return Err(DomainError::Validation(
                "malformed WebP chunk header".to_owned(),
            ));
        }

        let tag: [u8; 4] = [bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]];
        let payload_len = usize::try_from(u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]))
        .map_err(|_| DomainError::Validation("WebP chunk length overflow".to_owned()))?;
        let pad = payload_len & 1;
        let payload_end = header_end
            .checked_add(payload_len)
            .ok_or_else(|| DomainError::Validation("WebP chunk length overflow".to_owned()))?;
        let chunk_end = payload_end
            .checked_add(pad)
            .ok_or_else(|| DomainError::Validation("WebP chunk length overflow".to_owned()))?;
        if payload_end > riff_end || chunk_end > riff_end {
            return Err(DomainError::Validation(
                "malformed WebP chunk length".to_owned(),
            ));
        }

        if &tag == b"EXIF" || &tag == b"XMP " {
            metadata_stripped = true;
        } else {
            if &tag == b"VP8X" && payload_len >= 10 {
                vp8x_payload_offset = Some(out.len() + 8);
            }
            out.extend_from_slice(&bytes[pos..chunk_end]);
        }
        pos = chunk_end;
    }

    if metadata_stripped {
        if let Some(vp8x_off) = vp8x_payload_offset {
            out[vp8x_off] &= !WEBP_VP8X_METADATA_FLAGS;
        }
        let new_riff_size = u32::try_from(out.len().saturating_sub(8))
            .map_err(|_| DomainError::Validation("WebP output size overflow".to_owned()))?;
        out[4..8].copy_from_slice(&new_riff_size.to_le_bytes());
    }

    Ok(SanitizedImage {
        bytes: out,
        metadata_stripped,
    })
}

#[cfg(test)]
mod tests;
