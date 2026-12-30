pub mod backend;
pub mod bench;
pub mod config;
pub mod diff;
pub mod llm;
pub mod png_enc;
#[cfg(windows)]
pub mod win32;

pub fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
}

pub fn validate_norm_coords(x: f64, y: f64) -> Result<(f64, f64), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err(format!("Invalid non-finite coordinates ({x}, {y})"));
    }
    if !(0.0..=100.0).contains(&x) || !(0.0..=100.0).contains(&y) {
        return Err(format!(
            "Coordinates ({x}, {y}) out of normalized [0, 100] range"
        ));
    }
    Ok((x, y))
}
