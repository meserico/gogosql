//! Short helpers over `gogosql_localization`: every visible string goes through these.

/// The text of a key in the current culture, borrowed from the static tables: called for every
/// label of every frame, it takes no lock and allocates nothing.
pub fn t(key: &str) -> &'static str {
    gogosql_localization::text(key)
}

/// The text of a key formatted with arguments (`{0}`, `{1}`…).
pub fn tf(key: &str, args: &[&dyn ToString]) -> String {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    gogosql_localization::trf(key, &args)
}

/// Formats with already-owned string arguments (notification and task titles).
pub fn tf_strings(key: &str, args: &[String]) -> String {
    gogosql_localization::trf(key, args)
}

/// The elapsed time the way the result footers show it: `0.00 s` from a second, `N ms` below.
pub fn format_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs >= 1.0 {
        format!("{secs:.2} s")
    } else {
        format!("{:.0} ms", elapsed.as_secs_f64() * 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn elapsed_switches_unit_at_one_second() {
        assert_eq!(format_elapsed(Duration::from_millis(250)), "250 ms");
        assert_eq!(format_elapsed(Duration::from_millis(1500)), "1.50 s");
    }
}
