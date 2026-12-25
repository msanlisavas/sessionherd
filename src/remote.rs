//! `sherd share` and `sherd connect`: the page of this computer on another one in the same network.
//!
//! Only somebody with the key gets in. The key never travels: both sides prove that they have it with the Noise
//! protocol (NNpsk0), which also encrypts everything and changes its keys with every connection. The other
//! computer runs sherd too, because a browser alone could be shown a forged page that asks for the key.
use crate::{bulk, keys, paths, sys, update, vault, web};
use serde::{Deserialize, Serialize};
use serde_json::json;
use snow::{Builder, HandshakeState, StatelessTransportState};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, ErrorKind, IsTerminal, Read, Write},
    net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, PoisonError,
    },
    thread::{self, sleep},
    time::{Duration, Instant},
};

const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
/// Part of every handshake, so that another version of this protocol is not taken for it.
const PROLOGUE: &[u8] = b"sherd share 1";
const PORT: u16 = 47437;
/// The name of the key among the saved ones.
const KEY: &str = "sherd/share";
/// No letters that look like digits.
const DIGITS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const KEY_LENGTH: usize = 32;
/// Everything before somebody has proved to have the key.
const HANDSHAKE: Duration = Duration::from_secs(5);
const HANDSHAKE_LIMIT: usize = 256;
/// Unproved connections at once, in total and from one computer.
const STRANGERS: usize = 32;
const STRANGERS_FROM_ONE: usize = 8;
const CONNECTIONS: usize = 60;
const QUIET: Duration = Duration::from_secs(5);
/// Longer than this without a sign of life, and the other computer is gone.
const GONE: Duration = Duration::from_secs(20);
const PIECE: usize = 16 * 1024;
const TAG: usize = 16;
const READY: &str = "ready";
const LOG_LIMIT: u64 = 200_000;

// ---- The key ----

/// 160 random bits, in groups of four that can be typed.
fn new_key() -> io::Result<String> {
    let random = sys::random()?;
    let digits: Vec<u8> = random.iter().map(|b| DIGITS[(b & 31) as usize]).collect();
    Ok(digits.chunks(4).map(|g| String::from_utf8_lossy(g).into_owned()).collect::<Vec<_>>().join("-"))
}

/// The key as people type it: any case, with or without dashes.
fn secret(text: &str) -> Option<[u8; KEY_LENGTH]> {
    let digits =
        text.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        });
    let bytes: Vec<u8> = digits.map(|c| u8::try_from(c).unwrap_or(0)).collect();
    bytes.iter().all(|b| DIGITS.contains(b)).then(|| bytes.try_into().ok())?
}

// ---- The tunnel ----

fn broken(e: snow::Error) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, e.to_string())
}

