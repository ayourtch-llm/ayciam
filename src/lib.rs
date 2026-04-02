/// Normalize a MAC address to uppercase with no delimiters.
pub fn normalize_mac(mac: &str) -> String {
    mac.chars()
        .filter(|c| !matches!(c, ':' | '-' | '.'))
        .collect::<String>()
        .to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_colon_separated() {
        assert_eq!(normalize_mac("aa:bb:cc:dd:ee:ff"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_dash_separated() {
        assert_eq!(normalize_mac("AA-BB-CC-DD-EE-FF"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_dot_separated() {
        assert_eq!(normalize_mac("aabb.ccdd.eeff"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_mixed_case() {
        assert_eq!(normalize_mac("Aa:Bb:Cc:Dd:Ee:Ff"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_already_normalized() {
        assert_eq!(normalize_mac("AABBCCDDEEFF"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_mixed_delimiters() {
        assert_eq!(normalize_mac("aa:bb-cc.dd:ee-ff"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_empty_string() {
        assert_eq!(normalize_mac(""), "");
    }

    #[test]
    fn test_lowercase_no_delimiters() {
        assert_eq!(normalize_mac("aabbccddeeff"), "AABBCCDDEEFF");
    }
}
