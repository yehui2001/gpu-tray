# GPU 监控开发指南

项目面向 Windows 11 x64，在主屏横向任务栏附近的窄条浮窗上一次显示一台 Linux 服务器前两张 GPU 的利用率，滚轮在所有已配置服务器（最多 16 台）间切换；鼠标悬停在同一个悬浮卡中分区展示所有服务器的资源和计算进程，点击读数打开设置。日常使用说明见 [README](README.md)。

## 从源码运行

本机需要 Rust 的 MSVC 工具链、Visual Studio C++ Build Tools、Windows SDK 和 Windows OpenSSH 客户端。远端需要支持非交互命令的 shell、NVIDIA 驱动提供的 `nvidia-smi`、`awk`、支持 `-r` 的 `xargs` 和支持 `etimes` 的 Linux `ps`。

在项目根目录打开 PowerShell。下例中的 `gpu-lab` 表示已配置密钥和主机指纹的 SSH 别名。可在 `%USERPROFILE%\.ssh\config` 内设置实际主机、端口和密钥路径。

```powershell
ssh -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ClearAllForwardings=yes gpu-lab "nvidia-smi -L"
cargo build --release --locked
.\target\release\gpu-tray.exe
```

首次运行时，点击任务栏读数，在设置页填入刚验证的别名。若已有实例，启动新 EXE 会唤起原实例的设置页。验证新构建前，应先通过托盘菜单退出旧实例。分发时可将编译产物复制为 `dist\GPU Monitor.exe`。

## 模块与入口

| 源文件 | 关键入口 | 职责 |
| --- | --- | --- |
| [src/main.rs](src/main.rs) | `main` | 使用 Windows GUI 子系统，调用 `ui::run` |
| [src/monitor.rs](src/monitor.rs) | `Config`、`Session`、`start`、`run_worker` | 持久化设置，按服务器管理工作线程与 SSH 子进程，调度查询并解析结果 |
| [src/ui.rs](src/ui.rs) | `run`、`App`、`wndproc`、`Canvas` | 管理主线程消息循环、设置页、系统托盘、采样事件和 GDI 绘图 |
| [src/ui/taskbar.rs](src/ui/taskbar.rs) | `Bar`、`procedure`、`detail` | 定位任务栏读数与悬浮卡，处理拖动、悬停、进程滚动和翻页 |
| [build.rs](build.rs) 与 [app.manifest](app.manifest) | MSVC 链接阶段 | 嵌入通用控件版本与 PerMonitorV2 DPI 声明 |
| [Cargo.toml](Cargo.toml) 与 [Cargo.lock](Cargo.lock) | `windows-sys` | 声明 Win32 API 功能集、发布优化选项及依赖版本 |

## 一次刷新如何完成

```mermaid
sequenceDiagram
    participant UI as Win32 主线程
    participant Sup as 管理线程
    participant Worker as 每台服务器的采样线程
    participant SSH as ssh.exe
    participant Host as Linux 服务器
    UI->>Sup: Apply(config) / Refresh
    Sup->>Worker: 新主机创建线程；移除的主机释放命令发送端；已有主机发送 Configure(seconds)
    Worker->>SSH: 首次连接时启动 ssh.exe
    loop 各服务器独立定时采样或手动刷新
        Worker->>SSH: 写入一行 sample
        SSH->>Host: 触发远端循环
        Host-->>SSH: GPU、进程、用户和时长、结束标记
        SSH-->>Worker: 管道读取线程转交各行
        Worker-->>UI: Sample { host, result } 和 WM_SAMPLE
        UI->>UI: 只接收仍在配置中的 host，更新对应 ServerState 与当前视图
    end
```

1. `ui::run` 创建设置窗口和托盘图标，启动 `monitor::start`。UI 通过请求通道发送 `Apply(Config)` 或 `Refresh`。`start` 启动一个管理线程，维护 `HashMap<String, Sender<WorkerCommand>>`，为每台配置中的主机启动一个 `run_worker` 采样线程。
2. 每台主机有独立的 `Session`、定时器与重试退避。正常刷新、保存设置和修改刷新间隔都复用该主机的会话；从配置中移除主机时管理线程丢弃其命令发送端，工作线程在完成当前采样后退出并释放会话。`UI` 端用 `host` 字符串而非下标关联结果，重排主机列表也不会错位。
3. `Session::connect` 以隐藏窗口方式启动系统 `ssh.exe`，远端 shell 循环等待读入下一行。`read_lines` 分别读取标准输出与错误流。`Session::sample` 等待 `__GPU_TRAY_END__` 及 GPU 查询退出码。单次响应最多等待 12 秒，最多接收 16,384 行。错误详情从标准错误流提取。
4. `App` 用 `states: HashMap<String, ServerState>` 按主机名保存每台服务器的最新结果、更新时间与错误状态。`App::drain` 忽略已不在 `config.hosts` 中的迟到结果，然后重新计算所有服务器同屏悬浮卡的布局并更新任务栏读数、托盘提示与设置窗口状态。

