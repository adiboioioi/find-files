use crate::admin;
use crate::index::{Catalog, Exclusions, Indexer, ResultRow, Status};
use crate::matching::Cursor;
use crate::popup::{
    self, COLLAPSED_HEIGHT, EXPANDED_HEIGHT, NO_RESULTS_HEIGHT, OUTSIDE_CLICK, OUTSIDE_KEY,
    OutsideClicks, POPUP_WIDTH, SETTINGS_HEIGHT,
};
use crate::preview::{self, FilePreview, IconCache};
use crate::storage::{self, Hotkey, Settings};
use crate::win::{self, wide};
use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::windows::io::FromRawHandle;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemServices::{SS_ENDELLIPSIS, SS_RIGHT};
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
    MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TITLE: &str = "Find Files";
const CLASS: &str = "FindFiles.Popup.1";
const TRAY: u32 = WM_APP + 10;
const SHOW: u32 = WM_APP + 11;
const EXIT: u32 = WM_APP + 12;
const ANSWER_READY: u32 = WM_APP + 14;
const PREVIEW_READY: u32 = WM_APP + 15;
const SHELL_READY: u32 = WM_APP + 17;
const TIMER: usize = 1;
const DEBOUNCE_TIMER: usize = 2;
const DEBOUNCE_MS: u32 = 25;
const ID_SEARCH: u16 = 100;
const ID_RESULTS: u16 = 101;
const ID_SETTINGS: u16 = 102;
const ID_SAVE: u16 = 103;
const ID_BACK: u16 = 104;
const ID_HOTKEY: u16 = 105;
const ID_EXCLUDE: u16 = 106;
const ID_STARTUP: u16 = 107;
const ID_STATUS: u16 = 109;
const MENU_OPEN: usize = 200;
const MENU_SETTINGS: usize = 201;
const MENU_REBUILD: usize = 202;
const MENU_ADMIN: usize = 203;
const MENU_EXIT: usize = 204;
// Solid dark graphite Spotlight palette
const PANEL: COLORREF = rgb(34, 34, 36);
const CARD_BG: COLORREF = rgb(44, 44, 48);
const SURFACE: COLORREF = rgb(48, 48, 52);
const FIELD: COLORREF = rgb(36, 36, 40);
const INK: COLORREF = rgb(245, 245, 247);
const SECONDARY: COLORREF = rgb(224, 224, 230);
const MUTED: COLORREF = rgb(176, 176, 184);
const HAIRLINE: COLORREF = rgb(78, 78, 86);
const RIM_LIGHT: COLORREF = rgb(120, 120, 128);
const SKELETON_BASE: COLORREF = rgb(58, 58, 63);
const SKELETON_PEAK: COLORREF = rgb(86, 86, 94);
const SELECTION: COLORREF = rgb(10, 102, 204);
const SELECTION_PRESSED: COLORREF = rgb(8, 84, 170);
const ICON_TINT: COLORREF = rgb(200, 200, 208);

const SPLIT_X: i32 = 304;
const BAR_HEIGHT: i32 = 56;
const FOOTER_HEIGHT: i32 = 32;
const ROW_HEIGHT: i32 = 34;
const HEADER_HEIGHT: i32 = 24;
const PILL_WIDTH: i32 = 82;

static UI_HWND: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());
static SEARCH_HWND: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());
static PANEL_BRUSH: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());
static FIELD_BRUSH: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());

#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeyFeedback {
    Idle,
    Recording,
    Recorded,
    Invalid,
}

const fn rgb(red: u32, green: u32, blue: u32) -> COLORREF {
    red | (green << 8) | (blue << 16)
}

