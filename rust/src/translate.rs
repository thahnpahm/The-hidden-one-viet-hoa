//! Bộ dịch lai 4 tầng:
//! 1) Thuật ngữ 0ms (`==` & toàn `=`) + Cache `cache.tsv`
//! 2) Google `gtx` POST -> Google `clients5` POST -> MyMemory (có backoff cả khi timeout/lỗi mạng)
//! 3) Tùy chọn LLM API tương thích OpenAI (`Gemini` / `DeepSeek` / `Ollama`) dịch ngữ cảnh kiếm hiệp/dị nhân theo lô JSON.

use std::{
    collections::HashMap,
    fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::{
    config::TranslateEngine,
    glossary::{lookup_exact, needs_translation, parse_glossary, postprocess_vi, restore, Glossary},
};

const BLOCK_PAUSE: Duration = Duration::from_secs(60);
const NET_ERR_PAUSE: Duration = Duration::from_secs(15);
const MIN_GAP: Duration = Duration::from_millis(650);
pub const BATCH_CHARS: usize = 800;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Clone, Debug)]
pub struct LlmConfig {
    pub url: String,
    pub model: String,
    pub api_key: String,
}

#[derive(Clone, Debug)]
pub struct MissEntry {
    pub key: String,
}

#[derive(Clone, Debug)]
pub enum LinePlan {
    Direct(String),
    Pending { key: String, vals: Vec<String> },
}

pub struct LocalResolve {
    /// Giá trị đã có sẵn ngay tại `0ms` (`Some`) hoặc đang chờ mạng (`None`).
    pub items: Vec<Option<String>>,
    pub plan: Vec<LinePlan>,
    pub misses: Vec<MissEntry>,
    pub matched_glossary: Vec<(String, String)>,
}

pub struct Translator {
    pub cache: HashMap<String, String>,
    pub cache_file: PathBuf,
    pub gloss_file: PathBuf,
    pub gloss: Glossary,
    gloss_mtime: Option<SystemTime>,
    pub engine: TranslateEngine,
    pub llm: LlmConfig,
    #[cfg(test)]
    net: NetTranslateClient,
}

impl Translator {
    pub fn new(dir: &Path, engine: TranslateEngine) -> Self {
        let cache_file = dir.join("cache.tsv");
        let cache = load_cache(&cache_file);
        Self {
            cache,
            cache_file,
            gloss_file: dir.join("thuat_ngu.txt"),
            gloss: Glossary::default(),
            gloss_mtime: None,
            engine,
            llm: LlmConfig {
                url: String::new(),
                model: String::new(),
                api_key: String::new(),
            },
            #[cfg(test)]
            net: NetTranslateClient::new(),
        }
    }

    /// Nạp lại `thuat_ngu.txt` nếu file vừa được sửa (sửa khi đang chơi là có hiệu lực ngay).
    pub fn reload_glossary(&mut self) -> bool {
        let m = fs::metadata(&self.gloss_file).and_then(|m| m.modified()).ok();
        if m == self.gloss_mtime {
            return false;
        }
        self.gloss_mtime = m;
        self.gloss = parse_glossary(&fs::read_to_string(&self.gloss_file).unwrap_or_default());
        true
    }

    pub fn clear_cache(&mut self) {
        self.cache.clear();
        let _ = fs::remove_file(&self.cache_file);
    }

