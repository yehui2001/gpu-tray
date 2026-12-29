mod taskbar;
use std::{
    cell::RefCell,
    collections::HashMap,
    iter::once,
    mem::size_of,
    ptr::{null, null_mut},
    sync::mpsc::{Receiver, Sender},
};

use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetLocalTime},
    UI::{HiDpi::*, Shell::*, WindowsAndMessaging::*},
};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};

use crate::monitor::{self, Config, Event, Gpu, Request};

const CLASS: &str = "RemoteGpuMonitorWindow";
const TITLE: &str = "GPU 监控";
const WM_SAMPLE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_OPEN: u32 = WM_APP + 3;
const REFRESH: usize = 101;
const APPLY: usize = 102;
const CANCEL: usize = 103;
const COLLAPSE: usize = 104;
const EXPAND: usize = 108;
const TOGGLE_METRIC: usize = 109;
const EXIT: usize = 105;
const DETAILS: usize = 106;
const OPEN: usize = 107;
const ADD_HOST: usize = 203;
const REMOVE_HOST: usize = 204;
const HOST_LIST: usize = 205;
const METRIC_UTIL: usize = 206;
const METRIC_MEM: usize = 207;
const STRIP_SERVER_BASE: usize = 8192;
const STRIP_SERVER_MAX: usize = monitor::MAX_HOSTS;

const WIDTH: i32 = 440;
const HEIGHT: i32 = 512;
const BACK: u32 = rgb(247, 248, 251);
const INK: u32 = rgb(17, 31, 54);
const MUTED: u32 = rgb(76, 96, 125);
const LINE: u32 = rgb(222, 230, 242);
const BLUE: u32 = rgb(36, 93, 213);
const TEAL: u32 = rgb(0, 124, 107);
const WHITE: u32 = rgb(255, 255, 255);
const AMBER: u32 = rgb(153, 85, 0);

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | ((g as u32) << 8) | ((b as u32) << 16)
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

pub struct ServerState {
    pub gpus: Vec<Gpu>,
    pub updated: String,
    pub error: Option<String>,
    pub connecting: bool,
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            gpus: Vec::new(),
            updated: String::new(),
            error: None,
            connecting: true,
        }
    }
}

struct App {
    bar: taskbar::Bar,
    config: Config,
    states: HashMap<String, ServerState>,
    out: Sender<Request>,
    inbox: Receiver<Event>,
    control_font: HFONT,
    controls: Vec<(HWND, BoxRect)>,
    host: HWND,
    host_list: HWND,
    add_host: HWND,
    remove_host: HWND,
    seconds: HWND,
    expanded: HWND,
    collapsed: HWND,
    metric_util: HWND,
    metric_mem: HWND,
    details: HWND,
    icon: HICON,
    taskbar_created: u32,
    tray_available: bool,
}

#[derive(Clone, Copy)]
struct BoxRect(i32, i32, i32, i32);

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(once(0)).collect()
}

fn with_app<R>(action: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|slot| slot.try_borrow_mut().ok()?.as_mut().map(action))
}

unsafe fn message(window: HWND, text: &str, flags: u32) {
    MessageBoxW(window, wide(text).as_ptr(), wide(TITLE).as_ptr(), flags);
}

