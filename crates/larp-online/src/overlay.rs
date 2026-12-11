//! M5: Click-through Win32 `WS_EX_LAYERED` ARGB HUD & chat/command overlay.
//!
//! Renders over `larp.exe`'s main window using `UpdateLayeredWindow` with a
//! premultiplied 32-bit ARGB bitmap so it never hooks or interferes with the
//! game's D3D12/FSR/DLSS swapchain. Input uses a lightweight `GWLP_WNDPROC`
//! subclass on the game window. F1 toggles the HUD, F2 switches Online/Story,
//! F3 opens chat, F4 opens a command, and the Larp pause hint opens the Online menu.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use larp_online_net::browser::{BrowserEntry, InviteCode};
use windows_sys::Win32::Foundation::{
    GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, CLIP_DEFAULT_PRECIS, ClientToScreen, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DeleteDC, DeleteObject, DrawTextW, FF_SWISS, FW_BOLD, FW_NORMAL, HBITMAP, HDC,
    HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_DOWN, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F24,
    VK_RETURN, VK_SHIFT, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CallWindowProcW, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    EnumWindows, GWLP_WNDPROC, GetClientRect, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible, KillTimer, MSG,
    PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA,
    UpdateLayeredWindow, WM_APP, WM_CHAR, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_NCDESTROY, WM_TIMER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_sys::core::BOOL;

use crate::log;
use crate::menu_pad::Action as PadAction;

const WM_LARP_REPAINT: u32 = WM_APP + 1;
const WM_LARP_OPEN_MENU: u32 = WM_APP + 2;
const WM_LARP_PAD_MENU: u32 = WM_APP + 3;
const TIMER_TICK: usize = 1;
const MAX_FEED: usize = 10;
const SERVER_PAGE_SIZE: usize = 5;
const DEFAULT_DIRECTORY_URL: &str = "https://raw.githubusercontent.com/smacket-dev/LarpOnline/server-list/servers.json";
const TOAST_TTL: Duration = Duration::from_secs(9);
const STATUS_CARD_WIDTH: i32 = 300;
const FEED_CARD_WIDTH: i32 = 460;
const PEER_ROW_HEIGHT: i32 = 18;
const PANEL_FILL: u32 = 0xd90b_0f14;
const PANEL_BORDER: u32 = 0x5838_414b;
const ONLINE_ACCENT: u32 = 0xff62_d890;
const OFFLINE_ACCENT: u32 = 0xffd5_b66c;

#[derive(Debug, Clone, PartialEq)]
pub enum ChatAction {
    Online,
    Story,
    CheckpointHere,
    Join(String),
    JoinListed(usize),
    Servers(usize),
    Clock(u8, u8),
    Weather(u32),
    Hit(u16, f32),
    Help,
    SendChat(String),
}

pub fn parse_chat_command(input: &str) -> Option<ChatAction> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('/') {
        let mut parts = rest.split_whitespace();
        let cmd = parts.next()?.to_ascii_lowercase();
        match cmd.as_str() {
            "online" if parts.next().is_none() => Some(ChatAction::Online),
            "story" if parts.next().is_none() => Some(ChatAction::Story),
            "checkpoint" if parts.next() == Some("here") && parts.next().is_none() => Some(ChatAction::CheckpointHere),
            "servers" => {
                let page = parts.next().map_or(Ok(1), str::parse).ok()?;
                (page > 0 && parts.next().is_none()).then_some(ChatAction::Servers(page))
            }
            "join" => {
                let target = parts.next()?;
                if parts.next().is_some() {
                    return None;
                }
                match target.parse::<usize>() {
                    Ok(number) if number > 0 => Some(ChatAction::JoinListed(number)),
                    Ok(_) => None,
                    Err(_) => Some(ChatAction::Join(target.to_owned())),
                }
            }
            "help" | "?" => Some(ChatAction::Help),
            "race" => Some(ChatAction::SendChat(trimmed.to_owned())),
            "clock" | "time" => {
                let h: u8 = parts.next()?.parse().ok()?;
                let m: u8 = parts.next().map_or(Ok(0), str::parse).ok()?;
                if parts.next().is_some() || h >= 24 || m >= 60 {
                    return None;
                }
                Some(ChatAction::Clock(h, m))
            }
            "weather" => {
                let arg = parts.next()?;
                if parts.next().is_some() {
                    return None;
                }
                crate::world::parse_weather(arg).map(ChatAction::Weather)
            }
            "hit" => {
                let target: u16 = parts.next()?.parse().ok()?;
                let amount: f32 = parts.next().map_or(Ok(25.0), str::parse).ok()?;
                if parts.next().is_some()
                    || target == 0
                    || !amount.is_finite()
                    || amount <= 0.0
                    || amount > 500.0
                {
                    return None;
                }
                Some(ChatAction::Hit(target, amount))
            }
            _ => None,
        }
    } else {
        Some(ChatAction::SendChat(trimmed.to_owned()))
    }
}

#[derive(Clone)]
struct FeedLine {
    text: String,
    is_chat: bool,
    at: Instant,
}

struct HudState {
    connection: String,
    detail: Option<String>,
    clock_hour: u8,
    clock_min: u8,
    weather: String,
    hp: f32,
    max_hp: f32,
    weapon: String,
    peers: Vec<(u16, String)>,
    feed: VecDeque<FeedLine>,
    input: String,
}

impl Default for HudState {
    fn default() -> Self {
        Self {
            connection: "Story".into(),
            detail: None,
            clock_hour: 12,
            clock_min: 0,
            weather: "auto".into(),
            hp: 100.0,
            max_hp: 100.0,
            weapon: "Unarmed".into(),
            peers: Vec::new(),
            feed: VecDeque::with_capacity(MAX_FEED),
            input: String::new(),
        }
    }
}

static MOD_DIR: OnceLock<PathBuf> = OnceLock::new();
static HUD: Mutex<Option<HudState>> = Mutex::new(None);
static VISIBLE: AtomicBool = AtomicBool::new(true);
static CHAT_OPEN: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(true);
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static GAME_HWND: AtomicIsize = AtomicIsize::new(0);
static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static LAST_MODE_TOGGLE: Mutex<Option<Instant>> = Mutex::new(None);
static LISTED_INVITES: Mutex<Vec<(usize, InviteCode)>> = Mutex::new(Vec::new());
static SERVER_LIST_REFRESH: Mutex<()> = Mutex::new(());
static MENU: Mutex<Option<OnlineMenu>> = Mutex::new(None);
static MENU_REQUEST: AtomicU64 = AtomicU64::new(1);
static PAUSE_HINT_REGISTERED: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
enum DirectoryView {
    Loading,
    Ready(Arc<[BrowserEntry]>),
    Unavailable,
}

#[derive(Clone)]
struct OnlineMenu {
    selected: usize,
    request: u64,
    directory: DirectoryView,
    pad_hints: bool,
}

impl OnlineMenu {
    fn entries(&self) -> &[BrowserEntry] {
        match &self.directory {
            DirectoryView::Ready(entries) => entries,
            _ => &[],
        }
    }

    fn move_selection(&mut self, offset: isize) {
        self.selected = self.selected.saturating_add_signed(offset).min(self.entries().len() + 1);
    }
}

