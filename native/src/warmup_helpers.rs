//! Вспомогательные функции прогрева: 2FA TOTP, разбор UI XML, аккаунты Google и URL-кодирование.

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const INVALID_TOTP_SECRET: &str = "Некорректный Base32 ключ 2FA.";
const INVALID_TOTP_STEP: &str = "Некорректный шаг TOTP.";

fn is_base32_letter_or_digit(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_lowercase() || ('2'..='7').contains(&c)
}

fn is_base32_upper(c: char) -> bool {
    c.is_ascii_uppercase() || ('2'..='7').contains(&c)
}

fn compact_totp_chars(value: &str) -> String {
    let filtered: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '=')
        .collect();
    filtered.to_uppercase()
}

/// Извлекает 16–64 символьный Base32 2FA-ключ из заметок или текста.
pub fn extract_totp_secret(text: &str) -> Option<Zeroizing<String>> {
    if text.trim().is_empty() {
        return None;
    }
    for line in text.lines() {
        let mut cleaned_line = line.trim();
        if cleaned_line.is_empty() {
            continue;
        }
        if let Some((head, tail)) = cleaned_line.split_once(':') {
            let head = head.trim().to_ascii_lowercase();
            if matches!(
                head.as_str(),
                "2fa" | "totp" | "secret" | "key" | "otp" | "ключ"
            ) {
                cleaned_line = tail.trim();
            }
        }
        let compact: String = cleaned_line
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect::<String>()
            .to_uppercase();
        let compact_len = compact.chars().count();
        if (16..=64).contains(&compact_len) && compact.chars().all(is_base32_upper) {
            return Some(Zeroizing::new(compact));
        }
        if let Some(candidate) = find_totp_candidate(cleaned_line) {
            return Some(Zeroizing::new(candidate));
        }
    }
    None
}

fn find_totp_candidate(line: &str) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut pos = 0;
    while pos < n {
        if n - pos < 16 {
            break;
        }
        if !(pos == 0 || !chars[pos - 1].is_ascii_alphanumeric())
            || !is_base32_letter_or_digit(chars[pos])
        {
            pos += 1;
            continue;
        }
        let max_middle = (n - pos - 2).min(79);
        let mut matched = None;
        for middle in (14..=max_middle).rev() {
            let final_index = pos + 1 + middle;
            if final_index >= n || !is_base32_letter_or_digit(chars[final_index]) {
                continue;
            }
            if !chars[pos + 1..final_index]
                .iter()
                .all(|c| is_base32_letter_or_digit(*c) || c.is_whitespace() || *c == '-')
            {
                continue;
            }
            let after = final_index + 1;
            if after == n || !chars[after].is_ascii_alphanumeric() {
                matched = Some((final_index, if after < n { after + 1 } else { n }));
                break;
            }
        }
        if let Some((end_index, next_pos)) = matched {
            let candidate: String = chars[pos..=end_index]
                .iter()
                .filter(|c| !c.is_whitespace() && **c != '-')
                .collect::<String>()
                .to_uppercase();
            let len = candidate.chars().count();
            if (16..=64).contains(&len) && candidate.chars().all(is_base32_upper) {
                return Some(candidate);
            }
            pos = next_pos;
        } else {
            pos += 1;
        }
    }
    None
}

fn base32_value(byte: u8) -> u8 {
    match byte {
        b'A'..=b'Z' => byte - b'A',
        b'2'..=b'7' => byte - b'2' + 26,
        _ => 0,
    }
}

fn decode_base32(secret: &str) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    let compact = compact_totp_chars(secret);
    if compact.is_empty() || !compact.chars().all(is_base32_upper) {
        return Err(INVALID_TOTP_SECRET);
    }
    let bytes = compact.as_bytes();
    if matches!(bytes.len() % 8, 1 | 3 | 6) {
        return Err(INVALID_TOTP_SECRET);
    }
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len() * 5 / 8));
    let mut offset = 0;
    while offset < bytes.len() {
        let chunk_len = (bytes.len() - offset).min(8);
        let mut acc: u64 = 0;
        for &byte in &bytes[offset..offset + chunk_len] {
            acc = (acc << 5) | u64::from(base32_value(byte));
        }
        let total_bits = chunk_len * 5;
        let out_bytes = total_bits / 8;
        let shift = total_bits % 8;
        let aligned = if shift == 0 { acc } else { acc >> shift };
        for index in 0..out_bytes {
            let shift_bits = (out_bytes - 1 - index) * 8;
            out.push(((aligned >> shift_bits) & 0xFF) as u8);
        }
        offset += chunk_len;
    }
    Ok(out)
}

