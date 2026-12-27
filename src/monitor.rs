use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    },
};

const PROCESSES: &str = r#"if apps=$(nvidia-smi --query-compute-apps=gpu_uuid,pid,used_gpu_memory --format=csv,noheader,nounits 2>/dev/null); then
    printf '%s\n' "$apps"
    printf '%s\n' "$apps" | awk -F, '{gsub(/ /,"",$2); if ($2 ~ /^[0-9]+$/) print $2}' | xargs -r ps -o pid=,etimes=,user:64= -p 2>/dev/null
    echo __GPU_PROCESSES_OK__
fi"#;
const PROCESS_OK: &str = "__GPU_PROCESSES_OK__";
const QUERY: &str = "nvidia-smi --query-gpu=index,uuid,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw --format=csv,noheader,nounits";
const END: &str = "__GPU_TRAY_END__";
const TIMEOUT: Duration = Duration::from_secs(12);
pub const MIN_SECONDS: u64 = 2;
pub const MAX_SECONDS: u64 = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub host: String,
    pub seconds: u64,
    pub show_all: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "LAB_PC_4090-Cloud".into(),
            seconds: 5,
            show_all: false,
        }
    }
}

impl Config {
    pub fn parse(host: &str, seconds: &str) -> Result<Self, &'static str> {
        let host = host.trim();
        if host.is_empty()
            || host.starts_with('-')
            || host.len() > 120
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_@[]:".contains(&c))
            || host.matches('@').count() > 1
            || host.starts_with('@')
            || host.ends_with('@')
            || host
                .split('@')
                .next_back()
                .is_some_and(|part| part.starts_with('-'))
        {
            return Err("请输入 SSH 别名、主机名或 user@host。");
        }
        let seconds = seconds
            .trim()
            .parse()
            .ok()
            .filter(|n| (MIN_SECONDS..=MAX_SECONDS).contains(n))
            .ok_or("刷新间隔须为 2–300 秒的整数。")?;
        Ok(Self {
            host: host.into(),
            show_all: false,
            seconds,
        })
    }

    fn path() -> PathBuf {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("GpuTray")
            .join("settings.ini")
    }

    pub fn load() -> Self {
        let Ok(contents) = fs::read_to_string(Self::path()) else {
            return Self::default();
        };
        Self::from_ini(&contents)
    }
    fn from_ini(contents: &str) -> Self {
        let mut show_all = false;
        let mut host = None;
        let mut seconds = None;
        for line in contents.lines() {
            match line.split_once('=') {
                Some(("show_all", value)) => show_all = value == "true",
                Some(("host", value)) => host = Some(value),
                Some(("seconds", value)) => seconds = Some(value),
                _ => {}
            }
        }
        let mut config = host
            .zip(seconds)
            .and_then(|(h, s)| Self::parse(h, s).ok())
            .unwrap_or_default();
        config.show_all = show_all;
        config
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::path();
        fs::create_dir_all(path.parent().expect("settings directory"))?;
        let staging = path.with_extension("tmp");
        fs::write(
            &staging,
            format!(
                "host={}\nseconds={}\nshow_all={}\n",
                self.host, self.seconds, self.show_all
            ),
        )?;
        fs::rename(staging, path)
    }
}

#[derive(Debug)]
pub struct ComputeProcess {
    pub pid: u32,
    pub username: String,
    pub elapsed_seconds: Option<u64>,
    pub mib: u32,
}

fn ranked_processes(lines: &[String], uuid: &str) -> Option<Vec<ComputeProcess>> {
    if !lines.iter().any(|line| line == PROCESS_OK) {
        return None;
    }
    let process_info: std::collections::HashMap<u32, (&str, Option<u64>)> = lines
        .iter()
        .filter_map(|line| {
            let (pid, rest) = line.trim().split_once(char::is_whitespace)?;
            let (seconds, user) = rest.trim_start().split_once(char::is_whitespace)?;
            let username = user.trim();
            if username.is_empty() {
                return None;
            }
            Some((pid.parse().ok()?, (username, seconds.parse().ok())))
        })
        .collect();
    let mut ranked = Vec::new();
    let mut incomplete = false;
    for line in lines {
        let Some((device, rest)) = line.split_once(',') else {
            continue;
        };
        if device.trim() != uuid {
            continue;
        }
        let Some((pid, mib)) = rest.split_once(',') else {
            continue;
        };
        let (Ok(pid), Ok(mib)) = (pid.trim().parse(), mib.trim().parse()) else {
            incomplete = true;
            continue;
        };
        let (username, elapsed_seconds) = process_info.get(&pid).copied().unwrap_or(("未知", None));
        ranked.push(ComputeProcess {
            pid,
            mib,
            username: username.into(),
            elapsed_seconds,
        });
    }
    if ranked.is_empty() && incomplete {
        return None;
    }
    ranked.sort_unstable_by_key(|process| (std::cmp::Reverse(process.mib), process.pid));
    Some(ranked)
}

