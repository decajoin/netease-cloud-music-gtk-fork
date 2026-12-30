use adw::{prelude::AdwDialogExt, subclass::prelude::*};
use async_channel::{Receiver, Sender, unbounded};
use gettextrs::gettext;
use gio::Settings;
use glib::{WeakRef, clone, source::Priority, timeout_future, timeout_future_seconds};
use gtk::{gio, glib, prelude::*};
use log::*;
use ncm_api::{
    AlbumDetailDynamic, BannersInfo, CookieJar, LoginInfo, PlayListDetailDynamic, SingerInfo,
    SongInfo, SongList, TargetType, TopList,
};
use once_cell::sync::{Lazy, OnceCell};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::{
    MAINCONTEXT, NeteaseCloudMusicGtk4Window, audio::MprisController, config::VERSION,
    gui::NeteaseCloudMusicGtk4Preferences, model::*, ncmapi::*, path::CACHE, utils::*,
};

// implements Debug for Fn(Targ) using "blanket implementations"
pub trait ActionCallbackTr<TArg>: Fn(TArg) + Sync + Send {}
impl<Targ, Tr: Fn(Targ) + Sync + Send> ActionCallbackTr<Targ> for Tr {}
impl<Targ> std::fmt::Debug for dyn ActionCallbackTr<Targ> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ActionCallback")
    }
}
// wrapper dyn Fn(Targ) => ActionCallback<Targ>
// Note: we can capture glib object with glib::SendWeakRef, but only valied in MainContext thread

// callback is needed as there is no way to lookup the sender object
// alternative methods:
//   unique id for sender object, and store a map
//   sender object create new (sender, receiver) and attach, then action send back
pub type ActionCallback<Targ = ()> = Arc<dyn ActionCallbackTr<Targ>>;

// uid -> 我喜欢的音乐歌单 id 缓存，避免每次点击心动模式都重新拉取歌单
static FAVORITE_PLAYLIST_ID: Lazy<Mutex<Option<(u64, u64)>>> = Lazy::new(|| Mutex::new(None));
// uid -> 用户自建歌单缓存，供「添加到歌单」弹窗秒开使用
static CREATED_PLAYLISTS_CACHE: Lazy<Mutex<Option<(u64, Vec<UserPlaylistBrief>)>>> =
    Lazy::new(|| Mutex::new(None));
// 心动模式开启状态，true 表示已开启，再次点击则关闭
pub(crate) static HEARTBEAT_ACTIVE: Lazy<Mutex<bool>> = Lazy::new(|| Mutex::new(false));
// 私人 FM 开启状态，true 表示正在播放私人 FM（与心动模式互斥）
pub(crate) static PERSONAL_FM_ACTIVE: Lazy<Mutex<bool>> = Lazy::new(|| Mutex::new(false));

fn exit_personal_fm(window: &NeteaseCloudMusicGtk4Window) {
    let mut active = PERSONAL_FM_ACTIVE.lock().unwrap();
    if *active {
        *active = false;
        window.set_personal_fm_active(false);
    }
}

// 心动模式追加推荐的来源：列表循环（播完最后一首）或列表播完（不循环模式）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeartbeatExtendMode {
    // 列表循环模式播到最后一首
    ListLoop,
    // 不循环模式播完列表
    ListEnd,
}

// 获取「我喜欢的音乐」歌单 ID（uid 级缓存），失败时返回错误 toast 文案
async fn favorite_playlist_id(ncmapi: &NcmClient, uid: u64) -> Result<u64, &'static str> {
    {
        let cache = *FAVORITE_PLAYLIST_ID.lock().unwrap();
        if let Some(pid) = cache
            .filter(|(cached_uid, _)| *cached_uid == uid)
            .map(|(_, pid)| pid)
        {
            return Ok(pid);
        }
    }
    match ncmapi.client.user_song_list(uid, 0, 100).await {
        Ok(sls) => match sls.into_iter().find(|sl| sl.special_type == 5) {
            Some(sl) => {
                *FAVORITE_PLAYLIST_ID.lock().unwrap() = Some((uid, sl.id));
                Ok(sl.id)
            }
            None => {
                error!("未找到我喜欢的音乐歌单: uid={}", uid);
                Err("No Favorite Songs playlist found!")
            }
        },
        Err(err) => {
            error!("获取用户歌单失败: {:?}", err);
            Err("Request for interface failed, please try again!")
        }
    }
}

// 列表循环模式追加失败/为空时：从头播放列表第一首
async fn playlist_restart(window: &NeteaseCloudMusicGtk4Window, sender: &Sender<Action>) {
    if let Some(first) = window.playlist_first_restart() {
        sender.send(Action::Play(first.to_owned())).await.unwrap();
    }
}

#[derive(Debug, Clone)]
pub enum Action {
    AddToast(String),

    // (关键字，搜索类型，起始点，数量)
    Search(String, SearchType, u16, u16, ActionCallback<SearchResult>),
    // (url,path,width,height)
    DownloadImage(String, PathBuf, u16, u16, Option<ActionCallback>),
    // 强制下载并原子覆盖本地缓存（用于歌单/榜单封面 URL 变更时刷新）
    RefreshImage(String, PathBuf, u16, u16, Option<ActionCallback>),
    LikeSongList(u64, bool, Option<ActionCallback>),
    LikeAlbum(u64, bool, Option<ActionCallback>),
    LikeSong(u64, bool, Option<ActionCallback>),
    Moved(SongInfo),
    // 心动模式播放完时扩展推荐（参考歌曲，追加来源）
    HeartbeatExtend(SongInfo, HeartbeatExtendMode),
    // 私人 FM：启动 / 自动续推下一批 / 垃圾桶不喜欢并跳过
    StartPersonalFm,
    PersonalFmExtend,
    FmTrash(SongInfo),

    // play
    AddPlay(SongInfo),
    AddPlayNext(SongInfo),
    PlayFromList(Vec<SongInfo>, SongInfo),
    PlayNextSong,
    PlayPreviousSong,
    TrackEndOfStream,
    ScrobbleStart(u64, u64),
    Scrobble(u64, u64, u64),
    Play(SongInfo),
    PlayStart(SongInfo),
    TogglePlayPause,
    // (歌单, 是否立即播放)
    AddPlayList(Vec<SongInfo>, bool),
    PlayListStart,
    PersistVolume(f64),
    GetSongUrl(SongInfo),
    SetSongUrl(SongInfo),

    // login
    CheckLogin(UserMenuChild, CookieJar),
    Logout,
    InitUserInfo(LoginInfo),
    SwitchUserMenuToPhone,
    SwitchUserMenuToQr,
    SwitchUserMenuToUser(LoginInfo, UserMenuChild),
    GetCaptcha(String, String),
    CaptchaLogin(String, String, String),

    // Qr
    TryUpdateQrCode,
    SetQrImage(PathBuf),
    CheckQrTimeout(String),
    CheckQrTimeoutCb(String),
    SetQrImageTimeout,

    // discover
    InitCarousel,
    InitTopPicks,
    SetupTopPicks(Vec<SongList>),
    InitNewAlbums,
    SetupNewAlbums(Vec<SongList>),
    BannerTo(BannersInfo),

    // toplist
    GetToplist,
    GetToplistSongsList(u64),
    InitTopList(Vec<TopList>),
    UpdateTopList(Vec<SongInfo>),

    // my
    InitMyPage,
    InitMyPageRecSongList(Vec<SongList>),

    // playlist
    ToPlayListLyricsPage(Vec<SongInfo>, SongInfo),
    UpdateLyrics(SongInfo, u64),
    FetchSongComments(u64, u32, ActionCallback<Option<SongCommentsPage>>),
    ShowAddToPlaylist(SongInfo),
    FetchUserCreatedPlaylists(bool, ActionCallback<Option<Vec<UserPlaylistBrief>>>),
    AddSongToPlaylist(u64, String, u64, SongInfo),
    RemoveSongFromUserPlaylist(u64, SongInfo, ActionCallback<bool>),
    CreatePlaylist(
        String,
        bool,
        Option<SongInfo>,
        ActionCallback<Option<UserPlaylistBrief>>,
    ),
    RenamePlaylist(u64, String, ActionCallback<bool>),
    DeletePlaylist(u64, String),
    RefreshMySonglistPage,
    RemoveFromPlayList(SongInfo),

    // page routing
    ToTopPicksPage,
    ToAllAlbumsPage,
    ToSongListPage(SongList),
    ToAlbumPage(SongList),
    ToRadioPage(SongList),
    ToSingerSongsPage(SingerInfo),
    ToSingerByName(String),
    ToMyPageDailyRec,
    ToMyPageHeartbeat,
    ToMyPagePlayRecord,
    FetchPlayRecord(
        crate::ncmapi::PlayRecordType,
        ActionCallback<Option<(Vec<crate::ncmapi::PlayRecordItem>, Vec<bool>)>>,
    ),
    ToMyPageRadio,
    ToMyPageCloudDisk,
    ToMyPageAlbums,
    ToMyPageSonglist,
    PageBack,

    // gst
    GstDurationChanged(u64),
    GstStateChanged(gstreamer_play::PlayState),
    GstVolumeChanged(f64),
    GstCacheDownloadComplete(String),
    ScaleSeekUpdate(u64),
    ScaleValueUpdate,
    SeekTo(u64),

    InitMpris(MprisController),

    Quit,

    // system tray
    UpdateTrayPlaying(bool),
    UpdateTraySongTitle(String, String, u64),
    ShowMainWindow,
    ShowPlayerBar,
}

mod imp {

    use std::sync::{Arc, RwLock};

    use super::*;

