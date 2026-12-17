//! Reads an XKB keymap (the text a Wayland compositor hands every client) to find which physical
//! key types each lowercase letter, per layout group. Pure text parsing, no system calls.
//!
//! Virtual keyboards send physical key codes, and the compositor applies the user's layout to
//! them. So to type "z" on a German QWERTZ layout we have to press the key QWERTY calls Y.

use std::collections::HashMap;

#[derive(Debug, Default)]
pub struct Keymap {
    /// The `xkb_symbols` name, e.g. "pc+de+inet(evdev)". Only for logging.
    pub layout: String,
    /// Per group: letter → evdev key code.
    groups: Vec<HashMap<char, u16>>,
}

impl Keymap {
    /// The evdev key code that types `letter` in `group`, falling back to the first group.
    pub fn letter(&self, group: usize, letter: char) -> Option<u16> {
        let in_group = |g: usize| self.groups.get(g).and_then(|m| m.get(&letter)).copied();
        in_group(group).or_else(|| in_group(0))
    }

    pub fn group_count(&self) -> usize {
        self.groups.len()
    }
}

pub fn parse(text: &str) -> Keymap {
    let keycodes = parse_keycodes(text);
    let mut keymap = Keymap::default();

    let Some(symbols_at) = text.find("xkb_symbols") else {
        return keymap;
    };
    let symbols = &text[symbols_at..];
    if let Some(name) = symbols.split('"').nth(1) {
        keymap.layout = name.to_string();
    }

    let mut rest = symbols;
    while let Some(at) = rest.find("key <") {
        rest = &rest[at + 5..];
        let Some(name_end) = rest.find('>') else {
            break;
        };
        let name = &rest[..name_end];
        let Some(block_end) = rest.find("};") else {
            break;
        };
        let block = &rest[name_end + 1..block_end];
        rest = &rest[block_end..];

        let Some(&xkb_code) = keycodes.get(name) else {
            continue;
        };
        // Evdev codes are XKB codes minus 8.
        let Some(code) = xkb_code.checked_sub(8) else {
            continue;
        };
        for (group, first) in group_first_symbols(block) {
            let mut chars = first.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                continue;
            };
            if !c.is_ascii_lowercase() {
                continue;
            }
            if keymap.groups.len() <= group {
                keymap.groups.resize_with(group + 1, HashMap::new);
            }
            // First key wins, so a keypad or extra key can't shadow the main one.
            keymap.groups[group].entry(c).or_insert(code);
        }
    }
    keymap
}

/// `<AB01> = 52;` and `alias <AZ> = <AB01>;` from the `xkb_keycodes` section.
fn parse_keycodes(text: &str) -> HashMap<String, u16> {
    let mut codes = HashMap::new();
    let mut aliases = Vec::new();
    let section = match (text.find("xkb_keycodes"), text.find("xkb_types")) {
        (Some(start), Some(end)) if end > start => &text[start..end],
        (Some(start), _) => &text[start..],
        _ => return codes,
    };
    for line in section.lines() {
        let line = line.trim().trim_end_matches(';');
        let Some((left, right)) = line.split_once('=') else {
            continue;
        };
        let (left, right) = (left.trim(), right.trim());
        if let Some(alias) = left.strip_prefix("alias") {
            aliases.push((bracketed(alias.trim()), bracketed(right)));
        } else if left.starts_with('<')
            && let Ok(code) = right.parse::<u16>()
        {
            codes.insert(bracketed(left), code);
        }
    }
    for (alias, target) in aliases {
        if let Some(&code) = codes.get(&target) {
            codes.entry(alias).or_insert(code);
        }
    }
    codes
}

fn bracketed(s: &str) -> String {
    s.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_string()
}