pub(crate) fn run() -> io::Result<()> {
    let directory = storage::data_dir()?;
    let mut identity = DefaultHasher::new();
    directory.hash(&mut identity);
    let instance_id = format!("{:016x}", identity.finish());
    let mutex = wide(format!("Local\\FindFiles-{instance_id}"));
    let prop_name = format!("FindFiles.Instance.{instance_id}");
    // SAFETY: The GUI and its controls are created, used and destroyed on this thread.
    // The state pointer stays live for the entire window and is never used after WM_NCDESTROY.
    unsafe {
        if admin::integrity_elevated(GetCurrentProcess())? {
            return Err(io::Error::other(
                "Start Find Files normally. Use Administrator Search from the tray when needed.",
            ));
        }
        let guard = CreateMutexW(null(), 0, mutex.as_ptr());
        if guard.is_null() {
            return Err(io::Error::last_os_error());
        }
        let already_open = GetLastError() == ERROR_ALREADY_EXISTS;
        let _guard = std::os::windows::io::OwnedHandle::from_raw_handle(guard);
        let class = wide(CLASS);
        if already_open {
            let existing = find_scoped_window(&class, &prop_name)
                .unwrap_or_else(|| FindWindowW(class.as_ptr(), wide(TITLE).as_ptr()));
            if !existing.is_null() {
                PostMessageW(existing, SHOW, 0, 0);
            }
            return Ok(());
        }
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let controls = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        };
        win::check(InitCommonControlsEx(&controls))?;
        let instance = GetModuleHandleW(null());
        let window_class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: app_icon(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if RegisterClassExW(&window_class) == 0 {
            return Err(io::Error::last_os_error());
        }
        let settings = storage::read_settings(&directory).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "Indexing stopped to preserve your exclusions. Check {}. {error}",
                    directory.join("settings.json").display()
                ),
            )
        })?;
        let state = Box::new(RefCell::new(Ui::new(directory, settings, prop_name)));
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_CONTROLPARENT,
            class.as_ptr(),
            wide(TITLE).as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_THICKFRAME | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            832,
            488,
            null_mut(),
            null_mut(),
            instance,
            (&*state as *const RefCell<Ui>).cast(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let initialized = state.borrow_mut().initialize(hwnd);
        if let Err(error) = initialized {
            DestroyWindow(hwnd);
            return Err(error);
        }
        let missing_shortcut = state.borrow().slot.is_none();
        if missing_shortcut || !std::env::args_os().any(|arg| arg == "--tray") {
            state.borrow_mut().show(missing_shortcut);
            if missing_shortcut {
                win::box_error(
                    hwnd,
                    "Your shortcut is unavailable. Choose a different shortcut in Settings.",
                );
            }
        }
        let mut message = MSG::default();
        loop {
            match GetMessageW(&mut message, null_mut(), 0, 0) {
                -1 => return Err(io::Error::last_os_error()),
                0 => break,
                _ => {}
            }
            if state.borrow_mut().key(&message) {
                let pending_hk = state.borrow_mut().pending_hotkey_text.take();
                if let Some(label) = pending_hk {
                    let hk = state.borrow().controls.hotkey;
                    set_text(hk, &label);
                    let len = label.encode_utf16().count();
                    SendMessageW(hk, EM_SETSEL, len, len as isize);
                }
                continue;
            }
            let editing = state.borrow().editing;
            if editing && IsDialogMessageW(hwnd, &message) != 0 {
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: The main window associates a live RefCell with its GWLP_USERDATA. Using
    // try_borrow_mut allows native synchronous callbacks to reenter without aliasing UI state.
    unsafe {
        if message == WM_NCCALCSIZE && wparam != 0 {
            return 0;
        }
        if message == WM_NCHITTEST {
            return HTCLIENT as isize;
        }
        if message == EXIT {
            DestroyWindow(hwnd);
            return 0;
        }
        if message == WM_NCCREATE {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Ui>;
        if let Some(state) = pointer.as_ref() {
            if let Ok(mut ui) = state.try_borrow_mut() {
                if let Some(result) = ui.dispatch(message, wparam, lparam) {
                    return result;
                }
            } else {
                // Re-entrant synchronous child/paint message while RefCell<Ui> is borrowed
                // (e.g. during Ctrl+,, Ctrl+S, Esc, ShowWindow, SetFocus, MoveWindow, or MessageBoxW).
                // Never fall through to DefWindowProcW's white background brush in dark mode.
                match message {
                    WM_ERASEBKGND => return 1,
                    WM_CTLCOLOREDIT => {
                        let field = FIELD_BRUSH.load(Ordering::Acquire);
                        let panel = PANEL_BRUSH.load(Ordering::Acquire);
                        if !panel.is_null() && !field.is_null() {
                            let is_search = (lparam as HWND) == SEARCH_HWND.load(Ordering::Acquire);
                            let (bg, brush) = if is_search {
                                (PANEL, panel)
                            } else {
                                (FIELD, field)
                            };
                            SetBkColor(wparam as HDC, bg);
                            SetTextColor(wparam as HDC, INK);
                            return brush as isize;
                        }
                    }
                    WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                        let panel = PANEL_BRUSH.load(Ordering::Acquire);
                        if !panel.is_null() {
                            SetBkMode(wparam as HDC, TRANSPARENT as i32);
                            SetTextColor(wparam as HDC, INK);
                            return panel as isize;
                        }
                    }
                    _ => {}
                }
            }
        }
        if message == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

struct Request {
    after: Option<Cursor>,
    id: u64,
    generation: u64,
    text: String,
}

struct Answer {
    next: Option<Cursor>,
    id: u64,
    generation: u64,
    rows: Vec<ResultRow>,
}

#[derive(Default)]
struct Controls {
    title: HWND,
    search: HWND,
    list: HWND,
    settings: HWND,
    status: HWND,
    keys: HWND,
    hotkey_label: HWND,
    hotkey: HWND,
    startup: HWND,
    exclusion_label: HWND,
    exclusions: HWND,
    save: HWND,
    back: HWND,
}

struct PreviewRequest {
    id: u64,
    path: PathBuf,
    directory: bool,
    type_name: String,
}

struct PreviewAnswer {
    id: u64,
    path: PathBuf,
    info: FilePreview,
}

struct Ui {
    hwnd: HWND,
    controls: Controls,
    fonts: [HFONT; 6],
    panel: HBRUSH,
    field: HBRUSH,
    outside_clicks: Option<OutsideClicks>,
    tray_added: bool,
    tray_retry: Instant,
    taskbar_created: u32,
    slot: Option<i32>,
    directory: PathBuf,
    prop_name: String,
    settings: Settings,
    active_exclusions: Exclusions,
    startup_checked: bool,
    editing: bool,
    catalog: Arc<Catalog>,
    indexer: Indexer,
    status: Status,
    rows: Vec<ResultRow>,
    selected_index: Option<usize>,
    scroll_y: i32,
    reset_scroll: bool,
    pages: Vec<Cursor>,
    next_page: Option<Cursor>,
    scrollbar_track: RECT,
    scrollbar_thumb: RECT,
    dragging_thumb: Option<(i32, i32)>,
    hover_scrollbar: bool,
    hover_row: Option<usize>,
    hotkey_focused: bool,
    hotkey_feedback: HotkeyFeedback,
    pending_hotkey_text: Option<String>,
    icons: IconCache,
    preview_cache: Option<(PathBuf, FilePreview)>,
    preview_tx: mpsc::Sender<PreviewRequest>,
    preview_rx: mpsc::Receiver<PreviewAnswer>,
    preview_req_id: Arc<AtomicU64>,
    open_rect: RECT,
    reveal_rect: RECT,
    pressed_action: Option<bool>,
    wheel_accum: i32,
    shimmer_phase: f32,
    animations_enabled: bool,
    queries: mpsc::Sender<Request>,
    answers: mpsc::Receiver<Answer>,
    request_id: Arc<AtomicU64>,
    pending: bool,
    debounced_query: bool,
    timer_ms: u32,
    generation: u64,
    refresh_at: Instant,
    admin: Option<(admin::Session, mpsc::Receiver<admin::Update>)>,
    admin_status: String,
    note: Option<String>,
    status_text: String,
    shell_epoch: u64,
    shell_tx: mpsc::Sender<(u64, Result<(), String>)>,
    shell_rx: mpsc::Receiver<(u64, Result<(), String>)>,
    last_activate: Option<Instant>,
}

impl Ui {
    fn new(directory: PathBuf, settings: Settings, prop_name: String) -> Self {
        let catalog = Arc::new(Catalog::default());
        let indexer = Indexer::start(
            Arc::clone(&catalog),
            directory.clone(),
            settings.exclusions.clone(),
        );
        let (queries, requested) = mpsc::channel::<Request>();
        let (answered, answers) = mpsc::channel();
        let request_id = Arc::new(AtomicU64::new(0));
        let worker_id = Arc::clone(&request_id);
        let worker_catalog = Arc::clone(&catalog);
        thread::spawn(move || {
            while let Ok(mut request) = requested.recv() {
                for newer in requested.try_iter() {
                    request = newer;
                }
                let stale = || worker_id.load(Ordering::Acquire) != request.id;
                let (rows, next) =
                    worker_catalog.page(&request.text, request.after.as_ref(), stale);
                if !stale() {
                    let sent = answered
                        .send(Answer {
                            next,
                            id: request.id,
                            generation: request.generation,
                            rows,
                        })
                        .is_ok();
                    if !sent {
                        break;
                    }
                    let target = UI_HWND.load(Ordering::Acquire);
                    if !target.is_null() {
                        // SAFETY: target is the live UI window handle cleared in WM_DESTROY.
                        unsafe { PostMessageW(target, ANSWER_READY, 0, 0) };
                    }
                }
            }
        });
        let (preview_tx, preview_req_rx) = mpsc::channel::<PreviewRequest>();
        let (preview_ans_tx, preview_rx) = mpsc::channel::<PreviewAnswer>();
        let preview_req_id = Arc::new(AtomicU64::new(0));
        let p_worker_id = Arc::clone(&preview_req_id);
        thread::spawn(move || {
            while let Ok(mut req) = preview_req_rx.recv() {
                for newer in preview_req_rx.try_iter() {
                    req = newer;
                }
                if p_worker_id.load(Ordering::Acquire) != req.id {
                    continue;
                }
                let info = preview::inspect(&req.path, req.directory, &req.type_name);
                if p_worker_id.load(Ordering::Acquire) != req.id {
                    continue;
                }
                if preview_ans_tx
                    .send(PreviewAnswer {
                        id: req.id,
                        path: req.path,
                        info,
                    })
                    .is_err()
                {
                    break;
                }
                let target = UI_HWND.load(Ordering::Acquire);
                if !target.is_null() {
                    // SAFETY: target is the live UI window handle cleared in WM_DESTROY.
                    unsafe { PostMessageW(target, PREVIEW_READY, 0, 0) };
                }
            }
        });
        let (shell_tx, shell_rx) = mpsc::channel();
        Self {
            hwnd: null_mut(),
            controls: Controls::default(),
            fonts: [null_mut(); 6],
            panel: null_mut(),
            field: null_mut(),
            outside_clicks: None,
            tray_added: false,
            tray_retry: Instant::now(),
            taskbar_created: 0,
            slot: None,
            directory,
            prop_name,
            active_exclusions: Exclusions::new(settings.exclusions.iter().cloned()),
            settings,
            startup_checked: false,
            editing: false,
            catalog,
            indexer,
            status: Status {
                indexing: true,
                ..Status::default()
            },
            rows: Vec::new(),
            selected_index: None,
            scroll_y: 0,
            reset_scroll: false,
            pages: Vec::new(),
            next_page: None,
            scrollbar_track: RECT::default(),
            scrollbar_thumb: RECT::default(),
            dragging_thumb: None,
            hover_scrollbar: false,
            hover_row: None,
            hotkey_focused: false,
            hotkey_feedback: HotkeyFeedback::Idle,
            pending_hotkey_text: None,
            icons: IconCache::default(),
            preview_cache: None,
            preview_tx,
            preview_rx,
            preview_req_id,
            open_rect: RECT::default(),
            reveal_rect: RECT::default(),
            pressed_action: None,
            wheel_accum: 0,
            shimmer_phase: 0.0,
            animations_enabled: client_animations_enabled(),
            queries,
            answers,
            request_id,
            pending: false,
            debounced_query: false,
            timer_ms: 0,
            generation: 0,
            refresh_at: Instant::now(),
            admin: None,
            admin_status: String::new(),
            note: None,
            status_text: String::new(),
            shell_epoch: 0,
            shell_tx,
            shell_rx,
            last_activate: None,
        }
    }

    fn initialize(&mut self, hwnd: HWND) -> io::Result<()> {
        self.hwnd = hwnd;
        UI_HWND.store(hwnd, Ordering::Release);
        // SAFETY: Tag this instance with a property scoped to its LOCALAPPDATA directory hash.
        unsafe { SetPropW(hwnd, wide(&self.prop_name).as_ptr(), 1usize as HANDLE) };
        self.refresh_contrast_brushes();
        let child = |class, name, style, ex, id| create_child(hwnd, class, name, style, ex, id);
        self.controls = Controls {
            title: child("STATIC", TITLE, 0, WS_EX_TRANSPARENT, 0)?,
            search: child("EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, 0, ID_SEARCH)?,
            list: child(
                "LISTBOX",
                "Search results",
                WS_TABSTOP
                    | LBS_HASSTRINGS as u32
                    | LBS_OWNERDRAWVARIABLE as u32
                    | LBS_NOTIFY as u32
                    | LBS_NOINTEGRALHEIGHT as u32,
                0,
                ID_RESULTS,
            )?,
            settings: child(
                "BUTTON",
                "Settings",
                WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                ID_SETTINGS,
            )?,
            status: child("STATIC", "Starting index", SS_ENDELLIPSIS, 0, ID_STATUS)?,
            keys: child(
                "STATIC",
                "Enter  Open    Ctrl+Enter  Show in Explorer    Esc  Hide",
                SS_RIGHT,
                WS_EX_TRANSPARENT,
                0,
            )?,
            hotkey_label: child(
                "STATIC",
                "Global shortcut (click box and press keys)",
                0,
                WS_EX_TRANSPARENT,
                0,
            )?,
            hotkey: child("EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, 0, ID_HOTKEY)?,
            startup: child(
                "BUTTON",
                "Start at sign-in",
                WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                ID_STARTUP,
            )?,
            exclusion_label: child(
                "STATIC",
                "Exclude folders or drives (one absolute path per line, such as D:\\)",
                0,
                WS_EX_TRANSPARENT,
                0,
            )?,
            exclusions: child(
                "EDIT",
                "",
                WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
                0,
                ID_EXCLUDE,
            )?,
            save: child(
                "BUTTON",
                "Save settings",
                WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                ID_SAVE,
            )?,
            back: child(
                "BUTTON",
                "Back to search",
                WS_TABSTOP | BS_OWNERDRAW as u32,
                0,
                ID_BACK,
            )?,
        };
        SEARCH_HWND.store(self.controls.search, Ordering::Release);
        let corner = DWMWCP_ROUND;
        // SAFETY: All child windows are live and the DWM property points to a live value.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&corner as *const i32).cast(),
                size_of_val(&corner) as u32,
            );
            if !self.field.is_null() {
                let unthemed = wide("");
                let dark_explorer = wide("DarkMode_Explorer");
                for edit in [self.controls.search, self.controls.hotkey] {
                    SetWindowTheme(edit, unthemed.as_ptr(), unthemed.as_ptr());
                }
                // Apply Windows 11 dark-mode scrollbar theme to the multiline exclusions box.
                SetWindowTheme(self.controls.exclusions, dark_explorer.as_ptr(), null());
            }
            self.taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
            SendMessageW(self.controls.search, EM_SETLIMITTEXT, 512, 0);
            SendMessageW(self.controls.hotkey, EM_SETLIMITTEXT, 64, 0);
            SendMessageW(self.controls.exclusions, EM_SETLIMITTEXT, 131_072, 0);
        }
        self.tray(NIM_ADD);
        if !self.tray_added {
            self.note
                .get_or_insert_with(|| "The tray icon could not be created.".into());
        }
        let hotkey = storage::parse_hotkey(&self.settings.hotkey)
            .or_else(|| storage::parse_hotkey("Ctrl+Alt+Space"));
        if let Some(hotkey) = hotkey {
            if self.register(&hotkey, 1) {
                self.slot = Some(1);
            } else {
                self.note = Some(format!(
                    "{} unavailable. Change it in Settings. {}",
                    hotkey.label,
                    io::Error::last_os_error()
                ));
            }
        }
        self.configure_fonts();
        self.set_view(false);
        self.sync_timer();
        Ok(())
    }

    fn dispatch(&mut self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_ERASEBKGND => return Some(1),
            WM_CTLCOLORSTATIC if self.dark_view() => {
                // SAFETY: The control passes its paint DC for the duration of this message.
                let hwnd = lparam as HWND;
                let color = if hwnd == self.controls.status
                    || hwnd == self.controls.hotkey_label
                    || hwnd == self.controls.exclusion_label
                {
                    MUTED
                } else {
                    INK
                };
                unsafe {
                    SetBkMode(wparam as HDC, TRANSPARENT as i32);
                    SetTextColor(wparam as HDC, color);
                }
                return Some(self.panel as isize);
            }
            WM_CTLCOLORBTN if self.dark_view() => {
                unsafe {
                    SetBkMode(wparam as HDC, TRANSPARENT as i32);
                    SetTextColor(wparam as HDC, INK);
                }
                return Some(self.panel as isize);
            }
            WM_CTLCOLOREDIT if !self.field.is_null() => {
                let edit = lparam as HWND;
                if edit == self.controls.search {
                    unsafe {
                        SetBkColor(wparam as HDC, PANEL);
                        SetTextColor(wparam as HDC, INK);
                    }
                    return Some(self.panel as isize);
                }
                unsafe {
                    SetBkColor(wparam as HDC, FIELD);
                    SetTextColor(wparam as HDC, INK);
                }
                return Some(self.field as isize);
            }
            WM_DRAWITEM if wparam == ID_STARTUP as usize => {
                // SAFETY: WM_DRAWITEM supplies this structure for the lifetime of dispatch.
                let item = unsafe { (lparam as *const DRAWITEMSTRUCT).as_ref() }?;
                self.draw_checkbox(item, "Start at sign-in", self.startup_checked);
                return Some(1);
            }
            WM_DRAWITEM
                if wparam == ID_SETTINGS as usize
                    || wparam == ID_SAVE as usize
                    || wparam == ID_BACK as usize =>
            {
                // SAFETY: WM_DRAWITEM supplies this structure for the lifetime of dispatch.
                let item = unsafe { (lparam as *const DRAWITEMSTRUCT).as_ref() }?;
                let label = match wparam as u16 {
                    ID_SAVE => "Save settings",
                    ID_BACK => "Back to search",
                    _ => "Settings",
                };
                let primary = wparam as u16 == ID_SAVE;
                self.draw_button(item, label, primary);
                return Some(1);
            }
            WM_PAINT => {
                self.paint();
            }
            WM_LBUTTONDOWN if !self.editing && self.visible() => {
                let pt = POINT {
                    x: (lparam as i16) as i32,
                    y: ((lparam >> 16) as i16) as i32,
                };
                if !self.rows.is_empty() && rect_contains(self.scrollbar_thumb, pt) {
                    self.dragging_thumb = Some((pt.y, self.scroll_y));
                    unsafe { SetCapture(self.hwnd) };
                    self.invalidate_list();
                } else if !self.rows.is_empty() && rect_contains(self.scrollbar_track, pt) {
                    let track_h = (self.scrollbar_track.bottom - self.scrollbar_track.top).max(1);
                    let thumb_h = (self.scrollbar_thumb.bottom - self.scrollbar_thumb.top).max(1);
                    let dpi = self.dpi();
                    let scale = |v| v * dpi / 96;
                    let max_scroll = self.max_scroll_y(self.list_viewport_height(scale), scale);
                    let usable = (track_h - thumb_h).max(1);
                    let rel = (pt.y - self.scrollbar_track.top - thumb_h / 2).clamp(0, usable);
                    self.scroll_y = ((rel as f32 / usable as f32) * max_scroll as f32 + 0.5) as i32;
                    self.dragging_thumb = Some((pt.y, self.scroll_y));
                    unsafe { SetCapture(self.hwnd) };
                    self.invalidate_list();
                } else if let Some(index) = self.row_at_point(pt) {
                    self.select(index);
                    unsafe { SetFocus(self.controls.search) };
                } else {
                    self.pressed_action = if rect_contains(self.open_rect, pt) {
                        Some(false)
                    } else if rect_contains(self.reveal_rect, pt) {
                        Some(true)
                    } else {
                        None
                    };
                    if self.pressed_action.is_some() {
                        self.invalidate_preview_buttons();
                    }
                }
            }
            WM_LBUTTONDBLCLK if !self.editing && self.visible() => {
                let pt = POINT {
                    x: (lparam as i16) as i32,
                    y: ((lparam >> 16) as i16) as i32,
                };
                if let Some(index) = self.row_at_point(pt) {
                    self.select(index);
                    self.activate(false);
                }
            }
            WM_MOUSEMOVE if !self.editing && self.visible() => {
                let pt = POINT {
                    x: (lparam as i16) as i32,
                    y: ((lparam >> 16) as i16) as i32,
                };
                if let Some((grab_y, start_scroll)) = self.dragging_thumb {
                    let track_h = (self.scrollbar_track.bottom - self.scrollbar_track.top).max(1);
                    let thumb_h = (self.scrollbar_thumb.bottom - self.scrollbar_thumb.top).max(1);
                    let usable = (track_h - thumb_h).max(1);
                    let dpi = self.dpi();
                    let scale = |v| v * dpi / 96;
                    let max_scroll = self.max_scroll_y(self.list_viewport_height(scale), scale);
                    let delta_px = ((pt.y - grab_y) as f32 / usable as f32) * max_scroll as f32;
                    let next = (start_scroll + delta_px.round() as i32).clamp(0, max_scroll);
                    if next != self.scroll_y {
                        self.scroll_y = next;
                        self.invalidate_list();
                    }
                } else {
                    let over_sb = !self.rows.is_empty() && rect_contains(self.scrollbar_track, pt);
                    let next_hover = if over_sb { None } else { self.row_at_point(pt) };
                    if over_sb != self.hover_scrollbar || next_hover != self.hover_row {
                        self.hover_scrollbar = over_sb;
                        self.hover_row = next_hover;
                        self.invalidate_list();
                    }
                }
            }
            WM_LBUTTONUP if !self.editing && self.visible() => {
                let pt = POINT {
                    x: (lparam as i16) as i32,
                    y: ((lparam >> 16) as i16) as i32,
                };
                if self.dragging_thumb.take().is_some() {
                    unsafe { ReleaseCapture() };
                    self.invalidate_list();
                }
                let pressed = self.pressed_action.take();
                if pressed.is_some() {
                    self.invalidate_preview_buttons();
                }
                match pressed {
                    Some(false) if rect_contains(self.open_rect, pt) => self.activate(false),
                    Some(true) if rect_contains(self.reveal_rect, pt) => self.activate(true),
                    _ => {}
                }
            }
            WM_LBUTTONDOWN if self.editing && self.visible() => {
                let pt = POINT {
                    x: (lparam as i16) as i32,
                    y: ((lparam >> 16) as i16) as i32,
                };
                let scale = |v| v * self.dpi() / 96;
                let mut area = RECT::default();
                // SAFETY: self.hwnd and its child hotkey control are live during message dispatch.
                unsafe {
                    GetClientRect(self.hwnd, &mut area);
                    let width = area.right.max(scale(400));
                    let card_pad = scale(24);
                    let card_inner = scale(16);
                    let pill_w = scale(216);
                    let pill_rect = RECT {
                        left: width - card_pad - card_inner - pill_w,
                        top: scale(84),
                        right: width - card_pad - card_inner,
                        bottom: scale(116),
                    };
                    if rect_contains(pill_rect, pt) {
                        SetFocus(self.controls.hotkey);
                    } else {
                        SetFocus(self.hwnd);
                    }
                }
            }
            WM_CAPTURECHANGED => {
                if self.dragging_thumb.take().is_some() {
                    self.invalidate_list();
                }
            }
            WM_TIMER if wparam == TIMER => self.tick(),
            WM_TIMER if wparam == DEBOUNCE_TIMER => {
                unsafe { KillTimer(self.hwnd, DEBOUNCE_TIMER) };
                self.debounced_query = false;
                if !self.editing {
                    let query = text(self.controls.search);
                    if !query.trim().is_empty() {
                        self.dispatch_query(query);
                    }
                }
            }
            ANSWER_READY => self.drain_answers(),
            PREVIEW_READY => self.drain_previews(),
            SHELL_READY => self.drain_shell(),
            WM_HOTKEY if self.slot == Some(wparam as i32) => {
                if self.visible() {
                    self.hide();
                } else {
                    self.show(false);
                }
            }
            SHOW => self.show(false),
            OUTSIDE_CLICK if self.visible() => {
                let position = POINT {
                    x: wparam as i32,
                    y: lparam as i32,
                };
                if unsafe { IsWindowEnabled(self.hwnd) } != 0
                    && !popup::on_tray_icon(self.hwnd, position)
                {
                    self.hide();
                }
            }
            OUTSIDE_KEY if self.visible() => {
                if unsafe { IsWindowEnabled(self.hwnd) } != 0
                    && !self.matches_registered_hotkey(wparam as u32)
                {
                    self.hide();
                }
            }
            WM_ACTIVATE if wparam & 0xffff == WA_INACTIVE as usize && self.visible() => {
                let next = lparam as HWND;
                let mut cursor = POINT::default();
                let on_tray = unsafe { GetCursorPos(&mut cursor) != 0 }
                    && popup::on_tray_icon(self.hwnd, cursor);
                if unsafe { IsWindowEnabled(self.hwnd) } != 0
                    && !on_tray
                    && (next.is_null() || unsafe { GetAncestor(next, GA_ROOTOWNER) } != self.hwnd)
                {
                    self.hide();
                }
            }
            WM_DWMCOMPOSITIONCHANGED | WM_SETTINGCHANGE => {
                self.sync_theme();
                unsafe { InvalidateRect(self.hwnd, null(), 1) };
            }
            WM_DEVICECHANGE
                if matches!(
                    wparam as u32,
                    DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE | DBT_DEVNODES_CHANGED
                ) =>
            {
                self.indexer.mounts();
                if self.admin.is_some() {
                    self.end_admin();
                }
            }
            WM_COMMAND => {
                let id = (wparam & 0xffff) as u16;
                let notification = (wparam >> 16) as u32 & 0xffff;
                match id {
                    ID_SEARCH if notification == EN_CHANGE => self.query_changed(),
                    ID_RESULTS if notification == LBN_DBLCLK => self.activate(false),
                    ID_RESULTS if notification == LBN_SELCHANGE => {
                        self.selection_changed();
                        // Keep keyboard focus in the search bar so users can keep typing after clicking a row.
                        if !self.editing {
                            unsafe { SetFocus(self.controls.search) };
                        }
                    }
                    ID_HOTKEY if notification == EN_SETFOCUS => {
                        self.hotkey_focused = true;
                        self.hotkey_feedback = HotkeyFeedback::Recording;
                        self.invalidate_hotkey_band();
                    }
                    ID_HOTKEY if notification == EN_KILLFOCUS => {
                        self.hotkey_focused = false;
                        if self.hotkey_feedback == HotkeyFeedback::Recording {
                            self.hotkey_feedback = HotkeyFeedback::Idle;
                        }
                        self.invalidate_hotkey_band();
                    }
                    ID_SETTINGS => self.set_view(true),
                    ID_BACK => self.set_view(false),
                    ID_SAVE => self.save(),
                    ID_STARTUP => {
                        self.startup_checked = !self.startup_checked;
                        unsafe { InvalidateRect(self.controls.startup, null(), 0) };
                    }
                    _ => return None,
                }
            }
            TRAY => match lparam as u32 {
                WM_LBUTTONUP if self.visible() => self.hide(),
                WM_LBUTTONUP => self.show(false),
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    self.hide();
                    self.menu();
                }
                _ => {}
            },
            WM_SIZE => self.layout(),
            WM_DPICHANGED => {
                // SAFETY: WM_DPICHANGED supplies a suggested rectangle valid during dispatch.
                if let Some(area) = unsafe { (lparam as *const RECT).as_ref() } {
                    unsafe {
                        SetWindowPos(
                            self.hwnd,
                            null_mut(),
                            area.left,
                            area.top,
                            area.right - area.left,
                            area.bottom - area.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                }
                self.configure_fonts();
                self.resize_to_content();
                self.layout();
            }
            WM_CLOSE => self.hide(),
            WM_ENDSESSION if wparam != 0 => {
                // SAFETY: Destroy the popup so WM_DESTROY posts quit and Indexer::drop flushes dirty state.
                unsafe { DestroyWindow(self.hwnd) };
            }
            WM_DESTROY => {
                UI_HWND.store(null_mut(), Ordering::Release);
                SEARCH_HWND.store(null_mut(), Ordering::Release);
                PANEL_BRUSH.store(null_mut(), Ordering::Release);
                FIELD_BRUSH.store(null_mut(), Ordering::Release);
                self.outside_clicks = None;
                unsafe { RemovePropW(self.hwnd, wide(&self.prop_name).as_ptr()) };
                self.tray(NIM_DELETE);
                if let Some(slot) = self.slot {
                    unsafe { UnregisterHotKey(self.hwnd, slot) };
                }
                self.end_admin();
                unsafe {
                    KillTimer(self.hwnd, TIMER);
                    KillTimer(self.hwnd, DEBOUNCE_TIMER);
                    if !self.panel.is_null() {
                        DeleteObject(self.panel);
                    }
                    if !self.field.is_null() {
                        DeleteObject(self.field);
                    }
                    for font in self.fonts.into_iter().filter(|font| !font.is_null()) {
                        DeleteObject(font);
                    }
                    PostQuitMessage(0);
                }
            }
            registered if registered != 0 && registered == self.taskbar_created => {
                self.tray_added = false;
                self.tray(NIM_ADD);
                self.sync_timer();
            }
            _ => return None,
        }
        Some(0)
    }

    fn dpi(&self) -> i32 {
        // SAFETY: The popup HWND remains live.
        (unsafe { GetDpiForWindow(self.hwnd) } as i32).max(96)
    }

    fn configure_fonts(&mut self) {
        let dpi = self.dpi();
        let old = self.fonts;
        // SAFETY: Fonts are created on the UI thread, assigned synchronously, and replaced
        // controls stop using the old font before it is deleted.
        // Fonts:
        // 0: UI body (13px regular)
        // 1: Search bar (22px regular)
        // 2: Settings title / preview title (16px semibold)
        // 3: Result row selected (13px medium)
        // 4: Small meta / keycaps (12px regular)
        // 5: Section headers (11px semibold)
        unsafe {
            for (i, (height, weight)) in [
                (13, FW_NORMAL),
                (22, FW_NORMAL),
                (16, FW_SEMIBOLD),
                (13, FW_MEDIUM),
                (12, FW_NORMAL),
                (11, FW_SEMIBOLD),
            ]
            .into_iter()
            .enumerate()
            {
                self.fonts[i] = CreateFontW(
                    -height * dpi / 96,
                    0,
                    0,
                    0,
                    weight as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    0,
                    0,
                    CLEARTYPE_QUALITY as u32,
                    0,
                    wide("Segoe UI").as_ptr(),
                );
            }
            for (control, font) in [
                (self.controls.title, 2),
                (self.controls.search, 1),
                (self.controls.list, 0),
                (self.controls.status, 4),
                (self.controls.keys, 4),
                (self.controls.settings, 0),
                (self.controls.hotkey_label, 4),
                (self.controls.hotkey, 0),
                (self.controls.startup, 0),
                (self.controls.exclusion_label, 4),
                (self.controls.exclusions, 0),
                (self.controls.save, 0),
                (self.controls.back, 0),
            ] {
                SendMessageW(control, WM_SETFONT, self.fonts[font] as usize, 1);
            }
            for font in old.into_iter().filter(|font| !font.is_null()) {
                DeleteObject(font);
            }
        }
    }

    fn layout(&self) {
        if self.controls.search.is_null() {
            return;
        }
        let scale = |value| value * self.dpi() / 96;
        let mut area = RECT::default();
        // SAFETY: Bounds and child HWNDs belong to the live popup.
        unsafe {
            GetClientRect(self.hwnd, &mut area);
            let width = area.right.max(scale(400));
            let height = area.bottom;
            let at = |control, x, y, w, h| {
                MoveWindow(control, x, y, w, h, 0);
            };
            // Search bar occupies the top 56 DIP directly (no header row).
            let right_reserve = if self.status.indexing && !self.editing {
                scale(PILL_WIDTH + 24)
            } else {
                scale(20)
            };
            at(
                self.controls.search,
                scale(48),
                scale(13),
                (width - scale(48) - right_reserve).max(scale(120)),
                scale(30),
            );
            // Hide native LISTBOX visually — it stays synced silently as a backing store for
            // accessibility/automation (`LB_GETCOUNT`), while the custom double-buffered list
            // in paint() eliminates overlap/flicker and provides smooth drag scrolling.
            ShowWindow(self.controls.list, SW_HIDE);
            ShowWindow(self.controls.status, SW_HIDE);
            ShowWindow(self.controls.keys, SW_HIDE);
            // Settings labels are painted directly in paint() to prevent synchronous
            // WM_CTLCOLORSTATIC white-bar glitches during shortcut recording.
            ShowWindow(self.controls.title, SW_HIDE);
            ShowWindow(self.controls.hotkey_label, SW_HIDE);
            ShowWindow(self.controls.exclusion_label, SW_HIDE);
            let card_pad = scale(24);
            let card_inner = scale(16);
            let pill_w = scale(216);
            let pill_right = width - card_pad - card_inner;
            let pill_left = pill_right - pill_w;
            at(
                self.controls.hotkey,
                pill_left + scale(10),
                scale(91),
                (pill_w - scale(20)).max(scale(80)),
                scale(20),
            );
            at(
                self.controls.startup,
                width - card_pad - card_inner - scale(44),
                scale(144),
                scale(44),
                scale(24),
            );
            let ex_left = card_pad + scale(14);
            let ex_right = width - card_pad - scale(14);
            at(
                self.controls.exclusions,
                ex_left + scale(8),
                scale(246),
                (ex_right - ex_left - scale(16)).max(scale(120)),
                (height - scale(334)).max(scale(40)),
            );
            at(
                self.controls.back,
                card_pad,
                height - scale(44),
                scale(128),
                scale(32),
            );
            at(
                self.controls.save,
                width - card_pad - scale(128),
                height - scale(44),
                scale(128),
                scale(32),
            );
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    fn dark_view(&self) -> bool {
        !self.panel.is_null()
    }

    fn is_loading(&self) -> bool {
        self.status.indexing || self.pending
    }

    fn content_height(&self, editing: bool) -> i32 {
        if editing {
            SETTINGS_HEIGHT
        } else if text(self.controls.search).trim().is_empty() {
            COLLAPSED_HEIGHT
        } else if self.rows.is_empty() && !self.is_loading() {
            NO_RESULTS_HEIGHT
        } else {
            EXPANDED_HEIGHT
        }
    }

    fn resize_to_content(&self) {
        let mut changed = false;
        if self.visible() {
            let mut area = RECT::default();
            let dpi = self.dpi();
            if let Some(work) = work_area(self.hwnd) {
                let desired = popup::place(
                    work,
                    POPUP_WIDTH * dpi / 96,
                    self.content_height(self.editing) * dpi / 96,
                    dpi,
                );
                // SAFETY: The popup is live and the position comes from its monitor's work area.
                unsafe {
                    GetWindowRect(self.hwnd, &mut area);
                    if (area.left, area.top, area.right, area.bottom)
                        != (desired.left, desired.top, desired.right, desired.bottom)
                    {
                        changed = true;
                        SetWindowPos(
                            self.hwnd,
                            null_mut(),
                            desired.left,
                            desired.top,
                            desired.right - desired.left,
                            desired.bottom - desired.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            }
        }
        if changed {
            self.layout();
        }
    }

    fn show(&mut self, settings: bool) {
        let was_visible = self.visible();
        // SAFETY: All Win32 window operations run on the popup's UI thread.
        unsafe {
            if !was_visible {
                if let Some((work, dpi)) = work_area_for_show(self.dpi()) {
                    let old_dpi = self.dpi();
                    let area = popup::place(
                        work,
                        POPUP_WIDTH * dpi / 96,
                        self.content_height(settings) * dpi / 96,
                        dpi,
                    );
                    SetWindowPos(
                        self.hwnd,
                        HWND_TOPMOST,
                        area.left,
                        area.top,
                        area.right - area.left,
                        area.bottom - area.top,
                        SWP_SHOWWINDOW,
                    );
                    if self.dpi() != old_dpi {
                        self.configure_fonts();
                    }
                } else {
                    ShowWindow(self.hwnd, SW_SHOW);
                }
            }
            SetForegroundWindow(self.hwnd);
        }
        if self.editing != settings || !was_visible {
            self.set_view(settings);
        }
        if self.outside_clicks.is_none() {
            self.outside_clicks = OutsideClicks::watch(self.hwnd);
        }
        if !settings {
            if !was_visible && !text(self.controls.search).trim().is_empty() {
                if let Some(status) = self.catalog.status() {
                    self.status = status;
                }
                if self.generation != self.status.generation {
                    // A hidden result may have been deleted or its volume detached.
                    self.render_rows(Vec::new());
                    self.query_changed();
                } else {
                    self.selection_changed();
                }
            }
            unsafe {
                SetFocus(self.controls.search);
                if !was_visible {
                    SendMessageW(self.controls.search, EM_SETSEL, 0, -1);
                }
            }
            self.update_status();
        }
        self.sync_timer();
    }

    fn sync_timer(&mut self) {
        if self.hwnd.is_null() {
            return;
        }
        let desired = if self.visible() {
            80
        } else if self.admin.is_some() {
            250
        } else if !self.tray_added {
            5000
        } else {
            0
        };
        if desired != self.timer_ms {
            // SAFETY: self.hwnd is live; TIMER is also killed on WM_DESTROY.
            unsafe {
                if desired == 0 {
                    KillTimer(self.hwnd, TIMER);
                } else {
                    SetTimer(self.hwnd, TIMER, desired, None);
                }
            }
            self.timer_ms = desired;
        }
    }

    fn stop_drag(&mut self) {
        if self.dragging_thumb.take().is_some() {
            // A new query or view can arrive before WM_LBUTTONUP.
            unsafe {
                if GetCapture() == self.hwnd {
                    ReleaseCapture();
                }
            }
        }
    }

    fn hide(&mut self) {
        self.stop_drag();
        self.shell_epoch = self.shell_epoch.wrapping_add(1);
        self.outside_clicks = None;
        self.wheel_accum = 0;
        self.pressed_action = None;
        self.debounced_query = false;
        unsafe { KillTimer(self.hwnd, DEBOUNCE_TIMER) };
        if self.editing {
            self.editing = false;
            if self.slot.is_none()
                && let Some(hotkey) = storage::parse_hotkey(&self.settings.hotkey)
                && self.register(&hotkey, 1)
            {
                self.slot = Some(1);
            }
        }
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        self.sync_timer();
    }

    fn matches_registered_hotkey(&self, vk: u32) -> bool {
        if self.slot.is_none() {
            return false;
        }
        let Some(hotkey) = storage::parse_hotkey(&self.settings.hotkey) else {
            return false;
        };
        // SAFETY: Querying modifier key state requires no buffers or ownership.
        let (ctrl, alt, shift) = unsafe {
            (
                GetAsyncKeyState(i32::from(VK_CONTROL)) < 0,
                GetAsyncKeyState(i32::from(VK_MENU)) < 0,
                GetAsyncKeyState(i32::from(VK_SHIFT)) < 0,
            )
        };
        hotkey_matches_input(&hotkey, vk, ctrl, alt, shift)
    }

    fn refresh_contrast_brushes(&mut self) {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // SAFETY: The contrast structure matches SPI_GETHIGHCONTRAST.
        let use_dark = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&mut contrast as *mut HIGHCONTRASTW).cast(),
                0,
            ) != 0
                && contrast.dwFlags & HCF_HIGHCONTRASTON == 0
        };
        if use_dark && self.panel.is_null() {
            unsafe {
                self.panel = CreateSolidBrush(PANEL);
                self.field = CreateSolidBrush(FIELD);
            }
            PANEL_BRUSH.store(self.panel, Ordering::Release);
            FIELD_BRUSH.store(self.field, Ordering::Release);
        } else if !use_dark && !self.panel.is_null() {
            PANEL_BRUSH.store(null_mut(), Ordering::Release);
            FIELD_BRUSH.store(null_mut(), Ordering::Release);
            unsafe {
                DeleteObject(self.panel);
                DeleteObject(self.field);
            }
            self.panel = null_mut();
            self.field = null_mut();
        }
    }

    fn sync_theme(&mut self) {
        self.refresh_contrast_brushes();
        popup::backdrop_mode(self.hwnd, self.dark_view());
        self.animations_enabled = client_animations_enabled();
    }

    fn set_view(&mut self, editing: bool) {
        self.shell_epoch = self.shell_epoch.wrapping_add(1);
        let was_editing = self.editing;
        self.editing = editing;
        self.pressed_action = None;
        self.wheel_accum = 0;
        self.stop_drag();
        self.hover_row = None;
        self.hover_scrollbar = false;
        self.pending_hotkey_text = None;
        self.hotkey_focused = false;
        self.hotkey_feedback = HotkeyFeedback::Idle;
        // Temporarily release the active global hotkey while editing Settings so pressing it
        // inside the shortcut recorder doesn't immediately hide the Settings window.
        if editing && !was_editing {
            if let Some(slot) = self.slot.take() {
                unsafe { UnregisterHotKey(self.hwnd, slot) };
            }
        } else if !editing
            && self.slot.is_none()
            && let Some(hotkey) = storage::parse_hotkey(&self.settings.hotkey)
            && self.register(&hotkey, 1)
        {
            self.slot = Some(1);
        }
        self.sync_theme();
        let search = [self.controls.search];
        let settings = [
            self.controls.hotkey,
            self.controls.startup,
            self.controls.exclusions,
            self.controls.save,
            self.controls.back,
        ];
        unsafe {
            ShowWindow(self.controls.list, SW_HIDE);
            ShowWindow(self.controls.title, SW_HIDE);
            ShowWindow(self.controls.hotkey_label, SW_HIDE);
            ShowWindow(self.controls.exclusion_label, SW_HIDE);
            ShowWindow(self.controls.settings, SW_HIDE);
            ShowWindow(self.controls.status, SW_HIDE);
            ShowWindow(self.controls.keys, SW_HIDE);
        }
        let (show_now, hide_now): (&[HWND], &[HWND]) = if editing {
            (settings.as_slice(), search.as_slice())
        } else {
            (search.as_slice(), settings.as_slice())
        };
        for &control in hide_now {
            unsafe { ShowWindow(control, SW_HIDE) };
        }
        self.resize_to_content();
        self.layout();
        if editing {
            set_text(self.controls.hotkey, &self.settings.hotkey);
            let paths = self
                .settings
                .exclusions
                .iter()
                .map(|path| path.to_string_lossy())
                .collect::<Vec<_>>()
                .join("\r\n");
            set_text(self.controls.exclusions, &paths);
            self.startup_checked = self.settings.startup;
        }
        for &control in show_now {
            unsafe { ShowWindow(control, SW_SHOW) };
        }
        unsafe {
            SetFocus(if editing {
                self.hwnd
            } else {
                self.controls.search
            });
            for &control in show_now {
                InvalidateRect(control, null(), 0);
            }
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    fn register(&self, hotkey: &Hotkey, slot: i32) -> bool {
        // SAFETY: Only defined virtual keys and supported modifier bits reach this API.
        unsafe { RegisterHotKey(self.hwnd, slot, hotkey.modifiers | MOD_NOREPEAT, hotkey.key) != 0 }
    }

    fn save(&mut self) {
        let Some(hotkey) = storage::parse_hotkey(&text(self.controls.hotkey)) else {
            win::box_error(
                self.hwnd,
                "Use Ctrl or Alt with a letter, number, Space, or function key. Example: Ctrl+Alt+Space",
            );
            return;
        };
        let mut paths = Vec::new();
        for line in text(self.controls.exclusions)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let Ok(path) = storage::local_exclusion(&PathBuf::from(line)) else {
                win::box_error(
                    self.hwnd,
                    "Use absolute local paths without .. or wildcards, such as D:\\ or C:\\Archive, one per line.",
                );
                return;
            };
            if paths.len() >= storage::MAX_EXCLUSIONS {
                win::box_error(self.hwnd, "The limit is 4096 exclusions.");
                return;
            }
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        let startup = self.startup_checked;
        let settings = Settings {
            hotkey: hotkey.label.clone(),
            exclusions: paths,
            startup,
        };
        let hotkey_changed = self.settings.hotkey != settings.hotkey;
        let next_slot = if hotkey_changed || self.slot.is_none() {
            let slot = if self.slot == Some(1) { 2 } else { 1 };
            if self.register(&hotkey, slot) {
                Some(slot)
            } else {
                win::box_error(
                    self.hwnd,
                    &format!("{} is in use. Choose a different shortcut.", hotkey.label),
                );
                return;
            }
        } else {
            None
        };
        let startup_changed = self.settings.startup != startup;
        // Saving an enabled startup preference also updates a moved portable executable.
        let result = if startup_changed || startup {
            win::set_startup(startup)
        } else {
            Ok(())
        };
        let result = result.and_then(|()| {
            let saved = storage::save_settings(&self.directory, &settings);
            if saved.is_err() && startup_changed {
                let _ = win::set_startup(self.settings.startup);
            }
            saved
        });
        if let Err(error) = result {
            if let Some(slot) = next_slot {
                unsafe { UnregisterHotKey(self.hwnd, slot) };
            }
            win::box_error(self.hwnd, &format!("Settings could not be saved. {error}"));
            return;
        }
        if let Some(slot) = next_slot
            && let Some(old) = self.slot.replace(slot)
        {
            unsafe { UnregisterHotKey(self.hwnd, old) };
        }
        let exclusions_changed = self.settings.exclusions != settings.exclusions;
        self.settings = settings;
        if exclusions_changed {
            self.active_exclusions = Exclusions::new(self.settings.exclusions.iter().cloned());
            self.end_admin();
            self.render_rows(Vec::new());
            self.indexer.exclusions(self.settings.exclusions.clone());
            self.query_changed();
        }
        self.note = Some("Settings saved".into());
        self.set_view(false);
    }

    fn dispatch_query(&mut self, query: String) {
        let id = self.request_id.fetch_add(1, Ordering::AcqRel) + 1;
        self.pending = self
            .queries
            .send(Request {
                after: self.pages.last().cloned(),
                id,
                generation: self.status.generation,
                text: query,
            })
            .is_ok();
        self.refresh_at = Instant::now() + Duration::from_millis(250);
    }

    fn query_changed(&mut self) {
        self.pages.clear();
        self.next_page = None;
        self.shell_epoch = self.shell_epoch.wrapping_add(1);
        self.pressed_action = None;
        self.request_id.fetch_add(1, Ordering::AcqRel);
        self.pending = false;
        self.reset_scroll = true;
        self.generation = u64::MAX;
        self.note = None;
        let query = text(self.controls.search);
        if query.trim().is_empty() {
            self.debounced_query = false;
            unsafe { KillTimer(self.hwnd, DEBOUNCE_TIMER) };
            self.render_rows(Vec::new());
            return;
        }
        // Keep previous rows visible until ANSWER_READY swaps in new matches (no skeleton flash).
        if self.rows.is_empty() {
            unsafe { InvalidateRect(self.hwnd, null(), 0) };
            self.resize_to_content();
        }
        // Coalesce rapid keystrokes with a 25ms one-shot timer instead of spawning 8 threads per char.
        self.debounced_query = true;
        self.refresh_at = Instant::now() + Duration::from_millis(250);
        unsafe { SetTimer(self.hwnd, DEBOUNCE_TIMER, DEBOUNCE_MS, None) };
    }

    fn drain_answers(&mut self) {
        while let Ok(answer) = self.answers.try_recv() {
            if answer.id == self.request_id.load(Ordering::Acquire) {
                self.pending = false;
                self.generation = answer.generation;
                self.next_page = answer.next;
                self.render_rows(answer.rows);
            }
        }
    }

    fn drain_previews(&mut self) {
        let mut updated = false;
        while let Ok(answer) = self.preview_rx.try_recv() {
            if answer.id == self.preview_req_id.load(Ordering::Acquire) {
                self.preview_cache = Some((answer.path, answer.info));
                updated = true;
            }
        }
        if updated && self.visible() && !self.editing {
            let dpi = self.dpi();
            let preview = RECT {
                left: SPLIT_X * dpi / 96,
                top: BAR_HEIGHT * dpi / 96,
                right: POPUP_WIDTH * dpi / 96,
                bottom: (EXPANDED_HEIGHT - FOOTER_HEIGHT) * dpi / 96,
            };
            unsafe { InvalidateRect(self.hwnd, &preview, 0) };
        }
    }

    fn drain_shell(&mut self) {
        while let Ok((epoch, result)) = self.shell_rx.try_recv() {
            if epoch != self.shell_epoch {
                continue;
            }
            match result {
                Ok(()) => self.hide(),
                Err(error) => self.note = Some(error),
            }
        }
    }

    fn tick(&mut self) {
        if !self.tray_added && Instant::now() >= self.tray_retry {
            self.tray(NIM_ADD);
        }
        let was_indexing = self.status.indexing;
        if let Some(status) = self.catalog.status() {
            self.status = status;
        }
        let indexing_changed = was_indexing != self.status.indexing;
        self.drain_answers();
        self.drain_previews();
        if indexing_changed && !self.editing {
            self.layout();
            self.resize_to_content();
        }
        if let Some((_, admin)) = &self.admin {
            match admin.try_recv() {
                Ok(admin::Update::Scanning) => {
                    self.admin_status = "Administrator scan in progress".into()
                }
                Ok(admin::Update::Ready(0)) => {
                    self.admin_status = "Administrator results active".into()
                }
                Ok(admin::Update::Ready(skipped)) => {
                    self.admin_status = format!("Administrator results active · {skipped} skipped")
                }
                Ok(admin::Update::Failed(error)) => {
                    self.end_admin();
                    self.note = Some(error);
                }
                Err(_) => {}
            }
        }
        self.drain_shell();
        if !self.visible() || self.editing {
            return;
        }
        let now = Instant::now();
        let query = text(self.controls.search);
        let query_empty = query.trim().is_empty();
        if !self.pending
            && !self.debounced_query
            && now >= self.refresh_at
            && self.generation != self.status.generation
            && !query_empty
        {
            self.dispatch_query(query);
            self.refresh_at = now + Duration::from_millis(400);
        }
        if self.is_loading() && !query_empty && self.animations_enabled {
            let dpi = self.dpi();
            let scale = |value| value * dpi / 96;
            let body_h = scale(EXPANDED_HEIGHT - BAR_HEIGHT - FOOTER_HEIGHT);
            let list_covers_pane = !self.rows.is_empty()
                && self.total_list_height(scale) + scale(ROW_HEIGHT) >= body_h;
            if !list_covers_pane {
                self.shimmer_phase = (self.shimmer_phase + 0.055) % 1.0;
                let body = RECT {
                    left: 0,
                    top: scale(BAR_HEIGHT),
                    right: scale(POPUP_WIDTH),
                    bottom: scale(EXPANDED_HEIGHT - FOOTER_HEIGHT),
                };
                unsafe { InvalidateRect(self.hwnd, &body, 0) };
            }
        }
        self.update_status();
    }

    fn update_status(&mut self) {
        let no_query = text(self.controls.search).trim().is_empty();
        let status = if let Some(note) = &self.note {
            note.clone()
        } else if !no_query && (self.next_page.is_some() || !self.pages.is_empty()) {
            let next = if self.next_page.is_some() {
                " · F3 next"
            } else {
                ""
            };
            let prev = if self.pages.is_empty() {
                ""
            } else {
                " · Shift+F3 back"
            };
            let admin = if self.admin.is_some() {
                "Admin · "
            } else {
                ""
            };
            format!("{admin}Page {}{prev}{next}", self.pages.len() + 1)
        } else if !self.admin_status.is_empty() {
            self.admin_status.clone()
        } else if let Some(warning) = &self.status.warning {
            warning.clone()
        } else if no_query {
            if self.status.indexing {
                format!("Indexing · {} items", self.status.count)
            } else {
                let mut text = format!("{} items indexed", self.status.count);
                if self.status.denied != 0 {
                    text.push_str(&format!(" · {} access denied", self.status.denied));
                }
                let other = self.status.skipped.saturating_sub(self.status.denied);
                if other != 0 {
                    text.push_str(&format!(" · {other} other errors"));
                }
                text
            }
        } else if self.rows.is_empty() {
            if self.is_loading() {
                "Searching…".into()
            } else {
                "No matching files or folders".into()
            }
        } else {
            if self.rows.len() == 1 {
                "1 result".into()
            } else {
                format!("{} results", self.rows.len())
            }
        };
        if status != self.status_text {
            set_text(self.controls.status, &status);
            self.status_text = status;
            if self.visible() && !self.editing && !no_query {
                let dpi = self.dpi();
                let footer = RECT {
                    left: 0,
                    top: (EXPANDED_HEIGHT - FOOTER_HEIGHT) * dpi / 96,
                    right: SPLIT_X * dpi / 96,
                    bottom: EXPANDED_HEIGHT * dpi / 96,
                };
                unsafe { InvalidateRect(self.hwnd, &footer, 0) };
            }
        }
    }

    fn render_rows(&mut self, mut rows: Vec<ResultRow>) {
        // An in-flight catalog update may still contain newly excluded paths.
        if !rows.is_empty() {
            rows.retain(|row| !self.active_exclusions.contains(&row.path));
        }
        // Spotlight grouping: keep #1 ranked hit as Top Hit, then up to 5 highest-ranked
        // Folders, then Files (followed by any overflow folders) so documents aren't buried.
        if rows.len() > 2 {
            let top = rows.remove(0);
            let (mut folders, mut files): (Vec<_>, Vec<_>) =
                rows.into_iter().partition(|row| row.directory);
            let extra_folders = if folders.len() > 5 {
                folders.split_off(5)
            } else {
                Vec::new()
            };
            let mut grouped =
                Vec::with_capacity(1 + folders.len() + files.len() + extra_folders.len());
            grouped.push(top);
            grouped.append(&mut folders);
            grouped.append(&mut files);
            grouped.extend(extra_folders);
            rows = grouped;
        }
        let is_new_query = self.reset_scroll;
        self.reset_scroll = false;
        if !is_new_query
            && rows.len() == self.rows.len()
            && rows
                .iter()
                .zip(&self.rows)
                .all(|(a, b)| a.path == b.path && a.directory == b.directory)
        {
            // Live background refresh returned identical results — don't bounce scroll,
            // interrupt thumb dragging, or flicker the window.
            if !self.editing {
                self.update_status();
            }
            return;
        }
        let selected_path = self
            .selected_index
            .and_then(|index| self.rows.get(index))
            .map(|row| row.path.clone());
        self.pressed_action = None;
        self.selected_index = None;
        self.preview_req_id.fetch_add(1, Ordering::AcqRel);
        self.preview_cache = None;
        self.rows = rows;
        if is_new_query {
            self.wheel_accum = 0;
            self.scroll_y = 0;
            self.hover_row = None;
            self.stop_drag();
        }
        let list = self.controls.list;
        // Keep the hidden ListBox synced for accessibility and automation (`LB_GETCOUNT`).
        unsafe {
            SendMessageW(list, LB_RESETCONTENT, 0, 0);
            for row in &self.rows {
                let name = row.path.file_name().unwrap_or(row.path.as_os_str());
                let label = wide(format!(
                    "{} — {}",
                    name.to_string_lossy(),
                    row.path.display()
                ));
                SendMessageW(list, LB_ADDSTRING, 0, label.as_ptr() as isize);
            }
        }
        if self.rows.is_empty() {
            self.stop_drag();
            self.selected_index = None;
            self.scroll_y = 0;
            self.preview_cache = None;
            self.scrollbar_track = RECT::default();
            self.scrollbar_thumb = RECT::default();
        } else {
            let index = selected_path
                .filter(|_| !is_new_query)
                .and_then(|path| self.rows.iter().position(|row| row.path == path))
                .unwrap_or(0);
            self.select_internal(index, is_new_query);
            let dpi = self.dpi();
            let scale = |v| v * dpi / 96;
            let max_s = self.max_scroll_y(self.list_viewport_height(scale), scale);
            self.scroll_y = self.scroll_y.clamp(0, max_s);
        }
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
        if !self.editing {
            self.update_status();
            self.resize_to_content();
        }
    }

    fn invalidate_list(&self) {
        let dpi = self.dpi();
        let rect = RECT {
            left: 0,
            top: BAR_HEIGHT * dpi / 96,
            right: SPLIT_X * dpi / 96,
            bottom: (EXPANDED_HEIGHT - FOOTER_HEIGHT) * dpi / 96,
        };
        unsafe { InvalidateRect(self.hwnd, &rect, 0) };
    }

    fn invalidate_hotkey_band(&self) {
        let dpi = self.dpi();
        let rect = RECT {
            left: 0,
            top: 70 * dpi / 96,
            right: POPUP_WIDTH * dpi / 96,
            bottom: 130 * dpi / 96,
        };
        unsafe { InvalidateRect(self.hwnd, &rect, 0) };
    }

    fn list_viewport_height(&self, scale: impl Fn(i32) -> i32) -> i32 {
        let mut client = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut client) };
        (client.bottom - scale(FOOTER_HEIGHT) - scale(BAR_HEIGHT) - 2 * scale(4)).max(1)
    }

    fn row_bounds(
        &self,
        index: usize,
        scale: impl Fn(i32) -> i32,
    ) -> (i32, i32, Option<&'static str>) {
        let mut y = 0;
        for i in 0..self.rows.len() {
            let header = self.section_header(i);
            let h = scale(ROW_HEIGHT)
                + if header.is_some() {
                    scale(HEADER_HEIGHT)
                } else {
                    0
                };
            if i == index {
                return (y, h, header);
            }
            y += h;
        }
        (y, 0, None)
    }

    fn max_scroll_y(&self, viewport_h: i32, scale: impl Fn(i32) -> i32) -> i32 {
        (self.total_list_height(scale) - viewport_h).max(0)
    }

    fn ensure_selected_visible(&mut self) {
        let Some(index) = self.selected_index else {
            return;
        };
        if index >= self.rows.len() {
            return;
        }
        let dpi = self.dpi();
        let scale = |v| v * dpi / 96;
        let viewport_h = self.list_viewport_height(scale);
        let (top, h, _) = self.row_bounds(index, scale);
        let bottom = top + h;
        if top < self.scroll_y {
            self.scroll_y = top;
        } else if bottom > self.scroll_y + viewport_h {
            self.scroll_y = bottom - viewport_h;
        }
        self.scroll_y = self.scroll_y.clamp(0, self.max_scroll_y(viewport_h, scale));
    }

    fn row_at_point(&self, pt: POINT) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        let dpi = self.dpi();
        let scale = |v| v * dpi / 96;
        let list_top = scale(BAR_HEIGHT) + scale(4);
        let list_bottom = list_top + self.list_viewport_height(scale);
        let list_right = scale(SPLIT_X) - scale(10);
        if pt.x < 0 || pt.x >= list_right || pt.y < list_top || pt.y >= list_bottom {
            return None;
        }
        let content_y = pt.y - list_top + self.scroll_y;
        let mut y = 0;
        for i in 0..self.rows.len() {
            let header = if self.section_header(i).is_some() {
                scale(HEADER_HEIGHT)
            } else {
                0
            };
            let h = header + scale(ROW_HEIGHT);
            if content_y >= y + header && content_y < y + h {
                return Some(i);
            }
            y += h;
        }
        None
    }

    fn total_list_height(&self, scale: impl Fn(i32) -> i32) -> i32 {
        (0..self.rows.len())
            .map(|i| {
                scale(ROW_HEIGHT)
                    + if self.section_header(i).is_some() {
                        scale(HEADER_HEIGHT)
                    } else {
                        0
                    }
            })
            .sum()
    }

    fn section_header(&self, index: usize) -> Option<&'static str> {
        let row = self.rows.get(index)?;
        if index == 0 {
            return Some("Top Hit");
        }
        if index > 1 && self.rows[index - 1].directory == row.directory {
            return None;
        }
        Some(if row.directory { "Folders" } else { "Files" })
    }

    fn selection_changed(&mut self) {
        self.preview_cache = None;
        let id = self.preview_req_id.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(index) = self.selected()
            && let Some(row) = self.rows.get(index)
        {
            let path = row.path.clone();
            let directory = row.directory;
            let type_name = self.icons.get(&path, directory).type_name.clone();
            let _ = self.preview_tx.send(PreviewRequest {
                id,
                path,
                directory,
                type_name,
            });
        }
        let dpi = self.dpi();
        let preview = RECT {
            left: SPLIT_X * dpi / 96,
            top: BAR_HEIGHT * dpi / 96,
            right: POPUP_WIDTH * dpi / 96,
            bottom: (EXPANDED_HEIGHT - FOOTER_HEIGHT) * dpi / 96,
        };
        unsafe { InvalidateRect(self.hwnd, &preview, 0) };
    }

    fn invalidate_preview_buttons(&self) {
        let dpi = self.dpi();
        let rect = RECT {
            left: SPLIT_X * dpi / 96,
            top: (EXPANDED_HEIGHT - FOOTER_HEIGHT - 56) * dpi / 96,
            right: POPUP_WIDTH * dpi / 96,
            bottom: (EXPANDED_HEIGHT - FOOTER_HEIGHT) * dpi / 96,
        };
        unsafe { InvalidateRect(self.hwnd, &rect, 0) };
    }

    fn selected(&self) -> Option<usize> {
        self.selected_index.filter(|&i| i < self.rows.len())
    }

    fn paint(&mut self) {
        // SAFETY: BeginPaint and EndPaint use the same live UI window and PAINTSTRUCT.
        // Render the entire window into ONE 32-bit DIB and BitBlt atomically so there is
        // zero flicker during shimmer ticks, scrolling, typing, or background refreshes.
        let mut paint = PAINTSTRUCT::default();
        let dpi = self.dpi();
        let size = |value| value * dpi / 96;
        unsafe {
            let screen_dc = BeginPaint(self.hwnd, &mut paint);
            let mut client = RECT::default();
            GetClientRect(self.hwnd, &mut client);
            let w = client.right - client.left;
            let h = client.bottom - client.top;
            if w <= 0 || h <= 0 {
                EndPaint(self.hwnd, &paint);
                return;
            }
            let mem = CreateCompatibleDC(screen_dc);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = null_mut();
            let dib = CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let buffered = !mem.is_null() && !dib.is_null();
            let dc = if buffered { mem } else { screen_dc };
            let old_bmp = if buffered {
                SelectObject(mem, dib)
            } else {
                null_mut()
            };

            let brush = if self.dark_view() {
                self.panel
            } else {
                GetSysColorBrush(COLOR_BTNFACE)
            };
            FillRect(dc, &client, brush);

            if self.editing {
                self.draw_settings_chrome(dc, client, size);
                if buffered {
                    BitBlt(screen_dc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                    SelectObject(mem, old_bmp);
                    DeleteObject(dib);
                    DeleteDC(mem);
                } else {
                    if !dib.is_null() {
                        DeleteObject(dib);
                    }
                    if !mem.is_null() {
                        DeleteDC(mem);
                    }
                }
                EndPaint(self.hwnd, &paint);
                return;
            }

            // Clean specular top-edge rim highlight inspired by Liquid Glass
            if self.dark_view() {
                hairline_h(dc, size(10), client.right - size(10), 0, RIM_LIGHT);
            }

            // Clean vector magnifying glass inside the top Spotlight bar
            draw_magnifying_glass(
                dc,
                size(18),
                size(19),
                size(18),
                if self.dark_view() {
                    ICON_TINT
                } else {
                    GetSysColor(COLOR_WINDOWTEXT)
                },
            );

            let line_color = if self.dark_view() {
                HAIRLINE
            } else {
                GetSysColor(COLOR_GRAYTEXT)
            };
            let query_empty = text(self.controls.search).trim().is_empty();
            let loading = self.is_loading();

            // Quiet muted Indexing pill on the right of the search bar while scanning
            if self.status.indexing {
                let pill_rect = RECT {
                    left: client.right - size(PILL_WIDTH + 16),
                    top: size(17),
                    right: client.right - size(16),
                    bottom: size(39),
                };
                self.draw_indexing_pill(dc, pill_rect);
            }

            if !query_empty && self.rows.is_empty() && !loading {
                hairline_h(
                    dc,
                    size(14),
                    client.right - size(14),
                    size(BAR_HEIGHT),
                    line_color,
                );
                let mut msg_rect = RECT {
                    left: size(20),
                    top: size(BAR_HEIGHT),
                    right: client.right - size(20),
                    bottom: client.bottom,
                };
                let mut msg = wide("No matching files or folders");
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(
                    dc,
                    if self.dark_view() {
                        MUTED
                    } else {
                        GetSysColor(COLOR_GRAYTEXT)
                    },
                );
                let old = SelectObject(dc, self.fonts[0]);
                DrawTextW(
                    dc,
                    msg.as_mut_ptr(),
                    -1,
                    &mut msg_rect,
                    DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_CENTER,
                );
                SelectObject(dc, old);
            } else if !query_empty {
                let split_x = size(SPLIT_X);
                let body_top = size(BAR_HEIGHT);
                let footer_top = client.bottom - size(FOOTER_HEIGHT);
                // Inset hairlines (Apple restraint: calm floating dividers, not edge-to-edge)
                hairline_h(dc, size(14), client.right - size(14), body_top, line_color);
                hairline_v(
                    dc,
                    split_x,
                    body_top + size(10),
                    footer_top - size(10),
                    line_color,
                );
                hairline_h(
                    dc,
                    size(14),
                    client.right - size(14),
                    footer_top,
                    line_color,
                );

                if self.rows.is_empty() && loading {
                    self.scrollbar_track = RECT::default();
                    self.scrollbar_thumb = RECT::default();
                    self.draw_skeleton_rows(
                        dc,
                        body_top + size(8),
                        split_x - 1,
                        footer_top,
                        4,
                        "Searching…",
                    );
                    let preview_area = RECT {
                        left: split_x + 1,
                        top: body_top + 1,
                        right: client.right,
                        bottom: footer_top,
                    };
                    self.draw_skeleton_preview(dc, preview_area);
                } else {
                    let list_area = RECT {
                        left: 0,
                        top: body_top + size(4),
                        right: split_x,
                        bottom: footer_top - size(4),
                    };
                    self.draw_results_pane(dc, list_area);
                    let preview_area = RECT {
                        left: split_x + 1,
                        top: body_top + 1,
                        right: client.right,
                        bottom: footer_top,
                    };
                    self.draw_preview(dc, preview_area);
                }

                // Paint footer status cleanly in muted gray inside WM_PAINT (no WS_EX_TRANSPARENT smear)
                let mut status_rect = RECT {
                    left: size(16),
                    top: footer_top,
                    right: size(SPLIT_X) - size(8),
                    bottom: client.bottom,
                };
                let mut status_w = wide(&self.status_text);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(
                    dc,
                    if self.dark_view() {
                        MUTED
                    } else {
                        GetSysColor(COLOR_GRAYTEXT)
                    },
                );
                let old = SelectObject(dc, self.fonts[4]);
                DrawTextW(
                    dc,
                    status_w.as_mut_ptr(),
                    -1,
                    &mut status_rect,
                    DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
                SelectObject(dc, old);

                let footer_area = RECT {
                    left: size(16),
                    top: footer_top,
                    right: client.right - size(16),
                    bottom: client.bottom,
                };
                self.draw_keycaps(dc, footer_area);
            }

            if buffered {
                BitBlt(screen_dc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old_bmp);
                DeleteObject(dib);
                DeleteDC(mem);
            } else {
                if !dib.is_null() {
                    DeleteObject(dib);
                }
                if !mem.is_null() {
                    DeleteDC(mem);
                }
            }
            EndPaint(self.hwnd, &paint);
        }
    }

    fn draw_settings_chrome(&self, dc: HDC, client: RECT, size: impl Fn(i32) -> i32) {
        let themed = self.dark_view();
        let card_pad = size(24);
        let card_inner = size(16);
        let ink = if themed {
            INK
        } else {
            unsafe { GetSysColor(COLOR_WINDOWTEXT) }
        };
        let muted = if themed {
            MUTED
        } else {
            unsafe { GetSysColor(COLOR_GRAYTEXT) }
        };
        let secondary = if themed {
            SECONDARY
        } else {
            unsafe { GetSysColor(COLOR_WINDOWTEXT) }
        };
        let line_color = if themed {
            HAIRLINE
        } else {
            unsafe { GetSysColor(COLOR_GRAYTEXT) }
        };
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);
            // Header (0..56 DIP): title left, keycap hints right, inset hairline below.
            let mut title_rect = RECT {
                left: card_pad,
                top: size(14),
                right: client.right / 2,
                bottom: size(42),
            };
            let mut title = wide("Settings");
            let old = SelectObject(dc, self.fonts[2]);
            SetTextColor(dc, ink);
            DrawTextW(
                dc,
                title.as_mut_ptr(),
                -1,
                &mut title_rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER,
            );
            let header_hints = RECT {
                left: client.right / 3,
                top: size(14),
                right: client.right - card_pad,
                bottom: size(42),
            };
            self.draw_keycap_hints(
                dc,
                header_hints,
                &[(&["Esc"], "Back"), (&["Ctrl", "S"], "Save")],
            );
            hairline_h(dc, size(14), client.right - size(14), size(56), line_color);

            // Card 1 — General (Global shortcut + Start at sign-in)
            let card1 = RECT {
                left: card_pad,
                top: size(72),
                right: client.right - card_pad,
                bottom: size(184),
            };
            if themed {
                fill_rounded_alpha_bordered(dc, card1, size(12), CARD_BG, 255, HAIRLINE, HAIRLINE);
            } else {
                frame_rect(dc, card1, line_color);
            }

            // Card 1, Row 1 (72..128): Global shortcut
            let pill_w = size(216);
            let pill_rect = RECT {
                left: card1.right - card_inner - pill_w,
                top: size(84),
                right: card1.right - card_inner,
                bottom: size(116),
            };
            let text_right = pill_rect.left - size(12);
            let mut hk_title_rect = RECT {
                left: card1.left + card_inner,
                top: size(80),
                right: text_right,
                bottom: size(99),
            };
            let mut hk_title = wide("Global shortcut");
            SelectObject(dc, self.fonts[0]);
            SetTextColor(dc, ink);
            DrawTextW(
                dc,
                hk_title.as_mut_ptr(),
                -1,
                &mut hk_title_rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER,
            );
            let (dot_color, status_msg, msg_color) =
                match (self.hotkey_focused, self.hotkey_feedback) {
                    (_, HotkeyFeedback::Invalid) => (
                        rgb(240, 180, 80),
                        "Use Ctrl or Alt + key",
                        rgb(240, 180, 80),
                    ),
                    (_, HotkeyFeedback::Recorded) => (
                        rgb(72, 199, 116),
                        "Recorded \u{2014} save to apply",
                        secondary,
                    ),
                    (true, _) => (rgb(235, 87, 87), "Recording \u{2014} press keys", secondary),
                    (false, _) => (
                        rgb(130, 130, 138),
                        "Click field to record",
                        rgb(130, 130, 138),
                    ),
                };
            let dot_sz = size(7);
            let dot_x = card1.left + card_inner;
            let dot_y = size(101) + (size(17) - dot_sz) / 2;
            let dot_rect = RECT {
                left: dot_x,
                top: dot_y,
                right: dot_x + dot_sz,
                bottom: dot_y + dot_sz,
            };
            fill_rounded_alpha(dc, dot_rect, dot_sz / 2, dot_color, 255);
            let mut st_rect = RECT {
                left: dot_rect.right + size(6),
                top: size(100),
                right: text_right,
                bottom: size(118),
            };
            let mut st = wide(status_msg);
            SelectObject(dc, self.fonts[4]);
            SetTextColor(dc, if themed { msg_color } else { ink });
            DrawTextW(
                dc,
                st.as_mut_ptr(),
                -1,
                &mut st_rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
            // Rounded hotkey pill frame (2px blue ring when focused/recording, hairline when idle)
            if themed {
                if self.hotkey_focused {
                    let outer = RECT {
                        left: pill_rect.left - 1,
                        top: pill_rect.top - 1,
                        right: pill_rect.right + 1,
                        bottom: pill_rect.bottom + 1,
                    };
                    fill_rounded_alpha_bordered(
                        dc,
                        outer,
                        size(9),
                        SELECTION,
                        255,
                        SELECTION,
                        SELECTION,
                    );
                    fill_rounded_alpha_bordered(
                        dc,
                        pill_rect,
                        size(8),
                        FIELD,
                        255,
                        SELECTION,
                        SELECTION,
                    );
                } else {
                    fill_rounded_alpha_bordered(
                        dc,
                        pill_rect,
                        size(8),
                        FIELD,
                        255,
                        HAIRLINE,
                        HAIRLINE,
                    );
                }
            } else {
                frame_rect(
                    dc,
                    pill_rect,
                    if self.hotkey_focused {
                        GetSysColor(COLOR_HIGHLIGHT)
                    } else {
                        line_color
                    },
                );
            }

            // Inset divider between Card 1 rows
            hairline_h(
                dc,
                card1.left + card_inner,
                card1.right - card_inner,
                size(128),
                line_color,
            );

            // Card 1, Row 2 (128..184): Start at sign-in
            let toggle_left = card1.right - card_inner - size(56);
            let mut su_title_rect = RECT {
                left: card1.left + card_inner,
                top: size(136),
                right: toggle_left,
                bottom: size(155),
            };
            let mut su_title = wide("Start at sign-in");
            SelectObject(dc, self.fonts[0]);
            SetTextColor(dc, ink);
            DrawTextW(
                dc,
                su_title.as_mut_ptr(),
                -1,
                &mut su_title_rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER,
            );
            let mut su_desc_rect = RECT {
                left: card1.left + card_inner,
                top: size(156),
                right: toggle_left,
                bottom: size(174),
            };
            let mut su_desc = wide("Keep Find Files ready in the tray");
            SelectObject(dc, self.fonts[4]);
            SetTextColor(dc, muted);
            DrawTextW(
                dc,
                su_desc.as_mut_ptr(),
                -1,
                &mut su_desc_rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );

            // Card 2 — Excluded paths
            let card2 = RECT {
                left: card_pad,
                top: size(200),
                right: client.right - card_pad,
                bottom: (client.bottom - size(68)).max(size(280)),
            };
            if themed {
                fill_rounded_alpha_bordered(dc, card2, size(12), CARD_BG, 255, HAIRLINE, HAIRLINE);
            } else {
                frame_rect(dc, card2, line_color);
            }
            let mut ex_title_rect = RECT {
                left: card2.left + card_inner,
                top: size(212),
                right: card2.left + size(220),
                bottom: size(232),
            };
            let mut ex_title = wide("Excluded paths");
            SelectObject(dc, self.fonts[0]);
            SetTextColor(dc, ink);
            DrawTextW(
                dc,
                ex_title.as_mut_ptr(),
                -1,
                &mut ex_title_rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER,
            );
            let mut ex_hint_rect = RECT {
                left: card2.left + size(180),
                top: size(212),
                right: card2.right - card_inner,
                bottom: size(232),
            };
            let mut ex_hint = wide("One local path per line, e.g. D:\\");
            SelectObject(dc, self.fonts[4]);
            SetTextColor(dc, muted);
            DrawTextW(
                dc,
                ex_hint.as_mut_ptr(),
                -1,
                &mut ex_hint_rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_END_ELLIPSIS,
            );
            let ex_box = RECT {
                left: card2.left + size(14),
                top: size(240),
                right: card2.right - size(14),
                bottom: (client.bottom - size(82)).max(size(294)),
            };
            if themed {
                fill_rounded_alpha_bordered(dc, ex_box, size(8), FIELD, 255, HAIRLINE, HAIRLINE);
            } else {
                frame_rect(dc, ex_box, line_color);
            }

            // Bottom Action Bar hairline (y = height - 56 DIP)
            hairline_h(
                dc,
                size(14),
                client.right - size(14),
                client.bottom - size(56),
                line_color,
            );
            SelectObject(dc, old);
        }
    }

    fn draw_results_pane(&mut self, dc: HDC, area: RECT) {
        let w = area.right - area.left;
        let h = area.bottom - area.top;
        if w <= 0 || h <= 0 {
            self.scrollbar_track = RECT::default();
            self.scrollbar_thumb = RECT::default();
            return;
        }
        let dpi = self.dpi();
        let size = |value| value * dpi / 96;
        let themed = self.dark_view();
        let total_h = self.total_list_height(size);
        let max_scroll = (total_h - h).max(0);
        self.scroll_y = self.scroll_y.clamp(0, max_scroll);
        let scroll_y = self.scroll_y;
        let selected_idx = self.selected_index;
        let hover_idx = self.hover_row;
        let loading = self.is_loading();
        let has_scrollbar = total_h > h && h > size(24) && !self.rows.is_empty();
        let row_right_pad = if has_scrollbar { size(12) } else { size(8) };

        // Already painting inside the full-window 32-bit offscreen DIB — just clip to `area`.
        unsafe {
            let saved = SaveDC(dc);
            IntersectClipRect(dc, area.left, area.top, area.right, area.bottom);
            SetBkMode(dc, TRANSPARENT as i32);

            let ox = area.left;
            let oy = area.top;
            let mut y = -scroll_y;
            let row_count = self.rows.len();
            for index in 0..row_count {
                let header = self.section_header(index);
                let header_h = if header.is_some() {
                    size(HEADER_HEIGHT)
                } else {
                    0
                };
                let item_h = header_h + size(ROW_HEIGHT);
                if y + item_h <= 0 {
                    y += item_h;
                    continue;
                }
                if y >= h {
                    break;
                }
                let path = self.rows[index].path.clone();
                let directory = self.rows[index].directory;
                if let Some(title) = header {
                    let mut hdr_rect = RECT {
                        left: ox + size(16),
                        top: oy + y + size(6),
                        right: ox + w - row_right_pad,
                        bottom: oy + y + header_h,
                    };
                    let mut label = wide(title);
                    let old = SelectObject(dc, self.fonts[5]);
                    SetTextColor(
                        dc,
                        if themed {
                            MUTED
                        } else {
                            GetSysColor(COLOR_GRAYTEXT)
                        },
                    );
                    DrawTextW(
                        dc,
                        label.as_mut_ptr(),
                        -1,
                        &mut hdr_rect,
                        DT_NOPREFIX | DT_SINGLELINE | DT_BOTTOM,
                    );
                    SelectObject(dc, old);
                }
                let row_area = RECT {
                    left: ox + size(8),
                    top: oy + y + header_h + size(2),
                    right: ox + w - row_right_pad,
                    bottom: oy + y + item_h - size(2),
                };
                let selected = selected_idx == Some(index);
                let hovered = hover_idx == Some(index);
                if selected {
                    if themed {
                        fill_rounded_alpha(dc, row_area, size(8), SELECTION, 255);
                    } else {
                        FillRect(dc, &row_area, GetSysColorBrush(COLOR_HIGHLIGHT));
                    }
                } else if hovered && themed {
                    fill_rounded_alpha(dc, row_area, size(8), SURFACE, 155);
                }
                let icon_set = self.icons.get(&path, directory);
                let icon_size = size(16);
                let icon_y = row_area.top + (row_area.bottom - row_area.top - icon_size) / 2;
                if !icon_set.small.is_null() {
                    DrawIconEx(
                        dc,
                        row_area.left + size(10),
                        icon_y,
                        icon_set.small,
                        icon_size,
                        icon_size,
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                }
                let ink = if themed {
                    INK
                } else {
                    GetSysColor(if selected {
                        COLOR_HIGHLIGHTTEXT
                    } else {
                        COLOR_WINDOWTEXT
                    })
                };
                let mut name_bounds = RECT {
                    left: row_area.left + size(34),
                    top: row_area.top,
                    right: row_area.right - size(8),
                    bottom: row_area.bottom,
                };
                let mut name = wide(path.file_name().unwrap_or(path.as_os_str()));
                let font_idx = if selected { 3 } else { 0 };
                let old = SelectObject(dc, self.fonts[font_idx]);
                SetTextColor(dc, ink);
                DrawTextW(
                    dc,
                    name.as_mut_ptr(),
                    -1,
                    &mut name_bounds,
                    DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
                SelectObject(dc, old);
                y += item_h;
            }

            if loading && y < h {
                let start_y = oy + y + size(6);
                if area.bottom - start_y >= size(ROW_HEIGHT) {
                    self.draw_skeleton_rows(
                        dc,
                        start_y,
                        ox + w - row_right_pad,
                        area.bottom - size(4),
                        3,
                        "Loading more…",
                    );
                }
            }

            if has_scrollbar {
                let track_top_local = size(4);
                let track_bot_local = h - size(4);
                let track_h = (track_bot_local - track_top_local).max(1);
                let (thumb_y_rel, thumb_h) =
                    compute_thumb(track_h + max_scroll, track_h, scroll_y, size(28));
                let active = self.hover_scrollbar || self.dragging_thumb.is_some();
                let thumb_w = if active { size(6) } else { size(4) };
                let thumb_left = ox + w - size(3) - thumb_w;
                let thumb_rect = RECT {
                    left: thumb_left,
                    top: oy + track_top_local + thumb_y_rel,
                    right: thumb_left + thumb_w,
                    bottom: oy + track_top_local + thumb_y_rel + thumb_h,
                };
                // Generous hit target for easy click-and-drag along the right edge
                self.scrollbar_track = RECT {
                    left: area.right - size(14),
                    top: area.top + track_top_local,
                    right: area.right,
                    bottom: area.top + track_bot_local,
                };
                self.scrollbar_thumb = RECT {
                    left: area.right - size(14),
                    top: thumb_rect.top,
                    right: area.right,
                    bottom: thumb_rect.bottom,
                };
                let thumb_color = if themed {
                    if active {
                        rgb(160, 160, 170)
                    } else {
                        rgb(112, 112, 120)
                    }
                } else {
                    GetSysColor(COLOR_GRAYTEXT)
                };
                fill_rounded_alpha(
                    dc,
                    thumb_rect,
                    thumb_w / 2,
                    thumb_color,
                    if active { 235 } else { 190 },
                );
            } else {
                self.scrollbar_track = RECT::default();
                self.scrollbar_thumb = RECT::default();
            }

            RestoreDC(dc, saved);
        }
    }

    fn draw_preview(&mut self, dc: HDC, area: RECT) {
        self.open_rect = RECT::default();
        self.reveal_rect = RECT::default();
        let Some(index) = self.selected() else {
            return;
        };
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let path = row.path.clone();
        let directory = row.directory;
        let dpi = self.dpi();
        let size = |value| value * dpi / 96;
        let themed = self.dark_view();

        let (large_icon, fallback_type_name) = {
            let set = self.icons.get(&path, directory);
            (set.large, set.type_name.clone())
        };
        // Never call fs::metadata() synchronously inside WM_PAINT (prevents WH_MOUSE_LL freezes).
        let (type_name, size_text, modified_text) = match self.preview_cache.as_ref() {
            Some((cached, info)) if cached == &path => (
                info.type_name.as_str(),
                info.size_text.as_str(),
                info.modified_text.as_str(),
            ),
            _ => (
                fallback_type_name.as_str(),
                if directory { "Folder" } else { "…" },
                "…",
            ),
        };

        let pad = size(24);
        let center_x = (area.left + area.right) / 2;
        let ink = if themed {
            INK
        } else {
            unsafe { GetSysColor(COLOR_WINDOWTEXT) }
        };
        let secondary = if themed {
            SECONDARY
        } else {
            unsafe { GetSysColor(COLOR_WINDOWTEXT) }
        };
        let muted = if themed {
            MUTED
        } else {
            unsafe { GetSysColor(COLOR_GRAYTEXT) }
        };

        // SAFETY: dc is live from BeginPaint. All GDI selections are restored.
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);

            // Large icon pedestal card (80x80)
            let card_w = size(80);
            let card_top = area.top + size(24);
            let card = RECT {
                left: center_x - card_w / 2,
                top: card_top,
                right: center_x + card_w / 2,
                bottom: card_top + card_w,
            };
            if themed {
                fill_rounded_alpha_bordered(dc, card, size(16), SURFACE, 235, RIM_LIGHT, HAIRLINE);
            } else {
                frame_rect(dc, card, GetSysColor(COLOR_GRAYTEXT));
            }
            if !large_icon.is_null() {
                let icon_sz = size(48);
                DrawIconEx(
                    dc,
                    center_x - icon_sz / 2,
                    card_top + (card_w - icon_sz) / 2,
                    large_icon,
                    icon_sz,
                    icon_sz,
                    0,
                    null_mut(),
                    DI_NORMAL,
                );
            }

            // Filename (up to 2 lines, centered)
            let mut title_rect = RECT {
                left: area.left + pad,
                top: card.bottom + size(14),
                right: area.right - pad,
                bottom: card.bottom + size(56),
            };
            let mut title = wide(path.file_name().unwrap_or(path.as_os_str()));
            let old = SelectObject(dc, self.fonts[2]);
            SetTextColor(dc, ink);
            DrawTextW(
                dc,
                title.as_mut_ptr(),
                -1,
                &mut title_rect,
                DT_NOPREFIX | DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS,
            );

            // Subtitle (file type)
            let mut kind_rect = RECT {
                left: area.left + pad,
                top: card.bottom + size(56),
                right: area.right - pad,
                bottom: card.bottom + size(74),
            };
            let mut kind = wide(type_name);
            SelectObject(dc, self.fonts[4]);
            SetTextColor(dc, muted);
            DrawTextW(
                dc,
                kind.as_mut_ptr(),
                -1,
                &mut kind_rect,
                DT_NOPREFIX | DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            // Hairline divider above metadata
            let div_y = kind_rect.bottom + size(14);
            hairline_h(
                dc,
                area.left + pad,
                area.right - pad,
                div_y,
                if themed {
                    HAIRLINE
                } else {
                    GetSysColor(COLOR_GRAYTEXT)
                },
            );

            // Metadata rows: Size, Modified, Where
            let parent = path.parent().unwrap_or(&path);
            let meta_rows = [
                ("Size", size_text, false),
                ("Modified", modified_text, false),
                ("Where", &parent.to_string_lossy(), true),
            ];
            let mut row_y = div_y + size(12);
            for (label, value, is_path) in meta_rows {
                let mut l_rect = RECT {
                    left: area.left + pad,
                    top: row_y,
                    right: area.left + pad + size(64),
                    bottom: row_y + size(22),
                };
                let mut v_rect = RECT {
                    left: area.left + pad + size(68),
                    top: row_y,
                    right: area.right - pad,
                    bottom: row_y + size(22),
                };
                let mut l_wide = wide(label);
                let mut v_wide = wide(value);
                SelectObject(dc, self.fonts[4]);
                SetTextColor(dc, muted);
                DrawTextW(
                    dc,
                    l_wide.as_mut_ptr(),
                    -1,
                    &mut l_rect,
                    DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER,
                );
                SetTextColor(dc, secondary);
                let flags = DT_NOPREFIX
                    | DT_SINGLELINE
                    | DT_VCENTER
                    | DT_RIGHT
                    | if is_path {
                        DT_PATH_ELLIPSIS
                    } else {
                        DT_END_ELLIPSIS
                    };
                DrawTextW(dc, v_wide.as_mut_ptr(), -1, &mut v_rect, flags);
                row_y += size(24);
            }

            // Action buttons at bottom of preview pane
            let btn_h = size(28);
            let btn_y = area.bottom - size(44);
            let gap = size(10);
            let total_w = area.right - area.left - 2 * pad;
            let open_w = (total_w - gap) * 42 / 100;
            let reveal_rect = RECT {
                left: area.left + pad + open_w + gap,
                top: btn_y,
                right: area.right - pad,
                bottom: btn_y + btn_h,
            };
            let open_rect = RECT {
                left: area.left + pad,
                top: btn_y,
                right: area.left + pad + open_w,
                bottom: btn_y + btn_h,
            };
            self.open_rect = open_rect;
            self.reveal_rect = reveal_rect;

            for (rect, label, primary, is_reveal) in [
                (open_rect, "Open", true, false),
                (reveal_rect, "Show in Explorer", false, true),
            ] {
                let pressed = self.pressed_action == Some(is_reveal);
                if themed {
                    if primary {
                        let fill = if pressed {
                            SELECTION_PRESSED
                        } else {
                            SELECTION
                        };
                        fill_rounded_alpha(dc, rect, size(7), fill, 255);
                    } else {
                        let fill = if pressed { HAIRLINE } else { SURFACE };
                        fill_rounded_alpha_bordered(
                            dc,
                            rect,
                            size(7),
                            fill,
                            235,
                            RIM_LIGHT,
                            HAIRLINE,
                        );
                    }
                } else {
                    frame_rect(dc, rect, GetSysColor(COLOR_BTNTEXT));
                }
                let mut r = rect;
                let mut text = wide(label);
                SelectObject(dc, self.fonts[4]);
                SetTextColor(dc, ink);
                DrawTextW(
                    dc,
                    text.as_mut_ptr(),
                    -1,
                    &mut r,
                    DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_CENTER,
                );
            }
            SelectObject(dc, old);
        }
    }

    fn draw_indexing_pill(&self, dc: HDC, rect: RECT) {
        let dpi = self.dpi();
        let size = |value| value * dpi / 96;
        let themed = self.dark_view();
        // SAFETY: dc is live from BeginPaint.
        unsafe {
            if themed {
                fill_rounded_alpha_bordered(dc, rect, size(11), SURFACE, 230, RIM_LIGHT, HAIRLINE);
            } else {
                frame_rect(dc, rect, GetSysColor(COLOR_GRAYTEXT));
            }
            // Subtle muted status dot
            let dot_sz = size(6);
            let dot = RECT {
                left: rect.left + size(10),
                top: (rect.top + rect.bottom - dot_sz) / 2,
                right: rect.left + size(10) + dot_sz,
                bottom: (rect.top + rect.bottom + dot_sz) / 2,
            };
            let dot_color = if self.animations_enabled {
                let pulse = 0.5 + 0.5 * (self.shimmer_phase * std::f32::consts::TAU).cos();
                blend_color(MUTED, INK, pulse * 0.45)
            } else {
                MUTED
            };
            fill_rounded_alpha(dc, dot, dot_sz / 2, dot_color, 255);

            let mut text_rect = RECT {
                left: dot.right + size(6),
                top: rect.top,
                right: rect.right - size(8),
                bottom: rect.bottom,
            };
            let mut label = wide("Indexing");
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(
                dc,
                if themed {
                    MUTED
                } else {
                    GetSysColor(COLOR_GRAYTEXT)
                },
            );
            let old = SelectObject(dc, self.fonts[4]);
            DrawTextW(
                dc,
                label.as_mut_ptr(),
                -1,
                &mut text_rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER,
            );
            SelectObject(dc, old);
        }
    }

    fn draw_skeleton_rows(
        &self,
        dc: HDC,
        start_y: i32,
        right: i32,
        bottom_limit: i32,
        max_rows: usize,
        label: &str,
    ) {
        let dpi = self.dpi();
        let size = |value| value * dpi / 96;
        let mut y = start_y;
        // SAFETY: dc is live from BeginPaint.
        unsafe {
            SetBkMode(dc, TRANSPARENT as i32);
            if bottom_limit - y >= size(HEADER_HEIGHT + ROW_HEIGHT) {
                let mut hdr = RECT {
                    left: size(16),
                    top: y + size(4),
                    right: right - size(12),
                    bottom: y + size(HEADER_HEIGHT),
                };
                let mut text_w = wide(label);
                let old = SelectObject(dc, self.fonts[5]);
                SetTextColor(
                    dc,
                    if self.dark_view() {
                        MUTED
                    } else {
                        GetSysColor(COLOR_GRAYTEXT)
                    },
                );
                DrawTextW(
                    dc,
                    text_w.as_mut_ptr(),
                    -1,
                    &mut hdr,
                    DT_NOPREFIX | DT_SINGLELINE | DT_BOTTOM,
                );
                SelectObject(dc, old);
                y += size(HEADER_HEIGHT);
            }
            const WIDTHS: [i32; 4] = [62, 46, 70, 38];
            let bar_avail = (right - size(62)).max(size(60));
            for (i, pct) in WIDTHS.iter().take(max_rows).enumerate() {
                if y + size(ROW_HEIGHT) > bottom_limit {
                    break;
                }
                let mid = y + size(ROW_HEIGHT) / 2;
                let color = self.shimmer_color(i as f32 * 0.14);
                let icon_sz = size(16);
                let icon_rect = RECT {
                    left: size(18),
                    top: mid - icon_sz / 2,
                    right: size(18) + icon_sz,
                    bottom: mid + icon_sz / 2,
                };
                fill_rounded_alpha(dc, icon_rect, size(4), color, 195);
                let bar_h = size(10);
                let bar_w = bar_avail * pct / 100;
                let bar = RECT {
                    left: size(42),
                    top: mid - bar_h / 2,
                    right: size(42) + bar_w,
                    bottom: mid + bar_h / 2,
                };
                fill_rounded_alpha(dc, bar, size(5), color, 195);
                y += size(ROW_HEIGHT);
            }
        }
    }

    fn draw_skeleton_preview(&self, dc: HDC, area: RECT) {
        let dpi = self.dpi();
        let size = |value| value * dpi / 96;
        let center_x = (area.left + area.right) / 2;
        let pad = size(24);
        let c0 = self.shimmer_color(0.0);
        let c1 = self.shimmer_color(0.18);
        let c2 = self.shimmer_color(0.32);

        let card_w = size(80);
        let card_top = area.top + size(24);
        let card = RECT {
            left: center_x - card_w / 2,
            top: card_top,
            right: center_x + card_w / 2,
            bottom: card_top + card_w,
        };
        fill_rounded_alpha(dc, card, size(16), c0, 175);

        let title = RECT {
            left: center_x - size(78),
            top: card.bottom + size(20),
            right: center_x + size(78),
            bottom: card.bottom + size(34),
        };
        fill_rounded_alpha(dc, title, size(6), c1, 185);

        let sub = RECT {
            left: center_x - size(42),
            top: card.bottom + size(46),
            right: center_x + size(42),
            bottom: card.bottom + size(56),
        };
        fill_rounded_alpha(dc, sub, size(5), c2, 165);

        let div_y = sub.bottom + size(24);
        hairline_h(dc, area.left + pad, area.right - pad, div_y, HAIRLINE);

        let mut row_y = div_y + size(18);
        for (i, right_w) in [56, 108, 148].into_iter().enumerate() {
            let c = self.shimmer_color(0.12 * i as f32);
            let l = RECT {
                left: area.left + pad,
                top: row_y,
                right: area.left + pad + size(46),
                bottom: row_y + size(10),
            };
            let r = RECT {
                left: area.right - pad - size(right_w),
                top: row_y,
                right: area.right - pad,
                bottom: row_y + size(10),
            };
            fill_rounded_alpha(dc, l, size(5), c, 155);
            fill_rounded_alpha(dc, r, size(5), c, 175);
            row_y += size(22);
        }
    }

    fn shimmer_color(&self, offset: f32) -> COLORREF {
        if !self.animations_enabled {
            return SKELETON_BASE;
        }
        let phase = (self.shimmer_phase + offset).fract();
        let wave = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
        blend_color(SKELETON_BASE, SKELETON_PEAK, wave)
    }

    fn draw_keycaps(&self, dc: HDC, area: RECT) {
        // Separate Apple-style modifier/key caps: [↵] Open  [Ctrl] [↵] Show in Explorer  [Esc] Hide
        let hints: [(&[&str], &str); 3] = [
            (&["Esc"], "Hide"),
            (&["Ctrl", "↵"], "Show in Explorer"),
            (&["↵"], "Open"),
        ];
        self.draw_keycap_hints(dc, area, &hints);
    }

    fn draw_keycap_hints(&self, dc: HDC, area: RECT, hints: &[(&[&str], &str)]) {
        let dpi = self.dpi();
        let size = |value| value * dpi / 96;
        let themed = self.dark_view();
        // SAFETY: dc is live from BeginPaint.
        unsafe {
            let old = SelectObject(dc, self.fonts[4]);
            SetBkMode(dc, TRANSPARENT as i32);
            let mut right = area.right;
            let mid_y = (area.top + area.bottom) / 2;
            let cap_h = size(20);
            for (keys, desc) in hints {
                let mut desc_w = wide(desc);
                let mut measure = RECT::default();
                DrawTextW(
                    dc,
                    desc_w.as_mut_ptr(),
                    -1,
                    &mut measure,
                    DT_CALCRECT | DT_SINGLELINE,
                );
                let d_rect = RECT {
                    left: right - measure.right,
                    top: mid_y - cap_h / 2,
                    right,
                    bottom: mid_y + cap_h / 2,
                };
                let mut d_draw = d_rect;
                SetTextColor(
                    dc,
                    if themed {
                        MUTED
                    } else {
                        GetSysColor(COLOR_GRAYTEXT)
                    },
                );
                DrawTextW(
                    dc,
                    desc_w.as_mut_ptr(),
                    -1,
                    &mut d_draw,
                    DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER,
                );
                right = d_rect.left - size(6);

                for (idx, key) in keys.iter().rev().enumerate() {
                    if idx > 0 {
                        right -= size(3);
                    }
                    let mut key_w = wide(key);
                    let mut k_measure = RECT::default();
                    DrawTextW(
                        dc,
                        key_w.as_mut_ptr(),
                        -1,
                        &mut k_measure,
                        DT_CALCRECT | DT_SINGLELINE,
                    );
                    let min_w = cap_h;
                    let cap_w = (k_measure.right + size(10)).max(min_w);
                    let cap_rect = RECT {
                        left: right - cap_w,
                        top: mid_y - cap_h / 2,
                        right,
                        bottom: mid_y + cap_h / 2,
                    };
                    if themed {
                        fill_rounded_alpha_bordered(
                            dc,
                            cap_rect,
                            size(5),
                            SURFACE,
                            235,
                            RIM_LIGHT,
                            HAIRLINE,
                        );
                    } else {
                        frame_rect(dc, cap_rect, GetSysColor(COLOR_GRAYTEXT));
                    }
                    let mut k_draw = cap_rect;
                    SetTextColor(
                        dc,
                        if themed {
                            SECONDARY
                        } else {
                            GetSysColor(COLOR_WINDOWTEXT)
                        },
                    );
                    DrawTextW(
                        dc,
                        key_w.as_mut_ptr(),
                        -1,
                        &mut k_draw,
                        DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_CENTER,
                    );
                    right = cap_rect.left;
                }
                right -= size(14);
            }
            SelectObject(dc, old);
        }
    }

    fn draw_checkbox(&self, item: &DRAWITEMSTRUCT, _text_label: &str, checked: bool) {
        let area = item.rcItem;
        let focused = item.itemState & ODS_FOCUS != 0;
        let size = |value| value * self.dpi() / 96;
        let track_w = size(40);
        let track_h = size(22);
        let track_rect = RECT {
            left: area.left + (area.right - area.left - track_w) / 2,
            top: area.top + (area.bottom - area.top - track_h) / 2,
            right: area.left + (area.right - area.left + track_w) / 2,
            bottom: area.top + (area.bottom - area.top + track_h) / 2,
        };
        let knob_pad = size(2);
        let knob_sz = track_h - 2 * knob_pad;
        let knob_left = if checked {
            track_rect.right - knob_pad - knob_sz
        } else {
            track_rect.left + knob_pad
        };
        let knob_rect = RECT {
            left: knob_left,
            top: track_rect.top + knob_pad,
            right: knob_left + knob_sz,
            bottom: track_rect.top + knob_pad + knob_sz,
        };
        // SAFETY: This paint notification carries a live control DC and rectangle.
        unsafe {
            let dc = item.hDC;
            if self.dark_view() {
                let bg = CreateSolidBrush(CARD_BG);
                FillRect(dc, &area, bg);
                DeleteObject(bg);
                if checked {
                    let border = if focused { RIM_LIGHT } else { SELECTION };
                    fill_rounded_alpha_bordered(
                        dc,
                        track_rect,
                        track_h / 2,
                        SELECTION,
                        255,
                        border,
                        border,
                    );
                } else {
                    let border = if focused { SELECTION } else { HAIRLINE };
                    fill_rounded_alpha_bordered(
                        dc,
                        track_rect,
                        track_h / 2,
                        rgb(72, 72, 78),
                        255,
                        border,
                        border,
                    );
                }
                fill_rounded_alpha(dc, knob_rect, knob_sz / 2, rgb(255, 255, 255), 255);
            } else {
                FillRect(dc, &area, GetSysColorBrush(COLOR_BTNFACE));
                let track_color = if checked {
                    GetSysColor(COLOR_HIGHLIGHT)
                } else {
                    GetSysColor(COLOR_BTNFACE)
                };
                let knob_color = if checked {
                    GetSysColor(COLOR_HIGHLIGHTTEXT)
                } else {
                    GetSysColor(COLOR_BTNTEXT)
                };
                fill_rounded_alpha_bordered(
                    dc,
                    track_rect,
                    track_h / 2,
                    track_color,
                    255,
                    GetSysColor(COLOR_BTNTEXT),
                    GetSysColor(COLOR_BTNTEXT),
                );
                fill_rounded_alpha(dc, knob_rect, knob_sz / 2, knob_color, 255);
            }
        }
    }

    fn draw_button(&self, item: &DRAWITEMSTRUCT, text_label: &str, primary: bool) {
        let mut area = item.rcItem;
        let focused = item.itemState & ODS_FOCUS != 0;
        let pressed = item.itemState & ODS_SELECTED != 0;
        let size = |value| value * self.dpi() / 96;
        // SAFETY: This paint notification carries a live button DC and rectangle.
        unsafe {
            let dc = item.hDC;
            let text_color = if self.dark_view() {
                FillRect(dc, &area, self.panel);
                if primary {
                    let fill = if pressed {
                        SELECTION_PRESSED
                    } else {
                        SELECTION
                    };
                    fill_rounded_alpha(dc, area, size(8), fill, 255);
                } else {
                    let fill = if pressed { HAIRLINE } else { SURFACE };
                    let top_border = if focused { SELECTION } else { RIM_LIGHT };
                    let bot_border = if focused { SELECTION } else { HAIRLINE };
                    fill_rounded_alpha_bordered(
                        dc,
                        area,
                        size(8),
                        fill,
                        240,
                        top_border,
                        bot_border,
                    );
                }
                INK
            } else {
                FillRect(dc, &area, GetSysColorBrush(COLOR_BTNFACE));
                FrameRect(dc, &area, GetSysColorBrush(COLOR_BTNTEXT));
                GetSysColor(COLOR_BTNTEXT)
            };
            let old = SelectObject(dc, self.fonts[0]);
            let mut label = wide(text_label);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, text_color);
            DrawTextW(
                dc,
                label.as_mut_ptr(),
                -1,
                &mut area,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_CENTER,
            );
            SelectObject(dc, old);
        }
    }

    fn select(&mut self, index: usize) {
        self.select_internal(index, true);
    }

    fn select_internal(&mut self, index: usize, scroll_into_view: bool) {
        if index >= self.rows.len() {
            return;
        }
        let prev_path = self
            .selected_index
            .and_then(|i| self.rows.get(i))
            .map(|r| &r.path);
        let next_path = self.rows.get(index).map(|r| &r.path);
        let path_changed = prev_path != next_path;
        if path_changed {
            self.pressed_action = None;
        }
        self.selected_index = Some(index);
        // Mirror selection silently to hidden ListBox for accessibility/automation.
        unsafe { SendMessageW(self.controls.list, LB_SETCURSEL, index, 0) };
        if scroll_into_view {
            self.ensure_selected_visible();
        }
        self.invalidate_list();
        if path_changed || self.preview_cache.is_none() {
            self.selection_changed();
        }
    }

    fn key(&mut self, message: &MSG) -> bool {
        if !self.visible() {
            return false;
        }
        // Smooth pixel-level wheel & precision touchpad scrolling on the custom results pane.
        if message.message == WM_MOUSEWHEEL && !self.editing && !self.rows.is_empty() {
            let over_popup =
                message.hwnd == self.hwnd || unsafe { IsChild(self.hwnd, message.hwnd) } != 0;
            if over_popup {
                let delta = ((message.wParam >> 16) as i16) as i32;
                let dpi = self.dpi();
                let scale = |v| v * dpi / 96;
                let max_scroll = self.max_scroll_y(self.list_viewport_height(scale), scale);
                let scroll_px_per_notch = scale(ROW_HEIGHT) * 3 / 2;
                self.wheel_accum += -delta * scroll_px_per_notch;
                let step = self.wheel_accum / 120;
                if step != 0 {
                    self.wheel_accum %= 120;
                    let next = (self.scroll_y + step).clamp(0, max_scroll);
                    if next != self.scroll_y {
                        self.scroll_y = next;
                        self.invalidate_list();
                    }
                }
                return true;
            }
        }
        // Record key combinations directly when focused inside the Global shortcut box.
        if self.editing && unsafe { GetFocus() } == self.controls.hotkey {
            // Swallow WM_CHAR/WM_SYSCHAR so Alt+key never emits a Windows error beep.
            if message.message == WM_CHAR || message.message == WM_SYSCHAR {
                return true;
            }
            if message.message == WM_KEYDOWN || message.message == WM_SYSKEYDOWN {
                let key = message.wParam as u16;
                if key == VK_TAB {
                    return false;
                }
                if key == VK_ESCAPE {
                    self.set_view(false);
                    return true;
                }
                let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
                let alt = unsafe { GetKeyState(VK_MENU as i32) } < 0;
                let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
                if ctrl && !alt && !shift && key == b'S' as u16 {
                    if message.lParam & (1 << 30) == 0 {
                        self.save();
                    }
                    return true;
                }
                if matches!(
                    key,
                    VK_CONTROL
                        | VK_LCONTROL
                        | VK_RCONTROL
                        | VK_MENU
                        | VK_LMENU
                        | VK_RMENU
                        | VK_SHIFT
                        | VK_LSHIFT
                        | VK_RSHIFT
                        | VK_LWIN
                        | VK_RWIN
                ) {
                    return true;
                }
                // Queue text update until after state.borrow_mut() drops (zero re-entrancy).
                if let Some(label) = format_recorded_hotkey(ctrl, alt, shift, key)
                    && storage::parse_hotkey(&label).is_some()
                {
                    self.pending_hotkey_text = Some(label);
                    self.hotkey_feedback = HotkeyFeedback::Recorded;
                } else {
                    self.hotkey_feedback = HotkeyFeedback::Invalid;
                }
                self.invalidate_hotkey_band();
                return true;
            }
        }
        if message.message != WM_KEYDOWN {
            return false;
        }
        let focus = unsafe { GetFocus() };
        if focus != self.hwnd && unsafe { IsChild(self.hwnd, focus) } == 0 {
            return false;
        }
        let key = message.wParam as u16;
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        let is_repeat = message.lParam & (1 << 30) != 0;
        if key == VK_ESCAPE {
            if !is_repeat {
                if self.editing {
                    self.set_view(false);
                } else {
                    self.hide();
                }
            }
            return true;
        }
        // Ctrl+S saves settings from anywhere inside Settings (swallow in Search to prevent control char).
        if ctrl && key == b'S' as u16 {
            if self.editing && !is_repeat {
                self.save();
            }
            return true;
        }
        // Ctrl+, opens Settings from search mode (matching macOS Spotlight convention)
        if ctrl && key == VK_OEM_COMMA {
            if !self.editing && !is_repeat {
                self.set_view(true);
            }
            return true;
        }
        if self.editing || ![self.controls.search, self.controls.list].contains(&focus) {
            return false;
        }
        match key {
            VK_F3 if !is_repeat && !self.pending && !self.debounced_query => {
                if unsafe { GetKeyState(VK_SHIFT as i32) } < 0 {
                    if self.pages.pop().is_none() {
                        return true;
                    }
                } else if let Some(cursor) = self.next_page.take() {
                    self.pages.push(cursor);
                } else {
                    return true;
                }
                self.reset_scroll = true;
                self.note = None;
                self.dispatch_query(text(self.controls.search));
            }
            VK_RETURN => self.activate(ctrl),
            VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT if !self.rows.is_empty() => {
                let current = self.selected().unwrap_or(0);
                let index = match key {
                    VK_UP => current.saturating_sub(1),
                    VK_DOWN => (current + 1).min(self.rows.len() - 1),
                    VK_PRIOR => current.saturating_sub(6),
                    _ => (current + 6).min(self.rows.len() - 1),
                };
                self.select(index);
            }
            _ => return false,
        }
        true
    }

    fn activate(&mut self, reveal: bool) {
        // Previous rows remain painted while the new query is pending.
        // Never execute a file belonging to a different query or a hidden view.
        let Some(path) = activation_path(
            &self.rows,
            self.selected_index,
            self.reset_scroll || self.debounced_query,
            self.editing,
            self.visible(),
        ) else {
            return;
        };
        let now = Instant::now();
        if self
            .last_activate
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(250))
        {
            return;
        }
        self.last_activate = Some(now);
        self.shell_epoch = self.shell_epoch.wrapping_add(1);
        let epoch = self.shell_epoch;
        let sender = self.shell_tx.clone();
        thread::spawn(move || {
            let result = win::open_item(&path, reveal).map_err(|error| {
                format!(
                    "Could not {} the item. {error}",
                    if reveal { "show" } else { "open" }
                )
            });
            let _ = sender.send((epoch, result));
            let target = UI_HWND.load(Ordering::Acquire);
            if !target.is_null() {
                // SAFETY: target is the live UI window handle cleared in WM_DESTROY.
                unsafe { PostMessageW(target, SHELL_READY, 0, 0) };
            }
        });
    }

    fn tray(&mut self, command: u32) {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY,
            ..Default::default()
        };
        let title = wide(TITLE);
        data.szTip[..title.len()].copy_from_slice(&title);
        // SAFETY: The notification data is valid throughout the synchronous call.
        unsafe {
            data.hIcon = app_icon();
            let result = Shell_NotifyIconW(command, &data);
            self.tray_added = command != NIM_DELETE && result != 0;
            self.tray_retry = Instant::now() + Duration::from_secs(5);
        }
        if command != NIM_DELETE {
            self.sync_timer();
        }
    }

    fn menu(&mut self) {
        // SAFETY: The popup menu and each label live through TrackPopupMenuEx.
        let choice = unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let status = self.catalog.status().unwrap_or_else(|| self.status.clone());
            if status.skipped > 0 {
                let detail = format!(
                    "Standard scan · {} access denied · {} other errors",
                    status.denied,
                    status.skipped.saturating_sub(status.denied)
                );
                AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(detail).as_ptr());
            }
            let admin = if self.admin.is_some() {
                "End administrator search"
            } else {
                "Administrator search…"
            };
            for (id, label) in [
                (MENU_OPEN, "Find files"),
                (MENU_SETTINGS, "Settings…"),
                (MENU_REBUILD, "Rebuild index"),
                (MENU_ADMIN, admin),
                (0, ""),
                (MENU_EXIT, "Exit"),
            ] {
                AppendMenuW(
                    menu,
                    if id == 0 { MF_SEPARATOR } else { MF_STRING },
                    id,
                    wide(label).as_ptr(),
                );
            }
            let mut cursor = POINT::default();
            GetCursorPos(&mut cursor);
            SetForegroundWindow(self.hwnd);
            let choice = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                cursor.x,
                cursor.y,
                self.hwnd,
                null(),
            );
            DestroyMenu(menu);
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            choice as usize
        };
        match choice {
            MENU_OPEN => self.show(false),
            MENU_SETTINGS => self.show(true),
            MENU_REBUILD => {
                self.note = None;
                self.indexer.rebuild();
                self.show(false);
            }
            MENU_ADMIN if self.admin.is_some() => {
                self.end_admin();
                self.show(false);
            }
            MENU_ADMIN => {
                let mut exclusions = self.settings.exclusions.clone();
                exclusions.push(self.directory.clone());
                self.admin = Some(admin::Session::start(Arc::clone(&self.catalog), exclusions));
                self.admin_status = "Waiting for administrator approval".into();
                self.note = None;
                self.sync_timer();
                self.show(false);
            }
            MENU_EXIT => {
                // WM_DESTROY runs after this state borrow ends.
                unsafe { PostMessageW(self.hwnd, EXIT, 0, 0) };
            }
            _ => {}
        }
    }

    fn end_admin(&mut self) {
        if self.admin.is_some() {
            self.request_id.fetch_add(1, Ordering::AcqRel);
            self.pending = false;
            self.generation = u64::MAX;
            self.pages.clear();
            self.next_page = None;
            self.admin = None;
            self.render_rows(Vec::new());
        }
        self.admin_status.clear();
        self.sync_timer();
    }
}