pub fn run() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let class = wide(CLASS);
        let existing = FindWindowW(class.as_ptr(), null());
        if !existing.is_null() {
            PostMessageW(existing, WM_OPEN, 0, 0);
            return;
        }

        let instance = GetModuleHandleW(null());
        let icon = gpu_icon(instance);
        let descriptor = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hIcon: icon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if RegisterClassW(&descriptor) == 0 {
            message(null_mut(), "无法注册 GPU 监控窗口。", MB_ICONERROR);
            return;
        }

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("GPU 监控 · 设置").as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WIDTH,
            HEIGHT,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            message(null_mut(), "无法创建 GPU 监控窗口。", MB_ICONERROR);
            return;
        }

        let raw_window = window as usize;
        let (out, inbox) = monitor::start(move || {
            PostMessageW(raw_window as HWND, WM_SAMPLE, 0, 0);
        });
        let config = Config::load();
        let _ = out.send(Request::Apply(config.clone()));
        let mut states = HashMap::new();
        for host in &config.hosts {
            states.insert(host.clone(), ServerState::default());
        }
        let mut app = App {
            bar: taskbar::Bar::new(window),
            config,
            states,
            out,
            inbox,
            control_font: null_mut(),
            controls: Vec::new(),
            host: null_mut(),
            host_list: null_mut(),
            add_host: null_mut(),
            remove_host: null_mut(),
            seconds: null_mut(),
            expanded: null_mut(),
            collapsed: null_mut(),
            metric_util: null_mut(),
            metric_mem: null_mut(),
            details: null_mut(),
            icon,
            taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            tray_available: false,
        };
        app.create_controls(window);
        app.tray_available = app.tray(window, NIM_ADD);
        let corner = 2u32;
        let caption = BACK;
        let text_color = INK;
        for (attribute, value) in [(33, corner), (35, caption), (36, text_color)] {
            DwmSetWindowAttribute(window, attribute, (&value as *const u32).cast(), 4);
        }
        layout(window, &mut app);
        app.bar
            .update_layout(&app.config.hosts, &app.states, app.config.show_all);
        APP.with(|slot| *slot.borrow_mut() = Some(app));
        with_app(|app| app.bar.position());
        let mut packet = MSG::default();
        while GetMessageW(&mut packet, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(window, &packet) == 0 {
                TranslateMessage(&packet);
                DispatchMessageW(&packet);
            }
        }
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().take() {
                if !app.control_font.is_null() {
                    DeleteObject(app.control_font);
                }
            }
        });
        if !icon.is_null() {
            DestroyIcon(icon);
        }
    }
}

impl App {
    fn has_error(&self) -> bool {
        self.config.hosts.iter().any(|host| {
            self.states
                .get(host)
                .is_some_and(|state| state.error.is_some())
        })
    }

    unsafe fn create_controls(&mut self, window: HWND) {
        self.host = self.control(
            window,
            "EDIT",
            "",
            ES_AUTOHSCROLL as u32,
            201,
            BoxRect(36, 58, 264, 32),
        );
        self.add_host = self.control(
            window,
            "BUTTON",
            "添加",
            WS_GROUP,
            ADD_HOST,
            BoxRect(312, 58, 92, 32),
        );
        self.host_list = self.control(
            window,
            "LISTBOX",
            "",
            LBS_NOTIFY as u32 | WS_VSCROLL,
            HOST_LIST,
            BoxRect(36, 100, 264, 112),
        );
        self.remove_host = self.control(
            window,
            "BUTTON",
            "移除选中",
            0,
            REMOVE_HOST,
            BoxRect(312, 100, 92, 32),
        );
        self.seconds = self.control(
            window,
            "EDIT",
            &self.config.seconds.to_string(),
            ES_NUMBER as u32,
            202,
            BoxRect(110, 322, 64, 30),
        );
        SendMessageW(self.host, 0x00C5, 120, 0); // EM_LIMITTEXT
        SendMessageW(
            self.host,
            0x1501, // EM_SETCUEBANNER
            1,
            wide("输入 SSH 别名或 user@host，回车添加").as_ptr() as isize,
        );
        SendMessageW(self.seconds, 0x00C5, 3, 0);
        self.collapsed = self.control(
            window,
            "BUTTON",
            "折叠前 3 项",
            WS_GROUP | BS_AUTORADIOBUTTON as u32,
            COLLAPSE,
            BoxRect(112, 390, 114, 26),
        );
        self.expanded = self.control(
            window,
            "BUTTON",
            "全部显示（可翻页）",
            BS_AUTORADIOBUTTON as u32,
            EXPAND,
            BoxRect(232, 390, 176, 26),
        );
        self.metric_util = self.control(
            window,
            "BUTTON",
            "GPU 利用率",
            WS_GROUP | BS_AUTORADIOBUTTON as u32,
            METRIC_UTIL,
            BoxRect(110, 358, 120, 26),
        );
        self.metric_mem = self.control(
            window,
            "BUTTON",
            "显存占用率",
            BS_AUTORADIOBUTTON as u32,
            METRIC_MEM,
            BoxRect(234, 358, 170, 26),
        );
        self.control(
            window,
            "BUTTON",
            "取消",
            WS_GROUP,
            CANCEL,
            BoxRect(232, 459, 86, 34),
        );
        self.control(
            window,
            "BUTTON",
            "保存设置",
            BS_DEFPUSHBUTTON as u32,
            APPLY,
            BoxRect(330, 459, 90, 34),
        );
        self.details = self.control(
            window,
            "BUTTON",
            "连接详情",
            0,
            DETAILS,
            BoxRect(126, 460, 86, 32),
        );
        self.reset_controls();
        self.update_buttons();
    }