fn sha1_process(state: &mut [u32; 5], block: &[u8]) {
    let mut words = [0u32; 80];
    for (index, chunk) in block.chunks_exact(4).take(16).enumerate() {
        words[index] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for index in 16..80 {
        words[index] =
            (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                .rotate_left(1);
    }
    let (mut a, mut b, mut c, mut d, mut e) = (state[0], state[1], state[2], state[3], state[4]);
    for (index, &word) in words.iter().enumerate() {
        let (f, k) = match index {
            0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
            20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(word);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = temp;
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let full_blocks = data.len() / 64;
    for index in 0..full_blocks {
        sha1_process(&mut state, &data[index * 64..(index + 1) * 64]);
    }
    let remainder = &data[full_blocks * 64..];
    let mut tail = [0u8; 128];
    tail[..remainder.len()].copy_from_slice(remainder);
    tail[remainder.len()] = 0x80;
    let tail_len = if remainder.len() < 56 { 64 } else { 128 };
    tail[tail_len - 8..tail_len].copy_from_slice(&bit_len.to_be_bytes());
    for block in tail[..tail_len].chunks_exact(64) {
        sha1_process(&mut state, block);
    }
    let mut digest = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut key_block = Zeroizing::new([0u8; 64]);
    if key.len() > 64 {
        let digest = Zeroizing::new(sha1(key));
        key_block[..20].copy_from_slice(&*digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = Zeroizing::new([0u8; 64]);
    let mut outer_pad = Zeroizing::new([0u8; 64]);
    for index in 0..64 {
        inner_pad[index] = key_block[index] ^ 0x36;
        outer_pad[index] = key_block[index] ^ 0x5C;
    }
    let mut inner = Zeroizing::new(Vec::with_capacity(64 + message.len()));
    inner.extend_from_slice(&*inner_pad);
    inner.extend_from_slice(message);
    let inner_digest = Zeroizing::new(sha1(&inner));
    let mut outer = Zeroizing::new(Vec::with_capacity(64 + 20));
    outer.extend_from_slice(&*outer_pad);
    outer.extend_from_slice(&*inner_digest);
    sha1(&outer)
}

/// Вычисляет 6-значный TOTP-код (RFC 6238, совместимый с 2fa.live и Google Authenticator).
pub fn generate_totp_code(
    secret: &str,
    for_time: Option<u64>,
    step_seconds: u64,
) -> Result<Zeroizing<String>, &'static str> {
    if step_seconds == 0 {
        return Err(INVALID_TOTP_STEP);
    }
    let key = decode_base32(secret)?;
    let now = match for_time {
        Some(value) => value,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0),
    };
    let counter = now / step_seconds;
    let message = counter.to_be_bytes();
    let digest = Zeroizing::new(hmac_sha1(&key, &message));
    let offset = usize::from(digest[19] & 0x0F);
    let truncated = u32::from_be_bytes([
        digest[offset],
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]) & 0x7FFF_FFFF;
    let code = truncated % 1_000_000;
    Ok(Zeroizing::new(format!("{code:06}")))
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Извлекает список Google-аккаунтов из вывода `dumpsys account`.
pub fn parse_google_accounts(dumpsys_output: &str) -> Vec<String> {
    if dumpsys_output.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = dumpsys_output.chars().collect();
    let account: Vec<char> = "Account".chars().collect();
    let kind: Vec<char> = "type=com.google".chars().collect();
    let mut result = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut index = 0;
    while index + account.len() <= chars.len() {
        if chars[index..index + account.len()] == account[..] {
            if let Some((email, end)) = match_google_account(&chars, index, &kind) {
                let normalized = email.to_lowercase();
                if !seen.contains(&normalized) {
                    seen.push(normalized);
                    result.push(email);
                }
                index = end;
                continue;
            }
        }
        index += 1;
    }
    result
}

fn skip_whitespace(chars: &[char], index: &mut usize) {
    while *index < chars.len() && chars[*index].is_whitespace() {
        *index += 1;
    }
}

fn match_google_account(chars: &[char], start: usize, kind: &[char]) -> Option<(String, usize)> {
    let mut index = start + "Account".chars().count();
    skip_whitespace(chars, &mut index);
    if chars.get(index) != Some(&'{') {
        return None;
    }
    index += 1;
    skip_whitespace(chars, &mut index);
    let name_prefix: Vec<char> = "name=".chars().collect();
    if index + name_prefix.len() > chars.len()
        || chars[index..index + name_prefix.len()] != name_prefix[..]
    {
        return None;
    }
    index += name_prefix.len();
    let email_start = index;
    while index < chars.len()
        && chars[index] != ','
        && chars[index] != '}'
        && !chars[index].is_whitespace()
    {
        index += 1;
    }
    if index == email_start {
        return None;
    }
    let email: String = chars[email_start..index].iter().collect();
    skip_whitespace(chars, &mut index);
    if chars.get(index) != Some(&',') {
        return None;
    }
    index += 1;
    skip_whitespace(chars, &mut index);
    if index + kind.len() > chars.len() || chars[index..index + kind.len()] != kind[..] {
        return None;
    }
    index += kind.len();
    skip_whitespace(chars, &mut index);
    if chars.get(index) != Some(&'}') {
        return None;
    }
    index += 1;
    Some((email, index))
}

fn matches_ascii_ignore_case(chars: &[char], start: usize, needle: &str) -> bool {
    let count = needle.chars().count();
    if start + count > chars.len() {
        return false;
    }
    chars[start..start + count]
        .iter()
        .zip(needle.chars())
        .all(|(found, expected)| found.eq_ignore_ascii_case(&expected))
}

/// Находит в UI-дампе видимые Gmail-адреса, отличающиеся от целевого.
pub fn detect_other_google_emails(xml_text: &str, target_email: &str) -> Vec<String> {
    if xml_text.is_empty() {
        return Vec::new();
    }
    let target_norm = target_email.trim().to_lowercase();
    let chars: Vec<char> = xml_text.chars().collect();
    let n = chars.len();
    let mut others = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let is_local = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-');
    let mut index = 0;
    while index < n {
        let boundary_before = if index == 0 {
            is_word_char(chars[index])
        } else {
            is_word_char(chars[index - 1]) != is_word_char(chars[index])
        };
        if is_local(chars[index]) && boundary_before {
            let start = index;
            let mut at_index = index;
            while at_index < n && is_local(chars[at_index]) {
                at_index += 1;
            }
            if at_index < n && chars[at_index] == '@' {
                let domain_start = at_index + 1;
                let domain_end = if matches_ascii_ignore_case(&chars, domain_start, "gmail.com") {
                    Some(domain_start + "gmail.com".len())
                } else if matches_ascii_ignore_case(&chars, domain_start, "googlemail.com") {
                    Some(domain_start + "googlemail.com".len())
                } else {
                    None
                };
                if let Some(end) = domain_end {
                    let boundary_after =
                        end == n || is_word_char(chars[end - 1]) != is_word_char(chars[end]);
                    if boundary_after {
                        let found: String = chars[start..end].iter().collect();
                        let normalized = found.to_lowercase();
                        if normalized != target_norm && !seen.contains(&normalized) {
                            seen.push(normalized);
                            others.push(found);
                        }
                        index = end;
                        continue;
                    }
                }
            }
        }
        index += 1;
    }
    others
}

/// Извлекает `(\d+)x(\d+)` из вывода `wm size`.
pub fn parse_screen_dimensions(wm_size_output: &str) -> (u32, u32) {
    let bytes = wm_size_output.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_digit() && (index == 0 || !bytes[index - 1].is_ascii_digit()) {
            let start = index;
            let mut after_x = index;
            while after_x < bytes.len() && bytes[after_x].is_ascii_digit() {
                after_x += 1;
            }
            if after_x < bytes.len() && bytes[after_x] == b'x' {
                let second_start = after_x + 1;
                let mut second_end = second_start;
                while second_end < bytes.len() && bytes[second_end].is_ascii_digit() {
                    second_end += 1;
                }
                if second_end > second_start {
                    let width = wm_size_output[start..after_x].parse::<u32>();
                    let height = wm_size_output[second_start..second_end].parse::<u32>();
                    return match (width, height) {
                        (Ok(w), Ok(h)) if w > 0 && h > 0 => (w, h),
                        _ => (720, 1600),
                    };
                }
                index = after_x;
                continue;
            }
            index = after_x;
            continue;
        }
        index += 1;
    }
    (720, 1600)
}

fn split_digits(value: &str) -> Option<(&str, &str)> {
    let mut count = 0;
    for byte in value.bytes() {
        if byte.is_ascii_digit() {
            count += 1;
        } else {
            break;
        }
    }
    if count == 0 {
        None
    } else {
        Some((&value[..count], &value[count..]))
    }
}

/// Строго разбирает bounds вида `[x1,y1][x2,y2]`.
pub fn parse_bounds(bounds: &str) -> Option<(u32, u32, u32, u32)> {
    let mut rest = bounds.trim();
    rest = rest.strip_prefix('[')?;
    let (x1_text, tail) = split_digits(rest)?;
    rest = tail.strip_prefix(',')?;
    let (y1_text, tail) = split_digits(rest)?;
    rest = tail.strip_prefix("][")?;
    let (x2_text, tail) = split_digits(rest)?;
    rest = tail.strip_prefix(',')?;
    let (y2_text, tail) = split_digits(rest)?;
    rest = tail.strip_prefix(']')?;
    if !rest.is_empty() {
        return None;
    }
    let x1 = x1_text.parse::<u32>().ok()?;
    let y1 = y1_text.parse::<u32>().ok()?;
    let x2 = x2_text.parse::<u32>().ok()?;
    let y2 = y2_text.parse::<u32>().ok()?;
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    Some((x1, y1, x2, y2))
}

fn collect_node_attributes(
    element: &BytesStart<'_>,
    decoder: quick_xml::encoding::Decoder,
) -> Option<BTreeMap<String, String>> {
    let mut attrs = BTreeMap::new();
    for attr in element.attributes() {
        let attr = attr.ok()?;
        let key = std::str::from_utf8(attr.key.as_ref()).ok()?.to_string();
        let value = attr
            .decoded_and_normalized_value(XmlVersion::Implicit1_0, decoder)
            .ok()?
            .into_owned();
        if attrs.insert(key, value).is_some() {
            return None;
        }
    }
    Some(attrs)
}

fn parse_ui_nodes_quick_xml(xml_text: &str) -> Option<Vec<BTreeMap<String, String>>> {
    let mut reader = Reader::from_str(xml_text);
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut nodes = Vec::new();
    let mut root_seen = false;
    loop {
        let event = reader.read_event().ok()?;
        match event {
            Event::Start(ref element) => {
                if stack.is_empty() {
                    if root_seen {
                        return None;
                    }
                    root_seen = true;
                }
                if element.name().as_ref() == b"node" {
                    nodes.push(collect_node_attributes(element, reader.decoder())?);
                }
                stack.push(element.name().as_ref().to_vec());
            }
            Event::Empty(ref element) => {
                if stack.is_empty() {
                    if root_seen {
                        return None;
                    }
                    root_seen = true;
                }
                if element.name().as_ref() == b"node" {
                    nodes.push(collect_node_attributes(element, reader.decoder())?);
                }
            }
            Event::End(ref element) => {
                let open = stack.pop()?;
                if open.as_slice() != element.name().as_ref() {
                    return None;
                }
            }
            Event::Text(ref text) => {
                if stack.is_empty() {
                    let decoded = text.decode().ok()?;
                    if !decoded.trim().is_empty() {
                        return None;
                    }
                }
            }
            Event::CData(_) | Event::GeneralRef(_) => {
                if stack.is_empty() {
                    return None;
                }
            }
            Event::Comment(_) | Event::PI(_) | Event::DocType(_) => {}
            Event::Decl(_) => {
                if root_seen {
                    return None;
                }
            }
            Event::Eof => break,
        }
    }
    if !root_seen || !stack.is_empty() {
        return None;
    }
    Some(nodes)
}

fn is_attr_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn scan_node_attributes(inner: &str) -> BTreeMap<String, String> {
    let bytes = inner.as_bytes();
    let mut attrs = BTreeMap::new();
    let mut position = 0;
    while position < bytes.len() {
        if is_attr_key_byte(bytes[position]) {
            let key_start = position;
            let mut key_end = position;
            while key_end < bytes.len() && is_attr_key_byte(bytes[key_end]) {
                key_end += 1;
            }
            if key_end < bytes.len()
                && bytes[key_end] == b'='
                && key_end + 1 < bytes.len()
                && (bytes[key_end + 1] == b'"' || bytes[key_end + 1] == b'\'')
            {
                let quote = bytes[key_end + 1];
                let value_start = key_end + 2;
                if let Some(relative_end) =
                    bytes[value_start..].iter().position(|&byte| byte == quote)
                {
                    let value_end = value_start + relative_end;
                    let key = &inner[key_start..key_end];
                    let value = &inner[value_start..value_end];
                    attrs.insert(key.to_string(), value.to_string());
                    position = value_end + 1;
                    continue;
                }
            }
            position = key_start + 1;
            continue;
        }
        position += 1;
    }
    attrs
}

fn fallback_scan_ui_nodes(xml_text: &str) -> Vec<BTreeMap<String, String>> {
    let bytes = xml_text.as_bytes();
    let mut nodes = Vec::new();
    let mut index = 0;
    while index + 5 <= bytes.len() {
        if &bytes[index..index + 5] == b"<node" {
            let after_name = index + 5;
            let next_is_word = xml_text[after_name..]
                .chars()
                .next()
                .is_some_and(is_word_char);
            if !next_is_word {
                if let Some(relative_gt) = bytes[after_name..].iter().position(|&byte| byte == b'>')
                {
                    let gt = after_name + relative_gt;
                    let attrs = scan_node_attributes(&xml_text[after_name..gt]);
                    if !attrs.is_empty() {
                        nodes.push(attrs);
                    }
                    index = gt + 1;
                    continue;
                }
            }
        }
        index += 1;
    }
    nodes
}

/// Разбирает узлы UI-дампа через quick-xml с запасным ручным разбором.
pub fn iter_ui_nodes(xml_text: &str) -> Vec<BTreeMap<String, String>> {
    if xml_text.trim().is_empty() {
        return Vec::new();
    }
    if let Some(nodes) = parse_ui_nodes_quick_xml(xml_text) {
        if !nodes.is_empty() {
            return nodes;
        }
    }
    fallback_scan_ui_nodes(xml_text)
}

fn bounds_center(x1: u32, y1: u32, x2: u32, y2: u32) -> (u32, u32) {
    (x1 + (x2 - x1) / 2, y1 + (y2 - y1) / 2)
}

/// Ищет координаты кнопки или активного элемента по тексту или content-desc.
pub fn find_action_button(xml_text: &str, keywords: &[&str]) -> Option<(u32, u32)> {
    let nodes = iter_ui_nodes(xml_text);
    if nodes.is_empty() {
        return None;
    }
    let lower_keywords: Vec<String> = keywords
        .iter()
        .filter_map(|keyword| {
            let trimmed = keyword.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_lowercase())
            }
        })
        .collect();
    let mut partial_match: Option<(u32, u32)> = None;
    for attrs in &nodes {
        if attrs.get("enabled").map(String::as_str) == Some("false") {
            continue;
        }
        let Some((x1, y1, x2, y2)) =
            parse_bounds(attrs.get("bounds").map(String::as_str).unwrap_or(""))
        else {
            continue;
        };
        let text = attrs
            .get("text")
            .map(|value| value.trim().to_lowercase())
            .unwrap_or_default();
        let desc = attrs
            .get("content-desc")
            .map(|value| value.trim().to_lowercase())
            .unwrap_or_default();
        let center = bounds_center(x1, y1, x2, y2);
        for keyword in &lower_keywords {
            if keyword == &text || keyword == &desc {
                return Some(center);
            }
            if text.split_whitespace().any(|word| word == keyword)
                || desc.split_whitespace().any(|word| word == keyword)
            {
                return Some(center);
            }
            if partial_match.is_none()
                && keyword.chars().count() >= 4
                && (text.contains(keyword.as_str()) || desc.contains(keyword.as_str()))
            {
                partial_match = Some(center);
            }
        }
    }
    partial_match
}

/// Извлекает координаты полей ввода, исключая системную панель и адресную строку браузера.
pub fn extract_content_edit_texts(xml_text: &str, screen_h: u32) -> Vec<(u32, u32)> {
    let nav_limit = 1400u64.max(u64::from(screen_h) * 88 / 100);
    let mut coords = Vec::new();
    for attrs in iter_ui_nodes(xml_text) {
        if attrs.get("enabled").map(String::as_str) == Some("false") {
            continue;
        }
        let class = attrs
            .get("class")
            .map(|value| value.to_lowercase())
            .unwrap_or_default();
        if !class.contains("edittext") {
            continue;
        }
        let Some((x1, y1, x2, y2)) =
            parse_bounds(attrs.get("bounds").map(String::as_str).unwrap_or(""))
        else {
            continue;
        };
        if y2 <= 220 {
            continue;
        }
        let resource_id = attrs
            .get("resource-id")
            .map(|value| value.to_lowercase())
            .unwrap_or_default();
        if [
            "url_bar",
            "location_bar",
            "search_box",
            "toolbar",
            "omnibox",
        ]
        .iter()
        .any(|ignored| resource_id.contains(ignored))
        {
            continue;
        }
        if u64::from(y1) >= nav_limit {
            continue;
        }
        coords.push(bounds_center(x1, y1, x2, y2));
    }
    coords
}

/// Кодирует query-строку как `urllib.parse.quote_plus` (UTF-8, пробел -> `+`).
pub fn url_encode_query(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for byte in s.as_bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'~');
        if safe {
            out.push(*byte as char);
        } else if *byte == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 0x0F)] as char);
        }
    }
    out
}

