//! The TV's Wi-Fi MAC as typed in the app (what the TV shows under Settings > Network > About, "Wireless MAC
//! address"). Same rules as the CLI's `p2p::normalize_mac`, so the app says "that's not a MAC" before a start fails.

/// `aa:bb:cc:dd:ee:ff` from a MAC typed with `:` or `-` in any case; None for anything else, and for the addresses no
/// device has (all zeros, or a group address).
pub fn normalize(typed: &str) -> Option<String> {
    let bytes: Vec<u8> = typed
        .trim()
        .replace('-', ":")
        .split(':')
        .map(|x| u8::from_str_radix(x, 16))
        .collect::<Result<_, _>>()
        .ok()?;
    let ok = bytes.len() == 6 && bytes.iter().any(|b| *b != 0) && bytes[0] & 1 == 0;
    ok.then(|| {
        bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":")
    })
}

/// What the entry box holds: nothing (fine, the TV is on the network), a MAC, or something that is not one.
#[derive(Debug, PartialEq, Eq)]
pub enum Typed {
    Empty,
    Mac(String),
    Bad,
}

pub fn read(typed: &str) -> Typed {
    if typed.trim().is_empty() {
        Typed::Empty
    } else {
        normalize(typed).map_or(Typed::Bad, Typed::Mac)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize() {
        assert_eq!(
            normalize(" 4C-50-DD-21-8B-C4 ").as_deref(),
            Some("4c:50:dd:21:8b:c4")
        );
        assert_eq!(normalize("4c:50:dd:21:8b"), None);
        assert_eq!(normalize("4c:50:dd:21:8b:c4:00"), None);
        assert_eq!(normalize("4c:50:dd:21:8b:zz"), None);
        assert_eq!(normalize("00:00:00:00:00:00"), None);
        assert_eq!(normalize("ff:ff:ff:ff:ff:ff"), None);
        assert_eq!(normalize("4d:50:dd:21:8b:c4"), None); // group address
        assert_eq!(normalize("TV.roku"), None);
    }

    #[test]
    fn test_read() {
        assert_eq!(read("  "), Typed::Empty);
        assert_eq!(
            read("4c:50:dd:21:8b:c4"),
            Typed::Mac("4c:50:dd:21:8b:c4".into())
        );
        assert_eq!(read("4c:50"), Typed::Bad);
    }
}
