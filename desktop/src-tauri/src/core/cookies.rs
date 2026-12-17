// The session cookie as Express writes it for the local (non-cross-site)
// mode: `Max-Age`, `Path`, `Expires`, `HttpOnly`, `SameSite=Lax`, in that
// order. The clear cookie carries the same attributes with a 1970 date.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::HeaderValue;

const SESSION_TTL_SECS: u64 = 7 * 24 * 60 * 60;
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn session_cookie(token: &str) -> HeaderValue {
    session_cookie_at(token, SystemTime::now())
}

pub fn session_cookie_at(token: &str, now: SystemTime) -> HeaderValue {
    let expires = now + Duration::from_secs(SESSION_TTL_SECS);
    header_value(format!(
        "sessionId={token}; Max-Age={SESSION_TTL_SECS}; Path=/; Expires={}; HttpOnly; SameSite=Lax",
        http_date(expires)
    ))
}

pub fn clear_cookie() -> HeaderValue {
    header_value(
        "sessionId=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; HttpOnly; SameSite=Lax".into(),
    )
}

fn header_value(text: String) -> HeaderValue {
    HeaderValue::from_str(&text).expect("cookie text is ASCII")
}

fn http_date(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .expect("time is after the epoch")
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let weekday = (days + 4).rem_euclid(7) as usize;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[weekday],
        day,
        MONTHS[month as usize - 1],
        year,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}