fn menu_open() -> bool {
    MENU.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

fn redraw_menu() {
    DIRTY.store(true, Ordering::Release);
    wake_ui();
}

fn refresh_menu() {
    let Some(dir) = MOD_DIR.get() else { return };
    let request = MENU_REQUEST.fetch_add(1, Ordering::Relaxed);
    {
        let mut menu = MENU.lock().unwrap_or_else(|e| e.into_inner());
        let Some(menu) = menu.as_mut() else { return };
        menu.selected = menu.selected.min(1);
        menu.request = request;
        menu.directory = DirectoryView::Loading;
    }
    redraw_menu();
    std::thread::spawn(move || {
        let result = match load_directory(dir) {
            Ok(entries) => DirectoryView::Ready(entries.into()),
            Err(error) => {
                log::line(&format!("menu: server directory unavailable: {error}"));
                DirectoryView::Unavailable
            }
        };
        if let Some(menu) = MENU.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            && menu.request == request
        {
            menu.directory = result;
            redraw_menu();
        }
    });
}

fn open_menu(pad_hints: bool) {
    if CHAT_OPEN.load(Ordering::Acquire) || menu_open() {
        return;
    }
    let Some(capture) = host_input_capture() else {
        push_notice("The Online menu needs a Larp build with overlay input capture.");
        return;
    };
    VISIBLE.store(true, Ordering::Release);
    *PAD_NAVIGATION.lock().unwrap_or_else(|error| error.into_inner()) = Default::default();
    // SAFETY: this is the host's published capture export.
    unsafe { capture(1) };
    *MENU.lock().unwrap_or_else(|e| e.into_inner()) = Some(OnlineMenu {
        selected: 0,
        request: 0,
        directory: DirectoryView::Loading,
        pad_hints,
    });
    log::line("menu: open");
    refresh_menu();
}

pub(crate) fn request_menu() {
    let hwnd = GAME_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        // SAFETY: the game-window subclass handles this message on the input thread.
        unsafe { PostMessageW(hwnd as HWND, WM_LARP_OPEN_MENU, 0, 0) };
    }
}

fn register_pause_hint() {
    type Register = unsafe extern "system" fn(extern "system" fn(i32) -> i32, extern "system" fn(u32));
    // SAFETY: the host export registers a process-lifetime handler for its pause hint.
    let registered = unsafe {
        let host = GetModuleHandleW(std::ptr::null());
        GetProcAddress(host, c"LarpRegisterOnlinePauseHintV2".as_ptr().cast()).map(|entry| {
            let register: Register = std::mem::transmute(entry);
            register(open_from_pause_hint, on_host_pad);
        })
    };
    if registered.is_some() {
        PAUSE_HINT_REGISTERED.store(true, Ordering::Release);
        log::line("menu: registered the Larp Online pause hint");
    } else {
        log::line("menu: this Larp build does not provide the Online pause hint");
    }
}

extern "system" fn open_from_pause_hint(pad: i32) -> i32 {
    let game = GAME_HWND.load(Ordering::Acquire) as HWND;
    if game.is_null() || !game_focused_and_no_chat() || menu_open() {
        return 0;
    }
    // SAFETY: this posts the request to the game's input thread.
    unsafe { PostMessageW(game, WM_LARP_OPEN_MENU, if pad != 0 { 1 } else { 2 }, 0) }
}

fn pad_menu_focus() -> bool {
    let game = GAME_HWND.load(Ordering::Acquire) as HWND;
    if game.is_null() || unsafe { GetForegroundWindow() } != game
        || CHAT_OPEN.load(Ordering::Acquire)
    {
        return false;
    }
    menu_open()
}

static PAD_NAVIGATION: std::sync::LazyLock<Mutex<crate::menu_pad::Navigation>> =
    std::sync::LazyLock::new(|| Mutex::new(Default::default()));

extern "system" fn on_host_pad(buttons: u32) {
    if !pad_menu_focus() { return; }
    let action = PAD_NAVIGATION.lock().unwrap_or_else(|error| error.into_inner()).update(buttons, Instant::now());
    if let Some(action) = action {
        let game = GAME_HWND.load(Ordering::Acquire);
        // SAFETY: only the game window's subclass consumes these mod messages.
        unsafe { PostMessageW(game as HWND, WM_LARP_PAD_MENU, action as usize, 0) };
    }
}

fn move_menu(offset: isize, pad_hints: bool) {
    if let Some(menu) = MENU.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        menu.move_selection(offset);
        menu.pad_hints = pad_hints;
    }
    redraw_menu();
}

fn close_menu(reason: &str) {
    if MENU.lock().unwrap_or_else(|e| e.into_inner()).take().is_some() {
        if let Some(capture) = host_input_capture() {
            // SAFETY: this is the host's published capture export.
            unsafe { capture(0) };
        }
        log::line(&format!("menu: closed ({reason})"));
        redraw_menu();
    }
}

fn confirm_menu() {
    let (selected, target) = {
        let menu = MENU.lock().unwrap_or_else(|e| e.into_inner());
        let Some(menu) = menu.as_ref() else { return };
        let target = menu.selected.checked_sub(2).and_then(|index| menu.entries().get(index))
            .map(|entry| InviteCode {
                server: entry.address.clone(),
                fingerprint: Some(entry.fingerprint.clone()),
                password: None,
            }.encode());
        (menu.selected, target)
    };
    let Some(dir) = MOD_DIR.get() else { return };
    match (selected, target) {
        (0, _) => {
            close_menu("mode selected");
            std::thread::spawn(move || crate::online::toggle_mode(dir));
        }
        (1, _) => refresh_menu(),
        (_, Some(invite)) => {
            close_menu("server selected");
            std::thread::spawn(move || crate::online::join_target(dir, &invite));
        }
        _ => {}
    }
}

fn with_hud(f: impl FnOnce(&mut HudState)) {
    let mut g = HUD.lock().unwrap_or_else(|e| e.into_inner());
    let state = g.get_or_insert_with(HudState::default);
    f(state);
    DIRTY.store(true, Ordering::Release);
    wake_ui();
}

fn wake_ui() {
    let h = OVERLAY_HWND.load(Ordering::Acquire);
    if h != 0 {
        // SAFETY: posting a custom message to our live overlay window.
        unsafe { PostMessageW(h as HWND, WM_LARP_REPAINT, 0, 0) };
    }
}

pub fn init(dir: PathBuf) {
    MOD_DIR.get_or_init(|| dir);
    std::thread::Builder::new()
        .name("larp-online overlay".into())
        .spawn(ui_thread)
        .ok();
}

pub fn set_connection(status: &str, detail: Option<&str>) {
    with_hud(|s| {
        s.connection = status.to_owned();
        s.detail = detail.map(str::to_owned);
    });
}

pub fn set_world_status(hour: u8, minute: u8, weather: &str) {
    let changed = {
        let mut g = HUD.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.get_or_insert_with(HudState::default);
        let changed = s.clock_hour != hour || s.clock_min != minute || s.weather != weather;
        if changed {
            s.clock_hour = hour;
            s.clock_min = minute;
            s.weather = weather.to_owned();
        }
        changed
    };
    if changed {
        DIRTY.store(true, Ordering::Release);
        wake_ui();
    }
}

pub fn game_focused_and_no_chat() -> bool {
    if CHAT_OPEN.load(Ordering::Acquire) || menu_open() {
        return false;
    }
    let game = GAME_HWND.load(Ordering::Acquire) as HWND;
    !game.is_null() && unsafe { GetForegroundWindow() } == game
}

pub fn set_combat_status(hp: f32, max_hp: f32, weapon: &str) {
    let changed = {
        let mut g = HUD.lock().unwrap_or_else(|e| e.into_inner());
        let s = g.get_or_insert_with(HudState::default);
        let changed =
            (s.hp - hp).abs() >= 0.5 || (s.max_hp - max_hp).abs() >= 0.5 || s.weapon != weapon;
        if changed {
            s.hp = hp;
            s.max_hp = max_hp;
            s.weapon = weapon.to_owned();
        }
        changed
    };
    if changed {
        DIRTY.store(true, Ordering::Release);
        wake_ui();
    }
}

pub fn set_peers(peers: &[(u16, String)]) {
    with_hud(|s| {
        s.peers = peers.to_vec();
        s.peers.sort_by_key(|(id, _)| *id);
    });
}

pub fn push_notice(text: &str) {
    with_hud(|s| {
        if s.feed.len() == MAX_FEED {
            s.feed.pop_front();
        }
        s.feed.push_back(FeedLine {
            text: text.to_owned(),
            is_chat: false,
            at: Instant::now(),
        });
    });
}

pub fn push_chat(name: &str, id: u16, text: &str) {
    with_hud(|s| {
        if s.feed.len() == MAX_FEED {
            s.feed.pop_front();
        }
        s.feed.push_back(FeedLine {
            text: format!("{name} (#{id}): {text}"),
            is_chat: true,
            at: Instant::now(),
        });
    });
}

type SetOverlayCapture = unsafe extern "system" fn(i32);