成功时，下一次等待时间为设置间隔减去本次采样耗时，最低为零。失败时释放该服务器会话，重试退避依次为 5、10、20、40、60 秒，实际等待取退避值和设置间隔中的较大值。手动刷新或保存设置可以提前结束等待。Windows Job Object 设置了 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，用于随会话释放 SSH 子进程。

## 数据关联与缺失值

| 来源 | 关联字段 | 采集内容 |
| --- | --- | --- |
| `nvidia-smi --query-gpu` | GPU UUID | 编号、型号、利用率、显存用量和容量、温度、功耗 |
| `nvidia-smi --query-compute-apps` | GPU UUID、PID | 每个计算进程在对应卡上的显存用量 |
| `ps -o pid=,etimes=,user:64=` | PID | 进程启动以来经过的秒数以及服务器用户名 |

`parse_gpus` 按 GPU 编号排序。`ranked_processes` 先按 UUID 筛选设备，再按 PID 匹配用户和时长。同一 PID 使用两张卡时，各卡分别计入自己的显存。列表按显存降序，同值时按 PID 升序。总显存以 GiB 显示，进程用量以 MiB 显示。驱动和图形进程也可能占用显存，计算进程列表的合计可能小于设备总用量。

`__GPU_PROCESSES_OK__` 表示计算进程查询成功。缺少该标记时显示“进程数据不可用”。查询成功且没有记录时显示“暂无计算进程”。若进程在两次查询之间结束，界面可保留该行显存，并将用户名和时长分别显示为“未知”和“—”。`elapsed_text` 按 `HH:MM:SS` 格式显示进程存续时间，跨天时加天数前缀。它包含进程等待和空闲的时间。

## 界面与设置

- **任务栏**。`Bar::position` 根据 `Shell_TrayWnd` 的边界和 DPI 定位置顶工具窗口，宽度固定为 `STRIP_SERVER`（176 逻辑像素，窄屏按屏幕宽度收敛）。浮条通过 `GWLP_HWNDPARENT` 绑定属主为 `Shell_TrayWnd`（首次绑定时一次性置顶到任务栏上方），后续移动只用 `SWP_NOZORDER`，不重复调用 `HWND_TOPMOST`，避免按 Win 打开开始菜单或点击“显示桌面”时与外壳争抢 z-order 产生闪烁；深浅色通过注册表 `Personalize\SystemUsesLightTheme` 读取（`taskbar_dark_theme`），不采样屏幕像素，避免开始菜单阴影动画引起主题误判；`WM_SETTINGCHANGE` 与 `TaskbarCreated` 会立即重新同步位置与属主。`paint_strip` 只绘制 `Bar::strip_server` 选中的那台服务器（上方主机短名、`k/n` 序号与状态点，下方并排 G0 / G1 利用率），列表包含所有已配置服务器（含离线或尚未返回数据的主机）。在浮条上滚动滚轮由 `Bar::scroll_strip_server` 按 120 为一格累积 `strip_wheel` 并循环切换服务器；右键菜单的“任务栏显示服务器”子菜单（命令 ID `STRIP_SERVER_BASE + 下标`）可直接选择。当前选中的主机保存在 `%LOCALAPPDATA%\GpuTray\strip-server`，若该主机已从设置中移除则回退到 `hosts` 首项。拖动位置单独写入 `%LOCALAPPDATA%\GpuTray\position`。
- **悬浮卡**。所有配置中的服务器纵向排列在同一个悬浮卡内：`card_geometry` 根据每台服务器的 `process_rows`（折叠 3 行、全部显示最多 10 行，空列表保留至少 1 行高度）计算每个 `ServerLayout` / `GpuSlot` 的逻辑坐标和总内容高度。窗口高度上限为工作区高度，超出部分由 `card_scroll` 控制整体滚动，并在右侧绘制滚动条；绘制时用 `IntersectClipRect` 裁剪表头以下区域。点击某张显卡调用 `gpu_at` 命中对应 `(host, gpu_index)` 并用 `browse` 翻页进程；单服务器且没有整体溢出时，滚轮直接滚动该卡进程。`offsets` 与 `rows` 均以主机名字符串为键，`reset_browse` 和 `dismiss` 重置偏移与滚动位置。
- **设置页**。单行 `EDIT`（`host`）配合 `ADD_HOST` 按钮和 `EM_SETCUEBANNER` 占位提示添加单台服务器；`HOST_LIST` 列表框保存待保存列表，选中后通过 `REMOVE_HOST` 移除。处理 `DM_GETDEFID` 使输入框聚焦时按回车触发 `ADD_HOST` 而不是默认的保存按钮。点击 **保存设置** 时从列表框收集字符串并用 `Config::parse` 统一校验。
- **绘图**。`Canvas` 将逻辑坐标换算为 DPI 对应的像素。绘制时先写入内存 DC，再通过 `BitBlt` 输出。修改进程列宽时同步检查 `draw_processes` 的表头和数据行。调整行高时需同步检查 `section_height`、`card_geometry` 与 `gpu_at` 的命中区域。
- **主机与用户**。默认别名在 `Config::default` 中，个人进程高亮在 `draw_processes` 中按固定用户名 `yehui` 判断。换账号部署时可在相应位置修改。每台服务器展示按编号排序后的前两张卡。