    unsafe fn sync_metric_controls(&self) {
        SendMessageW(
            self.metric_util,
            BM_SETCHECK,
            usize::from(!self.config.memory_percent),
            0,
        );
        SendMessageW(
            self.metric_mem,
            BM_SETCHECK,
            usize::from(self.config.memory_percent),
            0,
        );
    }

    unsafe fn reset_controls(&self) {
        SetWindowTextW(self.host, null());
        SendMessageW(self.host_list, LB_RESETCONTENT, 0, 0);
        for host in &self.config.hosts {
            SendMessageW(
                self.host_list,
                LB_ADDSTRING,
                0,
                wide(host).as_ptr() as isize,
            );
        }
        if !self.config.hosts.is_empty() {
            SendMessageW(self.host_list, LB_SETCURSEL, 0, 0);
        }
        SetWindowTextW(
            self.seconds,
            wide(&self.config.seconds.to_string()).as_ptr(),
        );
        SendMessageW(
            self.collapsed,
            BM_SETCHECK,
            usize::from(!self.config.show_all),
            0,
        );
        SendMessageW(
            self.expanded,
            BM_SETCHECK,
            usize::from(self.config.show_all),
            0,
        );
        self.sync_metric_controls();
        self.update_remove_button();
    }

    unsafe fn update_remove_button(&self) {
        let selected = SendMessageW(self.host_list, LB_GETCURSEL, 0, 0) >= 0;
        EnableWindow(self.remove_host, i32::from(selected));
    }

    unsafe fn add_host_from_input(&mut self, window: HWND) {
        let raw = control_text(self.host);
        let host = match monitor::validate_host_name(&raw) {
            Ok(host) => host,
            Err(error) => {
                message(window, error, MB_ICONWARNING);
                SetFocus(self.host);
                return;
            }
        };
        if SendMessageW(self.host_list, LB_GETCOUNT, 0, 0) as usize >= monitor::MAX_HOSTS {
            message(
                window,
                &format!("最多添加 {} 台 SSH 服务器。", monitor::MAX_HOSTS),
                MB_ICONWARNING,
            );
            return;
        }
        if SendMessageW(
            self.host_list,
            LB_FINDSTRINGEXACT,
            usize::MAX,
            wide(&host).as_ptr() as isize,
        ) >= 0
        {
            message(window, "这台服务器已经在列表中了。", MB_ICONINFORMATION);
            SetFocus(self.host);
            return;
        }
        let index = SendMessageW(
            self.host_list,
            LB_ADDSTRING,
            0,
            wide(&host).as_ptr() as isize,
        );
        if index >= 0 {
            SendMessageW(self.host_list, LB_SETCURSEL, index as usize, 0);
            SetWindowTextW(self.host, null());
        }
        self.update_remove_button();
        SetFocus(self.host);
    }

    unsafe fn remove_selected_host(&mut self) {
        let selected = SendMessageW(self.host_list, LB_GETCURSEL, 0, 0);
        if selected < 0 {
            self.update_remove_button();
            return;
        }
        SendMessageW(self.host_list, LB_DELETESTRING, selected as usize, 0);
        let count = SendMessageW(self.host_list, LB_GETCOUNT, 0, 0);
        if count > 0 {
            let next = (selected as usize).min(count as usize - 1);
            SendMessageW(self.host_list, LB_SETCURSEL, next, 0);
        }
        self.update_remove_button();
    }

