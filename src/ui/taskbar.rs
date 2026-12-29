use super::*;
use std::{fs, path::PathBuf};
use windows_sys::Win32::{
    System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
    UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
};

const ROWS: usize = 3;
const EXPANDED_ROWS: usize = 10;
const STRIP: i32 = 148;
const STRIP_SERVER: i32 = 176;
const CARD: i32 = 390;
const HEADER: i32 = 58;
const SERVER_HEADER: i32 = 50;
const SERVER_GAP: i32 = 6;
const MESSAGE_HEIGHT: i32 = 104;
const ROW_HEIGHT: i32 = 22;
const GREEN: u32 = rgb(25, 164, 112);
const ORANGE: u32 = rgb(231, 143, 36);
const RED: u32 = rgb(225, 78, 80);

fn section_height(rows: usize) -> i32 {
    112 + ROW_HEIGHT * rows as i32
}

fn process_rows(count: usize, show_all: bool) -> usize {
    count.clamp(1, if show_all { EXPANDED_ROWS } else { ROWS })
}

fn strip_width(screen_w: i32) -> i32 {
    STRIP_SERVER.min(screen_w.max(120))
}

fn resolve_strip_server(hosts: &[String], preferred: Option<&str>) -> Option<usize> {
    if hosts.is_empty() {
        return None;
    }
    Some(
        preferred
            .and_then(|name| hosts.iter().position(|host| host == name))
            .unwrap_or(0),
    )
}

fn step_strip_index(current: usize, len: usize, steps: i32) -> usize {
    if len == 0 {
        0
    } else {
        (current as i64 + steps as i64).rem_euclid(len as i64) as usize
    }
}

fn strip_server_file() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("GpuTray/strip-server")
}

fn load_strip_server() -> Option<String> {
    let text = fs::read_to_string(strip_server_file()).ok()?;
    let host = text.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_owned())
    }
}