fn host_input_capture() -> Option<SetOverlayCapture> {
    static CAPTURE: OnceLock<Option<SetOverlayCapture>> = OnceLock::new();
    *CAPTURE.get_or_init(|| {
        // SAFETY: this looks up the documented Win32 ABI in the current executable.
        unsafe {
            let host = GetModuleHandleW(std::ptr::null());
            if host.is_null() {
                return None;
            }
            let capture = GetProcAddress(host, c"LarpSetOverlayInputCapture".as_ptr().cast())?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, SetOverlayCapture>(capture))
        }
    })
}

fn open_chat(command: bool) {
    VISIBLE.store(true, Ordering::Release);
    let Some(capture) = host_input_capture() else {
        push_notice("Chat needs a Larp build with overlay input capture.");
        return;
    };
    // SAFETY: this function is the host's input-capture export.
    unsafe { capture(1) };
    with_hud(|s| {
        s.input.clear();
        if command {
            s.input.push('/');
        }
    });
    CHAT_OPEN.store(true, Ordering::Release);
    wake_ui();
}

fn close_chat() {
    if CHAT_OPEN.swap(false, Ordering::AcqRel) {
        if let Some(capture) = host_input_capture() {
            // SAFETY: this function is the host's input-capture export.
            unsafe { capture(0) };
        }
        DIRTY.store(true, Ordering::Release);
        wake_ui();
    }
}

fn append_chat_character(input: &mut String, ch: char) {
    if !ch.is_control() && input.len() + ch.len_utf8() <= 200 {
        input.push(ch);
    }
}

fn submit_input() {
    let line = {
        let mut g = HUD.lock().unwrap_or_else(|e| e.into_inner());
        g.as_mut().map_or_else(String::new, |s| std::mem::take(&mut s.input))
    };
    close_chat();
    match parse_chat_command(&line) {
        Some(ChatAction::Online) => {
            if let Some(dir) = MOD_DIR.get() {
                let settings = crate::config::load(dir);
                std::thread::spawn(move || crate::online::go_online(settings));
            }
        }
        Some(ChatAction::Story) => {
            std::thread::spawn(crate::online::go_story);
        }
        Some(ChatAction::CheckpointHere) => {
            crate::online::checkpoint_here();
        }
        Some(ChatAction::Join(target)) => {
            if let Some(dir) = MOD_DIR.get() {
                std::thread::spawn(move || crate::online::join_target(dir, &target));
            }
        }
        Some(ChatAction::JoinListed(number)) => {
            if let Some(dir) = MOD_DIR.get() {
                std::thread::spawn(move || join_listed(dir, number));
            }
        }
        Some(ChatAction::Servers(page)) => {
            if let Some(dir) = MOD_DIR.get() {
                std::thread::spawn(move || query_servers_list(dir, page));
            }
        }
        Some(ChatAction::Clock(h, m)) => {
            crate::world::request_change(Some(h), Some(m), None);
        }
        Some(ChatAction::Weather(hash)) => {
            crate::world::request_change(None, None, Some(hash));
        }
        Some(ChatAction::Hit(target, amount)) => {
            crate::online::send_hit(target, larp_online_net::proto::UNARMED_HASH, amount);
        }
        Some(ChatAction::Help) => {
            push_notice("/race status, join, start, leave, or results");
            push_notice("/checkpoint here enables updates after a checkpoint resume times out");
            push_notice(
                "/online /story /servers [PAGE] /join INVITE or NUMBER /clock HH MM /weather NAME",
            );
        }
        Some(ChatAction::SendChat(text)) => {
            crate::online::send_chat(&text);
        }
        None => {
            if line.trim_start().starts_with('/') {
                push_notice("Unknown command. Try /help");
            }
        }
    }
}

pub(crate) fn join_listed(dir: &std::path::Path, number: usize) {
    let selected = LISTED_INVITES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(listed, _)| *listed == number)
        .map(|(_, invite)| invite.clone());
    if let Some(invite) = selected {
        crate::online::join_target(dir, &invite.encode());
    } else {
        log::line(&format!("browser: no entry {number}; run servers first"));
        push_notice("Run /servers and choose a listed number");
    }
}

pub(crate) fn query_servers_list(dir: &std::path::Path, page: usize) {
    let Ok(_refresh) = SERVER_LIST_REFRESH.try_lock() else {
        push_notice("The server list is loading");
        return;
    };
    LISTED_INVITES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    match load_directory(dir) {
        Ok(entries) if entries.is_empty() => push_notice("Server list is empty"),
        Ok(entries) => {
            let page_count = entries.len().div_ceil(SERVER_PAGE_SIZE);
            if !(1..=page_count).contains(&page) {
                push_notice(&format!("Choose a page from 1 to {page_count}"));
                return;
            }
            let offset = (page - 1) * SERVER_PAGE_SIZE;
            let mut invites = Vec::new();
            let mut rows = Vec::new();
            for (index, e) in entries.into_iter().enumerate().skip(offset).take(SERVER_PAGE_SIZE) {
                let st = larp_online_net::browser::probe_status_blocking(
                    &e.address,
                    Duration::from_millis(600),
                );
                let summary = match st {
                    Ok(s) if s.protocol != larp_online_net::proto::PROTOCOL => {
                        format!("{} (protocol {}) [{}]", e.name, s.protocol, e.region)
                    }
                    Ok(s) => format!(
                        "{} ({}/{}) [{}]",
                        e.name, s.players, s.max_players, e.region
                    ),
                    Err(_) => format!("{} (status unavailable) [{}]", e.name, e.region),
                };
                let invite = InviteCode {
                    server: e.address,
                    fingerprint: Some(e.fingerprint),
                    password: None,
                };
                let number = index + 1;
                log::line(&format!(
                    "browser: {number}. {summary} -> /join {}",
                    invite.encode()
                ));
                rows.push(format!("{number}. {summary}"));
                invites.push((number, invite));
            }
            *LISTED_INVITES.lock().unwrap_or_else(|e| e.into_inner()) = invites;
            push_notice(&format!("Servers {page}/{page_count} · /servers PAGE · /join NUMBER"));
            for row in rows {
                push_notice(&row);
            }
        }
        Err(e) => {
            log::line(&format!("browser: {e}"));
            push_notice(&format!("Servers error: {e}"));
        }
    }
}

fn load_directory(dir: &std::path::Path) -> Result<Vec<BrowserEntry>, String> {
    let settings = crate::config::load(dir).map_err(|error| format!("Config error: {error}"))?;
    let source = settings.servers_source.unwrap_or_else(|| {
        option_env!("LARP_ONLINE_DIRECTORY_URL").unwrap_or(DEFAULT_DIRECTORY_URL).to_owned()
    });
    let path = std::path::Path::new(&source);
    if path.is_relative() && !source.contains("://") {
        larp_online_net::browser::load_server_list(&dir.join(path).to_string_lossy())
    } else {
        larp_online_net::browser::load_server_list(&source)
    }
}

fn find_game_window() -> Option<HWND> {
    struct Search {
        pid: u32,
        overlay: isize,
        best: Option<(i64, HWND)>,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `Search` on `find_game_window` stack.
        let s = unsafe { &mut *(lparam as *mut Search) };
        if (hwnd as isize) == s.overlay {
            return 1;
        }
        let mut pid = 0u32;
        // SAFETY: valid HWND and out pid pointer.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != s.pid || unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut rc: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(hwnd, &mut rc) } == 0 {
            return 1;
        }
        let w = i64::from(rc.right - rc.left);
        let h = i64::from(rc.bottom - rc.top);
        if w < 320 || h < 200 {
            return 1;
        }
        let area = w * h;
        if s.best.is_none_or(|(best_area, _)| area > best_area) {
            s.best = Some((area, hwnd));
        }
        1
    }
    let mut search = Search {
        pid: unsafe { GetCurrentProcessId() },
        overlay: OVERLAY_HWND.load(Ordering::Acquire),
        best: None,
    };
    // SAFETY: synchronous Win32 window enumeration.
    unsafe { EnumWindows(Some(enum_cb), std::ptr::from_mut(&mut search) as LPARAM) };
    search.best.map(|(_, h)| h)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyAction {
    Forward,
    Consume,
    ToggleHud,
    ToggleMode,
    OpenChat,
    OpenCommand,
    EditChat,
}

