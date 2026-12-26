//! Supervisors own the counters; observing never opens a workspace or extends a lease.
use crate::{
    Result,
    config::Config,
    resources::{self, Limit, Reason, Sample, State, now_ms},
    runtime,
    scope::Scope,
};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, Clear, ClearType},
};
use std::{
    collections::VecDeque,
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) mod recovery;
mod storage;
pub(crate) mod traffic;
mod trends;
use trends::View;

const PERIOD: Duration = Duration::from_secs(1);
const WINDOW: usize = 60;

/// No sampler thread or timer. Concurrent readers reuse the last observation.
#[derive(Default)]
pub(crate) struct Collector(Option<Sample>);
impl Collector {
    pub(crate) fn latest(&mut self, id: Uuid, scope: &Scope) -> Sample {
        let now = now_ms();
        if let Some(last) = self.0 {
            if last.workspace_id == id
                && (last.monotonic_ms..last.monotonic_ms.saturating_add(1000)).contains(&now)
            {
                return last;
            }
        }
        let sample = resources::active(id, scope, self.0.as_ref());
        self.0 = Some(sample);
        sample
    }
}

pub(crate) fn sample(ws: &Path, cfg: &Config) -> Sample {
    if cfg.barrier.private_kernel() {
        return resources::unavailable(cfg.id, Reason::Unsupported);
    }
    let Ok(mut stream) = runtime::connect(ws).or_else(|_| runtime::batch::observe(ws)) else {
        return if runtime::state(ws) == "stopped" {
            resources::stopped(cfg.id)
        } else {
            resources::unavailable(cfg.id, Reason::Unverified)
        };
    };
    let request = format!("resources {} {} {}", cfg.owner, cfg.id, cfg.generation);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    match runtime::request(&mut stream, &request)
        .ok()
        .and_then(|s| serde_json::from_str::<Sample>(&s).ok())
    {
        Some(value) if value.valid_for(cfg.id, now_ms()) => value.aged(now_ms()),
        _ => resources::unavailable(cfg.id, Reason::Unverified),
    }
}

fn current(ws: &Path, cfg: &Config) -> Result<()> {
    let root = ws.parent().unwrap().parent().unwrap();
    require!(
        crate::config::load(root, ws)? == *cfg && !ws.join("migrating").try_exists()?,
        "Workspace changed; refresh before inspecting"
    );
    Ok(())
}

pub(crate) fn report(ws: &Path, cfg: &Config, rest: &[String]) -> Result<()> {
    let json = rest.iter().any(|s| s == "--json");
    let disk = rest.iter().any(|s| s == "--storage");
    let traffic = rest.iter().any(|s| s == "--traffic");
    let recovery = rest.iter().any(|s| s == "--recovery");
    require!(
        rest.len() == usize::from(json) + usize::from(disk || traffic || recovery),
        "usage: bay resources [ID] [--storage | --traffic | --recovery] [--json]"
    );
    let rows = if recovery {
        let reading = recovery::Recovery::read(ws, cfg)?;
        if json {
            return crate::actions::output(&reading);
        }
        reading.lines()
    } else if traffic {
        let reading = traffic::Reading::read(ws, cfg);
        if json {
            return crate::actions::output(&reading);
        }
        reading.lines()
    } else if disk {
        let storage = storage::Storage::read(ws, cfg)?;
        if json {
            return crate::actions::output(&storage);
        }
        storage.lines()
    } else {
        let reading = sample(ws, cfg);
        if json {
            println!("{}", serde_json::to_string(&reading)?);
            return Ok(());
        }
        lines(&reading)
    };
    println!("Resources / {}", cfg.id);
    for line in rows {
        println!("{line}");
    }
    Ok(())
}