fn create_child(
    parent: HWND,
    class: &str,
    title: &str,
    style: u32,
    extended: u32,
    id: u16,
) -> io::Result<HWND> {
    // SAFETY: Both strings are terminated, and the child is attached to the current UI thread.
    let handle = unsafe {
        CreateWindowExW(
            extended,
            wide(class).as_ptr(),
            wide(title).as_ptr(),
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            parent,
            id as usize as HMENU,
            GetModuleHandleW(null()),
            null(),
        )
    };
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(handle)
    }
}

fn text(control: HWND) -> String {
    // SAFETY: The handle belongs to the UI thread and its edit text is copied into a live buffer.
    unsafe {
        let length = GetWindowTextLengthW(control).max(0) as usize;
        let mut buffer = vec![0; length + 1];
        let copied =
            GetWindowTextW(control, buffer.as_mut_ptr(), buffer.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&buffer[..copied])
    }
}

fn set_text(control: HWND, text: &str) {
    // SAFETY: The terminated string outlives the synchronous call.
    unsafe { SetWindowTextW(control, wide(text).as_ptr()) };
}

fn fill_rounded_alpha(dc: HDC, area: RECT, radius: i32, color: COLORREF, alpha: u8) {
    fill_rounded_alpha_impl(dc, area, radius, color, alpha, None);
}

