use super::{Run, terminal};
use crate::{
    Error, Result,
    clients::{Pending, Shell},
};
use std::{
    io::Write,
    os::{fd::AsRawFd, unix::net::UnixStream},
    time::{Duration, Instant},
};
use uuid::Uuid;

fn require_writer(current: Option<&UnixStream>, request: &UnixStream) -> Result<()> {
    use rustix::net::sockopt::socket_peercred;
    let attached = current.ok_or_else(|| Error::Refused("terminal is detached".into()))?;
    require!(
        socket_peercred(attached)?.pid == socket_peercred(request)?.pid,
        "only the current writer can decide"
    );
    Ok(())
}

impl Run<'_> {
    pub(super) fn watch(&mut self, s: &mut UnixStream) -> Result<()> {
        require!(
            self.job.is_some() && self.watchers.len() < super::MAX_VIEWERS,
            "terminal unavailable or viewer limit reached"
        );
        writeln!(s, "attached {}", Uuid::new_v4())?;
        self.screen.repaint(s)?;
        self.watchers.push(s.try_clone()?);
        // A replacement viewer can leave the count unchanged between reviews.
        self.admissions += 1;
        Ok(())
    }
    pub(super) fn writer(&mut self, s: &mut UnixStream) -> Result<()> {
        let token = Uuid::new_v4();
        let socket = s.try_clone()?;
        writeln!(s, "attached {token}")?;
        self.screen.repaint(s)?;
        self.writer = Some(socket);
        self.lease = token;
        Ok(())
    }
    pub(super) fn control(&mut self, s: &mut UnixStream, op: &str) -> Result<bool> {
        let (choice, rest) = op
            .split_once(' ')
            .ok_or_else(|| Error::Refused("unknown terminal action".into()))?;
        let (token, answer) = rest.split_once(' ').unwrap_or((rest, ""));
        let id =
            Uuid::parse_str(token).map_err(|_| Error::Refused("invalid client request".into()))?;
        if choice == "attach" {
            let shell = self
                .shells
                .iter_mut()
                .find(|sh| sh.id == id)
                .ok_or_else(|| Error::Refused("no such shell".into()))?;
            require!(shell.stream.is_none(), "shell is already attached");
            if self.cfg.checkpoints.open() {
                self.capture("reattach", None)?;
            }
            let shell = self.shells.iter_mut().find(|sh| sh.id == id).unwrap();
            writeln!(s, "attached {id}")?;
            shell.screen.repaint(s)?;
            shell.stream = Some(s.try_clone()?);
            self.admissions += 1;
            return Ok(false);
        }
        if choice == "leaving" {
            if let Some(shell) = self.shells.iter_mut().find(|sh| sh.id == id) {
                require_writer(shell.stream.as_ref(), s)?;
                terminal::drain_input(
                    shell.stream.as_mut().unwrap(),
                    &mut shell.master,
                    &mut shell.screen,
                )?;
                shell.stream = None;
                writeln!(s, "detach")?;
                return Ok(false);
            }
        }
        require!(
            self.writer.is_some() && self.lease == id,
            "writer changed; reopen the review"
        );
        if matches!(choice, "leaving" | "grant" | "decline" | "end") {
            require_writer(self.writer.as_ref(), s)?;
        }
        match choice {
            "watch" => self.watch(s)?,
            "request" => {
                require!(self.pending.is_none(), "another request is pending");
                let peer = rustix::net::sockopt::socket_peercred(&*s)?;
                self.pending = Some(Pending {
                    id: Uuid::new_v4(),
                    socket: s.try_clone()?,
                    pid: peer.pid.as_raw_nonzero().get() as u32,
                    until: Instant::now() + Duration::from_secs(30),
                });
            }
            "separate" => {
                require!(
                    self.shells.len() < super::MAX_SHELLS,
                    "extra shell limit reached"
                );
                super::require_routes(&self.cfg, self.broker.as_ref())?;
                if self.cfg.checkpoints.open() {
                    self.capture("open", None)?;
                }
                let (master, child) =
                    self.spawn_terminal("shell", &["/bin/bash".into(), "-i".into()], false)?;
                let id = Uuid::new_v4();
                self.shells.push(Shell {
                    id,
                    screen: Default::default(),
                    master,
                    child,
                    stream: Some(s.try_clone()?),
                });
                writeln!(s, "attached {id}")?;
            }
            "leaving" => {
                if let Some((master, _)) = &mut self.job {
                    terminal::drain_input(self.writer.as_mut().unwrap(), master, &mut self.screen)?;
                }
                if let Some(p) = &self.pending {
                    writeln!(s, "host client {} request {}", p.pid, p.id)?;
                } else if self.cfg.lifecycle.on_detach == "stop"
                    && self.watchers.is_empty()
                    && self.shells.is_empty()
                {
                    writeln!(s, "last")?;
                } else {
                    self.writer = None;
                    writeln!(s, "detach")?;
                }
            }
            "end" if answer == "last" => {
                require!(
                    self.pending.is_none() && self.watchers.is_empty() && self.shells.is_empty(),
                    "occupancy changed"
                );
                return self.handle(s, "stop", bay_execution::resources::now_ms());
            }
            "grant" | "decline" => {
                let p = self
                    .pending
                    .as_ref()
                    .ok_or_else(|| Error::Refused("request expired".into()))?;
                require!(
                    answer == format!("host client {} request {}", p.pid, p.id)
                        && Instant::now() < p.until,
                    "stale handoff"
                );
                let mut p = self.pending.take().unwrap();
                if choice == "decline" {
                    let _ = writeln!(p.socket, "err request declined");
                    writeln!(s, "declined")?;
                } else {
                    if self.cfg.checkpoints.handoff() {
                        self.capture("handoff", None)?;
                    }
                    require!(
                        Instant::now() < p.until
                            && !terminal::ready(p.socket.as_raw_fd(), -1, 0)?.0,
                        "request expired or disconnected"
                    );
                    self.writer(&mut p.socket)?;
                    writeln!(s, "transferred")?;
                }
            }
            _ => return Err(Error::Refused("unsupported terminal operation".into())),
        }
        Ok(false)
    }
    // A waiting Stop owns this tick. Start the next interval after capture
    // finishes, even when the scan took longer than the interval.
    pub(super) fn timed_save(&mut self, listener: &std::os::unix::net::UnixListener) -> Result<()> {
        let minutes = self.cfg.checkpoints.interval_minutes;
        if minutes == 0
            || (self.job.is_none() && self.shells.is_empty())
            || self.last_save.elapsed().as_secs() < minutes * 60
            // A probe can precede Stop in the accept queue. Leave the deadline
            // due while servicing waiting clients, including disconnected ones.
            || terminal::ready(listener.as_raw_fd(), -1, 0)?.0
        {
            return Ok(());
        }
        self.problem = self.capture("timer", None).err().map(|err| err.to_string());
        self.last_save = Instant::now();
        Ok(())
    }

    pub(super) fn maintain(
        &mut self,
        listener: &std::os::unix::net::UnixListener,
        delivery: &mut terminal::Delivery,
    ) -> Result<bool> {
        self.watchers
            .retain(|s| matches!(terminal::ready(s.as_raw_fd(), -1, 0), Ok((false, _))));
        if self.pending.as_ref().is_some_and(|p| {
            self.writer.is_none()
                || Instant::now() >= p.until
                || !matches!(terminal::ready(p.socket.as_raw_fd(), -1, 0), Ok((false, _)))
        }) {
            if let Some(mut p) = self.pending.take() {
                let _ = writeln!(p.socket, "err request expired or writer disconnected");
            }
        }
        let mut index = 0;
        while index < self.shells.len() {
            if self.shells[index].pump(delivery)? {
                self.shells.swap_remove(index);
            } else {
                index += 1;
            }
        }
        if self.job.is_some() || !self.shells.is_empty() {
            self.empty.busy();
            return Ok(false);
        }
        if self.problem.is_some() || !self.empty.armed(&self.cfg.lifecycle) {
            return Ok(false);
        }
        if !self.scope.verified_empty()
            || self.ws.join("transfer.hold").try_exists().unwrap_or(true)
        {
            self.empty.cancel();
            return Ok(false);
        }
        let Some(reason) = self.empty.verified(&self.cfg.lifecycle) else {
            return Ok(false);
        };
        // The run owns the workspace lock throughout. A queued client wins
        // this tick, including an explicit Stop racing an empty deadline.
        if terminal::ready(listener.as_raw_fd(), -1, 0)?.0 {
            return Ok(false);
        }
        let root = self.ws.parent().unwrap().parent().unwrap();
        if !crate::config::load(root, self.ws).is_ok_and(|current| current == self.cfg)
            || !self.scope.verified_empty()
            || self.ws.join("transfer.hold").try_exists().unwrap_or(true)
        {
            self.empty.cancel();
            return Ok(false);
        }
        match self.prepare_stop(false, Some(reason)) {
            Ok(point) => self.record_stop(None, reason, false, point),
            Err(e) => {
                self.empty.cancel();
                self.problem = Some(e.to_string());
                return Ok(false);
            }
        }
        Ok(true)
    }
}
