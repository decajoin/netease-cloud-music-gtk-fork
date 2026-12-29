use gettextrs::gettext;
use glib::{SourceId, timeout_add_seconds};
use gtk::{Label, gdk, gdk_pixbuf, glib, prelude::*};
use ncm_api::{SongCopyright, SongInfo, SongQualityState};
use std::{
    cell::RefCell,
    collections::HashMap,
    hash::Hash,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

/// 轻量通用 LRU 缓存，用于跨页面共享缩略图与氛围模糊纹理，防止内存无限增长。
pub struct LruCache<K, V> {
    capacity: usize,
    tick: u64,
    map: HashMap<K, (V, u64)>,
}

impl<K: Eq + Hash + Clone, V> LruCache<K, V> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            tick: 0,
            map: HashMap::with_capacity(capacity.min(64)),
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if let Some((val, stamp)) = self.map.get_mut(key) {
            self.tick = self.tick.wrapping_add(1);
            *stamp = self.tick;
            Some(val)
        } else {
            None
        }
    }

    pub fn insert(&mut self, key: K, value: V) {
        self.tick = self.tick.wrapping_add(1);
        let stamp = self.tick;
        if let Some((v, s)) = self.map.get_mut(&key) {
            *v = value;
            *s = stamp;
            return;
        }
        if self.map.len() >= self.capacity {
            if let Some(oldest_key) = self
                .map
                .iter()
                .min_by_key(|(_, (_, s))| *s)
                .map(|(k, _)| k.clone())
            {
                self.map.remove(&oldest_key);
            }
        }
        self.map.insert(key, (value, stamp));
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Like `gettext`, but replaces named variables with the given dictionary.
///
/// The expected format to replace is `{name}`, where `name` is the first string
/// in the dictionary entry tuple.
/// 使用 xtr 生成 pot 文件时需添加参数: xtr -k gettext_f -k gettext -o NAME.pot src/main.rs
pub fn gettext_f(msgid: &str, args: &[(&str, &str)]) -> String {
    let s = gettext(msgid);
    freplace(s, args)
}

/// Replace variables in the given string with the given dictionary.
///
/// The expected format to replace is `{name}`, where `name` is the first string
/// in the dictionary entry tuple.
pub fn freplace(s: String, args: &[(&str, &str)]) -> String {
    let mut s = s;

    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }

    s
}

#[derive(Debug)]
pub struct Debounce {
    timer_id: Arc<Mutex<Option<SourceId>>>,
}

impl Debounce {
    pub fn new() -> Self {
        Self {
            timer_id: Arc::new(Mutex::new(None)),
        }
    }
    pub fn debounce<F>(&self, delay: u32, callback: F)
    where
        F: Fn() + 'static + Send,
    {
        let timer_id_clone = self.timer_id.clone();

        if let Some(source_id) = timer_id_clone.lock().unwrap().take() {
            source_id.remove();
        }

        let timer_id_closure = timer_id_clone.clone();
        let new_timer_id = timeout_add_seconds(delay, move || {
            callback();
            timer_id_closure.lock().unwrap().take();
            glib::ControlFlow::Break
        });

        let mut guard = timer_id_clone.lock().unwrap();
        *guard = Some(new_timer_id);
    }
}

impl Default for Debounce {
    fn default() -> Self {
        Self::new()
    }
}

pub fn empty_song_info() -> SongInfo {
    SongInfo {
        id: 0,
        name: String::new(),
        singer: String::new(),
        album: String::new(),
        album_id: 0,
        pic_url: String::new(),
        duration: 0,
        song_url: String::new(),
        quality: SongQualityState::default(),
        copyright: SongCopyright::Unknown,
    }
}

/// 仅当 `Label` 文本被省略号截断时，悬停才显示完整文本。
///
/// 用于列表行或页面顶部标题等可能被 `ellipsize` 截断的标签。
pub fn setup_ellipsis_tooltip(label: &Label) {
    label.set_has_tooltip(true);
    label.connect_query_tooltip(|label, _x, _y, _kb, tooltip| {
        if label.layout().is_ellipsized() {
            tooltip.set_text(Some(label.label().as_str()));
            true
        } else {
            false
        }
    });
}

struct DecodedPixels {
    bytes: glib::Bytes,
    width: i32,
    height: i32,
    stride: usize,
    has_alpha: bool,
}

type DecodeJob = (PathBuf, i32, i32, async_channel::Sender<Option<DecodedPixels>>);

fn image_decode_pool() -> &'static async_channel::Sender<DecodeJob> {
    static POOL: OnceLock<async_channel::Sender<DecodeJob>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = async_channel::unbounded::<DecodeJob>();
        for i in 0..2 {
            let rx = rx.clone();
            let _ = std::thread::Builder::new()
                .name(format!("ncm-img-decode-{i}"))
                .spawn(move || {
                    while let Ok((path, max_w, max_h, reply)) = rx.recv_blocking() {
                        let decoded = gdk_pixbuf::Pixbuf::from_file_at_scale(
                            &path, max_w, max_h, true,
                        )
                        .ok()
                        .and_then(|pb| {
                            let ch = pb.n_channels();
                            if ch != 3 && ch != 4 {
                                return None;
                            }
                            Some(DecodedPixels {
                                bytes: pb.read_pixel_bytes(),
                                width: pb.width(),
                                height: pb.height(),
                                stride: pb.rowstride() as usize,
                                has_alpha: ch == 4,
                            })
                        });
                        let _ = reply.send_blocking(decoded);
                    }
                });
        }
        tx
    })
}