/// However slowly the other side sends, it is over at `end`.
fn read_by(stream: &TcpStream, buffer: &mut [u8], end: Instant) -> io::Result<()> {
    let mut at = 0;
    while at < buffer.len() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
        match (&*stream).read(&mut buffer[at..]) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => at += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_frame(stream: &TcpStream, limit: usize, end: Instant) -> io::Result<Vec<u8>> {
    let mut length = [0; 2];
    read_by(stream, &mut length, end)?;
    let length = u16::from_be_bytes(length) as usize;
    if length > limit {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut frame = vec![0; length];
    read_by(stream, &mut frame, end)?;
    Ok(frame)
}

fn write_frame(mut stream: &TcpStream, frame: &[u8]) -> io::Result<()> {
    let mut all = (frame.len() as u16).to_be_bytes().to_vec();
    all.extend_from_slice(frame);
    stream.write_all(&all)
}

/// A connection whose other side has the same key.
struct Tunnel {
    stream: TcpStream,
    state: StatelessTransportState,
    sent: u64,
    received: u64,
}

fn builder(key: &[u8; KEY_LENGTH]) -> Result<Builder<'_>, snow::Error> {
    Builder::new(PATTERN.parse()?).prologue(PROLOGUE)?.psk(0, key)
}

impl Tunnel {
    fn new(stream: TcpStream, hands: HandshakeState) -> io::Result<Tunnel> {
        let state = hands.into_stateless_transport_mode().map_err(broken)?;
        Ok(Tunnel { stream, state, sent: 0, received: 0 })
    }

    fn call(address: SocketAddr, key: &[u8; KEY_LENGTH]) -> io::Result<Tunnel> {
        let stream = TcpStream::connect_timeout(&address, HANDSHAKE)?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(GONE))?;
        let mut hands = builder(key).and_then(|b| b.build_initiator()).map_err(broken)?;
        let mut buffer = [0; HANDSHAKE_LIMIT];
        let n = hands.write_message(&[], &mut buffer).map_err(broken)?;
        write_frame(&stream, &buffer[..n])?;
        let answer = read_frame(&stream, HANDSHAKE_LIMIT, Instant::now() + HANDSHAKE)?;
        hands.read_message(&answer, &mut buffer).map_err(broken)?;
        Tunnel::new(stream, hands)
    }

    /// The first message can be a recording of an older one. Only what comes after it proves the key.
    fn answer(stream: TcpStream, key: &[u8; KEY_LENGTH], end: Instant) -> io::Result<Tunnel> {
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(HANDSHAKE))?;
        let mut hands = builder(key).and_then(|b| b.build_responder()).map_err(broken)?;
        let mut buffer = [0; HANDSHAKE_LIMIT];
        let hello = read_frame(&stream, HANDSHAKE_LIMIT, end)?;
        hands.read_message(&hello, &mut buffer).map_err(broken)?;
        let n = hands.write_message(&[], &mut buffer).map_err(broken)?;
        write_frame(&stream, &buffer[..n])?;
        Tunnel::new(stream, hands)
    }

    fn send(&mut self, text: &[u8]) -> io::Result<()> {
        send(&self.stream, &self.state, &mut self.sent, text)
    }

    fn receive(&mut self, end: Instant) -> io::Result<Vec<u8>> {
        receive(&self.stream, &self.state, &mut self.received, end)
    }

    /// Passes everything on in both directions until one side is done.
    fn join(self, near: TcpStream) -> io::Result<()> {
        let Tunnel { stream, state, mut sent, mut received } = self;
        stream.set_write_timeout(Some(GONE))?;
        near.set_write_timeout(Some(GONE))?;
        near.set_read_timeout(Some(QUIET))?;
        near.set_nodelay(true)?;
        let close = || {
            let _ = stream.shutdown(Shutdown::Both);
            let _ = near.shutdown(Shutdown::Both);
        };
        thread::scope(|s| {
            s.spawn(|| {
                let mut out = || -> io::Result<()> {
                    let mut buffer = [0; PIECE];
                    loop {
                        match (&near).read(&mut buffer) {
                            Ok(0) => return stream.shutdown(Shutdown::Write),
                            Ok(n) => send(&stream, &state, &mut sent, &buffer[..n])?,
                            // An empty message says that this side is still there.
                            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                                send(&stream, &state, &mut sent, &[])?
                            }
                            Err(e) if e.kind() == ErrorKind::Interrupted => {}
                            Err(e) => return Err(e),
                        }
                    }
                };
                if out().is_err() {
                    close();
                }
            });
            loop {
                match receive(&stream, &state, &mut received, Instant::now() + GONE) {
                    Ok(text) if (&near).write_all(&text).is_ok() => {}
                    // The other side is done, or gone. Answers of one request always end with the connection.
                    _ => break close(),
                }
            }
        });
        Ok(())
    }
}

fn send(stream: &TcpStream, state: &StatelessTransportState, count: &mut u64, text: &[u8]) -> io::Result<()> {
    let mut frame = vec![0; text.len() + TAG];
    let n = state.write_message(*count, text, &mut frame).map_err(broken)?;
    *count += 1;
    write_frame(stream, &frame[..n])
}

fn receive(
    stream: &TcpStream,
    state: &StatelessTransportState,
    count: &mut u64,
    end: Instant,
) -> io::Result<Vec<u8>> {
    let frame = read_frame(stream, PIECE + TAG, end)?;
    let mut text = vec![0; frame.len()];
    let n = state.read_message(*count, &frame, &mut text).map_err(broken)?;
    *count += 1;
    text.truncate(n);
    Ok(text)
}

// ---- The computer with the sessions ----