    unsafe fn pending_hosts(&self) -> Vec<String> {
        let count = SendMessageW(self.host_list, LB_GETCOUNT, 0, 0).max(0) as usize;
        (0..count)
            .map(|index| {
                let len = SendMessageW(self.host_list, LB_GETTEXTLEN, index, 0).max(0) as usize;
                let mut buf = vec![0u16; len + 1];
                let copied =
                    SendMessageW(self.host_list, LB_GETTEXT, index, buf.as_mut_ptr() as isize)
                        .max(0) as usize;
                String::from_utf16_lossy(&buf[..copied.min(len)])
            })
            .collect()
    }

    unsafe fn control(
        &mut self,
        parent: HWND,
        class: &str,
        label: &str,
        style: u32,
        id: usize,
        rect: BoxRect,
    ) -> HWND {
        let edit_border = if class == "EDIT" || class == "LISTBOX" {
            WS_EX_CLIENTEDGE
        } else {
            0
        };
        let hwnd = CreateWindowExW(
            edit_border,
            wide(class).as_ptr(),
            wide(label).as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
            0,
            0,
            0,
            0,
            parent,
            id as HMENU,
            GetModuleHandleW(null()),
            null(),
        );
        self.controls.push((hwnd, rect));
        hwnd
    }

    unsafe fn update_buttons(&self) {
        ShowWindow(
            self.details,
            if self.has_error() { SW_SHOW } else { SW_HIDE },
        );
    }

    fn details_report(&self) -> String {
        let mut lines = Vec::new();
        for (index, host) in self.config.hosts.iter().enumerate() {
            match self.states.get(host) {
                Some(state) if state.error.is_some() => {
                    lines.push(format!(
                        "[离线] {host}\n  {}",
                        state.error.as_deref().unwrap_or("连接失败")
                    ));
                }
                Some(state) if state.connecting && state.gpus.is_empty() => {
                    lines.push(format!("[连接中] {host}"));
                }
                Some(state) => {
                    lines.push(format!(
                        "[正常] {host}（{} 张 GPU，更新于 {}）",
                        state.gpus.len(),
                        if state.updated.is_empty() {
                            "—"
                        } else {
                            &state.updated
                        }
                    ));
                }
                None => lines.push(format!("[未连接] {host}")),
            }
            if index + 1 < self.config.hosts.len() {
                lines.push(String::new());
            }
        }
        lines.join("\n")
    }

    unsafe fn command(&mut self, window: HWND, command: usize) {
        match command {
            REFRESH => {
                for state in self.states.values_mut() {
                    state.connecting = true;
                }
                let _ = self.out.send(Request::Refresh);
            }
            ADD_HOST => self.add_host_from_input(window),
            REMOVE_HOST => self.remove_selected_host(),
            TOGGLE_METRIC => {
                self.config.memory_percent = !self.config.memory_percent;
                if let Err(err) = self.config.save() {
                    message(window, &format!("设置保存失败。\n{err}"), MB_ICONWARNING);
                    return;
                }
                self.sync_metric_controls();
                if self.tray_available {
                    self.tray(window, NIM_MODIFY);
                }
            }
            APPLY => {
                let pending = self.pending_hosts();
                let result = Config::parse(&pending.join(","), &control_text(self.seconds));
                match result {
                    Ok(mut config) => {
                        config.show_all = SendMessageW(self.expanded, BM_GETCHECK, 0, 0) == 1;
                        config.memory_percent =
                            SendMessageW(self.metric_mem, BM_GETCHECK, 0, 0) == 1;
                        if let Err(err) = config.save() {
                            message(window, &format!("设置保存失败。\n{err}"), MB_ICONWARNING);
                            return;
                        }
                        self.states.retain(|host, _| config.hosts.contains(host));
                        for host in &config.hosts {
                            if !self.states.contains_key(host) {
                                self.states.insert(host.clone(), ServerState::default());
                            }
                        }
                        self.config = config;
                        if self.tray_available {
                            self.tray(window, NIM_MODIFY);
                        }
                        self.bar.reset_browse();
                        self.bar.update_layout(
                            &self.config.hosts,
                            &self.states,
                            self.config.show_all,
                        );
                        self.reset_controls();
                        if self.tray_available {
                            ShowWindow(window, SW_HIDE);
                        }
                        let _ = self.out.send(Request::Apply(self.config.clone()));
                    }
                    Err(error) => message(window, error, MB_ICONWARNING),
                }
            }
            CANCEL | 2 => {
                PostMessageW(window, WM_CLOSE, 0, 0);
            }
            DETAILS => {
                message(
                    window,
                    &self.details_report(),
                    if self.has_error() {
                        MB_ICONWARNING
                    } else {
                        MB_ICONINFORMATION
                    },
                );
            }
            OPEN => open(window),
            EXIT => {
                DestroyWindow(window);
            }
            other if (STRIP_SERVER_BASE..STRIP_SERVER_BASE + STRIP_SERVER_MAX).contains(&other) => {
                self.bar
                    .select_strip_server(&self.config.hosts, other - STRIP_SERVER_BASE);
                if self.tray_available {
                    self.tray(window, NIM_MODIFY);
                }
            }
            _ => return,
        }
        if command != EXIT {
            self.update_buttons();
            self.bar.refresh();
            InvalidateRect(window, null(), 0);
        }
    }