/// 在后台线程池异步解码本地图片并在主线程回调轻量 `gdk::Texture`，避免滚动列表时阻塞 UI 线程。
pub fn decode_texture_async<F>(path: PathBuf, max_w: i32, max_h: i32, on_done: F)
where
    F: FnOnce(Option<gdk::Texture>) + 'static,
{
    let (reply_tx, reply_rx) = async_channel::bounded(1);
    let _ = image_decode_pool().try_send((path, max_w, max_h, reply_tx));
    crate::MAINCONTEXT.spawn_local_with_priority(glib::source::Priority::DEFAULT_IDLE, async move {
        let texture = match reply_rx.recv().await {
            Ok(Some(px)) => {
                let fmt = if px.has_alpha {
                    gdk::MemoryFormat::R8g8b8a8
                } else {
                    gdk::MemoryFormat::R8g8b8
                };
                Some(gdk::MemoryTexture::new(px.width, px.height, fmt, &px.bytes, px.stride).upcast())
            }
            _ => None,
        };
        on_done(texture);
    });
}

thread_local! {
    static AMBIENT_CACHE: RefCell<LruCache<PathBuf, gdk::Texture>> = RefCell::new(LruCache::new(32));
}

/// 将封面图快速缩小并做 3 遍可分离盒式模糊，生成丝滑柔和的氛围光晕背景纹理（带路径级 LRU 缓存）。
pub fn make_blurred_ambient_texture(path: &Path) -> Option<gdk::Texture> {
    let key = path.to_path_buf();
    if let Some(cached) = AMBIENT_CACHE.with(|c| c.borrow_mut().get(&key).cloned()) {
        return Some(cached);
    }

    let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(path, 48, 48, false).ok()?;
    let w = pixbuf.width() as usize;
    let h = pixbuf.height() as usize;
    let ch = pixbuf.n_channels() as usize;
    let stride = pixbuf.rowstride() as usize;
    if w == 0 || h == 0 || (ch != 3 && ch != 4) {
        return None;
    }
    let src_bytes = pixbuf.read_pixel_bytes();
    let src = src_bytes.as_ref();
    let mut cur = vec![0u8; w * h * ch];
    for y in 0..h {
        let row_start = y * stride;
        let dst_start = y * w * ch;
        cur[dst_start..dst_start + w * ch].copy_from_slice(&src[row_start..row_start + w * ch]);
    }
    let mut tmp = vec![0u8; cur.len()];

    const R: isize = 3;
    for _ in 0..3 {
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0u32; 4];
                let mut cnt = 0u32;
                for dx in -R..=R {
                    let nx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                    let idx = (y * w + nx) * ch;
                    for c in 0..ch {
                        acc[c] += cur[idx + c] as u32;
                    }
                    cnt += 1;
                }
                let out = (y * w + x) * ch;
                for c in 0..ch {
                    tmp[out + c] = (acc[c] / cnt) as u8;
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0u32; 4];
                let mut cnt = 0u32;
                for dy in -R..=R {
                    let ny = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                    let idx = (ny * w + x) * ch;
                    for c in 0..ch {
                        acc[c] += tmp[idx + c] as u32;
                    }
                    cnt += 1;
                }
                let out = (y * w + x) * ch;
                for c in 0..ch {
                    cur[out + c] = (acc[c] / cnt) as u8;
                }
            }
        }
    }

    let fmt = if pixbuf.has_alpha() {
        gdk::MemoryFormat::R8g8b8a8
    } else {
        gdk::MemoryFormat::R8g8b8
    };
    let texture: gdk::Texture =
        gdk::MemoryTexture::new(w as i32, h as i32, fmt, &glib::Bytes::from_owned(cur), w * ch)
            .upcast();
    AMBIENT_CACHE.with(|c| c.borrow_mut().insert(key, texture.clone()));
    Some(texture)
}

#[cfg(test)]
mod tests {
    use super::LruCache;

    #[test]
    fn test_lru_cache_eviction_and_touch() {
        let mut cache = LruCache::new(2);
        cache.insert("a".to_string(), 1);
        cache.insert("b".to_string(), 2);
        assert_eq!(cache.get(&"a".to_string()), Some(&1)); // "a" becomes MRU
        cache.insert("c".to_string(), 3); // evicts "b"
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&"b".to_string()), None);
        assert_eq!(cache.get(&"a".to_string()), Some(&1));
        assert_eq!(cache.get(&"c".to_string()), Some(&3));
    }
}
