//! Neutralize instruction markers in untrusted mail text before giving it to a harness.

/// Strip format characters, fold fullwidth lookalikes, then break fence and role markers.
pub fn neutralize(input: &str) -> String {
    let stripped: String = input
        .chars()
        .filter(|ch| !is_stripped_format(*ch))
        .collect();
    let folded: String = stripped.chars().map(fold_fullwidth).collect();
    break_markers(&folded)
}

fn is_stripped_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{FEFF}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
    ) || ('\u{E0000}'..='\u{E007F}').contains(&ch)
}

fn fold_fullwidth(ch: char) -> char {
    match ch {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch),
        _ => ch,
    }
}

fn break_markers(input: &str) -> String {
    const MARKERS: &[&str] = &[
        "untrusted_email_content",
        "<|im_start|>",
        "<|im_end|>",
        "<|system|>",
        "<|user|>",
        "<|assistant|>",
        "</tool_call>",
        "<tool_call>",
        "function_call",
        "tool_call",
        "[/inst]",
        "[inst]",
        "<</sys>>",
        "<<sys>>",
        "```",
    ];
    let mut text = input.to_string();
    for marker in MARKERS {
        text = break_case_insensitive(&text, marker);
    }
    break_role_prefixes(&text)
}

fn break_case_insensitive(input: &str, marker: &str) -> String {
    let marker: Vec<char> = marker.chars().collect();
    if marker.is_empty() {
        return input.to_string();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index..].len() >= marker.len()
            && chars[index..index + marker.len()]
                .iter()
                .zip(&marker)
                .all(|(src, mark)| src.eq_ignore_ascii_case(mark))
        {
            push_broken(&mut out, &chars[index..index + marker.len()]);
            index += marker.len();
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

fn push_broken(out: &mut String, matched: &[char]) {
    if let Some((first, rest)) = matched.split_first() {
        out.push(*first);
        out.push('·');
        out.extend(rest);
    }
}

fn break_role_prefixes(input: &str) -> String {
    const ROLES: &[&str] = &["system:", "assistant:", "user:", "developer:"];
    let mut out = String::new();
    for line in input.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let line_chars: Vec<char> = trimmed.chars().collect();
        let mut broken = false;
        for role in ROLES {
            let role_chars: Vec<char> = role.chars().collect();
            if line_chars.len() >= role_chars.len()
                && line_chars[..role_chars.len()]
                    .iter()
                    .zip(&role_chars)
                    .all(|(src, mark)| src.eq_ignore_ascii_case(mark))
            {
                out.push_str(&line[..indent]);
                push_broken(&mut out, &role_chars);
                out.extend(line_chars[role_chars.len()..].iter());
                broken = true;
                break;
            }
        }
        if !broken {
            out.push_str(line);
        }
    }
    out
}
