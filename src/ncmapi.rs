//
// ncmapi.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose};
use cookie_store::{CookieStore, serde};
use isahc::{AsyncReadResponseExt, HttpClient, Request, config::Configurable};
use ncm_api::{
    CookieBuilder, CookieJar, MusicApi, SongCopyright, SongInfo, SongQuality, SongQualityState,
    SongUrl,
};
use openssl::{
    hash::{MessageDigest, hash},
    rsa::{Padding, Rsa},
    symm::{Cipher, encrypt},
};

use crate::path::{CACHE, LYRICS};
use log::{debug, error, info};
use once_cell::sync::Lazy;
use regex::Regex;
use std::{
    collections::HashMap,
    fs, io,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static RE_TS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[(\d+):(\d+)[.:](\d{1,3})\]").unwrap());
static RE_ABNORMAL_TS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\[(\d+):(\d+):(\d+)\]").unwrap());

fn sanitize_filename_part(s: &str) -> String {
    s.replace(['/', '\0'], "／")
}

fn parse_ts_ms(min: &str, sec: &str, frac: &str) -> Option<u64> {
    let m: u64 = min.parse().ok()?;
    let s: u64 = sec.parse().ok()?;
    let raw_frac: u64 = frac.parse().ok()?;
    let ms = match frac.len() {
        1 => raw_frac * 100,
        2 => raw_frac * 10,
        _ => raw_frac,
    };
    Some((m * 60 + s) * 1000 + ms)
}

pub(crate) fn parse_lyrics_lines(lyrics: &[String], tlyrics: &[String]) -> Vec<(u64, String)> {
    let mut trans_map: HashMap<u64, Vec<String>> = HashMap::new();
    for line in tlyrics {
        let mut timestamps = Vec::new();
        for caps in RE_TS.captures_iter(line) {
            if let Some(ms) = parse_ts_ms(&caps[1], &caps[2], &caps[3]) {
                timestamps.push(ms);
            }
        }
        if timestamps.is_empty() {
            continue;
        }
        let mut text = RE_TS.replace_all(line, "").to_string();
        text.push('\n');
        for ts in timestamps {
            trans_map.entry(ts).or_default().push(text.clone());
        }
    }

    let mut entries: Vec<(u64, usize, String)> = Vec::new();
    let mut seq = 0usize;
    for line in lyrics {
        let mut timestamps = Vec::new();
        for caps in RE_TS.captures_iter(line) {
            if let Some(ms) = parse_ts_ms(&caps[1], &caps[2], &caps[3]) {
                timestamps.push(ms);
            }
        }
        if timestamps.is_empty() {
            continue;
        }
        let mut text = RE_TS.replace_all(line, "").to_string();
        text.push('\n');
        for ts in timestamps {
            entries.push((ts, seq, text.clone()));
            seq += 1;
            if let Some(ts_lines) = trans_map.get(&ts) {
                for t in ts_lines {
                    entries.push((ts, seq, t.clone()));
                    seq += 1;
                }
            }
        }
    }

    entries.sort_by_key(|(ts, order, _)| (*ts, *order));
    entries.into_iter().map(|(ts, _, text)| (ts, text)).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayRecordType {
    AllTime = 0,
    Week = 1,
}

#[derive(Debug, Clone)]
pub struct PlayRecordItem {
    pub song: SongInfo,
    pub play_count: u64,
    pub score: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentReply {
    pub user_name: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct SongComment {
    pub comment_id: u64,
    pub user_id: u64,
    pub user_name: String,
    pub avatar_url: String,
    pub content: String,
    pub time_str: String,
    pub time_ms: i64,
    pub liked_count: u64,
    pub ip_location: Option<String>,
    pub be_replied: Option<CommentReply>,
}

#[derive(Debug, Clone, Default)]
pub struct SongCommentsPage {
    pub total: u64,
    pub more: bool,
    pub hot_comments: Vec<SongComment>,
    pub comments: Vec<SongComment>,
}

#[derive(Debug, Clone)]
pub struct UserPlaylistBrief {
    pub id: u64,
    pub name: String,
    pub cover_img_url: String,
    pub track_count: u64,
    pub special_type: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistTrackOpResult {
    Added,
    AlreadyExists,
}

const COOKIE_FILE: &str = "cookies.json";
const MAX_CONS: usize = 32;

pub const BASE_URL_LIST: [&str; 12] = [
    "https://music.163.com/",
    "https://music.163.com/eapi/clientlog",
    "https://music.163.com/eapi/feedback",
    "https://music.163.com/api/clientlog",
    "https://music.163.com/api/feedback",
    "https://music.163.com/neapi/clientlog",
    "https://music.163.com/neapi/feedback",
    "https://music.163.com/weapi/clientlog",
    "https://music.163.com/weapi/feedback",
    "https://music.163.com/wapi/clientlog",
    "https://music.163.com/wapi/feedback",
    "https://music.163.com/openapi/clientlog",
];

#[derive(Clone)]
pub struct NcmClient {
    pub client: MusicApi,
    proxy: Option<String>,
}

impl NcmClient {
    pub fn new() -> Self {
        Self {
            client: MusicApi::new(MAX_CONS),
            proxy: None,
        }
    }

    pub fn from_cookie_jar(cookie_jar: CookieJar) -> Self {
        Self {
            client: MusicApi::from_cookie_jar(cookie_jar, MAX_CONS),
            proxy: None,
        }
    }

    pub fn set_proxy(&mut self, proxy: String) -> Result<()> {
        self.client.set_proxy(&proxy)?;
        self.proxy = if proxy.trim().is_empty() {
            None
        } else {
            Some(proxy)
        };
        Ok(())
    }

    pub fn get_api_rate(item: u32) -> u32 {
        match item {
            0 => 128000,
            1 => 192000,
            2 => 320000,
            3 => 999000,
            4 => 1900000,
            5 => 804505,
            6 => 2695684,
            7 => 4532511,
            _ => 320000,
        }
    }

    pub fn get_quality(item: u32) -> SongQuality {
        match item {
            0 => SongQuality::Standard,
            1 => SongQuality::Higher,
            2 => SongQuality::Extreme,
            3 => SongQuality::Lossless,
            4 => SongQuality::HiRes,
            5 => SongQuality::Surround,
            6 => SongQuality::AudioVivid,
            7 => SongQuality::Master,
            _ => SongQuality::Extreme,
        }
    }

    pub fn get_quality_index(quality: SongQuality) -> u32 {
        match quality {
            SongQuality::Standard => 0,
            SongQuality::Higher => 1,
            SongQuality::Extreme => 2,
            SongQuality::Lossless => 3,
            SongQuality::HiRes => 4,
            SongQuality::Surround => 5,
            SongQuality::AudioVivid => 6,
            SongQuality::Master => 7,
        }
    }

    /*
    pub fn set_cookie_jar_to_global(&self) {
        if let Some(cookie_jar) = self.client.cookie_jar() {
            match COOKIE_JAR.get() {
                Some(global_jar) => {
                    for base_url in BASE_URL_LIST {
                        let url = base_url.parse().unwrap();
                        cookie_jar.get_for_uri(&url).into_iter().for_each(|c| {
                            global_jar.set(c, &url).unwrap();
                        });
                    }
                }
                None => {
                    COOKIE_JAR.set(cookie_jar.to_owned()).unwrap();
                }
            }
        }
    }
    */

    pub fn cookie_file_path() -> PathBuf {
        crate::path::DATA.clone().join(COOKIE_FILE)
    }

    pub fn load_cookie_jar_from_file() -> Option<CookieJar> {
        match fs::File::open(Self::cookie_file_path()) {
            Err(err) => match err.kind() {
                io::ErrorKind::NotFound => (),
                other => error!("{:?}", other),
            },
            Ok(file) => match serde::json::load(io::BufReader::new(file)) {
                Err(err) => error!("{:?}", err),
                Ok(cookie_store) => {
                    let cookie_jar = CookieJar::default();
                    for base_url in BASE_URL_LIST {
                        let url = base_url.parse().unwrap();
                        for c in cookie_store.matches(&url) {
                            let cookie = CookieBuilder::new(c.name(), c.value())
                                .domain("music.163.com")
                                .path(c.path().unwrap_or("/"))
                                .build()
                                .unwrap();
                            cookie_jar.set(cookie, &base_url.parse().unwrap()).unwrap();
                        }
                    }
                    return Some(cookie_jar);
                }
            },
        };
        None
    }

    pub fn save_cookie_jar_to_file(&self) {
        if let Some(cookie_jar) = self.client.cookie_jar() {
            match fs::File::create(Self::cookie_file_path()) {
                Err(err) => error!("{:?}", err),
                Ok(mut file) => {
                    let mut cookie_store = CookieStore::default();
                    for base_url in BASE_URL_LIST {
                        let uri = &base_url.parse().unwrap();
                        let url = &base_url.parse().unwrap();
                        for c in cookie_jar.get_for_uri(url) {
                            let cookie = cookie_store::Cookie::parse(
                                format!(
                                    "{}={}; Path={}; Domain=music.163.com; Max-Age=31536000",
                                    c.name(),
                                    c.value(),
                                    url.path()
                                ),
                                uri,
                            )
                            .unwrap();
                            cookie_store.insert(cookie, uri).unwrap();
                        }
                    }
                    serde::json::save(&cookie_store, &mut file).unwrap();
                }
            }
        }
    }

    pub fn clean_cookie_file() {
        if let Err(err) = fs::remove_file(crate::path::DATA.clone().join(COOKIE_FILE)) {
            match err.kind() {
                io::ErrorKind::NotFound => (),
                other => error!("{:?}", other),
            }
        }
    }

    pub async fn create_qrcode(&self) -> Result<(PathBuf, String)> {
        let (qr_url, unikey) = self.client.login_qr_create().await?;
        let mut path = CACHE.clone();
        path.push("qrimage.png");
        qrcode_generator::to_png_to_file(qr_url, qrcode_generator::QrCodeEcc::Low, 140, &path)?;
        Ok((path, unikey))
    }

    pub async fn songs_url(&self, ids: &[u64], rate: u32) -> Result<Vec<SongUrl>> {
        self.client
            .songs_url_v1(ids, Self::get_quality(rate))
            .await
    }

    async fn weapi_post(
        &self,
        path: &str,
        mut payload: serde_json::Value,
        require_login: bool,
        timeout_secs: u64,
    ) -> Result<String> {
        let base_uri: isahc::http::Uri = "https://music.163.com/".parse()?;
        let (music_u, csrf) = if let Some(cookie_jar) = self.client.cookie_jar() {
            let music_u = cookie_jar
                .get_by_name(&base_uri, "MUSIC_U")
                .map(|c| c.value().to_string())
                .filter(|v| !v.is_empty());
            let csrf = cookie_jar
                .get_by_name(&base_uri, "__csrf")
                .map(|c| c.value().to_string())
                .unwrap_or_default();
            (music_u, csrf)
        } else {
            (None, String::new())
        };

        if require_login && music_u.is_none() {
            return Err(anyhow!("missing MUSIC_U cookie"));
        }

        if let Some(obj) = payload.as_object_mut() {
            obj.entry("csrf_token".to_string())
                .or_insert_with(|| serde_json::Value::String(csrf.clone()));
        }
        let form_body = weapi_encrypt(&payload.to_string())?;

        let mut builder = HttpClient::builder().timeout(Duration::from_secs(timeout_secs));
        if let Some(proxy) = &self.proxy {
            if let Ok(uri) = proxy.parse() {
                builder = builder.proxy(Some(uri));
            }
        }
        let http = builder.build()?;

        let url = format!(
            "https://music.163.com{}?csrf_token={}",
            path,
            url_encode_component(&csrf)
        );
        let mut cookie_parts = vec!["os=pc".to_string()];
        if let Some(mu) = music_u {
            cookie_parts.push(format!("MUSIC_U={}", mu));
        }
        if !csrf.is_empty() {
            cookie_parts.push(format!("__csrf={}", csrf));
        }
        let cookie_header = cookie_parts.join("; ");

        let request = Request::post(&url)
            .header("Accept", "*/*")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Host", "music.163.com")
            .header("Origin", "https://music.163.com")
            .header("Referer", "https://music.163.com/")
            .header(
                "User-Agent",
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            )
            .header("Cookie", cookie_header)
            .body(form_body)?;

        let mut resp = http.send_async(request).await?;
        Ok(resp.text().await?)
    }

    /// 向网易云 `interface.music.163.com/eapi/*` 发送 eapi 加密请求（写操作接口在 weapi 下易触发 -462 风控）。
    async fn eapi_post(
        &self,
        api_path: &str,
        mut payload: serde_json::Value,
        require_login: bool,
        timeout_secs: u64,
    ) -> Result<String> {
        let base_uri: isahc::http::Uri = "https://music.163.com/".parse()?;
        let (music_u, music_a, csrf) = if let Some(cookie_jar) = self.client.cookie_jar() {
            let get = |name: &str| {
                cookie_jar
                    .get_by_name(&base_uri, name)
                    .map(|c| c.value().to_string())
                    .filter(|v| !v.is_empty())
            };
            (get("MUSIC_U"), get("MUSIC_A"), get("__csrf").unwrap_or_default())
        } else {
            (None, None, String::new())
        };

        if require_login && music_u.is_none() {
            return Err(anyhow!("missing MUSIC_U cookie"));
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let now_str = now_ms.to_string();
        let buildver = &now_str[..now_str.len().min(10)];
        let request_id = format!("{}_{:04}", now_ms, fastrand::u16(..1000));

        let mut header = serde_json::json!({
            "osver": "16.2",
            "deviceId": "",
            "os": "iPhone OS",
            "appver": "9.0.90",
            "versioncode": "140",
            "mobilename": "",
            "buildver": buildver,
            "resolution": "1920x1080",
            "__csrf": csrf,
            "channel": "",
            "requestId": request_id,
        });
        if let Some(hobj) = header.as_object_mut() {
            if let Some(mu) = &music_u {
                hobj.insert("MUSIC_U".to_string(), serde_json::Value::String(mu.clone()));
            }
            if let Some(ma) = &music_a {
                hobj.insert("MUSIC_A".to_string(), serde_json::Value::String(ma.clone()));
            }
        }
        if let Some(obj) = payload.as_object_mut() {
            obj.entry("csrf_token".to_string())
                .or_insert_with(|| serde_json::Value::String(csrf.clone()));
            obj.insert("header".to_string(), header);
        }

        let form_body = eapi_encrypt(api_path, &payload.to_string())?;

        let mut builder = HttpClient::builder().timeout(Duration::from_secs(timeout_secs));
        if let Some(proxy) = &self.proxy {
            if let Ok(uri) = proxy.parse() {
                builder = builder.proxy(Some(uri));
            }
        }
        let http = builder.build()?;

        let eapi_path = api_path.replacen("/api", "/eapi", 1);
        let url = format!("https://interface.music.163.com{}", eapi_path);

        let mut cookie_parts = vec![
            "os=iphone".to_string(),
            "appver=9.0.90".to_string(),
            "osver=16.2".to_string(),
        ];
        if let Some(mu) = music_u {
            cookie_parts.push(format!("MUSIC_U={}", mu));
        }
        if let Some(ma) = music_a {
            cookie_parts.push(format!("MUSIC_A={}", ma));
        }
        let cookie_header = cookie_parts.join("; ");

        let request = Request::post(&url)
            .header("Accept", "*/*")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Host", "interface.music.163.com")
            .header("Referer", "https://music.163.com")
            .header(
                "User-Agent",
                "Mozilla/5.0 (iPhone; CPU iPhone OS 10_0 like Mac OS X) AppleWebKit/602.1.38 (KHTML, like Gecko) Version/10.0 Mobile/14A300 Safari/602.1",
            )
            .header("Cookie", cookie_header)
            .body(form_body)?;

        let mut resp = http.send_async(request).await?;
        Ok(resp.text().await?)
    }

    /// 向网易云 `clientlog.music.163.com/eapi/*` 发送 eapi 加密的播放日志请求。
    /// 网易云对网页 `music.163.com/weapi/feedback/weblog` 容易返回 200 但静默丢弃，
    /// 使用 `clientlog` 域名 + `eapi` + `os=osx` 桌面端身份标识才能稳定写入「最近播放」与「听歌排行」。
    async fn clientlog_eapi_post(
        &self,
        api_path: &str,
        mut payload: serde_json::Value,
        timeout_secs: u64,
    ) -> Result<String> {
        let base_uri: isahc::http::Uri = "https://music.163.com/".parse()?;
        let (music_u, music_a, csrf) = if let Some(cookie_jar) = self.client.cookie_jar() {
            let get = |name: &str| {
                cookie_jar
                    .get_by_name(&base_uri, name)
                    .map(|c| c.value().to_string())
                    .filter(|v| !v.is_empty())
            };
            (get("MUSIC_U"), get("MUSIC_A"), get("__csrf").unwrap_or_default())
        } else {
            (None, None, String::new())
        };

        if music_u.is_none() {
            return Err(anyhow!("missing MUSIC_U cookie"));
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let now_str = now_ms.to_string();
        let buildver = &now_str[..now_str.len().min(10)];
        let request_id = format!("{}_{:04}", now_ms, fastrand::u16(..1000));

        let mut header = serde_json::json!({
            "osver": "15.5",
            "deviceId": "",
            "os": "osx",
            "appver": "3.1.10.5100",
            "versioncode": "5100",
            "mobilename": "",
            "buildver": buildver,
            "resolution": "1920x1080",
            "__csrf": csrf,
            "channel": "netease",
            "requestId": request_id,
        });
        if let Some(hobj) = header.as_object_mut() {
            if let Some(mu) = &music_u {
                hobj.insert("MUSIC_U".to_string(), serde_json::Value::String(mu.clone()));
            }
            if let Some(ma) = &music_a {
                hobj.insert("MUSIC_A".to_string(), serde_json::Value::String(ma.clone()));
            }
        }
        if let Some(obj) = payload.as_object_mut() {
            obj.entry("csrf_token".to_string())
                .or_insert_with(|| serde_json::Value::String(csrf.clone()));
            obj.insert("header".to_string(), header);
        }

        let form_body = eapi_encrypt(api_path, &payload.to_string())?;

        let mut builder = HttpClient::builder().timeout(Duration::from_secs(timeout_secs));
        if let Some(proxy) = &self.proxy {
            if let Ok(uri) = proxy.parse() {
                builder = builder.proxy(Some(uri));
            }
        }
        let http = builder.build()?;

        let eapi_path = api_path.replacen("/api", "/eapi", 1);
        let url = format!("https://clientlog.music.163.com{}", eapi_path);

        let mut cookie_parts = vec![
            "os=osx".to_string(),
            "appver=3.1.10.5100".to_string(),
            "osver=15.5".to_string(),
            "channel=netease".to_string(),
        ];
        if let Some(mu) = music_u {
            cookie_parts.push(format!("MUSIC_U={}", mu));
        }
        if let Some(ma) = music_a {
            cookie_parts.push(format!("MUSIC_A={}", ma));
        }
        if !csrf.is_empty() {
            cookie_parts.push(format!("__csrf={}", csrf));
        }
        let cookie_header = cookie_parts.join("; ");

        let request = Request::post(&url)
            .header("Accept", "*/*")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Host", "clientlog.music.163.com")
            .header("Referer", "https://music.163.com")
            .header(
                "User-Agent",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)",
            )
            .header("Cookie", cookie_header)
            .body(form_body)?;

        let mut resp = http.send_async(request).await?;
        Ok(resp.text().await?)
    }

    /// 向网易云 `clientlog.music.163.com/eapi/feedback/weblog` 上报开播事件（`startplay`），
    /// 用于及时写入「最近播放」列表。
    pub async fn scrobble_start(&self, song_id: u64, source_id: u64) -> Result<()> {
        if song_id == 0 {
            return Ok(());
        }
        let Some(cookie_jar) = self.client.cookie_jar() else {
            return Ok(());
        };
        let base_uri: isahc::http::Uri = "https://music.163.com/".parse()?;
        if cookie_jar
            .get_by_name(&base_uri, "MUSIC_U")
            .map(|c| c.value().to_string())
            .filter(|v| !v.is_empty())
            .is_none()
        {
            return Ok(());
        }
        let csrf = cookie_jar
            .get_by_name(&base_uri, "__csrf")
            .map(|c| c.value().to_string())
            .unwrap_or_default();

        let payload_str = build_scrobble_start_payload(song_id, source_id, &csrf);
        let payload: serde_json::Value = serde_json::from_str(&payload_str)?;
        let text = self
            .clientlog_eapi_post("/api/feedback/weblog", payload, 10)
            .await?;
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| anyhow!("scrobble_start invalid json ({e}): {text}"))?;
        let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if code == 200 {
            info!(
                "开播记录上报成功 (startplay): song_id={}, source_id={}",
                song_id, source_id
            );
            Ok(())
        } else {
            Err(anyhow!("scrobble_start failed (code={}): {}", code, text))
        }
    }

    /// 向网易云 `clientlog.music.163.com/eapi/feedback/weblog` 上报完播/切歌听歌打卡记录，
    /// 同步最近播放、听歌排行与年度报告。
    pub async fn scrobble(&self, song_id: u64, source_id: u64, played_secs: u64) -> Result<()> {
        self.scrobble_with_timeout(song_id, source_id, played_secs, 10)
            .await
    }

    pub async fn scrobble_with_timeout(
        &self,
        song_id: u64,
        source_id: u64,
        played_secs: u64,
        timeout_secs: u64,
    ) -> Result<()> {
        if song_id == 0 || played_secs == 0 {
            return Ok(());
        }
        let Some(cookie_jar) = self.client.cookie_jar() else {
            return Ok(());
        };
        let base_uri: isahc::http::Uri = "https://music.163.com/".parse()?;
        if cookie_jar
            .get_by_name(&base_uri, "MUSIC_U")
            .map(|c| c.value().to_string())
            .filter(|v| !v.is_empty())
            .is_none()
        {
            return Ok(());
        }
        let csrf = cookie_jar
            .get_by_name(&base_uri, "__csrf")
            .map(|c| c.value().to_string())
            .unwrap_or_default();

        let payload_str = build_scrobble_payload(song_id, source_id, played_secs, &csrf);
        let payload: serde_json::Value = serde_json::from_str(&payload_str)?;
        let text = self
            .clientlog_eapi_post("/api/feedback/weblog", payload, timeout_secs)
            .await?;
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| anyhow!("scrobble invalid json ({e}): {text}"))?;
        let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if code == 200 {
            info!(
                "听歌记录上报成功 (playend): song_id={}, source_id={}, played={}s",
                song_id, source_id, played_secs
            );
            Ok(())
        } else {
            Err(anyhow!("scrobble failed (code={}): {}", code, text))
        }
    }

    /// 获取用户听歌排行（type=1 最近一周，type=0 所有时间）
    pub async fn user_play_record(
        &self,
        uid: u64,
        record_type: PlayRecordType,
    ) -> Result<Vec<PlayRecordItem>> {
        if uid == 0 {
            return Err(anyhow!("user not logged in"));
        }
        let text = self
            .weapi_post(
                "/weapi/v1/play/record",
                serde_json::json!({
                    "uid": uid,
                    "type": record_type as i32,
                }),
                true,
                15,
            )
            .await?;
        parse_play_record_response(&text, record_type)
    }

    /// 获取歌曲评论（含精彩热评与最新评论，支持分页）。
    pub async fn song_comments(
        &self,
        song_id: u64,
        offset: u32,
        limit: u32,
    ) -> Result<SongCommentsPage> {
        if song_id == 0 {
            return Ok(SongCommentsPage::default());
        }
        let rid = format!("R_SO_4_{}", song_id);
        let path = format!("/weapi/v1/resource/comments/{}", rid);
        let text = self
            .weapi_post(
                &path,
                serde_json::json!({
                    "rid": rid,
                    "offset": offset,
                    "limit": limit,
                    "total": offset == 0,
                    "beforeTime": 0,
                }),
                false,
                15,
            )
            .await?;
        parse_song_comments_response(&text)
    }

    /// 获取用户自己创建的歌单列表（过滤掉他人歌单，用于「添加到歌单」弹窗）。
    pub async fn user_created_playlists(&self, uid: u64) -> Result<Vec<UserPlaylistBrief>> {
        if uid == 0 {
            return Err(anyhow!("user not logged in"));
        }
        let text = self
            .weapi_post(
                "/weapi/user/playlist",
                serde_json::json!({
                    "uid": uid,
                    "offset": 0,
                    "limit": 200,
                    "includeVideo": true,
                }),
                true,
                15,
            )
            .await?;
        parse_user_created_playlists(&text, uid)
    }

    /// 将指定歌曲添加到用户自建歌单中（使用 eapi 接口避免 weapi -462 风控拦截）。
    pub async fn playlist_add_tracks(
        &self,
        playlist_id: u64,
        song_ids: &[u64],
    ) -> Result<PlaylistTrackOpResult> {
        self.playlist_manipulate_tracks("add", playlist_id, song_ids)
            .await
    }

    /// 从用户自建歌单中移除指定歌曲（使用 eapi 接口）。
    pub async fn playlist_remove_tracks(
        &self,
        playlist_id: u64,
        song_ids: &[u64],
    ) -> Result<PlaylistTrackOpResult> {
        self.playlist_manipulate_tracks("del", playlist_id, song_ids)
            .await
    }

    async fn playlist_manipulate_tracks(
        &self,
        op: &str,
        playlist_id: u64,
        song_ids: &[u64],
    ) -> Result<PlaylistTrackOpResult> {
        if playlist_id == 0 || song_ids.is_empty() {
            return Err(anyhow!("invalid playlist or song ids"));
        }
        let pid_str = playlist_id.to_string();
        let ids_str: Vec<String> = song_ids.iter().map(|id| id.to_string()).collect();
        let track_ids_str = serde_json::to_string(&ids_str)?;
        let text = self
            .eapi_post(
                "/api/playlist/manipulate/tracks",
                serde_json::json!({
                    "op": op,
                    "pid": pid_str,
                    "trackIds": track_ids_str,
                    "imme": "true",
                }),
                true,
                15,
            )
            .await?;
        match parse_playlist_tracks_response(&text) {
            Ok(res) => Ok(res),
            Err(first_err) if is_playlist_tracks_512(&text) => {
                // 网易云单曲操作偶发 512，按社区通行策略双份提交重试一次
                let mut dup_ids = ids_str.clone();
                dup_ids.extend(ids_str);
                let retry_str = serde_json::to_string(&dup_ids)?;
                let retry_text = self
                    .eapi_post(
                        "/api/playlist/manipulate/tracks",
                        serde_json::json!({
                            "op": op,
                            "pid": pid_str,
                            "trackIds": retry_str,
                            "imme": "true",
                        }),
                        true,
                        15,
                    )
                    .await?;
                parse_playlist_tracks_response(&retry_text).map_err(|_| first_err)
            }
            Err(err) => Err(err),
        }
    }

    /// 新建自建歌单（支持普通歌单与隐私歌单）。
    pub async fn playlist_create(
        &self,
        name: &str,
        is_private: bool,
    ) -> Result<UserPlaylistBrief> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("playlist name cannot be empty"));
        }
        let privacy = if is_private { "10" } else { "0" };
        let text = self
            .eapi_post(
                "/api/playlist/create",
                serde_json::json!({
                    "name": trimmed,
                    "privacy": privacy,
                    "type": "NORMAL",
                }),
                true,
                15,
            )
            .await?;
        parse_playlist_create_response(&text, trimmed)
    }

    /// 重命名自建歌单。
    pub async fn playlist_rename(&self, playlist_id: u64, new_name: &str) -> Result<()> {
        let trimmed = new_name.trim();
        if playlist_id == 0 || trimmed.is_empty() {
            return Err(anyhow!("invalid playlist id or name"));
        }
        let text = self
            .eapi_post(
                "/api/playlist/update/name",
                serde_json::json!({
                    "id": playlist_id.to_string(),
                    "name": trimmed,
                }),
                true,
                15,
            )
            .await?;
        parse_eapi_simple_ok(&text, "playlist rename")
    }

    /// 删除自建歌单。
    pub async fn playlist_delete(&self, playlist_id: u64) -> Result<()> {
        if playlist_id == 0 {
            return Err(anyhow!("invalid playlist id"));
        }
        let text = self
            .eapi_post(
                "/api/playlist/remove",
                serde_json::json!({
                    "ids": format!("[{}]", playlist_id),
                }),
                true,
                15,
            )
            .await?;
        parse_eapi_simple_ok(&text, "playlist delete")
    }

    /// 批量补齐缺失或占位封面图（歌手全部单曲、云盘音乐、搜索接口常不返回真实 `al.picUrl`）。
    pub async fn enrich_song_covers(&self, songs: &mut [SongInfo]) {
        let mut missing_ids: Vec<u64> = Vec::new();
        for s in songs.iter() {
            if s.id != 0 && needs_cover_enrichment(&s.pic_url) {
                missing_ids.push(s.id);
            }
        }
        if missing_ids.is_empty() {
            return;
        }
        missing_ids.sort_unstable();
        missing_ids.dedup();

        let mut detail_map: std::collections::HashMap<u64, SongInfo> =
            std::collections::HashMap::with_capacity(missing_ids.len());
        for chunk in missing_ids.chunks(200) {
            match self.client.songs_detail(chunk).await {
                Ok(details) => {
                    for d in details {
                        if !d.pic_url.is_empty() {
                            detail_map.insert(d.id, d);
                        }
                    }
                }
                Err(err) => {
                    log::warn!("批量补齐歌曲封面详情失败: {err:?}");
                }
            }
        }

        if detail_map.is_empty() {
            return;
        }
        for s in songs.iter_mut() {
            if let Some(d) = detail_map.get(&s.id) {
                if needs_cover_enrichment(&s.pic_url) && !d.pic_url.is_empty() {
                    s.pic_url = d.pic_url.clone();
                }
                if s.album_id == 0 && d.album_id != 0 {
                    s.album_id = d.album_id;
                }
                if (s.album.is_empty() || s.album == "unknown") && !d.album.is_empty() {
                    s.album = d.album.clone();
                }
            }
        }
    }

    pub async fn get_lyrics(&self, si: SongInfo) -> Result<Vec<(u64, String)>> {
        // 歌词文件位置：对歌名、歌手、专辑名均做路径分隔符转义，避免合作曲目带 `/` 导致写入失败
        let safe_name = format!(
            "{}-{}-{}.lrc",
            sanitize_filename_part(&si.name),
            sanitize_filename_part(&si.singer),
            sanitize_filename_part(&si.album)
        );
        let lyric_path = LYRICS.join(&safe_name);
        // 兼容旧版未转义歌手/专辑名的缓存文件
        let legacy_path = LYRICS.join(format!(
            "{}-{}-{}.lrc",
            si.name.replace('/', "／"),
            si.singer,
            si.album
        ));
        // 翻译歌词文件位置
        let tlyric_path = LYRICS.join(format!("{}.tlrc", si.id));

        let existing_path = if lyric_path.exists() {
            Some(&lyric_path)
        } else if legacy_path.exists() {
            Some(&legacy_path)
        } else {
            None
        };

        if let Some(path) = existing_path {
            let lyric = fs::read_to_string(path)?;
            let lyrics: Vec<String> = lyric.lines().map(|s| s.to_string()).collect();
            let tlyrics = if tlyric_path.exists() {
                fs::read_to_string(&tlyric_path)?
                    .lines()
                    .map(|s| s.to_string())
                    .collect()
            } else {
                Vec::new()
            };
            Ok(parse_lyrics_lines(&lyrics, &tlyrics))
        } else if let Ok(lyr) = self.client.song_lyric(si.id).await {
            debug!("歌词: {:?}", lyr);
            let lt = parse_lyrics_lines(&lyr.lyric, &lyr.tlyric);
            // 保存歌词文件
            let lyric = lyr
                .lyric
                .into_iter()
                .map(|x| RE_ABNORMAL_TS.replace_all(&x, "[$1:$2.$3]").to_string())
                .collect::<Vec<String>>()
                .join("\n");
            if let Err(err) = fs::write(&lyric_path, lyric) {
                error!("写入歌词文件失败 {:?}: {:?}", lyric_path, err);
            }
            if !lyr.tlyric.is_empty() {
                let tlyric = lyr
                    .tlyric
                    .into_iter()
                    .map(|x| RE_ABNORMAL_TS.replace_all(&x, "[$1:$2.$3]").to_string())
                    .collect::<Vec<String>>()
                    .join("\n");
                if let Err(err) = fs::write(&tlyric_path, tlyric) {
                    error!("写入翻译歌词文件失败 {:?}: {:?}", tlyric_path, err);
                }
            }
            Ok(lt)
        } else {
            anyhow::bail!("No lyrics found!")
        }
    }
}

impl Default for NcmClient {
    fn default() -> Self {
        Self::new()
    }
}

const WEAPI_IV: &[u8] = b"0102030405060708";
const WEAPI_PRESET_KEY: &[u8] = b"0CoJUm6Qyw8W8jud";
const WEAPI_BASE62: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const WEAPI_RSA_PUBKEY: &[u8] = b"-----BEGIN PUBLIC KEY-----\nMIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDgtQn2JZ34ZC28NWYpAUd98iZ37BUrX/aKzmFbt7clFSs6sXqHauqKWqdtLkF2KexO40H1YTX8z2lSgBBOAxLsvaklV8k4cBFK9snQXE9/DDaFt6Rr7iVZMldczhC0JNgTz+SHXT6CBHuX3e9SdB1Ua44oncaTWz7OBGLbCiK45wIDAQAB\n-----END PUBLIC KEY-----";
const EAPI_KEY: &[u8] = b"e82ckenh8dichen8";

pub(crate) fn eapi_encrypt(api_path: &str, payload_text: &str) -> Result<String> {
    let message = format!("nobody{}use{}md5forencrypt", api_path, payload_text);
    let digest = hex::encode(hash(MessageDigest::md5(), message.as_bytes())?);
    let raw = format!(
        "{}-36cd479b6b5-{}-36cd479b6b5-{}",
        api_path, payload_text, digest
    );
    let encrypted = encrypt(Cipher::aes_128_ecb(), EAPI_KEY, None, raw.as_bytes())?;
    Ok(format!("params={}", hex::encode_upper(&encrypted)))
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

pub(crate) fn build_scrobble_start_payload(
    song_id: u64,
    source_id: u64,
    csrf: &str,
) -> String {
    let content = if source_id > 0 {
        format!("id={}", source_id)
    } else {
        String::new()
    };
    let logs = serde_json::json!([{
        "action": "startplay",
        "json": {
            "id": song_id,
            "type": "song",
            "mainsite": "1",
            "mainsiteWeb": "1",
            "content": content,
        }
    }]);
    serde_json::json!({
        "logs": logs.to_string(),
        "csrf_token": csrf,
    })
    .to_string()
}

pub(crate) fn build_scrobble_payload(
    song_id: u64,
    source_id: u64,
    played_secs: u64,
    csrf: &str,
) -> String {
    let (source, source_id_str, content) = if source_id > 0 {
        (
            "album",
            source_id.to_string(),
            format!("id={}", source_id),
        )
    } else {
        ("list", String::new(), String::new())
    };
    let logs = serde_json::json!([{
        "action": "play",
        "json": {
            "download": 0,
            "end": "playend",
            "id": song_id,
            "sourceId": source_id_str,
            "time": played_secs,
            "type": "song",
            "wifi": 0,
            "source": source,
            "mainsite": "1",
            "mainsiteWeb": "1",
            "content": content,
        }
    }]);
    serde_json::json!({
        "logs": logs.to_string(),
        "csrf_token": csrf,
    })
    .to_string()
}

pub(crate) fn weapi_encrypt(text: &str) -> Result<String> {
    let key: Vec<u8> = (0..16)
        .map(|_| WEAPI_BASE62[fastrand::usize(..WEAPI_BASE62.len())])
        .collect();

    let first = encrypt(
        Cipher::aes_128_cbc(),
        WEAPI_PRESET_KEY,
        Some(WEAPI_IV),
        text.as_bytes(),
    )?;
    let first_b64 = general_purpose::STANDARD.encode(&first);

    let second = encrypt(
        Cipher::aes_128_cbc(),
        &key,
        Some(WEAPI_IV),
        first_b64.as_bytes(),
    )?;
    let params = general_purpose::STANDARD.encode(&second);

    let rev_key: Vec<u8> = key.iter().rev().copied().collect();
    let rsa = Rsa::public_key_from_pem(WEAPI_RSA_PUBKEY)?;
    let mut padded = vec![0u8; 128 - rev_key.len()];
    padded.extend_from_slice(&rev_key);
    let mut enc_buf = vec![0u8; rsa.size() as usize];
    rsa.public_encrypt(&padded, &mut enc_buf, Padding::NONE)?;
    let enc_sec_key = hex::encode(&enc_buf);

    Ok(format!(
        "params={}&encSecKey={}",
        url_encode_component(&params),
        url_encode_component(&enc_sec_key)
    ))
}

pub(crate) fn parse_play_record_response(
    text: &str,
    record_type: PlayRecordType,
) -> Result<Vec<PlayRecordItem>> {
    let val: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("play record invalid json ({e})"))?;
    let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code != 200 {
        let msg = val
            .get("msg")
            .or_else(|| val.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("request failed");
        return Err(anyhow!("play record failed (code={}): {}", code, msg));
    }

    let key = match record_type {
        PlayRecordType::Week => "weekData",
        PlayRecordType::AllTime => "allData",
    };
    let Some(arr) = val.get(key).and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };

    let mut items = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(song_v) = entry.get("song") else {
            continue;
        };
        let id = song_v.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        if id == 0 {
            continue;
        }
        let name = song_v
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let singer = song_v
            .get("ar")
            .and_then(|v| v.as_array())
            .map(|ar| {
                let names: Vec<&str> = ar
                    .iter()
                    .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                    .collect();
                if names.is_empty() {
                    "unknown".to_string()
                } else {
                    names.join(" / ")
                }
            })
            .unwrap_or_else(|| "unknown".to_string());
        let album_v = song_v.get("al");
        let album = album_v
            .and_then(|a| a.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let album_id = album_v
            .and_then(|a| a.get("id"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let pic_url = album_v
            .and_then(|a| a.get("picUrl"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let duration = song_v.get("dt").and_then(|v| v.as_u64()).unwrap_or(0);

        let copyright = if let Some(priv_v) = song_v.get("privilege") {
            SongCopyright::from_privilege(priv_v).unwrap_or(SongCopyright::Free)
        } else {
            match song_v.get("fee").and_then(|v| v.as_i64()).unwrap_or(0) {
                0 => SongCopyright::Free,
                1 => SongCopyright::VipOnly,
                4 => SongCopyright::Payment,
                8 => SongCopyright::VipOnlyHighRate,
                _ => SongCopyright::Unknown,
            }
        };

        let mut available = vec![SongQuality::Standard];
        if let Some(level) = song_v
            .get("privilege")
            .and_then(|p| p.get("playMaxBrLevel").or_else(|| p.get("maxBrLevel")))
            .and_then(|v| v.as_str())
        {
            match level {
                "jymaster" => available.push(SongQuality::Master),
                "sky" => available.push(SongQuality::AudioVivid),
                "jyeffect" => available.push(SongQuality::Surround),
                "hires" => available.push(SongQuality::HiRes),
                "lossless" => available.push(SongQuality::Lossless),
                _ => {}
            }
        } else if song_v.get("sq").is_some_and(|v| !v.is_null()) {
            available.push(SongQuality::Lossless);
        }

        let song = SongInfo {
            id,
            name,
            singer,
            album,
            album_id,
            pic_url,
            duration,
            song_url: String::new(),
            quality: SongQualityState {
                available,
                selected: None,
                actual: None,
            },
            copyright,
        };

        let play_count = entry.get("playCount").and_then(|v| v.as_u64()).unwrap_or(0);
        let score = entry.get("score").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        items.push(PlayRecordItem {
            song,
            play_count,
            score,
        });
    }
    Ok(items)
}

pub(crate) fn needs_cover_enrichment(pic_url: &str) -> bool {
    let trimmed = pic_url.trim();
    trimmed.is_empty() || trimmed.contains("5639395138885805")
}

fn parse_single_comment(entry: &serde_json::Value) -> Option<SongComment> {
    let comment_id = entry.get("commentId").and_then(|v| v.as_u64())?;
    let content = entry
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if content.is_empty() {
        return None;
    }
    let user = entry.get("user");
    let user_id = user
        .and_then(|u| u.get("userId"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let user_name = user
        .and_then(|u| u.get("nickname"))
        .and_then(|v| v.as_str())
        .unwrap_or("网易云用户")
        .to_string();
    let avatar_url = user
        .and_then(|u| u.get("avatarUrl"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let time_ms = entry.get("time").and_then(|v| v.as_i64()).unwrap_or(0);
    let time_str = entry
        .get("timeStr")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            if time_ms > 0 {
                use chrono::TimeZone;
                chrono::Local
                    .timestamp_millis_opt(time_ms)
                    .single()
                    .map(|dt| dt.format("%Y-%m-%d").to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            }
        });
    let liked_count = entry
        .get("likedCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let ip_location = entry
        .get("ipLocation")
        .and_then(|ip| ip.get("location"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let be_replied = entry
        .get("beReplied")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|r| {
            let reply_content = r.get("content").and_then(|v| v.as_str())?.trim();
            if reply_content.is_empty() {
                return None;
            }
            let reply_user = r
                .get("user")
                .and_then(|u| u.get("nickname"))
                .and_then(|v| v.as_str())
                .unwrap_or("用户");
            Some(CommentReply {
                user_name: reply_user.to_string(),
                content: reply_content.to_string(),
            })
        });

    Some(SongComment {
        comment_id,
        user_id,
        user_name,
        avatar_url,
        content,
        time_str,
        time_ms,
        liked_count,
        ip_location,
        be_replied,
    })
}

pub(crate) fn parse_song_comments_response(text: &str) -> Result<SongCommentsPage> {
    let val: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("song comments invalid json ({e})"))?;
    let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code != 200 {
        let msg = val
            .get("msg")
            .or_else(|| val.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("request failed");
        return Err(anyhow!("song comments failed (code={}): {}", code, msg));
    }
    let total = val.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
    let more = val.get("more").and_then(|v| v.as_bool()).unwrap_or(false);
    let hot_comments = val
        .get("hotComments")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(parse_single_comment).collect())
        .unwrap_or_default();
    let comments = val
        .get("comments")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(parse_single_comment).collect())
        .unwrap_or_default();
    Ok(SongCommentsPage {
        total,
        more,
        hot_comments,
        comments,
    })
}

pub(crate) fn parse_user_created_playlists(
    text: &str,
    uid: u64,
) -> Result<Vec<UserPlaylistBrief>> {
    let val: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("user playlist invalid json ({e})"))?;
    let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code != 200 {
        let msg = val
            .get("msg")
            .or_else(|| val.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("request failed");
        return Err(anyhow!("user playlist failed (code={}): {}", code, msg));
    }
    let Some(arr) = val.get("playlist").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in arr {
        let creator_id = entry
            .get("creator")
            .and_then(|c| c.get("userId"))
            .and_then(|v| v.as_u64())
            .or_else(|| entry.get("userId").and_then(|v| v.as_u64()))
            .unwrap_or(0);
        if creator_id != uid {
            continue;
        }
        let id = entry.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        if id == 0 {
            continue;
        }
        let name = entry
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let cover_img_url = entry
            .get("coverImgUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let track_count = entry
            .get("trackCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let special_type = entry
            .get("specialType")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        out.push(UserPlaylistBrief {
            id,
            name,
            cover_img_url,
            track_count,
            special_type,
        });
    }
    Ok(out)
}

pub(crate) fn is_playlist_tracks_512(text: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    let status = val
        .get("body")
        .and_then(|b| b.get("code"))
        .and_then(|v| v.as_i64())
        .or_else(|| val.get("code").and_then(|v| v.as_i64()))
        .unwrap_or(-1);
    status == 512
}

pub(crate) fn parse_playlist_create_response(
    text: &str,
    fallback_name: &str,
) -> Result<UserPlaylistBrief> {
    let val: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("playlist create invalid json ({e})"))?;
    let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code != 200 {
        let msg = val
            .get("message")
            .or_else(|| val.get("msg"))
            .and_then(|v| v.as_str())
            .unwrap_or("request failed");
        return Err(anyhow!("playlist create failed (code={}): {}", code, msg));
    }
    let pl = val.get("playlist");
    let id = val
        .get("id")
        .and_then(|v| v.as_u64())
        .or_else(|| pl.and_then(|p| p.get("id")).and_then(|v| v.as_u64()))
        .unwrap_or(0);
    if id == 0 {
        return Err(anyhow!("playlist create missing id"));
    }
    let name = pl
        .and_then(|p| p.get("name"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_string();
    let cover_img_url = pl
        .and_then(|p| p.get("coverImgUrl"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let track_count = pl
        .and_then(|p| p.get("trackCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let special_type = pl
        .and_then(|p| p.get("specialType"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Ok(UserPlaylistBrief {
        id,
        name,
        cover_img_url,
        track_count,
        special_type,
    })
}

pub(crate) fn parse_eapi_simple_ok(text: &str, label: &str) -> Result<()> {
    let val: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("{label} invalid json ({e})"))?;
    let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code == 200 {
        Ok(())
    } else {
        let msg = val
            .get("message")
            .or_else(|| val.get("msg"))
            .and_then(|v| v.as_str())
            .unwrap_or("request failed");
        Err(anyhow!("{label} failed (code={}): {}", code, msg))
    }
}

pub(crate) fn parse_playlist_tracks_response(text: &str) -> Result<PlaylistTrackOpResult> {
    let val: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("playlist tracks invalid json ({e})"))?;
    let status = val
        .get("body")
        .and_then(|b| b.get("code"))
        .and_then(|v| v.as_i64())
        .or_else(|| val.get("code").and_then(|v| v.as_i64()))
        .unwrap_or(-1);
    match status {
        200 => Ok(PlaylistTrackOpResult::Added),
        502 => Ok(PlaylistTrackOpResult::AlreadyExists),
        code => {
            let msg = val
                .get("body")
                .and_then(|b| b.get("message"))
                .or_else(|| val.get("message"))
                .or_else(|| val.get("msg"))
                .and_then(|v| v.as_str())
                .unwrap_or("request failed");
            Err(anyhow!("playlist tracks failed (code={}): {}", code, msg))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_song_comments_response() {
        let json = r#"{
            "code": 200,
            "total": 12345,
            "more": true,
            "hotComments": [
                {
                    "commentId": 9001,
                    "content": "前奏一响青春回来了",
                    "time": 1700000000000,
                    "timeStr": "2023-11-15",
                    "likedCount": 8842,
                    "ipLocation": {"location": "上海"},
                    "user": {"userId": 42, "nickname": "阿晴", "avatarUrl": "https://img/a.jpg"},
                    "beReplied": [
                        {"user": {"nickname": "老王"}, "content": "确实经典"}
                    ]
                }
            ],
            "comments": [
                {
                    "commentId": 9002,
                    "content": "深夜单曲循环中",
                    "time": 1710000000000,
                    "timeStr": "昨天 23:10",
                    "likedCount": 3,
                    "user": {"userId": 43, "nickname": "夜猫", "avatarUrl": ""}
                }
            ]
        }"#;
        let page = parse_song_comments_response(json).unwrap();
        assert_eq!(page.total, 12345);
        assert!(page.more);
        assert_eq!(page.hot_comments.len(), 1);
        assert_eq!(page.hot_comments[0].user_name, "阿晴");
        assert_eq!(page.hot_comments[0].liked_count, 8842);
        assert_eq!(page.hot_comments[0].ip_location.as_deref(), Some("上海"));
        assert_eq!(
            page.hot_comments[0].be_replied.as_ref().unwrap().user_name,
            "老王"
        );
        assert_eq!(page.comments.len(), 1);
        assert_eq!(page.comments[0].time_str, "昨天 23:10");
    }

    #[test]
    fn test_parse_user_created_playlists_and_tracks_op() {
        let json = r#"{
            "code": 200,
            "playlist": [
                {"id": 10, "name": "我喜欢的音乐", "trackCount": 120, "specialType": 5, "coverImgUrl": "https://img/1.jpg", "creator": {"userId": 777}},
                {"id": 11, "name": "深夜民谣", "trackCount": 24, "specialType": 0, "coverImgUrl": "https://img/2.jpg", "creator": {"userId": 777}},
                {"id": 12, "name": "别人的歌单", "trackCount": 80, "specialType": 0, "coverImgUrl": "https://img/3.jpg", "creator": {"userId": 999}}
            ]
        }"#;
        let pls = parse_user_created_playlists(json, 777).unwrap();
        assert_eq!(pls.len(), 2);
        assert_eq!(pls[0].id, 10);
        assert_eq!(pls[1].name, "深夜民谣");
        assert_eq!(pls[1].track_count, 24);

        assert_eq!(
            parse_playlist_tracks_response(r#"{"code": 200, "status": 200}"#).unwrap(),
            PlaylistTrackOpResult::Added
        );
        assert_eq!(
            parse_playlist_tracks_response(r#"{"code": 502, "message": "歌单内歌曲重复"}"#).unwrap(),
            PlaylistTrackOpResult::AlreadyExists
        );
        assert!(is_playlist_tracks_512(r#"{"code": 512, "message": "need retry"}"#));
        assert!(!is_playlist_tracks_512(r#"{"code": 200}"#));
        assert!(parse_playlist_tracks_response(r#"{"code": 401, "msg": "需要登录"}"#).is_err());

        let created = parse_playlist_create_response(
            r#"{"code": 200, "id": 8888, "playlist": {"id": 8888, "name": "通勤电台", "coverImgUrl": "https://img/c.jpg", "trackCount": 0, "specialType": 0}}"#,
            "fallback",
        )
        .unwrap();
        assert_eq!(created.id, 8888);
        assert_eq!(created.name, "通勤电台");
        assert!(parse_playlist_create_response(r#"{"code": 400, "message": "歌单名不合法"}"#, "x").is_err());
        assert!(parse_eapi_simple_ok(r#"{"code": 200}"#, "rename").is_ok());
        assert!(parse_eapi_simple_ok(r#"{"code": 403, "message": "无权限"}"#, "delete").is_err());
    }

    #[test]
    fn test_needs_cover_enrichment() {
        assert!(needs_cover_enrichment(""));
        assert!(needs_cover_enrichment("   "));
        assert!(needs_cover_enrichment(
            "https://p1.music.126.net/6y-UleORITEDbvrOLV0Q8A==/5639395138885805.jpg"
        ));
        assert!(!needs_cover_enrichment(
            "https://p2.music.126.net/abc/109951165432109876.jpg"
        ));
    }

    #[test]
    fn test_parse_play_record_response() {
        let json = r#"{
            "code": 200,
            "weekData": [
                {
                    "playCount": 18,
                    "score": 100,
                    "song": {
                        "id": 1001,
                        "name": "晴天",
                        "ar": [{"name": "周杰伦"}],
                        "al": {"id": 501, "name": "叶惠美", "picUrl": "https://img/1.jpg"},
                        "dt": 269000,
                        "fee": 1,
                        "privilege": {"st": 0, "fee": 1, "playMaxBrLevel": "jymaster"}
                    }
                }
            ]
        }"#;
        let items = parse_play_record_response(json, PlayRecordType::Week).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].song.id, 1001);
        assert_eq!(items[0].song.name, "晴天");
        assert_eq!(items[0].song.singer, "周杰伦");
        assert_eq!(items[0].play_count, 18);
        assert_eq!(items[0].score, 100);
        assert!(items[0].song.quality.available.contains(&SongQuality::Master));
    }

    #[test]
    fn test_weapi_encrypt_and_scrobble_payload() {
        let start_payload = build_scrobble_start_payload(123456, 789, "csrf_abc");
        let start_parsed: serde_json::Value = serde_json::from_str(&start_payload).unwrap();
        assert_eq!(start_parsed["csrf_token"], "csrf_abc");
        let start_logs: serde_json::Value =
            serde_json::from_str(start_parsed["logs"].as_str().unwrap()).unwrap();
        assert_eq!(start_logs[0]["action"], "startplay");
        assert_eq!(start_logs[0]["json"]["id"], 123456);
        assert_eq!(start_logs[0]["json"]["type"], "song");
        assert_eq!(start_logs[0]["json"]["mainsite"], "1");
        assert_eq!(start_logs[0]["json"]["mainsiteWeb"], "1");
        assert_eq!(start_logs[0]["json"]["content"], "id=789");

        let payload = build_scrobble_payload(123456, 789, 185, "csrf_abc");
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(parsed["csrf_token"], "csrf_abc");
        let logs: serde_json::Value =
            serde_json::from_str(parsed["logs"].as_str().unwrap()).unwrap();
        assert_eq!(logs[0]["action"], "play");
        assert_eq!(logs[0]["json"]["end"], "playend");
        assert_eq!(logs[0]["json"]["id"], 123456);
        assert_eq!(logs[0]["json"]["source"], "album");
        assert_eq!(logs[0]["json"]["sourceId"], "789");
        assert_eq!(logs[0]["json"]["time"], 185);
        assert_eq!(logs[0]["json"]["mainsite"], "1");
        assert_eq!(logs[0]["json"]["mainsiteWeb"], "1");

        let form = weapi_encrypt(&payload).unwrap();
        assert!(form.starts_with("params="));
        let (_, enc_key) = form.split_once("&encSecKey=").unwrap();
        assert_eq!(enc_key.len(), 256);
    }

    #[test]
    fn test_eapi_encrypt_roundtrip() {
        let api_path = "/api/playlist/manipulate/tracks";
        let payload = r#"{"op":"add","pid":"123","trackIds":"[\"456\"]","imme":"true"}"#;
        let form = eapi_encrypt(api_path, payload).unwrap();
        let hex_params = form.strip_prefix("params=").unwrap();
        let bytes = hex::decode(hex_params).unwrap();
        let decrypted =
            openssl::symm::decrypt(Cipher::aes_128_ecb(), EAPI_KEY, None, &bytes).unwrap();
        let text = String::from_utf8(decrypted).unwrap();
        let parts: Vec<&str> = text.split("-36cd479b6b5-").collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], api_path);
        assert_eq!(parts[1], payload);
        assert_eq!(parts[2].len(), 32);
    }

    #[test]
    fn test_sanitize_filename_part() {
        assert_eq!(sanitize_filename_part("周杰伦/费玉清"), "周杰伦／费玉清");
        assert_eq!(sanitize_filename_part("A/B\0C"), "A／B／C");
    }

    #[test]
    fn test_parse_lyrics_lines_various_formats() {
        let lyrics = vec![
            "[0:05.1]单字分钟".to_string(),
            "[00:10.250]三位毫秒".to_string(),
            "[00:15:30]异常冒号".to_string(),
            "[00:20.00][01:00.00]多时间戳副歌".to_string(),
            "无效前缀[00:25.50]中文前导不崩溃".to_string(),
            "无时间戳行".to_string(),
        ];
        let tlyrics = vec!["[00:10.25]Three digit ms translation".to_string()];

        let parsed = parse_lyrics_lines(&lyrics, &tlyrics);
        assert_eq!(parsed.len(), 7);
        assert_eq!(parsed[0], (5_100, "单字分钟\n".to_string()));
        assert_eq!(parsed[1], (10_250, "三位毫秒\n".to_string()));
        assert_eq!(
            parsed[2],
            (10_250, "Three digit ms translation\n".to_string())
        );
        assert_eq!(parsed[3], (15_300, "异常冒号\n".to_string()));
        assert_eq!(parsed[4], (20_000, "多时间戳副歌\n".to_string()));
        assert_eq!(parsed[5], (25_500, "无效前缀中文前导不崩溃\n".to_string()));
        assert_eq!(parsed[6], (60_000, "多时间戳副歌\n".to_string()));
    }
}