/// The shared page that runs now.
#[derive(Serialize, Deserialize, PartialEq, Clone)]
struct Running {
    pid: u32,
    start: u64,
    port: u16,
    /// Of the sherd that runs it. Before 0.6.1 it did not say.
    #[serde(default)]
    version: String,
}

fn state_file() -> PathBuf {
    paths::state().join("share.json")
}

fn running() -> Option<Running> {
    paths::read_json::<Running>(&state_file()).filter(|r| sys::start_time(r.pid) == Some(r.start))
}

fn log_file() -> PathBuf {
    paths::state().join("share.log")
}

fn log(from: IpAddr, what: &str) {
    let path = log_file();
    if fs::metadata(&path).is_ok_and(|m| m.len() > LOG_LIMIT) {
        let _ = fs::rename(&path, path.with_extension("log.old"));
    }
    let line = json!({"at": paths::now_ms(), "from": from.to_string(), "what": what});
    if let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn same_net(a: Ipv4Addr, b: Ipv4Addr, prefix: u8) -> bool {
    let mask = u32::MAX.checked_shl(32 - u32::from(prefix.min(32))).unwrap_or(0);
    prefix > 0 && u32::from(a) & mask == u32::from(b) & mask
}

/// Whether both ends are in the same private network. `own` are the addresses of this computer.
fn is_near(peer: IpAddr, here: IpAddr, own: &[(Ipv4Addr, u8)]) -> bool {
    let (IpAddr::V4(peer), IpAddr::V4(here)) = (peer, here) else { return false };
    if peer.is_loopback() && here.is_loopback() {
        return true;
    }
    let private = |a: Ipv4Addr| a.is_private() || a.is_link_local();
    private(peer)
        && private(here)
        && own.iter().any(|(a, prefix)| *a == here && same_net(peer, here, *prefix))
}

/// The address other computers in the network reach this one at. Nothing is sent for it.
fn own_address() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(a) if a.is_private() => Some(a),
        _ => sys::networks().into_iter().map(|(a, _)| a).find(|a| a.is_private()),
    }
}

/// Holds the place of a connection that has not proved anything yet.
struct Stranger<'a>(&'a Mutex<Vec<IpAddr>>, IpAddr);

impl<'a> Stranger<'a> {
    fn new(all: &'a Mutex<Vec<IpAddr>>, from: IpAddr) -> Option<Self> {
        let mut list = all.lock().unwrap_or_else(PoisonError::into_inner);
        let same = list.iter().filter(|a| **a == from).count();
        if list.len() >= STRANGERS || same >= STRANGERS_FROM_ONE {
            return None;
        }
        list.push(from);
        Some(Stranger(all, from))
    }
}

impl Drop for Stranger<'_> {
    fn drop(&mut self) {
        let mut list = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = list.iter().position(|a| *a == self.1) {
            list.swap_remove(i);
        }
    }
}