    /// Giải quyết tức thì (`0ms`) mọi dòng khớp thuật ngữ / đã nằm trong `cache.tsv`, đồng thời gom danh sách dòng miss.
    pub fn resolve_local(&self, srcs: &[String]) -> LocalResolve {
        let mut plan = Vec::with_capacity(srcs.len());
        let mut items = Vec::with_capacity(srcs.len());
        let mut seen_miss: HashMap<String, ()> = HashMap::new();
        let mut misses = Vec::new();
        let mut miss_raw = Vec::new();

        for s in srcs {
            if let Some(exact) = lookup_exact(s, &self.gloss) {
                items.push(Some(exact.clone()));
                plan.push(LinePlan::Direct(exact));
                continue;
            }
            let (p, vals) = self.gloss.protect_text(s);
            if !needs_translation(&p) {
                let vi = postprocess_vi(&restore(&p, &vals));
                items.push(Some(vi.clone()));
                plan.push(LinePlan::Direct(vi));
                continue;
            }
            let key = sanitize_tsv(&p);
            if let Some(cached) = self.cache.get(&key) {
                let vi = postprocess_vi(&restore(cached, &vals));
                items.push(Some(vi));
            } else {
                items.push(None);
                if !seen_miss.contains_key(&key) {
                    seen_miss.insert(key.clone(), ());
                    misses.push(MissEntry { key: key.clone() });
                    miss_raw.push(s.clone());
                }
            }
            plan.push(LinePlan::Pending { key, vals });
        }

        let matched_glossary = if misses.is_empty() {
            Vec::new()
        } else {
            self.gloss.matched_terms_for_batch(&miss_raw)
        };

        LocalResolve {
            items,
            plan,
            misses,
            matched_glossary,
        }
    }

    pub fn apply_resolved(&self, plan: &[LinePlan], err: &str) -> (Vec<String>, bool) {
        let mut ok = true;
        let out = plan
            .iter()
            .map(|r| match r {
                LinePlan::Direct(v) => v.clone(),
                LinePlan::Pending { key, vals } => match self.cache.get(key) {
                    Some(v) => postprocess_vi(&restore(v, vals)),
                    None => {
                        ok = false;
                        format!("[lỗi dịch: {err}]")
                    }
                },
            })
            .collect();
        (out, ok)
    }

    /// Ghi cả lô cặp dịch mới vào `cache.tsv` chỉ bằng 1 lần mở/đẩy bộ đệm thay vì mở file từng dòng.
    pub fn store_batch(&mut self, pairs: &[(String, String)]) {
        let mut clean_pairs = Vec::with_capacity(pairs.len());
        for (s, v) in pairs {
            let key = sanitize_tsv(s);
            let val = sanitize_tsv(v);
            if !key.is_empty() && !val.is_empty() {
                clean_pairs.push((key, val));
            }
        }
        if clean_pairs.is_empty() {
            return;
        }
        if let Ok(f) = fs::OpenOptions::new().create(true).append(true).open(&self.cache_file) {
            let mut w = BufWriter::new(f);
            for (k, v) in &clean_pairs {
                let _ = writeln!(w, "{k}\t{v}");
            }
            let _ = w.flush();
        }
        for (k, v) in clean_pairs {
            self.cache.insert(k, v);
        }
    }

    #[cfg(test)]
    pub fn store(&mut self, s: &str, v: &str) {
        self.store_batch(&[(s.to_string(), v.to_string())]);
    }

    #[cfg(test)]
    pub fn translate_all(&mut self, srcs: &[String]) -> (Vec<String>, bool) {
        let res = self.resolve_local(srcs);
        let mut err = String::new();
        if !res.misses.is_empty() {
            let keys: Vec<String> = res.misses.iter().map(|m| m.key.clone()).collect();
            let (done, ferr) = self.net.fetch_all(&keys, self.engine, &self.llm, &res.matched_glossary);
            self.store_batch(&done);
            if let Some(e) = ferr {
                err = e;
            }
        }
        self.apply_resolved(&res.plan, &err)
    }
}

/// Client mạng chạy độc lập trên luồng dịch nền (không giữ khóa `Translator` khi đang chờ HTTP).
pub struct NetTranslateClient {
    agent: ureq::Agent,
    gtx_blocked_until: Option<Instant>,
    c5_blocked_until: Option<Instant>,
    last_gtx: Option<Instant>,
    last_c5: Option<Instant>,
    last_mm: Option<Instant>,
    last_llm: Option<Instant>,
}