fn fill_rounded_alpha_bordered(
    dc: HDC,
    area: RECT,
    radius: i32,
    color: COLORREF,
    alpha: u8,
    top_border: COLORREF,
    bottom_border: COLORREF,
) {
    fill_rounded_alpha_impl(
        dc,
        area,
        radius,
        color,
        alpha,
        Some((top_border, bottom_border)),
    );
}

fn fill_rounded_alpha_impl(
    dc: HDC,
    area: RECT,
    radius: i32,
    color: COLORREF,
    alpha: u8,
    border: Option<(COLORREF, COLORREF)>,
) {
    let w = area.right - area.left;
    let h = area.bottom - area.top;
    if w <= 0 || h <= 0 {
        return;
    }
    let r = (radius.max(0) as f32).min(w.min(h) as f32 * 0.5);
    let cr = (color & 0xff) as f32;
    let cg = ((color >> 8) & 0xff) as f32;
    let cb = ((color >> 16) & 0xff) as f32;
    let base_a = alpha as f32 / 255.0;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = null_mut();
    // SAFETY: DIB section matches dimensions w*h*4 and is released after AlphaBlend.
    unsafe {
        let mem = CreateCompatibleDC(dc);
        if mem.is_null() {
            return;
        }
        let dib = CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            if !dib.is_null() {
                DeleteObject(dib);
            }
            DeleteDC(mem);
            return;
        }
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
        let half_w = w as f32 * 0.5;
        let half_h = h as f32 * 0.5;
        let bx = (half_w - r).max(0.0);
        let by = (half_h - r).max(0.0);
        let ri_cut = (r.ceil() as i32 + 1).min(w / 2).min(h / 2);
        let has_border = border.is_some();
        // Precompute flat interior pixel once — skips f32::sqrt() for ~90%+ of pixels!
        let flat_ai = (base_a * 255.0 + 0.5) as u32;
        let flat_pixel = (flat_ai << 24)
            | (((cr * base_a + 0.5) as u32) << 16)
            | (((cg * base_a + 0.5) as u32) << 8)
            | ((cb * base_a + 0.5) as u32);
        for py in 0..h {
            let row = (py * w) as usize;
            let in_y_mid = py >= ri_cut && py < h - ri_cut;
            if in_y_mid && !has_border {
                pixels[row..row + w as usize].fill(flat_pixel);
                continue;
            }
            let dy = (py as f32 + 0.5 - half_h).abs() - by;
            let grad_t = py as f32 / (h - 1).max(1) as f32;
            for px in 0..w {
                if in_y_mid && px >= ri_cut && px < w - ri_cut {
                    pixels[row + px as usize] = flat_pixel;
                    continue;
                }
                let dx = (px as f32 + 0.5 - half_w).abs() - bx;
                let qx = dx.max(0.0);
                let qy = dy.max(0.0);
                let dist = (qx * qx + qy * qy).sqrt() + dx.max(dy).min(0.0) - r;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    pixels[row + px as usize] = 0;
                    continue;
                }
                let mut pr = cr;
                let mut pg = cg;
                let mut pb = cb;
                let mut pa = base_a;
                if let Some((tb, bb)) = border {
                    // Smooth 1px inner border along the rounded SDF contour (no flat top line).
                    let edge = (dist + 1.0).clamp(0.0, 1.0);
                    if edge > 0.0 {
                        let br = (tb & 0xff) as f32 * (1.0 - grad_t) + (bb & 0xff) as f32 * grad_t;
                        let bg = ((tb >> 8) & 0xff) as f32 * (1.0 - grad_t)
                            + ((bb >> 8) & 0xff) as f32 * grad_t;
                        let bbl = ((tb >> 16) & 0xff) as f32 * (1.0 - grad_t)
                            + ((bb >> 16) & 0xff) as f32 * grad_t;
                        pr = pr * (1.0 - edge) + br * edge;
                        pg = pg * (1.0 - edge) + bg * edge;
                        pb = pb * (1.0 - edge) + bbl * edge;
                        pa = pa * (1.0 - edge) + 1.0 * edge;
                    }
                }
                let a = (cov * pa).clamp(0.0, 1.0);
                let ai = (a * 255.0 + 0.5) as u32;
                let ri = (pr * a + 0.5) as u32;
                let gi = (pg * a + 0.5) as u32;
                let bi = (pb * a + 0.5) as u32;
                pixels[row + px as usize] = (ai << 24) | (ri << 16) | (gi << 8) | bi;
            }
        }
        let old = SelectObject(mem, dib);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        AlphaBlend(dc, area.left, area.top, w, h, mem, 0, 0, w, h, blend);
        SelectObject(mem, old);
        DeleteObject(dib);
        DeleteDC(mem);
    }
}

