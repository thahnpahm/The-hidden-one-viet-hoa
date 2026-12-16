//! Bảng thuật ngữ 2 tầng (`==` khớp nguyên cụm UI, `=` thay thế trong câu) dùng Aho-Corasick O(N) và hậu xử lý tiếng Việt.

use std::collections::{HashMap, VecDeque};

use crate::ocr::is_cjk;

#[derive(Clone, Debug, Default)]
struct AcNode {
    /// Chuyển trạng thái sắp theo byte tăng dần để tìm nhị phân gọn bộ nhớ.
    next: Vec<(u8, u32)>,
    fail: u32,
    depth: usize,
    /// Mẫu dài nhất kết thúc đúng tại node này: `(index trong inline, độ dài byte)`.
    out: Option<(usize, usize)>,
    /// Đường tắt tới node tiền tố gần nhất có `out.is_some()`.
    dict_link: u32,
}

/// Bộ khớp Aho-Corasick `LeftmostLongest` an toàn UTF-8 chạy tuyến tính $O(N)$ theo độ dài câu.
#[derive(Clone, Debug, Default)]
pub struct AcMatcher {
    nodes: Vec<AcNode>,
}

impl AcMatcher {
    pub fn build(inline: &[(String, String)]) -> Self {
        let mut nodes = vec![AcNode::default()];
        for (idx, (pat, _)) in inline.iter().enumerate() {
            if pat.is_empty() || pat.is_ascii() {
                continue;
            }
            let mut cur = 0usize;
            for &b in pat.as_bytes() {
                let nxt = match nodes[cur].next.binary_search_by_key(&b, |&(k, _)| k) {
                    Ok(pos) => nodes[cur].next[pos].1 as usize,
                    Err(pos) => {
                        let id = nodes.len() as u32;
                        let depth = nodes[cur].depth + 1;
                        nodes[cur].next.insert(pos, (b, id));
                        nodes.push(AcNode {
                            depth,
                            ..Default::default()
                        });
                        id as usize
                    }
                };
                cur = nxt;
            }
            let len = pat.len();
            if nodes[cur].out.is_none() {
                nodes[cur].out = Some((idx, len));
            }
        }

        // Xây failure link & dict link theo BFS
        let mut q = VecDeque::new();
        let root_children: Vec<(u8, u32)> = nodes[0].next.clone();
        for (_, child) in root_children {
            q.push_back(child as usize);
        }
        while let Some(u) = q.pop_front() {
            let children: Vec<(u8, u32)> = nodes[u].next.clone();
            for (b, v_u32) in children {
                let v = v_u32 as usize;
                let mut f = nodes[u].fail as usize;
                let fail_to = loop {
                    if let Ok(pos) = nodes[f].next.binary_search_by_key(&b, |&(k, _)| k) {
                        break nodes[f].next[pos].1;
                    }
                    if f == 0 {
                        break 0;
                    }
                    f = nodes[f].fail as usize;
                };
                nodes[v].fail = fail_to;
                let f_idx = fail_to as usize;
                nodes[v].dict_link = if nodes[f_idx].out.is_some() {
                    fail_to
                } else {
                    nodes[f_idx].dict_link
                };
                q.push_back(v);
            }
        }
        Self { nodes }
    }

    #[inline]
    fn step(&self, mut state: usize, b: u8) -> usize {
        loop {
            if let Ok(pos) = self.nodes[state].next.binary_search_by_key(&b, |&(k, _)| k) {
                return self.nodes[state].next[pos].1 as usize;
            }
            if state == 0 {
                return 0;
            }
            state = self.nodes[state].fail as usize;
        }
    }

    /// Tìm mọi cụm khớp không chồng lấn theo quy tắc **trái nhất, dài nhất** (`LeftmostLongest`).
    /// Trả về danh sách `(start_byte, end_byte, inline_idx)`.
    pub fn find_leftmost_longest(&self, text: &str) -> Vec<(usize, usize, usize)> {
        if self.nodes.len() <= 1 || text.is_empty() {
            return Vec::new();
        }
        let bytes = text.as_bytes();
        let mut hits = Vec::new();
        let mut scan_from = 0usize;

        while scan_from < bytes.len() {
            let mut state = 0usize;
            // (start, end, pat_len, inline_idx)
            let mut best: Option<(usize, usize, usize, usize)> = None;
            let mut pos = scan_from;

            while pos < bytes.len() {
                state = self.step(state, bytes[pos]);
                let end = pos + 1;
                let earliest_start = end - self.nodes[state].depth;

                if let Some((b_start, b_end, _, b_idx)) = best {
                    if earliest_start > b_start {
                        hits.push((b_start, b_end, b_idx));
                        scan_from = b_end;
                        best = None;
                        break;
                    }
                }

                // Kiểm tra output dài nhất tại `state` và các hậu tố trên `dict_link`
                let mut cur = state;
                loop {
                    if let Some((idx, plen)) = self.nodes[cur].out {
                        let m_start = end - plen;
                        if m_start >= scan_from {
                            let take = match best {
                                None => true,
                                Some((b_start, _, b_len, _)) => {
                                    m_start < b_start || (m_start == b_start && plen > b_len)
                                }
                            };
                            if take {
                                best = Some((m_start, end, plen, idx));
                            }
                        }
                    }
                    let dl = self.nodes[cur].dict_link as usize;
                    if dl == 0 {
                        break;
                    }
                    cur = dl;
                }
                pos += 1;
            }

            if pos == bytes.len() {
                if let Some((b_start, b_end, _, b_idx)) = best {
                    hits.push((b_start, b_end, b_idx));
                    scan_from = b_end;
                } else {
                    break;
                }
            }
        }
        hits
    }
}

