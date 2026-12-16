//! Прямой запрос полной истории покупок Apple (`buy.itunes.apple.com/commerce/account/purchases`)
//! по календарным годам — без браузера `reportaproblem.apple.com` и без SAP/Anisette.
//! Работает на сохранённых `account` + `cookies` текущей сессии `ipatool`.
//! Секреты (DSID, `passwordToken`, cookies, email) в логи и ошибки никогда не пишутся.
use crate::history::{Found, MAX_ITEMS, clean_date, clean_name, valid_id};
use crate::privacy_import::parse_privacy_date;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CONFIGURATOR_UA: &str =
    "Configurator/2.17 (Macintosh; OS X 15.2; 24C101) AppleWebKit/0620.1.16.11.6";
const PRIVATE_AS_DOMAIN: &str = "buy.itunes.apple.com";
const PRIVATE_AS_PATH: &str = "/commerce/account/purchases";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 4;
const MAX_PAGES_PER_YEAR: u32 = 200;
const FIRST_APP_STORE_YEAR: i32 = 2008;

const EXCLUDED_KINDS: [&str; 18] = [
    "topup",
    "subscription",
    "in-app purchase",
    "ringtone",
    "book",
    "playlist",
    "song",
    "video",
    "movie",
    "movie (hd)",
    "tv episode",
    "season pass",
    "album",
    "music video",
    "audiobook",
    "tone",
    "podcast",
    "macos app",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommerceSession {
    pub dsid: String,
    pub store_front: String,
    pub pod: Option<String>,
    pub password_token: Option<String>,
}

/// Запись cookie из файла `cookies` в формате `juju/persistent-cookiejar`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct StoredCookie {
    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "Value", default)]
    pub value: String,
    #[serde(rename = "Domain", default)]
    pub domain: String,
    #[serde(rename = "Path", default)]
    pub path: String,
    #[serde(rename = "Secure", default)]
    pub secure: bool,
    #[serde(rename = "Expires", default)]
    pub expires: String,
    #[serde(rename = "HostOnly", default)]
    pub host_only: bool,
    #[serde(rename = "CanonicalHost", default)]
    pub canonical_host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommerceError {
    #[error("apple session requires web sign-in")]
    AuthRequired,
    #[error("commerce network error: {0}")]
    Network(String),
    #[error("commerce response parse error: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommerceResult {
    pub items: Vec<Found>,
    pub years_from: i32,
    pub years_to: i32,
}

#[derive(Debug, Deserialize)]
struct RawAccountJson {
    #[serde(rename = "directoryServicesIdentifier", default)]
    directory_services_id: String,
    #[serde(rename = "storeFront", default)]
    store_front: String,
    #[serde(default)]
    pod: Option<String>,
    #[serde(rename = "passwordToken", default)]
    password_token: Option<String>,
}

/// Разбирает JSON `Account` из Keychain / файла `account` `ipatool`.
pub fn parse_account_session(bytes: &[u8]) -> Option<CommerceSession> {
    let raw: RawAccountJson = serde_json::from_slice(bytes).ok()?;
    let dsid = raw.directory_services_id.trim().to_string();
    let store_front = raw.store_front.trim().to_string();
    if dsid.is_empty() || store_front.is_empty() {
        return None;
    }
    let pod = raw
        .pod
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    let password_token = raw
        .password_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some(CommerceSession {
        dsid,
        store_front,
        pod,
        password_token,
    })
}

/// Разбирает JSON-массив `cookies` в формате `juju/persistent-cookiejar`.
pub fn parse_cookie_jar(bytes: &[u8]) -> Vec<StoredCookie> {
    let text = std::str::from_utf8(bytes).unwrap_or("").trim();
    if text.is_empty() || text == "null" {
        return Vec::new();
    }
    serde_json::from_str(text).unwrap_or_default()
}

pub fn current_unix_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Гражданский год по UTC без внешних зависимостей (Howard Hinnant `civil_from_days`).
pub fn current_utc_year() -> i32 {
    utc_year_from_unix(current_unix_timestamp())
}

pub fn utc_year_from_unix(unix_secs: i64) -> i32 {
    let z = unix_secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2)) as i32
}