fn key_action(msg: u32, vk: u16, repeated: bool, chat_open: bool) -> KeyAction {
    // Leave Windows system chords (including Alt+Enter and Alt+F4) with the game.
    if !matches!(msg, WM_KEYDOWN | WM_KEYUP) {
        return KeyAction::Forward;
    }
    let shortcut = match vk {
        VK_F1 => KeyAction::ToggleHud,
        VK_F2 => KeyAction::ToggleMode,
        VK_F3 => KeyAction::OpenChat,
        VK_F4 => KeyAction::OpenCommand,
        _ => {
            // Larp uses function keys for settings, performance and first person.
            // Even during chat, send it both halves of those keys' presses.
            return if chat_open && !(VK_F1..=VK_F24).contains(&vk) {
                if msg == WM_KEYDOWN { KeyAction::EditChat } else { KeyAction::Consume }
            } else {
                KeyAction::Forward
            };
        }
    };
    if chat_open || repeated || msg == WM_KEYUP {
        KeyAction::Consume
    } else {
        shortcut
    }
}

unsafe extern "system" fn game_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let orig = ORIG_WNDPROC.load(Ordering::Acquire);
    let call_orig = || {
        if orig != 0 {
            // SAFETY: forwarding to the original game WndProc.
            unsafe {
                let proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    std::mem::transmute(orig);
                CallWindowProcW(Some(proc), hwnd, msg, wparam, lparam)
            }
        } else {
            // SAFETY: default fallback.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    };

    if msg == WM_LARP_OPEN_MENU {
        if wparam == 0 && menu_open() {
            close_menu("command");
        } else if game_focused_and_no_chat() {
            open_menu(wparam == 1);
        }
        return 0;
    }
    if msg == WM_LARP_PAD_MENU {
        match (pad_menu_focus(), PadAction::from_message(wparam)) {
            (true, Some(PadAction::Up)) => move_menu(-1, true),
            (true, Some(PadAction::Down)) => move_menu(1, true),
            (true, Some(PadAction::Confirm)) => confirm_menu(),
            (true, Some(PadAction::Back)) => close_menu("controller back"),
            _ => {}
        }
        return 0;
    }
    let chat_open = CHAT_OPEN.load(Ordering::Acquire);
    let menu_active = menu_open();
    if matches!(msg, WM_KILLFOCUS | WM_NCDESTROY) {
        close_menu("game window lost focus");
    }
    if menu_active && matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_CHAR) {
        if msg == WM_KEYDOWN {
            let repeated = (lparam & (1 << 30)) != 0;
            match wparam as u16 {
                VK_ESCAPE if !repeated => close_menu("back"),
                VK_RETURN if !repeated => confirm_menu(),
                VK_UP | VK_DOWN => {
                    move_menu(if wparam as u16 == VK_UP { -1 } else { 1 }, false);
                }
                _ => {}
            }
        }
        return 0;
    }
    if chat_open {
        if msg == WM_CHAR {
            if let Some(ch) = char::from_u32(wparam as u32) {
                with_hud(|s| append_chat_character(&mut s.input, ch));
            }
            return 0;
        }
        if msg == WM_NCDESTROY {
            close_chat();
        }
    }

    let vk = wparam as u16;
    let action = key_action(msg, vk, (lparam & (1 << 30)) != 0, chat_open);
    match action {
        KeyAction::Forward => return call_orig(),
        KeyAction::Consume => {}
        KeyAction::ToggleHud => {
            let now = !VISIBLE.load(Ordering::Acquire);
            VISIBLE.store(now, Ordering::Release);
            DIRTY.store(true, Ordering::Release);
            log::line(&format!("overlay: visible={now} (F1)"));
            wake_ui();
        }
        KeyAction::ToggleMode => {
            if unsafe { GetKeyState(VK_SHIFT.into()) } < 0 {
                return 0;
            }
            let allow = {
                let mut last = LAST_MODE_TOGGLE.lock().unwrap_or_else(|e| e.into_inner());
                let due = last.is_none_or(|t| t.elapsed() >= Duration::from_millis(400));
                if due {
                    *last = Some(Instant::now());
                }
                due
            };
            if allow && let Some(dir) = MOD_DIR.get() {
                let dir = dir.clone();
                std::thread::spawn(move || crate::online::toggle_mode(&dir));
            }
        }
        KeyAction::OpenChat | KeyAction::OpenCommand => {
            open_chat(action == KeyAction::OpenCommand);
        }
        KeyAction::EditChat => match vk {
            VK_ESCAPE => {
                with_hud(|s| s.input.clear());
                close_chat();
            }
            VK_RETURN => submit_input(),
            VK_BACK => with_hud(|s| {
                s.input.pop();
            }),
            _ => {}
        },
    }
    0
}

fn ensure_game_subclass() -> Option<HWND> {
    let cur = GAME_HWND.load(Ordering::Acquire) as HWND;
    if !cur.is_null() && unsafe { IsWindow(cur) } != 0 {
        return Some(cur);
    }
    let found = find_game_window()?;
    // SAFETY: subclassing the title's own HWND on the process.
    let prev = unsafe {
        SetWindowLongPtrW(
            found,
            GWLP_WNDPROC,
            game_subclass_proc as *const () as isize,
        )
    };
    if prev != 0 {
        ORIG_WNDPROC.store(prev, Ordering::Release);
        GAME_HWND.store(found as isize, Ordering::Release);
        if host_input_capture().is_some() {
            register_pause_hint();
        }
        log::line(&format!(
            "overlay: attached to game window {:#x}",
            found as usize
        ));
        Some(found)
    } else {
        None
    }
}

struct Surface {
    mem_dc: HDC,
    dib: HBITMAP,
    bits: *mut u32,
    w: i32,
    h: i32,
    font_bold: HFONT,
    font_reg: HFONT,
    allocation_error_reported: bool,
    presentation_error_reported: bool,
    presented_once: bool,
    menu_presented: bool,
}

impl Surface {
    fn new() -> Self {
        // SAFETY: GDI DC and font creation.
        unsafe {
            let mem_dc = CreateCompatibleDC(std::ptr::null_mut());
            let font_bold = make_font(16, true);
            let font_reg = make_font(15, false);
            Self {
                mem_dc,
                dib: std::ptr::null_mut(),
                bits: std::ptr::null_mut(),
                w: 0,
                h: 0,
                font_bold,
                font_reg,
                allocation_error_reported: false,
                presentation_error_reported: false,
                presented_once: false,
                menu_presented: false,
            }
        }
    }