#[derive(Debug)]
pub struct Gpu {
    pub processes: Option<Vec<ComputeProcess>>,
    pub index: u32,
    pub name: String,
    pub utilization: Option<u32>,
    pub used_mib: Option<u32>,
    pub total_mib: Option<u32>,
    pub temperature: Option<u32>,
    pub watts: Option<f32>,
}

fn parse_gpus(lines: &[String]) -> Result<Vec<Gpu>, String> {
    let mut gpus = Vec::new();
    for line in lines {
        let fields: Vec<_> = line.split(',').map(str::trim).collect();
        let [index, uuid, name, util, used, total, temp, watts] = fields.as_slice() else {
            continue;
        };
        let Ok(index) = index.parse() else { continue };
        if name.is_empty() {
            continue;
        }
        gpus.push(Gpu {
            processes: ranked_processes(lines, uuid),
            index,
            name: name.strip_prefix("NVIDIA GeForce ").unwrap_or(name).into(),
            utilization: util.parse::<u32>().ok().filter(|value| *value <= 100),
            used_mib: used.parse().ok(),
            total_mib: total.parse().ok(),
            temperature: temp.parse().ok(),
            watts: watts
                .parse::<f32>()
                .ok()
                .filter(|value| value.is_finite() && *value >= 0.0),
        });
    }
    if gpus.is_empty() {
        return Err("nvidia-smi 未返回可读取的 GPU 数据。".into());
    }
    gpus.sort_by_key(|gpu| gpu.index);
    Ok(gpus)
}

struct KillJob(HANDLE);