fn activation_path(
    rows: &[ResultRow],
    selection: Option<usize>,
    awaiting_query: bool,
    editing: bool,
    visible: bool,
) -> Option<PathBuf> {
    if awaiting_query || editing || !visible {
        return None;
    }
    Some(rows.get(selection?)?.path.clone())
}

fn compute_thumb(total_h: i32, track_h: i32, scroll_y: i32, min_thumb: i32) -> (i32, i32) {
    if total_h <= track_h || track_h <= 0 {
        return (0, track_h.max(0));
    }
    let thumb_h = ((track_h as i64 * track_h as i64) / total_h as i64)
        .clamp(min_thumb.clamp(0, track_h) as i64, track_h as i64) as i32;
    let max_scroll = (total_h - track_h).max(1);
    let ratio = (scroll_y.clamp(0, max_scroll) as f32) / max_scroll as f32;
    let thumb_y = ((track_h - thumb_h) as f32 * ratio + 0.5) as i32;
    (thumb_y, thumb_h)
}

fn client_animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes a BOOL (i32) into enabled.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        )
    };
    ok == 0 || enabled != 0
}

fn blend_color(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| {
        let x = ((a >> shift) & 0xff) as f32;
        let y = ((b >> shift) & 0xff) as f32;
        (x + (y - x) * t + 0.5) as u32
    };
    rgb(ch(0), ch(8), ch(16))
}