#[derive(Clone, Debug, Default)]
pub struct Glossary {
    /// Khớp chính xác nguyên cụm UI (`中文==Tiếng Việt`) -> 0ms, không gọi mạng.
    pub exact: HashMap<String, String>,
    /// Tên riêng, chiêu thức (`中文=Tiếng Việt`), sắp dài trước ngắn sau.
    pub inline: Vec<(String, String)>,
    /// Bộ khớp Aho-Corasick $O(N)$ cho `inline`.
    pub matcher: AcMatcher,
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
    let matcher = AcMatcher::build(&inline);
    Glossary { exact, inline, matcher }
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

impl Glossary {
    /// Thay thuật ngữ trong 1 lượt quét $O(N)$ bằng Aho-Corasick `LeftmostLongest`.
    pub fn protect_text(&self, s: &str) -> (String, Vec<String>) {
        protect_with_matcher(s, &self.inline, &self.matcher)
    }

    /// Lọc ra các cặp thuật ngữ `(zh, vi)` thực sự xuất hiện trong lô câu (tối đa 40 cặp) để nhúng gọn vào prompt LLM.
    pub fn matched_terms_for_batch(&self, lines: &[String]) -> Vec<(String, String)> {
        let mut seen = HashMap::new();
        let mut out = Vec::new();
        for line in lines {
            for (_, _, idx) in self.matcher.find_leftmost_longest(line) {
                let (ref k, ref v) = self.inline[idx];
                if !v.is_empty() && !seen.contains_key(k.as_str()) {
                    seen.insert(k.as_str(), ());
                    out.push((k.clone(), v.clone()));
                    if out.len() >= 40 {
                        return out;
                    }
                }
            }
        }
        out
    }
}

/// Thay thuật ngữ có trong câu bằng mã giữ chỗ, đánh số theo thứ tự gặp trong câu.
/// Chèn khoảng trắng quanh mã để các từ ghép sát nhau (vd `张楚岚金光咒`) không dính vào nhau.
#[cfg(test)]
pub fn protect(s: &str, inline: &[(String, String)]) -> (String, Vec<String>) {
    let matcher = AcMatcher::build(inline);
    protect_with_matcher(s, inline, &matcher)
}

fn protect_with_matcher(
    s: &str,
    inline: &[(String, String)],
    matcher: &AcMatcher,
) -> (String, Vec<String>) {
    let hits = matcher.find_leftmost_longest(s);
    if hits.is_empty() {
        return (collapse_spaces(s), Vec::new());
    }
    let mut out = String::with_capacity(s.len() + hits.len() * 6);
    let mut vals: Vec<String> = Vec::new();
    let mut key_to_idx: HashMap<&str, usize> = HashMap::new();
    let mut cur = 0usize;

    for (start, end, pat_idx) in hits {
        if start < cur {
            continue;
        }
        out.push_str(&s[cur..start]);
        let (ref pat, ref vi) = inline[pat_idx];
        let tok_idx = match key_to_idx.get(pat.as_str()) {
            Some(&i) => i,
            None => {
                let i = vals.len();
                vals.push(vi.clone());
                key_to_idx.insert(pat.as_str(), i);
                i
            }
        };
        if let Some(prev) = out.chars().next_back() {
            if !prev.is_whitespace() && !is_open_punct(prev) {
                out.push(' ');
            }
        }
        out.push_str(&token(tok_idx));
        let rest = &s[end..];
        if let Some(next) = rest.chars().next() {
            if !next.is_whitespace() && !is_close_punct(next) {
                out.push(' ');
            }
        }
        cur = end;
    }
    out.push_str(&s[cur..]);
    (collapse_spaces(&out), vals)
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
    if vals.is_empty() {
        return t.to_string();
    }
    let mut out = t.to_string();
    for (i, val) in vals.iter().enumerate().rev() {
        let exact = token(i);
        if out.contains(&exact) && !out.to_ascii_lowercase().contains(&format!("zx {i}")) {
            out = out.replace(&exact, val);
        } else {
            out = replace_token_ci(&out, i, val);
        }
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
