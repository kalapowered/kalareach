// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether a terminal is dark or light, from what it says about its ground.

/// Whether a ground of this colour is dark: its lightness (L*) is below 50.
pub fn dark(rgb: [u8; 3]) -> bool {
    let light = |part: u8| {
        let part = f64::from(part) / 255.0;
        if part <= 0.04045 { part / 12.92 } else { ((part + 0.055) / 1.055).powf(2.4) }
    };
    let [red, green, blue] = rgb.map(light);
    // An L* of 50 is this much of white's light.
    0.2126 * red + 0.7152 * green + 0.0722 * blue < 0.184_187
}

/// Whether the terminal is dark, if this sequence is its answer to `ESC ] 11 ; ?`.
pub fn dark_answer(sequence: &[u8]) -> Option<bool> {
    let body = sequence.strip_prefix(b"\x1b]11;rgb")?;
    let body = body.strip_suffix(b"\x07").or_else(|| body.strip_suffix(b"\x1b\\"))?;
    let body = std::str::from_utf8(body.strip_prefix(b"a").unwrap_or(body)).ok()?;
    // One to four digits for each part, of which "f", "ff" and "ffff" are all of it. What may come
    // behind the three says how much shines through.
    let mut parts = body.strip_prefix(':')?.split('/').map(|part| {
        let most = (1u32 << (4 * part.len().clamp(1, 4))) - 1;
        let value = u32::from_str_radix(part, 16).ok().filter(|value| *value <= most)?;
        Some((value * 255 / most) as u8)
    });
    Some(dark([parts.next()??, parts.next()??, parts.next()??]))
}

/// Whether the terminal is dark, from the variable `COLORFGBG` that some terminals set, such as
/// "15;0": its last part is the number of the ground's colour.
pub fn dark_variable(value: &str) -> Option<bool> {
    match value.rsplit(';').next()?.parse().ok()? {
        0..=6 | 8 => Some(true),
        7 | 9..=15 => Some(false),
        16u8.. => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ground_is_dark_or_light() {
        for ground in [[0, 0, 0], [30, 30, 30], [0x28, 0x2c, 0x34], [0, 43, 54], [118, 118, 118]] {
            assert!(dark(ground), "{ground:?}");
        }
        for ground in [[255, 255, 255], [0xfd, 0xf6, 0xe3], [120, 120, 120], [0, 255, 0]] {
            assert!(!dark(ground), "{ground:?}");
        }
    }

    #[test]
    fn an_answer_says_what_the_ground_is() {
        for (answer, is) in [
            ("\x1b]11;rgb:1e1e/1e1e/1e1e\x07", Some(true)),
            ("\x1b]11;rgb:ffff/ffff/ffff\x1b\\", Some(false)),
            ("\x1b]11;rgb:0/0/0\x1b\\", Some(true)),
            ("\x1b]11;rgb:fd/f6/e3\x07", Some(false)),
            ("\x1b]11;rgba:0000/0000/0000/cccc\x07", Some(true)),
            // The question, the colour of the text, half an answer, and nothing that is a colour.
            ("\x1b]11;?\x07", None),
            ("\x1b]10;rgb:ffff/ffff/ffff\x07", None),
            ("\x1b]11;rgb:ffff/ffff\x07", None),
            ("\x1b]11;rgb:ffff/ffff/ffff", None),
            ("\x1b]11;rgb:fffff/0/0\x07", None),
            ("\x1b]11;rgb:-1/0/0\x07", None),
        ] {
            assert_eq!(dark_answer(answer.as_bytes()), is, "{answer:?}");
        }
    }

    #[test]
    fn a_variable_says_it_by_a_number() {
        for (value, is) in [
            ("15;0", Some(true)),
            ("7;default;8", Some(true)),
            ("0;15", Some(false)),
            ("0;7", Some(false)),
            ("15;default", None),
            ("15;16", None),
            ("", None),
        ] {
            assert_eq!(dark_variable(value), is, "{value:?}");
        }
    }
}
