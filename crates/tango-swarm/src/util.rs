//! Small helpers shared by the runtime: UUIDs, timestamps, hex encoding.

use std::time::{SystemTime, UNIX_EPOCH};

pub use crate::paths::hex;

/// Generates a random RFC 4122 version 4 UUID in `8-4-4-4-12` form.
pub fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    if let Err(e) = getrandom::getrandom(&mut bytes) {
        panic!("failed to read OS randomness for UUID: {e}");
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{}-{}-{}-{}-{}",
        hex(&bytes[0..4]),
        hex(&bytes[4..6]),
        hex(&bytes[6..8]),
        hex(&bytes[8..10]),
        hex(&bytes[10..16])
    )
}

/// Current wall-clock time in milliseconds since the Unix epoch, saturating at
/// 0 before the epoch and at `i64::MAX` beyond representable range.
pub fn now_ms() -> i64 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    i64::try_from(ms).unwrap_or(i64::MAX)
}
