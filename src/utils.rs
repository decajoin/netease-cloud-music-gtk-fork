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

    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.map.remove(key).map(|(v, _)| v)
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
    static FLUID_TEX_CACHE: RefCell<LruCache<PathBuf, gdk::Texture>> = RefCell::new(LruCache::new(32));
    static PALETTE_CACHE: RefCell<LruCache<PathBuf, AmbientPalette>> = RefCell::new(LruCache::new(32));
}

/// 规范化图片 URL（去除 http/https 协议头与 ?query 参数），
/// 让同一张网易云封面在不同接口返回下生成一致的缓存标识。
pub fn normalize_image_url(url: &str) -> &str {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split('?')
        .next()
        .unwrap_or(without_scheme)
}

fn image_url_sidecar_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".url");
    PathBuf::from(os)
}

/// 判断本地缓存图片是否存在且与当前 URL 一致。
pub fn is_cached_image_fresh(path: &Path, url: &str) -> bool {
    if !path.exists() {
        return false;
    }
    let expected = normalize_image_url(url);
    if expected.is_empty() {
        return true;
    }
    std::fs::read_to_string(image_url_sidecar_path(path))
        .map(|stored| stored.trim() == expected)
        .unwrap_or(false)
}

/// 记录本地缓存图片对应的规范化 URL。
pub fn write_cached_image_url(path: &Path, url: &str) {
    let normalized = normalize_image_url(url);
    if normalized.is_empty() {
        return;
    }
    let _ = std::fs::write(image_url_sidecar_path(path), normalized);
}

/// 失效某张图片路径对应的内存纹理与调色板缓存，确保封面更新后同步刷新氛围背景。
pub fn invalidate_image_caches(path: &Path) {
    let key = path.to_path_buf();
    AMBIENT_CACHE.with(|c| {
        let _ = c.borrow_mut().remove(&key);
    });
    FLUID_TEX_CACHE.with(|c| {
        let _ = c.borrow_mut().remove(&key);
    });
    PALETTE_CACHE.with(|c| {
        let _ = c.borrow_mut().remove(&key);
    });
}

/// 专辑封面提取的氛围调色板：用于流体渐变背景与大封面弥散环境光晕。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AmbientPalette {
    /// 4 个流体光斑主色（sRGB 0.0..=1.0）
    pub blobs: [[f32; 3]; 4],
    /// 大封面背后的氛围投影主色（更具活力的封面强调色）
    pub glow: [f32; 3],
}

impl Default for AmbientPalette {
    fn default() -> Self {
        Self {
            blobs: [
                [0.42, 0.22, 0.28],
                [0.24, 0.26, 0.44],
                [0.36, 0.20, 0.34],
                [0.18, 0.30, 0.38],
            ],
            glow: [0.68, 0.30, 0.34],
        }
    }
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-5 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min).max(1e-5)
    } else {
        d / (max + min).max(1e-5)
    };
    let mut h = if (max - r).abs() < 1e-5 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-5 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h.rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    t = t.rem_euclid(1.0);
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 0.5 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    if s < 1e-5 {
        return [l, l, l];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    [
        hue_to_rgb(p, q, h + 1.0 / 3.0).clamp(0.0, 1.0),
        hue_to_rgb(p, q, h).clamp(0.0, 1.0),
        hue_to_rgb(p, q, h - 1.0 / 3.0).clamp(0.0, 1.0),
    ]
}

fn color_dist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    dr * dr + dg * dg + db * db
}

/// 仅在保持原色相不变的前提下，对饱和度与明度做温和约束（绝不凭空偏移色相）。
fn preserve_hue_tune(rgb: [f32; 3], sat_mul: f32, sat_max: f32, lum_min: f32, lum_max: f32) -> [f32; 3] {
    let (h, s, l) = rgb_to_hsl(rgb[0], rgb[1], rgb[2]);
    if s < 0.04 {
        let ll = l.clamp(lum_min, lum_max);
        return [ll, ll, ll];
    }
    let ss = (s * sat_mul).clamp(0.0, sat_max);
    let ll = l.clamp(lum_min, lum_max);
    hsl_to_rgb(h, ss, ll)
}

