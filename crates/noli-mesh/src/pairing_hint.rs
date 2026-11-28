//! Bounded QR pairing hints (noli#27).
//!
//! A hint names one Noli server so a phone that scans it can preselect that
//! server among the ones its own discovery found. It is a convenience, not a
//! credential: it carries the server's application-key fingerprint (its
//! instance id), its display name and an expiry, and nothing a peer could use
//! to authenticate, connect, pair or run anything. No server or helper request
//! accepts it. Pairing still runs the full comparison flow: the phone starts a
//! request, both devices show the same emoji, this host approves locally (in
//! its desktop app or with `noli-server mesh approve`), and the phone confirms
//! within the two-minute window.
//!
//! The format is published in `@melonsmasher/noli-contracts` (`PairingHint`,
//! `decodePairingHint`) and pinned by the shared vectors in
//! `packages/contracts/src/__fixtures__/pairing-hint/vectors.json`, which both
//! this producer and the contracts decoder are tested against.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::MeshStatus;

/// The hint format this producer writes. A scanner rejects any other value.
pub const PAIRING_HINT_VERSION: u32 = 1;
/// The largest payload a scanner accepts, in UTF-8 bytes. A valid hint is
/// at most 467 bytes (an 80-character name of four-byte characters), so
/// the bound never truncates one.
pub const PAIRING_HINT_MAX_BYTES: usize = 512;
/// How long after it is made a hint stays valid.
pub const PAIRING_HINT_LIFETIME_MS: i64 = 10 * 60 * 1000;
/// Mesh Core's display-name bound, in Unicode scalar values.
pub const PAIRING_HINT_NAME_MAX_CHARS: usize = 80;
/// The ECI designator for UTF-8 (ISO/IEC 18004 and AIM ECI 26).
const ECI_UTF8: u32 = 26;
/// The white border a scanner needs around the modules, in modules.
const QUIET_ZONE: usize = 4;

/// What a pairing QR code says, as compact JSON in field order. It selects a
/// server; it grants nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairingHint {
    /// The format version, [`PAIRING_HINT_VERSION`]. The key also marks the
    /// payload as a Noli pairing hint.
    #[schemars(extend("const" = 1))]
    pub noli_pairing_hint: u32,
    /// The server's instance id: the SHA-256 of its application public key
    /// (SPKI), lowercase hex. A scanner preselects only the discovered
    /// server that proved this key, and pairing still compares emoji.
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    pub instance_id: String,
    /// The server's display name as discovery reports it, normalized by
    /// [`display_name`]: a label for messages, never identity.
    #[schemars(length(min = 1, max = 80))]
    pub name: String,
    /// Unix milliseconds after which a scanner rejects the hint.
    pub expires_ms: i64,
}

/// Why this device can't show a pairing hint now.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairingHintError {
    #[error("Noli Mesh isn't online on this device. Connect it to Tailscale, then show the pairing code again.")]
    Offline,
    #[error("Noli Mesh reported no valid application key for this device.")]
    Identity,
    #[error("The pairing code is larger than Noli Mobile accepts.")]
    Oversized,
}

impl PairingHint {
    /// A hint for this device's own status, valid for
    /// [`PAIRING_HINT_LIFETIME_MS`] from `now_ms`. Only an online node gets
    /// one: a phone can't find a server that isn't on the tailnet.
    pub fn for_status(status: &MeshStatus, now_ms: i64) -> Result<Self, PairingHintError> {
        if !status.enabled || status.state != "online" {
            return Err(PairingHintError::Offline);
        }
        Self::new(&status.instance_id, &status.name, now_ms)
    }

    pub fn new(instance_id: &str, name: &str, now_ms: i64) -> Result<Self, PairingHintError> {
        if instance_id.len() != 64 || !instance_id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(PairingHintError::Identity);
        }
        Ok(Self {
            noli_pairing_hint: PAIRING_HINT_VERSION,
            instance_id: instance_id.to_owned(),
            name: display_name(name),
            expires_ms: now_ms.saturating_add(PAIRING_HINT_LIFETIME_MS),
        })
    }

    /// The exact QR payload: compact JSON, at most [`PAIRING_HINT_MAX_BYTES`].
    pub fn payload(&self) -> Result<String, PairingHintError> {
        let payload = serde_json::to_string(self).map_err(|_| PairingHintError::Oversized)?;
        if payload.len() > PAIRING_HINT_MAX_BYTES {
            return Err(PairingHintError::Oversized);
        }
        Ok(payload)
    }
}

