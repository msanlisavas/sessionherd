//! What differs per operating system: process identity, stopping a process tree, terminal modes, idle time.
pub use imp::*;

#[cfg(windows)]
mod imp {
    use std::{
        io,
        os::windows::io::AsRawHandle,
        process::{Child, ExitStatus},
        ptr::null,
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, SetHandleInformation, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, STILL_ACTIVE,
        },
        Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
        System::{
            Console::*,
            JobObjects::*,
            SystemInformation::GetTickCount,
            Threading::{
                GetExitCodeProcess, GetProcessTimes, OpenProcess, CREATE_BREAKAWAY_FROM_JOB,
                CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, PROCESS_QUERY_LIMITED_INFORMATION,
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

    /// Bytes that nobody can guess.
    pub fn random() -> io::Result<[u8; 32]> {
        let mut bytes = [0; 32];
        io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)?;
        Ok(bytes)
    }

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