    fn ensure_size(&mut self, w: i32, h: i32) -> bool {
        if self.mem_dc.is_null() || w <= 0 || h <= 0 {
            if !self.allocation_error_reported {
                log::line("overlay: CreateCompatibleDC or viewport dimensions unavailable");
                self.allocation_error_reported = true;
            }
            return false;
        }
        if self.w == w && self.h == h && !self.bits.is_null() {
            return true;
        }
        // SAFETY: replaces backing 32bpp DIBSection.
        unsafe {
            if !self.dib.is_null() {
                DeleteObject(self.dib as HGDIOBJ);
                self.dib = std::ptr::null_mut();
                self.bits = std::ptr::null_mut();
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed()],
            };
            let mut raw = std::ptr::null_mut();
            let dib = CreateDIBSection(
                self.mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut raw,
                std::ptr::null_mut(),
                0,
            );
            if dib.is_null() || raw.is_null() {
                if !self.allocation_error_reported {
                    log::line(&format!(
                        "overlay: CreateDIBSection failed ({})",
                        GetLastError()
                    ));
                    self.allocation_error_reported = true;
                }
                return false;
            }
            SelectObject(self.mem_dc, dib as HGDIOBJ);
            self.dib = dib;
            self.bits = raw.cast();
            self.w = w;
            self.h = h;
            self.allocation_error_reported = false;
            true
        }
    }

    fn clear(&mut self) {
        if !self.bits.is_null() && self.w > 0 && self.h > 0 {
            let count = (self.w as usize) * (self.h as usize);
            // SAFETY: backing buffer is `count` u32 pixels.
            unsafe { std::ptr::write_bytes(self.bits, 0, count) };
        }
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, argb: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x0 >= x1 || y0 >= y1 || self.bits.is_null() {
            return;
        }
        let pm = premultiply(argb);
        let stride = self.w as usize;
        // SAFETY: clipped inside `0..self.w, 0..self.h`.
        unsafe {
            let buf = std::slice::from_raw_parts_mut(self.bits, stride * self.h as usize);
            for py in y0..y1 {
                let row = (py as usize) * stride;
                for px in x0..x1 {
                    buf[row + px as usize] = blend_over(buf[row + px as usize], pm);
                }
            }
        }
    }

    fn draw_card(&mut self, x: i32, y: i32, w: i32, h: i32, fill: u32, border: u32) {
        self.fill_rect(x, y, w, h, fill);
        self.fill_rect(x, y, w, 1, border);
        self.fill_rect(x, y + h - 1, w, 1, border);
        self.fill_rect(x, y, 1, h, border);
        self.fill_rect(x + w - 1, y, 1, h, border);
    }

    fn draw_text(&mut self, x: i32, y: i32, text: &str, rgb: u32, bold: bool) -> i32 {
        self.draw_text_fitted(x, y, self.w - x, text, rgb, bold)
    }

    fn draw_text_fitted(&mut self, x: i32, y: i32, width: i32, text: &str, rgb: u32, bold: bool) -> i32 {
        if text.is_empty() || self.bits.is_null() {
            return 0;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: scratch DIB for antialiased grayscale glyph rasterization.
        unsafe {
            let font = if bold { self.font_bold } else { self.font_reg };
            let tmp_dc = CreateCompatibleDC(std::ptr::null_mut());
            SelectObject(tmp_dc, font as HGDIOBJ);
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            DrawTextW(
                tmp_dc,
                wide.as_ptr(),
                wide.len() as i32,
                &mut rc,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
            let tw = (rc.right + 4).min(width).min((self.w - x).max(0));
            let th = (rc.bottom + 2).min((self.h - y).max(0));
            if tw > 0 && th > 0 {
                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: tw,
                        biHeight: -th,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB,
                        biSizeImage: 0,
                        biXPelsPerMeter: 0,
                        biYPelsPerMeter: 0,
                        biClrUsed: 0,
                        biClrImportant: 0,
                    },
                    bmiColors: [std::mem::zeroed()],
                };
                let mut raw = std::ptr::null_mut();
                let dib = CreateDIBSection(
                    tmp_dc,
                    &bmi,
                    DIB_RGB_COLORS,
                    &mut raw,
                    std::ptr::null_mut(),
                    0,
                );
                if !dib.is_null() && !raw.is_null() {
                    let old_bmp = SelectObject(tmp_dc, dib as HGDIOBJ);
                    std::ptr::write_bytes(raw.cast::<u32>(), 0, (tw * th) as usize);
                    SetBkMode(tmp_dc, TRANSPARENT as i32);
                    SetTextColor(tmp_dc, 0x00ff_ffff);
                    let mut draw_rc = RECT {
                        left: 0,
                        top: 0,
                        right: tw,
                        bottom: th,
                    };
                    DrawTextW(
                        tmp_dc,
                        wide.as_ptr(),
                        wide.len() as i32,
                        &mut draw_rc,
                        DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );

                    let glyph_px =
                        std::slice::from_raw_parts(raw.cast::<u32>(), (tw * th) as usize);
                    let dst_buf =
                        std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize);
                    let r = (rgb >> 16) & 0xff;
                    let g = (rgb >> 8) & 0xff;
                    let b = rgb & 0xff;
                    for gy in 0..th {
                        let dy = y + gy;
                        if dy < 0 || dy >= self.h {
                            continue;
                        }
                        for gx in 0..tw {
                            let dx = x + gx;
                            if dx < 0 || dx >= self.w {
                                continue;
                            }
                            let px = glyph_px[(gy * tw + gx) as usize];
                            let cov = ((px >> 16) & 0xff).max((px >> 8) & 0xff).max(px & 0xff);
                            if cov == 0 {
                                continue;
                            }
                            let src = premultiply((cov << 24) | (r << 16) | (g << 8) | b);
                            let idx = (dy * self.w + dx) as usize;
                            dst_buf[idx] = blend_over(dst_buf[idx], src);
                        }
                    }
                    SelectObject(tmp_dc, old_bmp);
                    DeleteObject(dib as HGDIOBJ);
                }
            }
            DeleteDC(tmp_dc);
            rc.bottom
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: owned GDI handles.
        unsafe {
            if !self.dib.is_null() {
                DeleteObject(self.dib as HGDIOBJ);
            }
            if !self.font_bold.is_null() {
                DeleteObject(self.font_bold as HGDIOBJ);
            }
            if !self.font_reg.is_null() {
                DeleteObject(self.font_reg as HGDIOBJ);
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
            }
        }
    }
}

fn make_font(height: i32, bold: bool) -> HFONT {
    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    // SAFETY: standard Win32 font creation.
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            if bold {
                FW_BOLD as i32
            } else {
                FW_NORMAL as i32
            },
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            (DEFAULT_PITCH | FF_SWISS) as u32,
            face.as_ptr(),
        )
    }
}

pub fn premultiply(argb: u32) -> u32 {
    let a = (argb >> 24) & 0xff;
    let r = (((argb >> 16) & 0xff) * a + 127) / 255;
    let g = (((argb >> 8) & 0xff) * a + 127) / 255;
    let b = ((argb & 0xff) * a + 127) / 255;
    (a << 24) | (r << 16) | (g << 8) | b
}