/// The name a phone's discovery shows for `name`, as one canonical form the
/// producer writes and `decodePairingHint` (packages/contracts) requires:
///
/// 1. Remove control characters: U+0000-U+001F and U+007F-U+009F, the set
///    Go's `unicode.IsControl` removes in Mesh Core's `cleanName`.
/// 2. Trim leading and trailing [`is_name_space`] characters, the set Go's
///    `strings.TrimSpace` trims there.
/// 3. Keep at most [`PAIRING_HINT_NAME_MAX_CHARS`] characters.
/// 4. Trim trailing spaces again (Mesh Core doesn't; only a name whose
///    80th character is a space differs), so the result is canonical.
/// 5. An empty result is `Noli`.
///
/// Both implementations spell the sets out instead of calling `trim`, since
/// Rust's and JavaScript's whitespace sets differ (U+FEFF, for one).
pub fn display_name(name: &str) -> String {
    let cleaned: Vec<char> = name.chars().filter(|&c| !is_name_control(c)).collect();
    let start = cleaned.iter().position(|&c| !is_name_space(c)).unwrap_or(cleaned.len());
    let end = cleaned.iter().rposition(|&c| !is_name_space(c)).map_or(start, |last| last + 1);
    let mut bounded: Vec<char> = cleaned[start..end].iter().copied().take(PAIRING_HINT_NAME_MAX_CHARS).collect();
    while bounded.last().is_some_and(|&c| is_name_space(c)) {
        bounded.pop();
    }
    if bounded.is_empty() { "Noli".to_owned() } else { bounded.into_iter().collect() }
}

/// The control characters Mesh Core removes from names: C0, DEL and C1.
fn is_name_control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}')
}

/// The whitespace Mesh Core trims from names: Go's `unicode.IsSpace`.
fn is_name_space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}')
}

/// The QR data for `payload`: one UTF-8 ECI, then the whole payload as a
/// single byte segment, in the smallest version that holds it at level M.
/// Automatic mode selection would put some UTF-8 byte pairs (`意` is
/// E6 84 8F) in Kanji segments, which scanners read as Shift JIS.
fn qr_bits(payload: &[u8]) -> Result<qrcode::bits::Bits, PairingHintError> {
    (1..=40)
        .find_map(|version| {
            let mut bits = qrcode::bits::Bits::new(qrcode::Version::Normal(version));
            bits.push_eci_designator(ECI_UTF8).ok()?;
            bits.push_byte_data(payload).ok()?;
            bits.push_terminator(qrcode::EcLevel::M).ok()?;
            Some(bits)
        })
        .ok_or(PairingHintError::Oversized)
}

/// A hint with its exact payload and QR modules, for local display only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PairingHintCode {
    pub hint: PairingHint,
    /// What the QR code encodes: `hint` as compact JSON.
    pub payload: String,
    /// The code's modules, row by row: as many rows as each row has
    /// characters, `1` dark and `0` light, without the four-module quiet
    /// zone a renderer adds around them.
    pub rows: Vec<String>,
}

impl PairingHintCode {
    pub fn new(hint: PairingHint) -> Result<Self, PairingHintError> {
        let payload = hint.payload()?;
        let code = qrcode::QrCode::with_bits(qr_bits(payload.as_bytes())?, qrcode::EcLevel::M)
            .map_err(|_| PairingHintError::Oversized)?;
        let rows = code
            .to_colors()
            .chunks(code.width())
            .map(|row| row.iter().map(|color| if *color == qrcode::Color::Dark { '1' } else { '0' }).collect())
            .collect();
        Ok(Self { hint, payload, rows })
    }

    /// How many terminal columns [`Self::terminal`] draws per line.
    pub fn terminal_columns(&self) -> usize {
        self.rows.len() + 2 * QUIET_ZONE
    }

