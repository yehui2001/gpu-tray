use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead, BufReader, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
        Arc,
    },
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
pub const MAX_HOSTS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub hosts: Vec<String>,
    pub seconds: u64,
    pub show_all: bool,
    pub memory_percent: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hosts: vec!["LAB_PC_4090-Cloud".into()],
            seconds: 5,
            show_all: false,
            memory_percent: false,
        }
    }
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host.len() <= 120
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_@[]:".contains(&c))
        && host.matches('@').count() <= 1
        && !host.starts_with('@')
        && !host.ends_with('@')
        && !host
            .split('@')
            .next_back()
            .is_some_and(|part| part.starts_with('-'))
}

pub fn validate_host_name(input: &str) -> Result<String, &'static str> {
    let host = input.trim();
    if !valid_host(host) {
        return Err("请输入单个有效的 SSH 别名、主机名或 user@host（不含空格或逗号）。");
    }
    Ok(host.to_owned())
}

pub fn parse_hosts(input: &str) -> Result<Vec<String>, &'static str> {
    let mut hosts: Vec<String> = Vec::new();
    for item in input
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        if !valid_host(item) {
            return Err("存在无效的主机：请输入 SSH 别名、主机名或 user@host。");
        }
        if !hosts.iter().any(|host| host == item) {
            hosts.push(item.to_owned());
            if hosts.len() > MAX_HOSTS {
                return Err("最多支持 16 台 SSH 服务器。");
            }
        }
    }
    if hosts.is_empty() {
        return Err("请至少输入一台 SSH 服务器（别名、主机名或 user@host）。");
    }
    Ok(hosts)
}

fn parse_seconds(seconds: &str) -> Result<u64, &'static str> {
    seconds
        .trim()
        .parse()
        .ok()
        .filter(|n| (MIN_SECONDS..=MAX_SECONDS).contains(n))
        .ok_or("刷新间隔须为 2–300 秒的整数。")
}