/// Число дней от эпохи Unix (1970-01-01 = 0) для пролептического григорианского календаря.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m_adj = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Парсит RFC3339 дату вида `2027-01-02T15:04:05[.123](Z|+HH:MM|-HH:MM)` в Unix-время.
/// Нулевые даты Go (`0001-01-01...`) возвращают `None` (session cookie без срока).
fn parse_rfc3339_unix(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let (date_part, rest) = s.split_once(['T', 't'])?;
    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || year <= 1 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let (time_hms, tz_offset) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0i64)
    } else {
        let idx = rest.rfind(['+', '-'])?;
        let sign = if rest.as_bytes()[idx] == b'-' {
            -1i64
        } else {
            1i64
        };
        let tz = &rest[idx + 1..];
        let (th, tm) = tz.split_once(':')?;
        let oh: i64 = th.parse().ok()?;
        let om: i64 = tm.parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        (&rest[..idx], sign * (oh * 3600 + om * 60))
    };

    let hms = time_hms.split('.').next()?;
    let mut tp = hms.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let min: i64 = tp.next()?.parse().ok()?;
    let sec: i64 = tp.next()?.parse().ok()?;
    if tp.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }

    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset)
}

fn cookie_domain_matches(cookie: &StoredCookie, host_lc: &str) -> bool {
    let raw_dom = if cookie.domain.trim().is_empty() {
        cookie.canonical_host.trim()
    } else {
        cookie.domain.trim()
    };
    let dom = raw_dom.trim_start_matches('.').to_ascii_lowercase();
    if dom.is_empty() || host_lc.is_empty() {
        return false;
    }
    if cookie.host_only {
        return host_lc == dom;
    }
    if host_lc == dom {
        return true;
    }
    host_lc.len() > dom.len()
        && host_lc.ends_with(&dom)
        && host_lc.as_bytes()[host_lc.len() - dom.len() - 1] == b'.'
}

fn cookie_path_matches(cookie_path: &str, req_path: &str) -> bool {
    let cpath = if cookie_path.trim().is_empty() {
        "/"
    } else {
        cookie_path.trim()
    };
    let rpath = if req_path.trim().is_empty() {
        "/"
    } else {
        req_path
    };
    if rpath == cpath {
        return true;
    }
    if let Some(rest) = rpath.strip_prefix(cpath) {
        return cpath.ends_with('/') || rest.starts_with('/');
    }
    false
}

/// Собирает заголовок `Cookie` для заданных `host` и `path` с проверкой срока годности.
pub fn cookie_header_for(
    cookies: &[StoredCookie],
    host: &str,
    path: &str,
    now_unix: i64,
) -> Option<String> {
    let host_lc = host.trim().to_ascii_lowercase();
    let mut matched: Vec<&StoredCookie> = cookies
        .iter()
        .filter(|c| !c.name.trim().is_empty())
        .filter(|c| {
            parse_rfc3339_unix(&c.expires).is_none_or(|exp| exp > now_unix)
                && cookie_domain_matches(c, &host_lc)
                && cookie_path_matches(&c.path, path)
        })
        .collect();
    if matched.is_empty() {
        return None;
    }
    // Более специфичный path и недавние записи в приоритете.
    matched.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
    let mut seen_names = HashSet::new();
    let mut pairs = Vec::with_capacity(matched.len());
    for c in matched {
        if seen_names.insert(c.name.as_str()) {
            pairs.push(format!("{}={}", c.name, c.value));
        }
    }
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

/// Обновляет cookie-jar в памяти из заголовков `Set-Cookie` (например, `itspod=N` на 302).
pub fn merge_set_cookies(jar: &mut Vec<StoredCookie>, headers: &HeaderMap, req_host: &str) {
    for val in headers.get_all(reqwest::header::SET_COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        let mut parts = raw.split(';');
        let Some(first) = parts.next() else {
            continue;
        };
        let Some((name, value)) = first.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() {
            continue;
        }
        let mut domain = String::new();
        let mut host_only = true;
        let mut path = "/".to_string();
        let mut secure = false;
        let mut max_age_zero = false;
        for attr in parts {
            let attr = attr.trim();
            if attr.eq_ignore_ascii_case("secure") {
                secure = true;
            } else if let Some((k, v)) = attr.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("domain") && !v.is_empty() {
                    domain = v.trim_start_matches('.').to_ascii_lowercase();
                    host_only = false;
                } else if k.eq_ignore_ascii_case("path") && !v.is_empty() {
                    path = v.to_string();
                } else if k.eq_ignore_ascii_case("max-age") && v.parse::<i64>().ok() == Some(0) {
                    max_age_zero = true;
                }
            }
        }
        if domain.is_empty() {
            domain = req_host.trim().to_ascii_lowercase();
        }
        jar.retain(|c| {
            !(c.name == name
                && c.domain
                    .trim_start_matches('.')
                    .eq_ignore_ascii_case(&domain)
                && c.path == path)
        });
        if !max_age_zero && !value.is_empty() {
            jar.push(StoredCookie {
                name: name.to_string(),
                value: value.to_string(),
                domain,
                path,
                secure,
                expires: String::new(),
                host_only,
                canonical_host: req_host.trim().to_ascii_lowercase(),
            });
        }
    }
}