    unsafe fn drain(&mut self, window: HWND) {
        let mut changed = false;
        while let Ok(event) = self.inbox.try_recv() {
            match event {
                Event::Connecting { host } if self.config.hosts.contains(&host) => {
                    self.states.entry(host).or_default().connecting = true;
                }
                Event::Sample { host, result } if self.config.hosts.contains(&host) => {
                    let state = self.states.entry(host).or_default();
                    state.connecting = false;
                    match result {
                        Ok(gpus) => {
                            state.gpus = gpus;
                            state.error = None;
                            let mut time = SYSTEMTIME::default();
                            GetLocalTime(&mut time);
                            state.updated = format!(
                                "{:02}:{:02}:{:02}",
                                time.wHour, time.wMinute, time.wSecond
                            );
                        }
                        Err(error) => state.error = Some(error),
                    }
                }
                _ => continue,
            }
            changed = true;
        }
        if changed {
            self.bar
                .update_layout(&self.config.hosts, &self.states, self.config.show_all);
            self.update_buttons();
            self.bar.refresh();
            if self.tray_available {
                self.tray(window, NIM_MODIFY);
            }
            if IsWindowVisible(window) != 0 {
                InvalidateRect(window, null(), 0);
            }
        }
    }

    unsafe fn tray(&self, window: HWND, action: u32) -> bool {
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        let tooltip = self
            .bar
            .strip_tooltip(&self.config.hosts, &self.states, self.config.memory_percent)
            .unwrap_or_else(|| format!("{TITLE} · 正在连接"));
        for (to, from) in icon.szTip.iter_mut().zip(tooltip.encode_utf16().take(127)) {
            *to = from;
        }
        Shell_NotifyIconW(action, &icon) != 0
    }
}

unsafe fn control_text(window: HWND) -> String {
    let mut buf = vec![0; GetWindowTextLengthW(window) as usize + 1];
    let length = GetWindowTextW(window, buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..length as usize])
}

