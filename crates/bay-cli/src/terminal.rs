mod screen;
mod title;
use crate::Result;
use crossterm::terminal as tty;
pub(crate) use screen::Screen;
use std::{
    fs::File,
    io::{self, IsTerminal, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command},
    time::{Duration, Instant},
};

fn size((cols, rows): (u16, u16)) -> libc::winsize {
    libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

pub(crate) fn open(mut command: Command, omp: Option<&std::path::Path>) -> Result<(File, Child)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty writes exactly two owned descriptors. Attach the fresh
    // slave only; a host terminal must never be passed to an untrusted shell.
    let (master, slave) = unsafe {
        if libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &size(screen::INITIAL),
        ) != 0
        {
            return Err(io::Error::last_os_error().into());
        }
        (File::from_raw_fd(master), File::from_raw_fd(slave))
    };
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC)?;
    rustix::io::fcntl_setfd(&slave, rustix::io::FdFlags::CLOEXEC)?;
    rustix::fs::fcntl_setfl(&master, rustix::fs::OFlags::NONBLOCK)?;
    command
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    // SAFETY: only session and terminal syscalls run after the fork.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    if let Some(ws) = omp {
        let mut number = 0u32;
        // SAFETY: TIOCGPTN writes one unsigned int for an open PTY master.
        if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTN, &mut number) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        bay_entry::register_terminal(ws, number)?;
    }
    Ok((master, command.spawn()?))
}

pub(crate) fn resize(master: &File, cols: u16, rows: u16) -> Result<()> {
    // SAFETY: a valid PTY and a winsize for the duration of ioctl.
    if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size((cols, rows))) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

pub(crate) fn ready(first: RawFd, second: RawFd, millis: i32) -> Result<(bool, bool)> {
    let item = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut fds = [item(first), item(second)];
    wait(&mut fds, millis)?;
    Ok((fds[0].revents != 0, fds[1].revents != 0))
}

pub(crate) fn wait(fds: &mut [libc::pollfd], millis: i32) -> Result<()> {
    // SAFETY: poll writes only revents in the supplied initialized slice.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
    if n < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    Ok(())
}

/// All recipients of one pump share a single wait allowance. A stalled
/// viewer must not multiply the supervisor's Stop latency by the fan-out.
#[derive(Default)]
pub(crate) struct Delivery {
    deadline: Option<Instant>,
}

impl Delivery {
    fn send(&mut self, stream: &UnixStream, mut data: &[u8]) -> bool {
        use rustix::net::{SendFlags, send};
        while !data.is_empty() {
            match send(stream, data, SendFlags::DONTWAIT | SendFlags::NOSIGNAL) {
                Ok(0) => return false,
                Ok(n) => {
                    data = &data[n..];
                    continue;
                }
                Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => (),
                Err(_) => return false,
            }
            let end = *self
                .deadline
                .get_or_insert_with(|| Instant::now() + Duration::from_millis(250));
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let mut fd = libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            if wait(
                std::slice::from_mut(&mut fd),
                remaining.as_millis().max(1) as i32,
            )
            .is_err()
            {
                return false;
            }
        }
        true
    }
}

