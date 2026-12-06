//! Parsing of SMBIOS DeviceLocator / BankLabel strings into channel, slot and socket.

fn tokens(s: &str) -> Vec<String> {
    s.to_ascii_uppercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_u8(s: &str) -> Option<u8> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn channel_letter(s: &str) -> Option<char> {
    let mut it = s.chars();
    let c = it.next()?;
    if c.is_ascii_uppercase() && it.next().is_none() {
        Some(c)
    } else if c.is_ascii_digit() && it.next().is_none() {
        Some((b'A' + c.to_digit(10)? as u8) as char)
    } else {
        None
    }
}

/// Split a token like "B1" into ('B', 1).
fn letter_digits(t: &str) -> Option<(char, u8)> {
    let mut chars = t.chars();
    let c = chars.next()?;
    if !c.is_ascii_uppercase() {
        return None;
    }
    Some((c, parse_u8(chars.as_str())?))
}

/// Parse a DeviceLocator into (channel letter, slot index within the channel).
pub fn parse_locator(locator: &str) -> (Option<char>, Option<u8>) {
    let toks = tokens(locator);
    let mut channel = None;
    let mut slot = None;

    for (i, t) in toks.iter().enumerate() {
        if let Some(rest) = t.strip_prefix("CHANNEL") {
            let r = if rest.is_empty() { toks.get(i + 1).map(String::as_str).unwrap_or("") } else { rest };
            if let Some(c) = channel_letter(r) {
                channel = Some(c);
            } else if let Some((c, n)) = letter_digits(r) {
                channel = Some(c);
                slot = Some(n);
            }
        } else if let Some(rest) = t.strip_prefix("DIMM") {
            let r = if rest.is_empty() { toks.get(i + 1).map(String::as_str).unwrap_or("") } else { rest };
            if let Some(n) = parse_u8(r) {
                slot = Some(n);
            } else if let (None, Some((c, n))) = (channel, letter_digits(r)) {
                channel = Some(c);
                slot = Some(n);
            }
        }
    }
    if channel.is_some() && slot.is_some() {
        return (channel, slot);
    }
    // Generic: last token of the form <letter><digits> ("B1", "A2").
    if channel.is_none() {
        for t in toks.iter().rev() {
            if let Some((c, n)) = letter_digits(t) {
                channel = Some(c);
                if slot.is_none() {
                    slot = Some(n);
                }
                break;
            }
        }
    }
    (channel, slot)
}

/// Socket index (0-based) from BankLabel "NODE n" (n-1), falling back to "CPU n" / "P n"
/// hints in the locator. Defaults to 0.
pub fn parse_socket(bank_label: &str, locator: &str) -> u8 {
    let bank = tokens(bank_label);
    for (i, t) in bank.iter().enumerate() {
        if t == "NODE" {
            if let Some(n) = bank.get(i + 1).and_then(|x| parse_u8(x)) {
                return n.saturating_sub(1);
            }
        } else if let Some(n) = t.strip_prefix("NODE").and_then(parse_u8) {
            return n.saturating_sub(1);
        }
    }
    for t in tokens(locator) {
        if let Some(n) = t.strip_prefix("CPU").and_then(parse_u8) {
            return n.saturating_sub(1);
        }
        if let Some(n) = t.strip_prefix('P').and_then(parse_u8) {
            return n;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locators() {
        assert_eq!(parse_locator("DIMM_B1"), (Some('B'), Some(1)));
        assert_eq!(parse_locator("ChannelA-DIMM0"), (Some('A'), Some(0)));
        assert_eq!(parse_locator("A1"), (Some('A'), Some(1)));
        assert_eq!(parse_locator("CPU1_DIMM_C2"), (Some('C'), Some(2)));
        assert_eq!(parse_locator("P0 CHANNEL A"), (Some('A'), None));
        assert_eq!(parse_locator("DIMMA1"), (Some('A'), Some(1)));
        assert_eq!(parse_locator("P1_DIMM_D0"), (Some('D'), Some(0)));
        assert_eq!(parse_locator("garbage"), (None, None));
        assert_eq!(parse_locator(""), (None, None));
    }

    #[test]
    fn sockets() {
        assert_eq!(parse_socket("NODE 1", "DIMM_B1"), 0);
        assert_eq!(parse_socket("NODE 2", "DIMM_B1"), 1);
        assert_eq!(parse_socket("", "CPU2_DIMM_A1"), 1);
        assert_eq!(parse_socket("BANK 0", "P1_DIMM_A1"), 1);
        assert_eq!(parse_socket("", "DIMM_A1"), 0);
    }
}
