//! ISO-8601 timestamps in the exact shape JavaScript's `Date#toISOString`
//! produces (`2024-01-01T00:00:00.000Z`), so existing note files keep working.

use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

const OUTPUT: &[time::format_description::FormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z");
const DATE: &[time::format_description::FormatItem<'static>] = format_description!("[year]-[month]-[day]");
const NAIVE_SECONDS: &[time::format_description::FormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]");
const NAIVE_MINUTES: &[time::format_description::FormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]");

/// Format an instant as the canonical RustBook timestamp.
pub fn format_iso(at: OffsetDateTime) -> String {
    at.to_offset(UtcOffset::UTC).format(&OUTPUT).unwrap_or_default()
}

/// Parse the timestamp shapes the old JavaScript client accepted: full ISO
/// with an offset, a naive date-time (treated as UTC), or a bare date.
pub fn parse_iso(value: &str) -> Option<OffsetDateTime> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(parsed) = OffsetDateTime::parse(value, &Rfc3339) {
        return Some(parsed);
    }
    if let Ok(date) = Date::parse(value, &DATE) {
        return Some(date.midnight().assume_utc());
    }
    if let Ok(naive) = PrimitiveDateTime::parse(value, &NAIVE_SECONDS) {
        return Some(naive.assume_utc());
    }
    if let Ok(naive) = PrimitiveDateTime::parse(value, &NAIVE_MINUTES) {
        return Some(naive.assume_utc());
    }
    // `YYYY-MM-DD HH:MM:SS` with a space separator, as accepted by Date.parse.
    if let Some((date, rest)) = value.split_once(' ') {
        if let Ok(date) = Date::parse(date, &DATE) {
            for format in [&NAIVE_SECONDS, &NAIVE_MINUTES] {
                if let Ok(time) = Time::parse(rest.trim(), format) {
                    return Some(PrimitiveDateTime::new(date, time).assume_utc());
                }
            }
        }
    }
    None
}

/// Normalize an arbitrary timestamp string, falling back to `fallback`.
pub fn normalize(value: &str, fallback: &str) -> String {
    match parse_iso(value) {
        Some(parsed) => format_iso(parsed),
        None => fallback.to_string(),
    }
}

/// The current instant in canonical form.
#[cfg(not(target_arch = "wasm32"))]
pub fn now_iso() -> String {
    format_iso(OffsetDateTime::now_utc())
}

/// The current instant in canonical form (browser clock via JavaScript).
#[cfg(target_arch = "wasm32")]
pub fn now_iso() -> String {
    js_sys::Date::new_0().to_iso_string().into()
}