const COUNTRY_NAME_TABLE: &[(&str, &[&str])] = &[
    (
        "DE",
        &[
            "germany",
            "deutschland",
            "allemagne",
            "duitsland",
            "niemcy",
            "германия",
            "almanya",
        ],
    ),
    (
        "NL",
        &[
            "netherlands",
            "the netherlands",
            "niederlande",
            "pays-bas",
            "nederland",
            "holandia",
            "нидерланды",
            "нидерландия",
            "hollanda",
        ],
    ),
    (
        "GB",
        &[
            "united kingdom",
            "great britain",
            "vereinigtes königreich",
            "großbritannien",
            "royaume-uni",
            "verenigd koninkrijk",
            "wielka brytania",
            "великобритания",
            "обединено кралство",
            "birleşik krallık",
        ],
    ),
    (
        "FR",
        &[
            "france",
            "frankreich",
            "frankrijk",
            "francja",
            "франция",
            "fransa",
        ],
    ),
    (
        "PL",
        &[
            "poland",
            "polen",
            "pologne",
            "polska",
            "польша",
            "полша",
            "polonya",
        ],
    ),
    (
        "BG",
        &[
            "bulgaria",
            "bulgarien",
            "bulgarie",
            "bulgarije",
            "bułgaria",
            "болгария",
            "българия",
            "bulgaristan",
        ],
    ),
    (
        "US",
        &[
            "united states",
            "vereinigte staaten",
            "états-unis",
            "etats-unis",
            "verenigde staten",
            "stany zjednoczone",
            "сша",
            "соединенные штаты",
            "съединени щати",
            "amerika birleşik devletleri",
        ],
    ),
    ("CA", &["canada", "kanada", "канада"]),
    (
        "TR",
        &[
            "turkey",
            "türkiye",
            "turkiye",
            "türkei",
            "turquie",
            "turkije",
            "turcja",
            "турция",
        ],
    ),
    (
        "RU",
        &[
            "russia",
            "russian federation",
            "russland",
            "russie",
            "rusland",
            "rosja",
            "россия",
            "русия",
            "rusya",
        ],
    ),
    (
        "IT",
        &[
            "italy",
            "italien",
            "italie",
            "italië",
            "włochy",
            "италия",
            "italya",
        ],
    ),
    (
        "ES",
        &[
            "spain",
            "spanien",
            "espagne",
            "spanje",
            "hiszpania",
            "испания",
            "ispanya",
        ],
    ),
    (
        "KZ",
        &["kazakhstan", "kasachstan", "казахстан", "kazakistan"],
    ),
    (
        "FI",
        &[
            "finland",
            "finnland",
            "finlande",
            "finlandia",
            "финляндия",
            "finlandiya",
        ],
    ),
    (
        "SE",
        &[
            "sweden",
            "schweden",
            "suède",
            "zweden",
            "szwecja",
            "швеция",
            "isveç",
        ],
    ),
    ("JP", &["japan", "japon", "japonia", "япония", "japonya"]),
    ("SG", &["singapore", "singapur", "singapour", "сингапур"]),
    (
        "AU",
        &[
            "australia",
            "australien",
            "australie",
            "australië",
            "австралия",
            "avustralya",
        ],
    ),
];