fn hairline_h(dc: HDC, left: i32, right: i32, y: i32, color: COLORREF) {
    let rect = RECT {
        left,
        top: y,
        right,
        bottom: y + 1,
    };
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &rect, brush);
        DeleteObject(brush);
    }
}

fn hairline_v(dc: HDC, x: i32, top: i32, bottom: i32, color: COLORREF) {
    let rect = RECT {
        left: x,
        top,
        right: x + 1,
        bottom,
    };
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &rect, brush);
        DeleteObject(brush);
    }
}

fn frame_rect(dc: HDC, area: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FrameRect(dc, &area, brush);
        DeleteObject(brush);
    }
}

fn draw_magnifying_glass(dc: HDC, x: i32, y: i32, size: i32, color: COLORREF) {
    let stroke = (size / 10).max(2);
    let ring = size * 68 / 100;
    // SAFETY: Temporary pen is restored and deleted before returning.
    unsafe {
        let pen = CreatePen(PS_SOLID, stroke, color);
        let old_pen = SelectObject(dc, pen);
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        Ellipse(dc, x, y, x + ring, y + ring);
        let start_x = x + ring * 82 / 100;
        let start_y = y + ring * 82 / 100;
        MoveToEx(dc, start_x, start_y, null_mut());
        LineTo(dc, x + size - stroke / 2, y + size - stroke / 2);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        DeleteObject(pen);
    }
}