/// 从 RGB/RGBA 像素使用轻量 K-Means 聚类提取 100% 忠实于封面原色的氛围调色板（零人工色相偏移）。
pub(crate) fn extract_palette_from_pixels(
    pixels: &[u8],
    w: usize,
    h: usize,
    ch: usize,
    stride: usize,
) -> AmbientPalette {
    if w == 0 || h == 0 || (ch != 3 && ch != 4) {
        return AmbientPalette::default();
    }

    // 采样像素并跳过极端死黑/纯白边噪点（若全图都是黑白则回退保留全部像素）
    let mut samples: Vec<[f32; 3]> = Vec::with_capacity((w * h).min(1024));
    let mut all_samples: Vec<[f32; 3]> = Vec::with_capacity((w * h).min(1024));
    for y in 0..h {
        let row_off = y * stride;
        for x in 0..w {
            let idx = row_off + x * ch;
            if idx + 2 >= pixels.len() {
                continue;
            }
            let c = [
                pixels[idx] as f32 / 255.0,
                pixels[idx + 1] as f32 / 255.0,
                pixels[idx + 2] as f32 / 255.0,
            ];
            all_samples.push(c);
            let (_, _, lum) = rgb_to_hsl(c[0], c[1], c[2]);
            if (0.05..=0.95).contains(&lum) {
                samples.push(c);
            }
        }
    }
    let pts = if samples.len() >= 16 {
        &samples
    } else if !all_samples.is_empty() {
        &all_samples
    } else {
        return AmbientPalette::default();
    };

    // 确定性最远点初始化 4 个聚类中心（K-Means++ 近似，稳定且无需随机数）
    const K: usize = 4;
    let mut centers = [pts[0]; K];
    // 选饱和度最高且明度适中的像素作为第一个种子
    let mut best_seed = pts[0];
    let mut best_seed_score = -1.0_f32;
    for &p in pts {
        let (_, s, l) = rgb_to_hsl(p[0], p[1], p[2]);
        let score = s * 1.6 + (1.0 - (l - 0.48).abs() * 1.5);
        if score > best_seed_score {
            best_seed_score = score;
            best_seed = p;
        }
    }
    centers[0] = best_seed;

    for k in 1..K {
        let mut farthest = pts[0];
        let mut max_d = -1.0_f32;
        for &p in pts {
            let mut min_d = f32::MAX;
            for c in &centers[..k] {
                min_d = min_d.min(color_dist_sq(p, *c));
            }
            if min_d > max_d {
                max_d = min_d;
                farthest = p;
            }
        }
        centers[k] = farthest;
    }

    // 跑 8 轮 K-Means 收敛真实色彩簇
    let mut counts = [0u32; K];
    for _ in 0..8 {
        let mut sums = [[0.0_f64; 3]; K];
        counts = [0u32; K];
        for &p in pts {
            let mut best_k = 0;
            let mut best_d = f32::MAX;
            for (k, c) in centers.iter().enumerate() {
                let d = color_dist_sq(p, *c);
                if d < best_d {
                    best_d = d;
                    best_k = k;
                }
            }
            sums[best_k][0] += p[0] as f64;
            sums[best_k][1] += p[1] as f64;
            sums[best_k][2] += p[2] as f64;
            counts[best_k] += 1;
        }
        for k in 0..K {
            if counts[k] > 0 {
                let inv = 1.0 / counts[k] as f64;
                centers[k] = [
                    (sums[k][0] * inv) as f32,
                    (sums[k][1] * inv) as f32,
                    (sums[k][2] * inv) as f32,
                ];
            }
        }
    }

    // 按「真实占比 + 色彩辨识度」排序，选出封面真实主色、副色、深调与亮调
    let total = pts.len().max(1) as f32;
    let mut clusters: Vec<([f32; 3], f32, f32, f32)> = (0..K)
        .filter(|&k| counts[k] > 0)
        .map(|k| {
            let c = centers[k];
            let frac = counts[k] as f32 / total;
            let (_, s, l) = rgb_to_hsl(c[0], c[1], c[2]);
            let weight = frac * (0.45 + s * 1.55);
            (c, weight, s, l)
        })
        .collect();
    if clusters.is_empty() {
        return AmbientPalette::default();
    }
    clusters.sort_by(|a, b| b.1.total_cmp(&a.1));

    let primary_raw = clusters[0].0;
    let secondary_raw = clusters.get(1).map(|x| x.0).unwrap_or(primary_raw);
    let darkest_raw = clusters
        .iter()
        .min_by(|a, b| a.3.total_cmp(&b.3))
        .map(|x| x.0)
        .unwrap_or(primary_raw);
    let brightest_raw = clusters
        .iter()
        .max_by(|a, b| (a.3 + a.2 * 0.4).total_cmp(&(b.3 + b.2 * 0.4)))
        .map(|x| x.0)
        .unwrap_or(primary_raw);
    let vivid_raw = clusters
        .iter()
        .max_by(|a, b| {
            let sa = a.2 * 1.8 + (1.0 - (a.3 - 0.5).abs() * 1.4);
            let sb = b.2 * 1.8 + (1.0 - (b.3 - 0.5).abs() * 1.4);
            sa.total_cmp(&sb)
        })
        .map(|x| x.0)
        .unwrap_or(primary_raw);

    // 严格保持封面真实色相，仅做柔和明度/饱和度保护，杜绝偏绿/偏紫假色
    let b0 = preserve_hue_tune(primary_raw, 1.10, 0.84, 0.28, 0.56);
    let b1 = preserve_hue_tune(secondary_raw, 1.08, 0.82, 0.24, 0.54);
    let b2_dark = preserve_hue_tune(darkest_raw, 0.95, 0.65, 0.11, 0.22);
    let b3_light = preserve_hue_tune(brightest_raw, 1.06, 0.82, 0.40, 0.66);
    let glow = preserve_hue_tune(vivid_raw, 1.15, 0.88, 0.42, 0.64);

    AmbientPalette {
        blobs: [b0, b1, b2_dark, b3_light],
        glow,
    }
}