/// The shared page itself. Ends when `share.json` no longer names it.
fn serve() -> Result<i32, String> {
    let text = vault::get(KEY)?.ok_or("there is no key yet")?.value;
    let key = secret(&text).ok_or("the saved key is damaged. Use: sherd share new-key")?;
    let port = paths::secs("SESSIONHERD_SHARE_PORT", PORT.into()) as u16;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).map_err(|e| {
        format!("port {port} cannot be used: {e}. Choose another with SESSIONHERD_SHARE_PORT")
    })?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let page = web::shared().map_err(|e| e.to_string())?;
    let pid = std::process::id();
    let me =
        Running { pid, start: sys::start_time(pid).unwrap_or_default(), port, version: update::HERE.into() };
    paths::write_json(&state_file(), &me).map_err(|e| e.to_string())?;
    println!("{READY}");
    let _ = io::stdout().flush();
    sys::silence();

    let strangers: &'static Mutex<Vec<IpAddr>> = Box::leak(Box::default());
    let friends: &'static AtomicUsize = Box::leak(Box::default());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                sleep(Duration::from_millis(50));
                continue;
            };
            let (Ok(peer), Ok(here)) = (stream.peer_addr(), stream.local_addr()) else { continue };
            let from = peer.ip();
            // Read each time, because a laptop changes its network.
            if !is_near(from, here.ip(), &sys::networks()) {
                continue;
            }
            let Some(stranger) = Stranger::new(strangers, from) else { continue };
            thread::spawn(move || {
                let end = Instant::now() + HANDSHAKE;
                let proved = Tunnel::answer(stream, &key, end).and_then(|mut t| Ok((t.receive(end)?, t)));
                drop(stranger);
                let (wish, mut tunnel) = match proved {
                    Ok(all) => all,
                    // Whoever only looks whether the port is open is not worth a line.
                    Err(e) if e.kind() == ErrorKind::InvalidData => return log(from, "refused: wrong key"),
                    Err(_) => return,
                };
                match wish.as_slice() {
                    b"enter" => {
                        if let Ok(code) = page.new_code() {
                            log(from, "opened the page");
                            let _ = tunnel.send(code.as_bytes());
                        }
                    }
                    b"pass" if friends.fetch_add(1, Ordering::Relaxed) < CONNECTIONS => {
                        if let Ok(near) = TcpStream::connect((Ipv4Addr::LOCALHOST, page.port())) {
                            let _ = tunnel.join(near);
                        }
                        friends.fetch_sub(1, Ordering::Relaxed);
                    }
                    b"pass" => drop(friends.fetch_sub(1, Ordering::Relaxed)),
                    _ => {}
                }
            });
        }
    });
    while paths::read_json::<Running>(&state_file()).is_some_and(|r| r == me) {
        sleep(Duration::from_millis(400));
    }
    // Ends every connection with it.
    Ok(0)
}

pub fn is_shared() -> bool {
    running().is_some()
}

fn stop() -> bool {
    let Some(old) = running() else { return false };
    let _ = fs::remove_file(state_file());
    let end = Instant::now() + Duration::from_secs(5);
    while sys::start_time(old.pid) == Some(old.start) && Instant::now() < end {
        sleep(Duration::from_millis(50));
    }
    true
}

fn start() -> Result<Running, String> {
    let mut command = Command::new(env::current_exe().map_err(|e| e.to_string())?);
    command.args(["share", "--background"]);
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut server = sys::spawn_apart(&mut command).map_err(|e| e.to_string())?;
    let mut said = String::new();
    for line in server.stdout.take().into_iter().flat_map(|out| BufReader::new(out).lines()).flatten() {
        if line == READY {
            return running().ok_or_else(|| "it ended right away".into());
        }
        said = line;
    }
    Err(if said.is_empty() { "the shared page could not be started".into() } else { said })
}

/// Lets computers of the same network in, and nobody else. Windows asks the person for permission.
#[cfg(windows)]
fn open_firewall(port: u16) {
    const RULE: &str = "sherd share";
    if cfg!(debug_assertions) {
        return;
    }
    let run = |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        command.args(args).stdin(Stdio::null()).stderr(Stdio::null()).output()
    };
    let known =
        run("netsh", &["advfirewall", "firewall", "show", "rule", &format!("name={RULE}"), "verbose"]);
    let me = env::current_exe().unwrap_or_default().to_string_lossy().into_owned();
    let fits = |o: std::process::Output| {
        let text = String::from_utf8_lossy(&o.stdout).to_lowercase();
        // netsh garbles other letters in a path.
        let path = !me.is_ascii() || text.contains(&me.to_lowercase());
        o.status.success() && text.contains(&port.to_string()) && path
    };
    if !known.is_ok_and(fits) {
        println!("Windows asks whether sherd may accept connections from your own network. Without it, nobody gets in.");
        let rule = format!(
            "advfirewall firewall add rule name=\"{RULE}\" dir=in action=allow protocol=TCP localport={port} program=\"{me}\" remoteip=localsubnet profile=private,domain"
        );
        let script = format!(
            "$p = Start-Process \"$env:SystemRoot\\System32\\netsh.exe\" -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList '{}'; exit $p.ExitCode",
            rule.replace('\'', "''")
        );
        if !run("powershell", &["-NoProfile", "-Command", &script]).is_ok_and(|o| o.status.success()) {
            println!("  ! That was not allowed, so other computers may not get through. Run this again to be asked again.");
        }
    }
    let kind = run("powershell", &["-NoProfile", "-Command", "(Get-NetConnectionProfile).NetworkCategory"]);
    let kind = kind.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    if kind.contains("Public") && !kind.contains("Private") && !kind.contains("Domain") {
        println!(
            "  ! Windows treats this network as public and blocks connections. If it is your own, choose"
        );
        println!("    Settings, Network & internet, properties of the network, Private network.");
    }
}

