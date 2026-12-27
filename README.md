<h1 align="center">GPU Tray</h1>

<p align="center">在 Windows 11 任务栏查看远程 NVIDIA GPU 的负载，悬停即可查到谁在用卡、用了多少显存、跑了多久。</p>

<p align="center">
  <a href="https://github.com/yehui2001/gpu-tray/releases/latest/download/GPU-Tray-windows-x64.exe"><strong>下载 Windows x64 版 EXE</strong></a>
  · <a href="https://github.com/yehui2001/gpu-tray/releases">版本记录</a>
  · <a href="#快速开始">快速开始</a>
  · <a href="DEVELOPMENT.md">开发指南</a>
</p>

<p align="center">
  <img src="docs/images/taskbar.png" width="222" alt="任务栏显示 G0 和 G1 的实时利用率">
</p>

## 界面预览

| 悬停查看双卡负载和计算进程 | 点击设置连接与显示方式 |
| :---: | :---: |
| <img src="docs/images/processes.png" width="390" alt="两张 GPU 的负载、显存、温度、功耗与进程运行时长"> | <img src="docs/images/settings.png" width="390" alt="设置 SSH 主机、刷新间隔与进程列表的显示方式"> |

## 主要特性

- **任务栏双卡读数**。G0、G1 分别显示两张 GPU 的利用率。按住读数左右拖动即可避开其他图标，位置会自动保存。
- **悬停查看详情**。每张卡显示型号、已用与总显存、温度和功耗。利用率低于 50% 时进度条为绿色，50% 至 79% 为橙色，达到 80% 时为红色。
- **按显存查进程**。每张卡单独排序，列出用户名、PID、显存用量和运行时长。时长从进程启动时算起，超过一天会显示天数。当前版本以淡紫色标出用户 `yehui` 的进程。
- **折叠或全部显示**。折叠时每张卡先展示显存占用最高的 3 项。全部显示时面板随进程数量展开。列表超出可见范围时，可在对应显卡区域滚动或点击翻页。
- **定时刷新与断线重连**。默认每 5 秒采样，支持 2–300 秒。程序复用 SSH 连接，断线后自动重试，并标注最后一次成功更新的时间。

## 快速开始

### 1. 下载并运行

下载 [GPU-Tray-windows-x64.exe](https://github.com/yehui2001/gpu-tray/releases/latest/download/GPU-Tray-windows-x64.exe)，双击运行。单文件便携版，无需安装 Rust。访问私有仓库的下载链接时，请先登录有权限的 GitHub 账号。

- **本机**使用 Windows 11 x64，并启用 Windows OpenSSH 客户端。
- **服务器**使用 Linux，能够运行 `nvidia-smi`、`ps`、`awk` 和 `xargs`。程序通过 SSH 执行只读查询，服务器无需安装额外监控服务。
- **显示范围**为主屏横向任务栏和一台服务器上按编号排序的前两张 GPU。读数浮在任务栏上方，不会自动挤开系统图标。

### 2. 验证 SSH 连接

如果平时用 VS Code Remote SSH 连接服务器，可以沿用 `%USERPROFILE%\.ssh\config` 中的主机别名。将下例的 `gpu-lab` 换成自己的别名，在 PowerShell 中验证密钥登录和 GPU 查询。

```powershell
ssh -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ClearAllForwardings=yes gpu-lab "nvidia-smi -L"
```

如果是首次连接，先运行 `ssh gpu-lab`，核对服务器指纹后再执行上面的命令。程序在后台连接，需要 SSH 能够免交互登录。

### 3. 保存设置

1. 左键点击任务栏读数或系统托盘图标，打开设置。
2. 将预设的 `LAB_PC_4090-Cloud` 换成自己的 SSH 别名或 `user@host`。
3. 选择刷新间隔和进程显示方式，点击 **保存设置**。
4. 将鼠标移到任务栏读数上查看详情。右上角的刷新按钮可立即采样。

## 常用操作

| 想做什么 | 如何操作 |
| --- | --- |
| 调整任务栏位置 | 按住 G0 / G1 读数左右拖动 |
| 查看后面的进程 | 在对应显卡区域滚动，或点击该区域翻页 |
| 查看连接错误 | 离线时在设置页点击 **连接详情** |
| 退出或更新 | 右键任务栏读数，选择 **退出**。更新时再运行新版 EXE |

## 开发

项目使用 Rust 和 Win32 原生界面。构建需要 Rust MSVC 工具链、Visual Studio C++ Build Tools 和 Windows SDK。

```powershell
cargo build --release --locked
cargo test --locked
```

编译产物位于 `target\release\gpu-tray.exe`。模块职责、SSH 采样流程、进程归属、配置文件和实机测试方法见 [开发指南](DEVELOPMENT.md)。
