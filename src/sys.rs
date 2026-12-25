//! What differs per operating system: process identity, stopping a process tree, terminal modes, idle time.
pub use imp::*;

pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
}

impl Process {
    pub fn is_shell(&self) -> bool {
        let name = self.name.trim_start_matches('-');
        ["powershell", "pwsh", "cmd", "sh", "bash", "zsh", "fish", "dash", "ksh"].contains(&name)
    }
}

#[cfg(windows)]
mod imp {
    use super::Process;
    use crate::typed::Screen;
    use std::{
        io,
        os::windows::io::AsRawHandle,
        process::{Child, ExitStatus},
        ptr::null,
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, SetHandleInformation, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
            STILL_ACTIVE,
        },
        Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
        System::{
            Console::*,
            Diagnostics::ToolHelp::*,
            JobObjects::*,
            SystemInformation::GetTickCount,
            Threading::{
                GetExitCodeProcess, GetProcessTimes, OpenProcess, TerminateProcess,
                CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
            },
        },
        UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
    };

    /// When a running process started. With the id it identifies the process across reboots.
    pub fn start_time(pid: u32) -> Option<u64> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut code = 0;
            let mut t: [FILETIME; 4] = std::mem::zeroed();
            let [created, exited, kernel, user] = &mut t;
            let ok = GetExitCodeProcess(handle, &mut code) != 0
                && code == STILL_ACTIVE as u32
                && GetProcessTimes(handle, created, exited, kernel, user) != 0;
            CloseHandle(handle);
            ok.then(|| (t[0].dwHighDateTime as u64) << 32 | t[0].dwLowDateTime as u64)
        }
    }

    /// When a process started, in milliseconds since 1970.
    pub fn started_ms(pid: u32) -> Option<u64> {
        // Windows counts 100 ns steps since 1601.
        start_time(pid).map(|t| (t / 10_000).saturating_sub(11_644_473_600_000))
    }

    pub fn processes() -> Vec<Process> {
        let mut all = Vec::new();
        unsafe {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if list == INVALID_HANDLE_VALUE {
                return all;
            }
            let mut p: PROCESSENTRY32W = std::mem::zeroed();
            p.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(list, &mut p);
            while more != 0 {
                let end = p.szExeFile.iter().position(|&c| c == 0).unwrap_or(p.szExeFile.len());
                let name = String::from_utf16_lossy(&p.szExeFile[..end]).to_lowercase();
                all.push(Process {
                    pid: p.th32ProcessID,
                    parent: p.th32ParentProcessID,
                    name: name.trim_end_matches(".exe").to_string(),
                });
                more = Process32NextW(list, &mut p);
            }
            CloseHandle(list);
        }
        all
    }

    /// Whether a shell belongs to a tab, and not to a script or program that waits for it.
    pub fn owns_tab(shell: &Process, all: &[Process]) -> bool {
        !all.iter().any(|p| p.pid == shell.parent && (p.is_shell() || p.name == "node"))
    }

    /// Ends a shell as if the user had typed `exit`: terminals keep a tab open after any other exit code.
    pub fn end_shell(pid: u32) {
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !handle.is_null() {
                TerminateProcess(handle, 0);
                CloseHandle(handle);
            }
        }
    }

    /// A job object holding claude and everything it starts.
    pub struct Tree(HANDLE);

    impl Tree {
        pub fn new(child: &Child) -> Tree {
            unsafe {
                let job = CreateJobObjectW(null(), null());
                if !job.is_null() {
                    AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE);
                }
                Tree(job)
            }
        }

        /// Whether the programs end when this one does, however that happens.
        pub fn tie(&self, tied: bool) {
            unsafe {
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags =
                    if tied { JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE } else { 0 };
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of_val(&limits) as u32,
                );
            }
        }

        /// Ends claude and its children at once. The conversation is already on disk.
        pub fn stop(&self, child: &mut Child) -> io::Result<ExitStatus> {
            unsafe { TerminateJobObject(self.0, 1) };
            let _ = child.kill();
            child.wait()
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // Closing the job does not end its processes.
            unsafe { CloseHandle(self.0) };
        }
    }

    pub struct Terminal(Option<(u32, u32)>);

    impl Terminal {
        pub fn save() -> Terminal {
            unsafe {
                let (mut input, mut output) = (0, 0);
                let ok = GetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), &mut input) != 0
                    && GetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), &mut output) != 0;
                Terminal(ok.then_some((input, output)))
            }
        }

        pub fn is_one(&self) -> bool {
            self.0.is_some()
        }

        pub fn restore(&self) {
            if let Some((input, output)) = self.0 {
                unsafe {
                    SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), input);
                    SetConsoleMode(
                        GetStdHandle(STD_OUTPUT_HANDLE),
                        output | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
                    );
                }
            }
        }
    }

    unsafe extern "system" fn on_ctrl(event: u32) -> i32 {
        (event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT) as i32
    }

    /// Ctrl+C belongs to claude. A handler, unlike ignoring it, is not inherited by the child.
    pub fn leave_ctrl_c_to_child() {
        unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
    }

    /// Children with pipes of their own must not hold ours open too: whoever reads ours would wait for them.
    pub fn keep_output() {
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
        }
    }

    /// Starts a program that stays when the terminal is closed.
    pub fn spawn_apart(command: &mut std::process::Command) -> io::Result<Child> {
        use std::os::windows::process::CommandExt;
        keep_output();
        let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        // Some terminals end everything that was started in them, unless it may leave.
        let free = command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn();
        free.or_else(|_| command.creation_flags(flags).spawn())
    }

    /// Whoever started this program may be gone: what it prints from now on goes nowhere.
    pub fn silence() {
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            unsafe {
                let old = GetStdHandle(which);
                SetStdHandle(which, std::ptr::null_mut());
                CloseHandle(old);
            }
        }
    }

    /// The IPv4 addresses of this computer, with the length of their network part.
    pub fn networks() -> Vec<(std::net::Ipv4Addr, u8)> {
        use windows_sys::Win32::{
            NetworkManagement::IpHelper::{
                GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
                GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
            },
            Networking::WinSock::{AF_INET, SOCKADDR_IN},
        };
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut out = Vec::new();
        let mut size = 32 * 1024u32;
        // It says how much room it needs, which can grow in between.
        for _ in 0..4 {
            // Of u64, for the alignment.
            let mut room = vec![0u64; size as usize / 8 + 1];
            let first = room.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
            let result =
                unsafe { GetAdaptersAddresses(AF_INET.into(), flags, std::ptr::null(), first, &mut size) };
            if result == windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW {
                continue;
            }
            if result != 0 {
                break;
            }
            let mut adapter = first.cast_const();
            while let Some(a) = unsafe { adapter.as_ref() } {
                let mut address = a.FirstUnicastAddress.cast_const();
                while let Some(u) = unsafe { address.as_ref() } {
                    let socket = u.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                    if let Some(s) = unsafe { socket.as_ref() }.filter(|s| s.sin_family == AF_INET) {
                        let ip = u32::from_be(unsafe { s.sin_addr.S_un.S_addr });
                        out.push((ip.into(), u.OnLinkPrefixLength));
                    }
                    address = u.Next;
                }
                adapter = a.Next;
            }
            break;
        }
        out
    }

    /// Bytes that nobody can guess.
    pub fn random() -> io::Result<[u8; 32]> {
        let mut bytes = [0; 32];
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        match status {
            0 => Ok(bytes),
            _ => Err(io::Error::other("Windows gave no random numbers")),
        }
    }

    fn console(name: &str) -> Option<std::fs::File> {
        std::fs::OpenOptions::new().read(true).write(true).open(name).ok()
    }

    /// Leaves the terminal of this program for the one of another.
    pub fn join_terminal(pid: u32) -> bool {
        unsafe {
            FreeConsole();
            AttachConsole(pid) != 0 && SetConsoleCtrlHandler(Some(on_ctrl), 1) != 0
        }
    }

    /// What the terminal shows where the cursor is.
    pub fn screen() -> Option<Screen> {
        let out = console("CONOUT$")?;
        let out = out.as_raw_handle();
        unsafe {
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            if GetConsoleScreenBufferInfo(out, &mut info) == 0 {
                return None;
            }
            let at = info.dwCursorPosition;
            let line = |y: i16| {
                let mut text = vec![0u16; info.dwSize.X.max(0) as usize];
                let mut read = 0;
                if y >= 0 {
                    let from = COORD { X: 0, Y: y };
                    ReadConsoleOutputCharacterW(out, text.as_mut_ptr(), text.len() as u32, from, &mut read);
                }
                // One per column: halves of a pair do not matter here.
                text[..read as usize]
                    .iter()
                    .map(|&c| char::from_u32(c as u32).unwrap_or('?'))
                    .collect::<Vec<char>>()
            };
            Some(Screen {
                column: at.X.max(0) as usize,
                line: at.Y.max(0) as usize,
                above: line(at.Y - 1).into_iter().collect(),
                row: line(at.Y),
            })
        }
    }

    fn press(keys: impl Iterator<Item = (u16, u16)>) {
        let Some(input) = console("CONIN$") else {
            return;
        };
        let record = |(key, unit): (u16, u16), down: i32| INPUT_RECORD {
            EventType: KEY_EVENT as u16,
            Event: INPUT_RECORD_0 {
                KeyEvent: KEY_EVENT_RECORD {
                    bKeyDown: down,
                    wRepeatCount: 1,
                    wVirtualKeyCode: key,
                    wVirtualScanCode: 0,
                    uChar: KEY_EVENT_RECORD_0 { UnicodeChar: unit },
                    dwControlKeyState: 0,
                },
            },
        };
        let records: Vec<INPUT_RECORD> = keys.flat_map(|k| [record(k, 1), record(k, 0)]).collect();
        for some in records.chunks(2000) {
            let mut written = 0;
            unsafe {
                WriteConsoleInputW(input.as_raw_handle(), some.as_ptr(), some.len() as u32, &mut written)
            };
        }
    }

    pub fn type_text(text: &str) {
        press(text.encode_utf16().map(|unit| (0, unit)));
    }

    pub fn press_enter() {
        press([(13, 13)].into_iter());
    }

    /// Seconds since the keyboard or mouse was last used.
    pub fn input_idle_secs() -> Option<u64> {
        unsafe {
            let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
            (GetLastInputInfo(&mut info) != 0).then(|| GetTickCount().wrapping_sub(info.dwTime) as u64 / 1000)
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::Process;
    use crate::typed::Screen;
    use std::{
        collections::HashMap,
        io,
        mem::MaybeUninit,
        process::{Child, Command, ExitStatus},
        thread::sleep,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    /// When a running process started. With the id it identifies the process across reboots.
    #[cfg(target_os = "linux")]
    pub fn start_time(pid: u32) -> Option<u64> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name is in parentheses and may contain anything.
        let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace();
        if matches!(fields.next()?, "Z" | "X") {
            return None;
        }
        let ticks: u64 = fields.nth(18)?.parse().ok()?;
        // Ticks count from boot, so mix in which boot it is.
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
        let boot = u32::from_str_radix(boot.get(..8).unwrap_or("0"), 16).unwrap_or(0);
        Some((boot as u64) << 32 ^ ticks)
    }

    /// When a process started, in milliseconds since 1970.
    #[cfg(target_os = "linux")]
    pub fn started_ms(pid: u32) -> Option<u64> {
        let ticks = start_time(pid)? as u32 as u64;
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let boot: u64 = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
        let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        Some(boot * 1000 + ticks * 1000 / per_second)
    }

    #[cfg(target_os = "macos")]
    pub fn started_ms(pid: u32) -> Option<u64> {
        start_time(pid).map(|us| us / 1000)
    }

    #[cfg(target_os = "macos")]
    pub fn start_time(pid: u32) -> Option<u64> {
        const ZOMBIE: u32 = 5;
        unsafe {
            let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
            let size = size_of::<libc::proc_bsdinfo>() as i32;
            let read =
                libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size);
            let info = info.assume_init();
            (read == size && info.pbi_status != ZOMBIE)
                .then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
        }
    }

    pub fn processes() -> Vec<Process> {
        let Ok(out) = Command::new("ps").args(["-axo", "pid=,ppid=,args="]).output() else {
            return Vec::new();
        };
        let line = |l: &str| {
            let mut words = l.split_whitespace();
            Some(Process {
                pid: words.next()?.parse().ok()?,
                parent: words.next()?.parse().ok()?,
                name: words.next()?.rsplit('/').next()?.to_string(),
            })
        };
        String::from_utf8_lossy(&out.stdout).lines().filter_map(line).collect()
    }

    /// Whether a shell belongs to a tab, and not to a script or program that waits for it. Terminals start
    /// theirs as the leader of a session or, on macOS, as a login shell.
    pub fn owns_tab(shell: &Process, _: &[Process]) -> bool {
        shell.name.starts_with('-') || unsafe { libc::getsid(shell.pid as i32) } == shell.pid as i32
    }

    /// Tells a shell that its tab is closed.
    pub fn end_shell(pid: u32) {
        signal(pid, libc::SIGHUP);
    }

    fn descendants(root: u32) -> Vec<(u32, u64)> {
        let Ok(out) = Command::new("ps").args(["-axo", "pid=,ppid="]).output() else {
            return Vec::new();
        };
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut n = line.split_whitespace().filter_map(|x| x.parse().ok());
            if let (Some(pid), Some(parent)) = (n.next(), n.next()) {
                children.entry(parent).or_default().push(pid);
            }
        }
        let mut found = Vec::new();
        let mut todo = vec![root];
        while let Some(pid) = todo.pop() {
            for &child in children.get(&pid).into_iter().flatten() {
                todo.push(child);
                if let Some(start) = start_time(child) {
                    found.push((child, start));
                }
            }
        }
        found
    }

    fn signal(pid: u32, signal: i32) {
        unsafe { libc::kill(pid as i32, signal) };
    }

    pub struct Tree;

    impl Tree {
        pub fn new(_: &Child) -> Tree {
            Tree
        }

        /// Elsewhere whoever ends this program ends its process group.
        pub fn tie(&self, _: bool) {}

        /// Asks claude to stop, then ends whatever it left running.
        pub fn stop(&self, child: &mut Child) -> io::Result<ExitStatus> {
            let mut rest = descendants(child.id());
            signal(child.id(), libc::SIGTERM);
            let start = Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    child.kill()?;
                    break child.wait()?;
                }
                sleep(Duration::from_millis(30));
            };
            for (round, kind) in [libc::SIGTERM, libc::SIGKILL].into_iter().enumerate() {
                rest.retain(|&(pid, started)| start_time(pid) == Some(started));
                if rest.is_empty() {
                    break;
                }
                for &(pid, _) in &rest {
                    signal(pid, kind);
                }
                sleep(Duration::from_millis(if round == 0 { 500 } else { 50 }));
            }
            Ok(status)
        }
    }

    pub struct Terminal(Option<libc::termios>);

    impl Terminal {
        pub fn save() -> Terminal {
            unsafe {
                let mut modes = MaybeUninit::uninit();
                Terminal((libc::tcgetattr(0, modes.as_mut_ptr()) == 0).then(|| modes.assume_init()))
            }
        }

        pub fn is_one(&self) -> bool {
            self.0.is_some()
        }

        pub fn restore(&self) {
            if let Some(modes) = &self.0 {
                unsafe { libc::tcsetattr(0, libc::TCSANOW, modes) };
            }
        }
    }

    extern "C" fn nothing(_: libc::c_int) {}

    /// Ctrl+C belongs to claude. A handler, unlike ignoring it, is not inherited by the child.
    pub fn leave_ctrl_c_to_child() {
        let handler = nothing as extern "C" fn(libc::c_int) as libc::sighandler_t;
        unsafe {
            libc::signal(libc::SIGINT, handler);
            libc::signal(libc::SIGQUIT, handler);
        }
    }

    /// Children with pipes of their own replace ours here.
    pub fn keep_output() {}

    /// Starts a program that stays when the terminal is closed.
    pub fn spawn_apart(command: &mut std::process::Command) -> io::Result<Child> {
        use std::os::unix::process::CommandExt;
        let apart = || match unsafe { libc::setsid() } {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        };
        unsafe { command.pre_exec(apart) }.spawn()
    }

    /// Whoever started this program may be gone: what it prints from now on goes nowhere.
    pub fn silence() {
        unsafe {
            let nowhere = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
            if nowhere >= 0 {
                libc::dup2(nowhere, 1);
                libc::dup2(nowhere, 2);
            }
        }
    }

    /// The IPv4 addresses of this computer, with the length of their network part.
    pub fn networks() -> Vec<(std::net::Ipv4Addr, u8)> {
        let mut out = Vec::new();
        let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
        unsafe {
            if libc::getifaddrs(&mut first) != 0 {
                return out;
            }
            let of = |a: *mut libc::sockaddr| -> Option<u32> {
                let known = !a.is_null() && i32::from((*a).sa_family) == libc::AF_INET;
                known.then(|| u32::from_be((*a.cast::<libc::sockaddr_in>()).sin_addr.s_addr))
            };
            let mut at = first;
            while !at.is_null() {
                if let (Some(ip), Some(mask)) = (of((*at).ifa_addr), of((*at).ifa_netmask)) {
                    out.push((ip.into(), mask.leading_ones() as u8));
                }
                at = (*at).ifa_next;
            }
            libc::freeifaddrs(first);
        }
        out
    }

    /// Bytes that nobody can guess.
    pub fn random() -> io::Result<[u8; 32]> {
        let mut bytes = [0; 32];
        io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)?;
        Ok(bytes)
    }

    // A program may not type in a terminal here: Linux and macOS have closed or restricted the way to do it.
    pub fn join_terminal(_: u32) -> bool {
        false
    }

    pub fn screen() -> Option<Screen> {
        None
    }

    pub fn type_text(_: &str) {}

    pub fn press_enter() {}

    /// Seconds since something was typed in this terminal.
    pub fn input_idle_secs() -> Option<u64> {
        unsafe {
            let mut stat = MaybeUninit::<libc::stat>::uninit();
            if libc::isatty(0) == 0 || libc::fstat(0, stat.as_mut_ptr()) != 0 {
                return None;
            }
            let read = stat.assume_init().st_atime as u64;
            let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
            Some(now.saturating_sub(read))
        }
    }
}