fn bytes(n: Option<u64>) -> String {
    let Some(n) = n else { return "?".into() };
    if n < 1024 {
        return format!("{n} B");
    }
    let mut amount = n as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        amount /= 1024.;
        if amount < 1024. {
            return format!("{amount:.1} {unit}");
        }
    }
    unreachable!()
}
fn percent(n: Option<f64>) -> String {
    match n {
        None => "?".into(),
        Some(v) if v > 0. && v < 0.1 => "<0.1%".into(),
        Some(v) => format!("{v:.1}%"),
    }
}
fn lines(s: &Sample) -> Vec<String> {
    let host = &s.host;
    let age = now_ms().saturating_sub(s.monotonic_ms);
    let mut rows = vec![
        format!("{:?}   age {} ms   ? = unknown", s.state, age),
        format!(
            "Host available {} / {}",
            bytes(host.memory_available_bytes),
            bytes(host.memory_total_bytes)
        ),
        format!(
            "Host CPU {} (100% = whole host)",
            percent(host.cpu_busy_percent)
        ),
        format!(
            "Host PSI 10s CPU {} RAM {} I/O {}",
            percent(host.pressure.cpu),
            percent(host.pressure.memory),
            percent(host.pressure.io)
        ),
    ];
    if let Some(m) = &s.scope {
        let mem = match m.memory_limit_bytes {
            Some(Limit::Value(value)) => bytes(Some(value)),
            Some(Limit::Unlimited) => "unlimited".into(),
            _ => "?".into(),
        };
        let cpu = match (m.cpu_quota_us, m.cpu_period_us) {
            (Some(Limit::Value(value)), Some(period)) if period > 0 => {
                format!("{:.2} cores", value as f64 / period as f64)
            }
            (Some(Limit::Unlimited), _) => "unlimited".into(),
            _ => "?".into(),
        };
        rows.extend([
            format!("Run CPU {} (100% = 1 core)", percent(m.cpu_percent)),
            format!(
                "Processes {}   threads {}",
                m.processes.map_or_else(|| "?".into(), |n| n.to_string()),
                m.threads.map_or_else(|| "?".into(), |n| n.to_string())
            ),
            format!(
                "Charged {}   swap {}",
                bytes(m.memory_bytes),
                bytes(m.swap_bytes)
            ),
            format!(
                "Anonymous {}   file {}",
                bytes(m.anonymous_bytes),
                bytes(m.file_bytes)
            ),
            format!(
                "Read {}/s   write {}/s",
                bytes(m.read_bytes_per_second),
                bytes(m.write_bytes_per_second)
            ),
            format!(
                "Run PSI 10s  CPU {} RAM {} I/O {}",
                percent(m.pressure.cpu),
                percent(m.pressure.memory),
                percent(m.pressure.io)
            ),
            format!("Local caps: CPU {cpu}  RAM {mem}"),
            "Ancestor limits may be tighter.".into(),
        ]);
    } else if matches!(s.state, State::Stopped) {
        rows.push("No running scope. Saved files remain.".into());
    }
    if let Some(reason) = s.reason {
        rows.push(format!("Source: {reason:?}"));
    }
    if let Some(epoch) = s.run_epoch {
        rows.push(format!("Run: {epoch}"));
    }
    rows.push("Network and reclaimable storage: not measured".into());
    rows
}

#[derive(Default)]
struct Window(VecDeque<Sample>);
impl Window {
    fn push(&mut self, reading: Sample) {
        if let Some(last) = self.0.back() {
            if reading.monotonic_ms < last.monotonic_ms {
                return;
            }
            // Keep the last measured counters on a lost connection. Age
            // them visibly instead of graphing a synthetic zero or erasing
            // the previous run before we can establish a new epoch.
            if last.workspace_id == reading.workspace_id
                && last.scope.is_some()
                && matches!(
                    reading.reason,
                    Some(Reason::Unverified | Reason::MissingCounters)
                )
            {
                return;
            }
            if reading.run_epoch != last.run_epoch || reading.workspace_id != last.workspace_id {
                self.0.clear();
            } else if reading.monotonic_ms == last.monotonic_ms {
                return;
            }
        }
        while self.0.len() >= WINDOW
            || self
                .0
                .front()
                .is_some_and(|old| reading.monotonic_ms.saturating_sub(old.monotonic_ms) >= 60_000)
        {
            self.0.pop_front();
        }
        self.0.push_back(reading);
    }
}

