//! Bộ dịch lai 3 tầng: cache `cache.tsv`, thuật ngữ 0ms, Google `gtx` POST -> Google `clients5` POST -> MyMemory.

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};

use crate::{
    config::TranslateEngine,
    glossary::{lookup_exact, needs_translation, parse_glossary, postprocess_vi, protect, restore, Glossary},
};

const BLOCK_PAUSE: Duration = Duration::from_secs(60);
const MIN_GAP: Duration = Duration::from_millis(650);
pub const BATCH_CHARS: usize = 800;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub struct Translator {
    agent: ureq::Agent,
    pub cache: HashMap<String, String>,
    pub cache_file: PathBuf,
    pub gloss_file: PathBuf,
    pub gloss: Glossary,
    gloss_mtime: Option<SystemTime>,
    gtx_blocked_until: Option<Instant>,
    c5_blocked_until: Option<Instant>,
    last_call: Option<Instant>,
    pub engine: TranslateEngine,
}

impl Translator {
    pub fn new(dir: &Path, engine: TranslateEngine) -> Self {
        let cache_file = dir.join("cache.tsv");
        let cache = load_cache(&cache_file);
        Self {
            agent: build_http_agent(),
            cache,
            cache_file,
            gloss_file: dir.join("thuat_ngu.txt"),
            gloss: Glossary::default(),
            gloss_mtime: None,
            gtx_blocked_until: None,
            c5_blocked_until: None,
            last_call: None,
            engine,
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

    /// Dịch nhiều cụm một lượt:
    /// 1) Khớp nguyên cụm `==` -> 0ms
    /// 2) Chỉ toàn thuật ngữ `=` + dấu câu -> 0ms
    /// 3) Cache `cache.tsv` -> tức thì
    /// 4) Gộp các câu mới vào ít lần gọi POST / dự phòng nhất.
    pub fn translate_all(&mut self, srcs: &[String]) -> (Vec<String>, bool) {
        enum Resolution {
            Direct(String),
            Protected(String, Vec<String>),
        }

        let mut plan = Vec::with_capacity(srcs.len());
        let mut miss = Vec::new();

        for s in srcs {
            if let Some(exact) = lookup_exact(s, &self.gloss) {
                plan.push(Resolution::Direct(exact));
                continue;
            }
            let (p, vals) = protect(s, &self.gloss.inline);
            if !needs_translation(&p) {
                plan.push(Resolution::Direct(postprocess_vi(&restore(&p, &vals))));
                continue;
            }
            let key = sanitize_tsv(&p);
            if !self.cache.contains_key(&key) {
                miss.push(key.clone());
            }
            plan.push(Resolution::Protected(key, vals));
        }

        miss.sort();
        miss.dedup();

        let mut err = String::new();
        if !miss.is_empty() {
            if let Err(e) = self.fetch(&miss) {
                err = e;
            }
        }

        let mut ok = true;
        let out = plan
            .into_iter()
            .map(|r| match r {
                Resolution::Direct(v) => v,
                Resolution::Protected(key, vals) => match self.cache.get(&key) {
                    Some(v) => postprocess_vi(&restore(v, &vals)),
                    None => {
                        ok = false;
                        format!("[lỗi dịch: {err}]")
                    }
                },
            })
            .collect();

        (out, ok)
    }

    fn fetch(&mut self, miss: &[String]) -> std::result::Result<(), String> {
        for chunk in chunks(miss, BATCH_CHARS) {
            let mut done = vec![];
            let res = match self.engine {
                TranslateEngine::Auto => self.fetch_auto(&chunk, &mut done),
                TranslateEngine::GoogleOnly => self.fetch_google_gtx(&chunk, &mut done),
                TranslateEngine::MyMemoryOnly => self.fetch_mymemory(&chunk, &mut done),
            };
            for (s, v) in done {
                self.store(&s, &v);
            }
            res?;
        }
        Ok(())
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
            return Err("tạm chặn 60s".into());
        }
        let (agent, last) = (&self.agent, &mut self.last_call);
        let res = split_translate(chunk, done, &mut |q: &str| {
            throttle(last);
            google_gtx_post(agent, q)
        });
        if let Err(ref e) = res {
            if e.contains("429") || e.contains("403") {
                self.gtx_blocked_until = Some(Instant::now() + BLOCK_PAUSE);
            }
        }
        res
    }

    fn fetch_google_clients5(
        &mut self,
        chunk: &[String],
        done: &mut Vec<(String, String)>,
    ) -> std::result::Result<(), String> {
        if self.c5_blocked_until.is_some_and(|t| Instant::now() < t) {
            return Err("tạm chặn 60s".into());
        }
        let (agent, last) = (&self.agent, &mut self.last_call);
        let res = split_translate(chunk, done, &mut |q: &str| {
            throttle(last);
            google_clients5_post(agent, q)
        });
        if let Err(ref e) = res {
            if e.contains("429") || e.contains("403") {
                self.c5_blocked_until = Some(Instant::now() + BLOCK_PAUSE);
            }
        }
        res
    }

    fn fetch_mymemory(
        &mut self,
        chunk: &[String],
        done: &mut Vec<(String, String)>,
    ) -> std::result::Result<(), String> {
        for item in chunk {
            throttle(&mut self.last_call);
            let vi = mymemory_translate(&self.agent, item)?;
            done.push((item.clone(), vi));
        }
        Ok(())
    }

    pub fn store(&mut self, s: &str, v: &str) {
        let key = sanitize_tsv(s);
        let val = sanitize_tsv(v);
        if key.is_empty() || val.is_empty() {
            return;
        }
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&self.cache_file) {
            let _ = writeln!(f, "{key}\t{val}");
        }
        self.cache.insert(key, val);
    }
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

fn throttle(last: &mut Option<Instant>) {
    if let Some(t) = *last {
        thread::sleep(MIN_GAP.saturating_sub(t.elapsed()));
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