设置文件位于 `%LOCALAPPDATA%\GpuTray\settings.ini`。下例配置两台服务器并启用全部显示。

```ini
hosts=gpu-lab,gpu-lab2
host=gpu-lab
seconds=5
show_all=true
metric=memory
```

`Config::parse` 通过 `parse_hosts` 按逗号、分号或空白切分多台主机（去重、最多 16 台），并复用单主机字符校验与 2–300 秒整数间隔校验。设置页的“添加”按钮使用 `validate_host_name` 只接受单个主机名（拒绝空格和逗号）并检查列表内重复项。读取时优先解析 `hosts` 键，缺失或非法时回退到旧版单键 `host`；保存时同时写出 `hosts` 与首台主机的 `host`，以便旧版本程序读取新配置。旧配置缺少 `show_all` 时默认折叠。`metric` 键控制任务栏浮条百分比内容：`util`（默认，GPU 利用率）或 `memory`（显存占用率，由 `Gpu::memory_percent` 按 `used_mib / total_mib` 四舍五入计算）；设置页“任务栏读数”单选（`METRIC_UTIL` / `METRIC_MEM`）随保存生效，右键菜单项 `TOGGLE_METRIC`（“任务栏显示显存占用率”）则立即翻转并写入 `settings.ini`。`Config::save` 先写临时文件，再重命名替换正式文件。保存成功后 UI 才应用新设置。取消或关闭会恢复已保存的控件值。

## 测试和排查

```powershell
cargo fmt --check
cargo test --locked
$env:GPU_TRAY_TEST_HOST = 'gpu-lab'
cargo test --locked live_ssh_reuses_session -- --ignored --nocapture
```

本地测试覆盖 GPU 数据缺失、进程归属与排序、时长格式、配置兼容、多主机解析与去重、单台与列表输入校验、单服务器浮条固定宽度与循环切换回退、进程行数上限，以及多服务器同屏卡片布局几何。最后一条命令会真实连接服务器，连续采样两次，核对设备数量并输出 PID 与快照。

| 现象 | 优先检查 |
| --- | --- |
| 终端能登录，程序却离线 | 用本文开头的非交互命令验证主机指纹和密钥。程序启用严格主机校验，禁止交互式密码输入 |
| 有 GPU 总读数，用户或时长缺失 | 用同一 SSH 账户执行 `ps -o pid=,etimes=,user:64= -p 目标PID`，检查进程是否仍在和当前权限 |
| 新字段始终为空 | 检查 `QUERY`、`PROCESSES` 的输出顺序与解析函数是否一致，补充样例后再检查绘制逻辑 |
| 修改后仍看到旧界面 | 退出托盘中的实例，检查启动的是发布目录还是 Cargo 构建目录中的 EXE |
