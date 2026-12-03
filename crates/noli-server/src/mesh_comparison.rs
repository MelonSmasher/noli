//! Pairing comparison emoji for the CLI (noli#328).
//!
//! The mesh helper shows a pairing's 64 TLS-exporter bits as lowercase
//! `xxxx-xxxx-xxxx-xxxx`, computed on each device and never sent. People
//! compare 11 emoji instead, as in Element: read big-endian, the bits are ten
//! 6-bit indices and a final 4-bit one into the Matrix SAS emoji table, so no
//! bit is lost. This is the same mapping as `comparisonEmoji` in
//! `@melonsmasher/noli-presentation/pairing`; both are tested against
//! `packages/presentation/src/__fixtures__/pairing/comparison-vectors.json`.
//!
//! The table is the Matrix specification's `data-definitions/sas-emoji.json`
//! (Apache-2.0); see `packages/presentation/src/pairing/LICENSE`.

use noli_mesh::Pairing;

/// How many emoji one pairing shows.
pub(crate) const COMPARISON_EMOJI_COUNT: usize = 11;

/// The Matrix SAS emoji and their English names, in index order. U+FE0F makes
/// the seven text-default symbols render as emoji.
pub(crate) const SAS_EMOJI: [(&str, &str); 64] = [
    ("🐶", "Dog"),
    ("🐱", "Cat"),
    ("🦁", "Lion"),
    ("🐎", "Horse"),
    ("🦄", "Unicorn"),
    ("🐷", "Pig"),
    ("🐘", "Elephant"),
    ("🐰", "Rabbit"),
    ("🐼", "Panda"),
    ("🐓", "Rooster"),
    ("🐧", "Penguin"),
    ("🐢", "Turtle"),
    ("🐟", "Fish"),
    ("🐙", "Octopus"),
    ("🦋", "Butterfly"),
    ("🌷", "Flower"),
    ("🌳", "Tree"),
    ("🌵", "Cactus"),
    ("🍄", "Mushroom"),
    ("🌏", "Globe"),
    ("🌙", "Moon"),
    ("☁\u{FE0F}", "Cloud"),
    ("🔥", "Fire"),
    ("🍌", "Banana"),
    ("🍎", "Apple"),
    ("🍓", "Strawberry"),
    ("🌽", "Corn"),
    ("🍕", "Pizza"),
    ("🎂", "Cake"),
    ("❤\u{FE0F}", "Heart"),
    ("😀", "Smiley"),
    ("🤖", "Robot"),
    ("🎩", "Hat"),
    ("👓", "Glasses"),
    ("🔧", "Spanner"),
    ("🎅", "Santa"),
    ("👍", "Thumbs Up"),
    ("☂\u{FE0F}", "Umbrella"),
    ("⌛", "Hourglass"),
    ("⏰", "Clock"),
    ("🎁", "Gift"),
    ("💡", "Light Bulb"),
    ("📕", "Book"),
    ("✏\u{FE0F}", "Pencil"),
    ("📎", "Paperclip"),
    ("✂\u{FE0F}", "Scissors"),
    ("🔒", "Lock"),
    ("🔑", "Key"),
    ("🔨", "Hammer"),
    ("☎\u{FE0F}", "Telephone"),
    ("🏁", "Flag"),
    ("🚂", "Train"),
    ("🚲", "Bicycle"),
    ("✈\u{FE0F}", "Aeroplane"),
    ("🚀", "Rocket"),
    ("🏆", "Trophy"),
    ("⚽", "Ball"),
    ("🎸", "Guitar"),
    ("🎺", "Trumpet"),
    ("🔔", "Bell"),
    ("⚓", "Anchor"),
    ("🎧", "Headphones"),
    ("📁", "Folder"),
    ("📌", "Pin"),
];

/// The code was not the exact lowercase `xxxx-xxxx-xxxx-xxxx` form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InvalidCode;

/// The 11 table indices for `code`. Anything but the exact lowercase form
/// fails: a malformed code must never look comparable.
pub(crate) fn comparison_indices(code: &str) -> Result<[u8; COMPARISON_EMOJI_COUNT], InvalidCode> {
    let bytes = code.as_bytes();
    if bytes.len() != 19 {
        return Err(InvalidCode);
    }
    let mut bits = 0u64;
    for (position, &byte) in bytes.iter().enumerate() {
        let digit = match byte {
            b'-' if position % 5 == 4 => continue,
            _ if position % 5 == 4 => return Err(InvalidCode),
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => return Err(InvalidCode),
        };
        bits = bits << 4 | u64::from(digit);
    }
    let mut indices = [0u8; COMPARISON_EMOJI_COUNT];
    for (group, index) in indices[..10].iter_mut().enumerate() {
        *index = (bits >> (58 - 6 * group) & 63) as u8;
    }
    indices[10] = (bits & 15) as u8;
    Ok(indices)
}