/// 从本地封面文件快速提取氛围调色板（带 32 项路径级 LRU 缓存）。
pub fn extract_ambient_palette(path: &Path) -> Option<AmbientPalette> {
    let key = path.to_path_buf();
    if let Some(cached) = PALETTE_CACHE.with(|c| c.borrow_mut().get(&key).copied()) {
        return Some(cached);
    }

    let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(path, 32, 32, false).ok()?;
    let w = pixbuf.width() as usize;
    let h = pixbuf.height() as usize;
    let ch = pixbuf.n_channels() as usize;
    let stride = pixbuf.rowstride() as usize;
    let bytes = pixbuf.read_pixel_bytes();
    let palette = extract_palette_from_pixels(bytes.as_ref(), w, h, ch, stride);
    PALETTE_CACHE.with(|c| c.borrow_mut().insert(key, palette));
    Some(palette)
}

/// 将封面图快速缩小并做 3 遍可分离盒式模糊，生成丝滑柔和的氛围光晕背景纹理（带路径级 LRU 缓存）。
pub fn make_blurred_ambient_texture(path: &Path) -> Option<gdk::Texture> {
    let key = path.to_path_buf();
    if let Some(cached) = AMBIENT_CACHE.with(|c| c.borrow_mut().get(&key).cloned()) {
        return Some(cached);
    }

    let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(path, 64, 64, false).ok()?;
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

    const R: isize = 5;
    for _ in 0..4 {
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

/// 生成专供动态流体背景使用的「保色相高对比云团模糊纹理」：
/// 保留封面原本的大块明暗对比与色彩层次（不糊成均色平板），严格不偏移色相。
pub fn make_fluid_cover_texture(path: &Path) -> Option<gdk::Texture> {
    let key = path.to_path_buf();
    if let Some(cached) = FLUID_TEX_CACHE.with(|c| c.borrow_mut().get(&key).cloned()) {
        return Some(cached);
    }

    let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(path, 64, 64, false).ok()?;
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

    // 先做保色相 S-curve 明暗拉升 + 适度饱和度增强，使流体波峰波谷清晰可见且 100% 忠于封面原色
    for y in 0..h {
        let row_start = y * stride;
        let dst_start = y * w * ch;
        for x in 0..w {
            let si = row_start + x * ch;
            let di = dst_start + x * ch;
            let r = src[si] as f32 / 255.0;
            let g = src[si + 1] as f32 / 255.0;
            let b = src[si + 2] as f32 / 255.0;
            let (hue, sat, lum) = rgb_to_hsl(r, g, b);
            // Smoothstep S-curve 增强明暗纵深，亮部通透、暗部深邃
            let contrasted_l = (lum * lum * (3.0 - 2.0 * lum)) * 0.86 + 0.06;
            let boosted_s = if sat < 0.04 {
                sat
            } else {
                (sat * 1.32).clamp(0.0, 0.94)
            };
            let out = hsl_to_rgb(hue, boosted_s, contrasted_l.clamp(0.05, 0.90));
            cur[di] = (out[0] * 255.0).round().clamp(0.0, 255.0) as u8;
            cur[di + 1] = (out[1] * 255.0).round().clamp(0.0, 255.0) as u8;
            cur[di + 2] = (out[2] * 255.0).round().clamp(0.0, 255.0) as u8;
            if ch == 4 {
                cur[di + 3] = src[si + 3];
            }
        }
    }

    // 仅做 2 遍 radius=3 温和模糊：丝滑无锯齿，同时保留清晰的大色块云团供 GPU 柔光干涉流动
    let mut tmp = vec![0u8; cur.len()];
    const R: isize = 3;
    for _ in 0..2 {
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
    FLUID_TEX_CACHE.with(|c| c.borrow_mut().insert(key, texture.clone()));
    Some(texture)
}

#[cfg(test)]
mod tests {
    use super::{
        LruCache, extract_palette_from_pixels, is_cached_image_fresh, normalize_image_url,
        write_cached_image_url,
    };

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

    #[test]
    fn test_extract_palette_from_rgb() {
        // 构造 4 象限不同纯色：红、蓝、绿、琥珀
        let (w, h) = (8, 8);
        let mut buf = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let rgb = match (x >= 4, y >= 4) {
                    (false, false) => [210, 50, 60],
                    (true, false) => [45, 95, 215],
                    (false, true) => [40, 175, 110],
                    (true, true) => [220, 155, 45],
                };
                let idx = (y * w + x) * 3;
                buf[idx..idx + 3].copy_from_slice(&rgb);
            }
        }
        let pal = extract_palette_from_pixels(&buf, w, h, 3, w * 3);
        for c in pal.blobs.iter().chain(std::iter::once(&pal.glow)) {
            for &ch in c {
                assert!((0.0..=1.0).contains(&ch), "channel out of range: {ch}");
            }
        }
        // 高对比流体色盘：主高光与深邃暗波谷之间必须具备明显亮度差
        let lum0 = pal.blobs[0][0] + pal.blobs[0][1] + pal.blobs[0][2];
        let lum_dark = pal.blobs[2][0] + pal.blobs[2][1] + pal.blobs[2][2];
        assert!(lum0 > lum_dark + 0.35);

        // 纯暖橘封面绝不能偏移成绿色（保证 R > G > B）
        let mut orange = vec![0u8; 8 * 8 * 3];
        for px in orange.chunks_exact_mut(3) {
            px.copy_from_slice(&[215, 118, 62]);
        }
        let opal = extract_palette_from_pixels(&orange, 8, 8, 3, 8 * 3);
        for c in opal.blobs.iter().chain(std::iter::once(&opal.glow)) {
            assert!(
                c[0] >= c[1] && c[1] >= c[2],
                "orange cover drifted to non-orange color: {:?}",
                c
            );
        }

        // 纯灰封面应保持中性灰度，不注入虚假彩色
        let gray = vec![128u8; 4 * 4 * 3];
        let gpal = extract_palette_from_pixels(&gray, 4, 4, 3, 4 * 3);
        for c in &gpal.blobs {
            assert!((c[0] - c[1]).abs() < 1e-4 && (c[1] - c[2]).abs() < 1e-4);
        }
    }

    #[test]
    fn test_image_url_freshness_tracking() {
        let http = "http://p1.music.126.net/abc/123.jpg";
        let https_param = "https://p1.music.126.net/abc/123.jpg?param=320y320";
        let updated = "https://p1.music.126.net/def/456.jpg?param=320y320";
        assert_eq!(normalize_image_url(http), normalize_image_url(https_param));
        assert_ne!(normalize_image_url(http), normalize_image_url(updated));

        let tmp_dir = std::env::temp_dir().join(format!("ncm-img-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let img = tmp_dir.join("740218099-songlist.jpg");
        std::fs::write(&img, b"fake").unwrap();

        // 尚无 .url 记录时视为待刷新
        assert!(!is_cached_image_fresh(&img, http));

        write_cached_image_url(&img, http);
        assert!(is_cached_image_fresh(&img, https_param));
        assert!(!is_cached_image_fresh(&img, updated));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