    /// The code for a terminal: black modules on white, whatever the
    /// terminal's colours, two module rows per line, with the quiet zone.
    /// Each line is [`Self::terminal_columns`] wide; a narrower terminal
    /// wraps it into something no camera reads, so check first.
    pub fn terminal(&self) -> String {
        const STYLE: &str = "\x1b[38;5;16;48;5;231m";
        const RESET: &str = "\x1b[0m";
        let width = self.rows.len();
        let dark = |x: usize, y: usize| -> bool {
            x >= QUIET_ZONE && y >= QUIET_ZONE && x < QUIET_ZONE + width && y < QUIET_ZONE + width
                && self.rows[y - QUIET_ZONE].as_bytes().get(x - QUIET_ZONE) == Some(&b'1')
        };
        let side = self.terminal_columns();
        let mut out = String::new();
        for y in (0..side).step_by(2) {
            out.push_str(STYLE);
            for x in 0..side {
                out.push(match (dark(x, y), y + 1 < side && dark(x, y + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                });
            }
            out.push_str(RESET);
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::Value;

    use super::*;

    const VECTORS: &str = include_str!("../../../packages/contracts/src/__fixtures__/pairing-hint/vectors.json");
    const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const NOW: i64 = 1_800_000_000_000;

    fn vectors() -> Value {
        serde_json::from_str(VECTORS).unwrap()
    }

    fn status(enabled: bool, state: &str) -> MeshStatus {
        MeshStatus { enabled, state: state.into(), instance_id: ID.into(), name: "studio".into(), ..MeshStatus::disabled() }
    }

    #[test]
    fn limits_match_the_published_vectors() {
        let shared = vectors();
        assert_eq!(shared["version"], PAIRING_HINT_VERSION);
        assert_eq!(shared["max_bytes"], PAIRING_HINT_MAX_BYTES);
        assert_eq!(shared["lifetime_ms"], PAIRING_HINT_LIFETIME_MS);
        assert_eq!(shared["name_max_chars"], PAIRING_HINT_NAME_MAX_CHARS);
    }

    /// The producer writes exactly the bytes the contracts decoder is tested to accept.
    #[test]
    fn produces_the_published_payloads() {
        let shared = vectors();
        let valid = shared["valid"].as_array().unwrap();
        assert!(valid.len() >= 3);
        for case in valid {
            let made = &case["made"];
            let hint = PairingHint::new(
                made["instance_id"].as_str().unwrap(),
                made["name"].as_str().unwrap(),
                made["now_ms"].as_i64().unwrap(),
            )
            .unwrap();
            assert_eq!(hint.payload().unwrap(), case["payload"].as_str().unwrap(), "{}", case["description"]);
        }
    }

    #[test]
    fn only_an_online_node_with_a_valid_key_gets_a_hint() {
        assert!(PairingHint::for_status(&status(true, "online"), NOW).is_ok());
        for (enabled, state) in [(false, "online"), (true, "needs_login"), (true, "starting"), (false, "disabled"), (true, "error")] {
            assert_eq!(PairingHint::for_status(&status(enabled, state), NOW), Err(PairingHintError::Offline), "{state}");
        }
        for id in ["", "abc", &ID.to_uppercase(), &format!("{}g", &ID[..63]), &format!("{ID}0")] {
            let mut online = status(true, "online");
            online.instance_id = id.into();
            assert_eq!(PairingHint::for_status(&online, NOW), Err(PairingHintError::Identity), "{id:?}");
        }
    }

    #[test]
    fn names_are_cleaned_as_discovery_shows_them() {
        assert_eq!(display_name("  Evil\u{1b}]0;owned\u{7}Mac \n"), "Evil]0;ownedMac");
        assert_eq!(display_name(" \t\u{0} "), "Noli");
        assert_eq!(display_name(&"é".repeat(81)).chars().count(), 80);
        // Go's IsSpace, not Rust's or JavaScript's trim: U+FEFF and bidi controls stay, as in discovery.
        assert_eq!(display_name("studio\u{feff}"), "studio\u{feff}");
        assert_eq!(display_name("\u{202e}oiduts"), "\u{202e}oiduts");
        assert_eq!(display_name("\u{a0}\u{2028}stu\u{2028}dio\u{3000}\u{85}"), "stu\u{2028}dio");
        // Truncation never leaves a trailing space for the decoder to refuse.
        assert_eq!(display_name(&format!("{} bc", "a".repeat(79))), "a".repeat(79));
    }

    /// Every space and control the rule names, and characters either trim
    /// would also take, handled exactly as the rule says.
    #[test]
    fn the_name_rule_spells_out_its_sets() {
        for c in ['\t', '\n', '\u{b}', '\u{c}', '\r', ' ', '\u{85}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}'] {
            assert!(is_name_space(c), "{c:?}");
        }
        for c in ['\u{feff}', '\u{200b}', '\u{180e}', '\u{202e}', '\u{2066}', 'a'] {
            assert!(!is_name_space(c), "{c:?}");
        }
        for c in ['\u{0}', '\u{1f}', '\u{7f}', '\u{85}', '\u{9f}'] {
            assert!(is_name_control(c), "{c:?}");
        }
        for c in [' ', '\u{a0}', '\u{feff}', '\u{202e}', '\u{2028}'] {
            assert!(!is_name_control(c), "{c:?}");
        }
    }

    #[test]
    fn the_largest_possible_hint_fits_the_bound() {
        for name in ["\u{1F600}".repeat(200), "\"".repeat(200), "\\".repeat(200), "\u{7f}a".repeat(200)] {
            let hint = PairingHint::new(ID, &name, i64::MAX).unwrap();
            let payload = hint.payload().unwrap();
            assert!(payload.len() <= PAIRING_HINT_MAX_BYTES, "{} bytes", payload.len());
            assert!(PairingHintCode::new(hint).is_ok());
        }
    }

    /// Terminal widths for the smallest and the largest hint.
    #[test]
    fn terminal_widths_run_from_57_to_93_columns() {
        let columns = |name: &str| PairingHintCode::new(PairingHint::new(ID, name, NOW).unwrap()).unwrap().terminal_columns();
        assert_eq!(columns(""), 57);
        assert_eq!(columns(&"\u{1F600}".repeat(80)), 93);
    }

    /// Negative control: a hint carries the four fields and nothing a helper
    /// or server would act on. It isn't a mesh request, so no local or remote
    /// control path can take it as pairing, approval or a dial.
    #[test]
    fn a_hint_carries_no_authority() {
        let payload = PairingHint::new(ID, "studio", NOW).unwrap().payload().unwrap();
        let value: Value = serde_json::from_str(&payload).unwrap();
        let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["expires_ms", "instance_id", "name", "noli_pairing_hint"]);
        assert!(serde_json::from_str::<crate::MeshRequest>(&payload).is_err());
        assert_eq!(value["expires_ms"], NOW + PAIRING_HINT_LIFETIME_MS);
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Segment {
        Eci(usize),
        Byte(Vec<u8>),
        /// Numeric (1), alphanumeric (2) or Kanji (8): no scanner reads these as UTF-8 bytes.
        Other(usize),
    }

    /// The segments of QR data bits as ISO/IEC 18004 (and ZXing's
    /// `DecodedBitStreamParser`) reads them. A scanner turns a byte segment
    /// after ECI 26 into UTF-8 text and a Kanji segment into Shift JIS.
    fn segments(bits: qrcode::bits::Bits) -> Vec<Segment> {
        let qrcode::Version::Normal(version) = bits.version() else { panic!("a Micro QR code") };
        let size = |small: usize, medium: usize, large: usize| match version { ..=9 => small, 10..=26 => medium, _ => large };
        let data = bits.into_bytes();
        let mut position = 0;
        let mut take = |count: usize| -> usize {
            let value = (position..position + count).fold(0, |value, bit| (value << 1) | usize::from((data[bit / 8] >> (7 - bit % 8)) & 1));
            position += count;
            value
        };
        let mut out = Vec::new();
        loop {
            match take(4) {
                0 => return out,
                7 => out.push(Segment::Eci(take(8))),
                4 => {
                    let count = take(size(8, 16, 16));
                    out.push(Segment::Byte((0..count).map(|_| u8::try_from(take(8)).unwrap()).collect()));
                }
                1 => {
                    let count = take(size(10, 12, 14));
                    take(count / 3 * 10 + [0, 4, 7][count % 3]);
                    out.push(Segment::Other(1));
                }
                2 => {
                    let count = take(size(9, 11, 13));
                    take(count / 2 * 11 + count % 2 * 6);
                    out.push(Segment::Other(2));
                }
                8 => {
                    let count = take(size(8, 10, 12));
                    take(count * 13);
                    out.push(Segment::Other(8));
                }
                mode => panic!("mode {mode}"),
            }
        }
    }

    /// The whole payload is one UTF-8 byte segment, so a scanner reads back
    /// exactly the JSON, whatever the name holds. `意` (E6 84 8F) is the
    /// control: automatic mode selection puts its bytes in Kanji segments.
    #[test]
    fn the_payload_is_one_utf8_byte_segment() {
        for name in ["studio", "意".repeat(80).as_str(), "Büro 0123456789 ABCDEFGH", "\u{1F600}".repeat(80).as_str()] {
            let payload = PairingHint::new(ID, name, NOW).unwrap().payload().unwrap();
            assert_eq!(segments(qr_bits(payload.as_bytes()).unwrap()), [Segment::Eci(26), Segment::Byte(payload.clone().into_bytes())], "{name}");
            // The drawn modules are these bits, not another encoding of the payload.
            let code = PairingHintCode::new(PairingHint::new(ID, name, NOW).unwrap()).unwrap();
            let expected = qrcode::QrCode::with_bits(qr_bits(payload.as_bytes()).unwrap(), qrcode::EcLevel::M).unwrap();
            let drawn: Vec<bool> = code.rows.iter().flat_map(|row| row.bytes().map(|b| b == b'1')).collect();
            assert_eq!(drawn, expected.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect::<Vec<_>>(), "{name}");
        }
        let kanji = PairingHint::new(ID, &"意".repeat(80), NOW).unwrap().payload().unwrap();
        let automatic = qrcode::bits::encode_auto(kanji.as_bytes(), qrcode::EcLevel::M).unwrap();
        assert!(segments(automatic).contains(&Segment::Other(8)));
    }

    /// The QR modules decode to the payload, and the terminal rendering shows those modules.
    #[test]
    fn the_qr_code_encodes_the_payload() {
        let code = PairingHintCode::new(PairingHint::new(ID, "Studio \u{1F600} Mac 意意", NOW).unwrap()).unwrap();
        let width = code.rows.len();
        assert!(code.rows.iter().all(|row| row.len() == width && row.bytes().all(|b| b == b'0' || b == b'1')));
        // Render 4 px per module with the quiet zone, then decode it as a camera would.
        let (scale, quiet) = (4, 4);
        let side = (width + 2 * quiet) * scale;
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| {
            let (mx, my) = (x / scale, y / scale);
            let dark = mx >= quiet && my >= quiet && mx < quiet + width && my < quiet + width
                && code.rows[my - quiet].as_bytes()[mx - quiet] == b'1';
            if dark { 0 } else { 255 }
        });
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1);
        let (_, decoded) = grids[0].decode().unwrap();
        assert_eq!(decoded, code.payload);

        let terminal = code.terminal();
        let lines: Vec<&str> = terminal.lines().collect();
        assert_eq!(code.terminal_columns(), width + 8);
        assert_eq!(lines.len(), (width + 8).div_ceil(2));
        for (index, line) in lines.iter().enumerate() {
            let body = line.strip_prefix("\x1b[38;5;16;48;5;231m").unwrap().strip_suffix("\x1b[0m").unwrap();
            let cells: Vec<char> = body.chars().collect();
            assert_eq!(cells.len(), code.terminal_columns());
            for (x, cell) in cells.iter().enumerate() {
                let module = |y: usize| {
                    y >= 4 && y < width + 4 && x >= 4 && x < width + 4 && code.rows[y - 4].as_bytes()[x - 4] == b'1'
                };
                let expected = match (module(index * 2), module(index * 2 + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                };
                assert_eq!(*cell, expected, "line {index}, column {x}");
            }
        }
    }
}
