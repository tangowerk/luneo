//! Make, model and serial of a monitor from its EDID (W8), as libdisplay-info (Hyprland's
//! `desc:`) names them: so a `[[output]]` entry `desc:iiyama Corporation PL3493WQ 0000000000042`
//! migrated from Hyprland finds the same monitor here.
//!
//! - make: the PNP manufacturer's name from hwdata's pnp.ids, else the three-letter code;
//! - model: the display product name descriptor, else the product code as `0x%04X`;
//! - serial: the serial string descriptor, else the serial number as `0x%08X` (none when 0).

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ident {
    pub make: String,
    pub model: String,
    pub serial: String,
}

const PNP_IDS: &str = "/usr/share/hwdata/pnp.ids";

pub fn parse(edid: &[u8]) -> Option<Ident> {
    if edid.len() < 128 || edid[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] {
        return None;
    }
    let m = u16::from_be_bytes([edid[8], edid[9]]);
    let code: String = [(m >> 10) & 31, (m >> 5) & 31, m & 31].iter().map(|c| (b'A' + *c as u8 - 1) as char).collect();
    let product = u16::from_le_bytes([edid[10], edid[11]]);
    let serial_no = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);
    let (mut name, mut serial) = (None, None);
    for d in edid[54..126].chunks(18) {
        if d[0] != 0 || d[1] != 0 {
            continue; // a detailed timing
        }
        let text = || {
            let t: String = d[5..18].iter().take_while(|b| **b != 0x0a).map(|b| *b as char).collect();
            Some(t.trim_end().to_string()).filter(|t| !t.is_empty())
        };
        match d[3] {
            0xfc => name = name.or_else(text),
            0xff => serial = serial.or_else(text),
            _ => {}
        }
    }
    Some(Ident {
        make: pnp_name(&code).unwrap_or(code),
        model: name.unwrap_or_else(|| format!("0x{product:04X}")),
        serial: serial.or_else(|| (serial_no != 0).then(|| format!("0x{serial_no:08X}"))).unwrap_or_default(),
    })
}

/// The manufacturer's name for a PNP id (hwdata).
fn pnp_name(code: &str) -> Option<String> {
    let ids = std::fs::read_to_string(PNP_IDS).ok()?;
    pnp_lookup(&ids, code)
}

fn pnp_lookup(ids: &str, code: &str) -> Option<String> {
    ids.lines().find_map(|l| l.strip_prefix(code)?.strip_prefix('\t').map(|n| n.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A base block with manufacturer `code`, product, serial number and descriptors.
    fn edid(code: &str, product: u16, serial: u32, descs: &[(u8, &str)]) -> Vec<u8> {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        let c: Vec<u16> = code.bytes().map(|b| (b - b'A' + 1) as u16).collect();
        e[8..10].copy_from_slice(&((c[0] << 10) | (c[1] << 5) | c[2]).to_be_bytes());
        e[10..12].copy_from_slice(&product.to_le_bytes());
        e[12..16].copy_from_slice(&serial.to_le_bytes());
        // The first descriptor is the preferred timing (pixel clock non-zero).
        e[54] = 1;
        for (i, (tag, text)) in descs.iter().enumerate() {
            let d = 54 + 18 * (i + 1);
            e[d + 3] = *tag;
            let mut t: Vec<u8> = text.bytes().collect();
            t.push(0x0a);
            t.resize(13, 0x20);
            e[d + 5..d + 18].copy_from_slice(&t[..13]);
        }
        e
    }

    #[test]
    fn descriptors_win() {
        let id = parse(&edid("IVM", 0x6620, 0x1234, &[(0xfc, "PL3493WQ"), (0xff, "0000000000042")])).unwrap();
        assert_eq!((id.model.as_str(), id.serial.as_str()), ("PL3493WQ", "0000000000042"));
        assert!(id.make == "iiyama Corporation" || id.make == "IVM", "{}", id.make);
    }

    #[test]
    fn codes_without_descriptors() {
        let id = parse(&edid("LEN", 0x40a0, 0, &[])).unwrap();
        assert_eq!((id.model.as_str(), id.serial.as_str()), ("0x40A0", ""));
        let id = parse(&edid("ZZZ", 1, 0xdeadbeef, &[])).unwrap();
        assert_eq!(id.serial, "0xDEADBEEF");
        assert!(!id.make.is_empty());
        assert_eq!(parse(&[0u8; 64]), None);
    }

    #[test]
    fn pnp_table() {
        let ids = "IVM\tiiyama Corporation\nLEN\tLenovo Group Limited\n";
        assert_eq!(pnp_lookup(ids, "LEN").as_deref(), Some("Lenovo Group Limited"));
        assert_eq!(pnp_lookup(ids, "LE"), None);
        assert_eq!(pnp_lookup(ids, "XYZ"), None);
    }
}
