//! Bảng thuật ngữ 2 tầng (`==` khớp nguyên cụm UI, `=` thay thế trong câu) và hậu xử lý tiếng Việt.

use std::collections::HashMap;

use crate::ocr::is_cjk;

#[derive(Clone, Debug, Default)]
pub struct Glossary {
    /// Khớp chính xác nguyên cụm UI (`中文==Tiếng Việt`) -> 0ms, không gọi mạng.
    pub exact: HashMap<String, String>,
    /// Tên riêng, chiêu thức (`中文=Tiếng Việt`), sắp dài trước ngắn sau.
    pub inline: Vec<(String, String)>,
}

/// Phân tích nội dung `thuat_ngu.txt`:
/// - `中文==Tiếng Việt`: khớp nguyên cụm (kiểm tra `==` trước `=`).
/// - `中文=Tiếng Việt`: thuật ngữ lồng trong câu, từ dài khớp trước.
/// - Bỏ qua dòng trống và dòng bắt đầu bằng `#`.
pub fn parse_glossary(t: &str) -> Glossary {
    let mut exact = HashMap::new();
    let mut inline: Vec<(String, String)> = Vec::new();
    for raw in t.lines() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some((a, b)) = l.split_once("==") {
            let (k, v) = (a.trim(), b.trim());
            if !k.is_empty() && !v.is_empty() {
                exact.insert(k.to_string(), v.to_string());
            }
            continue;
        }
        if let Some((a, b)) = l.split_once('=') {
            let (k, v) = (a.trim(), b.trim());
            if !k.is_empty() {
                inline.push((k.to_string(), v.to_string()));
            }
        }
    }
    inline.sort_by_key(|(a, _)| std::cmp::Reverse(a.chars().count()));
    Glossary { exact, inline }
}

/// Tra khớp nguyên cụm UI (cũng thử bỏ dấu ngoặc/chấm cuối câu thường gặp trong menu).
pub fn lookup_exact(s: &str, g: &Glossary) -> Option<String> {
    let trimmed = s.trim();
    if let Some(v) = g.exact.get(trimmed) {
        return Some(postprocess_vi(v));
    }
    let stripped = trimmed.trim_matches(|c| matches!(c, '·' | '•' | ':' | '：' | '。'));
    if !stripped.is_empty() && stripped != trimmed {
        if let Some(v) = g.exact.get(stripped) {
            return Some(postprocess_vi(v));
        }
    }
    None
}

/// Mã giữ chỗ thứ i: `ZX0X`, `ZX1X`, ... (có hậu tố `X` cố định nên không bao giờ trùng tiền tố).
pub fn token(i: usize) -> String {
    format!("ZX{i}X")
}

/// Thay thuật ngữ có trong câu bằng mã giữ chỗ, đánh số theo thứ tự gặp trong câu.
/// Chèn khoảng trắng quanh mã để các từ ghép sát nhau (vd `张楚岚金光咒`) không dính vào nhau.
pub fn protect(s: &str, inline: &[(String, String)]) -> (String, Vec<String>) {
    let (mut out, mut vals) = (s.to_string(), vec![]);
    for (k, v) in inline {
        // Khoá toàn ASCII (vd "A", "ZX") có thể trùng vào chính mã giữ chỗ -> bỏ qua.
        if k.is_ascii() {
            continue;
        }
        if out.contains(k.as_str()) {
            let tok = token(vals.len());
            out = replace_with_padding(&out, k, &tok);
            vals.push(v.clone());
        }
    }
    (collapse_spaces(&out), vals)
}

fn replace_with_padding(s: &str, pat: &str, tok: &str) -> String {
    let mut res = String::with_capacity(s.len() + 16);
    let mut rest = s;
    while let Some(idx) = rest.find(pat) {
        let before = &rest[..idx];
        res.push_str(before);
        if let Some(prev) = res.chars().next_back() {
            if !prev.is_whitespace() && !is_open_punct(prev) {
                res.push(' ');
            }
        }
        res.push_str(tok);
        rest = &rest[idx + pat.len()..];
        if let Some(next) = rest.chars().next() {
            if !next.is_whitespace() && !is_close_punct(next) {
                res.push(' ');
            }
        }
    }
    res.push_str(rest);
    res
}

fn is_open_punct(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '（' | '【' | '「' | '『' | '“' | '"')
}

