//! Display formatting. Everything appends to a caller-owned `String` so table cells and
//! tiles can be formatted every tick without allocating, and rounds half away from zero the
//! way the previous (.NET) build's "0.0" format strings did.

const BYTE_UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
const BIT_RATE_UNITS: [&str; 5] = ["bps", "Kbps", "Mbps", "Gbps", "Tbps"];

/// Appends `value` with a fixed number of decimals (0 to 6).
pub fn push_fixed(out: &mut String, value: f64, decimals: u32) {
    if !value.is_finite() {
        out.push('0');
        return;
    }

    let scale = 10u64.pow(decimals.min(6));
    // .NET first rounds a double to 15 significant digits and then applies the format, so a
    // value a hair under a tie (0.15, 4.675) rounds up. The tiny relative bias reproduces that.
    let scaled = value.abs() * scale as f64;
    let scaled = (scaled + scaled * 2.0e-15).round();
    // Values this large never reach the UI; keep the arithmetic in range regardless.
    let scaled = if scaled >= 9.0e18 { 9_000_000_000_000_000_000 } else { scaled as u64 };
    if value < 0.0 && scaled != 0 {
        out.push('-');
    }

    push_u64(out, scaled / scale);
    if decimals > 0 {
        out.push('.');
        let fraction = scaled % scale;
        let mut divisor = scale / 10;
        while divisor > 0 {
            out.push((b'0' + ((fraction / divisor) % 10) as u8) as char);
            divisor /= 10;
        }
    }
}

pub fn push_u64(out: &mut String, mut value: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    while count > 0 {
        count -= 1;
        out.push(digits[count] as char);
    }
}

pub fn push_i64(out: &mut String, value: i64) {
    if value < 0 {
        out.push('-');
    }
    push_u64(out, value.unsigned_abs());
}

/// "12.3%"
pub fn push_percent(out: &mut String, value: f64) {
    push_fixed(out, value, 1);
    out.push('%');
}

/// "12%"
pub fn push_percent_whole(out: &mut String, value: f64) {
    push_fixed(out, value, 0);
    out.push('%');
}

/// "512 B", "1.5 MB": binary units, one decimal above bytes.
pub fn push_bytes(out: &mut String, value: i64) {
    push_scaled(out, value as f64, 1024.0, &BYTE_UNITS);
}

pub fn push_bytes_u64(out: &mut String, value: u64) {
    push_bytes(out, value.min(i64::MAX as u64) as i64);
}

/// "1.0 Gbps": decimal units, as link speeds are quoted.
pub fn push_bits_per_second(out: &mut String, bits_per_second: i64) {
    push_scaled(out, bits_per_second as f64, 1000.0, &BIT_RATE_UNITS);
}

fn push_scaled(out: &mut String, value: f64, step: f64, units: &[&str; 5]) {
    let mut current = value;
    let mut unit = 0;
    while current.abs() >= step && unit < units.len() - 1 {
        current /= step;
        unit += 1;
    }

    push_fixed(out, current, if unit == 0 { 0 } else { 1 });
    out.push(' ');
    out.push_str(units[unit]);
}

/// "3d 4h 5m", or "4h 5m" under a day.
pub fn push_duration(out: &mut String, milliseconds: u64) {
    let total_minutes = milliseconds / 60_000;
    let days = total_minutes / (24 * 60);
    let hours = (total_minutes / 60) % 24;
    let minutes = total_minutes % 60;
    if days >= 1 {
        push_u64(out, days);
        out.push_str("d ");
    }
    push_u64(out, hours);
    out.push_str("h ");
    push_u64(out, minutes);
    out.push('m');
}

pub fn fixed(value: f64, decimals: u32) -> String {
    let mut out = String::new();
    push_fixed(&mut out, value, decimals);
    out
}

pub fn percent(value: f64) -> String {
    let mut out = String::new();
    push_percent(&mut out, value);
    out
}

pub fn bytes(value: i64) -> String {
    let mut out = String::new();
    push_bytes(&mut out, value);
    out
}

pub fn bytes_u64(value: u64) -> String {
    let mut out = String::new();
    push_bytes_u64(&mut out, value);
    out
}

pub fn bits_per_second(value: i64) -> String {
    let mut out = String::new();
    push_bits_per_second(&mut out, value);
    out
}

pub fn duration(milliseconds: u64) -> String {
    let mut out = String::new();
    push_duration(&mut out, milliseconds);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_has_one_decimal() {
        assert_eq!(percent(0.0), "0.0%");
        assert_eq!(percent(12.34), "12.3%");
        assert_eq!(percent(99.96), "100.0%");
        assert_eq!(percent(0.05), "0.1%");
    }

    #[test]
    fn fixed_rounds_half_away_from_zero() {
        assert_eq!(fixed(0.25, 1), "0.3");
        assert_eq!(fixed(2.5, 0), "3");
        assert_eq!(fixed(4.675, 2), "4.68");
        assert_eq!(fixed(-1.25, 1), "-1.3");
        assert_eq!(fixed(-0.01, 1), "0.0");
        assert_eq!(fixed(f64::NAN, 1), "0");
        assert_eq!(fixed(3.0, 2), "3.00");
    }

    #[test]
    fn bytes_use_binary_units() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1024), "1.0 KB");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
        assert_eq!(bytes(i64::MAX), "8388608.0 TB");
        assert_eq!(bytes_u64(u64::MAX), "8388608.0 TB");
    }

    #[test]
    fn bit_rates_use_decimal_units() {
        assert_eq!(bits_per_second(0), "0 bps");
        assert_eq!(bits_per_second(999), "999 bps");
        assert_eq!(bits_per_second(1_000_000_000), "1.0 Gbps");
        assert_eq!(bits_per_second(2_500_000_000), "2.5 Gbps");
    }

    #[test]
    fn durations_drop_days_under_a_day() {
        assert_eq!(duration(0), "0h 0m");
        assert_eq!(duration(5 * 3_600_000 + 7 * 60_000), "5h 7m");
        assert_eq!(duration(3 * 86_400_000 + 4 * 3_600_000 + 5 * 60_000), "3d 4h 5m");
    }
}