    pub struct NeteaseCloudMusicGtk4Application {
        pub window: OnceCell<WeakRef<NeteaseCloudMusicGtk4Window>>,
        pub sender: Sender<Action>,
        pub receiver: RefCell<Option<Receiver<Action>>>,
        pub unikey: Arc<RwLock<String>>,
        pub ncmapi: RefCell<Option<NcmClient>>,
        pub download_tx: OnceCell<Sender<(String, PathBuf, u16, u16, bool)>>,
        pub download_waiters: RefCell<HashMap<PathBuf, Vec<ActionCallback<()>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for NeteaseCloudMusicGtk4Application {
        const NAME: &'static str = "NeteaseCloudMusicGtk4Application";
        type Type = super::NeteaseCloudMusicGtk4Application;
        type ParentType = adw::Application;
        fn new() -> Self {
            let (sender, r) = unbounded();
            let receiver = RefCell::new(Some(r));
            let window = OnceCell::new();
            let unikey = Arc::new(RwLock::new(String::new()));
            let ncmapi = RefCell::new(None);
            let download_tx = OnceCell::new();
            let download_waiters = RefCell::new(HashMap::new());

            Self {
                window,
                sender,
                receiver,
                unikey,
                ncmapi,
                download_tx,
                download_waiters,
            }
        }
    }

    impl ObjectImpl for NeteaseCloudMusicGtk4Application {
        fn constructed(&self) {
            let obj = self.obj();
            self.parent_constructed();

            obj.setup_gactions();
            obj.setup_cache_clear();
            obj.set_accels_for_action("app.quit", &["<primary>q"]);
            obj.set_accels_for_action("win.search-button", &["<primary>f", "slash"]);
            obj.set_accels_for_action("win.global-search", &["<primary>k", "<primary><shift>f"]);
            obj.set_accels_for_action("win.back-button", &["<primary>BackSpace", "Escape"]);
            obj.set_accels_for_action("win.seek-forward", &["<primary>Right"]);
            obj.set_accels_for_action("win.seek-backward", &["<primary>Left"]);
            obj.set_accels_for_action("win.volume-up", &["<primary>Up"]);
            obj.set_accels_for_action("win.volume-down", &["<primary>Down"]);
            obj.set_accels_for_action("win.toggle-mute", &["<primary>m"]);
            obj.set_accels_for_action("win.toggle-like", &["<primary>l"]);
            obj.set_accels_for_action("win.toggle-playlist", &["<primary>p"]);
            obj.set_accels_for_action("win.toggle-mini-player", &["<primary><shift>m"]);
        }
    }

    impl ApplicationImpl for NeteaseCloudMusicGtk4Application {
        // We connect to the activate callback to create a window when the application
        // has been launched. Additionally, this callback notifies us when the user
        // tries to launch a "second instance" of the application. When they try
        // to do that, we'll just present any existing window.
        fn activate(&self) {
            let obj = self.obj();
            let app = obj
                .downcast_ref::<super::NeteaseCloudMusicGtk4Application>()
                .unwrap();

            if let Some(weak_window) = self.window.get() {
                weak_window.upgrade().unwrap().present();
                return;
            }

            let window = app.create_window();
            let _ = self.window.set(window.downgrade());

            // Setup action channel
            let receiver = self.receiver.borrow_mut().take().unwrap();
            MAINCONTEXT.spawn_local_with_priority(
                Priority::HIGH,
                clone!(
                    #[strong]
                    app,
                    async move {
                        while let Ok(action) = receiver.recv().await {
                            app.process_action(action);
                        }
                    }
                ),
            );

            // Ask the window manager/compositor to present the window
            window.present();
        }
    }

    impl GtkApplicationImpl for NeteaseCloudMusicGtk4Application {}
    impl AdwApplicationImpl for NeteaseCloudMusicGtk4Application {}
}

glib::wrapper! {
    pub struct NeteaseCloudMusicGtk4Application(ObjectSubclass<imp::NeteaseCloudMusicGtk4Application>)
        @extends gio::Application, gtk::Application, adw::Application,
        @implements gio::ActionGroup, gio::ActionMap;
}

impl NeteaseCloudMusicGtk4Application {
    pub fn new(application_id: &str, flags: &gio::ApplicationFlags) -> Self {
        glib::Object::builder()
            .property("application-id", application_id)
            .property("flags", flags)
            .build()
    }

    fn create_window(&self) -> NeteaseCloudMusicGtk4Window {
        let imp = self.imp();
        let window = NeteaseCloudMusicGtk4Window::new(&self.clone(), imp.sender.clone());

        window.present();
        window
    }

    pub fn graceful_quit(&self) {
        let pending_scrobble = if let Some(window) = self.imp().window.get().and_then(WeakRef::upgrade) {
            if window.imp().graceful_quitting.replace(true) {
                return;
            }
            window.imp().player_controls.save_current_state();
            let rec = if window.is_logined() && window.settings().boolean("scrobble-history") {
                window.imp().player_controls.flush_scrobble(false)
            } else {
                None
            };
            window.imp().player_controls.stop_for_quit();
            window.imp().tray_handle.borrow_mut().stop();
            window.close_mini_player_for_quit();
            window.set_visible(false);
            rec
        } else {
            None
        };

        if let Some(rec) = pending_scrobble {
            if let Some(ncmapi) = self.imp().ncmapi.borrow().clone() {
                let app = self.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::HIGH, async move {
                    if let Err(err) = ncmapi
                        .scrobble_with_timeout(rec.song_id, rec.source_id, rec.played_secs, 2)
                        .await
                    {
                        warn!("退出前补报听歌记录失败: {:?}", err);
                    }
                    app.quit();
                });
                return;
            }
        }
        self.quit();
    }

