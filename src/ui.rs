mod taskbar;
use std::{
    cell::RefCell,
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
const EXIT: usize = 105;
const DETAILS: usize = 106;
const OPEN: usize = 107;

const WIDTH: i32 = 440;
const HEIGHT: i32 = 346;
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

struct App {
    bar: taskbar::Bar,
    config: Config,
    revision: u64,
    out: Sender<Request>,
    inbox: Receiver<Event>,
    gpus: Vec<Gpu>,

    updated: String,
    error: Option<String>,
    connecting: bool,
    control_font: HFONT,
    controls: Vec<(HWND, BoxRect)>,
    host: HWND,
    seconds: HWND,
    expanded: HWND,
    collapsed: HWND,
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
        let _ = out.send(Request::Apply(0, config.clone()));
        let mut app = App {
            bar: taskbar::Bar::new(window),
            config,
            revision: 0,
            out,
            inbox,
            gpus: Vec::new(),

            updated: String::new(),
            error: None,
            connecting: true,
            control_font: null_mut(),
            controls: Vec::new(),
            host: null_mut(),
            seconds: null_mut(),
            expanded: null_mut(),
            collapsed: null_mut(),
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
    unsafe fn create_controls(&mut self, window: HWND) {
        self.host = self.control(
            window,
            "EDIT",
            &self.config.host.clone(),
            ES_AUTOHSCROLL as u32,
            201,
            BoxRect(36, 65, 252, 32),
        );
        self.seconds = self.control(
            window,
            "EDIT",
            &self.config.seconds.to_string(),
            ES_NUMBER as u32,
            202,
            BoxRect(302, 65, 102, 32),
        );
        SendMessageW(self.host, 0x00C5, 120, 0); // EM_LIMITTEXT
        SendMessageW(self.seconds, 0x00C5, 3, 0);
        self.collapsed = self.control(
            window,
            "BUTTON",
            "折叠显示",
            WS_GROUP | BS_AUTORADIOBUTTON as u32,
            COLLAPSE,
            BoxRect(36, 183, 148, 26),
        );
        self.expanded = self.control(
            window,
            "BUTTON",
            "全部显示",
            BS_AUTORADIOBUTTON as u32,
            EXPAND,
            BoxRect(232, 183, 148, 26),
        );
        self.control(
            window,
            "BUTTON",
            "取消",
            WS_GROUP,
            CANCEL,
            BoxRect(228, 290, 84, 34),
        );
        self.control(
            window,
            "BUTTON",
            "保存设置",
            BS_DEFPUSHBUTTON as u32,
            APPLY,
            BoxRect(322, 290, 98, 34),
        );
        self.details = self.control(
            window,
            "BUTTON",
            "连接详情",
            0,
            DETAILS,
            BoxRect(110, 291, 90, 32),
        );
        self.reset_controls();
        self.update_buttons();
    }

    unsafe fn reset_controls(&self) {
        SetWindowTextW(self.host, wide(&self.config.host).as_ptr());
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
        let edit_border = if class == "EDIT" { WS_EX_CLIENTEDGE } else { 0 };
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
            if self.error.is_some() {
                SW_SHOW
            } else {
                SW_HIDE
            },
        );
    }

    unsafe fn command(&mut self, window: HWND, command: usize) {
        match command {
            REFRESH => {
                self.connecting = true;
                let _ = self.out.send(Request::Refresh);
            }
            APPLY => {
                let result = Config::parse(&control_text(self.host), &control_text(self.seconds));
                match result {
                    Ok(mut config) => {
                        config.show_all = SendMessageW(self.expanded, BM_GETCHECK, 0, 0) == 1;
                        if let Err(err) = config.save() {
                            message(window, &format!("设置保存失败。\n{err}"), MB_ICONWARNING);
                            return;
                        }
                        if self.config.host != config.host {
                            self.gpus.clear();

                            self.updated.clear();
                        }
                        self.error = None;
                        self.connecting = true;
                        self.revision += 1;
                        self.config = config;
                        self.bar.update_layout(&self.gpus, self.config.show_all);
                        self.reset_controls();
                        if self.tray_available {
                            ShowWindow(window, SW_HIDE);
                        }
                        let _ = self
                            .out
                            .send(Request::Apply(self.revision, self.config.clone()));
                    }
                    Err(error) => message(window, error, MB_ICONWARNING),
                }
            }
            CANCEL | 2 => {
                PostMessageW(window, WM_CLOSE, 0, 0);
            }
            DETAILS => {
                if let Some(error) = &self.error {
                    message(window, error, MB_ICONWARNING);
                }
            }
            OPEN => open(window),
            EXIT => {
                DestroyWindow(window);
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
                Event::Connecting(revision) if revision == self.revision => self.connecting = true,
                Event::Sample(revision, sample) if revision == self.revision => {
                    self.connecting = false;
                    match sample {
                        Ok(gpus) => {
                            self.bar.update_layout(&gpus, self.config.show_all);
                            self.gpus = gpus;
                            self.error = None;
                            let mut time = SYSTEMTIME::default();
                            GetLocalTime(&mut time);
                            self.updated = format!(
                                "{:02}:{:02}:{:02}",
                                time.wHour, time.wMinute, time.wSecond
                            );
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
                _ => continue,
            }
            changed = true;
        }
        if changed {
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
        let tooltip = if self.error.is_some() {
            format!("{TITLE} · 连接异常")
        } else if self.gpus.is_empty() {
            format!("{TITLE} · 正在连接")
        } else {
            self.gpus
                .iter()
                .take(4)
                .map(|gpu| format!("GPU {} {}", gpu.index, percent(gpu.utilization)))
                .collect::<Vec<_>>()
                .join("  ·  ")
        };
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
    for (id, title) in [
        (OPEN, "设置"),
        (REFRESH, "立即刷新"),
        (DETAILS, "连接详情"),
        (EXIT, "退出"),
    ] {
        if id == DETAILS && !with_app(|app| app.error.is_some()).unwrap_or(false) {
            continue;
        }
        AppendMenuW(menu, MF_STRING, id, wide(title).as_ptr());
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
        WM_COMMAND => {
            if w >> 16 == 0 {
                with_app(|app| app.command(window, w & 0xffff));
            }
        }
        WM_CTLCOLORBTN | WM_CTLCOLORSTATIC => {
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
    view.shape(BoxRect(20, 16, 400, 108), 18, WHITE, LINE);
    view.text("SSH 主机", BoxRect(36, 31, 235, 25), INK, view.bold, row);
    view.text("刷新间隔", BoxRect(302, 31, 102, 25), INK, view.bold, row);
    view.text(
        "2–300 秒",
        BoxRect(302, 98, 102, 21),
        MUTED,
        view.title,
        row,
    );
    view.text(
        "主机别名或 user@host",
        BoxRect(36, 98, 235, 21),
        MUTED,
        view.title,
        row,
    );
    view.shape(BoxRect(20, 138, 400, 130), 18, WHITE, LINE);
    view.text(
        "悬浮卡进程列表",
        BoxRect(36, 149, 350, 26),
        INK,
        view.bold,
        row,
    );
    view.text(
        "每张卡显示前 3 项",
        BoxRect(36, 211, 177, 22),
        MUTED,
        view.body,
        row,
    );
    view.text(
        "按进程数量自动展开",
        BoxRect(232, 211, 177, 22),
        MUTED,
        view.body,
        row,
    );
    view.text(
        "显存占用从高到低排列，滚轮可查看其余进程。",
        BoxRect(36, 235, 370, 22),
        MUTED,
        view.title,
        row,
    );
    let (status, color) = if app.error.is_some() {
        ("离线", AMBER)
    } else if app.connecting {
        ("连接中", BLUE)
    } else {
        ("已连接", TEAL)
    };
    view.shape(BoxRect(22, 303, 8, 8), 8, color, color);
    view.text(status, BoxRect(39, 290, 70, 34), MUTED, view.body, row);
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