unsafe fn layout(window: HWND, app: &mut App) {
    let dpi = GetDpiForWindow(window).max(96);
    let old_font = app.control_font;
    app.control_font = font(14, 400, "Microsoft YaHei UI", dpi);
    for &(control, BoxRect(x, y, width, height)) in &app.controls {
        MoveWindow(
            control,
            scale(x, dpi),
            scale(y, dpi),
            scale(width, dpi),
            scale(height, dpi),
            1,
        );
        SendMessageW(control, WM_SETFONT, app.control_font as usize, 1);
    }
    if !old_font.is_null() {
        DeleteObject(old_font);
    }
    let mut size = RECT {
        left: 0,
        top: 0,
        right: scale(WIDTH, dpi),
        bottom: scale(HEIGHT, dpi),
    };
    AdjustWindowRectExForDpi(
        &mut size,
        GetWindowLongW(window, GWL_STYLE) as u32,
        0,
        0,
        dpi,
    );
    SetWindowPos(
        window,
        null_mut(),
        0,
        0,
        size.right - size.left,
        size.bottom - size.top,
        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

unsafe fn open(window: HWND) {
    ShowWindow(window, SW_RESTORE);
    SetForegroundWindow(window);
    InvalidateRect(window, null(), 0);
}

unsafe fn tray_menu(window: HWND) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    // Collect entries before TrackPopupMenu so no App borrow lives across the modal loop.
    let (entries, server_items, metric_mem) = with_app(|app| {
        let mut items = vec![
            (OPEN, "设置".to_owned(), MF_STRING),
            (REFRESH, "立即刷新".to_owned(), MF_STRING),
        ];
        if app.has_error() {
            items.push((DETAILS, "连接详情".to_owned(), MF_STRING));
        }
        items.push((TOGGLE_METRIC, String::new(), MF_STRING));
        items.push((EXIT, "退出".to_owned(), MF_STRING));
        let servers = app.bar.strip_choices(&app.config.hosts);
        (items, servers, app.config.memory_percent)
    })
    .unwrap_or_default();
    for (id, title, flags) in entries {
        if id == REFRESH && !server_items.is_empty() {
            let submenu = CreatePopupMenu();
            if !submenu.is_null() {
                for (index, (label, checked)) in server_items.iter().enumerate() {
                    let flag = if *checked {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING | MF_UNCHECKED
                    };
                    AppendMenuW(
                        submenu,
                        flag,
                        STRIP_SERVER_BASE + index,
                        wide(label).as_ptr(),
                    );
                }
                AppendMenuW(
                    menu,
                    MF_POPUP,
                    submenu as usize,
                    wide("任务栏显示服务器").as_ptr(),
                );
            }
        }
        if id == TOGGLE_METRIC {
            let flag = if metric_mem {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING | MF_UNCHECKED
            };
            AppendMenuW(menu, flag, id, wide("任务栏显示显存占用率").as_ptr());
            continue;
        }
        if id == 0 {
            AppendMenuW(menu, flags, 0, null());
        } else {
            AppendMenuW(menu, flags, id, wide(&title).as_ptr());
        }
    }
    let mut point = POINT::default();
    GetCursorPos(&mut point);
    SetForegroundWindow(window);
    let action = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
        point.x,
        point.y,
        0,
        window,
        null(),
    );
    DestroyMenu(menu);
    PostMessageW(window, WM_NULL, 0, 0);
    if action > 0 {
        PostMessageW(window, WM_COMMAND, action as usize, 0);
    }
}

unsafe extern "system" fn wndproc(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_OPEN => open(window),
        WM_TIMER => {
            with_app(|app| app.bar.tick(w));
        }
        WM_SAMPLE => {
            with_app(|app| app.drain(window));
        }
        DM_GETDEFID => {
            if with_app(|app| GetFocus() == app.host).unwrap_or(false) {
                return ((DC_HASDEFID << 16) | ADD_HOST as u32) as LRESULT;
            }
            return DefWindowProcW(window, msg, w, l);
        }
        WM_COMMAND => {
            let id = w & 0xffff;
            let notify = (w >> 16) as u32;
            if notify == 0 {
                with_app(|app| app.command(window, id));
            } else if id == HOST_LIST && notify == LBN_SELCHANGE as u32 {
                with_app(|app| app.update_remove_button());
            }
        }
        WM_CTLCOLORBTN | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            SetBkColor(w as HDC, WHITE);
            return GetStockObject(WHITE_BRUSH) as isize;
        }
        WM_CLOSE => {
            with_app(|app| app.reset_controls());
            if with_app(|app| app.tray_available).unwrap_or(false) {
                ShowWindow(window, SW_HIDE);
            } else {
                DestroyWindow(window);
            }
        }
        WM_DESTROY => {
            // WM_DESTROY also runs synchronously from a tray menu command.
            let mut data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: window,
                uID: 1,
                ..Default::default()
            };
            Shell_NotifyIconW(NIM_DELETE, &mut data);
            PostQuitMessage(0);
        }
        WM_TRAY => match l as u32 {
            WM_LBUTTONUP => open(window),
            WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(window),
            _ => {}
        },
        WM_SETTINGCHANGE => {
            with_app(|app| {
                app.bar.position();
                app.bar.refresh();
            });
            if IsWindowVisible(window) != 0 {
                InvalidateRect(window, null(), 0);
            }
        }
        WM_DPICHANGED => {
            let suggested = *(l as *const RECT);
            SetWindowPos(
                window,
                null_mut(),
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            with_app(|app| layout(window, app));
            InvalidateRect(window, null(), 0);
        }
        WM_PRINTCLIENT => {
            with_app(|app| draw(window, w as HDC, app));
        }
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            with_app(|app| draw(window, dc, app));
            EndPaint(window, &paint);
        }
        _ => {
            if with_app(|app| {
                if msg != app.taskbar_created {
                    return false;
                }
                app.tray_available = app.tray(window, NIM_ADD);
                // Explorer rebuilt Shell_TrayWnd: re-attach the strip's owner to it.
                app.bar.position();
                true
            })
            .unwrap_or(false)
            {
                return 0;
            }
            return DefWindowProcW(window, msg, w, l);
        }
    }
    0
}

