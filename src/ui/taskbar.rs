use super::*;
use std::{fs, path::PathBuf};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};

const ROWS: usize = 3;
const STRIP: i32 = 148;
const CARD: i32 = 390;
const HEADER: i32 = 62;
const ROW_HEIGHT: i32 = 22;
const GREEN: u32 = rgb(25, 164, 112);
const ORANGE: u32 = rgb(231, 143, 36);
const RED: u32 = rgb(225, 78, 80);

fn section_height(rows: usize) -> i32 {
    112 + ROW_HEIGHT * rows as i32
}

// Share the screen between cards, giving unused rows to the busier card.
fn visible_rows(mut counts: [usize; 2], budget: usize, show_all: bool) -> [usize; 2] {
    if !show_all {
        counts = counts.map(|count| count.min(ROWS));
    }
    let smaller = usize::from(counts[1] < counts[0]);
    let larger = 1 - smaller;
    counts[smaller] = counts[smaller].min(budget / 2);
    counts[larger] = counts[larger].min(budget - counts[smaller]);
    counts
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
    fn fits_processes_to_available_rows() {
        assert_eq!(visible_rows([7, 5], 22, false), [3, 3]);
        assert_eq!(visible_rows([7, 5], 22, true), [7, 5]);
        assert_eq!(visible_rows([60, 2], 15, true), [13, 2]);
        assert_eq!(visible_rows([1, 32], 8, true), [1, 7]);
        assert_eq!(visible_rows([5, 0], 5, true), [5, 0]);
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
    offsets: [usize; 2],
    height: i32,
    rows: [usize; 2],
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
            offsets: [0; 2],
            height: HEADER + 118,
            rows: [1; 2],
            drag: None,
            tracking: false,
            dark: false,
        }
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
        let rect = bounds(shell);
        let dpi = GetDpiForWindow(shell).max(96);
        let width = scale(STRIP, dpi);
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
        let front = GetForegroundWindow();
        let active = bounds(front);
        let fullscreen = front != shell
            && front != GetShellWindow()
            && active.left <= screen.left
            && active.right >= screen.right
            && active.top <= screen.top
            && active.bottom >= screen.bottom
            && GetWindowLongW(front, GWL_STYLE) as u32 & WS_CAPTION == 0;
        if shell.is_null()
            || IsWindowVisible(shell) == 0
            || fullscreen
            || height < scale(16, dpi)
            || height > scale(105, dpi)
            || rect.bottom <= screen.top + 3
            || rect.top >= screen.bottom - 3
            || rect.right - rect.left < width
        {
            ShowWindow(self.strip, SW_HIDE);
            self.dismiss();
            return;
        }
        let x = (rect.right - scale(self.offset.clamp(STRIP, 20000), dpi))
            .clamp(rect.left, rect.right - width);
        let dc = GetDC(null_mut());
        let sample = GetPixel(dc, x + 2, rect.top + 3);
        ReleaseDC(null_mut(), dc);
        let dark = (sample & 255) + ((sample >> 8) & 255) + ((sample >> 16) & 255) < 375;
        let old = bounds(self.strip);
        if dark != self.dark || old.right == old.left {
            self.dark = dark;
            SetLayeredWindowAttributes(self.strip, self.key(), 235, LWA_COLORKEY | LWA_ALPHA);
            InvalidateRect(self.strip, null(), 0);
        }
        if old.left != x
            || old.top != rect.top
            || old.right != x + width
            || old.bottom != rect.bottom
            || IsWindowVisible(self.strip) == 0
        {
            SetWindowPos(
                self.strip,
                HWND_TOPMOST,
                x,
                rect.top,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            self.dismiss();
        } else if IsWindowVisible(self.card) == 0 {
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
    }

    unsafe fn dismiss(&mut self) {
        self.offsets = [0; 2];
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
        let screen = info.rcMonitor;
        let w = scale(CARD, dpi).min(screen.right - screen.left);
        let h = scale(self.height, dpi);
        let x = ((strip.left + strip.right - w) / 2).clamp(screen.left, screen.right - w);
        let y = if strip.top - screen.top < h + gap {
            strip.bottom + gap
        } else {
            strip.top - h - gap
        };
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

    pub(super) unsafe fn update_layout(&mut self, gpus: &[Gpu], show_all: bool) {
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
        let n = gpus.len().min(2);
        let budget =
            ((available - HEADER - 6 - 112 * n as i32) / ROW_HEIGHT).max(n as i32) as usize;
        let mut counts = [0; 2];
        for (i, gpu) in gpus.iter().take(2).enumerate() {
            counts[i] = gpu.processes.as_ref().map_or(1, |p| p.len().max(1));
        }
        self.rows = visible_rows(counts, budget, show_all);
        let height = HEADER
            + 6
            + self.rows[..n]
                .iter()
                .map(|rows| section_height(*rows))
                .sum::<i32>()
                .max(112);
        if height != self.height {
            self.height = height;
            if IsWindowVisible(self.card) != 0 {
                let dpi = GetDpiForWindow(self.strip).max(96);
                self.show_card(bounds(self.strip), dpi, scale(5, dpi));
            }
        }
        for (i, offset) in self.offsets.iter_mut().enumerate() {
            let count = gpus
                .get(i)
                .and_then(|gpu| gpu.processes.as_ref())
                .map_or(0, Vec::len);
            *offset = (*offset).min(count.saturating_sub(self.rows[i]));
        }
    }

    unsafe fn browse(&mut self, gpus: &[Gpu], y: i32, delta: i32) {
        let mut bottom = HEADER;
        if y < HEADER {
            return;
        }
        let Some(index) = self.rows.iter().take(gpus.len()).position(|rows| {
            bottom += section_height(*rows);
            y < bottom
        }) else {
            return;
        };
        let Some(items) = gpus.get(index).and_then(|gpu| gpu.processes.as_ref()) else {
            return;
        };
        let last = items.len().saturating_sub(self.rows[index]);
        let offset = &mut self.offsets[index];
        *offset = if delta == 0 {
            if *offset >= last {
                0
            } else {
                (*offset + self.rows[index]).min(last)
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
        WM_MOUSEWHEEL | WM_LBUTTONUP if with_app(|app| app.bar.card == hwnd).unwrap_or(false) => {
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let mut y = (l >> 16) as i16 as i32;
            if msg == WM_MOUSEWHEEL {
                y -= bounds(hwnd).top;
            }
            let x = (l as u16 as i32) * 96 / dpi;
            let y = y * 96 / dpi;
            if msg == WM_LBUTTONUP && y < HEADER {
                if x >= 338 {
                    if let Some(owner) = with_app(|app| app.bar.owner) {
                        tray_menu(owner);
                    }
                } else if x >= 298 {
                    with_app(|app| {
                        PostMessageW(app.bar.owner, WM_COMMAND, REFRESH, 0);
                    });
                }
            } else {
                let delta = if msg == WM_MOUSEWHEEL {
                    (w >> 16) as i16 as i32
                } else {
                    0
                };
                with_app(|app| app.bar.browse(&app.gpus, y, delta));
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
        let h = r.bottom * 96 / dpi as i32;
        // Keep the spaces between glyphs clickable on the layered window.
        let fill = if app.bar.dark {
            rgb(43, 46, 53)
        } else {
            rgb(228, 238, 243)
        };
        c.shape(BoxRect(0, (h - 26) / 2, STRIP, 26), 12, fill, fill);
        for i in 0..2 {
            let x = 7 + i as i32 * 71;
            let ink = if app.bar.dark { WHITE } else { INK };
            let accent = match (i, app.bar.dark) {
                (0, false) => VIOLET,
                (0, true) => rgb(184, 166, 255),
                (_, true) => rgb(96, 226, 209),
                _ => AQUA,
            };
            let gpu = app.gpus.get(i);
            let index = gpu.map_or(i as u32, |g| g.index);
            let util = if app.error.is_some() {
                None
            } else {
                gpu.and_then(|g| g.utilization)
            };
            c.text(
                &format!("G{index}"),
                BoxRect(x, 0, 24, h),
                accent,
                c.bold,
                DT_SINGLELINE | DT_VCENTER,
            );
            c.text(
                &percent(util),
                BoxRect(x + 23, 0, 40, h),
                ink,
                c.body,
                DT_SINGLELINE | DT_VCENTER | DT_RIGHT,
            );
        }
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

unsafe fn detail(c: &Canvas, app: &App) {
    let row = DT_SINGLELINE | DT_VCENTER;
    let status = if app.error.is_some() {
        RED
    } else if app.connecting {
        ORANGE
    } else {
        GREEN
    };
    c.shape(BoxRect(18, 19, 8, 8), 8, status, status);
    c.text(
        &app.config.host,
        BoxRect(34, 9, 254, 25),
        INK,
        c.bold,
        row | DT_END_ELLIPSIS,
    );
    let state = if app.error.is_some() {
        if app.updated.is_empty() {
            "连接失败 · 正在重试".into()
        } else {
            format!("已离线 · 上次更新 {}", app.updated)
        }
    } else if app.connecting {
        "正在刷新…".into()
    } else {
        format!(
            "更新于 {}     ·     每 {} 秒刷新",
            app.updated, app.config.seconds
        )
    };
    c.text(&state, BoxRect(34, 32, 260, 19), GREY, c.title, row);
    let icons = font(15, 400, "Segoe Fluent Icons", c.dpi);
    for (x, glyph) in [(300, "\u{E72C}"), (340, "\u{E712}")] {
        c.shape(BoxRect(x, 14, 32, 32), 14, WHITE, LINE);
        c.text(glyph, BoxRect(x, 14, 32, 32), INK, icons, row | DT_CENTER);
    }
    if app.gpus.is_empty() {
        let message = app.error.as_deref().unwrap_or("正在读取显卡状态…");
        c.text(
            message,
            BoxRect(22, HEADER + 10, 346, 84),
            GREY,
            c.body,
            DT_WORDBREAK | DT_END_ELLIPSIS,
        );
    }
    let mut y = HEADER;
    for (index, gpu) in app.gpus.iter().take(2).enumerate() {
        let rows = app.bar.rows[index];
        let height = section_height(rows);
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
            BoxRect(82, y + 9, 210, 22),
            INK,
            c.bold,
            row | DT_END_ELLIPSIS,
        );
        let accent = if app.error.is_some() {
            GREY
        } else {
            load_color(gpu.utilization)
        };
        c.text(
            &percent(gpu.utilization),
            BoxRect(298, y + 9, 66, 22),
            INK,
            c.bold,
            row | DT_RIGHT,
        );
        c.shape(BoxRect(26, y + 36, 338, 6), 6, LINE, LINE);
        let filled = (338 * gpu.utilization.unwrap_or(0) as i32 + 50) / 100;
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
        draw_processes(c, gpu, y, app.bar.offsets[index], rows);
        y += height;
    }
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
