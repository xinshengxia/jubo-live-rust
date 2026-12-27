pub(super) mod layered {
    include!("../overlay_layered.rs");
}
use super::*;
use crate::hotkeys::FixedOverlayAction;
use std::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
type Hwnd = *mut c_void;
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Point {
    x: i32,
    y: i32,
}
#[repr(C)]
struct HotkeyMessage {
    window: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    point: Point,
    private: u32,
}
#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(callback: unsafe extern "system" fn(Hwnd, isize) -> i32, data: isize) -> i32;
    fn GetWindowThreadProcessId(window: Hwnd, process: *mut u32) -> u32;
    fn GetClientRect(window: Hwnd, rect: *mut Rect) -> i32;
    fn ClientToScreen(window: Hwnd, point: *mut Point) -> i32;
    fn GetForegroundWindow() -> Hwnd;
    fn IsIconic(window: Hwnd) -> i32;
    fn IsWindowVisible(window: Hwnd) -> i32;
    fn GetWindow(window: Hwnd, command: u32) -> Hwnd;
    fn FindWindowW(class: *const u16, title: *const u16) -> Hwnd;
    fn GetWindowLongPtrW(window: Hwnd, index: i32) -> isize;
    fn SetWindowLongPtrW(window: Hwnd, index: i32, value: isize) -> isize;
    fn SetLayeredWindowAttributes(window: Hwnd, color_key: u32, alpha: u8, flags: u32) -> i32;
    fn SetWindowPos(
        window: Hwnd,
        after: Hwnd,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> i32;
    fn ShowWindow(window: Hwnd, command: i32) -> i32;
    fn ShowWindowAsync(window: Hwnd, command: i32) -> i32;
    fn PostMessageW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
    fn RegisterHotKey(window: Hwnd, id: i32, modifiers: u32, key: u32) -> i32;
    fn UnregisterHotKey(window: Hwnd, id: i32) -> i32;
    fn GetAsyncKeyState(key: i32) -> i16;
    fn PeekMessageW(
        message: *mut HotkeyMessage,
        window: Hwnd,
        min: u32,
        max: u32,
        remove: u32,
    ) -> i32;
    fn ScreenToClient(window: Hwnd, point: *mut Point) -> i32;
    fn CallWindowProcW(
        previous: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
        window: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize;
    fn DefWindowProcW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn RegisterClassExW(class: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: *mut c_void,
        instance: *mut c_void,
        param: *mut c_void,
    ) -> Hwnd;
    fn DestroyWindow(window: Hwnd) -> i32;
    fn GetMessageW(message: *mut HotkeyMessage, window: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(message: *const HotkeyMessage) -> i32;
    fn DispatchMessageW(message: *const HotkeyMessage) -> isize;
    fn SetCapture(window: Hwnd) -> Hwnd;
    fn GetCapture() -> Hwnd;
    fn ReleaseCapture() -> i32;
    fn CreateRectRgn(left: i32, top: i32, right: i32, bottom: i32) -> *mut c_void;
    fn CombineRgn(dst: *mut c_void, first: *mut c_void, second: *mut c_void, mode: i32) -> i32;
    fn SetWindowRgn(window: Hwnd, region: *mut c_void, redraw: i32) -> i32;
    fn DeleteObject(object: *mut c_void) -> i32;
    fn LoadCursorW(instance: *mut c_void, name: *const u16) -> *mut c_void;
    fn SetCursor(cursor: *mut c_void) -> *mut c_void;
    fn GetCursorPos(point: *mut Point) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, process: u32) -> *mut c_void;
    fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

use std::sync::atomic::{AtomicIsize, Ordering as AtomicOrdering};

static ORIGINAL_WNDPROC: AtomicIsize = AtomicIsize::new(0);

fn message_point(lparam: isize) -> Point {
    Point {
        x: (lparam & 0xffff) as u16 as i16 as i32,
        y: ((lparam >> 16) & 0xffff) as u16 as i16 as i32,
    }
}

// Only WM_NCHITTEST and WM_MOUSEWHEEL supply screen coordinates.
fn screen_message_to_client(window: Hwnd, lparam: isize) -> Point {
    let mut point = message_point(lparam);
    unsafe {
        ScreenToClient(window, &mut point);
    }
    point
}

/// Selective mouse hit testing: the overlay is normally fully transparent to
/// the mouse; only the painted paid-message cards answer HTCLIENT. Everything
/// else stays HTTRANSPARENT so mpv/PotPlayer keep receiving their input.
unsafe extern "system" fn overlay_window_proc(
    window: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    const WM_MOUSEACTIVATE: u32 = 0x0021;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const HTCLIENT: isize = 1;
    const HTTRANSPARENT: isize = -1;
    match message {
        // Never activate/steal focus from the player window.
        WM_MOUSEACTIVATE => return 3, // MA_NOACTIVATE
        WM_NCHITTEST => {
            let point = screen_message_to_client(window, lparam);
            return if super::interaction_contains(point.x as f32, point.y as f32)
                || super::interaction_bar_hit(point.x as f32, point.y as f32)
            {
                HTCLIENT
            } else {
                HTTRANSPARENT
            };
        }
        WM_LBUTTONDOWN => {
            let point = message_point(lparam);
            if super::begin_native_bar_drag(point.x as f32, point.y as f32) {
                // The scrollbar starts a drag; never treat it as a card click.
                unsafe { SetCapture(window) };
                return 0;
            }
            if super::interaction_contains(point.x as f32, point.y as f32) {
                super::record_native_click(point.x as f32, point.y as f32);
                return 0;
            }
        }
        WM_MOUSEMOVE => {
            let point = message_point(lparam);
            super::move_native_bar_drag(point.y as f32);
            if super::interaction_contains(point.x as f32, point.y as f32) {
                return 0;
            }
        }
        WM_LBUTTONUP => {
            let point = message_point(lparam);
            // Finishing a scrollbar drag must not trigger the card click.
            let dragged = super::end_native_bar_drag(point.y as f32);
            if unsafe { GetCapture() } == window {
                unsafe { ReleaseCapture() };
            }
            if dragged {
                return 0;
            }
            if super::interaction_contains(point.x as f32, point.y as f32) {
                return 0;
            }
        }
        WM_MOUSEWHEEL => {
            let point = screen_message_to_client(window, lparam);
            if super::interaction_contains(point.x as f32, point.y as f32)
                || super::interaction_bar_hit(point.x as f32, point.y as f32)
            {
                let notches = ((wparam >> 16) & 0xffff) as u16 as i16 as f32 / 120.0;
                super::record_native_wheel(notches);
                return 0;
            }
        }
        0x0215 => super::cancel_native_bar_drag(), // WM_CAPTURECHANGED
        _ => {}
    }
    let previous = ORIGINAL_WNDPROC.load(AtomicOrdering::Acquire);
    if previous != 0 {
        let previous: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize =
            unsafe { std::mem::transmute(previous) };
        return unsafe { CallWindowProcW(previous, window, message, wparam, lparam) };
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Installs the hit-testing window procedure once. A recreated HWND (DPI or
/// visibility changes) is re-subclassed by the follow loop.
pub fn install_interaction_subclass(overlay: Hwnd) {
    if overlay.is_null() || ORIGINAL_WNDPROC.load(AtomicOrdering::Acquire) != 0 {
        return;
    }
    let current = unsafe { GetWindowLongPtrW(overlay, -4) };
    if current != 0 {
        ORIGINAL_WNDPROC.store(current, AtomicOrdering::Release);
        unsafe {
            SetWindowLongPtrW(
                overlay,
                -4,
                overlay_window_proc as *const () as usize as isize,
            );
        }
    }
}

fn restore_interaction_subclass(overlay: Hwnd) {
    let previous = ORIGINAL_WNDPROC.swap(0, AtomicOrdering::AcqRel);
    if !overlay.is_null() && previous != 0 {
        unsafe {
            SetWindowLongPtrW(overlay, -4, previous);
        }
    }
}

// ---- paid-message input window -------------------------------------------
//
// The main overlay window stays WS_EX_TRANSPARENT for its whole lifetime.
// WM_NCHITTEST / HTTRANSPARENT only forwards to windows owned by the same
// *thread*, so it never reliably reached PotPlayer (a different process):
// the player lost mouse hover (its fullscreen control bar never appeared)
// and the overlay felt "sometimes click-through". Paid-message input now
// lives in a separate, almost transparent layered window whose
// *window region* is the union of the painted card rectangles. The system
// skips a window outside its region, so every other pixel reaches the
// player natively regardless of process boundaries.

const SC_INPUT_CLASS: &str = "LiveHubRustScInput";
const WM_SYNC_BITMAP_SC: u32 = 0x8001;
static SC_INPUT_HWND: AtomicIsize = AtomicIsize::new(0);
static SC_PLAYER_HWND: AtomicIsize = AtomicIsize::new(0);

fn wake_bitmap_sc_input() {
    let window = SC_INPUT_HWND.load(AtomicOrdering::Acquire) as Hwnd;
    if !window.is_null() {
        unsafe { PostMessageW(window, WM_SYNC_BITMAP_SC, 0, 0) };
    }
}

#[repr(C)]
struct WndClassExW {
    size: u32,
    style: u32,
    wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
    class_extra: i32,
    window_extra: i32,
    instance: *mut c_void,
    icon: *mut c_void,
    cursor: *mut c_void,
    background: *mut c_void,
    menu_name: *const u16,
    class_name: *const u16,
    icon_small: *mut c_void,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Posts a WM_MOUSEMOVE to the player so a card never swallows the hover
/// that shows PotPlayer's fullscreen control bar.
unsafe fn forward_player_mouse_move(window: Hwnd, local: Point) {
    let player = SC_PLAYER_HWND.load(AtomicOrdering::Acquire) as Hwnd;
    if player.is_null() {
        return;
    }
    let mut screen = local;
    let mut player_local = local;
    unsafe {
        if ClientToScreen(window, &mut screen) == 0 {
            return;
        }
        player_local = screen;
        if ScreenToClient(player, &mut player_local) == 0 {
            return;
        }
    }
    let packed =
        ((player_local.x as isize) & 0xffff) | (((player_local.y as isize) & 0xffff) << 16);
    unsafe {
        PostMessageW(player, 0x0200, 0, packed);
    }
}

unsafe extern "system" fn sc_input_proc(
    window: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    const WM_SETCURSOR: u32 = 0x0020;
    const WM_MOUSEACTIVATE: u32 = 0x0021;
    const WM_ERASEBKGND: u32 = 0x0014;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const HTCLIENT_WORD: usize = 1;
    match message {
        WM_MOUSEACTIVATE => return 3, // MA_NOACTIVATE
        WM_ERASEBKGND => return 1,
        WM_SETCURSOR => {
            if (lparam as usize) & 0xffff == HTCLIENT_WORD {
                let mut point = Point::default();
                unsafe {
                    if GetCursorPos(&mut point) != 0 {
                        let mut local = point;
                        if ScreenToClient(window, &mut local) != 0 {
                            let x = local.x as f32;
                            let y = local.y as f32;
                            let cursor = if super::interaction_bar_hit(x, y) {
                                LoadCursorW(std::ptr::null_mut(), 32645 as *const u16) // IDC_SIZENS
                            } else if super::interaction_contains(x, y) {
                                LoadCursorW(std::ptr::null_mut(), 32649 as *const u16) // IDC_HAND
                            } else {
                                LoadCursorW(std::ptr::null_mut(), 32512 as *const u16) // IDC_ARROW
                            };
                            SetCursor(cursor);
                        }
                    }
                }
                return 1;
            }
        }
        WM_LBUTTONDOWN => {
            let point = message_point(lparam);
            if super::begin_native_bar_drag(point.x as f32, point.y as f32) {
                unsafe { SetCapture(window) };
                return 0;
            }
            if super::interaction_contains(point.x as f32, point.y as f32) {
                super::record_native_click(point.x as f32, point.y as f32);
                return 0;
            }
        }
        WM_MOUSEMOVE => {
            let point = message_point(lparam);
            super::move_native_bar_drag(point.y as f32);
            unsafe { forward_player_mouse_move(window, point) };
            if super::interaction_contains(point.x as f32, point.y as f32) {
                return 0;
            }
        }
        WM_LBUTTONUP => {
            let point = message_point(lparam);
            let dragged = super::end_native_bar_drag(point.y as f32);
            if unsafe { GetCapture() } == window {
                unsafe { ReleaseCapture() };
            }
            if dragged {
                return 0;
            }
            if super::interaction_contains(point.x as f32, point.y as f32) {
                return 0;
            }
        }
        WM_MOUSEWHEEL => {
            let point = screen_message_to_client(window, lparam);
            if super::interaction_contains(point.x as f32, point.y as f32)
                || super::interaction_bar_hit(point.x as f32, point.y as f32)
            {
                let notches = ((wparam >> 16) & 0xffff) as u16 as i16 as f32 / 120.0;
                super::record_native_wheel(notches);
                return 0;
            }
        }
        0x0215 => super::cancel_native_bar_drag(), // WM_CAPTURECHANGED
        0x0010 => {
            // WM_CLOSE: end the message loop through DestroyWindow.
            unsafe { DestroyWindow(window) };
            return 0;
        }
        _ => {}
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Spawns the dedicated thread that owns the transparent input window. The
/// window needs its own blocking message pump, otherwise clicks and wheel
/// messages would only be handled once every follow-loop tick.
pub fn spawn_sc_input_thread() {
    let _ = thread::Builder::new()
        .name("overlay-sc-input".into())
        .spawn(|| unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class_name = wide(SC_INPUT_CLASS);
            let mut class: WndClassExW = std::mem::zeroed();
            class.size = std::mem::size_of::<WndClassExW>() as u32;
            class.wnd_proc = Some(sc_input_proc);
            class.instance = instance;
            class.class_name = class_name.as_ptr();
            RegisterClassExW(&class);
            let window_name = wide("LiveHub SC input");
            // WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
            let ex_style = 0x0008_0000 | 0x0000_0080 | 0x0800_0000;
            let window = CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                window_name.as_ptr(),
                0x8000_0000, // WS_POPUP
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            );
            if window.is_null() {
                diag_log("sc-input: CreateWindowExW failed");
                return;
            }
            // Windows skips alpha-zero layered windows during mouse hit testing.
            if SetLayeredWindowAttributes(window, 0, 1, 2) == 0 {
                DestroyWindow(window);
                diag_log("sc-input: layered window setup failed");
                return;
            }
            SC_INPUT_HWND.store(window as isize, AtomicOrdering::Release);
            let mut message: HotkeyMessage = std::mem::zeroed();
            let mut bitmap_signature = None;
            loop {
                let got = GetMessageW(&mut message, std::ptr::null_mut(), 0, 0);
                if got <= 0 {
                    break;
                }
                if message.window == window && message.message == WM_SYNC_BITMAP_SC {
                    // Resolve readiness on the window's thread so a queued follow tick
                    // cannot show an old region after a failed submission has hidden it.
                    if let Some((overlay, player, area)) = layered::sc_input_target()
                        && IsWindowVisible(overlay) != 0
                        && window_cloaked(player) == Some(false)
                        && client_area(overlay) == Some(area)
                        && client_area(player) == Some(area)
                    {
                        sync_sc_input(overlay, player, &area, true, &mut bitmap_signature, true);
                    } else {
                        hide_bitmap_sc_input(window);
                    }
                    continue;
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            SC_INPUT_HWND.store(0, AtomicOrdering::Release);
            diag_log("sc-input: message loop ended");
        });
}

fn region_signature(regions: &[[f32; 4]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for rect in regions {
        for value in rect {
            for byte in value.to_bits().to_le_bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }
    hash ^ (regions.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

fn hide_bitmap_sc_input(window: Hwnd) {
    unsafe {
        ReleaseCapture();
        ShowWindow(window, 0);
    }
}

/// Keeps the transparent input window glued to the overlay client area and
/// clips it to the painted card rectangles. Cache the last region so an
/// unchanged layout does not rebuild it.
fn sync_sc_input(
    overlay: Hwnd,
    player: Hwnd,
    area: &ClientArea,
    visible: bool,
    last_signature: &mut Option<u64>,
    bitmap: bool,
) {
    SC_PLAYER_HWND.store(
        if visible { player as isize } else { 0 },
        AtomicOrdering::Release,
    );
    let window = SC_INPUT_HWND.load(AtomicOrdering::Acquire) as Hwnd;
    if window.is_null() {
        return;
    }
    let regions = super::interaction_regions();
    if !visible || regions.is_empty() {
        if bitmap {
            hide_bitmap_sc_input(window);
        } else {
            unsafe { ShowWindowAsync(window, 0) };
        }
        return;
    }
    let signature = region_signature(&regions);
    if Some(signature) != *last_signature {
        let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
        if region.is_null() {
            return;
        }
        for rect in &regions {
            let piece = unsafe {
                CreateRectRgn(
                    rect[0].round() as i32,
                    rect[1].round() as i32,
                    rect[2].round() as i32,
                    rect[3].round() as i32,
                )
            };
            if piece.is_null() {
                unsafe { DeleteObject(region) };
                return;
            }
            let combined = unsafe {
                let result = CombineRgn(region, region, piece, 2); // RGN_OR
                DeleteObject(piece);
                result
            };
            if combined == 0 {
                unsafe { DeleteObject(region) };
                return;
            }
        }
        if unsafe { SetWindowRgn(window, region, 1) } == 0 {
            unsafe { DeleteObject(region) };
            return;
        }
        *last_signature = Some(signature);
    }
    // The visible overlay passes through mouse input. Keep this clipped
    // window immediately below it, above the player, without activating it.
    unsafe {
        const WS_EX_TOPMOST: isize = 8;
        if GetWindowLongPtrW(overlay, -20) & WS_EX_TOPMOST == 0
            && GetWindowLongPtrW(window, -20) & WS_EX_TOPMOST != 0
        {
            SetWindowPos(window, -2_isize as Hwnd, 0, 0, 0, 0, 0x0013);
        }
        SetWindowPos(
            window,
            overlay,
            area.left,
            area.top,
            area.width,
            area.height,
            0x0010 | 0x0040,
        ); // SWP_NOACTIVATE | SWP_SHOWWINDOW
    }
}

pub fn close_sc_input_window() {
    let window = SC_INPUT_HWND.load(AtomicOrdering::Acquire) as Hwnd;
    if window.is_null() {
        return;
    }
    unsafe { PostMessageW(window, 0x0010, 0, 0) }; // WM_CLOSE
}

pub struct PlayerProcess {
    handle: usize,
    pid: u32,
}
impl PlayerProcess {
    pub fn open(pid: u32) -> Result<Self> {
        // SYNCHRONIZE only: enough to detect termination, no process mutation.
        let handle = unsafe { OpenProcess(0x0010_0000, 0, pid) };
        ensure!(!handle.is_null(), "无法监视播放器进程；播放器可能已经退出");
        Ok(Self {
            handle: handle as usize,
            pid,
        })
    }
    fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle as *mut c_void, 0) == 0x102 }
    }
}
impl Drop for PlayerProcess {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle as *mut c_void);
        }
    }
}

pub fn shutdown_guard(process: PlayerProcess, cancel: Cancellation) {
    let state = std::env::var_os(ENV_MPV_STATE).map(std::path::PathBuf::from);
    let mut next_media_check = Instant::now();
    loop {
        let detached = state.as_deref().is_some_and(|path| {
            if Instant::now() < next_media_check {
                return false;
            }
            next_media_check = Instant::now() + Duration::from_millis(500);
            mpv_overlay_detached(path, process.pid)
        });
        if detached || !process.alive() {
            cancel.cancel();
            thread::sleep(Duration::from_secs(2));
            std::process::exit(0);
        }
        if cancel.is_cancelled() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

struct Hotkeys {
    down: [bool; 4],
}
impl Hotkeys {
    fn new() -> Self {
        Self { down: [false; 4] }
    }
    /// Fixed F7/F8/F9/F10 keys.
    ///
    /// The legacy C# overlay registered these with RegisterHotKey, but
    /// PotPlayer (and other foreground apps) can already own some of the
    /// combos; the old best-effort registration then failed silently. Polling
    /// the asynchronous key state from the 50 ms follow loop is independent of
    /// who owns focus or a conflicting registration; only presses while our
    /// player is foreground are turned into actions.
    fn update(&mut self, active: bool, registered: [bool; 4], sender: &SyncSender<OverlayHotkey>) {
        for index in 0..4 {
            // A key owned by RegisterHotKey already arrived as WM_HOTKEY and
            // must not be counted twice; polling it here would fire the action
            // a second time (and is unnecessary because the OS swallowed it).
            if registered[index] {
                self.down[index] = false;
                continue;
            }
            let down = unsafe { GetAsyncKeyState(0x76 + index as i32) as u16 & 0x8000 != 0 };
            if active && down && !self.down[index] {
                let action = match index {
                    0 => Some(OverlayHotkey::FontSmaller),
                    1 => Some(OverlayHotkey::FontLarger),
                    2 => Some(OverlayHotkey::ToggleDanmaku),
                    3 => Some(OverlayHotkey::ToggleSuperChat),
                    _ => None,
                };
                if let Some(action) = action {
                    let _ = sender.try_send(action);
                }
            }
            self.down[index] = down;
        }
    }
    fn clear(&mut self) {
        self.down = [false; 4];
    }
}
impl Drop for Hotkeys {
    fn drop(&mut self) {
        self.clear();
    }
}

struct Search {
    pid: u32,
    window: Hwnd,
    area: i64,
}
unsafe extern "system" fn find_callback(window: Hwnd, data: isize) -> i32 {
    // EnumWindows invokes this synchronously while Search is alive.
    let search = unsafe { &mut *(data as *mut Search) };
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
    }
    if pid == search.pid
        && unsafe { IsWindowVisible(window) } != 0
        && unsafe { GetWindow(window, 4) }.is_null()
    {
        if let Some(area) = client_area(window) {
            let size = i64::from(area.width) * i64::from(area.height);
            if size > search.area {
                search.area = size;
                search.window = window;
            }
        }
    }
    1
}
fn player_window(pid: u32) -> Hwnd {
    let mut search = Search {
        pid,
        window: std::ptr::null_mut(),
        area: 0,
    };
    unsafe {
        EnumWindows(find_callback, (&mut search as *mut Search) as isize);
    }
    search.window
}

// Task View can composite unowned tool windows into every desktop thumbnail
// while the player on the current desktop remains fully visible to DWM.
fn task_view_active(foreground: Hwnd, pid: u32) -> bool {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetShellWindow, GetWindowRect,
    };

    let mut shell_pid = 0;
    // SAFETY: All handles are borrowed. Window queries can fail during a
    // foreground change or shell restart; then use the normal follow policy.
    unsafe {
        let shell = GetShellWindow();
        if pid == 0
            || shell.is_null()
            || GetWindowThreadProcessId(shell, &mut shell_pid) == 0
            || shell_pid != pid
        {
            return false;
        }
        let mut name = [0u16; 64];
        let len = GetClassNameW(foreground, name.as_mut_ptr(), name.len() as i32);
        let mut rect = RECT::default();
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONULL);
        if len <= 0
            || monitor.is_null()
            || GetWindowRect(foreground, &mut rect) == 0
            || GetMonitorInfoW(monitor, &mut info) == 0
        {
            return false;
        }
        let bounds = info.rcMonitor;
        let covers = rect.left <= bounds.left
            && rect.top <= bounds.top
            && rect.right >= bounds.right
            && rect.bottom >= bounds.bottom;
        crate::window_policy::is_task_view(
            shell_pid,
            pid,
            &String::from_utf16_lossy(&name[..len as usize]),
            covers,
        )
    }
}

// The shell cloaks windows on an inactive virtual desktop without clearing
// WS_VISIBLE. Query DWM independently of Win32 visibility and foreground.
pub(crate) fn window_cloaked(window: Hwnd) -> Option<bool> {
    type DwmGetWindowAttribute = unsafe extern "system" fn(Hwnd, u32, *mut c_void, u32) -> i32;
    static GET_ATTRIBUTE: OnceLock<Option<DwmGetWindowAttribute>> = OnceLock::new();
    const DWMWA_CLOAKED: u32 = 14;
    if window.is_null() {
        return None;
    }
    let get_attribute = (*GET_ATTRIBUTE.get_or_init(|| {
        // Load the system DLL once and keep its handle alive for the cached export.
        let library = unsafe {
            LoadLibraryExW(
                wide("dwmapi.dll").as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if library.is_null() {
            return None;
        }
        let export = unsafe { GetProcAddress(library, c"DwmGetWindowAttribute".as_ptr().cast()) }?;
        // SAFETY: the named export has the documented DwmGetWindowAttribute signature.
        Some(unsafe { std::mem::transmute::<_, DwmGetWindowAttribute>(export) })
    }))?;
    let mut flags = 0_u32;
    // SAFETY: DWMWA_CLOAKED writes a DWORD bitmask to the supplied buffer.
    let result = unsafe {
        get_attribute(
            window,
            DWMWA_CLOAKED,
            (&mut flags as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    (result >= 0).then_some(flags != 0)
}

/// Client rect origin in virtual-screen coordinates: monitors left of the
/// primary produce negative coordinates and SetWindowPos accepts them as-is.
fn client_area(window: Hwnd) -> Option<ClientArea> {
    let mut rect = Rect::default();
    let mut point = Point::default();
    if unsafe { GetClientRect(window, &mut rect) } == 0
        || unsafe { ClientToScreen(window, &mut point) } == 0
    {
        return None;
    }
    Some(ClientArea {
        left: point.x,
        top: point.y,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    })
}

/// Follow the player window using only this process's overlay window.
/// The player's window handle is re-resolved after minimize/restore, fullscreen
/// transitions or a window recreation; the client rect is re-read every tick so
/// resizes are picked up without touching the player. Mouse input passes
/// through the overlay (WS_EX_TRANSPARENT) and it never activates.
pub fn follow(
    process: PlayerProcess,
    windows: layered::Windows,
    ctx: &egui::Context,
    cancel: &Cancellation,
    fatal: &FatalSlot,
    hotkey_sender: SyncSender<OverlayHotkey>,
    shared: super::SharedOptions,
) {
    let mut hotkeys = Hotkeys::new();
    // Configurable global hotkeys (legacy 11 Hotkey* bindings). Registered and
    // polled from this same thread: RegisterHotKey posts WM_HOTKEY to the
    // calling thread's queue.
    let mut global_hotkeys = crate::hotkeys::GlobalHotkeys::new();
    let mut configured_active = false;
    let mut applied_hotkey_version = u64::MAX;
    let mut last_hotkey_retry = Instant::now();
    let mut last_fixed_active = false;
    let mut last_fixed_retry = Instant::now() - Duration::from_secs(3);
    let mut live_options = super::OverlaySettings::default();
    let mut last_hide_reason: Option<crate::window_policy::HideReason> = None;
    let diag_force_show = super::diag_force_show_from(|key| std::env::var(key).ok());
    let overlay = windows.visible as Hwnd;
    let renderer = windows.renderer as Hwnd;
    let mut style_set = false;
    let bitmap = overlay != renderer;
    let mut last_present_log = Instant::now();
    let mut target: Hwnd = std::ptr::null_mut();
    let mut shown = false;
    let mut window_missing_since = None;
    // Dedicated thread + window for paid-message input; the main window keeps
    // WS_EX_TRANSPARENT so the player always receives its own mouse input.
    spawn_sc_input_thread();
    let mut sc_input_signature = None;
    while !cancel.is_cancelled() {
        let fatal_notice = super::fatal_notice(fatal);
        if let Some(notice) = &fatal_notice {
            if super::follow_exit_after_fatal(notice.since.elapsed()) {
                cancel.cancel();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                break;
            }
        }
        if !process.alive() {
            diag_log("follow: player process exited; requesting close");
            cancel.cancel();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            break;
        }
        let mut owner_pid = 0;
        unsafe {
            GetWindowThreadProcessId(overlay, &mut owner_pid);
        }
        if owner_pid != std::process::id() {
            cancel.cancel();
            break;
        }
        install_interaction_subclass(overlay);
        if !bitmap {
            let native_style = unsafe { GetWindowLongPtrW(overlay, -20) };
            // The overlay window is mouse-transparent for its whole lifetime.
            // Paid-message hit testing used to clear WS_EX_TRANSPARENT and answer
            // WM_NCHITTEST with HTTRANSPARENT outside the cards, but that only
            // forwards inside the same thread: PotPlayer (another process) lost
            // the hover that reveals its fullscreen control bar. Input for cards
            // now lives in a separate window clipped to the card rects
            // (see spawn_sc_input_thread), so the main window can stay transparent.
            let passthrough = true;
            let mut desired = native_style & !(0x20 | 0x0004_0000);
            desired |= 0x0800_0000 | 0x80; // NOACTIVATE | TOOLWINDOW
            if passthrough {
                desired |= 0x20; // TRANSPARENT
            }
            let tracked = 0x0800_0000 | 0x20 | 0x80;
            if !style_set
                || (native_style & tracked) != (desired & tracked)
                || (native_style & 0x0004_0000) != 0
            {
                unsafe {
                    SetWindowLongPtrW(overlay, -20, desired);
                    // winit cursor passthrough adds WS_EX_LAYERED. Windows does
                    // not composite a newly layered window until its attributes
                    // are initialized, even when OpenGL has rendered pixels.
                    // Keep full window alpha; egui supplies per-pixel opacity.
                    SetLayeredWindowAttributes(overlay, 0, 255, 0x2); // LWA_ALPHA
                }
                style_set = true;
            }
        }
        // A cloaked window still belongs to this playback. Keep it attached
        // across desktop switches, even when the shell also hides the HWND.
        let mut target_pid = 0;
        unsafe { GetWindowThreadProcessId(target, &mut target_pid) };
        let mut cloaked = if target_pid == process.pid {
            window_cloaked(target)
        } else {
            None
        };
        if target_pid != process.pid
            || (cloaked != Some(true) && unsafe { IsWindowVisible(target) } == 0)
        {
            target = player_window(process.pid);
            cloaked = window_cloaked(target);
        }
        let window_uncloaked = cloaked == Some(false);
        if target.is_null() {
            let missing = window_missing_since.get_or_insert_with(Instant::now);
            if missing.elapsed() >= Duration::from_secs(30) {
                cancel.cancel();
                break;
            }
        } else {
            window_missing_since = None;
        }
        let mut foreground_pid = 0;
        let foreground = unsafe { GetForegroundWindow() };
        unsafe {
            GetWindowThreadProcessId(foreground, &mut foreground_pid);
        }
        let task_view = task_view_active(foreground, foreground_pid);
        // Pick up settings published by the egui app (hot reload / hotkeys).
        let (version, options) = {
            match shared.lock() {
                Ok(guard) => (guard.version, guard.options.clone()),
                Err(_) => (applied_hotkey_version, live_options.clone()),
            }
        };
        live_options = options;
        let owns_hotkeys = live_options.behavior.hotkeys_enabled
            && window_uncloaked
            && foreground_pid == process.pid;
        if version != applied_hotkey_version || configured_active != owns_hotkeys {
            applied_hotkey_version = version;
            configured_active = owns_hotkeys;
            if owns_hotkeys {
                let errors = global_hotkeys.apply(&live_options.hotkeys);
                for error in errors {
                    let line = format!("global hotkey: {error}");
                    diag_log(&line);
                    overlay_log(crate::diag::Level::Warn, &line);
                }
            } else {
                global_hotkeys.clear();
            }
        }
        // A registration can fail transiently (another program holds the
        // combo during a fullscreen transition). Retry instead of leaving the
        // hotkeys dead for the whole session.
        if owns_hotkeys
            && !global_hotkeys.errors().is_empty()
            && last_hotkey_retry.elapsed() >= Duration::from_secs(2)
        {
            last_hotkey_retry = Instant::now();
            for error in global_hotkeys.apply(&live_options.hotkeys) {
                let line = format!("global hotkey retry: {error}");
                diag_log(&line);
                overlay_log(crate::diag::Level::Warn, &line);
            }
        }
        // Fixed F7-F10: register them with RegisterHotKey **only while the
        // player owns the foreground**, so the OS swallows them from PotPlayer
        // (F9 used to open the player's browser panel, F7 its playback control)
        // while they do not disturb any other application. For a key the
        // registration could not take over (another program owns it), the
        // asynchronous poll below keeps the action working as a fallback.
        let fixed_active = owns_hotkeys;
        if fixed_active != last_fixed_active
            || (fixed_active && last_fixed_retry.elapsed() >= Duration::from_secs(2))
        {
            last_fixed_active = fixed_active;
            last_fixed_retry = Instant::now();
            for error in global_hotkeys.set_fixed_active(fixed_active) {
                let line = format!("fixed hotkey: {error}");
                diag_log(&line);
                overlay_log(crate::diag::Level::Warn, &line);
            }
        }
        let fixed_registered = [
            global_hotkeys.fixed_registered(FixedOverlayAction::FontSmaller),
            global_hotkeys.fixed_registered(FixedOverlayAction::FontLarger),
            global_hotkeys.fixed_registered(FixedOverlayAction::ToggleDanmaku),
            global_hotkeys.fixed_registered(FixedOverlayAction::ToggleSuperChat),
        ];
        for event in global_hotkeys.poll_events() {
            let Some(mapped) = super::active_overlay_hotkey(event, owns_hotkeys) else {
                continue;
            };
            if hotkey_sender.try_send(mapped).is_err() {
                break;
            }
        }
        hotkeys.update(fixed_active, fixed_registered, &hotkey_sender);
        let area = if target.is_null() {
            None
        } else {
            client_area(target)
        };
        // A terminal receiver error can ignore the foreground policy, but
        // its message still belongs to this player's desktop.
        let force_visible = fatal_notice.is_some();
        // Legacy window policy: default mode shows the overlay whenever the
        // player window is visible (foreground irrelevant); AlwaysOnTop may
        // hide it when HideWhenNotForeground is on. The diagnostic force-show
        // switch counts as "our own window is foreground" so offline
        // acceptance runs keep the old relaxed behaviour.
        let policy = crate::window_policy::WindowPolicy::from(&live_options);
        let state = crate::window_policy::PlayerWindowState {
            process_alive: true,
            window_exists: !target.is_null(),
            window_visible: !target.is_null() && unsafe { IsWindowVisible(target) } != 0,
            window_uncloaked,
            task_view,
            minimized: !target.is_null() && unsafe { IsIconic(target) } != 0,
            foreground_player: foreground_pid == process.pid,
            foreground_overlay: diag_force_show || foreground_pid == std::process::id(),
        };
        let decision = crate::window_policy::decide(
            policy,
            &state,
            area.map(|area| {
                crate::window_policy::ClientArea::new(area.left, area.top, area.width, area.height)
            }),
        );
        if decision.hide_reason != last_hide_reason {
            last_hide_reason = decision.hide_reason;
            if let Some(reason) = decision.hide_reason {
                let line = format!("window policy: hidden ({reason:?})");
                diag_log(&line);
                overlay_log(crate::diag::Level::Debug, &line);
            }
        }
        let previously_shown = shown;
        let visible = window_uncloaked && !task_view && (force_visible || decision.visible);
        if bitmap {
            layered::follow_sc_target(overlay, target, area.filter(|_| visible));
        }
        if visible {
            if let Some(area) = area {
                if bitmap {
                    layered::sync_renderer(renderer, target, area, ctx);
                }
                unsafe {
                    let mut flags = 0x0010 | 0x0040 | 0x4000; // NOACTIVATE | SHOWWINDOW | ASYNCWINDOWPOS
                    let mut insert_after = std::ptr::null_mut();
                    match decision.z_order {
                        crate::window_policy::ZOrderAction::Topmost => {
                            insert_after = -1_isize as Hwnd; // HWND_TOPMOST
                        }
                        crate::window_policy::ZOrderAction::AbovePlayer => {
                            const WS_EX_TOPMOST: isize = 8;
                            const HWND_NOTOPMOST: Hwnd = -2_isize as Hwnd;
                            let topmost =
                                |window| GetWindowLongPtrW(window, -20) & WS_EX_TOPMOST != 0;
                            let player_topmost = topmost(target);
                            if !player_topmost && topmost(overlay) {
                                // The previous sibling can be the overlay
                                // itself. Demote before testing adjacency.
                                insert_after = HWND_NOTOPMOST;
                            } else {
                                let mut above = GetWindow(target, 3); // GW_HWNDPREV
                                let input = SC_INPUT_HWND.load(AtomicOrdering::Acquire) as Hwnd;
                                if !input.is_null() && above == input {
                                    above = GetWindow(input, 3);
                                }
                                if above == overlay {
                                    flags |= 0x0004; // NOZORDER
                                    above = std::ptr::null_mut();
                                } else if !player_topmost && !above.is_null() && topmost(above) {
                                    // The player already leads its Z-order group.
                                    above = HWND_NOTOPMOST;
                                }
                                insert_after = above;
                            }
                        }
                        crate::window_policy::ZOrderAction::None => {
                            flags |= 0x0004; // NOZORDER
                        }
                    }
                    // Avoid asynchronous move/resize messages when the overlay is already
                    // visible, aligned and in the correct z-order above its player.
                    if !shown || flags & 0x0004 == 0 || client_area(overlay) != Some(area) {
                        SetWindowPos(
                            overlay,
                            insert_after,
                            area.left,
                            area.top,
                            area.width,
                            area.height,
                            flags,
                        );
                    }
                }
            }
            if !shown {
                unsafe {
                    ShowWindowAsync(overlay, 4);
                }
            } // SHOWNOACTIVATE
            shown = true;
        } else if shown || unsafe { IsWindowVisible(overlay) } != 0 {
            // eframe may show its window after the first paint without the
            // follow thread ever marking it as shown.
            unsafe {
                ShowWindowAsync(overlay, 0);
            }
            shown = false;
        }
        let sc_area = match area {
            Some(area) => area,
            None => ClientArea {
                left: 0,
                top: 0,
                width: 0,
                height: 0,
            },
        };
        if bitmap {
            wake_bitmap_sc_input();
        } else {
            sync_sc_input(
                overlay,
                target,
                &sc_area,
                visible && area.is_some(),
                &mut sc_input_signature,
                false,
            );
        }
        // Preserve the visible follow/redraw cadence and wake a newly shown window.
        if visible != previously_shown {
            if bitmap {
                layered::visibility_changed();
            }
            ctx.request_repaint();
        } else if visible && !bitmap {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        if bitmap && last_present_log.elapsed() >= Duration::from_secs(10) {
            layered::log_health(visible);
            last_present_log = Instant::now();
        }
        thread::sleep(Duration::from_millis(50));
    }
    close_sc_input_window();
    restore_interaction_subclass(overlay);
    // Close the eframe host on its event-loop thread; it owns the bitmap window too.
    unsafe {
        PostMessageW(renderer, 0x0010, 0, 0);
    }
}