impl Config {
    pub fn parse(hosts: &str, seconds: &str) -> Result<Self, &'static str> {
        Ok(Self {
            hosts: parse_hosts(hosts)?,
            show_all: false,
            memory_percent: false,
            seconds: parse_seconds(seconds)?,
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
        let mut memory_percent = false;
        let mut hosts = None;
        let mut host = None;
        let mut seconds = None;
        for line in contents.lines() {
            match line.split_once('=') {
                Some(("show_all", value)) => show_all = value == "true",
                Some(("metric", value)) => memory_percent = value.trim() == "memory",
                Some(("hosts", value)) => hosts = Some(value),
                Some(("host", value)) => host = Some(value),
                Some(("seconds", value)) => seconds = Some(value),
                _ => {}
            }
        }
        let fallback = Self::default().hosts;
        let parsed_hosts = hosts
            .and_then(|value| parse_hosts(value).ok())
            .or_else(|| host.and_then(|value| parse_hosts(value).ok()))
            .unwrap_or(fallback);
        let parsed_seconds = seconds
            .and_then(|value| parse_seconds(value).ok())
            .unwrap_or_else(|| Self::default().seconds);
        Self {
            hosts: parsed_hosts,
            seconds: parsed_seconds,
            show_all,
            memory_percent,
        }
    }

    fn to_ini(&self) -> String {
        // Keep writing the legacy `host` key so older builds still start on the first server.
        let first = self.hosts.first().map(String::as_str).unwrap_or("");
        format!(
            "hosts={}\nhost={}\nseconds={}\nshow_all={}\nmetric={}\n",
            self.hosts.join(","),
            first,
            self.seconds,
            self.show_all,
            if self.memory_percent {
                "memory"
            } else {
                "util"
            }
        )
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::path();
        fs::create_dir_all(path.parent().expect("settings directory"))?;
        let staging = path.with_extension("tmp");
        fs::write(&staging, self.to_ini())?;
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

impl Gpu {
    pub fn memory_percent(&self) -> Option<u32> {
        let used = self.used_mib? as u64;
        let total = self.total_mib? as u64;
        if total == 0 {
            return None;
        }
        Some(((used * 100 + total / 2) / total).min(100) as u32)
    }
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
    Apply(Config),
    Refresh,
}

pub enum Event {
    Connecting {
        host: String,
    },
    Sample {
        host: String,
        result: Result<Vec<Gpu>, String>,
    },
}

enum WorkerCommand {
    Configure(u64),
    Refresh,
}

pub fn start(notify: impl Fn() + Send + Sync + 'static) -> (Sender<Request>, Receiver<Event>) {
    let (requests, input) = mpsc::channel();
    let (output, events) = mpsc::channel();
    let notify = Arc::new(notify);
    thread::spawn(move || {
        // One independent worker and SSH session per configured host. Dropping a
        // worker's sender disconnects its channel and shuts down its SSH process.
        let mut workers: HashMap<String, Sender<WorkerCommand>> = HashMap::new();
        while let Ok(request) = input.recv() {
            match request {
                Request::Apply(config) => {
                    workers.retain(|host, _| config.hosts.contains(host));
                    let seconds = config.seconds;
                    for host in &config.hosts {
                        if let Some(sender) = workers.get(host) {
                            let _ = sender.send(WorkerCommand::Configure(seconds));
                        } else {
                            let (sender, receiver) = mpsc::channel();
                            workers.insert(host.clone(), sender);
                            let worker_host = host.clone();
                            let events = output.clone();
                            let notify = Arc::clone(&notify);
                            thread::spawn(move || {
                                run_worker(worker_host, seconds, receiver, events, notify);
                            });
                        }
                    }
                }
                Request::Refresh => {
                    for sender in workers.values() {
                        let _ = sender.send(WorkerCommand::Refresh);
                    }
                }
            }
        }
    });
    (requests, events)
}

fn apply_worker_command(command: WorkerCommand, seconds: &mut u64, retry_seconds: &mut u64) {
    match command {
        WorkerCommand::Configure(value) => {
            *seconds = value;
            *retry_seconds = 0;
        }
        WorkerCommand::Refresh => *retry_seconds = 0,
    }
}

fn drain_commands(
    commands: &Receiver<WorkerCommand>,
    seconds: &mut u64,
    retry_seconds: &mut u64,
) -> bool {
    loop {
        match commands.try_recv() {
            Ok(command) => apply_worker_command(command, seconds, retry_seconds),
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

fn run_worker(
    host: String,
    mut seconds: u64,
    commands: Receiver<WorkerCommand>,
    events: Sender<Event>,
    notify: Arc<dyn Fn() + Send + Sync>,
) {
    let mut session: Option<Session> = None;
    let mut retry_seconds = 0u64;
    loop {
        if !drain_commands(&commands, &mut seconds, &mut retry_seconds) {
            break;
        }
        if session.is_none() {
            if events
                .send(Event::Connecting { host: host.clone() })
                .is_err()
            {
                break;
            }
            notify();
        }
        let started = Instant::now();
        let result = match session.as_mut() {
            Some(connection) => connection.sample(),
            None => match Session::connect(&host) {
                Ok(connection) => session.insert(connection).sample(),
                Err(error) => Err(format!("无法启动 Windows OpenSSH。\n{error}")),
            },
        };
        let delay = if result.is_err() {
            session = None;
            retry_seconds = (retry_seconds * 2).clamp(5, 60);
            Duration::from_secs(seconds.max(retry_seconds))
        } else {
            retry_seconds = 0;
            Duration::from_secs(seconds).saturating_sub(started.elapsed())
        };
        if events
            .send(Event::Sample {
                host: host.clone(),
                result,
            })
            .is_err()
        {
            break;
        }
        notify();
        match commands.recv_timeout(delay) {
            Ok(command) => {
                apply_worker_command(command, &mut seconds, &mut retry_seconds);
                if !drain_commands(&commands, &mut seconds, &mut retry_seconds) {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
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
        assert_eq!(old.hosts, vec!["lab".to_owned()]);
        assert!(!old.show_all);
        assert_eq!(old.seconds, 7);
        assert!(Config::from_ini("host=lab\nseconds=7\nshow_all=true\n").show_all);
        assert!(!old.memory_percent);
        assert_eq!(
            Config::from_ini("host=lab\nseconds=7\nmetric=memory\n").memory_percent,
            true
        );
        assert_eq!(
            Config::from_ini("host=lab\nseconds=7\nmetric=util\n").memory_percent,
            false
        );
    }

    #[test]
    fn computes_gpu_memory_percent() {
        let mut gpu = Gpu {
            processes: None,
            index: 0,
            name: "RTX".into(),
            utilization: Some(80),
            used_mib: Some(1024),
            total_mib: Some(4096),
            temperature: None,
            watts: None,
        };
        assert_eq!(gpu.memory_percent(), Some(25));
        gpu.used_mib = Some(2);
        gpu.total_mib = Some(3);
        assert_eq!(gpu.memory_percent(), Some(67));
        gpu.total_mib = Some(0);
        assert_eq!(gpu.memory_percent(), None);
        gpu.total_mib = Some(4096);
        gpu.used_mib = None;
        assert_eq!(gpu.memory_percent(), None);
    }

    #[test]
    fn parses_multiple_hosts_and_roundtrips_ini() {
        let config =
            Config::parse("gpu-a, user@gpu-b\ngpu-c;gpu-a", "10").expect("valid host list");
        assert_eq!(config.hosts, vec!["gpu-a", "user@gpu-b", "gpu-c"]);
        let restored = Config::from_ini(&config.to_ini());
        assert_eq!(restored, config);
        let preferred = Config::from_ini("hosts=a,b\nc=ignored\nhost=old\nseconds=9\n");
        assert_eq!(preferred.hosts, vec!["a", "b"]);
        assert_eq!(preferred.seconds, 9);
    }

    #[test]
    fn validates_single_host_name() {
        assert_eq!(validate_host_name(" gpu-lab ").unwrap(), "gpu-lab");
        assert_eq!(
            validate_host_name("alice@gpu-lab").unwrap(),
            "alice@gpu-lab"
        );
        assert!(validate_host_name("").is_err());
        assert!(validate_host_name("gpu-a,gpu-b").is_err());
        assert!(validate_host_name("gpu a").is_err());
        assert!(validate_host_name("-oProxyCommand").is_err());
    }

    #[test]
    fn validates_config() {
        assert!(Config::parse("LAB_PC_4090-Cloud", "5").is_ok());
        assert!(Config::parse("user@host", "300").is_ok());
        assert!(Config::parse("a, b", "5").is_ok());
        assert!(Config::parse("-oProxyCommand", "5").is_err());
        assert!(Config::parse("a, -oProxyCommand=x", "5").is_err());
        assert!(Config::parse("a, b c!", "5").is_err());
        assert!(Config::parse("", "5").is_err());
        assert!(Config::parse("host", "0").is_err());
        let many = (0..=MAX_HOSTS)
            .map(|i| format!("gpu{i}"))
            .collect::<Vec<_>>();
        assert!(Config::parse(&many.join(","), "5").is_err());
    }

    #[test]
    #[ignore = "needs network access and a configured SSH alias"]
    fn live_ssh_reuses_session() {
        let host = std::env::var("GPU_TRAY_TEST_HOST")
            .unwrap_or_else(|_| Config::default().hosts[0].clone());
        let mut session = Session::connect(&host).unwrap();
        let first = session.sample().unwrap();
        let second = session.sample().unwrap();
        assert_eq!(first.len(), second.len());
        println!("SSH PID {} sampled twice: {second:?}", session.child.id());
    }
}