/// The 11 `(emoji, name)` pairs for `code`.
pub(crate) fn comparison_emoji(
    code: &str,
) -> Result<[(&'static str, &'static str); COMPARISON_EMOJI_COUNT], InvalidCode> {
    Ok(comparison_indices(code)?.map(|index| SAS_EMOJI[usize::from(index)]))
}

/// Lines the CLI prints so a person can compare, then approve or confirm, each
/// pairing in a helper response that still awaits a decision: `mesh status`
/// lists them under `pairings`, `mesh pair` returns one. The emoji and names
/// wrap at `width` columns; the code follows for older Noli Mobile releases,
/// which show it instead. Empty when nothing awaits a comparison.
pub(crate) fn comparison_text(response: &serde_json::Value, now_ms: i64, width: usize) -> String {
    let pairings: Vec<Pairing> = match response.get("pairings") {
        Some(list) => serde_json::from_value(list.clone()).unwrap_or_default(),
        None => serde_json::from_value(response.clone())
            .map(|one| vec![one])
            .unwrap_or_default(),
    };
    let peers: Vec<noli_mesh::MeshPeer> = response
        .get("peers")
        .and_then(|list| serde_json::from_value(list.clone()).ok())
        .unwrap_or_default();
    let mut out = String::new();
    for pairing in pairings.iter().filter(|p| {
        matches!(p.state.as_str(), "pending" | "approved")
            && !p.code.is_empty()
            && p.expires_ms > now_ms
    }) {
        if !out.is_empty() {
            out.push('\n');
        }
        pairing_text(&mut out, pairing, offers_fleet_sync(&peers, pairing), width);
    }
    out
}

/// Fleet sync is offered only to a requester this host discovered as a Noli
/// server. A phone runs none, so it is never offered (noli#142).
pub(crate) fn offers_fleet_sync(peers: &[noli_mesh::MeshPeer], pairing: &Pairing) -> bool {
    pairing.direction == "incoming" && peers.iter().any(|peer| peer.instance_id == pairing.instance_id)
}