fn scale(number: i32, dpi: u32) -> i32 {
    (number * dpi as i32 + 48) / 96
}

unsafe fn font(size: i32, weight: i32, name: &str, dpi: u32) -> HFONT {
    CreateFontW(
        -scale(size, dpi),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        wide(name).as_ptr(),
    )
}

struct Canvas {
    dc: HDC,
    dpi: u32,
    body: HFONT,
    bold: HFONT,
    title: HFONT,
    number: HFONT,
}

impl Canvas {
    unsafe fn text(&self, value: &str, rect: BoxRect, color: u32, font: HFONT, flags: u32) {
        let BoxRect(x, y, width, height) = rect;
        let mut rc = RECT {
            left: scale(x, self.dpi),
            top: scale(y, self.dpi),
            right: scale(x + width, self.dpi),
            bottom: scale(y + height, self.dpi),
        };
        let old = SelectObject(self.dc, font);
        SetTextColor(self.dc, color);
        let mut text = wide(value);
        DrawTextW(self.dc, text.as_mut_ptr(), -1, &mut rc, flags | DT_NOPREFIX);
        SelectObject(self.dc, old);
    }

    unsafe fn shape(&self, rect: BoxRect, radius: i32, fill: u32, outline: u32) {
        let BoxRect(x, y, width, height) = rect;
        let brush = CreateSolidBrush(fill);
        let pen = CreatePen(PS_SOLID, 1, outline);
        let old_brush = SelectObject(self.dc, brush);
        let old_pen = SelectObject(self.dc, pen);
        let s = |n| scale(n, self.dpi);
        RoundRect(
            self.dc,
            s(x),
            s(y),
            s(x + width),
            s(y + height),
            s(radius),
            s(radius),
        );
        SelectObject(self.dc, old_pen);
        SelectObject(self.dc, old_brush);
        DeleteObject(pen);
        DeleteObject(brush);
    }
}

fn percent(value: Option<u32>) -> String {
    value.map(|n| format!("{n}%")).unwrap_or_else(|| "—".into())
}