/// Yield even on continuous short reads. Don't retire an exited child
/// until the PTY's final output has been read.
pub(crate) fn pump(
    master: &mut File,
    screen: &mut Screen,
    writer: &mut Option<UnixStream>,
    mut viewers: Option<&mut Vec<UnixStream>>,
    delivery: &mut Delivery,
) -> Result<bool> {
    // In particular, deliver a queued interrupt before a full output
    // buffer can retire its writer. Never take input from a viewer.
    if let Some(stream) = writer {
        if ready(stream.as_raw_fd(), -1, 0)?.0 && forward(stream, master, screen).is_err() {
            *writer = None;
        }
    }
    let mut buf = [0; 8192];
    let mut drained = false;
    for _ in 0..16 {
        match master.read(&mut buf) {
            Ok(0) => {
                drained = true;
                break;
            }
            Ok(n) => {
                screen.process(&buf[..n]);
                if let Some(stream) = writer {
                    if !delivery.send(stream, &buf[..n]) {
                        // A resize or preceding keystroke may have queued
                        // ahead of Ctrl-C, even during the delivery wait.
                        // This lease is retiring: never wait for a partial frame.
                        if stream.set_nonblocking(true).is_ok() {
                            let _ = drain_input(stream, master, screen);
                        }
                        *writer = None;
                    }
                }
                if let Some(watchers) = &mut viewers {
                    watchers.retain(|s| delivery.send(s, &buf[..n]));
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.raw_os_error() == Some(libc::EIO) =>
            {
                drained = true;
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(drained)
}

#[test]
fn queued_interrupt_precedes_eviction_even_after_a_stalled_viewer() {
    use std::os::fd::OwnedFd;
    let (reader, _blocked) = UnixStream::pair().unwrap();
    let (server, mut client) = UnixStream::pair().unwrap();
    for s in [&reader, &server] {
        rustix::net::sockopt::set_socket_send_buffer_size(s, 12288).unwrap();
    }
    let mut delivery = Delivery::default();
    let output = [b'x'; 32768];
    assert!(!delivery.send(&reader, &output));
    let (pty, mut job) = UnixStream::pair().unwrap();
    pty.set_nonblocking(true).unwrap();
    job.set_nonblocking(true).unwrap();
    job.write_all(&output).unwrap();
    let mut master = File::from(OwnedFd::from(pty));
    client
        .write_all(&[1, 0, 0, 0, 1, b'x', 1, 0, 0, 0, 1, 3, 1, 0, 0, 0, 2, b'y'])
        .unwrap();
    let mut writer = Some(server);
    pump(
        &mut master,
        &mut Screen::default(),
        &mut writer,
        None,
        &mut delivery,
    )
    .unwrap();
    assert!(writer.is_none());
    let mut interrupt = [0; 2];
    job.read_exact(&mut interrupt).unwrap();
    assert_eq!(interrupt, [b'x', 3]);
    assert_eq!(
        job.read(&mut interrupt).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let mut received = Vec::new();
    client.read_to_end(&mut received).unwrap();
    assert!((16384..output.len()).contains(&received.len()));
}

struct Raw;
impl Drop for Raw {
    fn drop(&mut self) {
        // A disappearing PTY can leave a partial string, alternate screen,
        // hidden cursor or mouse reporting active in the operator terminal.
        let mut output = io::stdout().lock();
        let _ = output.write_all(b"\x18\x1b[?2026l\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1006l\x1b[?2004l\x1b[?1l\x1b[?25h\x1b[0m");
        let _ = output.write_all(b"\x1b[23;2t");
        let _ = output.flush();
        let _ = tty::disable_raw_mode();
    }
}

pub(crate) fn attach(
    mut stream: UnixStream,
    watch: bool,
    ws: &std::path::Path,
    lease: uuid::Uuid,
    on_detach: bool,
    label: String,
) -> Result<()> {
    require!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "attachment requires a terminal"
    );
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    eprintln!(
        "Bay · {} · Ctrl-] to detach",
        if watch { "watching" } else { "attached" }
    );
    tty::enable_raw_mode()?;
    let _raw = Raw;
    let mut last = (0, 0);
    let mut buf = [0; 8192];
    let mut input = io::stdin().lock();
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut title = title::Title::new(label);
    output.write_all(b"\x1b[22;2t")?;
    title.set(&mut output)?;
    output.flush()?;
    loop {
        if !watch {
            let now = tty::size()?;
            if now != last && now.0 != 0 && now.1 != 0 {
                let (x, y) = (now.0.to_be_bytes(), now.1.to_be_bytes());
                stream.write_all(&[0, x[0], x[1], y[0], y[1]])?;
                last = now;
            }
        }
        let (tty_ready, socket_ready) = ready(input.as_raw_fd(), stream.as_raw_fd(), 250)?;
        if socket_ready {
            let n = stream.read(&mut buf)?;
            if n == 0 {
                break;
            }
            title.forward(&buf[..n], &mut output)?;
            output.flush()?;
        }
        if tty_ready {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let len = buf[..n].iter().position(|b| *b == 0x1d).unwrap_or(n);
            if !watch && len != 0 {
                stream.write_all(&[1])?;
                stream.write_all(&(len as u32).to_be_bytes())?;
                stream.write_all(&buf[..len])?;
            }
            if len != n && (watch || crate::clients::leave(ws, lease, on_detach)?) {
                break;
            }
        }
    }
    Ok(())
}

// Detach is authorized over a different socket. Consume all earlier frames
// before releasing this lease, but never let a producer monopolize the loop.
pub(crate) fn drain_input(
    stream: &mut UnixStream,
    master: &mut File,
    screen: &mut Screen,
) -> Result<()> {
    for _ in 0..128 {
        if !ready(stream.as_raw_fd(), -1, 0)?.0 {
            return Ok(());
        }
        forward(stream, master, screen)?;
    }
    require!(
        !ready(stream.as_raw_fd(), -1, 0)?.0,
        "Input still queued; retry detach"
    );
    Ok(())
}

pub(crate) fn forward(
    stream: &mut UnixStream,
    master: &mut File,
    screen: &mut Screen,
) -> Result<()> {
    let mut header = [0; 5];
    stream.read_exact(&mut header)?;
    let [op, a, b, c, d] = header;
    if op == 0 {
        let (cols, rows) = (u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]));
        screen.resize(cols, rows)?;
        return resize(master, cols, rows);
    }
    let n = u32::from_be_bytes([a, b, c, d]) as usize;
    require!(op == 1 && n <= 8192, "bad terminal frame");
    let mut buf = [0; 8192];
    stream.read_exact(&mut buf[..n])?;
    master.write_all(&buf[..n])?;
    Ok(())
}