/// Возвращает локализованные названия страны для выбора в форме смены региона Google.
pub fn localized_country_names(code: &str) -> &'static [&'static str] {
    let upper = code.trim().to_ascii_uppercase();
    COUNTRY_NAME_TABLE
        .iter()
        .find(|(cc, _)| *cc == upper)
        .map(|(_, names)| *names)
        .unwrap_or(&[])
}

const COUNTRY_CONTEXT_MARKERS: &[&str] = &[
    "country version",
    "current country",
    "associated with",
    "linked to",
    "terms of service",
    "текущая страна",
    "страна, с которой связан",
    "связан со страной",
    "условия использования",
    "aktuelles land",
    "verknüpftes land",
    "länderversion",
    "pays actuel",
    "associé au pays",
    "huidig land",
    "gekoppeld aan",
    "obecny kraj",
    "powiązany z krajem",
    "текуща държава",
    "geçerli ülke",
    "ülke sürümü",
];

fn match_country_name(text_lower: &str) -> Option<(&'static str, String)> {
    let mut best: Option<(&'static str, usize, &str)> = None;
    for &(code, names) in COUNTRY_NAME_TABLE {
        for &name in names {
            if name.len() < 3 {
                continue;
            }
            if contains_phrase_bounded(text_lower, name) {
                let score = name.len();
                if best.is_none_or(|(_, prev, _)| score > prev) {
                    best = Some((code, score, name));
                }
            }
        }
    }
    best.map(|(code, _, label)| (code, label.to_owned()))
}

fn contains_phrase_bounded(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let abs = start + rel;
        let end = abs + needle.len();
        let before_ok = haystack[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = abs + needle.chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// Извлекает текущий регион аккаунта со страницы `policies.google.com/country-association-form`.
pub fn parse_country_association(xml_text: &str) -> Option<(&'static str, String)> {
    if xml_text.trim().is_empty() {
        return None;
    }
    let nodes = iter_ui_nodes(xml_text);
    // 1. Сначала ищем узел, в котором рядом есть контекстный маркер ("Current country: Germany" и т.п.)
    for node in &nodes {
        for key in ["text", "content-desc"] {
            let Some(raw) = node.get(key) else {
                continue;
            };
            let lower = raw.trim().to_lowercase();
            if lower.is_empty() {
                continue;
            }
            if COUNTRY_CONTEXT_MARKERS.iter().any(|m| lower.contains(m)) {
                if let Some((code, _)) = match_country_name(&lower) {
                    return Some((code, raw.trim().to_owned()));
                }
            }
        }
    }
    // 2. Затем ищем отдельный короткий узел ровно с названием страны (значение под заголовком).
    let mut saw_context = false;
    for node in &nodes {
        for key in ["text", "content-desc"] {
            let Some(raw) = node.get(key) else {
                continue;
            };
            let lower = raw.trim().to_lowercase();
            if lower.is_empty() {
                continue;
            }
            if COUNTRY_CONTEXT_MARKERS.iter().any(|m| lower.contains(m)) {
                saw_context = true;
                continue;
            }
            if saw_context {
                let clean = raw.trim();
                if clean.chars().count() <= 40 {
                    if let Some((code, _)) = match_country_name(&lower) {
                        if COUNTRY_NAME_TABLE
                            .iter()
                            .find(|(cc, _)| *cc == code)
                            .is_some_and(|(_, names)| {
                                names
                                    .iter()
                                    .any(|n| n.eq_ignore_ascii_case(clean) || *n == lower)
                            })
                        {
                            return Some((code, clean.to_owned()));
                        }
                    }
                }
            }
        }
    }
    None
}

const ACCOUNT_BADGE_MARKERS: &[&str] = &[
    "google account:",
    "signed in as",
    "account and settings",
    "аккаунт google:",
    "вы вошли как",
    "google-konto:",
    "angemeldet als",
    "compte google:",
    "connecté en tant que",
    "google-account:",
    "ingelogd als",
    "konto google:",
    "zalogowano jako",
    "акаунт в google:",
    "google hesabı:",
];

/// Извлекает email именно активного аккаунта из бейджа/иконки профиля (не из текста статьи).
pub fn extract_active_account_email(xml_text: &str) -> Option<String> {
    if xml_text.trim().is_empty() {
        return None;
    }
    for node in iter_ui_nodes(xml_text) {
        for key in ["content-desc", "text"] {
            let Some(raw) = node.get(key) else {
                continue;
            };
            let lower = raw.to_lowercase();
            if lower.is_empty() || !ACCOUNT_BADGE_MARKERS.iter().any(|m| lower.contains(m)) {
                continue;
            }
            let emails = detect_other_google_emails(raw, "");
            if let Some(first) = emails.into_iter().next() {
                return Some(first);
            }
        }
    }
    None
}

const AVATAR_KEYWORDS: &[&str] = &[
    "google account",
    "account and settings",
    "signed in as",
    "аккаунт google",
    "аккаунт и настройки",
    "вы вошли как",
    "google-konto",
    "konto und einstellungen",
    "compte google",
    "google-account",
    "konto google",
    "profil",
    "profile",
    "профиль",
];

/// Ищет кнопку аватара/профиля в правом верхнем углу YouTube, Gmail или Play Store.
pub fn find_account_avatar_button(
    xml_text: &str,
    screen_w: u32,
    screen_h: u32,
) -> Option<(u32, u32)> {
    let min_x = (f64::from(screen_w) * 0.65) as u32;
    let max_y = (f64::from(screen_h) * 0.22) as u32;
    for node in iter_ui_nodes(xml_text) {
        if node.get("enabled").is_some_and(|v| v == "false") {
            continue;
        }
        let Some(bounds) = node.get("bounds") else {
            continue;
        };
        let Some((x1, y1, x2, y2)) = parse_bounds(bounds) else {
            continue;
        };
        let cx = (x1 + x2) / 2;
        let cy = (y1 + y2) / 2;
        if cx < min_x || cy > max_y {
            continue;
        }
        let desc = node
            .get("content-desc")
            .map(|s| s.to_lowercase())
            .unwrap_or_default();
        let text = node
            .get("text")
            .map(|s| s.to_lowercase())
            .unwrap_or_default();
        let matched = AVATAR_KEYWORDS
            .iter()
            .any(|kw| desc.contains(kw) || text.contains(kw));
        if matched {
            return Some((cx, cy));
        }
    }
    None
}

const ANR_KEYWORDS: &[&str] = &[
    "isn't responding",
    "keeps stopping",
    "has stopped",
    "не отвечает",
    "постоянно останавливается",
    "произошёл сбой",
    "произошел сбой",
    "reagiert nicht",
    "wird wiederholt beendet",
    "ne répond pas",
    "s'arrête systématiquement",
    "reageert niet",
    "stopt steeds",
    "nie odpowiada",
    "nie działa",
    "не отговаря",
    "yanıt vermiyor",
];

const ANR_DISMISS_BUTTONS: &[&str] = &[
    "Close app",
    "Закрыть приложение",
    "App schließen",
    "Fermer l'application",
    "App sluiten",
    "Zamknij aplikację",
    "Затваряне на приложението",
    "Uygulamayı kapat",
    "OK",
    "ОК",
];

/// Определяет системное окно зависания или сбоя приложения Android (ANR / crash).
pub fn is_anr_or_crash_dialog(xml_text: &str) -> bool {
    let lower = xml_text.to_lowercase();
    ANR_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Находит кнопку закрытия системного окна ANR/сбоя.
pub fn find_anr_dismiss_button(xml_text: &str) -> Option<(u32, u32)> {
    find_action_button(xml_text, ANR_DISMISS_BUTTONS)
}

const APPEAL_CONFIRMATION_KEYWORDS: &[&str] = &[
    "thank you for contacting",
    "thank you. we received",
    "your request has been submitted",
    "request submitted",
    "we've received your request",
    "we'll review",
    "спасибо за обращение",
    "заявка отправлена",
    "мы получили ваш запрос",
    "vielen dank",
    "wir haben ihre anfrage erhalten",
    "merci",
    "nous avons bien reçu votre demande",
    "bedankt",
    "we hebben je verzoek ontvangen",
    "dziękujemy",
    "otrzymaliśmy twoje zgłoszenie",
    "благодарим",
    "получихме заявката ви",
];

/// Проверяет, что форма смены региона Google приняла заявку.
pub fn is_appeal_confirmation_screen(xml_text: &str) -> bool {
    let lower = xml_text.to_lowercase();
    APPEAL_CONFIRMATION_KEYWORDS
        .iter()
        .any(|kw| lower.contains(kw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret_str(secret: Option<Zeroizing<String>>) -> Option<String> {
        secret.map(|value| value.to_string())
    }

    #[test]
    fn totp_rfc6238_sha1_vectors() {
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        for (time, expected) in [
            (59u64, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
        ] {
            assert_eq!(
                generate_totp_code(secret, Some(time), 30).unwrap().as_str(),
                expected
            );
        }
    }

    #[test]
    fn totp_accepts_spaces_case_and_padding() {
        let expected = generate_totp_code("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", Some(59), 30)
            .unwrap()
            .to_string();
        for secret in [
            "gezd gnbv gy3t qojq gezd gnbv gy3t qojq",
            "GEZD-GNBV-GY3T-QOJQ-GEZD-GNBV-GY3T-QOJQ",
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ====",
        ] {
            assert_eq!(
                generate_totp_code(secret, Some(59), 30).unwrap().as_str(),
                expected
            );
        }
        assert_eq!(
            generate_totp_code("JBSWY3DPEHPK3PXP", Some(59), 30)
                .unwrap()
                .len(),
            6
        );
    }

    #[test]
    fn totp_rejects_invalid_inputs_and_zero_step() {
        assert_eq!(
            generate_totp_code("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", Some(59), 0),
            Err("Некорректный шаг TOTP.")
        );
        for secret in ["", "ABC0", "ABC10", "ABC100", "AAAAAAAAAAAAAAAAA", "ABC"] {
            assert!(generate_totp_code(secret, Some(59), 30).is_err());
        }
        let now = generate_totp_code("JBSWY3DPEHPK3PXP", None, 30).unwrap();
        assert_eq!(now.len(), 6);
        assert!(now.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(
            generate_totp_code(
                "IFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQI=",
                Some(59),
                30
            )
            .unwrap()
            .as_str(),
            "968165"
        );
        assert_eq!(
            generate_totp_code(
                "IFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKBIFAUCQKB",
                Some(59),
                30
            )
            .unwrap()
            .as_str(),
            "549712"
        );
    }

    #[test]
    fn extract_totp_secret_variants() {
        assert_eq!(
            secret_str(extract_totp_secret("2FA: abcd efgh ijkl mnop")).as_deref(),
            Some("ABCDEFGHIJKLMNOP")
        );
        assert_eq!(
            secret_str(extract_totp_secret(
                "Резервная почта: backup@mail.com\n2fa: JBSW Y3DP EHPK 3PXP JBSW Y3DP EHPK 3PXP\n"
            ))
            .as_deref(),
            Some("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP")
        );
        assert_eq!(
            secret_str(extract_totp_secret(
                "Заметка\nключ: gezd-gnbv-gy3t-qojq gezd gnbv gy3t qojq\n"
            ))
            .as_deref(),
            Some("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ")
        );
        assert_eq!(
            secret_str(extract_totp_secret("notes: JBSWY3DPEHPK3PXP")).as_deref(),
            Some("JBSWY3DPEHPK3PXP")
        );
        assert_eq!(secret_str(extract_totp_secret("просто текст")), None);
        assert_eq!(secret_str(extract_totp_secret("")), None);
        assert_eq!(secret_str(extract_totp_secret("   \n  ")), None);
        assert_eq!(
            secret_str(extract_totp_secret("TOKEN: ABCDEFGHIJKLMN0")),
            None
        );
        let too_long = "A".repeat(65);
        assert_eq!(secret_str(extract_totp_secret(&too_long)), None);
        assert_eq!(secret_str(extract_totp_secret("ABCDEFGHIJKLMN018")), None);
        assert_eq!(secret_str(extract_totp_secret("a")), None);
        assert_eq!(secret_str(extract_totp_secret("ab\ncd")), None);
    }

    #[test]
    fn google_accounts_are_parsed_and_deduplicated() {
        let dumpsys = "  Accounts: 3\n\
            Account { name=us.target@gmail.com, type=com.google }\n\
            Account {name=other@gmail.com,type=com.google}\n\
            Account { name=local, type=com.whatsapp }\n\
            Account { name=US.Target@Gmail.com, type=com.google }\n\
            Account { name=third@googlemail.com, type=com.google}";
        assert_eq!(
            parse_google_accounts(dumpsys),
            vec![
                "us.target@gmail.com",
                "other@gmail.com",
                "third@googlemail.com"
            ]
        );
        assert!(parse_google_accounts("").is_empty());
        assert!(parse_google_accounts("Account { name=x, type=com.android }").is_empty());
    }

    #[test]
    fn other_google_emails_are_detected_case_insensitively() {
        let xml = r#"<node text="Signed in as wrong.user@gmail.com" />
            <node text="Второй: Second.User@GoogleMail.com, второй: second.user@googlemail.com" />
            <node text="us.target@gmail.com" content-desc="WRONG.USER@GMAIL.COM" />
            <node text="не gmail: user@notgmail.com" />"#;
        assert_eq!(
            detect_other_google_emails(xml, "us.target@gmail.com"),
            vec!["wrong.user@gmail.com", "Second.User@GoogleMail.com"]
        );
        assert!(detect_other_google_emails("", "us.target@gmail.com").is_empty());
        let none = r#"<node text="us.target@gmail.com" />"#;
        assert!(detect_other_google_emails(none, " US.TARGET@gmail.com ").is_empty());
    }

    #[test]
    fn screen_dimensions_are_parsed_with_fallback() {
        assert_eq!(
            parse_screen_dimensions("Physical size: 1080x2400\nOverride size: 720x1600\n"),
            (1080, 2400)
        );
        assert_eq!(
            parse_screen_dimensions("Physical size: 0x2400"),
            (720, 1600)
        );
        assert_eq!(
            parse_screen_dimensions("Physical size: 1080X2400"),
            (720, 1600)
        );
        assert_eq!(parse_screen_dimensions("ошибка"), (720, 1600));
        assert_eq!(parse_screen_dimensions(""), (720, 1600));
    }

    #[test]
    fn bounds_are_parsed_strictly() {
        assert_eq!(parse_bounds("  [10,20][30,40]  "), Some((10, 20, 30, 40)));
        assert_eq!(parse_bounds("[10,20][10,40]"), None);
        assert_eq!(parse_bounds("[10,20][30,20]"), None);
        assert_eq!(parse_bounds("[10,20][30,40]x"), None);
        assert_eq!(parse_bounds("10,20][30,40"), None);
        assert_eq!(parse_bounds(""), None);
    }

    #[test]
    fn ui_nodes_decode_entities_and_fallback_on_truncated_xml() {
        let xml =
            r#"<hierarchy><node text="A &amp; B &lt;C&gt;" bounds="[0,0][10,10]" /></hierarchy>"#;
        let nodes = iter_ui_nodes(xml);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].get("text").map(String::as_str), Some("A & B <C>"));
        assert_eq!(
            nodes[0].get("bounds").map(String::as_str),
            Some("[0,0][10,10]")
        );

        let truncated = r#"<hierarchy><node text="First" bounds="[1,2][3,4]"><node content-desc='Second' bounds="[5,6][7,8]">"#;
        let nodes = iter_ui_nodes(truncated);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].get("text").map(String::as_str), Some("First"));
        assert_eq!(
            nodes[1].get("content-desc").map(String::as_str),
            Some("Second")
        );
        assert!(iter_ui_nodes("  ").is_empty());
    }

    #[test]
    fn find_action_button_matches_exact_word_partial_and_skips_disabled() {
        let xml = r#"<hierarchy>
            <node text="Войти" bounds="[10,10][30,30]" />
            <node text="Sign in" bounds="[20,20][40,40]" />
            <node text="Подтвердить вход" bounds="[30,30][50,50]" />
            <node text="Да" enabled="false" bounds="[0,0][100,100]" />
            <node content-desc="Да &amp; нет" bounds="[40,40][60,60]" />
            <node text="Кнопка" bounds="[50,50][70,70]" />
        </hierarchy>"#;
        assert_eq!(find_action_button(xml, &[" войти "]), Some((20, 20)));
        assert_eq!(find_action_button(xml, &["sign"]), Some((30, 30)));
        assert_eq!(find_action_button(xml, &["подтверд"]), Some((40, 40)));
        assert_eq!(find_action_button(xml, &["да & нет"]), Some((50, 50)));
        assert_eq!(find_action_button(xml, &["кнот"]), None);
        assert_eq!(find_action_button(xml, &["missing"]), None);
        assert_eq!(find_action_button("", &["next"]), None);
    }

    #[test]
    fn content_edit_texts_filter_bar_top_and_bottom_navigation() {
        let xml = r#"<hierarchy>
            <node class="android.widget.EditText" bounds="[0,100][200,220]" />
            <node class="android.widget.EditText" resource-id="com.android.chrome:id/url_bar" bounds="[0,300][200,400]" />
            <node class="android.widget.EditText" resource-id="app:id/omnibox" bounds="[0,300][200,400]" />
            <node class="android.widget.EditText" resource-id="app:id/toolbar_search" bounds="[0,300][200,400]" />
            <node class="android.widget.AutoCompleteTextView" bounds="[0,300][200,400]" />
            <node class="android.widget.EditText" enabled="false" bounds="[0,300][200,400]" />
            <node class="android.widget.EditText" bounds="[0,300][0,400]" />
            <node class="android.widget.EditText" bounds="[100,300][300,400]" />
            <node class="android.widget.EditText" bounds="[50,500][150,600]" />
            <node class="android.widget.EditText" bounds="[0,1399][20,1450]" />
            <node class="android.widget.EditText" bounds="[0,1400][20,1450]" />
        </hierarchy>"#;
        assert_eq!(
            extract_content_edit_texts(xml, 1500),
            vec![(200, 350), (100, 550), (10, 1424)]
        );
        let real_xml = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
        <hierarchy rotation="0">
            <node index="0" text="Вход" resource-id="" class="android.widget.TextView" bounds="[304,256][416,318]" />
            <node NAF="true" index="3" text="" resource-id="identifierId" class="android.widget.EditText" content-desc="" bounds="[50,626][670,736]" />
            <node index="0" text="Далее" resource-id="" class="android.widget.Button" content-desc="" enabled="true" bounds="[504,1392][680,1448]" />
        </hierarchy>"#;
        assert_eq!(extract_content_edit_texts(real_xml, 1600), vec![(360, 681)]);
        assert_eq!(
            find_action_button(real_xml, &["Далее", "Next"]),
            Some((592, 1420))
        );
    }

    #[test]
    fn url_encode_query_matches_quote_plus() {
        assert_eq!(url_encode_query("hello world"), "hello+world");
        assert_eq!(
            url_encode_query("Привет мир"),
            "%D0%9F%D1%80%D0%B8%D0%B2%D0%B5%D1%82+%D0%BC%D0%B8%D1%80"
        );
        assert_eq!(url_encode_query("a+b&c/d?e=f"), "a%2Bb%26c%2Fd%3Fe%3Df");
        assert_eq!(url_encode_query("_.-~AZaz09"), "_.-~AZaz09");
        assert_eq!(url_encode_query("é"), "%C3%A9");
        assert_eq!(url_encode_query(""), "");
    }

    #[test]
    fn parses_country_association_across_languages() {
        let en = r#"<hierarchy><node text="Current country version: Germany" /></hierarchy>"#;
        assert_eq!(parse_country_association(en).map(|(c, _)| c), Some("DE"));

        let ru = r#"<hierarchy><node text="Текущая страна" /><node text="Россия" /></hierarchy>"#;
        assert_eq!(parse_country_association(ru).map(|(c, _)| c), Some("RU"));

        let fr = r#"<hierarchy><node text="Pays actuel" /><node text="France" /></hierarchy>"#;
        assert_eq!(parse_country_association(fr).map(|(c, _)| c), Some("FR"));

        let nl = r#"<hierarchy><node text="Huidig land: Nederland" /></hierarchy>"#;
        assert_eq!(parse_country_association(nl).map(|(c, _)| c), Some("NL"));

        assert!(
            parse_country_association(r#"<hierarchy><node text="Hello world" /></hierarchy>"#)
                .is_none()
        );
    }

    #[test]
    fn extracts_active_account_badge_and_detects_anr_and_appeal() {
        let badge = r#"<hierarchy>
            <node text="Article mentions press@gmail.com" />
            <node content-desc="Google Account: Anna (anna.de@gmail.com)" bounds="[600,40][700,120]" />
        </hierarchy>"#;
        assert_eq!(
            extract_active_account_email(badge).as_deref(),
            Some("anna.de@gmail.com")
        );
        assert_eq!(
            find_account_avatar_button(badge, 720, 1600),
            Some((650, 80))
        );

        let anr = r#"<hierarchy><node text="YouTube isn't responding" /><node text="Close app" bounds="[100,900][500,980]" /></hierarchy>"#;
        assert!(is_anr_or_crash_dialog(anr));
        assert_eq!(find_anr_dismiss_button(anr), Some((300, 940)));

        assert!(is_appeal_confirmation_screen(
            r#"<hierarchy><node text="Thank you for contacting Google. We received your request." /></hierarchy>"#
        ));
    }
}