unsafe fn draw(window: HWND, target: HDC, app: &App) {
    let mut rc = RECT::default();
    GetClientRect(window, &mut rc);
    if rc.right <= 0 || rc.bottom <= 0 {
        return;
    }
    let buffer = CreateCompatibleDC(target);
    let bitmap = CreateCompatibleBitmap(target, rc.right, rc.bottom);
    let old = SelectObject(buffer, bitmap);
    let background = CreateSolidBrush(BACK);
    FillRect(buffer, &rc, background);
    DeleteObject(background);
    SetBkMode(buffer, TRANSPARENT as i32);
    let dpi = GetDpiForWindow(window).max(96);
    let view = Canvas {
        dc: buffer,
        dpi,
        body: font(13, 400, "Microsoft YaHei UI", dpi),
        bold: font(15, 600, "Microsoft YaHei UI", dpi),
        title: font(12, 400, "Microsoft YaHei UI", dpi),
        number: null_mut(),
    };
    let row = DT_SINGLELINE | DT_VCENTER;
    view.shape(BoxRect(20, 14, 400, 254), 18, WHITE, LINE);
    view.text("SSH 服务器", BoxRect(36, 24, 200, 25), INK, view.bold, row);
    let count = SendMessageW(app.host_list, LB_GETCOUNT, 0, 0).max(0);
    view.text(
        &format!("已添加 {count}/{} 台", monitor::MAX_HOSTS),
        BoxRect(236, 25, 168, 23),
        MUTED,
        view.title,
        row | DT_RIGHT,
    );
    view.text(
        "输入服务器名称后点击“添加”；在列表中选中一项可点击“移除选中”。",
        BoxRect(36, 222, 372, 21),
        MUTED,
        view.title,
        row | DT_END_ELLIPSIS,
    );
    view.text(
        "添加后统一展示",
        BoxRect(312, 140, 92, 22),
        MUTED,
        view.title,
        row,
    );
    view.text(
        &format!("最多 {} 台", monitor::MAX_HOSTS),
        BoxRect(312, 162, 92, 21),
        MUTED,
        view.title,
        row,
    );
    view.shape(BoxRect(20, 280, 400, 162), 18, WHITE, LINE);
    view.text("刷新与显示", BoxRect(36, 290, 200, 26), INK, view.bold, row);
    view.text("刷新间隔", BoxRect(36, 322, 70, 30), INK, view.body, row);
    view.text(
        "秒（2–300）",
        BoxRect(182, 322, 90, 30),
        MUTED,
        view.body,
        row,
    );
    view.text(
        "所有服务器共用",
        BoxRect(280, 322, 124, 30),
        MUTED,
        view.title,
        row | DT_RIGHT,
    );
    view.text("任务栏读数", BoxRect(36, 358, 70, 26), INK, view.body, row);
    view.text("悬浮卡列表", BoxRect(36, 390, 70, 26), INK, view.body, row);
    let offline = app
        .config
        .hosts
        .iter()
        .filter(|host| app.states.get(*host).is_some_and(|s| s.error.is_some()))
        .count();
    let (status, color) = if offline == app.config.hosts.len() {
        ("离线", AMBER)
    } else if offline > 0 {
        ("部分离线", AMBER)
    } else if app
        .config
        .hosts
        .iter()
        .any(|host| app.states.get(host).map_or(true, |s| s.connecting))
    {
        ("连接中", BLUE)
    } else {
        ("已连接", TEAL)
    };
    view.shape(BoxRect(22, 472, 8, 8), 8, color, color);
    view.text(status, BoxRect(38, 459, 86, 34), MUTED, view.body, row);
    BitBlt(target, 0, 0, rc.right, rc.bottom, buffer, 0, 0, SRCCOPY);
    for handle in [view.body, view.bold, view.title] {
        DeleteObject(handle);
    }
    SelectObject(buffer, old);
    DeleteObject(bitmap);
    DeleteDC(buffer);
}

unsafe fn gpu_icon(instance: HINSTANCE) -> HICON {
    let mut color = [0u8; 32 * 32 * 4];
    let mut mask = [0u8; 32 * 4];
    for y in 0..32 {
        for x in 0..32 {
            let edge = !(2..30).contains(&x)
                || !(2..30).contains(&y)
                || ((x < 5 || x >= 27) && (y < 5 || y >= 27));
            if edge {
                mask[y * 4 + x / 8] |= 0x80 >> (x % 8);
            }
            let bar = (8..12).contains(&x) && (8..17).contains(&y)
                || (14..18).contains(&x) && (8..22).contains(&y)
                || (20..24).contains(&x) && (8..25).contains(&y);
            let pixel = if edge {
                [0, 0, 0, 0]
            } else if bar {
                [255, 245, 225, 255]
            } else {
                [213, 93, 36, 255]
            };
            color[(y * 32 + x) * 4..(y * 32 + x + 1) * 4].copy_from_slice(&pixel);
        }
    }
    CreateIcon(instance, 32, 32, 1, 32, mask.as_ptr(), color.as_ptr())
}