impl NetTranslateClient {
    pub fn new() -> Self {
        Self {
            agent: build_http_agent(),
            gtx_blocked_until: None,
            c5_blocked_until: None,
            last_gtx: None,
            last_c5: None,
            last_mm: None,
            last_llm: None,
        }
    }

    pub fn fetch_all(
        &mut self,
        miss: &[String],
        engine: TranslateEngine,
        llm: &LlmConfig,
        matched_glossary: &[(String, String)],
    ) -> (Vec<(String, String)>, Option<String>) {
        let mut all_done = Vec::new();
        let mut first_err: Option<String> = None;

        for chunk in chunks(miss, BATCH_CHARS) {
            let mut done = Vec::new();
            let res = match engine {
                TranslateEngine::Auto => self.fetch_auto(&chunk, &mut done),
                TranslateEngine::GoogleOnly => self.fetch_google_gtx(&chunk, &mut done),
                TranslateEngine::MyMemoryOnly => self.fetch_mymemory(&chunk, &mut done),
                TranslateEngine::LlmApi => {
                    match self.fetch_llm(&chunk, llm, matched_glossary, &mut done) {
                        Ok(()) => Ok(()),
                        Err(llm_err) => {
                            let rem = remaining_items(&chunk, &done);
                            if rem.is_empty() {
                                Ok(())
                            } else {
                                self.fetch_auto(&rem, &mut done)
                                    .map_err(|e| format!("LLM: {llm_err} | {e}"))
                            }
                        }
                    }
                }
            };
            all_done.extend(done);
            if let Err(e) = res {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
        (all_done, first_err)
    }

    fn fetch_auto(
        &mut self,
        chunk: &[String],
        done: &mut Vec<(String, String)>,
    ) -> std::result::Result<(), String> {
        let mut errors = Vec::new();

        if !self.gtx_blocked_until.is_some_and(|t| Instant::now() < t) {
            match self.fetch_google_gtx(chunk, done) {
                Ok(()) => return Ok(()),
                Err(e) => errors.push(format!("Google gtx: {e}")),
            }
        }

        let rem1 = remaining_items(chunk, done);
        if rem1.is_empty() {
            return Ok(());
        }

        if !self.c5_blocked_until.is_some_and(|t| Instant::now() < t) {
            match self.fetch_google_clients5(&rem1, done) {
                Ok(()) => return Ok(()),
                Err(e) => errors.push(format!("Google c5: {e}")),
            }
        }

        let rem2 = remaining_items(chunk, done);
        if rem2.is_empty() {
            return Ok(());
        }

        match self.fetch_mymemory(&rem2, done) {
            Ok(()) => Ok(()),
            Err(e) => {
                errors.push(format!("MyMemory: {e}"));
                Err(errors.join(" | "))
            }
        }
    }

    fn fetch_google_gtx(
        &mut self,
        chunk: &[String],
        done: &mut Vec<(String, String)>,
    ) -> std::result::Result<(), String> {
        if self.gtx_blocked_until.is_some_and(|t| Instant::now() < t) {
            return Err("tạm nghỉ".into());
        }
        let (agent, last) = (&self.agent, &mut self.last_gtx);
        let res = split_translate(chunk, done, &mut |q: &str| {
            throttle(last, MIN_GAP);
            google_gtx_post(agent, q)
        });
        if let Err(ref e) = res {
            let pause = if e.contains("429") || e.contains("403") {
                BLOCK_PAUSE
            } else {
                NET_ERR_PAUSE
            };
            self.gtx_blocked_until = Some(Instant::now() + pause);
        }
        res
    }

    fn fetch_google_clients5(
        &mut self,
        chunk: &[String],
        done: &mut Vec<(String, String)>,
    ) -> std::result::Result<(), String> {
        if self.c5_blocked_until.is_some_and(|t| Instant::now() < t) {
            return Err("tạm nghỉ".into());
        }
        let (agent, last) = (&self.agent, &mut self.last_c5);
        let res = split_translate(chunk, done, &mut |q: &str| {
            throttle(last, MIN_GAP);
            google_clients5_post(agent, q)
        });
        if let Err(ref e) = res {
            let pause = if e.contains("429") || e.contains("403") {
                BLOCK_PAUSE
            } else {
                NET_ERR_PAUSE
            };
            self.c5_blocked_until = Some(Instant::now() + pause);
        }
        res
    }

    fn fetch_mymemory(
        &mut self,
        chunk: &[String],
        done: &mut Vec<(String, String)>,
    ) -> std::result::Result<(), String> {
        for item in chunk {
            throttle(&mut self.last_mm, MIN_GAP);
            let vi = mymemory_translate(&self.agent, item)?;
            done.push((item.clone(), vi));
        }
        Ok(())
    }

    fn fetch_llm(
        &mut self,
        chunk: &[String],
        llm: &LlmConfig,
        matched_glossary: &[(String, String)],
        done: &mut Vec<(String, String)>,
    ) -> std::result::Result<(), String> {
        let base_url = llm.url.trim();
        let model = llm.model.trim();
        if base_url.is_empty() || model.is_empty() {
            return Err("chưa cấu hình llm_url/llm_model trong cau_hinh.ini".into());
        }
        let endpoint = normalize_llm_endpoint(base_url);
        let api_key = llm.api_key.trim();
        throttle(&mut self.last_llm, Duration::from_millis(120));

        let mut sys = String::from(
            "Bạn là biên dịch viên game kiếm hiệp / dị nhân Trung Quốc 'The Hidden One (异人之下)' sang tiếng Việt.\n\
             Quy tắc:\n\
             1. Văn phong tự nhiên, đúng chất võ hiệp/đô thị dị nhân (ta/ngươi, sư phụ, tiền bối, giữ tên chiêu thức Hán-Việt mượt mà), ngắn gọn vừa khung UI game.\n\
             2. Tuyệt đối GIỮ NGUYÊN mọi mã giữ chỗ dạng ZX0X, ZX1X, ZX2X... đúng y hệt chữ hoa/thường.\n\
             3. Trả về DUY NHẤT JSON đúng cấu trúc {\"t\": [\"...\"]} với số phần tử BẰNG ĐÚNG số câu trong mảng `lines` đầu vào.",
        );
        if !matched_glossary.is_empty() {
            sys.push_str("\nThuật ngữ tham khảo:");
            for (zh, vi) in matched_glossary.iter().take(20) {
                sys.push_str(&format!("\n- {zh} -> {vi}"));
            }
        }
        let user_msg = serde_json::json!({ "lines": chunk }).to_string();

        let call = |use_json_fmt: bool| -> std::result::Result<Vec<String>, (bool, String)> {
            let mut payload = serde_json::json!({
                "model": model,
                "temperature": 0.2,
                "messages": [
                    { "role": "system", "content": sys },
                    { "role": "user", "content": user_msg }
                ]
            });
            if use_json_fmt {
                payload["response_format"] = serde_json::json!({ "type": "json_object" });
            }
            let mut req = self.agent.post(&endpoint).header("Content-Type", "application/json");
            if !api_key.is_empty() {
                req = req.header("Authorization", &format!("Bearer {api_key}"));
            }
            let mut resp = req.send(payload.to_string()).map_err(|e| {
                let s = e.to_string();
                let is_400 = s.contains("400");
                (is_400, s)
            })?;
            let body = resp.body_mut().read_to_string().map_err(|e| (false, e.to_string()))?;
            let v: serde_json::Value =
                serde_json::from_str(&body).map_err(|e| (false, e.to_string()))?;
            let content = v["choices"][0]["message"]["content"]
                .as_str()
                .ok_or_else(|| (false, "thiếu choices[0].message.content".to_string()))?;
            parse_llm_translations(content, chunk.len())
                .ok_or_else(|| (false, "JSON phản hồi LLM không khớp số dòng".to_string()))
        };

        let translations = match call(true) {
            Ok(v) => v,
            Err((true, _)) => call(false).map_err(|(_, e)| e)?,
            Err((false, e)) => return Err(e),
        };
        done.extend(chunk.iter().cloned().zip(translations));
        Ok(())
    }
}

pub fn normalize_llm_endpoint(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

/// Phân tích chuỗi trả lời của LLM (chịu được `<think>...</think>` và khung ```json ... ```).
pub fn parse_llm_translations(content: &str, expected: usize) -> Option<Vec<String>> {
    let mut s = content.trim();
    if let Some(end_think) = s.rfind("</think>") {
        s = s[end_think + "</think>".len()..].trim();
    }
    if s.starts_with("```") {
        if let Some(nl) = s.find('\n') {
            s = &s[nl + 1..];
        }
        if let Some(end_fence) = s.rfind("```") {
            s = &s[..end_fence];
        }
        s = s.trim();
    }
    let val: serde_json::Value = serde_json::from_str(s).ok()?;
    let arr = val["t"]
        .as_array()
        .or_else(|| val.as_array())
        .or_else(|| val["translations"].as_array())?;
    if arr.len() != expected {
        return None;
    }
    let mut out = Vec::with_capacity(expected);
    for item in arr {
        let t = item.as_str()?.trim();
        if t.is_empty() {
            return None;
        }
        out.push(t.to_string());
    }
    Some(out)
}

pub fn build_http_agent() -> ureq::Agent {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut tls_builder = ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::Rustls);
    if let Ok(cert_path) = std::env::var("SSL_CERT_FILE") {
        if let Ok(pem_bytes) = fs::read(&cert_path) {
            let mut certs: Vec<ureq::tls::Certificate<'static>> = webpki_root_certs::TLS_SERVER_ROOT_CERTS
                .iter()
                .map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned())
                .collect();
            let mut added = 0usize;
            for item in ureq::tls::parse_pem(&pem_bytes) {
                if let Ok(ureq::tls::PemItem::Certificate(c)) = item {
                    certs.push(c);
                    added += 1;
                }
            }
            if added > 0 {
                tls_builder = tls_builder.root_certs(ureq::tls::RootCerts::new_with_certs(&certs));
            }
        }
    }

    let cfg = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .proxy(ureq::Proxy::try_from_env())
        .tls_config(tls_builder.build())
        .build();
    ureq::Agent::new_with_config(cfg)
}

fn remaining_items(chunk: &[String], done: &[(String, String)]) -> Vec<String> {
    chunk
        .iter()
        .filter(|s| !done.iter().any(|(d, _)| d == *s))
        .cloned()
        .collect()
}

pub fn load_cache(path: &Path) -> HashMap<String, String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(a, b)| (sanitize_tsv(a), sanitize_tsv(b)))
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .collect()
}