pub fn blend_over(dst: u32, src_pm: u32) -> u32 {
    let sa = (src_pm >> 24) & 0xff;
    if sa == 255 {
        return src_pm;
    }
    if sa == 0 {
        return dst;
    }
    let inv = 255 - sa;
    let da = (dst >> 24) & 0xff;
    let dr = (dst >> 16) & 0xff;
    let dg = (dst >> 8) & 0xff;
    let db = dst & 0xff;
    let sr = (src_pm >> 16) & 0xff;
    let sg = (src_pm >> 8) & 0xff;
    let sb = src_pm & 0xff;
    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PanelRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn game_viewport(w: i32, h: i32) -> PanelRect {
    // A portrait client window can still contain a centered widescreen game viewport.
    if w > 0 && h > 0 && i64::from(w) * 5 < i64::from(h) * 6 {
        let viewport_h = (i64::from(w) * 9 / 16) as i32;
        PanelRect {
            x: 0,
            y: (h - viewport_h) / 2,
            w,
            h: viewport_h,
        }
    } else {
        PanelRect { x: 0, y: 0, w, h }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HudLayout {
    status: PanelRect,
    feed: Option<PanelRect>,
    margin: i32,
    peer_rows: usize,
    hidden_peers: usize,
    feed_lines: usize,
}

fn hud_layout(
    w: i32,
    h: i32,
    has_detail: bool,
    peer_count: usize,
    requested_feed_lines: usize,
    chat_open: bool,
) -> Option<HudLayout> {
    if w < 320 || h < 200 {
        return None;
    }

    let margin = (h / 32).clamp(16, 32);
    let max_panel_h = (h - margin * 3) / 2;
    let status_w = STATUS_CARD_WIDTH.min(w - margin * 2);
    let feed_w = FEED_CARD_WIDTH.min(w - margin * 2);
    let feed_requested = chat_open || requested_feed_lines > 0;
    let feed_requested_h =
        (requested_feed_lines.min(7) as i32 * 20 + 16 + if chat_open { 40 } else { 0 }).max(38);

    if max_panel_h < 80 || status_w <= 0 || (feed_requested && feed_w <= 0) {
        return None;
    }

    let base_status_h = 120 + if has_detail { 18 } else { 0 };
    if max_panel_h < base_status_h {
        return None;
    }
    let peer_heading_h = if peer_count > 0 { PEER_ROW_HEIGHT } else { 0 };
    let max_peer_rows =
        ((max_panel_h - base_status_h - peer_heading_h).max(0) / PEER_ROW_HEIGHT) as usize;
    let peer_count = peer_count.min(8);
    let available_peer_rows = peer_count.min(max_peer_rows);
    let has_overflow = peer_count > available_peer_rows && max_peer_rows > 0;
    let peer_rows = available_peer_rows.saturating_sub(usize::from(has_overflow));
    let hidden_peers = if max_peer_rows > 0 {
        peer_count.saturating_sub(peer_rows)
    } else {
        0
    };
    let visible_peer_lines = peer_rows + usize::from(hidden_peers > 0 && max_peer_rows > 0);
    let status_h = (base_status_h + peer_heading_h + visible_peer_lines as i32 * PEER_ROW_HEIGHT)
        .min(max_panel_h);

    let (feed, feed_lines) = if feed_requested {
        let feed_h = feed_requested_h.min(max_panel_h);
        let reserved_h = 16 + if chat_open { 40 } else { 0 };
        let lines = ((feed_h - reserved_h).max(0) / 20) as usize;
        (
            Some(PanelRect {
                x: margin,
                y: h - margin - feed_h,
                w: feed_w,
                h: feed_h,
            }),
            lines.min(requested_feed_lines.min(7)),
        )
    } else {
        (None, 0)
    };

    Some(HudLayout {
        status: PanelRect {
            x: w - margin - status_w,
            y: margin,
            w: status_w,
            h: status_h,
        },
        feed,
        margin,
        peer_rows,
        hidden_peers,
        feed_lines,
    })
}

fn ellipsize(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars >= 3 {
        let cut = out
            .char_indices()
            .nth(max_chars - 3)
            .map_or(out.len(), |(index, _)| index);
        out.truncate(cut);
        out.push_str("...");
    }
    out
}

fn draw_online_menu(surface: &mut Surface, w: i32, h: i32, menu: &OnlineMenu, connection: &str) {
    let margin = (w / 36).max(12);
    let header = (h / 9).max(45);
    let footer = (h / 15).max(32);
    let row_h = (h / 15).clamp(20, 60);
    let content_w = w - margin * 2;
    let split = w >= 640;
    let list_w = if split { content_w * 55 / 100 } else { content_w };
    let content_bottom = h - footer - if split { 0 } else { 26 };
    let capacity = ((content_bottom - header - 6) / row_h - 2).clamp(1, 8) as usize;
    let first = menu.selected.saturating_sub(2) / capacity * capacity;
    let entries = menu.entries();
    let selected_entry = menu.selected.checked_sub(2).and_then(|index| entries.get(index));
    let mode = if connection == "Story" { "Join configured server" } else { "Return to Story" };
    let directory = match &menu.directory {
        DirectoryView::Loading => "Loading servers?",
        _ => "Refresh directory",
    };

    // Use the pink accent, pale selection, split information pane and fixed
    // control hints established by Larp's settings layout.
    surface.fill_rect(0, 0, w, h, 0xee22_142a);
    surface.fill_rect(0, 0, w, 3, 0xfffd_74af);
    surface.draw_text(margin, (header - 18) / 2, "ONLINE", 0xfff7fc, true);
    surface.fill_rect(margin, header - 5, content_w, 1, 0x78d8_c4dc);

    let rows = [(0, mode), (1, directory)].into_iter().chain(
        entries.iter().skip(first).take(capacity).enumerate().map(|(offset, entry)| (first + offset + 2, entry.name.as_str())),
    );
    for (row, (index, label)) in rows.enumerate() {
        let y = header + row as i32 * row_h;
        let selected = index == menu.selected;
        let ink = if selected { 0x291d2d } else { 0xfff7fc };
        if selected {
            surface.fill_rect(margin, y, list_w, row_h - 1, 0xfffa_eaf5);
            surface.fill_rect(margin + list_w - 4, y, 4, row_h - 1, 0xfffd_74af);
        } else {
            surface.fill_rect(margin, y + row_h - 1, list_w, 1, 0x30d8_c4dc);
        }
        surface.draw_text_fitted(margin + 10, y + (row_h - 17) / 2, list_w - 24, label, ink, selected);
    }

    let (title, detail) = if let Some(entry) = selected_entry {
        let capacity = format!("Up to {} players", entry.max_players);
        let details = if entry.region.is_empty() { capacity } else { format!("{} ? {capacity}", entry.region) };
        (entry.name.as_str(), details)
    } else if menu.selected == 0 {
        (mode, connection.to_owned())
    } else {
        let status = match &menu.directory {
            DirectoryView::Loading => "Loading the public directory".to_owned(),
            DirectoryView::Unavailable => "The public directory is unavailable".to_owned(),
            DirectoryView::Ready(entries) if entries.is_empty() => "No public servers are listed".to_owned(),
            DirectoryView::Ready(entries) => format!("{} public servers", entries.len()),
        };
        (directory, status)
    };
    if split {
        let details_x = margin * 2 + list_w;
        let details_w = w - details_x - margin;
        surface.draw_text_fitted(details_x, header + 8, details_w, title, 0xfff7fc, true);
        surface.draw_text_fitted(details_x, header + 32, details_w, &detail, 0xd8c4dc, false);
        if let Some(entry) = selected_entry {
            surface.draw_text_fitted(details_x, header + 59, details_w, &entry.rules, 0xd8c4dc, false);
        }
    } else {
        surface.draw_text_fitted(margin, content_bottom + 4, content_w, &detail, 0xd8c4dc, false);
    }

    let footer_y = h - footer;
    surface.fill_rect(0, footer_y, w, footer, 0xb019_0f20);
    let hints = if menu.pad_hints { "D-pad / L stick   Move     A   Select     B   Back" }
        else { "? ?   Move     Enter   Select     Esc   Back" };
    surface.draw_text_fitted(margin, footer_y + (footer - 17) / 2, content_w, hints, 0xfff7fc, false);
}

fn render(overlay_hwnd: HWND, game_hwnd: HWND, surface: &mut Surface) {
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(game_hwnd, &mut rc) } == 0 {
        return;
    }
    let viewport = game_viewport(rc.right - rc.left, rc.bottom - rc.top);
    let w = viewport.w;
    let h = viewport.h;
    if w < 320 || h < 200 {
        return;
    }
    let mut origin = POINT {
        x: viewport.x,
        y: viewport.y,
    };
    unsafe { ClientToScreen(game_hwnd, &mut origin) };

    let foreground =
        unsafe { GetForegroundWindow() } == game_hwnd && unsafe { IsIconic(game_hwnd) } == 0;
    if !foreground || !VISIBLE.load(Ordering::Acquire) {
        unsafe { ShowWindow(overlay_hwnd, SW_HIDE) };
        return;
    }

    if !surface.ensure_size(w, h) {
        return;
    }
    surface.clear();

    let snapshot = {
        let g = HUD.lock().unwrap_or_else(|e| e.into_inner());
        g.as_ref().map(|s| {
            (
                s.connection.clone(),
                s.detail.clone(),
                s.clock_hour,
                s.clock_min,
                s.weather.clone(),
                s.hp,
                s.max_hp,
                s.weapon.clone(),
                s.peers.clone(),
                s.feed.iter().cloned().collect::<Vec<_>>(),
                s.input.clone(),
            )
        })
    };

    let menu = MENU.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(menu) = menu.as_ref() {
        let connection = snapshot.as_ref().map_or("Story", |state| state.0.as_str());
        draw_online_menu(surface, w, h, menu, connection);
    } else if let Some((conn, detail, hh, mm, weather, hp, max_hp, weapon, peers, feed, input)) = snapshot
    {
        let chat_open = CHAT_OPEN.load(Ordering::Acquire);
        let shown: Vec<&FeedLine> = feed
            .iter()
            .filter(|item| chat_open || item.is_chat || item.at.elapsed() < TOAST_TTL)
            .collect();
        let layout = hud_layout(w, h, detail.is_some(), peers.len(), shown.len(), chat_open);

        if let Some(layout) = layout {
            let status = layout.status;
            let status_rgb = if conn.starts_with("Online") {
                ONLINE_ACCENT & 0x00ff_ffff
            } else {
                OFFLINE_ACCENT & 0x00ff_ffff
            };
            surface.draw_card(
                status.x,
                status.y,
                status.w,
                status.h,
                PANEL_FILL,
                PANEL_BORDER,
            );
            surface.fill_rect(
                status.x,
                status.y,
                2,
                status.h,
                if conn.starts_with("Online") {
                    ONLINE_ACCENT
                } else {
                    OFFLINE_ACCENT
                },
            );
            surface.draw_text(status.x + 14, status.y + 8, "LARP ONLINE", 0xd9dee5, true);
            surface.draw_text(
                status.x + 14,
                status.y + 29,
                &ellipsize(&conn, 30),
                status_rgb,
                true,
            );
            let mut y = status.y + 50;
            if let Some(d) = detail.as_deref() {
                surface.draw_text(status.x + 14, y, &ellipsize(d, 32), 0x9ba5b1, false);
                y += 18;
            }
            surface.draw_text(
                status.x + 14,
                y,
                &format!(
                    "WORLD  {:02}:{:02}  /  {}",
                    hh,
                    mm,
                    ellipsize(&weather.to_ascii_uppercase(), 18)
                ),
                0xdce2e9,
                false,
            );
            y += 20;
            surface.draw_text(
                status.x + 14,
                y,
                &format!(
                    "HP  {:.0}/{:.0}  /  {}",
                    hp,
                    max_hp,
                    ellipsize(&weapon.to_ascii_uppercase(), 14)
                ),
                0xc7cdd5,
                false,
            );
            y += 20;
            surface.draw_text(
                status.x + 14,
                y,
                if PAUSE_HINT_REGISTERED.load(Ordering::Acquire) {
                    "Pause menu: Larp Online · F3 Chat"
                } else {
                    "F2 Mode · F3 Chat"
                },
                0x87919e,
                false,
            );
            y += 18;

            if !peers.is_empty() {
                surface.fill_rect(status.x + 12, y, status.w - 24, 1, 0x5038_414b);
                y += 7;
                surface.draw_text(
                    status.x + 14,
                    y,
                    &format!("PLAYERS  {}", peers.len() + 1),
                    0xaeb8c4,
                    true,
                );
                y += PEER_ROW_HEIGHT;
                for (id, name) in peers.iter().take(layout.peer_rows) {
                    surface.draw_text(
                        status.x + 20,
                        y,
                        &format!("#{id}  {}", ellipsize(name, 27)),
                        0xe1e5eb,
                        false,
                    );
                    y += PEER_ROW_HEIGHT;
                }
                if layout.hidden_peers > 0 {
                    surface.draw_text(
                        status.x + 20,
                        y,
                        &format!("+ {} more", layout.hidden_peers),
                        0x9ba5b1,
                        false,
                    );
                }
            }
        }

        if let Some(feed_rect) = layout.and_then(|layout| layout.feed) {
            surface.draw_card(
                feed_rect.x,
                feed_rect.y,
                feed_rect.w,
                feed_rect.h,
                PANEL_FILL,
                PANEL_BORDER,
            );
            surface.fill_rect(feed_rect.x, feed_rect.y, 2, feed_rect.h, 0xffc7_9b45);
            let mut fy = feed_rect.y + 8;
            let skip = shown.len().saturating_sub(layout.unwrap().feed_lines);
            for line in shown.into_iter().skip(skip) {
                let col = if line.is_chat { 0xf1f3f5 } else { 0xc4d8ee };
                surface.draw_text(feed_rect.x + 14, fy, &ellipsize(&line.text, 62), col, false);
                fy += 20;
            }
            if chat_open {
                let iy = feed_rect.y + feed_rect.h - 34;
                surface.draw_card(
                    feed_rect.x + 8,
                    iy,
                    feed_rect.w - 16,
                    26,
                    0xeb13171d,
                    0xb0c79b45,
                );
                let prompt = if input.starts_with('/') {
                    "CMD"
                } else {
                    "CHAT"
                };
                surface.draw_text(feed_rect.x + 16, iy + 4, prompt, 0xe7be69, true);
                surface.draw_text(
                    feed_rect.x + 62,
                    iy + 4,
                    &ellipsize(&input, 52),
                    0xf3f4f6,
                    false,
                );
            }
        }
    }

    let src_pt = POINT { x: 0, y: 0 };
    let dst_sz = SIZE { cx: w, cy: h };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    // SAFETY: valid layered window, screen DC is null, mem_dc holds `w x h` 32bpp DIB.
    unsafe {
        ShowWindow(overlay_hwnd, SW_SHOWNOACTIVATE);
        let updated = UpdateLayeredWindow(
            overlay_hwnd,
            std::ptr::null_mut(),
            &origin,
            &dst_sz,
            surface.mem_dc,
            &src_pt,
            0,
            &blend,
            ULW_ALPHA,
        );
        if updated == 0 {
            if !surface.presentation_error_reported {
                log::line(&format!(
                    "overlay: UpdateLayeredWindow failed ({})",
                    GetLastError()
                ));
                surface.presentation_error_reported = true;
            }
            ShowWindow(overlay_hwnd, SW_HIDE);
            return;
        }
        surface.presentation_error_reported = false;
        if menu.is_some() && !surface.menu_presented {
            log::line("menu: frame presented");
        }
        surface.menu_presented = menu.is_some();
        if !surface.presented_once {
            log::line(&format!(
                "overlay: first frame presented ({w}x{h}, client offset {},{})",
                viewport.x, viewport.y
            ));
            surface.presented_once = true;
        }
        SetWindowPos(
            overlay_hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE => 0,
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ui_thread() {
    let class_name: Vec<u16> = "LarpOnlineOverlay\0".encode_utf16().collect();
    let title: Vec<u16> = "larp-online HUD\0".encode_utf16().collect();
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(overlay_wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    unsafe { RegisterClassExW(&wc) };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            100,
            100,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        log::line("overlay: CreateWindowExW failed");
        return;
    }
    OVERLAY_HWND.store(hwnd as isize, Ordering::Release);
    log::line("overlay: ready (F1 HUD, F2 mode, F3 chat, F4 command)");
    unsafe { SetTimer(hwnd, TIMER_TICK, 50, None) };

    let mut surface = Surface::new();
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    let mut last_rect = (0i32, 0i32, 0i32, 0i32, false);
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        if msg.message == WM_TIMER || msg.message == WM_LARP_REPAINT {
            if let Some(game) = ensure_game_subclass() {
                let mut rc: RECT = unsafe { std::mem::zeroed() };
                let mut pt = POINT { x: 0, y: 0 };
                unsafe {
                    GetClientRect(game, &mut rc);
                    ClientToScreen(game, &mut pt);
                }
                let vis = unsafe { GetForegroundWindow() } == game
                    && unsafe { IsIconic(game) } == 0
                    && VISIBLE.load(Ordering::Acquire);
                let rect = (pt.x, pt.y, rc.right, rc.bottom, vis);
                if rect != last_rect
                    || DIRTY.swap(false, Ordering::AcqRel)
                    || msg.message == WM_LARP_REPAINT
                {
                    last_rect = rect;
                    render(hwnd, game, &mut surface);
                }
            }
            continue;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    unsafe { KillTimer(hwnd, TIMER_TICK) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_routes_to_chat_and_inserts_a_space() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SPACE;

        assert_eq!(key_action(WM_KEYDOWN, VK_SPACE, false, false), KeyAction::Forward);
        assert_eq!(key_action(WM_KEYDOWN, VK_SPACE, false, true), KeyAction::EditChat);
        assert_eq!(key_action(WM_KEYUP, VK_SPACE, false, true), KeyAction::Consume);

        let mut input = String::from("hello");
        for ch in " team\r".chars() {
            append_chat_character(&mut input, ch);
        }
        assert_eq!(input, "hello team");
    }

    #[test]
    fn online_shortcuts_use_distinct_keys_and_fire_once_per_press() {
        for (key, expected) in [
            (VK_F1, KeyAction::ToggleHud),
            (VK_F2, KeyAction::ToggleMode),
            (VK_F3, KeyAction::OpenChat),
            (VK_F4, KeyAction::OpenCommand),
        ] {
            assert_eq!(key_action(WM_KEYDOWN, key, false, false), expected);
            assert_eq!(key_action(WM_KEYDOWN, key, true, false), KeyAction::Consume);
            assert_eq!(key_action(WM_KEYUP, key, true, false), KeyAction::Consume);
            assert_eq!(key_action(WM_KEYDOWN, key, false, true), KeyAction::Consume);
        }
    }

    #[test]
    fn online_menu_navigation_stays_within_available_rows() {
        let mut menu = OnlineMenu {
            selected: 0, request: 1, directory: DirectoryView::Loading, pad_hints: false,
        };
        menu.move_selection(-1);
        assert_eq!(menu.selected, 0);
        menu.move_selection(4);
        assert_eq!(menu.selected, 1);

        menu.directory = DirectoryView::Ready(vec![BrowserEntry {
            name: "West Pier".into(),
            region: "NA".into(),
            address: "relay.example.invalid:7789".into(),
            fingerprint: "a".repeat(64),
            max_players: 8,
            rules: String::new(),
        }].into());
        menu.move_selection(4);
        assert_eq!(menu.selected, 2);
        menu.move_selection(-1);
        assert_eq!(menu.selected, 1);
    }

    #[test]
    fn online_menu_draws_the_selected_server_above_the_footer() {
        let entries: Vec<_> = (0..17).map(|number| BrowserEntry {
            name: format!("Server {number} with a long name for the available space"),
            region: "North America".into(),
            address: "relay.example.invalid:7789".into(),
            fingerprint: "a".repeat(64),
            max_players: 8,
            rules: "Free roam".into(),
        }).collect();
        let menu = OnlineMenu {
            selected: 18, request: 1, directory: DirectoryView::Ready(entries.into()), pad_hints: true,
        };
        let mut surface = Surface::new();
        for (w, h) in [(320, 200), (1280, 720)] {
            assert!(surface.ensure_size(w, h));
            surface.clear();
            draw_online_menu(&mut surface, w, h, &menu, "Story");
            // The DIB owns w by h pixels, with one top-down row per w pixels.
            let pixels = unsafe { std::slice::from_raw_parts(surface.bits, (w * h) as usize) };
            let margin = (w / 36).max(12) as usize;
            let selected_rows: Vec<_> = pixels.chunks_exact(w as usize).enumerate()
                .filter_map(|(index, row)| (row[margin] == 0xfffa_eaf5).then_some(index)).collect();
            assert_eq!(selected_rows.len(), (h / 15).clamp(20, 60) as usize - 1);
            assert!(selected_rows.last().copied().unwrap() < (h - (h / 15).max(32)) as usize);
        }
    }

    #[test]
    fn larp_shortcuts_and_system_chords_reach_the_original_window() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11, VK_F12, VK_OEM_2, VK_T,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{WM_SYSKEYDOWN, WM_SYSKEYUP};

        for key in [VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11, VK_F12] {
            for msg in [WM_KEYDOWN, WM_KEYUP] {
                assert_eq!(key_action(msg, key, false, false), KeyAction::Forward);
                assert_eq!(key_action(msg, key, false, true), KeyAction::Forward);
            }
        }
        for msg in [WM_SYSKEYDOWN, WM_SYSKEYUP] {
            for key in [VK_F4, VK_RETURN] {
                assert_eq!(key_action(msg, key, false, false), KeyAction::Forward);
                assert_eq!(key_action(msg, key, false, true), KeyAction::Forward);
            }
        }
        for key in [VK_T, VK_OEM_2] {
            assert_eq!(key_action(WM_KEYDOWN, key, false, false), KeyAction::Forward);
            assert_eq!(key_action(WM_KEYDOWN, key, false, true), KeyAction::EditChat);
        }
    }

    #[test]
    fn chat_command_parser_handles_commands_and_chat() {
        assert_eq!(parse_chat_command("/online"), Some(ChatAction::Online));
        assert_eq!(parse_chat_command(" /story "), Some(ChatAction::Story));
        assert_eq!(parse_chat_command("/checkpoint here"), Some(ChatAction::CheckpointHere));
        assert_eq!(parse_chat_command("/servers"), Some(ChatAction::Servers(1)));
        assert_eq!(parse_chat_command("/servers 2"), Some(ChatAction::Servers(2)));
        assert_eq!(parse_chat_command("/servers 0"), None);
        assert_eq!(parse_chat_command("/servers 2 3"), None);
        assert_eq!(
            parse_chat_command("/join larp://relay.example.invalid:7789"),
            Some(ChatAction::Join("larp://relay.example.invalid:7789".into())),
        );
        assert_eq!(
            parse_chat_command("/join 3"),
            Some(ChatAction::JoinListed(3))
        );
        assert_eq!(parse_chat_command("/join 0"), None);
        assert_eq!(
            parse_chat_command("/clock 21 30"),
            Some(ChatAction::Clock(21, 30))
        );
        assert_eq!(parse_chat_command("/time 8"), Some(ChatAction::Clock(8, 0)));
        assert_eq!(parse_chat_command("/clock 24 0"), None);
        assert_eq!(
            parse_chat_command("/weather thunder"),
            Some(ChatAction::Weather(0xb677_829f))
        );
        assert_eq!(
            parse_chat_command("/hit 2 35"),
            Some(ChatAction::Hit(2, 35.0))
        );
        assert_eq!(parse_chat_command("/hit 0 25"), None);
        assert_eq!(parse_chat_command("/help"), Some(ChatAction::Help));
        assert_eq!(parse_chat_command("/race join"), Some(ChatAction::SendChat("/race join".into())));
        assert_eq!(
            parse_chat_command("hello team"),
            Some(ChatAction::SendChat("hello team".into()))
        );
        assert_eq!(parse_chat_command("   "), None);
        assert_eq!(parse_chat_command("/unknown"), None);
    }

    #[test]
    fn premultiply_and_blend_composite_cleanly() {
        assert_eq!(premultiply(0x00ff_8040), 0x0000_0000);
        assert_eq!(premultiply(0xffff_8040), 0xffff_8040);
        let dst = premultiply(0xff00_0000);
        let src = premultiply(0x80ff_ffff);
        let out = blend_over(dst, src);
        assert_eq!(out >> 24, 255);
        let ch = (out >> 16) & 0xff;
        assert!(
            (127..=129).contains(&ch),
            "half-alpha white over black = {ch}"
        );
    }

    #[test]
    fn hud_panels_fit_and_stay_separated_at_test_resolutions() {
        for (w, h) in [(1280, 720), (640, 480)] {
            let layout = hud_layout(w, h, true, 8, 10, true).expect("supported viewport");
            let status = layout.status;
            let feed = layout.feed.expect("chat feed");

            assert!(status.x >= layout.margin && status.y >= layout.margin);
            assert!(status.x + status.w <= w - layout.margin);
            assert!(status.y + status.h <= h - layout.margin);
            assert!(feed.x >= layout.margin && feed.y >= layout.margin);
            assert!(feed.x + feed.w <= w - layout.margin);
            assert!(feed.y + feed.h <= h - layout.margin);
            assert!(status.y + status.h + layout.margin <= feed.y);
            assert_eq!(layout.peer_rows + layout.hidden_peers, 8);
            assert!(layout.feed_lines <= 7);
        }

        assert!(hud_layout(320, 200, true, 8, 0, false).is_none());
    }

    #[test]
    fn game_viewport_uses_centered_widescreen_inside_portrait_windows() {
        assert_eq!(
            game_viewport(1280, 720),
            PanelRect {
                x: 0,
                y: 0,
                w: 1280,
                h: 720
            }
        );
        assert_eq!(
            game_viewport(640, 480),
            PanelRect {
                x: 0,
                y: 0,
                w: 640,
                h: 480
            }
        );
        let portrait = game_viewport(1941, 2171);
        assert_eq!(portrait.w, 1941);
        assert_eq!(portrait.h, 1091);
        assert_eq!(portrait.y, 540);
    }

    #[test]
    fn ellipsize_preserves_unicode_boundaries_and_max_length() {
        assert_eq!(ellipsize("World", 5), "World");
        assert_eq!(ellipsize("世界🙂abc", 5), "世界...");
        assert_eq!(ellipsize("long name", 3), "...");
    }
}
