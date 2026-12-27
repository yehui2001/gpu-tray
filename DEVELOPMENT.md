# GPU 监控开发指南

项目面向 Windows 11 x64，在主屏横向任务栏附近显示一台 Linux 服务器上前两张 NVIDIA GPU 的利用率。鼠标悬停查看资源和计算进程，点击读数打开设置。日常使用说明见 [README](README.md)。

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
| [src/monitor.rs](src/monitor.rs) | `Config`、`Session`、`start` | 持久化设置，管理 SSH 子进程，调度查询并解析结果 |
| [src/ui.rs](src/ui.rs) | `run`、`App`、`wndproc`、`Canvas` | 管理主线程消息循环、设置页、系统托盘、采样事件和 GDI 绘图 |
| [src/ui/taskbar.rs](src/ui/taskbar.rs) | `Bar`、`procedure`、`detail` | 定位任务栏读数与悬浮卡，处理拖动、悬停、进程滚动和翻页 |
| [build.rs](build.rs) 与 [app.manifest](app.manifest) | MSVC 链接阶段 | 嵌入通用控件版本与 PerMonitorV2 DPI 声明 |
| [Cargo.toml](Cargo.toml) 与 [Cargo.lock](Cargo.lock) | `windows-sys` | 声明 Win32 API 功能集、发布优化选项及依赖版本 |

## 一次刷新如何完成

```mermaid
sequenceDiagram
    participant UI as Win32 主线程
    participant Worker as 采样线程
    participant SSH as ssh.exe
    participant Host as Linux 服务器
    UI->>Worker: Apply(revision, config)
    Worker->>SSH: 首次连接或切换主机时启动
    loop 定时采样或手动刷新
        Worker->>SSH: 写入一行 sample
        SSH->>Host: 触发远端循环
        Host-->>SSH: GPU、进程、用户和时长、结束标记
        SSH-->>Worker: 管道读取线程转交各行
        Worker-->>UI: Sample(revision, result) 和 WM_SAMPLE
        UI->>UI: 核对配置版本，更新布局和读数
    end
```

1. `ui::run` 创建设置窗口和托盘图标，启动 `monitor::start`。UI 通过请求通道发送 `Apply` 或 `Refresh`。采样线程通过事件通道返回 `Connecting` 或 `Sample`，并调用 `PostMessageW` 唤醒 UI。
2. `Session::connect` 以隐藏窗口方式启动系统 `ssh.exe`。远端 shell 循环等待读入下一行。正常刷新和修改刷新间隔都复用会话。修改主机会释放旧会话。
3. `read_lines` 分别读取标准输出与错误流。`Session::sample` 等待 `__GPU_TRAY_END__` 及 GPU 查询退出码。单次响应最多等待 12 秒，最多接收 16,384 行。错误详情从标准错误流提取。
4. `App::drain` 只接受当前配置版本的结果。保存设置会增加 `revision`，因此切换主机前发出的迟到结果无法覆盖新主机。主线程更新托盘提示、任务栏窗口与当前可见视图。

成功时，下一次等待时间为设置间隔减去本次采样耗时，最低为零。失败时释放会话，重试退避依次为 5、10、20、40、60 秒，实际等待取退避值和设置间隔中的较大值。手动刷新可以提前结束等待。Windows Job Object 设置了 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，用于随会话释放 SSH 子进程。

## 数据关联与缺失值

| 来源 | 关联字段 | 采集内容 |
| --- | --- | --- |
| `nvidia-smi --query-gpu` | GPU UUID | 编号、型号、利用率、显存用量和容量、温度、功耗 |
| `nvidia-smi --query-compute-apps` | GPU UUID、PID | 每个计算进程在对应卡上的显存用量 |
| `ps -o pid=,etimes=,user:64=` | PID | 进程启动以来经过的秒数以及服务器用户名 |

`parse_gpus` 按 GPU 编号排序。`ranked_processes` 先按 UUID 筛选设备，再按 PID 匹配用户和时长。同一 PID 使用两张卡时，各卡分别计入自己的显存。列表按显存降序，同值时按 PID 升序。总显存以 GiB 显示，进程用量以 MiB 显示。驱动和图形进程也可能占用显存，计算进程列表的合计可能小于设备总用量。

`__GPU_PROCESSES_OK__` 表示计算进程查询成功。缺少该标记时显示“进程数据不可用”。查询成功且没有记录时显示“暂无计算进程”。若进程在两次查询之间结束，界面可保留该行显存，并将用户名和时长分别显示为“未知”和“—”。`elapsed_text` 按 `HH:MM:SS` 格式显示进程存续时间，跨天时加天数前缀。它包含进程等待和空闲的时间。

## 界面与设置

- **任务栏**。`Bar::position` 根据 `Shell_TrayWnd` 的边界和 DPI 定位独立的置顶工具窗口。它不向系统申请布局空间，应用图标增多时可拖动读数避让。拖动位置单独写入 `%LOCALAPPDATA%\GpuTray\position`。
- **悬浮卡**。`tick` 检查指针位置，`show_card` 根据上下空间决定展开方向。`visible_rows` 将可用行数分配给两张卡。折叠模式每卡最多 3 行，全部显示模式按可用高度展开。`browse` 单独维护每张卡的偏移，`dismiss` 收起时归零。
- **绘图**。`Canvas` 将逻辑坐标换算为 DPI 对应的像素。绘制时先写入内存 DC，再通过 `BitBlt` 输出。修改进程列宽时同步检查 `draw_processes` 的表头和数据行。调整行高时需同步检查高度预算及鼠标命中区域。
- **主机与用户**。默认别名在 `Config::default` 中，个人进程高亮在 `draw_processes` 中按固定用户名 `yehui` 判断。换账号部署时可在相应位置修改。当前悬浮卡展示按编号排序后的前两张卡。

设置文件位于 `%LOCALAPPDATA%\GpuTray\settings.ini`。下例启用全部显示。

```ini
host=gpu-lab
seconds=5
show_all=true
```

`Config::parse` 检查主机格式和 2–300 秒的整数间隔。旧配置缺少 `show_all` 时默认折叠。`Config::save` 先写临时文件，再重命名替换正式文件。保存成功后 UI 才应用新设置。取消或关闭会恢复已保存的控件值。

## 测试和排查

```powershell
cargo fmt --check
cargo test --locked
$env:GPU_TRAY_TEST_HOST = 'gpu-lab'
cargo test --locked live_ssh_reuses_session -- --ignored --nocapture
```

本地测试覆盖 GPU 数据缺失、进程归属与排序、时长格式、配置兼容、输入校验和悬浮卡行数分配。最后一条命令会真实连接服务器，连续采样两次，核对设备数量并输出 PID 与快照。

| 现象 | 优先检查 |
| --- | --- |
| 终端能登录，程序却离线 | 用本文开头的非交互命令验证主机指纹和密钥。程序启用严格主机校验，禁止交互式密码输入 |
| 有 GPU 总读数，用户或时长缺失 | 用同一 SSH 账户执行 `ps -o pid=,etimes=,user:64= -p 目标PID`，检查进程是否仍在和当前权限 |
| 新字段始终为空 | 检查 `QUERY`、`PROCESSES` 的输出顺序与解析函数是否一致，补充样例后再检查绘制逻辑 |
| 修改后仍看到旧界面 | 退出托盘中的实例，检查启动的是发布目录还是 Cargo 构建目录中的 EXE |