fn format_recorded_hotkey(ctrl: bool, alt: bool, shift: bool, key: u16) -> Option<String> {
    if !ctrl && !alt {
        return None;
    }
    let key_name = match key {
        VK_SPACE => "Space".to_owned(),
        0x30..=0x39 | 0x41..=0x5a => (key as u8 as char).to_string(),
        0x70..=0x87 if key != VK_F12 => format!("F{}", key - 0x6f),
        _ => return None,
    };
    let mut label = String::new();
    if ctrl {
        label.push_str("Ctrl+");
    }
    if alt {
        label.push_str("Alt+");
    }
    if shift {
        label.push_str("Shift+");
    }
    label.push_str(&key_name);
    Some(label)
}

fn rect_contains(rect: RECT, point: POINT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

fn app_icon() -> HICON {
    // SAFETY: The low-word pointer identifies an icon resource in the running executable.
    unsafe { LoadIconW(GetModuleHandleW(null()), 101usize as *const u16) }
}

fn find_scoped_window(class: &[u16], prop_name: &str) -> Option<HWND> {
    let prop = wide(prop_name);
    let mut cursor = null_mut();
    // SAFETY: Enumerates top-level windows with our class and checks our instance property.
    unsafe {
        loop {
            cursor = FindWindowExW(null_mut(), cursor, class.as_ptr(), null());
            if cursor.is_null() {
                return None;
            }
            if !GetPropW(cursor, prop.as_ptr()).is_null() {
                return Some(cursor);
            }
        }
    }
}

fn work_area(window: HWND) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: The monitor handle is selected by Windows and info is a writable MONITORINFO.
    let ok = unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(window, MONITOR_DEFAULTTOPRIMARY),
            &mut info,
        )
    };
    (ok != 0).then_some(info.rcWork)
}