#[cfg(not(windows))]
fn open_firewall(_: u16) {}

/// The key opens everything a person can do here. A session must not hand it out.
fn only_a_person() -> Result<(), String> {
    if env::var_os("CLAUDECODE").is_some() && !cfg!(debug_assertions) {
        return Err("only a person can do this, in a terminal of their own".into());
    }
    Ok(())
}

fn save_new_key() -> Result<(), String> {
    keys::save(KEY, &new_key().map_err(|e| e.to_string())?, None, None).map(drop)
}

fn show(r: &Running) -> Result<(), String> {
    let address = own_address().map_or("<address of this computer>".into(), |a| a.to_string());
    let address = if r.port == PORT { address } else { format!("{address}:{}", r.port) };
    println!("\nThis computer is shared with your network, until it restarts or you use: sherd share off\n");
    println!("On the other computer, with sherd installed:\n\n  sherd connect {address}\n");
    println!("It asks for this key:\n\n  {}\n", vault::get(KEY)?.map(|k| k.value).unwrap_or_default());
    println!("Whoever has the key can do everything here that you can, so give it to nobody.");
    println!("If somebody saw it: sherd share new-key");
    let text = fs::read_to_string(log_file()).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    if !lines.is_empty() {
        println!("\nLast connections:");
    }
    for line in &lines[lines.len().saturating_sub(5)..] {
        let l: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
        let of = |f: &str| paths::clean(l[f].as_str().unwrap_or_default());
        println!("{:>8}  {}  {}", bulk::age(l["at"].as_u64().unwrap_or(0)), of("from"), of("what"));
    }
    Ok(())
}

pub fn share(args: &[String]) -> Result<i32, String> {
    only_a_person()?;
    let word = args.first().map(String::as_str);
    match word {
        Some("--background") => {
            return serve().or_else(|e| {
                println!("{e}");
                Ok(1)
            })
        }
        Some("off") => {
            println!(
                "{}",
                if stop() { "No longer shared. Every connection was closed." } else { "It was not shared." }
            );
            return Ok(0);
        }
        Some("new-key") => {
            stop();
            save_new_key()?;
            println!("The old key no longer works, and every connection was closed.");
        }
        None => {}
        Some(_) => return Err("use: sherd share, sherd share off or sherd share new-key".into()),
    }
    if vault::get(KEY)?.is_none() {
        // A page that still runs with a key that was deleted.
        stop();
        save_new_key()?;
    }
    if running().is_some_and(|r| r.version != update::HERE) {
        stop();
        println!("It was still shared by another version of sherd. That one was ended, so connect again.");
    }
    let now = match running() {
        Some(r) => r,
        None => {
            open_firewall(paths::secs("SESSIONHERD_SHARE_PORT", PORT.into()) as u16);
            start()?
        }
    };
    show(&now)?;
    Ok(0)
}

// ---- The other computer ----

fn address_of(text: &str) -> Result<SocketAddr, String> {
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| format!("{port} is no port"))?),
        None => (text, PORT),
    };
    let found = (host, port).to_socket_addrs().map_err(|e| format!("{}: {e}", paths::clean(host)))?;
    found.into_iter().find(SocketAddr::is_ipv4).ok_or_else(|| format!("{} was not found", paths::clean(host)))
}

fn ask_key(address: &str) -> Result<String, String> {
    if io::stdin().is_terminal() {
        return keys::ask_hidden(&format!("\n  The key of {address}, which sherd share shows there:\n\n"))
            .ok_or_else(|| "nothing was typed".into());
    }
    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(line)
}