pub fn sanitize_tsv(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ").trim().to_string()
}

fn throttle(last: &mut Option<Instant>, gap: Duration) {
    if let Some(t) = *last {
        thread::sleep(gap.saturating_sub(t.elapsed()));
    }
    *last = Some(Instant::now());
}

/// Cắt danh sách câu thành các lô, mỗi lô tối đa `max` ký tự (tính cả dấu xuống dòng).
pub fn chunks(items: &[String], max: usize) -> Vec<Vec<String>> {
    let (mut out, mut cur, mut len) = (vec![], vec![], 0);
    for s in items {
        let n = s.chars().count() + 1;
        if !cur.is_empty() && len + n > max {
            out.push(std::mem::take(&mut cur));
            len = 0;
        }
        cur.push(s.clone());
        len += n;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Dịch một lô bằng một lần gọi, mỗi câu một dòng; cặp khớp được đưa ngay vào `done`.
/// Nếu Google nuốt/tách dòng, chia đôi lô để tìm đúng từng câu.
pub fn split_translate(
    batch: &[String],
    done: &mut Vec<(String, String)>,
    call: &mut impl FnMut(&str) -> std::result::Result<String, String>,
) -> std::result::Result<(), String> {
    if batch.is_empty() {
        return Ok(());
    }
    let out = call(&batch.join("\n"))?;
    let lines: Vec<&str> = out.trim().split('\n').map(str::trim).collect();
    if lines.len() == batch.len() && lines.iter().all(|l| !l.is_empty()) {
        done.extend(batch.iter().cloned().zip(lines.iter().map(|l| l.to_string())));
        return Ok(());
    }
    if batch.len() == 1 {
        done.push((batch[0].clone(), lines.join(" ").trim().to_string()));
        return Ok(());
    }
    let (a, b) = batch.split_at(batch.len() / 2);
    split_translate(a, done, call)?;
    split_translate(b, done, call)
}

/// Tầng 1: Google Translate `gtx` qua POST form (không bị giới hạn độ dài URL).
pub fn google_gtx_post(agent: &ureq::Agent, s: &str) -> std::result::Result<String, String> {
    let mut resp = agent
        .post("https://translate.googleapis.com/translate_a/single")
        .header("User-Agent", UA)
        .query("client", "gtx")
        .query("sl", "zh-CN")
        .query("tl", "vi")
        .query("dt", "t")
        .send_form([("q", s)])
        .map_err(|e| e.to_string())?;
    let body = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let arr = v[0].as_array().ok_or_else(|| "phản hồi Google gtx lạ".to_string())?;
    Ok(arr.iter().filter_map(|p| p[0].as_str()).collect())
}

/// Tầng 2: Google Translate `clients5` qua POST form.
pub fn google_clients5_post(agent: &ureq::Agent, s: &str) -> std::result::Result<String, String> {
    let mut resp = agent
        .post("https://clients5.google.com/translate_a/t")
        .header("User-Agent", UA)
        .query("client", "dict-chrome-ex")
        .query("sl", "zh-CN")
        .query("tl", "vi")
        .send_form([("q", s)])
        .map_err(|e| e.to_string())?;
    let body = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let arr = v.as_array().ok_or_else(|| "phản hồi clients5 lạ".to_string())?;
    let mut out = String::new();
    for entry in arr {
        if let Some(t) = entry.as_str() {
            out.push_str(t);
        } else if let Some(t) = entry[0].as_str() {
            out.push_str(t);
        }
    }
    if out.trim().is_empty() {
        return Err("phản hồi clients5 rỗng".into());
    }
    Ok(out)
}

/// Tầng 3: MyMemory Translate (tự cắt câu dài >140 ký tự theo dấu ngắt câu tiếng Trung).
pub fn mymemory_translate(agent: &ureq::Agent, s: &str) -> std::result::Result<String, String> {
    if s.chars().count() <= 140 {
        return mymemory_one(agent, s);
    }
    let segments = split_cjk_sentences(s, 140);
    let mut parts = Vec::with_capacity(segments.len());
    for seg in segments {
        parts.push(mymemory_one(agent, &seg)?);
    }
    Ok(parts.join(" "))
}

fn mymemory_one(agent: &ureq::Agent, s: &str) -> std::result::Result<String, String> {
    let mut resp = agent
        .get("https://api.mymemory.translated.net/get")
        .header("User-Agent", UA)
        .query("q", s)
        .query("langpair", "zh-CN|vi")
        .call()
        .map_err(|e| e.to_string())?;
    let body = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    if v["responseStatus"].as_i64() != Some(200) {
        return Err(format!("MyMemory status {:?}", v["responseStatus"]));
    }
    if v["quotaFinished"].as_bool() == Some(true) {
        return Err("MyMemory hết hạn mức ngày".into());
    }
    v["responseData"]["translatedText"]
        .as_str()
        .map(|t| t.to_string())
        .ok_or_else(|| "thiếu translatedText từ MyMemory".to_string())
}

fn split_cjk_sentences(s: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        cur.push(c);
        if matches!(c, '。' | '！' | '？' | '\n') || cur.chars().count() >= max_chars {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}