fn month_num(token: &str) -> Option<u8> {
    match token.trim_matches('.').to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

/// Нормализует дату из JSON:API Apple (`ISO`, `MM/DD/YYYY`, `DD.MM.YYYY`, `Apr 14, 2024`, `14 Apr 2024`) в `YYYY-MM-DD`.
pub fn parse_commerce_date(raw: &str) -> Option<String> {
    if let Some(d) = parse_privacy_date(raw) {
        return Some(d);
    }
    let clean = raw.replace(',', " ");
    let tokens: Vec<&str> = clean.split_whitespace().collect();
    if tokens.len() >= 3 {
        if let (Some(mm), Ok(dd), Ok(yy)) = (
            month_num(tokens[0]),
            tokens[1].parse::<u8>(),
            tokens[2].parse::<u16>(),
        ) {
            return clean_date(&format!("{yy:04}-{mm:02}-{dd:02}"));
        }
        if let (Ok(dd), Some(mm), Ok(yy)) = (
            tokens[0].parse::<u8>(),
            month_num(tokens[1]),
            tokens[2].parse::<u16>(),
        ) {
            return clean_date(&format!("{yy:04}-{mm:02}-{dd:02}"));
        }
    }
    None
}

fn json_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn json_id_str(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    match obj.get(key)? {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn is_excluded_kind(kind: Option<&str>) -> bool {
    kind.is_some_and(|k| {
        let lower = k.trim().to_ascii_lowercase();
        EXCLUDED_KINDS.iter().any(|&ex| ex == lower)
    })
}

/// Разбирает одну страницу JSON:API `/commerce/account/purchases`.
/// Возвращает `(приложения, is_complete, число новых инвойсов)`.
pub fn parse_commerce_page(
    raw_body: &str,
    seen_orders: &mut HashSet<String>,
) -> Result<(Vec<Found>, bool, usize), String> {
    let body: Value = serde_json::from_str(raw_body).map_err(|e| format!("json: {e}"))?;
    let attrs = body
        .get("data")
        .and_then(|d| d.get("attributes"))
        .and_then(Value::as_object)
        .ok_or_else(|| "missing data.attributes".to_string())?;

    let is_complete = attrs
        .get("is-complete")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let Some(purchases) = attrs.get("purchases").and_then(Value::as_array) else {
        return Ok((Vec::new(), is_complete, 0));
    };

    let mut out = Vec::new();
    let mut new_invoices = 0usize;
    for inv in purchases {
        let Some(inv_obj) = inv.as_object() else {
            continue;
        };
        if let Some(order_id) = json_str(inv_obj, "order-id")
            && !seen_orders.insert(order_id.to_owned())
        {
            continue;
        }
        new_invoices += 1;
        let inv_date = json_str(inv_obj, "invoice-date").and_then(parse_commerce_date);
        let Some(items) = inv_obj.get("items").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let Some(item_obj) = item.as_object() else {
                continue;
            };
            if is_excluded_kind(json_str(item_obj, "kind")) {
                continue;
            }
            let Some(id_str) = json_id_str(item_obj, "item-id") else {
                continue;
            };
            let Some(id) = valid_id(&id_str) else {
                continue;
            };
            let name = json_str(item_obj, "item-name")
                .or_else(|| json_str(item_obj, "item-title"))
                .and_then(clean_name);
            let date = json_str(item_obj, "purchase-date")
                .and_then(parse_commerce_date)
                .or_else(|| inv_date.clone());
            out.push(Found { id, name, date });
        }
    }

    Ok((out, is_complete, new_invoices))
}

/// Начальный год для инкрементальной догрузки: максимальный известный год из `existing`, иначе `2008`.
pub fn incremental_since_year(existing: &[Found], current_year: i32) -> i32 {
    let max_year = existing
        .iter()
        .filter_map(|f| f.date.as_deref()?.get(..4)?.parse::<i32>().ok())
        .max();
    match max_year {
        Some(y) if y >= FIRST_APP_STORE_YEAR => y.min(current_year),
        _ => FIRST_APP_STORE_YEAR,
    }
}

fn pod_from_host(host: &str) -> Option<String> {
    let rest = host.trim().to_ascii_lowercase();
    let rest = rest.strip_prefix('p')?;
    let (digits, suffix) = rest.split_once('-')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && suffix.starts_with("buy"))
        .then(|| digits.to_string())
}

/// Проверяет, что редирект не уводит `X-Token` и `X-Dsid` за пределы `https://*.apple.com`.
fn is_allowed_commerce_redirect(url: &reqwest::Url) -> bool {
    if url.scheme() != "https" {
        return false;
    }
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    let host = raw_host.trim_end_matches('.').to_ascii_lowercase();
    host == "apple.com" || host.ends_with(".apple.com")
}

fn resolve_redirect(current: &reqwest::Url, location: &str) -> Result<reqwest::Url, CommerceError> {
    current
        .join(location.trim())
        .map_err(|e| CommerceError::Network(format!("bad redirect URL: {e}")))
}

fn build_commerce_url(
    base_url_override: Option<&str>,
    pod: Option<&str>,
    year: i32,
    page: u32,
) -> Result<reqwest::Url, CommerceError> {
    let base = match base_url_override {
        Some(u) => u.trim_end_matches('/').to_string(),
        None => {
            let prefix = match pod {
                Some(p) if !p.is_empty() => format!("p{p}-"),
                _ => String::new(),
            };
            format!("https://{prefix}{PRIVATE_AS_DOMAIN}{PRIVATE_AS_PATH}")
        }
    };
    let mut url = reqwest::Url::parse(&base)
        .map_err(|e| CommerceError::Network(format!("invalid URL: {e}")))?;
    url.query_pairs_mut()
        .append_pair("isDeepLink", "false")
        .append_pair("isJsonApiFormat", "true")
        .append_pair("page", &page.to_string())
        .append_pair("range", &format!("{year}-all"));
    Ok(url)
}

async fn send_once(
    http: &reqwest::Client,
    url: &reqwest::Url,
    session: &CommerceSession,
    jar: &[StoredCookie],
) -> Result<reqwest::Response, CommerceError> {
    let host = url.host_str().unwrap_or("");
    let path = url.path();
    let mut req = http
        .get(url.clone())
        .header(reqwest::header::USER_AGENT, CONFIGURATOR_UA)
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-us")
        .header("X-Apple-Store-Front", &session.store_front)
        .header("X-Dsid", &session.dsid);
    if let Some(tok) = &session.password_token {
        req = req.header("X-Token", tok);
    }
    if let Some(cookie) = cookie_header_for(jar, host, path, current_unix_timestamp()) {
        req = req.header(reqwest::header::COOKIE, cookie);
    }
    req.send()
        .await
        .map_err(|e| CommerceError::Network(format!("request failed: {e}")))
}

struct FetchCtx<'a> {
    http: &'a reqwest::Client,
    session: &'a CommerceSession,
    jar: &'a mut Vec<StoredCookie>,
    base_url_override: Option<&'a str>,
    pod: &'a mut Option<String>,
    retry_delay: Duration,
}

