//
// ncmapi.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose};
use cookie_store::{CookieStore, serde};
use isahc::{AsyncReadResponseExt, HttpClient, Request, config::Configurable};
use ncm_api::{CookieBuilder, CookieJar, MusicApi, SongInfo, SongQuality, SongUrl};
use openssl::{
    rsa::{Padding, Rsa},
    symm::{Cipher, encrypt},
};

use crate::path::{CACHE, LYRICS};
use log::{debug, error};
use once_cell::sync::Lazy;
use regex::Regex;
use std::{collections::HashMap, fs, io, path::PathBuf, time::Duration};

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

    /// 向网易云 `/weapi/feedback/weblog` 上报听歌打卡记录，同步最近播放、听歌排行与年度报告。
    pub async fn scrobble(&self, song_id: u64, source_id: u64, played_secs: u64) -> Result<()> {
        if song_id == 0 || played_secs == 0 {
            return Ok(());
        }
        let Some(cookie_jar) = self.client.cookie_jar() else {
            return Ok(());
        };
        let base_uri: isahc::http::Uri = "https://music.163.com/".parse()?;
        let music_u = cookie_jar
            .get_by_name(&base_uri, "MUSIC_U")
            .map(|c| c.value().to_string())
            .filter(|v| !v.is_empty());
        let Some(music_u) = music_u else {
            return Ok(());
        };
        let csrf = cookie_jar
            .get_by_name(&base_uri, "__csrf")
            .map(|c| c.value().to_string())
            .unwrap_or_default();

        let payload = build_scrobble_payload(song_id, source_id, played_secs, &csrf);
        let form_body = weapi_encrypt(&payload)?;

        let mut builder = HttpClient::builder().timeout(Duration::from_secs(10));
        if let Some(proxy) = &self.proxy {
            if let Ok(uri) = proxy.parse() {
                builder = builder.proxy(Some(uri));
            }
        }
        let http = builder.build()?;

        let url = format!(
            "https://music.163.com/weapi/feedback/weblog?csrf_token={}",
            url_encode_component(&csrf)
        );
        let cookie_header = if csrf.is_empty() {
            format!("os=pc; MUSIC_U={}", music_u)
        } else {
            format!("os=pc; MUSIC_U={}; __csrf={}", music_u, csrf)
        };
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
        let text = resp.text().await?;
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| anyhow!("scrobble invalid json ({e}): {text}"))?;
        let code = val.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
        if code == 200 {
            debug!(
                "听歌记录上报成功: song_id={}, source_id={}, played={}s",
                song_id, source_id, played_secs
            );
            Ok(())
        } else {
            Err(anyhow!("scrobble failed (code={}): {}", code, text))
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

pub(crate) fn build_scrobble_payload(
    song_id: u64,
    source_id: u64,
    played_secs: u64,
    csrf: &str,
) -> String {
    let source_id_str = if source_id > 0 {
        source_id.to_string()
    } else {
        String::new()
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
            "source": "list",
            "mainsite": 1,
            "content": "",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_weapi_encrypt_and_scrobble_payload() {
        let payload = build_scrobble_payload(123456, 789, 185, "csrf_abc");
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(parsed["csrf_token"], "csrf_abc");
        let logs: serde_json::Value =
            serde_json::from_str(parsed["logs"].as_str().unwrap()).unwrap();
        assert_eq!(logs[0]["action"], "play");
        assert_eq!(logs[0]["json"]["id"], 123456);
        assert_eq!(logs[0]["json"]["sourceId"], "789");
        assert_eq!(logs[0]["json"]["time"], 185);

        let form = weapi_encrypt(&payload).unwrap();
        assert!(form.starts_with("params="));
        let (_, enc_key) = form.split_once("&encSecKey=").unwrap();
        assert_eq!(enc_key.len(), 256);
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