impl KillJob {
    fn new() -> io::Result<Self> {
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(handle);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    fn assign(&self, child: &Child) -> io::Result<()> {
        if unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for KillJob {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct Session {
    job: Option<KillJob>,
    child: Child,
    input: ChildStdin,
    output: Receiver<String>,
    errors: Receiver<String>,
}

impl Session {
    fn connect(host: &str) -> io::Result<Self> {
        let job = KillJob::new()?;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let ssh = PathBuf::from(root).join(r"System32\OpenSSH\ssh.exe");
        let remote = format!(
            "export LC_ALL=C; while IFS= read -r request; do {QUERY}; rc=$?; {PROCESSES}; printf '\\n{END}%s\\n' \"$rc\"; done"
        );
        let mut child = Command::new(ssh)
            .args([
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=6",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ForwardX11=no",
                "-o",
                "PermitLocalCommand=no",
                "-o",
                "RemoteCommand=none",
                "-o",
                "ServerAliveInterval=10",
                "-o",
                "ServerAliveCountMax=2",
                "--",
                host,
                &remote,
            ])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Err(error) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        let input = child.stdin.take().expect("SSH stdin was piped");
        let output = read_lines(child.stdout.take().expect("SSH stdout was piped"), false);
        let errors = read_lines(child.stderr.take().expect("SSH stderr was piped"), true);
        Ok(Self {
            job: Some(job),
            child,
            input,
            output,
            errors,
        })
    }

    fn sample(&mut self) -> Result<Vec<Gpu>, String> {
        self.input
            .write_all(b"sample\n")
            .map_err(|error| format!("SSH 写入失败。{error}"))?;
        let deadline = Instant::now() + TIMEOUT;
        let mut lines = Vec::new();
        loop {
            if Instant::now() >= deadline {
                return Err(self.error("服务器响应超时。"));
            }
            match self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(line) if line.starts_with(END) => {
                    return if &line[END.len()..] == "0" {
                        parse_gpus(&lines)
                    } else {
                        Err(self.error("远端 nvidia-smi 执行失败。"))
                    };
                }
                Ok(line) if lines.len() < 16384 => lines.push(line),
                Ok(_) => return Err("服务器返回了过多的 GPU 数据行。".into()),
                Err(RecvTimeoutError::Timeout) => return Err(self.error("服务器响应超时。")),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.error("SSH 连接已断开。"));
                }
            }
        }
    }

    fn error(&self, fallback: &str) -> String {
        let mut detail = self
            .errors
            .try_iter()
            .filter(|line| !line.trim().is_empty())
            .last();
        if detail.is_none() {
            detail = self.errors.recv_timeout(Duration::from_millis(100)).ok();
        }
        match detail {
            Some(line) if !line.trim().is_empty() => {
                format!("{fallback}\n{}", line.chars().take(350).collect::<String>())
            }
            _ => fallback.into(),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.job.take());
        let _ = self.child.wait();
    }
}

fn read_lines(stream: impl io::Read + Send + 'static, discard_when_full: bool) -> Receiver<String> {
    let (tx, rx) = mpsc::sync_channel(256);
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            match reader.read_until(b'\n', &mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let line = String::from_utf8_lossy(&bytes)
                .trim_end_matches(['\r', '\n'])
                .into();
            if discard_when_full {
                if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(line) {
                    break;
                }
            } else if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

pub enum Request {
    Apply(u64, Config),
    Refresh,
}

pub enum Event {
    Connecting(u64),
    Sample(u64, Result<Vec<Gpu>, String>),
}

pub fn start(notify: impl Fn() + Send + 'static) -> (Sender<Request>, Receiver<Event>) {
    let (requests, input) = mpsc::channel();
    let (output, events) = mpsc::channel();
    thread::spawn(move || {
        let Ok(Request::Apply(mut revision, mut config)) = input.recv() else {
            return;
        };
        let mut session = None;
        let mut retry_seconds = 0u64;
        loop {
            while let Ok(request) = input.try_recv() {
                apply(
                    request,
                    &mut revision,
                    &mut config,
                    &mut session,
                    &mut retry_seconds,
                );
            }
            let started = Instant::now();
            if session.is_none() {
                if output.send(Event::Connecting(revision)).is_err() {
                    break;
                }
                notify();
            }
            let result = match session.as_mut() {
                Some(connection) => connection.sample(),
                None => match Session::connect(&config.host) {
                    Ok(connection) => session.insert(connection).sample(),
                    Err(error) => Err(format!("无法启动 Windows OpenSSH。\n{error}")),
                },
            };
            let delay = if result.is_err() {
                session = None;
                retry_seconds = (retry_seconds * 2).clamp(5, 60);
                Duration::from_secs(config.seconds.max(retry_seconds))
            } else {
                retry_seconds = 0;
                Duration::from_secs(config.seconds).saturating_sub(started.elapsed())
            };
            if output.send(Event::Sample(revision, result)).is_err() {
                break;
            }
            notify();
            match input.recv_timeout(delay) {
                Ok(request) => apply(
                    request,
                    &mut revision,
                    &mut config,
                    &mut session,
                    &mut retry_seconds,
                ),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    (requests, events)
}

fn apply(
    request: Request,
    revision: &mut u64,
    config: &mut Config,
    session: &mut Option<Session>,
    retry_seconds: &mut u64,
) {
    if let Request::Apply(new_revision, new_config) = request {
        if config.host != new_config.host {
            *session = None;
        }
        *revision = new_revision;
        *config = new_config;
        *retry_seconds = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_gpus_and_missing_values() {
        let gpus = parse_gpus(&[
            "1, GPU-B, NVIDIA GeForce RTX 4090 D, [N/A], 4678, 24564, 44, 122.37".into(),
            "0, GPU-A, NVIDIA GeForce RTX 4090, 100, 12118, 49140, 74, [N/A]".into(),
        ])
        .unwrap();
        assert_eq!(gpus[0].name, "RTX 4090");
        assert_eq!(gpus[0].watts, None);
        assert_eq!(gpus[1].utilization, None);
        assert!(parse_gpus(&["nvidia-smi failed".into()]).is_err());
    }

    #[test]
    fn ranks_each_device_by_memory() {
        let lines = [
            "GPU-A, 11, 500",
            "GPU-B, 11, 900",
            "GPU-A, 12, 700",
            "GPU-A, 9, 500",
            "GPU-A, 14, 150",
            "   12   90061 long_username",
            "  11 0 user",
            PROCESS_OK,
        ]
        .map(String::from);
        let top = ranked_processes(&lines, "GPU-A").unwrap();
        assert_eq!(
            top.iter().map(|p| p.pid).collect::<Vec<_>>(),
            [12, 9, 11, 14]
        );
        assert_eq!(top[0].username, "long_username");
        assert_eq!(top[0].elapsed_seconds, Some(90061));
        assert_eq!(top[1].elapsed_seconds, None);
        assert_eq!(top[2].elapsed_seconds, Some(0));
        assert_eq!(top[1].username, "未知");
        assert_eq!(top[2].username, "user");
        assert_eq!(ranked_processes(&lines, "GPU-B").unwrap()[0].mib, 900);
        assert!(ranked_processes(&lines, "GPU-C").unwrap().is_empty());
        assert!(ranked_processes(&lines[..5], "GPU-A").is_none());
    }

    #[test]
    fn display_mode_supports_existing_settings() {
        let old = Config::from_ini("host=lab\nseconds=7\n");
        assert!(!old.show_all);
        assert_eq!(old.seconds, 7);
        assert!(Config::from_ini("host=lab\nseconds=7\nshow_all=true\n").show_all);
    }
    #[test]
    fn validates_config() {
        assert!(Config::parse("LAB_PC_4090-Cloud", "5").is_ok());
        assert!(Config::parse("user@host", "300").is_ok());
        assert!(Config::parse("-oProxyCommand", "5").is_err());
        assert!(Config::parse("host foo", "5").is_err());
        assert!(Config::parse("host", "0").is_err());
    }

    #[test]
    #[ignore = "needs network access and a configured SSH alias"]
    fn live_ssh_reuses_session() {
        let host = std::env::var("GPU_TRAY_TEST_HOST").unwrap_or_else(|_| Config::default().host);
        let mut session = Session::connect(&host).unwrap();
        let first = session.sample().unwrap();
        let second = session.sample().unwrap();
        assert_eq!(first.len(), second.len());
        println!("SSH PID {} sampled twice: {second:?}", session.child.id());
    }
}
