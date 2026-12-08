//! Rules for names that become file names, shared by every crate that names a file after
//! something the user or a plugin chose.

/// Where the device part of `stem` ends when Windows reserves it for a device (`CON`, `NUL`,
/// `COM1`…), `None` otherwise. The part before the first dot counts, case ignored: `con.orders`
/// names the console as well.
pub fn reserved_device_name_end(stem: &str) -> Option<usize> {
    let base = stem.split('.').next().unwrap_or_default();
    let upper = base.trim_end().to_ascii_uppercase();
    let reserved = match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => {
            upper.len() == 4
                && matches!(&upper.as_bytes()[..3], b"COM" | b"LPT")
                && matches!(upper.as_bytes()[3], b'1'..=b'9')
        }
    };
    reserved.then_some(base.trim_end().len())
}

/// Whether Windows would take a file named `stem` (with any extension) for a device.
pub fn is_reserved_device_name(stem: &str) -> bool {
    reserved_device_name_end(stem).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_are_found_before_the_first_dot() {
        assert_eq!(reserved_device_name_end("con"), Some(3));
        assert!(is_reserved_device_name("aux.tools"));
        assert!(is_reserved_device_name("COM1"));
        assert!(!is_reserved_device_name("com10"));
        assert!(!is_reserved_device_name("console"));
    }
}