async fn fetch_page_with_redirects(
    ctx: &mut FetchCtx<'_>,
    year: i32,
    page: u32,
) -> Result<String, CommerceError> {
    let mut url = build_commerce_url(ctx.base_url_override, ctx.pod.as_deref(), year, page)?;
    let mut resp = match send_once(ctx.http, &url, ctx.session, ctx.jar).await {
        Ok(r) => r,
        Err(e) if ctx.base_url_override.is_none() && ctx.pod.is_some() => {
            *ctx.pod = None;
            url = build_commerce_url(None, None, year, page)?;
            send_once(ctx.http, &url, ctx.session, ctx.jar)
                .await
                .map_err(|_| e)?
        }
        Err(e) => return Err(e),
    };

    for _ in 0..MAX_REDIRECTS {
        let host_now = url.host_str().unwrap_or("").to_string();
        merge_set_cookies(ctx.jar, resp.headers(), &host_now);
        if let Some(h) = resp
            .headers()
            .get("pod")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            *ctx.pod = Some(h.to_string());
        }
        if resp.status().as_u16() != 302 {
            break;
        }
        let Some(loc) = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.trim().is_empty())
        else {
            break;
        };
        let next_url = resolve_redirect(&url, loc)?;
        if ctx.base_url_override.is_none() && !is_allowed_commerce_redirect(&next_url) {
            return Err(CommerceError::Network(
                "redirect outside apple.com rejected".into(),
            ));
        }
        if let Some(next_pod) = next_url.host_str().and_then(pod_from_host) {
            *ctx.pod = Some(next_pod);
        }
        url = next_url;
        resp = send_once(ctx.http, &url, ctx.session, ctx.jar).await?;
    }

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(CommerceError::AuthRequired);
    }
    if !status.is_success() {
        return Err(CommerceError::Network(format!("HTTP {}", status.as_u16())));
    }
    resp.text()
        .await
        .map_err(|e| CommerceError::Network(format!("read body: {e}")))
}

