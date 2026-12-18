//! فحص الإصدارات: يقارن نسخة لسان المثبّتة بأحدث إصدار منشور على المستودع الرسمي.
//!
//! لا تنزيل تلقائي: الفحص يخبر المستخدم فقط، والتنزيل يبقى قراره.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// النسخة المثبّتة، مأخوذة من ملف الحزمة وقت البناء.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

const API_URL: &str = "https://api.github.com/repos/gitmofficiel-dot/lisan/releases/latest";
const RELEASES_PAGE: &str = "https://github.com/gitmofficiel-dot/lisan/releases/latest";
const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_path() -> PathBuf {
    let base = std::env::var_os("LISAN_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".lisan")))
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|h| PathBuf::from(h).join("lisan")))
        .unwrap_or_else(|| std::env::temp_dir().join("lisan"));
    base.join("update-check")
}

/// يُرجع جسم الاستجابة أو لا شيء. يستخدم curl أو wget المتاحين على النظام.
fn http_get(url: &str) -> Option<String> {
    let curl = Command::new("curl")
        .args(["-fsSL", "--max-time", "6", "-H", "Accept: application/vnd.github+json", url])
        .output();
    if let Ok(out) = curl {
        if out.status.success() && !out.stdout.is_empty() {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    let wget = Command::new("wget").args(["-qO-", "--timeout=6", url]).output();
    if let Ok(out) = wget {
        if out.status.success() && !out.stdout.is_empty() {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    None
}

fn json_field(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key);
    let start = body.find(&needle)? + needle.len();
    let rest = &body[start..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        return Some(stripped[..end].to_string());
    }
    None
}

fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let clean = v.trim().trim_start_matches('v').trim_start_matches('V');
    let core = clean.split(['-', '+']).next().unwrap_or(clean);
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// هل النسخة `latest` أحدث من `current`؟
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

struct Cache {
    checked_at: u64,
    latest: String,
    url: String,
}

fn read_cache() -> Option<Cache> {
    let text = fs::read_to_string(cache_path()).ok()?;
    let mut lines = text.lines();
    let checked_at = lines.next()?.trim().parse().ok()?;
    let latest = lines.next()?.trim().to_string();
    let url = lines.next().unwrap_or(RELEASES_PAGE).trim().to_string();
    if latest.is_empty() {
        return None;
    }
    Some(Cache { checked_at, latest, url })
}

fn write_cache(latest: &str, url: &str) {
    let path = cache_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let body = format!("{}\n{}\n{}\n", now_secs(), latest, url);
    let _ = fs::write(path, body);
}

/// يفحص الشبكة الآن ويحدّث المخزن المؤقت. يُرجع (أحدث نسخة، رابط الصفحة).
pub fn fetch_latest() -> Option<(String, String)> {
    let body = http_get(API_URL)?;
    let tag = json_field(&body, "tag_name")?;
    let url = json_field(&body, "html_url").unwrap_or_else(|| RELEASES_PAGE.to_string());
    write_cache(&tag, &url);
    Some((tag, url))
}

/// نتيجة الفحص كما تُعرض للمستخدم.
pub struct Status {
    pub current: String,
    pub latest: Option<String>,
    pub url: String,
    pub newer: bool,
}

impl Status {
    /// سطر واحد يصلح للطباعة في الطرفية أو العرض في الواجهة.
    pub fn line(&self) -> String {
        match (&self.latest, self.newer) {
            (Some(latest), true) => format!(
                "يتوفّر إصدار أحدث من لسان: {} (المثبّت {}) — التنزيل: {}",
                latest, self.current, self.url
            ),
            (Some(latest), false) => format!(
                "لسان محدّث: المثبّت {} وأحدث إصدار منشور {}.",
                self.current, latest
            ),
            (None, _) => format!(
                "تعذّر الوصول إلى خادم الإصدارات. المثبّت {} — تحقّق يدويًا: {}",
                self.current, RELEASES_PAGE
            ),
        }
    }

    pub fn to_json(&self) -> String {
        let latest = match &self.latest {
            Some(v) => format!("\"{}\"", v),
            None => "null".to_string(),
        };
        format!(
            "{{\"current\":\"{}\",\"latest\":{},\"newer\":{},\"url\":\"{}\"}}",
            self.current, latest, self.newer, self.url
        )
    }
}

/// فحص فوري (يستخدمه الأمر --check-update وواجهة الاستوديو).
pub fn check_now() -> Status {
    match fetch_latest() {
        Some((tag, url)) => Status {
            current: CURRENT.to_string(),
            newer: is_newer(&tag, CURRENT),
            latest: Some(tag),
            url,
        },
        None => Status {
            current: CURRENT.to_string(),
            latest: None,
            url: RELEASES_PAGE.to_string(),
            newer: false,
        },
    }
}

/// فحص سريع من المخزن المؤقت، مع تحديث في الخلفية عند التقادم.
/// يُرجع سطرًا للعرض فقط عندما يكون هناك إصدار أحدث.
pub fn cached_note() -> Option<String> {
    if std::env::var_os("LISAN_NO_UPDATE_CHECK").is_some() {
        return None;
    }
    let cache = read_cache();
    let stale = match &cache {
        Some(c) => now_secs().saturating_sub(c.checked_at) > CHECK_INTERVAL_SECS,
        None => true,
    };
    if stale {
        std::thread::spawn(|| {
            let _ = fetch_latest();
        });
    }
    match cache {
        Some(c) if is_newer(&c.latest, CURRENT) => Some(format!(
            "ملاحظة: يتوفّر إصدار أحدث من لسان: {} (المثبّت {}) — {}",
            c.latest, CURRENT, c.url
        )),
        _ => None,
    }
}

/// الأمر الصريح: يطبع الحالة ويعيد رمز خروج (0 محدّث، 1 يتوفّر أحدث، 2 تعذّر الفحص).
pub fn print_check() -> i32 {
    let status = check_now();
    println!("{}", status.line());
    if status.latest.is_none() {
        return 2;
    }
    if status.newer {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v1.3.0", "1.2.0"));
        assert!(is_newer("1.2.1", "1.2.0"));
        assert!(!is_newer("v1.2.0", "1.2.0"));
        assert!(!is_newer("v1.1.9", "1.2.0"));
    }

    #[test]
    fn reads_json_fields() {
        let body = r#"{"tag_name":"v1.3.0","html_url":"https://example.test/r"}"#;
        assert_eq!(json_field(body, "tag_name").as_deref(), Some("v1.3.0"));
        assert_eq!(json_field(body, "html_url").as_deref(), Some("https://example.test/r"));
    }
}
