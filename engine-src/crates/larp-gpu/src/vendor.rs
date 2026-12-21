// NR adapter policy adapted from VODKA v0.7.7, GPL-3.0-or-later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Card {
    Legacy,
    Blackwell,
}

// Keep in sync with neuralRenderingGpu in launcher/src/render.ts. Workstation
// numbers overlap across architectures, so require the full family branding.
fn workstation_card(model: &[&str]) -> Option<Card> {
    match model {
        ["PRO", "6000", "BLACKWELL", "WORKSTATION", "EDITION"]
        | [
            "PRO",
            "6000",
            "BLACKWELL",
            "MAX-Q",
            "WORKSTATION",
            "EDITION",
        ]
        | ["PRO", "4000", "BLACKWELL", "SFF", "EDITION"] => return Some(Card::Blackwell),
        _ => {}
    }
    let model = match model {
        [base @ .., "LAPTOP" | "MOBILE", "GPU"] | [base @ .., "LAPTOP" | "MOBILE"] => base,
        _ => model,
    };
    match model {
        [
            "A400" | "A500" | "A1000" | "A2000" | "A3000" | "A4000" | "A4500" | "A5000" | "A5500"
            | "A6000",
        ]
        | ["A1000", "6GB"]
        | ["A2000", "8GB" | "12GB"]
        | ["A3000", "12GB"] => Some(Card::Legacy),
        [
            "2000" | "3000" | "3500" | "4000" | "5000" | "6000",
            "ADA",
            tail @ ..,
        ]
        | ["4000", "SFF", "ADA", tail @ ..]
            if matches!(tail, [] | ["GENERATION"]) =>
        {
            Some(Card::Legacy)
        }
        [
            "PRO",
            "500" | "1000" | "2000" | "3000" | "4000" | "4500" | "5000" | "6000",
            "BLACKWELL",
            tail @ ..,
        ] if matches!(tail, [] | ["GENERATION"]) => Some(Card::Blackwell),
        _ => None,
    }
}

pub(super) fn card(vendor: u32, wine: bool, name: &str) -> Option<Card> {
    if vendor != 0x10de || wine {
        return None;
    }
    let name = name.to_ascii_uppercase();
    let mut parts = name.trim_end_matches('\0').split_ascii_whitespace();
    let mut workstation = parts.clone();
    let first = workstation.next()?;
    if first == "RTX" || (first == "NVIDIA" && workstation.next() == Some("RTX")) {
        return workstation_card(&workstation.collect::<Vec<_>>());
    }
    if !parts.any(|word| word == "GEFORCE") || parts.next() != Some("RTX") {
        return None;
    }
    let model = parts.next()?;
    let digits = model
        .strip_suffix("TI")
        .or_else(|| model.strip_suffix('D'))
        .unwrap_or(model);
    match digits.as_bytes() {
        [b'2'..=b'4', b'0', b'1'..=b'9', b'0'..=b'9'] => Some(Card::Legacy),
        [b'5', b'0', b'1'..=b'9', b'0'..=b'9'] => Some(Card::Blackwell),
        _ => None,
    }
}