async fn fetch_page_with_retry(
    ctx: &mut FetchCtx<'_>,
    year: i32,
    page: u32,
) -> Result<String, CommerceError> {
    let mut attempt = 0u8;
    loop {
        match fetch_page_with_redirects(ctx, year, page).await {
            Ok(body) => return Ok(body),
            Err(CommerceError::Network(msg))
                if attempt < 2
                    && (msg.contains("HTTP 429")
                        || msg.contains("HTTP 500")
                        || msg.contains("HTTP 502")
                        || msg.contains("HTTP 503")
                        || msg.contains("HTTP 504")) =>
            {
                attempt += 1;
                if !ctx.retry_delay.is_zero() {
                    tokio::time::sleep(ctx.retry_delay * u32::from(attempt)).await;
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// Загружает покупки аккаунта по годам (`since_year..=current_year` от новых к старым).
pub async fn fetch_commerce_history(
    session: &CommerceSession,
    cookies: &[StoredCookie],
    since_year: i32,
    on_progress: &(dyn Fn(usize) + Send + Sync),
) -> Result<CommerceResult, CommerceError> {
    fetch_commerce_history_at(
        session,
        cookies,
        since_year,
        current_utc_year(),
        None,
        Duration::from_millis(500),
        on_progress,
    )
    .await
}

/// Параметризованный вариант для детерминированных HTTP-тестов.
pub async fn fetch_commerce_history_at(
    session: &CommerceSession,
    cookies: &[StoredCookie],
    since_year: i32,
    current_year: i32,
    base_url_override: Option<&str>,
    retry_delay: Duration,
    on_progress: &(dyn Fn(usize) + Send + Sync),
) -> Result<CommerceResult, CommerceError> {
    let years_to = current_year.max(FIRST_APP_STORE_YEAR);
    let years_from = since_year.clamp(FIRST_APP_STORE_YEAR, years_to);
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| CommerceError::Network(format!("client init: {e}")))?;

    let mut jar = cookies.to_vec();
    let mut pod = session.pod.clone();
    let mut ctx = FetchCtx {
        http: &http,
        session,
        jar: &mut jar,
        base_url_override,
        pod: &mut pod,
        retry_delay,
    };
    let mut seen_orders = HashSet::new();
    let mut by_id: HashMap<i64, usize> = HashMap::new();
    let mut items: Vec<Found> = Vec::new();

    for year in (years_from..=years_to).rev() {
        for page in 1..=MAX_PAGES_PER_YEAR {
            let body = fetch_page_with_retry(&mut ctx, year, page).await?;
            let (page_items, is_complete, added_invoices) =
                parse_commerce_page(&body, &mut seen_orders).map_err(CommerceError::Parse)?;
            for item in page_items {
                if let Some(&idx) = by_id.get(&item.id) {
                    if items[idx].name.is_none() {
                        items[idx].name = item.name;
                    }
                    if let Some(d) = item.date {
                        let keep = items[idx].date.as_ref().is_none_or(|prev| &d >= prev);
                        if keep {
                            items[idx].date = Some(d);
                        }
                    }
                } else if items.len() < MAX_ITEMS {
                    by_id.insert(item.id, items.len());
                    items.push(item);
                }
            }
            if is_complete || added_invoices == 0 {
                break;
            }
        }
        on_progress(items.len());
    }

    Ok(CommerceResult {
        items,
        years_from,
        years_to,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn parses_account_json_and_validates_required_fields() {
        let raw = br#"{
            "email": "user@example.com",
            "passwordToken": "tok-123",
            "directoryServicesIdentifier": "99887766",
            "storeFront": "143469-16,29",
            "pod": "42"
        }"#;
        assert_eq!(
            parse_account_session(raw),
            Some(CommerceSession {
                dsid: "99887766".into(),
                store_front: "143469-16,29".into(),
                pod: Some("42".into()),
                password_token: Some("tok-123".into()),
            })
        );
        assert_eq!(
            parse_account_session(br#"{"directoryServicesIdentifier":"","storeFront":"143469"}"#),
            None
        );
        assert_eq!(parse_account_session(b"not-json"), None);
    }

    #[test]
    fn cookie_matching_checks_domain_path_and_expiry() {
        let jar = parse_cookie_jar(
            br#"[
                {"Name":"mz_at0","Value":"v1","Domain":"itunes.apple.com","Path":"/","Expires":"2099-01-01T00:00:00Z","HostOnly":false},
                {"Name":"expired","Value":"old","Domain":"buy.itunes.apple.com","Path":"/","Expires":"2020-01-01T00:00:00Z","HostOnly":true},
                {"Name":"hostonly_other","Value":"x","Domain":"itunes.apple.com","Path":"/","Expires":"0001-01-01T00:00:00Z","HostOnly":true},
                {"Name":"sess","Value":"s1","Domain":"p42-buy.itunes.apple.com","Path":"/commerce","Expires":"0001-01-01T00:00:00Z","HostOnly":true},
                {"Name":"otherpath","Value":"nope","Domain":"p42-buy.itunes.apple.com","Path":"/WebObjects","Expires":"0001-01-01T00:00:00Z","HostOnly":true}
            ]"#,
        );
        let now = days_from_civil(2026, 12, 16) * 86_400;
        let hdr = cookie_header_for(
            &jar,
            "p42-buy.itunes.apple.com",
            "/commerce/account/purchases",
            now,
        )
        .unwrap();
        assert!(hdr.contains("mz_at0=v1"), "{hdr}");
        assert!(hdr.contains("sess=s1"), "{hdr}");
        assert!(!hdr.contains("expired="), "{hdr}");
        assert!(!hdr.contains("hostonly_other="), "{hdr}");
        assert!(!hdr.contains("otherpath="), "{hdr}");
    }

    #[test]
    fn parses_commerce_page_filters_non_ios_and_deduplicates_orders() {
        let body = r#"{
            "data": {
                "attributes": {
                    "is-complete": false,
                    "purchases": [
                        {
                            "order-id": "ORD1",
                            "invoice-date": "Apr 14, 2024",
                            "items": [
                                {"item-id": "417281773", "item-name": "Авито", "kind": "iOS App"},
                                {"item-id": "999111222", "item-name": "Подписка", "kind": "Subscription", "purchase-date": "2024-04-14T10:00:00Z"},
                                {"item-id": "833449999", "item-title": "Звук", "kind": "iPhone/iPad", "purchase-date": "05/01/2023"}
                            ]
                        },
                        {
                            "order-id": "ORD1",
                            "invoice-date": "2024-04-14",
                            "items": [
                                {"item-id": "417281773", "item-name": "Авито"}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let mut seen = HashSet::new();
        let (items, is_complete, added) = parse_commerce_page(body, &mut seen).unwrap();
        assert!(!is_complete);
        assert_eq!(added, 1);
        assert_eq!(
            items,
            vec![
                Found {
                    id: 417281773,
                    name: Some("Авито".into()),
                    date: Some("2024-04-14".into()),
                },
                Found {
                    id: 833449999,
                    name: Some("Звук".into()),
                    date: Some("2023-05-01".into()),
                },
            ]
        );
    }

    #[test]
    fn incremental_since_year_uses_latest_known_year_or_2008() {
        assert_eq!(incremental_since_year(&[], 2026), 2008);
        assert_eq!(
            incremental_since_year(
                &[
                    Found {
                        id: 1,
                        name: None,
                        date: Some("2021-03-01".into()),
                    },
                    Found {
                        id: 2,
                        name: None,
                        date: Some("2025-11-20".into()),
                    },
                ],
                2026
            ),
            2025
        );
    }

    #[tokio::test]
    async fn fetches_multi_year_multi_page_with_redirect_and_cookies() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
        let rec = Arc::clone(&recorded);

        let handle = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("").to_string();
                let cookie_line = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                    .unwrap_or("")
                    .to_string();
                rec.lock()
                    .unwrap()
                    .push(format!("{first_line} | {cookie_line}"));

                let (status, extra_hdr, body) = if first_line.contains("range=2026-all")
                    && first_line.contains("page=1")
                    && !first_line.contains("mzcprh=1")
                {
                    (
                        "302 Found",
                        format!(
                            "Location: http://{addr}/commerce/account/purchases?isDeepLink=false&isJsonApiFormat=true&page=1&range=2026-all&mzcprh=1\r\nSet-Cookie: itspod=42; Path=/\r\n"
                        ),
                        String::new(),
                    )
                } else if first_line.contains("range=2026-all") && first_line.contains("page=1") {
                    assert!(
                        cookie_line.contains("itspod=42"),
                        "redirect must carry Set-Cookie itspod=42: {cookie_line}"
                    );
                    (
                        "200 OK",
                        String::new(),
                        r#"{"data":{"attributes":{"is-complete":false,"purchases":[{"order-id":"O1","invoice-date":"2026-01-10","items":[{"item-id":"417281773","item-name":"Авито","kind":"iOS App"}]}]}}}"#.to_string(),
                    )
                } else if first_line.contains("range=2026-all") && first_line.contains("page=2") {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"data":{"attributes":{"is-complete":true,"purchases":[{"order-id":"O2","invoice-date":"2026-02-11","items":[{"item-id":"833449999","item-name":"Звук","kind":"iOS App"}]}]}}}"#.to_string(),
                    )
                } else {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"data":{"attributes":{"is-complete":true,"purchases":[{"order-id":"O3","invoice-date":"2025-05-05","items":[{"item-id":"492224193","item-name":"СберБанк","kind":"iOS App"}]}]}}}"#.to_string(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\n{extra_hdr}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        let session = CommerceSession {
            dsid: "123".into(),
            store_front: "143469-16,29".into(),
            pod: Some("42".into()),
            password_token: Some("tok".into()),
        };
        let jar = vec![StoredCookie {
            name: "mz_at0".into(),
            value: "abc".into(),
            domain: "127.0.0.1".into(),
            path: "/".into(),
            host_only: true,
            ..Default::default()
        }];
        let base = format!("http://{addr}/commerce/account/purchases");
        let progress = Mutex::new(Vec::new());
        let res = fetch_commerce_history_at(
            &session,
            &jar,
            2025,
            2026,
            Some(&base),
            Duration::ZERO,
            &|n| progress.lock().unwrap().push(n),
        )
        .await
        .unwrap();

        handle.join().unwrap();
        assert_eq!(res.years_from, 2025);
        assert_eq!(res.years_to, 2026);
        assert_eq!(res.items.len(), 3);
        assert_eq!(*progress.lock().unwrap(), [2, 3]);
    }

    #[tokio::test]
    async fn unauthorized_response_returns_auth_required() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        });
        let session = CommerceSession {
            dsid: "123".into(),
            store_front: "143469-16,29".into(),
            pod: None,
            password_token: None,
        };
        let base = format!("http://{addr}/commerce/account/purchases");
        let err = fetch_commerce_history_at(
            &session,
            &[],
            2026,
            2026,
            Some(&base),
            Duration::ZERO,
            &|_| {},
        )
        .await
        .unwrap_err();
        handle.join().unwrap();
        assert_eq!(err, CommerceError::AuthRequired);
    }

    #[test]
    fn redirect_allowlist_accepts_only_https_apple_com() {
        assert!(is_allowed_commerce_redirect(
            &reqwest::Url::parse("https://p42-buy.itunes.apple.com/commerce/account/purchases")
                .unwrap()
        ));
        assert!(is_allowed_commerce_redirect(
            &reqwest::Url::parse("https://apple.com/x").unwrap()
        ));
        assert!(!is_allowed_commerce_redirect(
            &reqwest::Url::parse("http://p42-buy.itunes.apple.com/commerce/account/purchases")
                .unwrap()
        ));
        assert!(!is_allowed_commerce_redirect(
            &reqwest::Url::parse("https://evil.example.com/steal").unwrap()
        ));
        assert!(!is_allowed_commerce_redirect(
            &reqwest::Url::parse("https://apple.com.evil.com/steal").unwrap()
        ));
    }
}