    fn enqueue_image_download(
        &self,
        url: String,
        path: PathBuf,
        width: u16,
        height: u16,
        force: bool,
        callback: Option<ActionCallback<()>>,
    ) {
        const IMAGE_DOWNLOAD_CONCURRENCY: usize = 8;
        let imp = self.imp();

        let tx = imp.download_tx.get_or_init(|| {
            let (tx, rx) = unbounded::<(String, PathBuf, u16, u16, bool)>();
            for _ in 0..IMAGE_DOWNLOAD_CONCURRENCY {
                let rx = rx.clone();
                let app_weak = self.downgrade();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    while let Ok((url, path, w, h, force)) = rx.recv().await {
                        let Some(app) = app_weak.upgrade() else {
                            break;
                        };
                        let client = app.imp().ncmapi.borrow().clone();
                        let ok = if !force && path.exists() {
                            true
                        } else if let Some(ncmapi) = client {
                            let mut tmp_os = path.as_os_str().to_os_string();
                            tmp_os.push(".tmp");
                            let tmp_path = PathBuf::from(tmp_os);
                            let _ = std::fs::remove_file(&tmp_path);
                            let res = ncmapi
                                .client
                                .download_img(url.clone(), tmp_path.clone(), w, h)
                                .await;
                            let valid = res.is_ok()
                                && std::fs::metadata(&tmp_path)
                                    .map(|m| m.len() > 0)
                                    .unwrap_or(false);
                            if valid {
                                if std::fs::rename(&tmp_path, &path).is_ok() {
                                    write_cached_image_url(&path, &url);
                                    invalidate_image_caches(&path);
                                    true
                                } else {
                                    let _ = std::fs::remove_file(&tmp_path);
                                    false
                                }
                            } else {
                                let _ = std::fs::remove_file(&tmp_path);
                                false
                            }
                        } else {
                            false
                        };
                        if let Some(app) = app_weak.upgrade() {
                            let waiters = app
                                .imp()
                                .download_waiters
                                .borrow_mut()
                                .remove(&path)
                                .unwrap_or_default();
                            if ok {
                                for cb in waiters {
                                    cb(());
                                }
                            }
                        }
                    }
                });
            }
            tx
        });

        // 同一路径正在下载时直接合并回调，避免重复发起 HTTP 请求
        {
            let mut waiters_map = imp.download_waiters.borrow_mut();
            if let Some(list) = waiters_map.get_mut(&path) {
                if let Some(cb) = callback {
                    list.push(cb);
                }
                return;
            }
            let mut list = Vec::new();
            if let Some(cb) = callback {
                list.push(cb);
            }
            waiters_map.insert(path.clone(), list);
        }

        let _ = tx.try_send((url, path, width, height, force));
    }

    fn init_ncmapi(&self, cli: NcmClient) -> NcmClient {
        let window = self.imp().window.get().unwrap().upgrade().unwrap();
        let mut ncmapi = cli;
        let proxy_address = window.settings().string("proxy-address").to_string();
        if !proxy_address.is_empty() && ncmapi.set_proxy(proxy_address).is_err() {
            // do nothing
        }
        ncmapi
    }

    fn process_action(&self, action: Action) -> glib::ControlFlow {
        let imp = self.imp();
        if matches!(action, Action::Quit) {
            self.graceful_quit();
            return glib::ControlFlow::Continue;
        }
        // 使用弱引用升级获取主窗口，避免窗口 hide-on-close 到托盘后 active_window() 为 None 导致事件被静默丢弃
        let Some(window) = imp.window.get().and_then(WeakRef::upgrade) else {
            return glib::ControlFlow::Continue;
        };
        let ncmapi = {
            let ncmapi_opt = { imp.ncmapi.borrow().as_ref().cloned() };
            if let Some(ncmapi) = ncmapi_opt {
                ncmapi
            } else {
                let ncmapi = self.init_ncmapi(NcmClient::new());
                imp.ncmapi.replace(Some(ncmapi.clone()));
                ncmapi
            }
        };

        match action {
            Action::CheckLogin(user_menu, logined_cookie_jar) => {
                let sender = imp.sender.clone();
                let ncmapi = self.init_ncmapi(NcmClient::from_cookie_jar(logined_cookie_jar));
                let s = self.clone();

                MAINCONTEXT.spawn_local_with_priority(Priority::HIGH_IDLE, async move {
                    if !window.is_logined() {
                        match ncmapi.client.login_status().await {
                            Ok(login_info) => {
                                debug!("获取用户信息成功: {:?}", login_info);
                                window.set_uid(login_info.uid);

                                ncmapi.save_cookie_jar_to_file();
                                s.imp().ncmapi.replace(Some(ncmapi));

                                sender
                                    .send(Action::InitUserInfo(login_info.to_owned()))
                                    .await
                                    .unwrap();
                                sender
                                    .send(Action::SwitchUserMenuToUser(login_info, user_menu))
                                    .await
                                    .unwrap();
                                sender.send(Action::InitMyPage).await.unwrap();
                                sender
                                    .send(Action::AddToast(gettext("Login successful!")))
                                    .await
                                    .unwrap();
                            }
                            Err(err) => {
                                error!("获取用户信息失败！{:?}", err);
                                sender
                                    .send(Action::AddToast(gettext("Login failed!")))
                                    .await
                                    .unwrap();

                                s.imp().ncmapi.replace(None);
                                NcmClient::clean_cookie_file();
                            }
                        }
                    }
                });
            }
            Action::Logout => {
                let sender = imp.sender.clone();
                let s = self.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    ncmapi.client.logout().await;

                    s.imp().ncmapi.replace(None);
                    *FAVORITE_PLAYLIST_ID.lock().unwrap() = None;
                    *CREATED_PLAYLISTS_CACHE.lock().unwrap() = None;
                    NcmClient::clean_cookie_file();

                    window.logout();
                    window.switch_my_page_to_logout();
                    sender.send(Action::SwitchUserMenuToQr).await.unwrap();
                    sender
                        .send(Action::AddToast(gettext("Logout!")))
                        .await
                        .unwrap();
                });
            }
            Action::InitUserInfo(login_info) => {
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.user_song_id_list(login_info.uid).await {
                        Ok(song_ids) => {
                            window.set_user_like_songs(&song_ids);
                        }
                        Err(err) => error!("{:?}", err),
                    }
                });
            }
            Action::TryUpdateQrCode => {
                if !window.is_logined() && window.is_user_menu_active(UserMenuChild::Qr) {
                    let sender = imp.sender.clone();
                    MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                        if let Ok((path, unikey)) = ncmapi.create_qrcode().await {
                            sender.send(Action::SetQrImage(path)).await.unwrap();
                            sender.send(Action::CheckQrTimeout(unikey)).await.unwrap();
                        }
                    });
                }
            }
            Action::SetQrImage(path) => {
                window.set_user_qrimage(path);
            }
            Action::CheckQrTimeout(unikey) => {
                if let Ok(key) = imp.unikey.read() {
                    if unikey != *key {
                        let sender = imp.sender.clone();
                        sender
                            .send_blocking(Action::CheckQrTimeoutCb(unikey))
                            .unwrap();
                    }
                }
            }
            Action::CheckQrTimeoutCb(unikey) => {
                debug!("检查登录二维码状态，unikey={}", unikey);
                {
                    let mut key = imp.unikey.write().unwrap();
                    *key = unikey.clone();
                }
                let sender = imp.sender.clone();
                let key = imp.unikey.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let mut send_toast = true;
                    loop {
                        {
                            let key = key.read().unwrap();
                            if *key != unikey {
                                warn!("unikey 已失效，unikey={}", unikey);
                                break;
                            }
                        }
                        match  ncmapi.client.login_qr_check(unikey.to_owned()).await {
                            Ok(msg) => {
                                match msg.code {
                                    // 已过期
                                    800 => {
                                        debug!("二维码已过期，unikey={}", unikey);
                                        sender.send(Action::SetQrImageTimeout).await.unwrap();
                                        break;
                                    }
                                    // 等待扫码
                                    801 => {
                                        debug!("等待扫码，unikey={}", unikey);
                                    },
                                    // 等待确认
                                    802 => {
                                        debug!("等待app端确认，unikey={}", unikey);
                                        if send_toast {
                                            sender
                                                .send(Action::AddToast(gettext("Have scanned the QR code, waiting for confirmation!")))
                                                .await.unwrap();
                                            send_toast = false;
                                        }
                                    }
                                    // 登录成功
                                    803 => {
                                        debug!("扫码登录成功，unikey={}", unikey);
                                        let cookie_jar = ncmapi.client.cookie_jar().cloned().unwrap_or_else(|| {
                                            error!("No login cookie found");
                                            CookieJar::new()
                                        });
                                        sender.send(Action::CheckLogin(UserMenuChild::Qr, cookie_jar)).await.unwrap();
                                        break;
                                    }
                                    _ => break,
                                }
                            },
                            Err(err) => error!("{:?}", err),
                        }
                        timeout_future_seconds(1).await;
                    }
                });
            }
            Action::SetQrImageTimeout => {
                window.set_user_qrimage_timeout();
            }
            Action::SwitchUserMenuToPhone => {
                window.switch_user_menu_to_phone();
            }
            Action::SwitchUserMenuToQr => {
                window.switch_user_menu_to_qr();
            }
            Action::GetCaptcha(ctcode, phone) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.captcha(ctcode, phone).await {
                        Ok(..) => {
                            debug!("发送获取验证码请求...");
                            sender
                            .send(Action::AddToast(gettext(
                                "Please pay attention to check the cell phone verification code!",
                            )))
                            .await.unwrap();
                        }
                        Err(err) => {
                            warn!("获取验证码失败! {:?}", err);
                            sender
                                .send(Action::AddToast(gettext(
                                    "Failed to get verification code!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::CaptchaLogin(ctcode, phone, captcha) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    debug!("使用验证码登录：{}", captcha);
                    if let Ok(_login_info) =
                        ncmapi.client.login_cellphone(ctcode, phone, captcha).await
                    {
                        let cookie_jar = ncmapi.client.cookie_jar().cloned().unwrap_or_else(|| {
                            error!("No login cookie found");
                            CookieJar::new()
                        });
                        sender
                            .send(Action::CheckLogin(UserMenuChild::Phone, cookie_jar))
                            .await
                            .unwrap();
                    } else {
                        error!("登录失败！");
                        sender
                            .send(Action::AddToast(gettext("Login failed!")))
                            .await
                            .unwrap();
                    }
                });
            }
            Action::SwitchUserMenuToUser(login_info, menu) => {
                window.switch_user_menu_to_user(login_info.clone(), menu);
                let avatar_url = login_info.avatar_url;
                let mut path = CACHE.clone();
                path.push("avatar.jpg");
                window.set_avatar(avatar_url, path);
            }
            Action::AddToast(mes) => {
                window.add_toast(mes);
            }
            Action::InitCarousel => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.banners().await {
                        Ok(banners) => {
                            debug!("获取轮播信息: {:?}", banners);
                            for banner in banners {
                                window.add_carousel(banner);
                            }

                            // auto check login after banners
                            // https://github.com/Binaryify/NeteaseCloudMusicApi/issues/1217
                            if let Some(cookie_jar) = NcmClient::load_cookie_jar_from_file() {
                                sender
                                    .send(Action::CheckLogin(UserMenuChild::Qr, cookie_jar))
                                    .await
                                    .unwrap();
                            }
                        }
                        Err(err) => {
                            error!("获取首页轮播信息失败！{:?}", err);
                            timeout_future(Duration::from_millis(500)).await;
                            sender.send(Action::InitCarousel).await.unwrap();
                        }
                    }
                });
            }
            Action::InitTopPicks => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.top_song_list("全部", "hot", 0, 8).await {
                        Ok(song_list) => {
                            debug!("获取热门推荐信息：{:?}", song_list);
                            sender.send(Action::SetupTopPicks(song_list)).await.unwrap();
                        }
                        Err(err) => {
                            error!("获取热门推荐信息失败！{:?}", err);
                            timeout_future(Duration::from_millis(500)).await;
                            sender.send(Action::InitTopPicks).await.unwrap();
                        }
                    }
                });
            }
            Action::ToTopPicksPage => {
                let page = window.init_picks_songlist();
                window.page_new(&page, gettext("all top picks").as_str(), "ToTopPicksPage");
                let page = page.downgrade();

                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let res = window
                        .action_search(ncmapi, String::new(), SearchType::TopPicks, 0, 50)
                        .await;
                    if let Some(page) = page.upgrade() {
                        if let Some(SearchResult::SongLists(sls)) = res {
                            page.update_songlist(&sls);
                        } else {
                            page.set_property("loading", false);
                        }
                    }
                });
            }
            Action::DownloadImage(url, path, width, height, callback) => {
                self.enqueue_image_download(url, path, width, height, false, callback);
            }
            Action::RefreshImage(url, path, width, height, callback) => {
                self.enqueue_image_download(url, path, width, height, true, callback);
            }
            Action::SetupTopPicks(song_list) => {
                window.setup_top_picks(song_list);
            }
            Action::InitNewAlbums => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.new_albums("ALL", 0, 8).await {
                        Ok(song_list) => {
                            debug!("获取新碟上架信息：{:?}", song_list);
                            sender
                                .send(Action::SetupNewAlbums(song_list))
                                .await
                                .unwrap();
                        }
                        Err(err) => {
                            error!("获取新碟上架信息失败！{:?}", err);
                            timeout_future(Duration::from_millis(500)).await;
                            sender.send(Action::InitNewAlbums).await.unwrap();
                        }
                    }
                });
            }
            Action::ToAllAlbumsPage => {
                let page = window.init_all_albums();

                window.page_new(&page, gettext("all new albums").as_str(), "ToAllAlbumsPage");
                let page = page.downgrade();

                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let res = window
                        .action_search(ncmapi, String::new(), SearchType::AllAlbums, 0, 50)
                        .await;
                    if let Some(page) = page.upgrade() {
                        if let Some(SearchResult::SongLists(sls)) = res {
                            page.update_songlist(&sls);
                        } else {
                            page.set_property("loading", false);
                        }
                    }
                });
            }
            Action::SetupNewAlbums(song_list) => {
                window.setup_new_albums(song_list);
            }
            Action::BannerTo(banner) => {
                let sender = imp.sender.clone();
                match banner.target_type {
                    TargetType::Song => {
                        MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                            match ncmapi.client.songs_detail(&[banner.target_id]).await {
                                Ok(songs) => {
                                    debug!("获取轮播歌曲信息：{:?}", songs);
                                    if let Some(song) = songs.first() {
                                        sender.send(Action::AddPlay(song.clone())).await.unwrap();
                                    }
                                }
                                Err(err) => {
                                    error!("获取轮播歌曲信息失败！{:?}", err);
                                }
                            }
                        });
                    }
                    TargetType::Album => {
                        MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                            match ncmapi.client.album(banner.target_id).await {
                                Ok(album) => {
                                    debug!("获取轮播专辑信息：{:?}", album);
                                    let page = window.init_songlist_page(
                                        &SongList {
                                            id: album.id,
                                            name: album.name.to_owned(),
                                            cover_img_url: album.pic_url.to_owned(),
                                            author: album.artist_name.to_owned(),
                                            special_type: 0,
                                        },
                                        true,
                                    );
                                    window.page_new(&page, &album.name, "Album");
                                    let page = page.downgrade();
                                    let detal_dynamic_as =
                                        ncmapi.client.album_detail_dynamic(album.id);
                                    let dy = detal_dynamic_as.await.unwrap_or_else(|err| {
                                        error!("{:?}", err);
                                        AlbumDetailDynamic::default()
                                    });
                                    let detail = SongListDetail::Album(album, dy);
                                    if let Some(page) = page.upgrade() {
                                        window.update_songlist_page(page, &detail);
                                    }
                                }
                                Err(err) => {
                                    error!("获取轮播专辑信息失败！{:?}", err);
                                }
                            }
                        });
                    }
                    TargetType::Unknown => (),
                }
            }
            Action::AddPlay(song_info) => {
                exit_personal_fm(&window);
                window.add_play(song_info.clone());
                let sender = imp.sender.clone();
                sender.send_blocking(Action::Play(song_info)).unwrap();
            }
            Action::AddPlayNext(song_info) => {
                let name = song_info.name.clone();
                let should_play = window.add_play_next(song_info.clone());
                let sender = imp.sender.clone();
                if should_play {
                    sender.send_blocking(Action::Play(song_info)).unwrap();
                } else {
                    sender
                        .send_blocking(Action::AddToast(gettext_f(
                            "Added [{name}] to play next",
                            &[("name", &name)],
                        )))
                        .unwrap();
                }
            }
            Action::PlayFromList(sis, song_info) => {
                exit_personal_fm(&window);
                window.play_from_list(sis, song_info);
            }
            Action::PlayNextSong => {
                window.play_next();
            }
            Action::PlayPreviousSong => {
                window.play_prev();
            }
            Action::TrackEndOfStream => {
                if let Some(rec) = window.imp().player_controls.flush_scrobble(true) {
                    let _ = imp.sender.send_blocking(Action::Scrobble(
                        rec.song_id,
                        rec.source_id,
                        rec.played_secs,
                    ));
                }
                window.play_next();
            }
            Action::ScrobbleStart(song_id, source_id) => {
                if window.is_logined() && window.settings().boolean("scrobble-history") {
                    MAINCONTEXT.spawn_local_with_priority(Priority::LOW, async move {
                        if let Err(err) = ncmapi.scrobble_start(song_id, source_id).await {
                            warn!("开播记录上报失败: {:?}", err);
                        }
                    });
                }
            }
            Action::Scrobble(song_id, source_id, played_secs) => {
                if window.is_logined() && window.settings().boolean("scrobble-history") {
                    MAINCONTEXT.spawn_local_with_priority(Priority::LOW, async move {
                        if let Err(err) = ncmapi.scrobble(song_id, source_id, played_secs).await {
                            warn!("听歌记录上报失败: {:?}", err);
                        }
                    });
                }
            }
            Action::Play(song_info) => {
                let sender = imp.sender.clone();
                let music_rate = song_info
                    .quality
                    .selected
                    .map(NcmClient::get_quality_index)
                    .unwrap_or_else(|| window.settings().uint("music-rate"));
                let path = crate::path::get_music_cache_path(song_info.id, music_rate);

                if !path.exists() {
                    MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                        if song_info.song_url.is_empty() {
                            if let Ok(song_url) =
                                ncmapi.songs_url(&[song_info.id], music_rate).await
                            {
                                debug!("获取歌曲播放链接: {:?}", song_url);
                                if let Some(song_url) = song_url.first() {
                                    let mut song_info = song_info;
                                    song_info.song_url = song_url.url.to_owned();
                                    song_info.quality.actual = Some(song_url.quality);
                                    if !song_info.quality.available.contains(&song_url.quality) {
                                        song_info.quality.available.push(song_url.quality);
                                    }
                                    if song_info.quality.selected.is_none() {
                                        song_info.quality.selected = Some(song_url.quality);
                                    }
                                    sender.send(Action::PlayStart(song_info)).await.unwrap();
                                } else {
                                    error!("获取歌曲播放链接失败: {:?}", &[song_info.id]);
                                    sender
                                        .send(Action::AddToast(gettext_f(
                                            "Get [{name}] Playback link failed!",
                                            &[("name", &song_info.name)],
                                        )))
                                        .await
                                        .unwrap();
                                    timeout_future_seconds(2).await;
                                    sender.send(Action::PlayNextSong).await.unwrap();
                                }
                            } else {
                                error!("获取歌曲播放链接失败: {:?}", &[song_info.id]);
                                sender
                                    .send(Action::AddToast(gettext_f(
                                        "Get [{name}] Playback link failed!",
                                        &[("name", &song_info.name)],
                                    )))
                                    .await
                                    .unwrap();
                                timeout_future_seconds(2).await;
                                sender.send(Action::PlayNextSong).await.unwrap();
                            }
                        } else {
                            sender.send(Action::PlayStart(song_info)).await.unwrap();
                        }
                    });
                } else {
                    let mut song_info = SongInfo {
                        song_url: format!("file://{}", path.to_str().unwrap().to_owned()),
                        ..song_info
                    };
                    if song_info.quality.actual.is_none() {
                        song_info.quality.actual = Some(NcmClient::get_quality(music_rate));
                    }
                    sender.send_blocking(Action::PlayStart(song_info)).unwrap();
                }
            }
            Action::PlayStart(song_info) => {
                debug!("播放歌曲: {:?}", song_info);

                let sender = imp.sender.clone();
                sender
                    .send_blocking(Action::UpdateTraySongTitle(
                        song_info.name.clone(),
                        song_info.singer.clone(),
                        song_info.album_id,
                    ))
                    .unwrap();
                sender
                    .send_blocking(Action::UpdateTrayPlaying(true))
                    .unwrap();

                window.play(song_info.clone());

                // 切歌时，若开启了桌面歌词或正停留在歌词页，则自动拉取新歌曲歌词
                if window.settings().boolean("desktop-lyrics")
                    || window.page_cur_playlist_lyrics_page()
                {
                    sender
                        .send_blocking(Action::UpdateLyrics(song_info, 0))
                        .unwrap();
                }
            }
            Action::ToSongListPage(songlist) => {
                let page = window.init_songlist_page(&songlist, false);
                window.page_new(&page, &songlist.name, "ToSongListPage");
                let page = page.downgrade();

                let sender = imp.sender.clone();
                let uid = window.get_uid();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let detal_dynamic_as = ncmapi.client.songlist_detail_dynamic(songlist.id);
                    // 判断是否为用户自建可管理歌单（排除 special_type == 5 的「我喜欢的音乐」）
                    let owned_editable = if uid > 0 && songlist.special_type != 5 {
                        let cached = {
                            CREATED_PLAYLISTS_CACHE
                                .lock()
                                .unwrap()
                                .as_ref()
                                .filter(|(cached_uid, _)| *cached_uid == uid)
                                .map(|(_, pls)| {
                                    pls.iter()
                                        .any(|p| p.id == songlist.id && p.special_type != 5)
                                })
                        };
                        match cached {
                            Some(v) => v,
                            None => match ncmapi.user_created_playlists(uid).await {
                                Ok(pls) => {
                                    let is_own = pls
                                        .iter()
                                        .any(|p| p.id == songlist.id && p.special_type != 5);
                                    *CREATED_PLAYLISTS_CACHE.lock().unwrap() = Some((uid, pls));
                                    is_own
                                }
                                Err(_) => false,
                            },
                        }
                    } else {
                        false
                    };
                    if let Some(page) = page.upgrade() {
                        page.set_owned_editable(owned_editable);
                    }
                    match ncmapi.client.song_list_detail(songlist.id).await {
                        Ok(detail) => {
                            debug!("获取歌单详情: {:?}", detail);
                            let dy = detal_dynamic_as.await.unwrap_or_else(|err| {
                                error!("{:?}", err);
                                PlayListDetailDynamic::default()
                            });
                            let detail = SongListDetail::PlayList(detail, dy);
                            if let Some(page) = page.upgrade() {
                                window.update_songlist_page(page, &detail);
                            }
                        }
                        Err(err) => {
                            error!("获取歌单详情失败: {:?}", err);
                            if let Some(page) = page.upgrade() {
                                page.set_property("loading", false);
                            }
                            sender
                                .send(Action::AddToast(gettext(
                                    "Failed to get song list details!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::PersistVolume(value) => {
                window.persist_volume(value);
            }
            Action::GetSongUrl(song_info) => {
                let sender = imp.sender.clone();
                let music_rate = song_info
                    .quality
                    .selected
                    .map(NcmClient::get_quality_index)
                    .unwrap_or_else(|| window.settings().uint("music-rate"));
                let path = crate::path::get_music_cache_path(song_info.id, music_rate);

                if !path.exists() {
                    MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                        if let Ok(song_url) = ncmapi.songs_url(&[song_info.id], music_rate).await {
                            debug!("获取歌曲播放链接: {:?}", song_url);
                            if let Some(song_url) = song_url.first() {
                                let mut song_info = song_info;
                                song_info.song_url = song_url.url.to_owned();
                                song_info.quality.actual = Some(song_url.quality);
                                if !song_info.quality.available.contains(&song_url.quality) {
                                    song_info.quality.available.push(song_url.quality);
                                }
                                if song_info.quality.selected.is_none() {
                                    song_info.quality.selected = Some(song_url.quality);
                                }
                                sender.send(Action::SetSongUrl(song_info)).await.unwrap();
                            }
                        }
                    });
                } else {
                    let song_info = SongInfo {
                        song_url: format!("file://{}", path.to_str().unwrap().to_owned()),
                        ..song_info
                    };
                    window.set_song_url(song_info);
                }
            }
            Action::SetSongUrl(song_info) => {
                window.set_song_url(song_info);
            }
            Action::ToAlbumPage(songlist) => {
                let page = window.init_songlist_page(&songlist, true);
                window.page_new(&page, &songlist.name, "ToAlbumPage");
                let page = page.downgrade();

                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let detal_dynamic_as = ncmapi.client.album_detail_dynamic(songlist.id);
                    match ncmapi.client.album(songlist.id).await {
                        Ok(detail) => {
                            debug!("获取专辑详情: {:?}", detail);
                            let dy = detal_dynamic_as.await.unwrap_or_else(|err| {
                                error!("{:?}", err);
                                AlbumDetailDynamic::default()
                            });
                            let detail = SongListDetail::Album(detail, dy);
                            if let Some(page) = page.upgrade() {
                                window.update_songlist_page(page, &detail);
                            }
                        }
                        Err(err) => {
                            error!("获取专辑详情失败: {:?}", err);
                            if let Some(page) = page.upgrade() {
                                page.set_property("loading", false);
                            }
                            sender
                                .send(Action::AddToast(gettext("Failed to get album details!")))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::ToRadioPage(songlist) => {
                let page = window.init_songlist_page(&songlist, true);
                window.page_new(&page, &songlist.name, "ToRadioPage");
                let page = page.downgrade();

                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.radio_program(songlist.id, 0, 1001).await {
                        Ok(detail) => {
                            debug!("获取电台详情: {:?}", detail);
                            let detail = SongListDetail::Radio(detail);
                            if let Some(page) = page.upgrade() {
                                window.update_songlist_page(page, &detail);
                            }
                        }
                        Err(err) => {
                            error!("获取电台详情失败: {:?}", err);
                            if let Some(page) = page.upgrade() {
                                page.set_property("loading", false);
                            }
                            sender
                                .send(Action::AddToast(gettext("Failed to get radio details!")))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::AddPlayList(sis, is_play) => {
                exit_personal_fm(&window);
                window.add_playlist(sis, is_play);
            }
            Action::PlayListStart => {
                window.playlist_start();
            }
            Action::TogglePlayPause => {
                window.toggle_play_pause();
            }
            Action::LikeSongList(id, is_like, callback) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    if ncmapi.client.song_list_like(is_like, id).await {
                        debug!("收藏/取消收藏歌单: {:?}", id);
                        if let Some(callback) = callback {
                            callback(());
                        }
                        sender
                            .send(Action::AddToast(if is_like {
                                gettext("Song list have been collected!")
                            } else {
                                gettext("Song list have been uncollected!")
                            }))
                            .await
                            .unwrap();
                    } else {
                        error!("收藏/取消收藏歌单失败: {:?}", id);
                        sender
                            .send(Action::AddToast(if is_like {
                                gettext("Failed to collect song list!")
                            } else {
                                gettext("Failed to uncollect song list!")
                            }))
                            .await
                            .unwrap();
                    }
                });
            }
            Action::LikeAlbum(id, is_like, callback) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    if ncmapi.client.album_like(is_like, id).await {
                        debug!("收藏/取消收藏专辑: {:?}", id);
                        if let Some(callback) = callback {
                            callback(());
                        }
                        sender
                            .send(Action::AddToast(if is_like {
                                gettext("Album have been collected!")
                            } else {
                                gettext("Album have been uncollected!")
                            }))
                            .await
                            .unwrap();
                    } else {
                        error!("收藏/取消收藏专辑失败: {:?}", id);
                        sender
                            .send(Action::AddToast(if is_like {
                                gettext("Failed to collect album!")
                            } else {
                                gettext("Failed to uncollect album!")
                            }))
                            .await
                            .unwrap();
                    }
                });
            }
            Action::LikeSong(id, is_like, callback) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    if ncmapi.client.like_v1(is_like, id).await {
                        debug!("收藏/取消收藏歌曲: {:?}", id);
                        window.set_like_song(id, is_like);
                        sender
                            .send(Action::AddToast(if is_like {
                                gettext("Songs have been collected!")
                            } else {
                                gettext("Songs have been uncollected!")
                            }))
                            .await
                            .unwrap();
                        if let Some(callback) = callback {
                            callback(());
                        }
                    } else {
                        error!("收藏/取消收藏歌曲失败: {:?}", id);
                        sender
                            .send(Action::AddToast(if is_like {
                                gettext("Failed to collect songs!")
                            } else {
                                gettext("Failed to uncollect songs!")
                            }))
                            .await
                            .unwrap();
                    }
                });
            }
            Action::Moved(si) => {
                exit_personal_fm(&window);
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    // toggle：已开启则直接关闭，不再拉取/追加
                    let is_active = { *HEARTBEAT_ACTIVE.lock().unwrap() };
                    if is_active {
                        *HEARTBEAT_ACTIVE.lock().unwrap() = false;
                        window.set_heartbeat_active(false);
                        sender
                            .send(Action::AddToast(gettext("Intelligent Mode Off")))
                            .await
                            .unwrap();
                        return;
                    }

                    let uid = window.get_uid();
                    if uid == 0 {
                        sender
                            .send(Action::AddToast(gettext("Please log in first!")))
                            .await
                            .unwrap();
                        return;
                    }

                    let playlist_id = match favorite_playlist_id(&ncmapi, uid).await {
                        Ok(pid) => pid,
                        Err(toast) => {
                            sender.send(Action::AddToast(gettext(toast))).await.unwrap();
                            return;
                        }
                    };

                    match ncmapi
                        .client
                        .playmode_intelligence_list(si.id, playlist_id)
                        .await
                    {
                        Ok(mut pl) => {
                            debug!("获取心动歌曲：{:?}", pl);
                            *HEARTBEAT_ACTIVE.lock().unwrap() = true;
                            window.set_heartbeat_active(true);
                            let mut pla = vec![si];
                            pla.append(&mut pl);
                            sender.send(Action::AddPlayList(pla, false)).await.unwrap();
                            sender
                                .send(Action::AddToast(gettext("Intelligent Mode")))
                                .await
                                .unwrap();
                        }
                        Err(err) => {
                            error!("获取心动歌曲 {} 失败! {:?}", si.name, err);
                            *HEARTBEAT_ACTIVE.lock().unwrap() = false;
                            window.set_heartbeat_active(false);
                            sender
                                .send(Action::AddToast(gettext("Intelligent mode failed!")))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::HeartbeatExtend(si, ext_mode) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    if !*HEARTBEAT_ACTIVE.lock().unwrap() {
                        return;
                    }
                    let uid = window.get_uid();
                    if uid == 0 {
                        return;
                    }
                    let playlist_id = match favorite_playlist_id(&ncmapi, uid).await {
                        Ok(pid) => pid,
                        Err(toast) => {
                            sender.send(Action::AddToast(gettext(toast))).await.unwrap();
                            return;
                        }
                    };
                    match ncmapi
                        .client
                        .playmode_intelligence_list(si.id, playlist_id)
                        .await
                    {
                        Ok(pl) => {
                            debug!("追加心动歌曲：{:?}", pl);
                            let mut new_list = pl;
                            let appended = window.append_playlist(&mut new_list);
                            if let Some(song) = appended.first() {
                                // 追加成功：自动播放追加的第一首并同步播放位置
                                window.sync_playlist_position(song.id);
                                sender.send(Action::Play(song.to_owned())).await.unwrap();
                            } else if ext_mode == HeartbeatExtendMode::ListLoop {
                                // 追加为空（全部重复）：列表循环恢复从头播放
                                playlist_restart(&window, &sender).await;
                            }
                        }
                        Err(err) => {
                            error!("获取心动歌曲失败! {:?}", err);
                            if ext_mode == HeartbeatExtendMode::ListLoop {
                                // 追加失败：列表循环恢复从头播放
                                playlist_restart(&window, &sender).await;
                            }
                        }
                    }
                });
            }
            Action::StartPersonalFm => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    if window.get_uid() == 0 {
                        sender
                            .send(Action::AddToast(gettext("Please log in first!")))
                            .await
                            .unwrap();
                        return;
                    }
                    match ncmapi.client.personal_fm().await {
                        Ok(songs) if !songs.is_empty() => {
                            debug!("获取私人 FM：{:?}", songs);
                            *HEARTBEAT_ACTIVE.lock().unwrap() = false;
                            window.set_heartbeat_active(false);
                            *PERSONAL_FM_ACTIVE.lock().unwrap() = true;
                            window.set_personal_fm_active(true);
                            window.add_playlist(songs, true);
                            sender
                                .send(Action::AddToast(gettext("Personal FM")))
                                .await
                                .unwrap();
                        }
                        Ok(_) => {
                            sender
                                .send(Action::AddToast(gettext("No playable songs found！")))
                                .await
                                .unwrap();
                        }
                        Err(err) => {
                            error!("获取私人 FM 失败: {:?}", err);
                            sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::PersonalFmExtend => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    if !*PERSONAL_FM_ACTIVE.lock().unwrap() || window.get_uid() == 0 {
                        return;
                    }
                    // 若首批全部与已有队列重复，最多再拉一次避免卡住
                    for attempt in 0..2 {
                        match ncmapi.client.personal_fm().await {
                            Ok(mut songs) if !songs.is_empty() => {
                                let fallback = songs.first().cloned();
                                let appended = window.append_playlist(&mut songs);
                                if let Some(first) = appended.first() {
                                    window.sync_playlist_position(first.id);
                                    sender.send(Action::Play(first.to_owned())).await.unwrap();
                                    return;
                                }
                                if attempt == 1 {
                                    // 两次仍全部重复则直接播返回的第一首
                                    if let Some(first) = fallback {
                                        window.sync_playlist_position(first.id);
                                        sender.send(Action::Play(first)).await.unwrap();
                                        return;
                                    }
                                }
                            }
                            Ok(_) => break,
                            Err(err) => {
                                error!("续推私人 FM 失败: {:?}", err);
                                break;
                            }
                        }
                    }
                    sender
                        .send(Action::AddToast(gettext(
                            "Request for interface failed, please try again!",
                        )))
                        .await
                        .unwrap();
                });
            }
            Action::FmTrash(song_info) => {
                let sender = imp.sender.clone();
                let song_name = song_info.name.clone();
                let song_id = song_info.id;
                // 先在本地立刻跳过并切到下一首/拉取新 FM，操作零延迟
                if let Some(next_song) = window.fm_trash_current(song_info) {
                    sender.send_blocking(Action::Play(next_song)).unwrap();
                } else {
                    sender.send_blocking(Action::PersonalFmExtend).unwrap();
                }
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let ok = ncmapi.client.fm_trash(song_id).await;
                    if ok {
                        sender
                            .send(Action::AddToast(gettext_f(
                                "Skipped [{name}]",
                                &[("name", &song_name)],
                            )))
                            .await
                            .unwrap();
                    } else {
                        warn!("fm_trash 上报失败: song_id={}", song_id);
                    }
                });
            }
            Action::GetToplist => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.toplist().await {
                        Ok(toplist) => {
                            debug!("获取排行榜: {:?}", toplist);
                            sender.send(Action::InitTopList(toplist)).await.unwrap();
                        }
                        Err(err) => {
                            error!("获取排行榜失败! {:?}", err);
                            timeout_future(Duration::from_millis(500)).await;
                            sender.send(Action::GetToplist).await.unwrap();
                        }
                    }
                });
            }
            Action::GetToplistSongsList(id) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.song_list_detail(id).await {
                        Ok(detail) => {
                            debug!("获取榜单 {} 详情：{:?}", id, detail);
                            sender
                                .send(Action::UpdateTopList(detail.songs))
                                .await
                                .unwrap();
                        }
                        Err(err) => {
                            error!("获取榜单 {} 失败! {:?}", id, err);
                            sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::InitTopList(toplist) => {
                window.init_toplist(toplist);
            }
            Action::UpdateTopList(sis) => {
                window.update_toplist(sis);
            }
            Action::Search(text, search_type, offset, limit, callback) => {
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let res = window
                        .action_search(ncmapi, text, search_type, offset, limit)
                        .await;
                    if let Some(res) = res {
                        callback(res);
                    }
                });
            }
            Action::ToSingerSongsPage(singer) => {
                let title = &singer.name;
                let page = window.init_singer_songs_page(&singer);
                window.page_new(&page, title, "ToSingerSongsPage");
                let page = page.downgrade();

                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let res = match ncmapi.client.singer_all_songs(singer.id, "hot", 0, 50).await {
                        Ok(sis) if !sis.is_empty() => Ok(sis),
                        _ => ncmapi.client.singer_songs(singer.id).await,
                    };
                    match res {
                        Ok(mut sis) => {
                            ncmapi.enrich_song_covers(&mut sis).await;
                            debug!("获取歌手单曲：{:?}", sis);
                            if let Some(page) = page.upgrade() {
                                window.update_search_song_page(page, sis);
                            }
                        }
                        Err(err) => {
                            error!("{:?}", err);
                            if let Some(p) = page.upgrade() {
                                p.set_property("loading", false);
                            }
                            sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::ToSingerByName(name) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.search_singer(name.clone(), 0, 10).await {
                        Ok(singers) if !singers.is_empty() => {
                            // 若精确匹配歌手名或仅返回唯一候选，直接进入歌手作品页；否则展示歌手搜索结果页
                            let exact = singers
                                .iter()
                                .find(|s| s.name.eq_ignore_ascii_case(&name))
                                .cloned();
                            if let Some(singer) = exact.or_else(|| {
                                if singers.len() == 1 {
                                    singers.first().cloned()
                                } else {
                                    None
                                }
                            }) {
                                sender
                                    .send(Action::ToSingerSongsPage(singer))
                                    .await
                                    .unwrap();
                            } else {
                                let page = window.init_search_singer_page(&name);
                                window.page_new(&page, &name, "ToSingerByName");
                                page.update_singer(singers);
                            }
                        }
                        Ok(_) => {
                            sender
                                .send(Action::AddToast(gettext("Artist not found!")))
                                .await
                                .unwrap();
                        }
                        Err(err) => {
                            error!("搜索歌手失败: {:?}", err);
                            sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::ToMyPageDailyRec => {
                let title = gettext("Daily Recommendation");
                let page = window.init_search_song_page(&title, SearchType::DailyRec);
                window.page_new(&page, &title, "ToMyPageDailyRec");
                let page = page.downgrade();

                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.recommend_songs().await {
                        Ok(sis) => {
                            debug!("获取每日推荐：{:?}", sis);
                            if let Some(page) = page.upgrade() {
                                window.update_search_song_page(page, sis);
                            }
                        }
                        Err(err) => {
                            error!("{:?}", err);
                            if let Some(p) = page.upgrade() {
                                p.set_property("loading", false);
                            }
                            sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::ToMyPageHeartbeat => {
                let title = gettext("Favorite Songs");
                let placeholder = SongList {
                    id: 0,
                    name: title.clone(),
                    cover_img_url: String::new(),
                    author: String::new(),
                    special_type: 5,
                };
                let page = window.init_songlist_page(&placeholder, false);
                window.page_new(&page, &title, "ToMyPageHeartbeat");
                let page = page.downgrade();

                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let uid = window.get_uid();
                    match ncmapi.client.user_song_list(uid, 0, 20).await {
                        Ok(sls) => {
                            debug!("获取心动歌单：{:?}", sls);
                            let fav = sls
                                .iter()
                                .find(|sl| sl.special_type == 5)
                                .or_else(|| sls.first())
                                .cloned();
                            if let Some(songlist) = fav {
                                if let Some(page) = page.upgrade() {
                                    page.init_songlist_info(&songlist, false, window.is_logined());
                                }
                                let dynamic_fut =
                                    ncmapi.client.songlist_detail_dynamic(songlist.id);
                                match ncmapi.client.song_list_detail(songlist.id).await {
                                    Ok(detail) => {
                                        let dy = dynamic_fut.await.unwrap_or_else(|err| {
                                            error!("{:?}", err);
                                            PlayListDetailDynamic::default()
                                        });
                                        let detail = SongListDetail::PlayList(detail, dy);
                                        if let Some(page) = page.upgrade() {
                                            window.update_songlist_page(page, &detail);
                                        }
                                    }
                                    Err(err) => {
                                        error!("{:?}", err);
                                        if let Some(p) = page.upgrade() {
                                            p.set_property("loading", false);
                                        }
                                        sender
                                            .send(Action::AddToast(gettext(
                                                "Failed to get song list details!",
                                            )))
                                            .await
                                            .unwrap();
                                    }
                                }
                            } else if let Some(p) = page.upgrade() {
                                p.set_property("loading", false);
                            }
                        }
                        Err(err) => {
                            error!("{:?}", err);
                            if let Some(p) = page.upgrade() {
                                p.set_property("loading", false);
                            }
                            sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::ToMyPagePlayRecord => {
                let title = gettext("Listening Ranking");
                let page = window.init_play_record_page();
                window.page_new(&page, &title, "ToMyPagePlayRecord");
                page.load_record(crate::ncmapi::PlayRecordType::Week, false);
            }
            Action::FetchPlayRecord(record_type, callback) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let uid = window.get_uid();
                    match ncmapi.user_play_record(uid, record_type).await {
                        Ok(items) => {
                            let sis: Vec<SongInfo> =
                                items.iter().map(|it| it.song.clone()).collect();
                            let likes = window.get_song_likes(&sis);
                            callback(Some((items, likes)));
                        }
                        Err(err) => {
                            error!("获取听歌排行失败: {:?}", err);
                            callback(None);
                            sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::ToMyPageCloudDisk => {
                let title = gettext("Cloud Music");
                let page = window.init_search_song_page(&title, SearchType::CloudDisk);
                window.page_new(&page, &title, "ToMyPageCloudDisk");
                let page = page.downgrade();

                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.user_cloud_disk().await {
                        Ok(mut sis) => {
                            ncmapi.enrich_song_covers(&mut sis).await;
                            debug!("获取云盘音乐：{:?}", sis);
                            if let Some(page) = page.upgrade() {
                                window.update_search_song_page(page, sis);
                            }
                        }
                        Err(err) => {
                            error!("{:?}", err);
                            if let Some(p) = page.upgrade() {
                                p.set_property("loading", false);
                            }
                            sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await
                                .unwrap();
                        }
                    }
                });
            }
            Action::ToMyPageRadio => {
                let title = gettext("My Radio");
                let page = window.init_search_songlist_page(&title, SearchType::Radio);
                window.page_new(&page, &title, "ToMyPageRadio");
                let page = page.downgrade();

                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let res = window
                        .action_search(ncmapi, String::new(), SearchType::Radio, 0, 1001)
                        .await;
                    if let Some(page) = page.upgrade() {
                        if let Some(SearchResult::SongLists(sls)) = res {
                            page.update_songlist(&sls);
                        } else {
                            page.set_property("loading", false);
                        }
                    }
                });
            }
            Action::ToMyPageAlbums => {
                let title = gettext("Favorite Album");
                let page = window.init_search_songlist_page(&title, SearchType::LikeAlbums);
                window.page_new(&page, &title, "ToMyPageAlbums");
                let page = page.downgrade();

                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let res = window
                        .action_search(ncmapi, String::new(), SearchType::LikeAlbums, 0, 50)
                        .await;
                    if let Some(page) = page.upgrade() {
                        if let Some(SearchResult::SongLists(sls)) = res {
                            page.update_songlist(&sls);
                        } else {
                            page.set_property("loading", false);
                        }
                    }
                });
            }
            Action::ToMyPageSonglist => {
                let title = gettext("Favorite Song List");
                let page = window.init_search_songlist_page(&title, SearchType::LikeSongList);
                window.register_my_songlist_page(&page);
                window.page_new(&page, &title, "ToMyPageSonglist");
                let page = page.downgrade();

                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let res = window
                        .action_search(ncmapi, String::new(), SearchType::LikeSongList, 0, 1001)
                        .await;
                    if let Some(page) = page.upgrade() {
                        if let Some(SearchResult::SongLists(sls)) = res {
                            let rest: Vec<_> =
                                sls.into_iter().filter(|sl| sl.special_type != 5).collect();
                            page.update_songlist(&rest);
                        } else {
                            page.set_property("loading", false);
                        }
                    }
                });
            }
            Action::RefreshMySonglistPage => {
                if let Some(page) = window.get_my_songlist_page() {
                    let title = gettext("Favorite Song List");
                    page.init_page(&title, SearchType::LikeSongList);
                    let page = page.downgrade();
                    MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                        let res = window
                            .action_search(
                                ncmapi,
                                String::new(),
                                SearchType::LikeSongList,
                                0,
                                1001,
                            )
                            .await;
                        if let Some(page) = page.upgrade() {
                            if let Some(SearchResult::SongLists(sls)) = res {
                                let rest: Vec<_> = sls
                                    .into_iter()
                                    .filter(|sl| sl.special_type != 5)
                                    .collect();
                                page.update_songlist(&rest);
                            } else {
                                page.set_property("loading", false);
                            }
                        }
                    });
                }
            }
            Action::InitMyPage => {
                window.switch_my_page_to_login();
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.client.recommend_resource().await {
                        Ok(sls) => {
                            debug!("获取推荐歌单：{:?}", sls);
                            sender
                                .send(Action::InitMyPageRecSongList(sls))
                                .await
                                .unwrap();
                        }
                        Err(err) => {
                            error!("{:?}", err);
                            sender.send(Action::InitMyPage).await.unwrap();
                        }
                    }
                });
            }
            Action::InitMyPageRecSongList(sls) => {
                window.init_my_page(sls);
            }
            Action::ToPlayListLyricsPage(sis, si) => {
                let sender = imp.sender.clone();
                if !window.page_cur_playlist_lyrics_page() {
                    window.init_playlist_lyrics_page(sis, si.to_owned());
                    if si.id != 0 && window.lyrics_loaded_song_id() != si.id {
                        sender.send_blocking(Action::UpdateLyrics(si, 0)).unwrap();
                    }
                } else {
                    sender.send_blocking(Action::PageBack).unwrap();
                }
            }
            Action::UpdateLyrics(si, time) => {
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    if time == 0 {
                        let song_id = si.id;
                        // 当新曲目播放时，写入歌词内容
                        window.set_lyrics_loaded_song_id(0);
                        window.update_lyrics_text(&gettext("Loading lyrics..."));
                        match ncmapi.get_lyrics(si).await {
                            Ok(lrc) => {
                                // 防止快速切歌时旧歌曲的异步请求覆盖新歌曲歌词
                                if window.current_song_id() == 0
                                    || window.current_song_id() == song_id
                                {
                                    debug!("获取歌词：{:?}", lrc);
                                    if lrc.is_empty() {
                                        window.update_lyrics_text(&gettext("No lyrics found!"));
                                    } else {
                                        window.update_lyrics(lrc);
                                    }
                                    window.set_lyrics_loaded_song_id(song_id);
                                }
                            }
                            Err(e) => {
                                debug!("{}", e);
                                if window.current_song_id() == 0
                                    || window.current_song_id() == song_id
                                {
                                    window.update_lyrics_text(&gettext("No lyrics found!"));
                                }
                            }
                        }
                    }
                    // 更新歌词高亮位置
                    window.update_lyrics_timestamp(time);
                });
            }
            Action::FetchSongComments(song_id, offset, callback) => {
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.song_comments(song_id, offset, 20).await {
                        Ok(page) => callback(Some(page)),
                        Err(err) => {
                            error!("获取歌曲评论失败 (song_id={}): {:?}", song_id, err);
                            callback(None);
                        }
                    }
                });
            }
            Action::ShowAddToPlaylist(song) => {
                if window.get_uid() == 0 {
                    let _ = imp
                        .sender
                        .send_blocking(Action::AddToast(gettext("Please log in first!")));
                } else {
                    window.show_add_to_playlist_dialog(song);
                }
            }
            Action::FetchUserCreatedPlaylists(force_refresh, callback) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    let uid = window.get_uid();
                    if uid == 0 {
                        callback(None);
                        return;
                    }
                    if !force_refresh {
                        if let Some((cached_uid, pls)) =
                            CREATED_PLAYLISTS_CACHE.lock().unwrap().as_ref()
                        {
                            if *cached_uid == uid {
                                callback(Some(pls.clone()));
                                return;
                            }
                        }
                    }
                    match ncmapi.user_created_playlists(uid).await {
                        Ok(pls) => {
                            *CREATED_PLAYLISTS_CACHE.lock().unwrap() = Some((uid, pls.clone()));
                            callback(Some(pls));
                        }
                        Err(err) => {
                            error!("获取用户自建歌单失败: {:?}", err);
                            callback(None);
                            let _ = sender
                                .send(Action::AddToast(gettext(
                                    "Request for interface failed, please try again!",
                                )))
                                .await;
                        }
                    }
                });
            }
            Action::AddSongToPlaylist(playlist_id, playlist_name, special_type, song) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.playlist_add_tracks(playlist_id, &[song.id]).await {
                        Ok(PlaylistTrackOpResult::Added) => {
                            if let Some((_, pls)) =
                                CREATED_PLAYLISTS_CACHE.lock().unwrap().as_mut()
                            {
                                if let Some(pl) = pls.iter_mut().find(|p| p.id == playlist_id) {
                                    pl.track_count = pl.track_count.saturating_add(1);
                                }
                            }
                            if special_type == 5 {
                                window.set_like_song(song.id, true);
                            }
                            let _ = sender
                                .send(Action::AddToast(gettext_f(
                                    "Added to [{name}]",
                                    &[("name", &playlist_name)],
                                )))
                                .await;
                        }
                        Ok(PlaylistTrackOpResult::AlreadyExists) => {
                            if special_type == 5 {
                                window.set_like_song(song.id, true);
                            }
                            let _ = sender
                                .send(Action::AddToast(gettext_f(
                                    "Already in [{name}]",
                                    &[("name", &playlist_name)],
                                )))
                                .await;
                        }
                        Err(err) => {
                            error!(
                                "添加歌曲到歌单失败 (pid={}, song_id={}): {:?}",
                                playlist_id, song.id, err
                            );
                            let _ = sender
                                .send(Action::AddToast(gettext(
                                    "Failed to add song to playlist",
                                )))
                                .await;
                        }
                    }
                });
            }
            Action::RemoveSongFromUserPlaylist(playlist_id, song, callback) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.playlist_remove_tracks(playlist_id, &[song.id]).await {
                        Ok(_) => {
                            if let Some((_, pls)) =
                                CREATED_PLAYLISTS_CACHE.lock().unwrap().as_mut()
                            {
                                if let Some(pl) = pls.iter_mut().find(|p| p.id == playlist_id) {
                                    pl.track_count = pl.track_count.saturating_sub(1);
                                }
                            }
                            callback(true);
                            let _ = sender
                                .send(Action::AddToast(gettext_f(
                                    "Removed [{name}] from playlist",
                                    &[("name", &song.name)],
                                )))
                                .await;
                        }
                        Err(err) => {
                            error!(
                                "从歌单移除歌曲失败 (pid={}, song_id={}): {:?}",
                                playlist_id, song.id, err
                            );
                            callback(false);
                            let _ = sender
                                .send(Action::AddToast(gettext(
                                    "Failed to remove song from playlist",
                                )))
                                .await;
                        }
                    }
                });
            }
            Action::CreatePlaylist(name, is_private, auto_add_song, callback) => {
                let sender = imp.sender.clone();
                let uid = window.get_uid();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.playlist_create(&name, is_private).await {
                        Ok(mut brief) => {
                            let mut added_song = false;
                            if let Some(ref song) = auto_add_song {
                                if ncmapi
                                    .playlist_add_tracks(brief.id, &[song.id])
                                    .await
                                    .is_ok()
                                {
                                    brief.track_count = brief.track_count.saturating_add(1);
                                    added_song = true;
                                }
                            }
                            {
                                let mut cache = CREATED_PLAYLISTS_CACHE.lock().unwrap();
                                if let Some((cached_uid, pls)) = cache.as_mut() {
                                    if *cached_uid == uid {
                                        let insert_pos = pls
                                            .iter()
                                            .position(|p| p.special_type != 5)
                                            .unwrap_or(pls.len());
                                        pls.insert(insert_pos, brief.clone());
                                    }
                                }
                            }
                            let _ = sender.send(Action::RefreshMySonglistPage).await;
                            let toast = if added_song {
                                gettext_f(
                                    "Created [{name}] and added song",
                                    &[("name", &brief.name)],
                                )
                            } else {
                                gettext_f(
                                    "Created playlist [{name}]",
                                    &[("name", &brief.name)],
                                )
                            };
                            let _ = sender.send(Action::AddToast(toast)).await;
                            callback(Some(brief));
                        }
                        Err(err) => {
                            error!("新建歌单失败 (name={}): {:?}", name, err);
                            let _ = sender
                                .send(Action::AddToast(gettext("Failed to create playlist")))
                                .await;
                            callback(None);
                        }
                    }
                });
            }
            Action::RenamePlaylist(playlist_id, new_name, callback) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.playlist_rename(playlist_id, &new_name).await {
                        Ok(()) => {
                            if let Some((_, pls)) =
                                CREATED_PLAYLISTS_CACHE.lock().unwrap().as_mut()
                            {
                                if let Some(pl) = pls.iter_mut().find(|p| p.id == playlist_id) {
                                    pl.name = new_name.clone();
                                }
                            }
                            window.update_top_page_title(&new_name);
                            let _ = sender.send(Action::RefreshMySonglistPage).await;
                            let _ = sender
                                .send(Action::AddToast(gettext_f(
                                    "Renamed playlist to [{name}]",
                                    &[("name", &new_name)],
                                )))
                                .await;
                            callback(true);
                        }
                        Err(err) => {
                            error!("重命名歌单失败 (pid={}): {:?}", playlist_id, err);
                            let _ = sender
                                .send(Action::AddToast(gettext("Failed to rename playlist")))
                                .await;
                            callback(false);
                        }
                    }
                });
            }
            Action::DeletePlaylist(playlist_id, playlist_name) => {
                let sender = imp.sender.clone();
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    match ncmapi.playlist_delete(playlist_id).await {
                        Ok(()) => {
                            if let Some((_, pls)) =
                                CREATED_PLAYLISTS_CACHE.lock().unwrap().as_mut()
                            {
                                pls.retain(|p| p.id != playlist_id);
                            }
                            let _ = sender.send(Action::PageBack).await;
                            let _ = sender.send(Action::RefreshMySonglistPage).await;
                            let _ = sender
                                .send(Action::AddToast(gettext_f(
                                    "Deleted playlist [{name}]",
                                    &[("name", &playlist_name)],
                                )))
                                .await;
                        }
                        Err(err) => {
                            error!("删除歌单失败 (pid={}): {:?}", playlist_id, err);
                            let _ = sender
                                .send(Action::AddToast(gettext("Failed to delete playlist")))
                                .await;
                        }
                    }
                });
            }
            Action::RemoveFromPlayList(song_info) => {
                MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
                    window.remove_from_playlist(song_info);
                });
            }
            Action::GstDurationChanged(sec) => {
                window.gst_duration_changed(sec);
            }
            Action::GstStateChanged(state) => {
                window.gst_state_changed(state);
            }
            Action::GstVolumeChanged(volume) => {
                window.gst_volume_changed(volume);
            }
            Action::GstCacheDownloadComplete(loc) => {
                window.gst_cache_download_complete(loc);
            }
            Action::ScaleSeekUpdate(sec) => {
                window.scale_seek_update(sec);
            }
            Action::ScaleValueUpdate => {
                window.scale_value_update();
            }
            Action::SeekTo(usec) => {
                window.seek_to(usec);
            }

            Action::PageBack => {
                window.page_back();
            }
            Action::InitMpris(mpris) => {
                window.init_mpris(mpris);
            }
            Action::UpdateTrayPlaying(playing) => {
                window.update_tray_playing(playing);
            }
            Action::UpdateTraySongTitle(title, artist, album_id) => {
                window.update_tray_song_title(title, artist, album_id);
            }
            Action::ShowMainWindow => {
                window.exit_mini_player();
            }
            Action::ShowPlayerBar => {
                window.show_player_bar();
            }
            Action::Quit => unreachable!("quit is handled before window lookup"),
        }
        glib::ControlFlow::Continue
    }

    fn setup_gactions(&self) {
        let preferences_action = gio::SimpleAction::new("preferences", None);
        preferences_action.connect_activate(clone!(
            #[weak(rename_to = app)]
            self,
            move |_, _| {
                app.show_prefrerences();
            }
        ));
        self.add_action(&preferences_action);

        let quit_action = gio::SimpleAction::new("quit", None);
        quit_action.connect_activate(clone!(
            #[weak(rename_to = app)]
            self,
            move |_, _| {
                app.graceful_quit();
            }
        ));
        self.add_action(&quit_action);

        let about_action = gio::SimpleAction::new("about", None);
        about_action.connect_activate(clone!(
            #[weak(rename_to = app)]
            self,
            move |_, _| {
                app.show_about();
            }
        ));
        self.add_action(&about_action);
    }

    fn show_prefrerences(&self) {
        let Some(window) = self.imp().window.get().and_then(WeakRef::upgrade) else {
            return;
        };
        let preferences = NeteaseCloudMusicGtk4Preferences::new();
        preferences.set_sender(self.imp().sender.clone());
        preferences.refresh_cache_size();

        preferences.present(Some(&window));
    }

    fn show_about(&self) {
        let Some(window) = self.imp().window.get().and_then(WeakRef::upgrade) else {
            return;
        };
        let dialog = adw::AboutDialog::builder()
            .application_name(gettext(crate::APP_NAME))
            .application_icon(crate::APP_ID)
            .version(VERSION)
            .developer_name("gmg137")
            .developers(vec![
                "gmg137",
                "catsout",
                "fplust",
                "outloudvi",
                "CyrusYip",
                "Integral-Tech",
                "NOBLES5E",
                "atzlinux",
                "mokurin000",
                "onlymash",
                "An-n-ya",
                "MarvelousBlack",
                "langzime",
                "h0cheung",
                "weilinfox",
                "xyzhou-1",
                "liuyujielol",
                "heddxh",
                "fungaren",
                "xen0n",
                "arkuna23",
                "wngtk",
                "zyw271828",
            ])
            .website("https://github.com/gmg137/netease-cloud-music-gtk")
            .issue_url("https://github.com/gmg137/netease-cloud-music-gtk/issues")
            .license_type(gtk::License::Gpl30)
            .copyright("© 2025 gmg137")
            .build();

        dialog.present(Some(&window));
    }

    fn setup_cache_clear(&self) {
        let sender = self.imp().sender.clone();
        let settings = Settings::new(crate::APP_ID);
        let cache_clear = settings.uint("cache-clear");
        let flag = settings.boolean("cache-clear-flag");
        MAINCONTEXT.spawn_local_with_priority(Priority::LOW, async move {
            match cache_clear {
                1 => {
                    if crate::path::clear_cache().is_ok() {
                        sender
                            .send(Action::AddToast(gettext("Cache cleared.")))
                            .await
                            .unwrap();
                    }
                }
                2 => {
                    if let Ok(datetime) = glib::DateTime::now_local() {
                        if datetime.day_of_week() == 1 && !flag {
                            if crate::path::clear_cache().is_ok() {
                                sender
                                    .send(Action::AddToast(gettext("Cache cleared.")))
                                    .await
                                    .unwrap();
                            }
                            settings.set_boolean("cache-clear-flag", true).unwrap();
                        } else if datetime.day_of_week() != 1 {
                            settings.set_boolean("cache-clear-flag", false).unwrap();
                        }
                    }
                }
                3 => {
                    if let Ok(datetime) = glib::DateTime::now_local() {
                        if datetime.day_of_month() == 1 && !flag {
                            if crate::path::clear_cache().is_ok() {
                                sender
                                    .send(Action::AddToast(gettext("Cache cleared.")))
                                    .await
                                    .unwrap();
                            }
                            settings.set_boolean("cache-clear-flag", true).unwrap();
                        } else if datetime.day_of_month() != 1 {
                            settings.set_boolean("cache-clear-flag", false).unwrap();
                        }
                    }
                }
                _ => {
                    settings.set_boolean("cache-clear-flag", false).unwrap();
                }
            }
        });
    }
}

impl Default for NeteaseCloudMusicGtk4Application {
    fn default() -> Self {
        gio::Application::default()
            .expect("Could not get default GApplication")
            .downcast()
            .unwrap()
    }
}