pub fn connect(args: &[String]) -> Result<i32, String> {
    only_a_person()?;
    if let [flag, address] = args {
        if flag == "--background" {
            return stay(address);
        }
    }
    let (flags, words): (Vec<&String>, Vec<&String>) = args.iter().partition(|a| a.starts_with("--"));
    let has = |flag: &str| flags.iter().any(|f| *f == flag);
    let [text] = words[..] else {
        return Err("use: sherd connect <address>, as sherd share shows it on the other computer".into());
    };
    if let Some(bad) = flags.iter().find(|f| !["--remember", "--forget"].contains(&f.as_str())) {
        return Err(format!("unknown option {bad}"));
    }
    let name = format!("sherd/{}", text.replace(':', "-"));
    if has("--forget") {
        vault::remove(&name)?;
        println!("Forgotten. The next time it asks for the key.");
        return Ok(0);
    }
    let address = address_of(text)?;
    let saved = vault::get(&name)?.map(|k| k.value);
    let typed = match &saved {
        Some(key) => key.clone(),
        None => ask_key(text)?,
    };
    let key = secret(&typed).ok_or("this is no key of sherd share: it has 32 letters and digits")?;
    let code = enter(address, &key).map_err(|e| match e.kind() {
        ErrorKind::ConnectionRefused | ErrorKind::TimedOut | ErrorKind::HostUnreachable => format!(
            "{} does not answer. Is it on, in the same network, and shared with sherd share?",
            paths::clean(text)
        ),
        _ => format!(
            "{} did not let this computer in. The key is wrong, or they are not in the same network{}",
            paths::clean(text),
            if saved.is_some() { ". To type another key: sherd connect --forget" } else { "" }
        ),
    })?;
    if has("--remember") && saved.is_none() {
        keys::save(&name, &typed, None, None)?;
        println!("The key is saved, encrypted by the system.");
    }

    let port = start_near(address, &typed)?;
    let url = format!("http://127.0.0.1:{port}/#{code}");
    if web::open_browser(&url) {
        println!("The sessions of {} are open in your browser.", paths::clean(text));
        println!("You can close this terminal. The connection ends with the page.");
    }
    println!("If no page opens, use this address. It works once:\n\n  {url}\n");
    Ok(0)
}

/// Starts the near end of the tunnel, which goes on without this terminal. Returns its port.
fn start_near(address: SocketAddr, key: &str) -> Result<u16, String> {
    let fail = |e: io::Error| format!("the connection could not be kept: {e}");
    let mut command = Command::new(env::current_exe().map_err(fail)?);
    command.args(["connect", "--background", &address.to_string()]);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut near = sys::spawn_apart(&mut command).map_err(fail)?;
    // Not as an argument, which other programs can read.
    if let Some(mut pipe) = near.stdin.take() {
        writeln!(pipe, "{}", key.trim()).map_err(fail)?;
    }
    let mut said = String::new();
    if let Some(out) = near.stdout.take() {
        BufReader::new(out).read_line(&mut said).map_err(fail)?;
    }
    said.trim().parse().map_err(|_| "the connection could not be kept".into())
}

/// The near end itself. Ends when the page was closed.
fn stay(address: &str) -> Result<i32, String> {
    let address: SocketAddr = address.parse().map_err(|_| "no address")?;
    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    let key = secret(&line).ok_or("no key")?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
    println!("{}", listener.local_addr().map_err(|e| e.to_string())?.port());
    let _ = io::stdout().flush();
    sys::silence();

    // How many connections there are, and since when there are none.
    let open = Arc::new(Mutex::new((0usize, Instant::now() + Duration::from_secs(300))));
    let counted = open.clone();
    thread::spawn(move || {
        for near in listener.incoming().flatten() {
            let open = counted.clone();
            let change = move |by: isize| {
                let mut now = open.lock().unwrap_or_else(PoisonError::into_inner);
                *now = (now.0.saturating_add_signed(by), Instant::now());
            };
            change(1);
            thread::spawn(move || {
                let far = Tunnel::call(address, &key).and_then(|mut t| t.send(b"pass").map(|_| t));
                if let Ok(far) = far {
                    let _ = far.join(near);
                }
                change(-1);
            });
        }
    });
    let patience = Duration::from_secs(paths::secs("SESSIONHERD_UI_SECS", 15));
    loop {
        sleep(Duration::from_millis(500));
        let (count, since) = *open.lock().unwrap_or_else(PoisonError::into_inner);
        if count == 0 && Instant::now().saturating_duration_since(since) > patience {
            return Ok(0);
        }
    }
}