fn pairing_text(out: &mut String, pairing: &Pairing, fleet_sync: bool, width: usize) {
    // The helper already strips control characters; never trust a terminal with them.
    let name: String = pairing.name.chars().filter(|c| !c.is_control()).collect();
    let request = &pairing.request_id;
    let incoming = pairing.direction == "incoming";
    let approved = pairing.state == "approved";
    out.push_str(&if incoming {
        format!(
            "{name} wants to control this device (request {request}, {}).\n",
            pairing.state
        )
    } else {
        format!(
            "This device wants to control {name} (request {request}, {}).\n",
            pairing.state
        )
    });
    let Ok(emoji) = comparison_emoji(&pairing.code) else {
        out.push_str("The helper reported a malformed comparison code. Do not approve or confirm this request; reject it and pair again.\n");
        return;
    };
    out.push_str(&format!(
        "Compare these emoji with the ones {name} shows, in order:\n"
    ));
    // One line of "emoji name" pairs, wrapped at `width`; terminals draw an emoji two columns wide.
    let (mut line, mut columns) = (String::from("  "), 2);
    for (position, (emoji, label)) in emoji.into_iter().enumerate() {
        let cost = 2 + 1 + label.len();
        if position > 0 && columns + 2 + cost > width {
            out.push_str(&line);
            out.push('\n');
            (line, columns) = (String::from("  "), 2);
        } else if position > 0 {
            line.push_str("  ");
            columns += 2;
        }
        line.push_str(emoji);
        line.push(' ');
        line.push_str(label);
        columns += cost;
    }
    out.push_str(&line);
    out.push('\n');
    out.push_str(&format!(
        "  code: {} (older Noli Mobile releases show this instead)\n",
        pairing.code
    ));
    out.push_str(&match (incoming, approved) {
        (true, false) => format!("If every emoji matches, approve: noli-server mesh approve {request}\n"),
        (true, true) => format!("Approved here. Waiting for {name} to confirm the same emoji.\n"),
        (false, false) => format!("Waiting for {name} to compare and approve. Then confirm here: noli-server mesh confirm {request}\n"),
        (false, true) => format!("{name} approved. If every emoji matches, confirm: noli-server mesh confirm {request}\n"),
    });
    if fleet_sync && !approved {
        out.push_str(&format!("Approving grants control only. If {name} is your own computer, also sync fleet settings, provider accounts and forge accounts with it: noli-server mesh approve {request} --fleet-sync\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// Shared with `@melonsmasher/noli-presentation/pairing`'s tests, so the mappings cannot drift.
    const VECTORS: &str = include_str!(
        "../../../packages/presentation/src/__fixtures__/pairing/comparison-vectors.json"
    );

    fn vectors() -> Value {
        serde_json::from_str(VECTORS).unwrap()
    }

    #[test]
    fn table_is_the_shared_matrix_sas_table() {
        let shared = vectors();
        let rows = shared["table"].as_array().unwrap();
        assert_eq!(rows.len(), SAS_EMOJI.len());
        for (index, (row, (emoji, name))) in rows.iter().zip(SAS_EMOJI).enumerate() {
            assert_eq!(
                row,
                &json!({ "index": index, "emoji": emoji, "name": name })
            );
        }
    }

    #[test]
    fn shared_vectors_map_to_their_indices() {
        let shared = vectors();
        let cases = shared["vectors"].as_array().unwrap();
        assert!(cases.len() >= 8);
        for case in cases {
            let code = case["code"].as_str().unwrap();
            let expected: Vec<u8> = serde_json::from_value(case["indices"].clone()).unwrap();
            assert_eq!(
                comparison_indices(code).unwrap().to_vec(),
                expected,
                "{code}"
            );
            let emoji = comparison_emoji(code).unwrap();
            assert_eq!(
                emoji.to_vec(),
                expected
                    .iter()
                    .map(|&index| SAS_EMOJI[usize::from(index)])
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn anything_but_the_exact_lowercase_form_is_refused() {
        let shared = vectors();
        let invalid = shared["invalid"].as_array().unwrap();
        assert!(!invalid.is_empty());
        for code in invalid {
            let code = code.as_str().unwrap();
            assert_eq!(comparison_indices(code), Err(InvalidCode), "{code:?}");
        }
    }

    fn pairing(direction: &str, state: &str, code: &str) -> Value {
        json!({
            "request_id": "r1", "peer_id": "node-phone", "instance_id": "7".repeat(64), "name": "iPhone 16",
            "direction": direction, "code": code, "state": state, "expires_ms": 2_000, "error": null,
        })
    }

    fn status(pairings: Vec<Value>) -> Value {
        json!({
            "enabled": true, "state": "online", "auth_url": null, "error": null, "instance_id": "0".repeat(64),
            "name": "Studio Mac", "peers": [], "servers": [], "controllers": [], "pairings": pairings, "context_api": 1,
        })
    }

    #[test]
    fn status_prints_wrapped_emoji_names_and_the_code_for_an_incoming_request() {
        let response = status(vec![pairing("incoming", "pending", "7f3a-91c2-0b4e-d6a8")]);
        assert_eq!(
            comparison_text(&response, 1_000, 80),
            concat!(
                "iPhone 16 wants to control this device (request r1, pending).\n",
                "Compare these emoji with the ones iPhone 16 shows, in order:\n",
                "  🤖 Robot  🚂 Train  📕 Book  🌵 Cactus  🔨 Hammer  🎩 Hat  ✂\u{FE0F} Scissors\n",
                "  🦋 Butterfly  ✈\u{FE0F} Aeroplane  📕 Book  🐼 Panda\n",
                "  code: 7f3a-91c2-0b4e-d6a8 (older Noli Mobile releases show this instead)\n",
                "If every emoji matches, approve: noli-server mesh approve r1\n",
            )
        );
        // Narrower terminals wrap between pairs, never inside one.
        let narrow = comparison_text(&response, 1_000, 40);
        assert!(
            narrow.contains(concat!(
                "  🤖 Robot  🚂 Train  📕 Book  🌵 Cactus\n",
                "  🔨 Hammer  🎩 Hat  ✂\u{FE0F} Scissors\n",
                "  🦋 Butterfly  ✈\u{FE0F} Aeroplane  📕 Book\n",
                "  🐼 Panda\n",
            )),
            "{narrow}"
        );
    }

    #[test]
    fn pair_start_and_each_waiting_state_say_what_to_do_next() {
        let started = comparison_text(
            &pairing("outgoing", "pending", "0000-0000-0000-0000"),
            1_000,
            80,
        );
        assert!(
            started.starts_with("This device wants to control iPhone 16 (request r1, pending).\n"),
            "{started}"
        );
        assert!(started.contains("  🐶 Dog  🐶 Dog"));
        assert!(started.ends_with("Waiting for iPhone 16 to compare and approve. Then confirm here: noli-server mesh confirm r1\n"));
        let approved = comparison_text(
            &status(vec![pairing("outgoing", "approved", "ffff-ffff-ffff-ffff")]),
            1_000,
            80,
        );
        assert!(approved.contains("  📌 Pin  📌 Pin"), "{approved}");
        assert!(
            approved.contains("  🌷 Flower\n  code: ffff-ffff-ffff-ffff"),
            "{approved}"
        );
        assert!(approved.ends_with(
            "iPhone 16 approved. If every emoji matches, confirm: noli-server mesh confirm r1\n"
        ));
        let waiting = comparison_text(
            &status(vec![pairing("incoming", "approved", "ffff-ffff-ffff-ffff")]),
            1_000,
            80,
        );
        assert!(
            waiting.ends_with("Approved here. Waiting for iPhone 16 to confirm the same emoji.\n"),
            "{waiting}"
        );
        // Two requests are separated by a blank line.
        let both = comparison_text(
            &status(vec![
                pairing("incoming", "pending", "0000-0000-0000-0000"),
                pairing("outgoing", "pending", "0000-0000-0000-0001"),
            ]),
            1_000,
            80,
        );
        assert_eq!(both.matches("\n\n").count(), 1, "{both}");
    }

    #[test]
    fn fleet_sync_is_offered_only_to_a_discovered_noli_server() {
        let offer = "noli-server mesh approve r1 --fleet-sync\n";
        let mut desktop = status(vec![pairing("incoming", "pending", "0000-0000-0000-0000")]);
        desktop["peers"] = json!([{"peer_id": "node-desktop", "instance_id": "7".repeat(64), "name": "iPhone 16", "online": true, "paired": false}]);
        let text = comparison_text(&desktop, 1_000, 80);
        assert!(text.ends_with(&format!("If every emoji matches, approve: noli-server mesh approve r1\nApproving grants control only. If iPhone 16 is your own computer, also sync fleet settings, provider accounts and forge accounts with it: {offer}")), "{text}");
        // A phone runs no Noli server, so this host never discovers it.
        let phone = comparison_text(&status(vec![pairing("incoming", "pending", "0000-0000-0000-0000")]), 1_000, 80);
        assert!(!phone.contains("--fleet-sync"), "{phone}");
        // Once approved, the request no longer offers it.
        desktop["pairings"][0]["state"] = json!("approved");
        assert!(!comparison_text(&desktop, 1_000, 80).contains("--fleet-sync"));
    }

    #[test]
    fn nothing_to_compare_prints_nothing_and_a_malformed_code_prints_no_emoji() {
        for response in [
            Value::Null,
            status(vec![]),
            status(vec![pairing("incoming", "complete", "0000-0000-0000-0000")]),
            status(vec![pairing("incoming", "expired", "0000-0000-0000-0000")]),
            status(vec![pairing("incoming", "pending", "")]),
        ] {
            assert_eq!(comparison_text(&response, 1_000, 80), "", "{response}");
        }
        // Past its deadline, even before the helper marks it expired.
        assert_eq!(
            comparison_text(
                &status(vec![pairing("incoming", "pending", "0000-0000-0000-0000")]),
                2_000,
                80
            ),
            ""
        );
        let malformed = comparison_text(
            &status(vec![pairing("incoming", "pending", "0000-0000-0000-000F")]),
            1_000,
            80,
        );
        assert!(
            malformed.contains("malformed comparison code. Do not approve"),
            "{malformed}"
        );
        assert!(
            !malformed.contains("code: ")
                && !malformed.contains("🐶")
                && !malformed.contains("mesh approve"),
            "{malformed}"
        );
    }

    #[test]
    fn control_characters_in_a_peer_name_never_reach_the_terminal() {
        let mut request = pairing("incoming", "pending", "0000-0000-0000-0000");
        request["name"] = json!("Evil\u{1b}]0;owned\u{7}Phone");
        let text = comparison_text(&request, 1_000, 80);
        assert!(
            text.starts_with("Evil]0;ownedPhone wants to control"),
            "{text}"
        );
        assert!(!text.chars().any(|c| c.is_control() && c != '\n'));
    }
}
