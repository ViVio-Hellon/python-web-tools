//! Python の `bytes.decode("cp932")`(土1・土2 が使う)。
//!
//! 2バイトの字は encoding_rs の Shift_JIS(CP932 と同じ表)で読み、1バイトの 0x80・0xA0・0xFD〜0xFF は
//! Python の表と同じ字にする(encoding_rs はそこを読めない字にする)。全部の組み合わせを見本で確かめてある。

/// 先頭から1文字。(文字, 使ったバイト数)。読めなければ None
fn one(b: &[u8]) -> Option<(char, usize)> {
    let c = b[0];
    let single = match c {
        0..=0x7f => Some(c as char),
        0x80 => Some('\u{0080}'),
        0xA0 => Some('\u{F8F0}'),
        0xA1..=0xDF => char::from_u32(0xFF61 + (c as u32 - 0xA1)),
        0xFD => Some('\u{F8F1}'),
        0xFE => Some('\u{F8F2}'),
        0xFF => Some('\u{F8F3}'),
        _ => None,
    };
    if let Some(ch) = single {
        return Some((ch, 1));
    }
    let two = b.get(..2)?;
    let (text, bad) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(two);
    let mut chars = text.chars();
    match (bad, chars.next(), chars.next()) {
        (false, Some(ch), None) => Some((ch, 2)),
        _ => None,
    }
}

/// 読めなければ None。`replace` なら読めない所を U+FFFD にして続ける(Python の `errors="replace"`)
pub fn decode(raw: &[u8], replace: bool) -> Option<String> {
    let (mut out, mut i) = (String::new(), 0);
    while i < raw.len() {
        match one(&raw[i..]) {
            Some((ch, n)) => {
                out.push(ch);
                i += n;
            }
            None if !replace => return None,
            None => {
                out.push('\u{FFFD}');
                i += 1;
            }
        }
    }
    Some(out)
}