/// Proves the key and gets the code that opens the page once.
fn enter(address: SocketAddr, key: &[u8; KEY_LENGTH]) -> io::Result<String> {
    let mut tunnel = Tunnel::call(address, key).map_err(|e| match e.kind() {
        // It is there and closed the connection without an answer.
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset => io::Error::from(ErrorKind::PermissionDenied),
        _ => e,
    })?;
    tunnel.send(b"enter")?;
    let code = tunnel.receive(Instant::now() + HANDSHAKE)?;
    String::from_utf8(code)
        .ok()
        .filter(|c| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_can_be_typed() {
        let (a, b) = (new_key().unwrap(), new_key().unwrap());
        assert!(a != b && a.len() == 39, "{a}");
        let typed = format!(" {} ", a.to_lowercase().replace('-', "").replace('0', "o").replace('1', "l"));
        assert!(secret(&a).is_some() && secret(&a) == secret(&typed));
        for bad in
            ["", "1234", &a[1..], &(a.clone() + "0"), &a.replace(&a[..1], "ü"), &a.replace(&a[..1], "U")]
        {
            assert!(secret(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_the_same_network_is_near() {
        let ip = |t: &str| t.parse::<IpAddr>().unwrap();
        let own = [(Ipv4Addr::new(192, 168, 1, 10), 24), (Ipv4Addr::new(10, 0, 5, 1), 16)];
        let near = |peer: &str, here: &str| is_near(ip(peer), ip(here), &own);
        assert!(near("192.168.1.77", "192.168.1.10") && near("10.0.200.3", "10.0.5.1"));
        assert!(near("127.0.0.1", "127.0.0.1"));
        for (peer, here) in [
            ("192.168.2.77", "192.168.1.10"),
            ("10.1.0.3", "10.0.5.1"),
            ("10.0.5.7", "192.168.1.10"),
            ("8.8.8.8", "192.168.1.10"),
            ("127.0.0.1", "192.168.1.10"),
            ("192.168.1.77", "192.168.1.99"),
            ("::1", "::1"),
        ] {
            assert!(!near(peer, here), "{peer}");
        }
        let public = [(Ipv4Addr::new(8, 8, 8, 1), 24)];
        assert!(!is_near(ip("8.8.8.8"), ip("8.8.8.1"), &public), "a computer without a router");
        assert!(!same_net(Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(9, 9, 9, 9), 0));
        assert!(sys::networks().iter().all(|(_, prefix)| *prefix <= 32));
    }

    /// Both ends of a connection, with the answer of the side that is called.
    fn pair(mine: [u8; 32], theirs: [u8; 32]) -> (io::Result<Tunnel>, io::Result<Tunnel>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let caller = thread::spawn(move || Tunnel::call(address, &mine));
        let answered = Tunnel::answer(listener.accept().unwrap().0, &theirs, Instant::now() + HANDSHAKE);
        (caller.join().unwrap(), answered)
    }

    #[test]
    fn another_key_gets_nothing() {
        let (caller, answered) = pair([1; 32], [2; 32]);
        assert!(caller.is_err());
        assert_eq!(answered.err().map(|e| e.kind()), Some(ErrorKind::InvalidData));
    }

    #[test]
    fn what_was_changed_or_repeated_on_the_way_is_refused() {
        let end = || Instant::now() + HANDSHAKE;
        let (a, b) = pair([1; 32], [1; 32]);
        let (mut a, mut b) = (a.unwrap(), b.unwrap());
        a.send(b"pass").unwrap();
        assert_eq!(b.receive(end()).unwrap(), b"pass");
        // The same message once more.
        a.sent = 0;
        a.send(b"pass").unwrap();
        assert!(b.receive(end()).is_err());
        let mut frame = [0; 20];
        a.state.write_message(1, b"pass", &mut frame).unwrap();
        assert!(!frame.windows(4).any(|w| w == b"pass"));
        frame[2] ^= 1;
        write_frame(&a.stream, &frame).unwrap();
        assert!(b.receive(end()).is_err());
    }
}