/// The first (unshifted) symbol of each group in a key block. Handles both
/// `symbols[1]= [ y, Y ]` / `symbols[Group2]= [...]` and the bare `[ y, Y ], [ z, Z ]` form.
fn group_first_symbols(block: &str) -> Vec<(usize, String)> {
    let first_of = |list: &str| list.split(',').next().unwrap_or("").trim().to_string();
    let mut out = Vec::new();
    if block.contains("symbols[") {
        let mut rest = block;
        while let Some(at) = rest.find("symbols[") {
            rest = &rest[at + 8..];
            let Some(label_end) = rest.find(']') else {
                break;
            };
            let digits: String = rest[..label_end]
                .chars()
                .filter(char::is_ascii_digit)
                .collect();
            let group = digits.parse::<usize>().unwrap_or(1).saturating_sub(1);
            rest = &rest[label_end + 1..];
            let (Some(open), Some(close)) = (rest.find('['), rest.find(']')) else {
                break;
            };
            if close > open {
                out.push((group, first_of(&rest[open + 1..close])));
            }
            rest = &rest[close + 1..];
        }
    } else {
        let mut rest = block;
        let mut group = 0;
        while let (Some(open), Some(close)) = (rest.find('['), rest.find(']')) {
            if close < open {
                break;
            }
            out.push((group, first_of(&rest[open + 1..close])));
            group += 1;
            rest = &rest[close + 1..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Evdev codes: KEY_Y = 21, KEY_Z = 44, KEY_A = 30, KEY_Q = 16.
    const KEYCODES: &str = r#"
xkb_keymap {
xkb_keycodes "evdev+aliases(qwerty)" {
	minimum = 8;
	maximum = 708;
	<AD01>               = 24;
	<AD06>               = 29;
	<AC01>               = 38;
	<AB01>               = 52;
	indicator 1 = "Caps Lock";
	alias <AZ>   = <AB01>;
};
xkb_types "complete" {
	type "ALPHABETIC" { modifiers= Shift+Lock; };
};
"#;

    fn keymap(symbols: &str) -> Keymap {
        parse(&format!("{KEYCODES}{symbols}\n}};"))
    }

    #[test]
    fn qwertz_z_is_the_qwerty_y_key() {
        // libxkbcommon's serialized form, as KWin/wlroots send it.
        let k = keymap(
            r#"xkb_symbols "pc+de+inet(evdev)" {
	name[1]="German";
	key <AD06>               {
		type= "ALPHABETIC",
		symbols[1]= [               z,               Z ]
	};
	key <AB01>               {
		type= "ALPHABETIC",
		symbols[1]= [               y,               Y,  guillemotright,           U203A ]
	};
	key <AC01>               {	[               a,               A ] };
};"#,
        );
        assert_eq!(k.layout, "pc+de+inet(evdev)");
        assert_eq!(k.letter(0, 'z'), Some(21));
        assert_eq!(k.letter(0, 'y'), Some(44));
        assert_eq!(k.letter(0, 'a'), Some(30));
        assert_eq!(k.letter(0, 'q'), None);
    }

    #[test]
    fn second_group_and_fallback_to_first() {
        let k = keymap(
            r#"xkb_symbols "pc+us+de:2" {
	key <AB01> {
		symbols[Group1]= [ z, Z ],
		symbols[Group2]= [ y, Y ]
	};
	key <AD06> { symbols[1]= [ y, Y ], symbols[2]= [ z, Z ] };
	key <AC01> { symbols[1]= [ a, A ] };
};"#,
        );
        assert_eq!(k.group_count(), 2);
        assert_eq!(k.letter(0, 'z'), Some(44));
        assert_eq!(k.letter(1, 'z'), Some(21));
        assert_eq!(k.letter(1, 'a'), Some(30)); // not in group 2: falls back to group 1
    }

    #[test]
    fn bare_lists_are_groups_in_order() {
        let k = keymap(r#"xkb_symbols "x" { key <AB01> { [ z, Z ], [ y, Y ] }; };"#);
        assert_eq!(k.letter(0, 'z'), Some(44));
        assert_eq!(k.letter(1, 'y'), Some(44));
    }

    #[test]
    fn aliases_resolve() {
        let k = keymap(r#"xkb_symbols "x" { key <AZ> { [ w, W ] }; };"#);
        assert_eq!(k.letter(0, 'w'), Some(44));
    }

    #[test]
    fn first_key_wins() {
        let k = keymap(r#"xkb_symbols "x" { key <AB01> { [ a ] }; key <AC01> { [ a ] }; };"#);
        assert_eq!(k.letter(0, 'a'), Some(44));
    }

    #[test]
    fn garbage_gives_empty_keymap() {
        let k = parse("not a keymap");
        assert_eq!(k.group_count(), 0);
        assert_eq!(k.letter(0, 'a'), None);
    }
}