fn work_area_for_show(fallback_dpi: i32) -> Option<(RECT, i32)> {
    // Prefer the foreground window's monitor, falling back to the cursor's monitor
    // when the desktop/shell window is focused or GetForegroundWindow() returns null.
    let (monitor, ok, info) = unsafe {
        let fg = GetForegroundWindow();
        let shell = GetShellWindow();
        let monitor = if fg.is_null() || fg == shell {
            let mut cursor = POINT::default();
            if GetCursorPos(&mut cursor) != 0 {
                MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST)
            } else {
                MonitorFromWindow(null_mut(), MONITOR_DEFAULTTOPRIMARY)
            }
        } else {
            MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY)
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let ok = GetMonitorInfoW(monitor, &mut info);
        (monitor, ok, info)
    };
    if ok == 0 {
        return None;
    }
    let mut x = 0u32;
    let mut y = 0u32;
    let dpi = unsafe {
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) == 0 && x > 0 {
            x as i32
        } else {
            fallback_dpi.max(96)
        }
    };
    Some((info.rcWork, dpi))
}

fn hotkey_matches_input(hotkey: &Hotkey, vk: u32, ctrl: bool, alt: bool, shift: bool) -> bool {
    let mut modifiers = 0u32;
    if ctrl {
        modifiers |= MOD_CONTROL;
    }
    if alt {
        modifiers |= MOD_ALT;
    }
    if shift {
        modifiers |= MOD_SHIFT;
    }
    hotkey.key == vk && hotkey.modifiers == modifiers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_thumb_clamps_smoothly() {
        let (y0, h) = compute_thumb(1000, 300, 0, 28);
        assert_eq!(y0, 0);
        assert!((28..=300).contains(&h));
        let (y_end, h_end) = compute_thumb(1000, 300, 700, 28);
        assert_eq!(y_end + h_end, 300);
        let (y_over, _) = compute_thumb(1000, 300, 9999, 28);
        assert_eq!(y_over, y_end);
    }

    #[test]
    fn matches_registered_hotkey_only_on_exact_chord() {
        let hotkey = storage::parse_hotkey("Ctrl+Alt+Space").expect("valid hotkey");
        assert!(hotkey_matches_input(&hotkey, 0x20, true, true, false));
        assert!(!hotkey_matches_input(&hotkey, 0x20, true, false, false));
        assert!(!hotkey_matches_input(&hotkey, 0x20, true, true, true));
        assert!(!hotkey_matches_input(
            &hotkey,
            u32::from(b'A'),
            true,
            true,
            false
        ));
    }

    #[test]
    fn thumb_fits_tiny_viewports() {
        assert_eq!(compute_thumb(1000, 12, 500, 28), (0, 12));
    }

    #[test]
    fn activation_requires_current_visible_selection() {
        let rows = [ResultRow {
            path: r"C:\docs\old.pdf".into(),
            directory: false,
        }];
        for (selection, awaiting, editing, visible) in [
            (Some(0), true, false, true),
            (Some(0), false, true, true),
            (Some(0), false, false, false),
            (Some(1), false, false, true),
            (None, false, false, true),
        ] {
            assert!(activation_path(&rows, selection, awaiting, editing, visible).is_none());
        }
        assert_eq!(
            activation_path(&rows, Some(0), false, false, true),
            Some(rows[0].path.clone())
        );
    }
}
