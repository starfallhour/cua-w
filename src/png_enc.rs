use miniz_oxide::deflate::compress_to_vec_zlib;

const fn make_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            if (c & 1) != 0 {
                c = (c >> 1) ^ 0xEDB8_8320;
            } else {
                c >>= 1;
            }
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC32_TABLE: [u32; 256] = make_crc32_table();

/// Minimal zero-C PNG encoder (8-bit RGB) from top-down BGRA pixel buffer.
/// Uses PNG Filter 1 (Sub) + fast compression level 1 for smaller UI screenshots at minimal latency.
pub fn encode_bgra_to_png(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    encode_bgra_scaled_to_png(bgra, width, height, 0).map(|(png, _, _)| png)
}

/// Fused nearest-neighbor downscale (when `max_w > 0 && src_w > max_w`) and BGRA->RGB
/// PNG Filter 1 (Sub) encoding in a single pass with zero intermediate BGRA buffer allocation.
pub fn encode_bgra_scaled_to_png(
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    max_w: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    if src_w == 0 || src_h == 0 {
        return Err(format!("Invalid PNG dimensions: {src_w}x{src_h}"));
    }
    let sw = src_w as usize;
    let sh = src_h as usize;
    let expected = sw
        .checked_mul(sh)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("PNG dimensions overflow: {src_w}x{src_h}"))?;
    if bgra.len() < expected {
        return Err(format!(
            "BGRA buffer too small for {src_w}x{src_h}: got {} bytes, need {expected}",
            bgra.len()
        ));
    }

    let (out_w, out_h) = if max_w > 0 && src_w > max_w {
        let dst_w = max_w;
        let dst_h = ((src_h as u64 * dst_w as u64) / src_w as u64).max(1) as u32;
        (dst_w, dst_h)
    } else {
        (src_w, src_h)
    };

    let ow = out_w as usize;
    let oh = out_h as usize;
    let mut raw = Vec::with_capacity(oh * (1 + ow * 3));

    if out_w == src_w && out_h == src_h {
        let src_stride = sw * 4;
        for y in 0..sh {
            raw.push(1u8); // Filter type 1 (Sub): encodes delta from left RGB pixel
            let row = &bgra[y * src_stride..(y + 1) * src_stride];
            let (mut pr, mut pg, mut pb) = (0u8, 0u8, 0u8);
            for px in row.as_chunks::<4>().0 {
                let (r, g, b) = (px[2], px[1], px[0]);
                raw.push(r.wrapping_sub(pr));
                raw.push(g.wrapping_sub(pg));
                raw.push(b.wrapping_sub(pb));
                pr = r;
                pg = g;
                pb = b;
            }
        }
    } else {
        let src_stride = sw * 4;
        let mut sx_offsets = Vec::with_capacity(ow);
        for x in 0..ow {
            let sx = ((x as u64 * src_w as u64) / out_w as u64).min((src_w - 1) as u64) as usize;
            sx_offsets.push(sx * 4);
        }
        for y in 0..oh {
            raw.push(1u8); // Filter type 1 (Sub): encodes delta from left RGB pixel
            let sy = ((y as u64 * src_h as u64) / out_h as u64).min((src_h - 1) as u64) as usize;
            let row = &bgra[sy * src_stride..(sy + 1) * src_stride];
            let (mut pr, mut pg, mut pb) = (0u8, 0u8, 0u8);
            for &si in &sx_offsets {
                let (r, g, b) = (row[si + 2], row[si + 1], row[si]);
                raw.push(r.wrapping_sub(pr));
                raw.push(g.wrapping_sub(pg));
                raw.push(b.wrapping_sub(pb));
                pr = r;
                pg = g;
                pb = b;
            }
        }
    }

    let compressed = compress_to_vec_zlib(&raw, 1);

    let mut out = Vec::with_capacity(64 + compressed.len());
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]); // PNG signature

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&out_w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&out_h.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // color type: Truecolor RGB
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &compressed);
    write_chunk(&mut out, b"IEND", &[]);
    Ok((out, out_w, out_h))
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32_update(crc, kind);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

#[inline]
fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ b as u32) & 0xFF) as usize];
    }
    crc
}

/// Pure-Rust standard Base64 encoder (zero dependencies) writing directly into a
/// pre-allocated `Vec<u8>` buffer with an optional ASCII/UTF-8 prefix (e.g. a data URI).
pub fn base64_encode_with_prefix(prefix: &str, input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(prefix.len() + input.len().div_ceil(3) * 4);
    out.extend_from_slice(prefix.as_bytes());

    let (chunks, rem) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize]);
        out.push(TABLE[((n >> 12) & 63) as usize]);
        out.push(TABLE[((n >> 6) & 63) as usize]);
        out.push(TABLE[(n & 63) as usize]);
    }
    if rem.len() == 1 {
        let n = (rem[0] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize]);
        out.push(TABLE[((n >> 12) & 63) as usize]);
        out.push(b'=');
        out.push(b'=');
    } else if rem.len() == 2 {
        let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 63) as usize]);
        out.push(TABLE[((n >> 12) & 63) as usize]);
        out.push(TABLE[((n >> 6) & 63) as usize]);
        out.push(b'=');
    }
    String::from_utf8(out).expect("base64 output and prefix are valid UTF-8")
}

/// Pure-Rust standard Base64 encoder (zero dependencies).
pub fn base64_encode(input: &[u8]) -> String {
    base64_encode_with_prefix("", input)
}

/// Fast zero-dependency 64-bit FNV-1a fingerprint for screenshot frame deduplication.
pub fn frame_hash_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}
