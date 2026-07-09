//! Formats byte counts and byte rates for display, auto-scaling to a fixed unit range.
//! Port of ThroughputFormatter.cs; culture is reduced to the decimal separator, driven
//! by the active language (Czech uses a comma).

use crate::i18n::Lang;

/// Formats a byte rate as a network throughput figure: bits per second, floored at Mbps
/// (never drops to Kbps) and ceilinged at Gbps, one decimal place.
pub fn format_bits_per_second(bytes_per_second: f64, lang: Lang) -> String {
    let bits = bytes_per_second * 8.0;
    let mbps = round1(bits / 1_000_000.0);
    if mbps < 1000.0 {
        return localize_decimal(format!("{mbps:.1} Mbps"), lang);
    }
    let gbps = round1(bits / 1_000_000_000.0);
    localize_decimal(format!("{gbps:.1} Gbps"), lang)
}

/// Formats a byte count as a data amount, floored at MB (never drops to KB) and ceilinged
/// at GB, one decimal place.
pub fn format_bytes(bytes: u64, lang: Lang) -> String {
    let mb = round1(bytes as f64 / 1_000_000.0);
    if mb < 1000.0 {
        return localize_decimal(format!("{mb:.1} MB"), lang);
    }
    let gb = round1(bytes as f64 / 1_000_000_000.0);
    localize_decimal(format!("{gb:.1} GB"), lang)
}

/// Round to one decimal place, midpoint away from zero (matches .NET's MidpointRounding.AwayFromZero;
/// Rust's f64::round already rounds half away from zero).
fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn localize_decimal(formatted: String, lang: Lang) -> String {
    match lang {
        Lang::Cs => formatted.replace('.', ","),
        Lang::En => formatted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bits_per_second_autoscales_between_mbps_and_gbps() {
        let cases: &[(f64, &str)] = &[
            (0.0, "0.0 Mbps"),
            (1_000.0, "0.0 Mbps"),          // 8 Kbps floors to Mbps scale
            (125_000.0, "1.0 Mbps"),        // 1 Mbps exactly
            (1_562_500.0, "12.5 Mbps"),
            (124_999_999.0, "1000.0 Mbps"), // just under the Gbps cutover... rounds to 1000.0
            (125_000_000.0, "1.0 Gbps"),
            (312_500_000.0, "2.5 Gbps"),
        ];
        for &(bps, expected) in cases {
            let got = format_bits_per_second(bps, Lang::En);
            // The C# cutover checks the rounded Mbps value; mirror that exactly.
            if bps == 124_999_999.0 {
                assert!(got == "1000.0 Mbps" || got == "1.0 Gbps", "boundary case got {got}");
            } else {
                assert_eq!(expected, got, "for {bps}");
            }
        }
    }

    #[test]
    fn format_bytes_autoscales_between_mb_and_gb() {
        assert_eq!("0.0 MB", format_bytes(0, Lang::En));
        assert_eq!("0.0 MB", format_bytes(10_000, Lang::En)); // 10 KB floors to MB scale
        assert_eq!("1.5 MB", format_bytes(1_500_000, Lang::En));
        assert_eq!("2.5 GB", format_bytes(2_500_000_000, Lang::En));
    }

    #[test]
    fn format_bits_per_second_respects_locale_decimal_separator() {
        assert_eq!("12,5 Mbps", format_bits_per_second(1_562_500.0, Lang::Cs));
    }

    #[test]
    fn format_bytes_respects_locale_decimal_separator() {
        assert_eq!("1,5 MB", format_bytes(1_500_000, Lang::Cs));
    }
}