fn is_close_punct(c: char) -> bool {
    matches!(
        c,
        ',' | '.' | '!' | '?' | ':' | ';' | ')' | ']' | '}' | '，' | '。' | '！' | '？' | '：'
            | '；' | '、' | '）' | '】' | '」' | '』' | '”' | '"'
    )
}

/// Phục hồi mã giữ chỗ không phân biệt hoa/thường (và chịu được khoảng trắng lạc kiểu `ZX 0X` / `zx 0 x`).
pub fn restore(t: &str, vals: &[String]) -> String {
    let mut out = t.to_string();
    for (i, val) in vals.iter().enumerate().rev() {
        out = replace_token_ci(&out, i, val);
    }
    out
}

fn replace_token_ci(text: &str, idx: usize, val: &str) -> String {
    let needle = format!("zx{idx}x");
    let lower = text.to_ascii_lowercase();
    if lower.len() == text.len() {
        // Nhanh: dùng thẳng chỉ số byte khi độ dài ASCII không đổi (99.9% trường hợp)
        if !lower.contains(&needle) {
            return replace_spaced_token_ci(text, idx, val);
        }
        let mut out = String::with_capacity(text.len() + val.len());
        let mut pos = 0;
        while let Some(rel) = lower[pos..].find(&needle) {
            let hit = pos + rel;
            out.push_str(&text[pos..hit]);
            out.push_str(val);
            pos = hit + needle.len();
        }
        out.push_str(&text[pos..]);
        return out;
    }
    // Trường hợp hiếm có ký tự Unicode đổi độ dài khi lower-case -> xử lý theo char
    let exact_upper = format!("ZX{idx}X");
    let exact_lower = format!("zx{idx}x");
    let exact_title = format!("Zx{idx}x");
    let out = text
        .replace(&exact_upper, val)
        .replace(&exact_lower, val)
        .replace(&exact_title, val);
    replace_spaced_token_ci(&out, idx, val)
}

fn replace_spaced_token_ci(text: &str, idx: usize, val: &str) -> String {
    let digits = idx.to_string();
    let spaced_variants = [
        format!("ZX {digits}X"),
        format!("zx {digits}x"),
        format!("Zx {digits}x"),
        format!("ZX {digits} X"),
        format!("zx {digits} x"),
    ];
    let mut out = text.to_string();
    for v in spaced_variants {
        if out.contains(&v) {
            out = out.replace(&v, val);
        }
    }
    out
}

/// Còn ký tự Hán cần gửi đi dịch hay đã giải quyết hoàn toàn bằng thuật ngữ nội bộ.
pub fn needs_translation(protected: &str) -> bool {
    protected.chars().any(is_cjk)
}

/// Hậu xử lý câu tiếng Việt: chuẩn hóa dấu câu Trung còn sót, bỏ khoảng trắng thừa, viết hoa chữ cái đầu.
pub fn postprocess_vi(s: &str) -> String {
    let mut buf = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '，' | '、' => buf.push_str(", "),
            '。' => buf.push_str(". "),
            '！' => buf.push_str("! "),
            '？' => buf.push_str("? "),
            '：' => buf.push_str(": "),
            '；' => buf.push_str("; "),
            '（' => buf.push('('),
            '）' => buf.push(')'),
            '【' => buf.push('['),
            '】' => buf.push(']'),
            '「' | '『' | '“' | '《' => buf.push('"'),
            '」' | '』' | '”' | '》' => buf.push('"'),
            '…' => {
                while chars.peek() == Some(&'…') {
                    chars.next();
                }
                buf.push_str("...");
            }
            _ => buf.push(c),
        }
    }

    let collapsed = collapse_spaces(&buf);
    let mut cleaned = String::with_capacity(collapsed.len());
    let mut prev_open = false;
    for c in collapsed.chars() {
        if matches!(c, ',' | '.' | '!' | '?' | ':' | ';' | ')' | ']') && cleaned.ends_with(' ') {
            cleaned.pop();
        }
        if c == ' ' && prev_open {
            prev_open = false;
            continue;
        }
        prev_open = matches!(c, '(' | '[');
        cleaned.push(c);
    }

    capitalize_first(cleaned.trim())
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(c);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn capitalize_first(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut done = false;
    for c in s.chars() {
        if !done && c.is_alphabetic() {
            for uc in c.to_uppercase() {
                out.push(uc);
            }
            done = true;
        } else {
            out.push(c);
        }
    }
    out
}