pub(crate) fn show(ws: &Path, cfg: &Config) -> Result<()> {
    let mut window = Window::default();
    let mut due = Instant::now();
    let mut offset = 0usize;
    let mut scroll = 0usize;
    let mut frozen = false;
    let mut view = View::Values;
    loop {
        let (width, height) = terminal::size()?;
        let limit = usize::from(width.saturating_sub(2));
        if width < 50 || height < 8 {
            let mut out = io::stdout().lock();
            execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
            write!(out, "{:.limit$}", "Resize to 50x8 | Esc back")?;
            out.flush()?;
            drop(out);
            loop {
                match event::read()? {
                    Event::Resize(..) => break,
                    Event::FocusLost => while event::read()? != Event::FocusGained {},
                    Event::Key(k)
                        if k.kind == KeyEventKind::Press
                            && (matches!(k.code, KeyCode::Esc | KeyCode::Char('q'))
                                || k.code == KeyCode::Char('c')
                                    && k.modifiers.contains(KeyModifiers::CONTROL)) =>
                    {
                        return Ok(());
                    }
                    _ => continue,
                }
                break;
            }
            due = Instant::now();
            continue;
        }
        if !frozen && Instant::now() >= due {
            window.push(sample(ws, cfg));
            due = Instant::now() + PERIOD;
        }
        let len = window.0.len();
        let reading = window.0[len - 1 - offset].aged(now_ms());
        let chart = view != View::Values;
        let rows = if chart {
            trends::render(&window, offset, limit, view)
        } else {
            lines(&reading)
        };
        let page = usize::from(height.saturating_sub(3));
        scroll = scroll.min(rows.len().saturating_sub(page));
        let pinned = if chart { 3 } else { 0 };
        let visible = rows[..pinned].iter().chain(rows[pinned + scroll..].iter());
        let mode = if frozen { "Frozen" } else { "Latest" };
        let mut out = io::stdout().lock();
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        {
            let title = format!(
                "Resources / {mode} {}/{} / {}",
                len - offset,
                len,
                cfg.name.escape_default()
            );
            write!(out, " {:.limit$}", title)?;
            for (i, row) in visible.take(page).enumerate() {
                execute!(out, cursor::MoveTo(0, i as u16 + 1))?;
                write!(out, " {row:.limit$}")?;
            }
            execute!(out, cursor::MoveTo(0, height - 2))?;
            write!(out, " Space freeze  ←/→ sample  j/k rows  w recovery")?;
            execute!(out, cursor::MoveTo(0, height - 1))?;
            let toggle = if view == View::Usage {
                "values"
            } else {
                "trends"
            };
            let pressure = if view == View::Pressure {
                "values"
            } else {
                "PSI"
            };
            write!(
                out,
                " t {toggle} p {pressure} s disk b traffic Esc Read only"
            )?;
        }
        out.flush()?;
        drop(out);
        let live = !frozen
            && !matches!(reading.state, State::Stopped)
            && !matches!(reading.reason, Some(Reason::Unsupported));
        if live && !event::poll(due.saturating_duration_since(Instant::now()))? {
            continue;
        }
        match event::read()? {
            Event::FocusLost => {
                while event::read()? != Event::FocusGained {}
                due = Instant::now();
            }
            Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
                KeyCode::Char('w') if k.modifiers.is_empty() => {
                    let details = match recovery::Recovery::read(ws, cfg) {
                        Ok(reading) => reading.lines().join("\n"),
                        Err(_) => "Recovery unavailable. Refresh the workspace.".into(),
                    };
                    crate::dashboard::pager("Work and recovery", &details)?;
                    due = Instant::now();
                }
                KeyCode::Char('b') if k.modifiers.is_empty() => {
                    let reading = traffic::Reading::read(ws, cfg);
                    crate::dashboard::pager("Broker traffic", &reading.lines().join("\n"))?;
                    due = Instant::now();
                }
                KeyCode::Char('s') if k.modifiers.is_empty() => {
                    storage::Storage::show(ws, cfg)?;
                    due = Instant::now();
                }
                KeyCode::Char(c @ ('t' | 'p')) if k.modifiers.is_empty() => {
                    let target = if c == 't' {
                        View::Usage
                    } else {
                        View::Pressure
                    };
                    view = if view == target { View::Values } else { target };
                    scroll = 0;
                }
                KeyCode::Left => {
                    frozen = true;
                    offset = (offset + 1).min(len - 1);
                }
                KeyCode::Right => {
                    frozen = true;
                    offset = offset.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => scroll += 1,
                KeyCode::Up | KeyCode::Char('k') => scroll = scroll.saturating_sub(1),
                KeyCode::Char(c @ (' ' | 'R')) => {
                    frozen = c == ' ' && !frozen;
                    if !frozen {
                        offset = 0;
                        due = Instant::now();
                    }
                }
                _ => (),
            },
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::{Metrics, Source};

    #[test]
    fn trends_align_gaps_zero_and_the_selected_reading() {
        let mut window = Window::default();
        let mut reading = resources::stopped(Uuid::new_v4());
        reading.run_epoch = Some(Uuid::new_v4());
        reading.state = State::Observed;
        for (ms, cpu) in [(1000, Some(0.)), (2000, Some(50.)), (4100, Some(100.))] {
            reading.monotonic_ms = ms;
            reading.scope = Some(Metrics {
                cpu_percent: cpu,
                ..Default::default()
            });
            window.push(reading);
        }
        for width in [48, 78] {
            let rows = trends::render(&window, 1, width, View::Usage);
            assert!(rows[3].ends_with("_5?9"));
            assert_eq!(rows[1].find('^'), rows[3].find('5'));
            assert!(rows[4].contains("at ^ 50.0%   peak 100.0%"));
            assert!(rows[5].ends_with("????"));
            assert!(rows[3].len() <= width);
        }
    }

    #[test]
    fn cropped_and_same_second_readings_keep_the_minute_peak() {
        let mut window = Window::default();
        let mut value = resources::stopped(Uuid::new_v4());
        for (ms, busy) in [(1000, 75.), (1100, 50.), (60_200, 25.)] {
            value.monotonic_ms = ms;
            value.host.cpu_busy_percent = Some(busy);
            window.push(value);
        }
        for offset in 0..3 {
            let rows = trends::render(&window, offset, 48, View::Usage);
            assert!(rows[12].contains("peak 75.0%"));
            assert!(rows.last().unwrap().contains(if offset == 0 {
                "0s hidden"
            } else {
                "22s hidden"
            }));
        }
    }

    #[test]
    fn pressure_pairs_stalls_not_utilization_or_missing_counters() {
        let mut window = Window::default();
        let mut sample = resources::stopped(Uuid::new_v4());
        sample.monotonic_ms = 1000;
        sample.host.cpu_busy_percent = Some(99.);
        sample.host.pressure = resources::Pressure {
            cpu: Some(0.),
            memory: Some(0.04),
            io: None,
        };
        let mut scope = Metrics::default();
        scope.pressure.cpu = Some(2.);
        scope.pressure.io = Some(4.);
        sample.scope = Some(scope);
        window.push(sample);
        sample.monotonic_ms = 3000;
        sample.host.pressure.cpu = Some(8.);
        sample.scope.as_mut().unwrap().pressure.cpu = Some(6.);
        window.push(sample);
        let rows = trends::render(&window, 1, 48, View::Pressure);
        assert!(rows[3].ends_with("3?9"));
        assert!(rows[4].contains("at ^ 2.0%   peak 6.0%"));
        assert!(rows[5].ends_with("_?9"));
        assert!(rows[6].contains("at ^ 0.0%   peak 8.0%"));
        assert!(rows[8].contains("at ^ ?   peak ?"));
        assert!(rows[10].contains("at ^ <0.1%   peak <0.1%"));
        assert!(
            lines(&sample)
                .iter()
                .any(|row| row.contains("RAM <0.1% I/O ?"))
        );
        assert!(rows[12].contains("at ^ 4.0%"));
        assert!(rows[14].contains("at ^ ?   peak ?"));
    }

    #[test]
    fn missed_samples_age_without_zeroing_or_mixing_runs() {
        let id = Uuid::new_v4();
        let mut value = resources::stopped(id);
        value.state = State::Observed;
        value.run_epoch = Some(Uuid::new_v4());
        value.source = Some(Source::LinuxCgroupV2);
        value.scope = Some(Metrics {
            cpu_us: Some(123),
            ..Default::default()
        });
        let mut window = Window::default();
        for n in 1..=62 {
            value.monotonic_ms = n * 1000;
            window.push(value);
        }
        let mut missed = resources::unavailable(id, Reason::MissingCounters);
        missed.monotonic_ms = 64_000;
        window.push(missed);
        assert_eq!(window.0.len(), 60);
        let last = window.0.back().unwrap().aged(missed.monotonic_ms);
        assert_eq!(last.state, State::Stale);
        assert_eq!(last.scope.unwrap().cpu_us, Some(123));
        let next = Sample {
            run_epoch: Some(Uuid::new_v4()),
            monotonic_ms: 65_000,
            ..value
        };
        window.push(next);
        window.push(value);
        assert_eq!(window.0, [next]);
        window.push(Sample {
            monotonic_ms: 66_000,
            ..resources::stopped(id)
        });
        assert_eq!(window.0.len(), 1);
        assert_eq!(window.0[0].state, State::Stopped);
    }
}