fn save_strip_server(value: &Option<String>) {
    let Some(host) = value else {
        return;
    };
    let file = strip_server_file();
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(file, format!("{host}\n"));
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GpuSlot {
    index: usize,
    y: i32,
    height: i32,
    rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServerLayout {
    header_y: i32,
    slots: Vec<GpuSlot>,
    message: Option<(i32, i32)>,
}

fn card_geometry(blocks: &[Vec<usize>]) -> (Vec<ServerLayout>, i32) {
    let mut y = HEADER;
    let mut layouts = Vec::new();
    for rows in blocks {
        let header_y = y;
        y += SERVER_HEADER;
        let mut slots = Vec::new();
        let mut message = None;
        if rows.is_empty() {
            message = Some((y, MESSAGE_HEIGHT));
            y += MESSAGE_HEIGHT;
        } else {
            for (index, &row_count) in rows.iter().enumerate() {
                let height = section_height(row_count);
                slots.push(GpuSlot {
                    index,
                    y,
                    height,
                    rows: row_count,
                });
                y += height;
            }
        }
        y += SERVER_GAP;
        layouts.push(ServerLayout {
            header_y,
            slots,
            message,
        });
    }
    let bottom = if layouts.is_empty() {
        HEADER + 120
    } else {
        y - SERVER_GAP + 8
    };
    (layouts, bottom)
}

fn short_host_label(host: &str) -> &str {
    match host.rsplit_once('@').map(|(_, name)| name) {
        Some(name) if !name.is_empty() => name,
        _ => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats_process_age() {
        assert_eq!(elapsed_text(None), "—");
        assert_eq!(elapsed_text(Some(0)), "00:00:00");
        assert_eq!(elapsed_text(Some(86399)), "23:59:59");
        assert_eq!(elapsed_text(Some(90061)), "1d 01:01:01");
    }

    #[test]
    fn caps_process_rows_per_card() {
        assert_eq!(process_rows(0, false), 1);
        assert_eq!(process_rows(7, false), 3);
        assert_eq!(process_rows(7, true), 7);
        assert_eq!(process_rows(60, true), 10);
    }

    #[test]
    fn stacks_all_servers_in_one_card() {
        let (layout, height) = card_geometry(&[vec![3, 3], vec![], vec![2]]);
        assert_eq!(layout.len(), 3);
        assert_eq!(layout[0].header_y, HEADER);
        assert!(layout[0].slots[1].y > layout[0].slots[0].y);
        assert!(layout[1].header_y > layout[0].slots[1].y);
        assert!(layout[1].message.is_some());
        assert!(layout[2].slots.len() == 1);
        assert!(layout[2].header_y + SERVER_HEADER > layout[1].message.unwrap().0);
        assert_eq!(height, layout[2].slots[0].y + layout[2].slots[0].height + 8);
    }

    #[test]
    fn strip_stays_single_server_width() {
        assert_eq!(strip_width(1920), STRIP_SERVER);
        assert_eq!(strip_width(1600), STRIP_SERVER);
        assert_eq!(strip_width(180), STRIP_SERVER);
    }

    #[test]
    fn cycles_and_resolves_single_strip_server() {
        let hosts = vec!["srv-a".to_owned(), "srv-b".to_owned()];
        assert_eq!(resolve_strip_server(&hosts, None), Some(0));
        assert_eq!(resolve_strip_server(&hosts, Some("srv-b")), Some(1));
        // Offline or removed hosts are not special for switching: all configured hosts participate.
        assert_eq!(resolve_strip_server(&hosts, Some("removed")), Some(0));
        assert_eq!(resolve_strip_server(&[], Some("srv-b")), None);

        assert_eq!(step_strip_index(1, 2, 1), 0);
        assert_eq!(step_strip_index(0, 2, -1), 1);
        assert_eq!(step_strip_index(1, 2, 5), 0);
        assert_eq!(step_strip_index(0, 0, 1), 0);
    }

    #[test]
    fn shortens_user_prefixed_host() {
        assert_eq!(short_host_label("alice@gpu-lab"), "gpu-lab");
        assert_eq!(short_host_label("gpu-lab"), "gpu-lab");
    }
}

fn load_color(util: Option<u32>) -> u32 {
    match util {
        Some(80..) => RED,
        Some(50..) => ORANGE,
        Some(_) => GREEN,
        None => GREY,
    }
}

const VIOLET: u32 = rgb(107, 77, 237);
const AQUA: u32 = rgb(0, 135, 132);
const PAPER: u32 = rgb(251, 251, 254);
const GREY: u32 = rgb(96, 104, 125);
const FOLLOW: usize = 1;
const HOVER: usize = 2;

pub(super) struct Bar {
    owner: HWND,
    strip: HWND,
    card: HWND,
    offset: i32,
    offsets: HashMap<String, [usize; 2]>,
    rows: HashMap<String, [usize; 2]>,
    layout: Vec<ServerLayout>,
    card_scroll: i32,
    content_height: i32,
    height: i32,
    strip_server: Option<String>,
    strip_wheel: i32,
    drag: Option<(i32, i32)>,
    tracking: bool,
    dark: bool,
}

fn placement_file() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("GpuTray/position")
}

unsafe fn bounds(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    GetWindowRect(hwnd, &mut rect);
    rect
}

// Read the system theme instead of sampling screen pixels: Start menu / Show desktop
// animations briefly change taskbar pixel colors and would flip the pill back and forth.
fn taskbar_dark_theme() -> bool {
    unsafe {
        let mut value: u32 = 0;
        let mut size = size_of::<u32>() as u32;
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let name = wide("SystemUsesLightTheme");
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        );
        status != 0 || value == 0
    }
}

unsafe fn popup(name: &str, layered: bool) -> HWND {
    let class = wide(name);
    let instance = GetModuleHandleW(null());
    let descriptor = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: instance,
        hCursor: LoadCursorW(null_mut(), IDC_HAND),
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    RegisterClassW(&descriptor);
    let flags = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    CreateWindowExW(
        if layered {
            flags | WS_EX_LAYERED
        } else {
            flags
        },
        class.as_ptr(),
        null(),
        WS_POPUP,
        0,
        0,
        0,
        0,
        null_mut(),
        null_mut(),
        instance,
        null(),
    )
}

impl Bar {
    pub(super) unsafe fn new(owner: HWND) -> Self {
        let strip = popup("RemoteGpuStrip", true);
        let card = popup("RemoteGpuHover", false);
        let corners = 2u32;
        DwmSetWindowAttribute(card, 33, (&corners as *const u32).cast(), 4);
        SetTimer(owner, FOLLOW, 1300, None);
        Self {
            owner,
            strip,
            card,
            offset: fs::read_to_string(placement_file())
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(478),
            offsets: HashMap::new(),
            rows: HashMap::new(),
            layout: Vec::new(),
            card_scroll: 0,
            content_height: HEADER + 120,
            height: HEADER + 120,
            strip_server: load_strip_server(),
            strip_wheel: 0,
            drag: None,
            tracking: false,
            dark: false,
        }
    }

    pub(super) fn reset_browse(&mut self) {
        self.offsets.clear();
        self.card_scroll = 0;
    }

    pub(super) unsafe fn refresh(&self) {
        for hwnd in [self.strip, self.card] {
            if !hwnd.is_null() && IsWindowVisible(hwnd) != 0 {
                InvalidateRect(hwnd, null(), 0);
            }
        }
    }

    fn key(&self) -> u32 {
        if self.dark {
            rgb(33, 35, 39)
        } else {
            rgb(216, 228, 233)
        }
    }

    pub(super) unsafe fn position(&mut self) {
        let shell = FindWindowW(wide("Shell_TrayWnd").as_ptr(), null());
        if shell.is_null() {
            ShowWindow(self.strip, SW_HIDE);
            self.dismiss();
            return;
        }
        // Owning the popup by the taskbar keeps it anchored above Shell_TrayWnd without
        // fighting Start menu or Show desktop z-order animations.
        if GetWindowLongPtrW(self.strip, GWLP_HWNDPARENT) != shell as isize {
            SetWindowLongPtrW(self.strip, GWLP_HWNDPARENT, shell as isize);
            // One-time placement right above the taskbar after binding ownership.
            SetWindowPos(
                self.strip,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let rect = bounds(shell);
        let dpi = GetDpiForWindow(shell).max(96);
        let height = rect.bottom - rect.top;
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(shell, MONITOR_DEFAULTTOPRIMARY),
            &mut monitor,
        );
        let screen = monitor.rcMonitor;
        let screen_w = (screen.right - screen.left) * 96 / dpi as i32;
        let width_logical = strip_width(screen_w);
        let width = scale(width_logical, dpi);
        let front = GetForegroundWindow();
        let active = bounds(front);
        let fullscreen = front != shell
            && front != GetShellWindow()
            && active.left <= screen.left
            && active.right >= screen.right
            && active.top <= screen.top
            && active.bottom >= screen.bottom
            && GetWindowLongW(front, GWL_STYLE) as u32 & WS_CAPTION == 0;
        if IsWindowVisible(shell) == 0
            || fullscreen
            || height < scale(16, dpi)
            || height > scale(105, dpi)
            || rect.bottom <= screen.top + 3
            || rect.top >= screen.bottom - 3
            || rect.right - rect.left < width
        {
            if IsWindowVisible(self.strip) != 0 {
                ShowWindow(self.strip, SW_HIDE);
            }
            self.dismiss();
            return;
        }
        let x = (rect.right - scale(self.offset.clamp(STRIP, 20000), dpi))
            .clamp(rect.left, rect.right - width);
        let dark = taskbar_dark_theme();
        let old = bounds(self.strip);
        let unplaced = old.right == old.left;
        if dark != self.dark || unplaced {
            self.dark = dark;
            SetLayeredWindowAttributes(self.strip, self.key(), 235, LWA_COLORKEY | LWA_ALPHA);
            InvalidateRect(self.strip, null(), 0);
        }
        // Never re-assert HWND_TOPMOST here: bumping an already-topmost window on every
        // timer tick makes it fight Start menu / shell animations and visibly flicker.
        if old.left != x
            || old.top != rect.top
            || old.right != x + width
            || old.bottom != rect.bottom
        {
            SetWindowPos(
                self.strip,
                null_mut(),
                x,
                rect.top,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            self.dismiss();
        } else if IsWindowVisible(self.strip) == 0 {
            ShowWindow(self.strip, SW_SHOWNOACTIVATE);
            self.refresh();
        }
    }

    unsafe fn dismiss(&mut self) {
        self.offsets.clear();
        self.card_scroll = 0;
        if self.tracking {
            KillTimer(self.owner, HOVER);
            self.tracking = false;
        }
        if IsWindowVisible(self.card) != 0 {
            ShowWindow(self.card, SW_HIDE);
        }
    }

    pub(super) unsafe fn tick(&mut self, id: usize) {
        if id == FOLLOW {
            self.position();
            return;
        }
        if !self.tracking || self.drag.is_some() {
            return;
        }
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor);
        let strip = bounds(self.strip);
        let dpi = GetDpiForWindow(self.strip).max(96);
        let gap = scale(5, dpi);
        if PtInRect(&strip, cursor) == 0 {
            let mut area = bounds(self.card);
            InflateRect(&mut area, 0, gap + 1);
            if IsWindowVisible(self.card) == 0 || PtInRect(&area, cursor) == 0 {
                self.dismiss();
            }
            return;
        }
        if IsWindowVisible(self.card) != 0 {
            return;
        }
        self.show_card(strip, dpi, gap);
    }

    unsafe fn show_card(&self, strip: RECT, dpi: u32, gap: i32) {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(self.strip, MONITOR_DEFAULTTOPRIMARY),
            &mut info,
        );
        let work = info.rcWork;
        let w = scale(CARD, dpi).min(work.right - work.left);
        let h = scale(self.height, dpi).min(work.bottom - work.top);
        let x =
            ((strip.left + strip.right - w) / 2).clamp(work.left, (work.right - w).max(work.left));
        let y = if strip.top - work.top >= h + gap {
            strip.top - h - gap
        } else {
            strip.bottom + gap
        }
        .clamp(work.top, (work.bottom - h).max(work.top));
        SetWindowPos(
            self.card,
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        InvalidateRect(self.card, null(), 0);
    }

    pub(super) unsafe fn update_layout(
        &mut self,
        hosts: &[String],
        states: &HashMap<String, ServerState>,
        show_all: bool,
    ) {
        self.rows.retain(|host, _| hosts.contains(host));
        self.offsets.retain(|host, _| hosts.contains(host));
        let mut blocks = Vec::with_capacity(hosts.len());
        for host in hosts {
            let state = states.get(host);
            let gpus = state.map(|s| s.gpus.as_slice()).unwrap_or(&[]);
            if gpus.is_empty() {
                self.rows.remove(host);
                blocks.push(Vec::new());
                continue;
            }
            let mut rows = [1usize; 2];
            for (i, gpu) in gpus.iter().take(2).enumerate() {
                let count = gpu.processes.as_ref().map_or(0, Vec::len);
                rows[i] = process_rows(count, show_all);
            }
            self.rows.insert(host.clone(), rows);
            let offsets = self.offsets.entry(host.clone()).or_insert([0; 2]);
            for (i, offset) in offsets.iter_mut().enumerate() {
                let count = gpus
                    .get(i)
                    .and_then(|gpu| gpu.processes.as_ref())
                    .map_or(0, Vec::len);
                *offset = (*offset).min(count.saturating_sub(rows[i]));
            }
            blocks.push((0..gpus.len().min(2)).map(|i| rows[i]).collect());
        }
        let (layout, content_height) = card_geometry(&blocks);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(self.strip, MONITOR_DEFAULTTOPRIMARY),
            &mut info,
        );
        let dpi = GetDpiForWindow(self.strip).max(96) as i32;
        let available = (info.rcWork.bottom - info.rcWork.top) * 96 / dpi - 16;
        self.layout = layout;
        self.content_height = content_height;
        self.height = content_height
            .min(available.max(HEADER + 100))
            .max(HEADER + 100);
        let max_scroll = self.max_scroll();
        self.card_scroll = self.card_scroll.clamp(0, max_scroll);
        if IsWindowVisible(self.card) != 0 {
            let dpi = GetDpiForWindow(self.strip).max(96);
            self.show_card(bounds(self.strip), dpi, scale(5, dpi));
        }
    }

    pub(super) unsafe fn scroll_strip_server(
        &mut self,
        hosts: &[String],
        wheel_delta: i32,
    ) -> bool {
        if hosts.len() <= 1 || wheel_delta == 0 {
            return false;
        }
        const NOTCH: i32 = 120;
        self.strip_wheel = (self.strip_wheel + wheel_delta).clamp(-1200, 1200);
        let notches = self.strip_wheel / NOTCH;
        if notches == 0 {
            return false;
        }
        self.strip_wheel -= notches * NOTCH;
        let Some(current) = resolve_strip_server(hosts, self.strip_server.as_deref()) else {
            return false;
        };
        let next = step_strip_index(current, hosts.len(), -notches);
        self.strip_server = Some(hosts[next].clone());
        save_strip_server(&self.strip_server);
        self.refresh();
        true
    }

    pub(super) unsafe fn select_strip_server(&mut self, hosts: &[String], index: usize) {
        let Some(host) = hosts.get(index) else {
            return;
        };
        self.strip_wheel = 0;
        self.strip_server = Some(host.clone());
        save_strip_server(&self.strip_server);
        self.refresh();
    }

    pub(super) fn strip_choices(&self, hosts: &[String]) -> Vec<(String, bool)> {
        let current = resolve_strip_server(hosts, self.strip_server.as_deref());
        hosts
            .iter()
            .enumerate()
            .map(|(index, host)| (host.clone(), current == Some(index)))
            .collect()
    }

    pub(super) fn strip_tooltip(
        &self,
        hosts: &[String],
        states: &HashMap<String, ServerState>,
        memory_percent: bool,
    ) -> Option<String> {
        let index = resolve_strip_server(hosts, self.strip_server.as_deref())?;
        let host = &hosts[index];
        let state = states.get(host);
        let gpus = state.map(|s| s.gpus.as_slice()).unwrap_or(&[]);
        let offline = state.is_some_and(|s| s.error.is_some());
        let metric_name = if memory_percent {
            "显存占用"
        } else {
            "利用率"
        };
        let metric = |i: usize| {
            if offline {
                None
            } else {
                gpus.get(i).and_then(|gpu| {
                    if memory_percent {
                        gpu.memory_percent()
                    } else {
                        gpu.utilization
                    }
                })
            }
        };
        Some(format!(
            "{TITLE} · {} {metric_name}  G0 {} / G1 {} · 滚轮切换服务器",
            short_host_label(host),
            percent(metric(0)),
            percent(metric(1))
        ))
    }

    fn max_scroll(&self) -> i32 {
        (self.content_height - self.height).max(0)
    }

    fn scroll_card(&mut self, wheel_delta: i32) {
        if self.max_scroll() == 0 || wheel_delta == 0 {
            return;
        }
        self.card_scroll = (self.card_scroll - wheel_delta * 2 / 3).clamp(0, self.max_scroll());
        unsafe { InvalidateRect(self.card, null(), 0) };
    }

    fn gpu_at(&self, view_y: i32) -> Option<(usize, usize)> {
        if view_y < HEADER {
            return None;
        }
        let content_y = view_y + self.card_scroll;
        for (host_index, server) in self.layout.iter().enumerate() {
            for slot in &server.slots {
                if content_y >= slot.y && content_y < slot.y + slot.height - 4 {
                    return Some((host_index, slot.index));
                }
            }
        }
        None
    }

    unsafe fn browse(&mut self, host: &str, gpu_index: usize, gpus: &[Gpu], delta: i32) {
        let Some(rows) = self.rows.get(host).map(|r| r[gpu_index]) else {
            return;
        };
        let Some(items) = gpus.get(gpu_index).and_then(|gpu| gpu.processes.as_ref()) else {
            return;
        };
        let last = items.len().saturating_sub(rows);
        let offset = &mut self.offsets.entry(host.to_owned()).or_insert([0; 2])[gpu_index];
        *offset = if delta == 0 {
            if *offset >= last {
                0
            } else {
                (*offset + rows).min(last)
            }
        } else if delta > 0 {
            offset.saturating_sub(1)
        } else {
            (*offset + 1).min(last)
        };
        InvalidateRect(self.card, null(), 0);
    }

    unsafe fn mouse(&mut self, hwnd: HWND, msg: u32) {
        match msg {
            WM_MOUSEMOVE if hwnd == self.strip => {
                if let Some((start, offset)) = self.drag {
                    let mut point = POINT::default();
                    GetCursorPos(&mut point);
                    let delta = (start - point.x) * 96 / GetDpiForWindow(hwnd).max(96) as i32;
                    if delta.abs() > 2 || self.offset != offset {
                        self.offset = (offset + delta).max(STRIP);
                        self.position();
                    }
                } else if !self.tracking {
                    self.tracking = true;
                    SetTimer(self.owner, HOVER, 150, None);
                }
            }
            WM_LBUTTONDOWN if hwnd == self.strip => {
                self.dismiss();
                let mut point = POINT::default();
                GetCursorPos(&mut point);
                self.drag = Some((point.x, self.offset));
                SetCapture(hwnd);
            }
            WM_LBUTTONUP if hwnd == self.strip => {
                let drag = self.drag.take();
                ReleaseCapture();
                if let Some((_, before)) = drag {
                    if before != self.offset {
                        let file = placement_file();
                        if let Some(parent) = file.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        let _ = fs::write(file, self.offset.to_string());
                    } else {
                        PostMessageW(self.owner, WM_OPEN, 0, 0);
                    }
                }
            }
            WM_CAPTURECHANGED => self.drag = None,
            _ => {}
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEWHEEL if with_app(|app| app.bar.strip == hwnd).unwrap_or(false) => {
            let delta = (w >> 16) as i16 as i32;
            with_app(|app| {
                if app.bar.scroll_strip_server(&app.config.hosts, delta) {
                    if app.tray_available {
                        app.tray(app.bar.owner, NIM_MODIFY);
                    }
                }
            });
        }
        WM_MOUSEWHEEL | WM_LBUTTONUP if with_app(|app| app.bar.card == hwnd).unwrap_or(false) => {
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let mut y = (l >> 16) as i16 as i32;
            if msg == WM_MOUSEWHEEL {
                y -= bounds(hwnd).top;
            }
            let x = (l as u16 as i32) * 96 / dpi;
            let y = y * 96 / dpi;
            if msg == WM_LBUTTONUP && (10..=48).contains(&y) && x >= 298 {
                if x >= 338 {
                    if let Some(owner) = with_app(|app| app.bar.owner) {
                        tray_menu(owner);
                    }
                } else {
                    with_app(|app| {
                        PostMessageW(app.bar.owner, WM_COMMAND, REFRESH, 0);
                    });
                }
            } else if y >= HEADER {
                let wheel_delta = if msg == WM_MOUSEWHEEL {
                    (w >> 16) as i16 as i32
                } else {
                    0
                };
                with_app(|app| {
                    let target = app.bar.gpu_at(y);
                    if msg == WM_MOUSEWHEEL && app.bar.max_scroll() > 0 {
                        app.bar.scroll_card(wheel_delta);
                    } else if let Some((host_index, gpu_index)) = target {
                        if let Some(host) = app.config.hosts.get(host_index).cloned() {
                            if let Some(state) = app.states.get(&host) {
                                app.bar.browse(&host, gpu_index, &state.gpus, wheel_delta);
                            }
                        }
                    }
                });
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED => {
            with_app(|app| app.bar.mouse(hwnd, msg));
        }
        WM_RBUTTONUP => {
            if let Some(owner) = with_app(|app| {
                app.bar.dismiss();
                app.bar.owner
            }) {
                tray_menu(owner);
            }
        }
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as isize,
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            with_app(|app| paint(hwnd, dc, app));
            EndPaint(hwnd, &ps);
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

unsafe fn paint(hwnd: HWND, target: HDC, app: &App) {
    let strip = hwnd == app.bar.strip;
    let mut r = RECT::default();
    GetClientRect(hwnd, &mut r);
    if r.right <= 0 || r.bottom <= 0 {
        return;
    }
    let dpi = GetDpiForWindow(hwnd).max(96);
    let dc = CreateCompatibleDC(target);
    let bmp = CreateCompatibleBitmap(target, r.right, r.bottom);
    let old = SelectObject(dc, bmp);
    let bg = CreateSolidBrush(if strip { app.bar.key() } else { PAPER });
    FillRect(dc, &r, bg);
    DeleteObject(bg);
    SetBkMode(dc, TRANSPARENT as i32);
    let c = Canvas {
        dc,
        dpi,
        body: font(13, 400, "Microsoft YaHei UI", dpi),
        bold: font(15, 600, "Segoe UI", dpi),
        title: font(11, 400, "Microsoft YaHei UI", dpi),
        number: font(13, 400, "Consolas", dpi),
    };
    if strip {
        paint_strip(
            &c,
            app,
            r.right * 96 / dpi as i32,
            r.bottom * 96 / dpi as i32,
        );
    } else {
        detail(&c, app);
    }
    BitBlt(target, 0, 0, r.right, r.bottom, dc, 0, 0, SRCCOPY);
    for f in [c.body, c.bold, c.title, c.number] {
        DeleteObject(f);
    }
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
}

unsafe fn paint_strip(c: &Canvas, app: &App, w: i32, h: i32) {
    let row = DT_SINGLELINE | DT_VCENTER;
    // Keep the spaces between glyphs clickable on the layered window.
    let fill = if app.bar.dark {
        rgb(43, 46, 53)
    } else {
        rgb(228, 238, 243)
    };
    let ink = if app.bar.dark { WHITE } else { INK };
    let muted = if app.bar.dark {
        rgb(196, 204, 218)
    } else {
        GREY
    };
    let accent = |i: usize| match (i, app.bar.dark) {
        (0, false) => VIOLET,
        (0, true) => rgb(184, 166, 255),
        (_, true) => rgb(96, 226, 209),
        _ => AQUA,
    };

    let top = (h - 32) / 2;
    c.shape(BoxRect(0, top, w, 32), 14, fill, fill);

    let hosts = &app.config.hosts;
    let current = resolve_strip_server(hosts, app.bar.strip_server.as_deref());
    let host = current.and_then(|index| hosts.get(index));
    let state = host.and_then(|name| app.states.get(name));
    let offline = state.is_some_and(|s| s.error.is_some());
    let gpus = state.map(|s| s.gpus.as_slice()).unwrap_or(&[]);

    let memory_mode = app.config.memory_percent;
    let host_label = host
        .map(|name| short_host_label(name))
        .unwrap_or("未配置服务器");
    c.text(
        host_label,
        BoxRect(
            if host.is_some() { 20 } else { 10 },
            top + 2,
            if memory_mode { 74 } else { 112 },
            13,
        ),
        muted,
        c.title,
        row | DT_END_ELLIPSIS,
    );
    if memory_mode {
        let badge_bg = if app.bar.dark {
            rgb(58, 54, 88)
        } else {
            rgb(226, 221, 250)
        };
        let badge_ink = if app.bar.dark {
            rgb(184, 166, 255)
        } else {
            VIOLET
        };
        c.shape(BoxRect(97, top + 1, 32, 15), 7, badge_bg, badge_bg);
        c.text(
            "显存",
            BoxRect(97, top + 1, 32, 15),
            badge_ink,
            c.title,
            row | DT_CENTER,
        );
    }
    if let Some(index) = current {
        let dot = if offline { RED } else { GREEN };
        c.shape(BoxRect(10, top + 5, 6, 6), 6, dot, dot);
        if hosts.len() > 1 {
            c.text(
                &format!("{}/{}", index + 1, hosts.len()),
                BoxRect(134, top + 2, 32, 13),
                muted,
                c.title,
                row | DT_RIGHT,
            );
        }
    }

    // Show the selected server's G0 and G1 side by side with the chosen metric.
    let label_x = [10, 96];
    for i in 0..2 {
        let x = label_x[i];
        let gpu = gpus.get(i);
        let index = gpu.map_or(i as u32, |g| g.index);
        let util = if offline {
            None
        } else {
            gpu.and_then(|g| {
                if memory_mode {
                    g.memory_percent()
                } else {
                    g.utilization
                }
            })
        };
        c.text(
            &format!("G{index}"),
            BoxRect(x, top + 14, 27, 16),
            if offline { GREY } else { accent(i) },
            c.bold,
            row,
        );
        c.text(
            &percent(util),
            BoxRect(x + 27, top + 14, 41, 16),
            if offline { muted } else { ink },
            c.body,
            row | DT_RIGHT,
        );
    }
}

unsafe fn detail(c: &Canvas, app: &App) {
    let row = DT_SINGLELINE | DT_VCENTER;
    let zh_bold = font(14, 600, "Microsoft YaHei UI", c.dpi);
    c.text(
        &format!("全部服务器（{}）", app.config.hosts.len()),
        BoxRect(18, 7, 272, 25),
        INK,
        zh_bold,
        row,
    );
    c.text(
        &format!(
            "每 {} 秒刷新 · 滚轮浏览，点击显卡区翻页",
            app.config.seconds
        ),
        BoxRect(18, 32, 276, 19),
        GREY,
        c.title,
        row,
    );
    let icons = font(15, 400, "Segoe Fluent Icons", c.dpi);
    for (x, glyph) in [(300, "\u{E72C}"), (340, "\u{E712}")] {
        c.shape(BoxRect(x, 14, 32, 32), 14, WHITE, LINE);
        c.text(glyph, BoxRect(x, 14, 32, 32), INK, icons, row | DT_CENTER);
    }

    let saved = SaveDC(c.dc);
    let bottom_px = scale(app.bar.height, c.dpi);
    IntersectClipRect(
        c.dc,
        0,
        scale(HEADER - 4, c.dpi),
        scale(CARD, c.dpi),
        bottom_px,
    );
    let scroll = app.bar.card_scroll;
    let memory_mode = app.config.memory_percent;
    for (server_index, geo) in app.bar.layout.iter().enumerate() {
        let Some(host) = app.config.hosts.get(server_index) else {
            continue;
        };
        let state = app.states.get(host);
        let is_error = state.is_some_and(|s| s.error.is_some());
        let is_connecting = state.map_or(true, |s| s.connecting);
        let updated = state.map(|s| s.updated.as_str()).unwrap_or("");
        let error_message = state.and_then(|s| s.error.as_deref());
        let status = if is_error {
            RED
        } else if is_connecting {
            ORANGE
        } else {
            GREEN
        };
        let sy = geo.header_y - scroll;
        c.shape(BoxRect(18, sy + 8, 8, 8), 8, status, status);
        c.text(
            host,
            BoxRect(32, sy - 1, 344, 25),
            INK,
            c.bold,
            row | DT_END_ELLIPSIS,
        );
        let status_line = if is_error {
            if updated.is_empty() {
                "连接失败 · 正在重试".into()
            } else {
                format!("已离线 · 上次更新 {updated}")
            }
        } else if is_connecting && updated.is_empty() {
            "正在刷新…".into()
        } else if is_connecting {
            format!("正在刷新 · 上次更新 {updated}")
        } else {
            format!("更新于 {updated}   ·   每 {} 秒刷新", app.config.seconds)
        };
        c.text(
            &status_line,
            BoxRect(32, sy + 23, 344, 19),
            GREY,
            c.title,
            row,
        );

        if let Some((my, mh)) = geo.message {
            let my = my - scroll;
            c.shape(BoxRect(12, my, 366, mh - 8), 18, WHITE, rgb(229, 232, 239));
            let message = error_message.unwrap_or("正在读取显卡状态…");
            c.text(
                message,
                BoxRect(26, my + 10, 338, mh - 22),
                if is_error { RED } else { GREY },
                c.body,
                DT_WORDBREAK,
            );
        }
        let gpus = state.map(|s| s.gpus.as_slice()).unwrap_or(&[]);
        for slot in &geo.slots {
            let Some(gpu) = gpus.get(slot.index) else {
                continue;
            };
            let y = slot.y - scroll;
            let rows = slot.rows;
            let height = slot.height;
            c.shape(
                BoxRect(12, y, 366, height - 8),
                18,
                WHITE,
                rgb(229, 232, 239),
            );
            c.text(
                &format!("GPU {}", gpu.index),
                BoxRect(26, y + 9, 56, 22),
                GREY,
                c.number,
                row,
            );
            c.text(
                &gpu.name,
                BoxRect(
                    if memory_mode { 78 } else { 82 },
                    y + 9,
                    if memory_mode { 130 } else { 210 },
                    22,
                ),
                INK,
                c.bold,
                row | DT_END_ELLIPSIS,
            );
            let value = if memory_mode {
                gpu.memory_percent()
            } else {
                gpu.utilization
            };
            let accent = if is_error { GREY } else { load_color(value) };
            if memory_mode {
                let other = match gpu.utilization {
                    Some(u) => format!("利用率 {u}%"),
                    None => "利用率 —".into(),
                };
                c.text(
                    &other,
                    BoxRect(210, y + 12, 86, 19),
                    GREY,
                    c.title,
                    row | DT_RIGHT,
                );
            }
            c.text(
                &percent(value),
                BoxRect(298, y + 9, 66, 22),
                INK,
                c.bold,
                row | DT_RIGHT,
            );
            c.shape(BoxRect(26, y + 36, 338, 6), 6, LINE, LINE);
            let filled = (338 * value.unwrap_or(0) as i32 + 50) / 100;
            if filled > 0 {
                c.shape(BoxRect(26, y + 36, filled, 6), 6, accent, accent);
            }
            let memory = match (gpu.used_mib, gpu.total_mib) {
                (Some(used), Some(total)) => format!(
                    "{:.1} / {:.1} GiB",
                    used as f64 / 1024.,
                    total as f64 / 1024.
                ),
                _ => "—".into(),
            };
            let temp = gpu
                .temperature
                .map(|v| format!("{v} °C"))
                .unwrap_or("—".into());
            let power = gpu.watts.map(|v| format!("{v:.0} W")).unwrap_or("—".into());
            for (x, width, glyph, label) in [
                (26, 154, "\u{E964}", memory),
                (184, 88, "", temp),
                (278, 88, "\u{E945}", power),
            ] {
                if glyph.is_empty() {
                    c.shape(BoxRect(x + 5, y + 51, 6, 13), 6, GREY, GREY);
                    c.shape(BoxRect(x + 3, y + 58, 10, 10), 10, GREY, GREY);
                    c.shape(BoxRect(x + 6, y + 52, 4, 11), 4, WHITE, WHITE);
                    c.shape(BoxRect(x + 4, y + 59, 8, 8), 8, WHITE, WHITE);
                    c.shape(BoxRect(x + 7, y + 56, 2, 8), 2, GREY, GREY);
                    c.shape(BoxRect(x + 6, y + 61, 4, 4), 4, GREY, GREY);
                } else {
                    c.text(glyph, BoxRect(x, y + 48, 20, 22), GREY, icons, row);
                }
                c.text(
                    &label,
                    BoxRect(x + 22, y + 48, width - 22, 22),
                    GREY,
                    c.body,
                    row,
                );
            }
            c.shape(BoxRect(26, y + 74, 338, 1), 0, LINE, LINE);
            let offset = app
                .bar
                .offsets
                .get(host.as_str())
                .map_or(0, |offsets| offsets[slot.index]);
            draw_processes(c, gpu, y, offset, rows);
        }
    }
    RestoreDC(c.dc, saved);

    let max_scroll = app.bar.max_scroll();
    if max_scroll > 0 {
        let track_top = HEADER + 4;
        let track_h = (app.bar.height - track_top - 8).max(20);
        let thumb_h = ((track_h * app.bar.height) / app.bar.content_height).clamp(24, track_h);
        let thumb_y = track_top + (track_h - thumb_h) * scroll.clamp(0, max_scroll) / max_scroll;
        c.shape(BoxRect(383, track_top, 3, track_h), 3, LINE, LINE);
        c.shape(BoxRect(383, thumb_y, 3, thumb_h), 3, BLUE, BLUE);
    }
    DeleteObject(zh_bold);
    DeleteObject(icons);
}

fn elapsed_text(seconds: Option<u64>) -> String {
    let Some(seconds) = seconds else {
        return "—".into();
    };
    let days = seconds / 86400;
    let clock = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    );
    if days == 0 {
        clock
    } else {
        format!("{days}d {clock}")
    }
}

unsafe fn draw_processes(c: &Canvas, gpu: &Gpu, y: i32, offset: usize, rows: usize) {
    let row = DT_SINGLELINE | DT_VCENTER;
    let right = row | DT_RIGHT;
    let items = match gpu.processes.as_deref() {
        Some(items) if !items.is_empty() => items,
        other => {
            let label = if other.is_none() {
                "进程数据不可用"
            } else {
                "暂无计算进程"
            };
            c.text(label, BoxRect(26, y + 82, 338, 27), GREY, c.body, row);
            return;
        }
    };
    let header = if items.len() > rows {
        format!("用户 {}–{}/{}", offset + 1, offset + rows, items.len())
    } else {
        "用户".into()
    };
    let columns = [(26, 76), (105, 58), (171, 86), (263, 101)];
    let cell = |index: usize, top, height| {
        let (x, width) = columns[index];
        BoxRect(x, top, width, height)
    };
    for (index, label) in [header.as_str(), "PID", "显存占用", "运行时长"]
        .iter()
        .enumerate()
    {
        c.text(
            label,
            cell(index, y + 77, 20),
            GREY,
            c.title,
            if index == 0 {
                row | DT_END_ELLIPSIS
            } else {
                right
            },
        );
    }
    for (i, item) in items.iter().skip(offset).take(rows).enumerate() {
        let top = y + 97 + i as i32 * ROW_HEIGHT;
        let color = if item.username == "yehui" {
            c.shape(
                BoxRect(20, top, 350, ROW_HEIGHT),
                9,
                rgb(240, 237, 255),
                rgb(240, 237, 255),
            );
            VIOLET
        } else {
            INK
        };
        c.text(
            &item.username,
            cell(0, top, ROW_HEIGHT),
            color,
            c.body,
            row | DT_END_ELLIPSIS,
        );
        c.text(
            &item.pid.to_string(),
            cell(1, top, ROW_HEIGHT),
            GREY,
            c.number,
            right,
        );
        c.text(
            &format!("{} MiB", item.mib),
            cell(2, top, ROW_HEIGHT),
            color,
            c.number,
            right,
        );
        c.text(
            &elapsed_text(item.elapsed_seconds),
            cell(3, top, ROW_HEIGHT),
            color,
            c.number,
            right,
        );
    }
}
